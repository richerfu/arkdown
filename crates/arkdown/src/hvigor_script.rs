//! Rolldown-backed bundler for Hvigor configuration scripts
//! (`hvigorconfig.{ts,js,cjs,mjs}` and `hvigorfile.{ts,js,cjs,mjs}`).
//!
//! Relative and local filesystem imports (including `.ts`/`.mts`/`.cts`/`.js`/
//! `.mjs`/`.cjs`/`.json` helpers) are transpiled and bundled into a single
//! CommonJS chunk for Node.js execution while `@ohos/hvigor*`, `node:*`, and
//! bare npm package specifiers remain external so Node resolves them from its
//! virtual Hvigor modules or `node_modules`.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use rolldown::{BundlerOptions, InputItem, OutputFormat};
use rolldown_common::{
    AttachDebugInfo, BundlerTransformOptions, CodeSplittingMode, DecoratorOptions, Either,
    EsModuleFlag, ExperimentalOptions, IsExternal, ModuleType, Output, OutputExports, Platform,
    PreserveEntrySignatures, TreeshakeOptions, TypeScriptOptions,
};
use rustc_hash::FxHashMap;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::diagnostics::RolldownBuildDiagnostics;

/// Bundled CommonJS output and transitive local file inputs of one Hvigor
/// configuration script.
#[derive(Debug, Clone)]
pub struct BundledHvigorScript {
    /// Entry script file that was bundled.
    pub entry_file: PathBuf,
    /// CommonJS code ready for Node.js `Module._compile`.
    pub code: String,
    /// Deterministic sorted list of all local source/helper files bundled into
    /// `code` (excluding virtual `\0` runtime helper modules).
    pub bundled_files: Vec<PathBuf>,
    /// Pre-computed SHA-256 byte hashes of every local file in `bundled_files`.
    pub bundled_file_hashes: BTreeMap<PathBuf, [u8; 32]>,
}

/// Bundles one Hvigor configuration script and its relative/local imports into
/// a single ES2016 CommonJS chunk while keeping external packages unbundled.
#[derive(Debug, Clone)]
pub struct HvigorScriptBundler {
    file: PathBuf,
}

impl HvigorScriptBundler {
    pub fn new(file: impl Into<PathBuf>) -> Self {
        Self { file: file.into() }
    }

    /// Bundle `self.file` into one CommonJS chunk and collect every transitive
    /// local file included in the bundle.
    pub async fn bundle(self) -> Result<BundledHvigorScript, HvigorScriptBundleError> {
        let file = self.absolute_file()?;
        let mut bundler = rolldown::Bundler::new(self.options(&file)?)
            .map_err(|error| self.rolldown_error(error))?;
        let generated = bundler.generate().await;
        let closed = bundler.close().await;
        let output = generated.map_err(|error| self.rolldown_error(error))?;
        closed.map_err(|error| self.rolldown_error(error))?;

        let mut entry_chunks = output.assets.into_iter().filter_map(|asset| match asset {
            Output::Chunk(chunk) if chunk.is_entry => Some(chunk),
            Output::Chunk(_) | Output::Asset(_) => None,
        });
        let entry = entry_chunks
            .next()
            .ok_or_else(|| HvigorScriptBundleError::MissingEntryOutput { file: file.clone() })?;
        if entry_chunks.next().is_some() {
            return Err(HvigorScriptBundleError::MultipleEntryOutputs { file });
        }

        let mut bundled_set = BTreeSet::new();
        bundled_set.insert(arkdown_path::lexical_normalize(&file));
        for module_id in &entry.modules.keys {
            let raw = module_id.as_str();
            if raw.is_empty() || raw.starts_with('\0') {
                continue;
            }
            let path = PathBuf::from(raw);
            if path.is_absolute() && path.is_file() {
                bundled_set.insert(arkdown_path::lexical_normalize(&path));
            }
        }

        let bundled_files: Vec<PathBuf> = bundled_set.into_iter().collect();
        let mut bundled_file_hashes = BTreeMap::new();
        for bundled_path in &bundled_files {
            if let Ok(bytes) = fs_err::read(bundled_path) {
                bundled_file_hashes.insert(bundled_path.clone(), Self::sha256(&bytes));
            }
        }

        Ok(BundledHvigorScript {
            entry_file: file,
            code: entry.code.clone(),
            bundled_files,
            bundled_file_hashes,
        })
    }

    fn sha256(bytes: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        out
    }

    fn absolute_file(&self) -> Result<PathBuf, HvigorScriptBundleError> {
        let abs = if self.file.is_absolute() {
            arkdown_path::lexical_normalize(&self.file)
        } else {
            std::env::current_dir()
                .map(|cwd| arkdown_path::lexical_normalize(&cwd.join(&self.file)))
                .map_err(|source| HvigorScriptBundleError::CurrentDirectory { source })?
        };
        Ok(arkdown_path::canonicalize_or_owned(&abs))
    }

    fn options(&self, file: &Path) -> Result<BundlerOptions, HvigorScriptBundleError> {
        let file_text = file
            .to_str()
            .ok_or_else(|| HvigorScriptBundleError::NonUtf8Path {
                file: file.to_path_buf(),
            })?;
        let output_file = Self::output_file(file);
        let output_file_text =
            output_file
                .to_str()
                .ok_or_else(|| HvigorScriptBundleError::NonUtf8Path {
                    file: output_file.clone(),
                })?;
        let cwd = file
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();

        let mut module_types = FxHashMap::default();
        module_types.insert("ts".to_owned(), ModuleType::Ts);
        module_types.insert("mts".to_owned(), ModuleType::Ts);
        module_types.insert("cts".to_owned(), ModuleType::Ts);
        module_types.insert("tsx".to_owned(), ModuleType::Tsx);
        module_types.insert("js".to_owned(), ModuleType::Js);
        module_types.insert("cjs".to_owned(), ModuleType::Js);
        module_types.insert("mjs".to_owned(), ModuleType::Js);
        module_types.insert("jsx".to_owned(), ModuleType::Jsx);
        module_types.insert("json".to_owned(), ModuleType::Json);

        Ok(BundlerOptions {
            input: Some(vec![InputItem {
                name: Some("hvigor-script".to_owned()),
                import: file_text.to_owned(),
            }]),
            cwd: Some(cwd),
            external: Some(Self::external_policy()),
            platform: Some(Platform::Node),
            file: Some(output_file_text.to_owned()),
            format: Some(OutputFormat::Cjs),
            exports: Some(OutputExports::Named),
            es_module: Some(EsModuleFlag::Always),
            module_types: Some(module_types),
            treeshake: TreeshakeOptions::Boolean(false),
            code_splitting: Some(CodeSplittingMode::Bool(false)),
            dynamic_import_in_cjs: Some(false),
            preserve_entry_signatures: Some(PreserveEntrySignatures::Strict),
            experimental: Some(ExperimentalOptions {
                attach_debug_info: Some(AttachDebugInfo::None),
                ..Default::default()
            }),
            transform: Some(BundlerTransformOptions {
                target: Some(Either::Left("es2016".to_owned())),
                decorator: Some(DecoratorOptions {
                    legacy: Some(true),
                    ..Default::default()
                }),
                typescript: Some(TypeScriptOptions::default()),
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    fn output_file(file: &Path) -> PathBuf {
        match file.extension().and_then(|extension| extension.to_str()) {
            Some(extension)
                if matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "ts" | "tsx" | "mts" | "cts"
                ) =>
            {
                file.with_extension("js")
            }
            Some(_) | None => file.to_path_buf(),
        }
    }

    fn external_policy() -> IsExternal {
        type ExternalFuture = Pin<Box<dyn Future<Output = anyhow::Result<bool>> + Send + 'static>>;
        IsExternal::Fn(Some(Arc::new(
            |specifier, importer, _is_resolved| -> ExternalFuture {
                let is_external = Self::should_treat_as_external(specifier, importer);
                Box::pin(async move { Ok(is_external) })
            },
        )))
    }

    fn should_treat_as_external(specifier: &str, importer: Option<&str>) -> bool {
        if importer.is_none() {
            return false;
        }
        if Self::is_oxc_runtime_helper(specifier)
            || importer.is_some_and(Self::is_oxc_runtime_helper)
        {
            return false;
        }
        if specifier == "@ohos/hvigor"
            || specifier.starts_with("@ohos/hvigor/")
            || specifier == "@ohos/hvigor-ohos-plugin"
            || specifier.starts_with("@ohos/hvigor-ohos-plugin/")
            || specifier.starts_with("node:")
        {
            return true;
        }
        !Self::is_local_module_specifier(specifier)
    }

    fn is_local_module_specifier(specifier: &str) -> bool {
        let path = Path::new(specifier);
        if path.is_absolute() {
            return true;
        }
        matches!(
            path.components().next(),
            Some(Component::CurDir | Component::ParentDir)
        )
    }

    fn is_oxc_runtime_helper(specifier: &str) -> bool {
        (specifier.starts_with("@oxc-project/runtime/helpers/")
            || specifier.starts_with("\0@oxc-project+runtime@"))
            && specifier.contains("/helpers/")
    }

    fn rolldown_error(
        &self,
        error: rolldown_error::BatchedBuildDiagnostic,
    ) -> HvigorScriptBundleError {
        HvigorScriptBundleError::Rolldown {
            file: self.file.clone(),
            message: RolldownBuildDiagnostics::new(error).into_message(),
        }
    }
}

#[derive(Debug, Error)]
pub enum HvigorScriptBundleError {
    #[error("failed to resolve current directory for Hvigor script: {source}")]
    CurrentDirectory {
        #[source]
        source: std::io::Error,
    },
    #[error("Hvigor script path is not valid UTF-8: {}", file.display())]
    NonUtf8Path { file: PathBuf },
    #[error("failed to bundle Hvigor script {}:\n{message}", file.display())]
    Rolldown { file: PathBuf, message: String },
    #[error("failed to bundle Hvigor script {}: Rolldown produced no entry chunk", file.display())]
    MissingEntryOutput { file: PathBuf },
    #[error(
        "failed to bundle Hvigor script {}: Rolldown produced multiple entry chunks",
        file.display()
    )]
    MultipleEntryOutputs { file: PathBuf },
}
