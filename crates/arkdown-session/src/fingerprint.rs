//! [`InputFingerprintSet`] — content hashes for all startup inputs.
//!
//! Cache keys must be built from `InputFingerprintSet` or explicit content
//! hashes. Placeholder hashes are forbidden.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arkdown_config::{ArkdownCustomConfig, EvaluatedProjectModel};
use arkdown_core::{ArkdownConfig, ArktsLanguageVersion};
use arkdown_path::{lexical_normalize, ArtifactPathSerializer};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::dependency_graph::snapshot::DependencyNodeType;
use crate::paths::ProjectPathLayout;
use crate::profiles::store::ProfileStore;
use crate::project::snapshot::ProjectSnapshot;
use crate::sdk::snapshot::SdkSnapshot;
use crate::source_store::{SourceContent, SourceStore};

/// A single content fingerprint (SHA-256 of file content).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    /// Compute the fingerprint of the given bytes.
    pub fn of_bytes(data: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(data);
        let result = hasher.finalize();
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&result);
        Self(bytes)
    }

    /// Compute the fingerprint of the given file.
    pub fn of_file(path: &std::path::Path) -> std::io::Result<Self> {
        let data = std::fs::read(path)?;
        Ok(Self::of_bytes(&data))
    }

    /// Serialize this fingerprint as a stable lowercase SHA-256 hex string.
    pub fn to_hex(&self) -> String {
        let mut output = String::with_capacity(self.0.len() * 2);
        for byte in self.0 {
            write!(&mut output, "{byte:02x}").expect("writing to a String cannot fail");
        }
        output
    }
}

/// Content fingerprints scoped to one module's real compilation inputs.
///
/// Source and resource dependencies are included so a source HAR or resource
/// dependency change invalidates only consumers of that dependency instead of
/// every module in the project.
#[derive(Debug, Clone)]
pub struct ModuleInputFingerprints {
    /// Source files compiled or bundled for this module.
    pub sources: Fingerprint,
    /// Resource inputs linked into this module.
    pub resources: Fingerprint,
    /// Package manifests and lockfiles that define this module's resolution graph.
    pub dependencies: Fingerprint,
}

/// Errors produced while fingerprinting startup inputs.
#[derive(Debug, Error)]
pub enum FingerprintError {
    /// A file could not be read for hashing.
    #[error("failed to read fingerprint input {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A directory walk failed.
    #[error("failed to scan fingerprint input {path}: {message}")]
    Walk { path: PathBuf, message: String },

    /// A structured startup value could not be serialized for hashing.
    #[error("failed to serialize fingerprint value {name}: {source}")]
    Serialize {
        name: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

/// The set of all startup input fingerprints.
///
/// Used to build cache keys and to determine which stages need to re-run
/// when inputs change.
#[derive(Debug, Clone)]
pub struct InputFingerprintSet {
    /// Hash of the build configuration.
    pub config: Fingerprint,
    /// Hash of the dependency graph inputs (all `oh-package.json5` files).
    pub package_graph: Fingerprint,
    /// Hash of all profile JSON input files.
    pub profiles: Fingerprint,
    /// Hash of all resource input files.
    pub resources: Fingerprint,
    /// Hash of all source files.
    pub sources: Fingerprint,
    /// Hash of the selected SDK metadata.
    pub sdk: Fingerprint,
    /// Per-module content fingerprints used by stage cache keys.
    module_inputs: BTreeMap<String, ModuleInputFingerprints>,
}

/// The startup source store is authoritative for both source membership and
/// captured bytes. Fingerprinting must not discover a second source inventory.
pub struct InputFingerprintRequest<'a> {
    pub config: &'a ArkdownConfig,
    pub project: &'a ProjectSnapshot,
    pub profiles: &'a ProfileStore,
    pub sdk: &'a SdkSnapshot,
    pub custom_config: &'a ArkdownCustomConfig,
    pub arkts_language_version: ArktsLanguageVersion,
    pub source_store: &'a SourceStore,
    pub evaluated_model: Option<&'a EvaluatedProjectModel>,
}

impl InputFingerprintSet {
    pub fn build(request: InputFingerprintRequest<'_>) -> Result<Self, FingerprintError> {
        let InputFingerprintRequest {
            config,
            project,
            profiles,
            sdk,
            custom_config,
            arkts_language_version,
            source_store,
            evaluated_model,
        } = request;
        let project_inputs =
            ProjectFingerprintInventory::new(project, source_store, evaluated_model).build()?;
        Ok(Self {
            config: Self::compute_config_hash(
                config,
                project,
                custom_config.source_path(),
                arkts_language_version,
                evaluated_model,
            )?,
            package_graph: Self::compute_package_hash(project, evaluated_model)?,
            profiles: profiles.fingerprint(),
            resources: project_inputs.resources,
            sources: project_inputs.sources,
            sdk: Self::compute_sdk_hash(sdk)?,
            module_inputs: project_inputs.modules,
        })
    }

    /// Return content fingerprints for one module's source, resources, and
    /// dependency metadata.
    pub fn module(&self, module_name: &str) -> Option<&ModuleInputFingerprints> {
        self.module_inputs.get(module_name)
    }

    fn compute_config_hash(
        config: &ArkdownConfig,
        project: &ProjectSnapshot,
        custom_config_path: Option<&Path>,
        arkts_language_version: ArktsLanguageVersion,
        evaluated_model: Option<&EvaluatedProjectModel>,
    ) -> Result<Fingerprint, FingerprintError> {
        let mut builder = FingerprintBuilder::new("config", &project.root);
        builder.add_value(
            "arkts_language_version",
            arkts_language_version.as_str().as_bytes(),
        );
        let encoded = serde_json::to_vec(config).map_err(|source| FingerprintError::Serialize {
            name: "ArkdownConfig",
            source,
        })?;
        builder.add_value("normalized_config", &encoded);
        if let Some(path) = custom_config_path {
            builder.add_file(path)?;
        }
        if let Some(model) = evaluated_model {
            let encoded_bp =
                serde_json::to_vec(&model.project_build_profile).map_err(|source| {
                    FingerprintError::Serialize {
                        name: "EvaluatedProjectModel.project_build_profile",
                        source,
                    }
                })?;
            builder.add_value("evaluated_project_build_profile", &encoded_bp);
            let encoded_app = serde_json::to_vec(&model.app_json).map_err(|source| {
                FingerprintError::Serialize {
                    name: "EvaluatedProjectModel.app_json",
                    source,
                }
            })?;
            builder.add_value("evaluated_app_json", &encoded_app);
            let encoded_overrides =
                serde_json::to_vec(&model.project_overrides).map_err(|source| {
                    FingerprintError::Serialize {
                        name: "EvaluatedProjectModel.project_overrides",
                        source,
                    }
                })?;
            builder.add_value("evaluated_project_overrides", &encoded_overrides);
            let encoded_properties = serde_json::to_vec(&model.properties).map_err(|source| {
                FingerprintError::Serialize {
                    name: "EvaluatedProjectModel.properties",
                    source,
                }
            })?;
            builder.add_value("evaluated_properties", &encoded_properties);

            let mut sorted_modules: Vec<_> = model.modules.iter().collect();
            sorted_modules.sort_by(|a, b| a.name.cmp(&b.name));
            for module in sorted_modules {
                builder.add_value("evaluated_module_name", module.name.as_bytes());
                let module_state = serde_json::json!({
                    "buildProfile": module.build_profile,
                    "moduleJson": module.module_json,
                    "ohosTestModuleJson": module.ohos_test_module_json,
                    "syscap": module.syscap,
                    "buildOptionOverride": module.build_option_override,
                });
                let encoded_mod = serde_json::to_vec(&module_state).map_err(|source| {
                    FingerprintError::Serialize {
                        name: "EvaluatedModuleProfile",
                        source,
                    }
                })?;
                builder.add_value("evaluated_module_state", &encoded_mod);
            }

            // `script_files` is a BTreeSet<PathBuf> (deterministically sorted).
            // Consume pre-computed byte fingerprints from `EvaluatedProjectModel`
            // so session fingerprinting performs zero second disk reads.
            for script_file in &model.script_files {
                let normalized = lexical_normalize(script_file);
                if let Some(hash) = model
                    .script_fingerprints
                    .get(&normalized)
                    .or_else(|| model.script_fingerprints.get(script_file))
                {
                    builder.add_file_fingerprint(&normalized, &Fingerprint(*hash));
                } else {
                    builder.add_file_if_present(&normalized)?;
                }
            }

            // `env_reads` is a BTreeMap<String, Option<String>> (deterministically sorted).
            let env_entries: Vec<(&str, Option<&str>)> = model
                .env_reads
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_deref()))
                .collect();
            let encoded_env =
                serde_json::to_vec(&env_entries).map_err(|source| FingerprintError::Serialize {
                    name: "EvaluatedProjectModel.env_reads",
                    source,
                })?;
            builder.add_value("evaluated_env_reads", &encoded_env);
        } else {
            builder.add_file_if_present(&project.root.join("build-profile.json5"))?;
            builder.add_file_if_present(
                &ProjectPathLayout::new(&project.root).app_scope_app_json5(),
            )?;
            for module in project.modules.values() {
                if let Some(path) = &module.module_json_path {
                    builder.add_file(path)?;
                }
                builder.add_file_if_present(&module.root.join("build-profile.json5"))?;
            }
        }
        Ok(builder.finish())
    }

    fn compute_package_hash(
        project: &ProjectSnapshot,
        evaluated_model: Option<&EvaluatedProjectModel>,
    ) -> Result<Fingerprint, FingerprintError> {
        let mut builder = FingerprintBuilder::new("package_graph", &project.root);
        let mut covered_paths: BTreeSet<PathBuf> = BTreeSet::new();
        if let Some(model) = evaluated_model {
            if let Some(root_pkg) = model.root_package_json.as_ref() {
                let encoded =
                    serde_json::to_vec(root_pkg).map_err(|source| FingerprintError::Serialize {
                        name: "EvaluatedProjectModel.root_package_json",
                        source,
                    })?;
                builder.add_value("evaluated_root_package_json", &encoded);
                if let Some(path) = model.root_package_path.as_ref() {
                    covered_paths.insert(lexical_normalize(path));
                }
            }
            let mut sorted_modules: Vec<_> = model.modules.iter().collect();
            sorted_modules.sort_by(|a, b| a.name.cmp(&b.name));
            for module in sorted_modules {
                if let Some(pkg) = module.package_json.as_ref() {
                    builder.add_value("evaluated_module_pkg_name", module.name.as_bytes());
                    let encoded =
                        serde_json::to_vec(pkg).map_err(|source| FingerprintError::Serialize {
                            name: "EvaluatedModuleProfile.package_json",
                            source,
                        })?;
                    builder.add_value("evaluated_module_package_json", &encoded);
                    if let Some(path) = module.package_path.as_ref() {
                        covered_paths.insert(lexical_normalize(path));
                    }
                }
            }
        }
        let mut path_inventory = FingerprintPathInventory::default();
        for path in path_inventory.named_files_under(&project.root, "oh-package.json5")? {
            if !covered_paths.contains(&lexical_normalize(&path)) {
                builder.add_file(&path)?;
            }
        }
        Ok(builder.finish())
    }

    fn compute_sdk_hash(sdk: &SdkSnapshot) -> Result<Fingerprint, FingerprintError> {
        let mut builder = FingerprintBuilder::new("sdk", &sdk.sdk_root);
        builder.add_value(
            "sdk_root",
            ArtifactPathSerializer::rel_to_slash(&sdk.sdk_root).as_bytes(),
        );
        builder.add_value("api_version", sdk.api_version.to_string().as_bytes());
        builder.add_value(
            "component_api_version",
            sdk.component_api_version.to_string().as_bytes(),
        );
        builder.add_value("compile_sdk_version", sdk.compile_sdk_version.as_bytes());
        builder.add_value(
            "ets_options",
            &serde_json::to_vec(&sdk.ets_options.as_deref()).map_err(|source| {
                FingerprintError::Serialize {
                    name: "ets_options",
                    source,
                }
            })?,
        );
        let module_prefixes =
            serde_json::to_vec(sdk.module_prefixes.as_ref()).map_err(|source| {
                FingerprintError::Serialize {
                    name: "SdkSnapshot.module_prefixes",
                    source,
                }
            })?;
        builder.add_value("module_prefixes", &module_prefixes);
        builder.add_value(
            "resolver_configs",
            &serde_json::to_vec(sdk.resolver_configs.as_ref()).map_err(|source| {
                FingerprintError::Serialize {
                    name: "SdkSnapshot.resolver_configs",
                    source,
                }
            })?,
        );
        builder.add_value(
            "system_modules",
            &serde_json::to_vec(sdk.system_modules.as_ref()).map_err(|source| {
                FingerprintError::Serialize {
                    name: "SdkSnapshot.system_modules",
                    source,
                }
            })?,
        );
        builder.add_value(
            "all_module_paths",
            &serde_json::to_vec(sdk.all_module_paths.as_ref()).map_err(|source| {
                FingerprintError::Serialize {
                    name: "SdkSnapshot.all_module_paths",
                    source,
                }
            })?,
        );
        builder.add_value(
            "arkui_declaration_dirs",
            &serde_json::to_vec(sdk.arkui_declaration_dirs.as_ref()).map_err(|source| {
                FingerprintError::Serialize {
                    name: "SdkSnapshot.arkui_declaration_dirs",
                    source,
                }
            })?,
        );
        builder.add_value(
            "fallback_module_roots",
            &serde_json::to_vec(sdk.fallback_module_roots.as_ref()).map_err(|source| {
                FingerprintError::Serialize {
                    name: "SdkSnapshot.fallback_module_roots",
                    source,
                }
            })?,
        );
        let crossplatform_dependencies =
            serde_json::to_vec(sdk.crossplatform_dependencies.as_ref()).map_err(|source| {
                FingerprintError::Serialize {
                    name: "SdkSnapshot.crossplatform_dependencies",
                    source,
                }
            })?;
        builder.add_value("crossplatform_dependencies", &crossplatform_dependencies);

        for relative in [
            "ets/oh-uni-package.json",
            "native/oh-uni-package.json",
            "toolchains/oh-uni-package.json",
            "js/oh-uni-package.json",
            "previewer/oh-uni-package.json",
            "ets/build-tools/ets-loader/package.json",
            "js/build-tools/js-loader/package.json",
        ] {
            builder.add_file_if_present(&sdk.sdk_root.join(relative))?;
        }

        for schema in [
            crate::sdk_schemas::SdkSchemaKind::App,
            crate::sdk_schemas::SdkSchemaKind::Module,
            crate::sdk_schemas::SdkSchemaKind::Page,
            crate::sdk_schemas::SdkSchemaKind::Form,
            crate::sdk_schemas::SdkSchemaKind::RouterMap,
            crate::sdk_schemas::SdkSchemaKind::ShareConfig,
            crate::sdk_schemas::SdkSchemaKind::AppStartup,
            crate::sdk_schemas::SdkSchemaKind::HarStartup,
            crate::sdk_schemas::SdkSchemaKind::HspStartup,
            crate::sdk_schemas::SdkSchemaKind::Syscap,
            crate::sdk_schemas::SdkSchemaKind::Pac,
            crate::sdk_schemas::SdkSchemaKind::Shortcuts,
            crate::sdk_schemas::SdkSchemaKind::InsightIntent,
        ] {
            if let Some(path) = sdk.schema_path(schema) {
                builder.add_file_if_present(path.as_path())?;
            }
        }

        Ok(builder.finish())
    }
}

#[derive(Debug, Default)]
struct ModuleInputPaths {
    sources: BTreeSet<PathBuf>,
    resources: BTreeSet<PathBuf>,
    dependencies: BTreeSet<PathBuf>,
}

#[derive(Debug)]
struct ProjectFingerprintInventory<'a> {
    project: &'a ProjectSnapshot,
    source_store: &'a SourceStore,
    evaluated_model: Option<&'a EvaluatedProjectModel>,
    paths: FingerprintPathInventory,
}

impl<'a> ProjectFingerprintInventory<'a> {
    fn new(
        project: &'a ProjectSnapshot,
        source_store: &'a SourceStore,
        evaluated_model: Option<&'a EvaluatedProjectModel>,
    ) -> Self {
        Self {
            project,
            source_store,
            evaluated_model,
            paths: FingerprintPathInventory::default(),
        }
    }

    fn build(mut self) -> Result<ProjectFingerprintOutput, FingerprintError> {
        let mut paths_by_module = BTreeMap::new();
        for module_name in &self.project.module_order {
            paths_by_module.insert(module_name.clone(), self.module_paths(module_name)?);
        }

        let all_paths = paths_by_module
            .values()
            .flat_map(|paths| {
                paths
                    .sources
                    .iter()
                    .chain(paths.resources.iter())
                    .chain(paths.dependencies.iter())
            })
            .cloned()
            .collect::<BTreeSet<_>>();
        let evaluated_manifest_fingerprints =
            Self::build_evaluated_manifest_fingerprints(self.evaluated_model)?;
        let content = ProjectContentFingerprints::read(
            all_paths,
            self.source_store,
            &evaluated_manifest_fingerprints,
        )?;

        let mut global_sources = FingerprintBuilder::new("sources", &self.project.root);
        let mut global_resources = FingerprintBuilder::new("resources", &self.project.root);
        let mut modules = BTreeMap::new();
        for (module_name, paths) in paths_by_module {
            let mut source_builder = FingerprintBuilder::new("module_sources", &self.project.root);
            let mut resource_builder =
                FingerprintBuilder::new("module_resources", &self.project.root);
            let mut dependency_builder =
                FingerprintBuilder::new("module_dependencies", &self.project.root);

            content.add_all(&mut source_builder, &paths.sources);
            content.add_all(&mut resource_builder, &paths.resources);
            content.add_all(&mut dependency_builder, &paths.dependencies);
            content.add_all(&mut global_sources, &paths.sources);
            content.add_all(&mut global_resources, &paths.resources);

            modules.insert(
                module_name,
                ModuleInputFingerprints {
                    sources: source_builder.finish(),
                    resources: resource_builder.finish(),
                    dependencies: dependency_builder.finish(),
                },
            );
        }

        Ok(ProjectFingerprintOutput {
            sources: global_sources.finish(),
            resources: global_resources.finish(),
            modules,
        })
    }

    fn module_paths(&mut self, module_name: &str) -> Result<ModuleInputPaths, FingerprintError> {
        let Some(module) = self.project.modules.get(module_name).cloned() else {
            return Ok(ModuleInputPaths::default());
        };
        let mut paths = ModuleInputPaths::default();
        let mut source_roots = vec![module.root.clone()];
        self.paths
            .add_resource_roots(&mut paths.resources, &module.resource_roots)?;
        if let Some(package_path) = &module.package_path {
            paths.dependencies.insert(package_path.clone());
        }
        if let Some(module_json_path) = &module.module_json_path {
            paths.dependencies.insert(module_json_path.clone());
        }
        let module_build_profile = module.root.join("build-profile.json5");
        if module_build_profile.is_file() {
            paths.dependencies.insert(module_build_profile);
        }

        let project_layout = ProjectPathLayout::new(&self.project.root);
        for path in [
            self.project.root.join("oh-package.json5"),
            self.project.root.join("oh-package-lock.json5"),
            self.project.root.join("build-profile.json5"),
            project_layout.app_scope_app_json5(),
        ] {
            if path.is_file() {
                paths.dependencies.insert(path);
            }
        }

        if let Some(graph) = self.project.dependency_graphs.get(module_name).cloned() {
            for node in graph.nodes.values() {
                let Some(package_root) = node.package_root.as_ref() else {
                    continue;
                };
                for manifest in [
                    package_root.join("oh-package.json5"),
                    package_root.join("src").join("main").join("module.json5"),
                    package_root.join("src").join("main").join("module.json"),
                ] {
                    if manifest.is_file() {
                        paths.dependencies.insert(manifest);
                    }
                }
                if matches!(
                    node.node_type,
                    DependencyNodeType::SourceHar
                        | DependencyNodeType::OhpmSource
                        | DependencyNodeType::IntegratedHsp
                        | DependencyNodeType::NativeSo
                ) {
                    source_roots.push(package_root.clone());
                }
                if matches!(
                    node.node_type,
                    DependencyNodeType::SourceHar
                        | DependencyNodeType::SharedHsp
                        | DependencyNodeType::IntegratedHsp
                ) {
                    self.paths.add_resource_roots(
                        &mut paths.resources,
                        &[package_root.join("src").join("main").join("resources")],
                    )?;
                }
            }
        }

        paths.sources.extend(
            self.source_store
                .input_files(&source_roots)
                .into_iter()
                .map(|file| file.path.clone()),
        );
        let app_scope_resources = project_layout.app_scope_resources();
        self.paths
            .add_resource_roots(&mut paths.resources, &[app_scope_resources])?;
        Ok(paths)
    }

    fn build_evaluated_manifest_fingerprints(
        evaluated_model: Option<&EvaluatedProjectModel>,
    ) -> Result<FxHashMap<PathBuf, Fingerprint>, FingerprintError> {
        let mut map = FxHashMap::default();
        let Some(model) = evaluated_model else {
            return Ok(map);
        };
        let hash_json = |name: &'static str, value: &serde_json::Value| {
            serde_json::to_vec(value)
                .map(|bytes| Fingerprint::of_bytes(&bytes))
                .map_err(|source| FingerprintError::Serialize { name, source })
        };
        let root = &model.config.project_root;
        map.insert(
            lexical_normalize(&root.join("build-profile.json5")),
            hash_json("project_build_profile", &model.project_build_profile)?,
        );
        map.insert(
            lexical_normalize(&ProjectPathLayout::new(root).app_scope_app_json5()),
            hash_json("app_json", &model.app_json)?,
        );
        if let (Some(path), Some(value)) = (
            model.root_package_path.as_ref(),
            model.root_package_json.as_ref(),
        ) {
            map.insert(
                lexical_normalize(path),
                hash_json("root_package_json", value)?,
            );
        }
        for module in &model.modules {
            if let Some(value) = module.build_profile.as_ref() {
                map.insert(
                    lexical_normalize(&module.build_profile_path),
                    hash_json("module_build_profile", value)?,
                );
            }
            if let (Some(path), Some(value)) = (
                module.module_json_path.as_ref(),
                module.module_json.as_ref(),
            ) {
                map.insert(lexical_normalize(path), hash_json("module_json", value)?);
            }
            if let (Some(path), Some(value)) =
                (module.package_path.as_ref(), module.package_json.as_ref())
            {
                map.insert(
                    lexical_normalize(path),
                    hash_json("module_package_json", value)?,
                );
            }
        }
        Ok(map)
    }
}

/// Sorted filesystem path snapshots reused by every module fingerprint.
///
/// A large workspace often exposes the same source HAR roots through dozens
/// of host-module graphs. The first lookup freezes the directory contents for
/// this build session; later lookups reuse the immutable list instead of
/// walking the same tree again.
#[derive(Debug, Default)]
struct FingerprintPathInventory {
    files_by_root: FxHashMap<PathBuf, Arc<[PathBuf]>>,
}

impl FingerprintPathInventory {
    fn named_files_under(
        &mut self,
        root: &Path,
        name: &str,
    ) -> Result<Vec<PathBuf>, FingerprintError> {
        Ok(self
            .files_under(root)?
            .iter()
            .filter(|path| path.file_name().and_then(|value| value.to_str()) == Some(name))
            .cloned()
            .collect())
    }

    fn add_resource_roots(
        &mut self,
        output: &mut BTreeSet<PathBuf>,
        roots: &[PathBuf],
    ) -> Result<(), FingerprintError> {
        for root in roots {
            output.extend(self.files_under(root)?.iter().cloned());
        }
        Ok(())
    }

    fn files_under(&mut self, root: &Path) -> Result<Arc<[PathBuf]>, FingerprintError> {
        if let Some(files) = self.files_by_root.get(root) {
            return Ok(Arc::clone(files));
        }
        if !root.is_dir() {
            let files = Arc::from([]);
            self.files_by_root
                .insert(root.to_path_buf(), Arc::clone(&files));
            return Ok(files);
        }
        let mut files = Vec::new();
        for entry in walkdir::WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| !Self::is_generated_or_external_dir(entry.path(), root))
        {
            let entry = entry.map_err(|error| FingerprintError::Walk {
                path: error
                    .path()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| root.to_path_buf()),
                message: error.to_string(),
            })?;
            if entry.file_type().is_file() {
                files.push(entry.path().to_path_buf());
            }
        }
        files.sort();
        let files = Arc::from(files);
        self.files_by_root
            .insert(root.to_path_buf(), Arc::clone(&files));
        Ok(files)
    }

    fn is_generated_or_external_dir(path: &Path, root: &Path) -> bool {
        if path == root {
            return false;
        }
        matches!(
            path.file_name().and_then(|value| value.to_str()),
            Some(".git" | "build" | "out" | "node_modules")
        )
    }
}

#[derive(Debug)]
struct ProjectContentFingerprints {
    files: BTreeMap<PathBuf, Fingerprint>,
}

impl ProjectContentFingerprints {
    fn read(
        paths: BTreeSet<PathBuf>,
        sources: &SourceStore,
        in_memory_manifests: &FxHashMap<PathBuf, Fingerprint>,
    ) -> Result<Self, FingerprintError> {
        let paths = paths.into_iter().collect::<Vec<_>>();
        let results = paths
            .par_iter()
            .map(|path| {
                let normalized = lexical_normalize(path);
                let fingerprint = if let Some(fp) = in_memory_manifests.get(&normalized) {
                    Ok(fp.clone())
                } else if let Some(file) = sources.source_by_path(path) {
                    file.cached_content()
                        .map(|content| match content {
                            SourceContent::Text(text) => Fingerprint::of_bytes(text.as_bytes()),
                            SourceContent::Bytes(bytes) => Fingerprint::of_bytes(&bytes),
                        })
                        .map_err(std::io::Error::other)
                } else {
                    Fingerprint::of_file(path)
                };
                fingerprint
                    .map(|fingerprint| (path.clone(), fingerprint))
                    .map_err(|source| FingerprintError::Io {
                        path: path.clone(),
                        source,
                    })
            })
            .collect::<Vec<_>>();
        let mut files = BTreeMap::new();
        for result in results {
            let (path, fingerprint) = result?;
            files.insert(path, fingerprint);
        }
        Ok(Self { files })
    }

    fn add_all(&self, builder: &mut FingerprintBuilder, paths: &BTreeSet<PathBuf>) {
        for path in paths {
            if let Some(fingerprint) = self.files.get(path) {
                builder.add_file_fingerprint(path, fingerprint);
            }
        }
    }
}

#[derive(Debug)]
struct ProjectFingerprintOutput {
    sources: Fingerprint,
    resources: Fingerprint,
    modules: BTreeMap<String, ModuleInputFingerprints>,
}

/// Builder for deterministic, typed fingerprint inputs.
#[derive(Debug)]
pub struct FingerprintBuilder {
    base: PathBuf,
    hasher: Sha256,
    entries: usize,
}

impl FingerprintBuilder {
    /// Create a builder for one logical fingerprint kind.
    pub fn new(kind: &'static str, base: &Path) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"arkdown:fingerprint:v1");
        hasher.update([0]);
        hasher.update(kind.as_bytes());
        hasher.update([0]);
        Self {
            base: lexical_normalize(base),
            hasher,
            entries: 0,
        }
    }

    /// Add a structured value to the fingerprint.
    pub fn add_value(&mut self, name: &'static str, value: &[u8]) {
        self.hasher.update(b"value");
        self.hasher.update([0]);
        self.hasher.update(name.as_bytes());
        self.hasher.update([0]);
        self.hasher.update((value.len() as u64).to_le_bytes());
        self.hasher.update([0]);
        self.hasher.update(value);
        self.hasher.update([0xff]);
        self.entries += 1;
    }

    /// Add a file path and content to the fingerprint.
    pub fn add_file(&mut self, path: &Path) -> Result<(), FingerprintError> {
        let normalized = lexical_normalize(path);
        let data = std::fs::read(&normalized).map_err(|source| FingerprintError::Io {
            path: normalized.clone(),
            source,
        })?;
        let key = self.path_key(&normalized);
        self.hasher.update(b"file");
        self.hasher.update([0]);
        self.hasher.update(key.as_bytes());
        self.hasher.update([0]);
        self.hasher.update((data.len() as u64).to_le_bytes());
        self.hasher.update([0]);
        self.hasher.update(&data);
        self.hasher.update([0xff]);
        self.entries += 1;
        Ok(())
    }

    pub(crate) fn add_file_fingerprint(&mut self, path: &Path, fingerprint: &Fingerprint) {
        let normalized = lexical_normalize(path);
        let key = self.path_key(&normalized);
        self.hasher.update(b"file_fingerprint");
        self.hasher.update([0]);
        self.hasher.update(key.as_bytes());
        self.hasher.update([0]);
        self.hasher.update(fingerprint.0);
        self.hasher.update([0xff]);
        self.entries += 1;
    }

    fn add_file_if_present(&mut self, path: &Path) -> Result<(), FingerprintError> {
        if path.is_file() {
            self.add_file(path)?;
        }
        Ok(())
    }

    fn path_key(&self, path: &Path) -> String {
        path.strip_prefix(&self.base)
            .map(ArtifactPathSerializer::rel_to_slash)
            .unwrap_or_else(|_| ArtifactPathSerializer::rel_to_slash(path))
    }

    /// Finish the builder.
    pub fn finish(mut self) -> Fingerprint {
        if self.entries == 0 {
            self.hasher.update(b"empty");
        }
        let result = self.hasher.finalize();
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&result);
        Fingerprint(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::FingerprintPathInventory;

    #[test]
    fn path_inventory_freezes_one_sorted_walk_per_session_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("src");
        std::fs::create_dir_all(&root).expect("source root");
        std::fs::write(root.join("b.ets"), "b").expect("b source");
        std::fs::write(root.join("a.ets"), "a").expect("a source");

        let mut inventory = FingerprintPathInventory::default();
        let first = inventory.files_under(&root).expect("first inventory");
        assert_eq!(first.as_ref(), &[root.join("a.ets"), root.join("b.ets")]);

        std::fs::write(root.join("c.ets"), "c").expect("late source");
        let reused = inventory.files_under(&root).expect("reused inventory");
        assert_eq!(reused.as_ref(), first.as_ref());
    }
}
