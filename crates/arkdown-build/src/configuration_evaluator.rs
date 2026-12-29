//! Two-phase Hvigor configuration evaluator.
//!
//! Coordinates:
//! 1. Single-read startup snapshot via [`RawProjectSnapshot`].
//! 2. Zero-Node OXC AST fast-path classification via [`HvigorScriptClassifier`].
//! 3. Dynamic Rolldown TypeScript bundling ([`HvigorScriptBundler`]) and single
//!    Node.js V8 lifecycle evaluation (`hvigorconfig.*` -> `configEvaluated` ->
//!    deferred active-module bundling in the same isolate -> `nodesInitialized`
//!    -> root/submodule `hvigorfile.*` + `plugins` + 3-tier `afterNodeEvaluate`
//!    -> `nodesEvaluated`), communicating via dedicated temporary JSON files so
//!    user `console.log` output can never corrupt IPC and invoking Node via a
//!    temporary `.cjs` file to stay well under Windows' 32K command-line limit.
//! 4. Rust-owned invariant verification, signing/appOpt override merging, and
//!    SDK discovery via [`EvaluatedProjectModel::resolve`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use arkdown::HvigorScriptBundler;
use arkdown_config::build_profile::parse_api_version;
use arkdown_config::sdk::{discover_sdk_with_selection, SdkSelection};
use arkdown_config::{
    EvaluatedCompilePlugin, EvaluatedModuleProfile, EvaluatedProjectModel, EvaluatedProjectOptions,
    HvigorEvaluationDelta, HvigorEvaluationMode, HvigorPropertiesLoader, HvigorScriptClassifier,
    HvigorSdkCache, RawModuleSnapshot, RawProjectOhosOverrides, RawProjectSnapshot,
    ScriptFingerprintRecorder,
};
use arkdown_core::{BuildMode, OutputTarget};
use arkdown_session::{HvigorSdkDetailsInventory, HvigorSdkDetailsRequest};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::check::CheckRequest;
use crate::request::{BuildAction, BuildRequest, HvigorRuntimeProperties};

const HVIGOR_EVAL_HOST_JS: &str = include_str!("hvigor_eval_host.js");
static RESUME_SENTINEL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Typed request accepted by [`ProjectConfigurationEvaluator`].
#[derive(Debug, Clone)]
pub struct ConfigurationEvaluationRequest {
    pub project_root: PathBuf,
    pub action: BuildAction,
    pub mode: BuildMode,
    pub target: OutputTarget,
    pub target_name: String,
    pub product: Option<String>,
    pub module: Option<String>,
    pub requested_module_filter: Option<String>,
    pub requested_build_target_name: Option<String>,
    pub node_executable: PathBuf,
    pub hvigor_user_home: Option<PathBuf>,
    pub hvigor_cache_dir: Option<PathBuf>,
    pub extra_params: BTreeMap<String, String>,
    pub debug_line: bool,
    pub daemon: bool,
    pub analyze: String,
}

impl ConfigurationEvaluationRequest {
    /// Construct from a typed [`BuildRequest`], populating standard Hvigor
    /// `extParams` strictly from typed request fields.
    pub fn from_build_request(project_root: PathBuf, request: &BuildRequest) -> Result<Self> {
        let mode = request.build_mode();
        let target = request.output_target()?;
        let mut extra_params = BTreeMap::new();
        extra_params.insert("buildMode".to_string(), mode.as_str().to_string());
        if let Some(product) = request.product.as_ref() {
            extra_params.insert("product".to_string(), product.clone());
        }
        if let Some(module) = Self::format_module_param(
            request.module.as_deref(),
            request.build_target_name.as_deref(),
        ) {
            extra_params.insert("module".to_string(), module);
        }
        if request.debug_line {
            extra_params.insert("debugLine".to_string(), "true".to_string());
        }
        if let Some(build_version) = request.build_version.as_ref() {
            extra_params.insert("buildVersion".to_string(), build_version.clone());
        }
        if request.ohos_debug_asan {
            extra_params.insert("ohos-debug-asan".to_string(), "true".to_string());
        }
        if request.ohos_enable_hwasan {
            extra_params.insert("ohos-enable-hwasan".to_string(), "true".to_string());
        }
        if request.ohos_enable_tsan {
            extra_params.insert("ohos-enable-tsan".to_string(), "true".to_string());
        }
        if request.ohos_enable_ubsan {
            extra_params.insert("ohos-enable-ubsan".to_string(), "true".to_string());
        }
        if request.ohos_enable_binxo {
            extra_params.insert("ohos-enable-binxo".to_string(), "true".to_string());
        }
        if let Some(coverage) = request.ohos_test_coverage {
            extra_params.insert("ohos-test-coverage".to_string(), coverage.to_string());
        }
        if let Some(scope) = request.scope.as_ref() {
            extra_params.insert("scope".to_string(), scope.clone());
        }
        if let Some(filter) = request.coverage_path_filter.as_ref() {
            extra_params.insert("coveragePathFilter".to_string(), filter.clone());
        }
        if let Some(coverage_mode) = request.coverage_mode.as_ref() {
            extra_params.insert("coverageMode".to_string(), coverage_mode.clone());
        }
        if let Some(replace_page) = request.unit_test_replace_page.as_ref() {
            extra_params.insert("unit.test.replace.page".to_string(), replace_page.clone());
        }
        if let Some(param_file) = request.parameter_file_override.as_ref() {
            extra_params.insert(
                "parameterFile".to_string(),
                param_file.display().to_string(),
            );
        }

        let analyze = match request.analyze {
            crate::request::AnalyzeModeChoice::Normal => "normal",
            crate::request::AnalyzeModeChoice::Verbose => "advanced",
            crate::request::AnalyzeModeChoice::False => "false",
            crate::request::AnalyzeModeChoice::Trace => "ultrafine",
        }
        .to_string();

        Ok(Self {
            project_root,
            action: request.action,
            mode,
            target,
            target_name: request.target.clone(),
            product: request.product.clone(),
            module: None,
            requested_module_filter: request.module.clone(),
            requested_build_target_name: request.build_target_name.clone(),
            node_executable: request.resolved_node_executable(),
            hvigor_user_home: None,
            hvigor_cache_dir: request.hvigor_cache_dir.clone(),
            extra_params,
            debug_line: request.debug_line,
            daemon: request.hvigor_properties.daemon,
            analyze,
        })
    }

    /// Construct from a typed [`CheckRequest`].
    pub fn from_check_request(project_root: PathBuf, request: &CheckRequest) -> Result<Self> {
        let target = match request.target.as_str() {
            "hap" => OutputTarget::Hap,
            "hsp" => OutputTarget::Hsp,
            "har" => OutputTarget::Har,
            name => {
                anyhow::bail!("unsupported check target '{name}'; expected 'hap', 'hsp', or 'har'")
            }
        };
        let mode = BuildMode::from_name(&request.mode);
        let mut extra_params = BTreeMap::new();
        extra_params.insert("buildMode".to_string(), mode.as_str().to_string());
        if let Some(product) = request.product.as_ref() {
            extra_params.insert("product".to_string(), product.clone());
        }
        if let Some(module) = Self::format_module_param(
            request.module.as_deref(),
            request.build_target_name.as_deref(),
        ) {
            extra_params.insert("module".to_string(), module);
        }

        Ok(Self {
            project_root,
            action: BuildAction::Assemble,
            mode,
            target,
            target_name: request.target.clone(),
            product: request.product.clone(),
            module: None,
            requested_module_filter: request.module.clone(),
            requested_build_target_name: request.build_target_name.clone(),
            node_executable: request.resolved_node_executable(),
            hvigor_user_home: None,
            hvigor_cache_dir: None,
            extra_params,
            debug_line: false,
            daemon: false,
            analyze: "normal".to_string(),
        })
    }

    fn format_module_param(module: Option<&str>, target_name: Option<&str>) -> Option<String> {
        let module = module?;
        match target_name {
            Some(target) if !target.is_empty() => Some(format!("{module}@{target}")),
            _ => Some(module.to_string()),
        }
    }
}

/// Owns the two-phase Hvigor configuration evaluation lifecycle.
pub struct ProjectConfigurationEvaluator {
    request: ConfigurationEvaluationRequest,
}

impl ProjectConfigurationEvaluator {
    pub fn new(request: ConfigurationEvaluationRequest) -> Self {
        Self { request }
    }

    /// Evaluate project configuration asynchronously (used by [`crate::BuildService`]).
    pub async fn evaluate(self) -> Result<EvaluatedProjectModel> {
        let raw = RawProjectSnapshot::load_with_product(
            &self.request.project_root,
            self.request.product.as_deref(),
        )
        .map_err(|error| anyhow::anyhow!("{error}"))?;

        if HvigorScriptClassifier::classify(&raw) == HvigorEvaluationMode::FastPath {
            tracing::debug!(
                project = %raw.project_root.display(),
                "Hvigor configuration fast-path matched (skipping Node.js)"
            );
            return self.resolve_fast_path(&raw);
        }

        tracing::debug!(
            project = %raw.project_root.display(),
            "Hvigor configuration requires dynamic evaluation"
        );
        self.evaluate_dynamic(raw).await
    }

    /// Synchronous evaluation bridge safe both outside Tokio and inside
    /// `tokio::task::spawn_blocking` (used by [`crate::check::CheckApplication`]).
    pub fn evaluate_blocking(self) -> Result<EvaluatedProjectModel> {
        let raw = RawProjectSnapshot::load_with_product(
            &self.request.project_root,
            self.request.product.as_deref(),
        )
        .map_err(|error| anyhow::anyhow!("{error}"))?;

        if HvigorScriptClassifier::classify(&raw) == HvigorEvaluationMode::FastPath {
            return self.resolve_fast_path(&raw);
        }

        let work = move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("failed to build Tokio runtime for Hvigor configuration evaluation")?;
            runtime.block_on(self.evaluate_dynamic(raw))
        };

        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::spawn(work)
                .join()
                .map_err(|_| anyhow::anyhow!("Hvigor configuration evaluator thread panicked"))?
        } else {
            work()
        }
    }

    fn resolve_fast_path(&self, raw: &RawProjectSnapshot) -> Result<EvaluatedProjectModel> {
        let delta = HvigorEvaluationDelta::fast_path(raw);
        EvaluatedProjectModel::resolve(
            raw,
            delta,
            EvaluatedProjectOptions {
                mode: self.request.mode.clone(),
                target: self.request.target.clone(),
                product_name: self.request.product.as_deref(),
                module_name: self.request.module.as_deref(),
                evaluation_mode: HvigorEvaluationMode::FastPath,
            },
        )
        .map_err(|error| anyhow::anyhow!("{error}"))
    }

    async fn evaluate_dynamic(self, raw: RawProjectSnapshot) -> Result<EvaluatedProjectModel> {
        let mut all_bundled_files: BTreeSet<PathBuf> = BTreeSet::new();
        let mut script_fingerprints: BTreeMap<PathBuf, [u8; 32]> =
            raw.hvigor_config_fingerprints.clone();
        for cfg_file in &raw.hvigor_config_files {
            all_bundled_files.insert(arkdown_path::lexical_normalize(cfg_file));
        }

        let mut hvigorconfig_scripts = Vec::with_capacity(raw.hvigorconfig_scripts.len());
        for (path, source) in &raw.hvigorconfig_scripts {
            ScriptFingerprintRecorder::record_in_memory(&mut script_fingerprints, path, source);
            let bundled = HvigorScriptBundler::new(path)
                .bundle()
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            all_bundled_files.extend(bundled.bundled_files.iter().cloned());
            script_fingerprints.extend(bundled.bundled_file_hashes);
            hvigorconfig_scripts.push(HostBundledScript {
                path: path.clone(),
                code: bundled.code,
            });
        }

        let root_hvigorfile = match raw.root_hvigorfile_script.as_ref() {
            Some((path, source)) => {
                ScriptFingerprintRecorder::record_in_memory(&mut script_fingerprints, path, source);
                let bundled = HvigorScriptBundler::new(path)
                    .bundle()
                    .await
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
                all_bundled_files.extend(bundled.bundled_files.iter().cloned());
                script_fingerprints.extend(bundled.bundled_file_hashes);
                Some(HostBundledScript {
                    path: path.clone(),
                    code: bundled.code,
                })
            }
            None => None,
        };

        // Key snapshots strictly by normalized module root path so
        // `excludeNodeByName('entry')` + `includeNode('entry', './entry_v2')`
        // never collides with the replaced directory's snapshot.
        let mut initial_raw_modules_by_root: BTreeMap<PathBuf, RawModuleSnapshot> = BTreeMap::new();
        for module in &raw.modules {
            initial_raw_modules_by_root.insert(
                arkdown_path::lexical_normalize(&module.root),
                module.clone(),
            );
        }

        let mut snapshots_by_root: BTreeMap<PathBuf, RawModuleSnapshot> = BTreeMap::new();
        let mut host_modules = Vec::new();
        // When `hvigorconfig.*` scripts are present, defer module bundling until
        // after `configEvaluated` so excluded modules (including broken ones)
        // are never bundled and `hvigorconfig.*` executes exactly once in a
        // single Node.js V8 isolate.
        if raw.hvigorconfig_scripts.is_empty() {
            host_modules.reserve(raw.modules.len());
            for module in &raw.modules {
                let hvigorfile = Self::bundle_module_script(
                    module,
                    &mut all_bundled_files,
                    &mut script_fingerprints,
                )
                .await?;
                host_modules.push(HostModuleInput::from_snapshot(module, hvigorfile));
                snapshots_by_root.insert(
                    arkdown_path::lexical_normalize(&module.root),
                    module.clone(),
                );
            }
        }

        let (sdk_details, sdk_details_error) = self.probe_sdk_details(&raw);
        let project_name = raw
            .project_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("project")
            .to_string();
        let command_entry_tasks = Self::command_entry_tasks(
            &self.request.target_name,
            &self.request.target,
            self.request.action,
        );
        let module_build_root_name = Self::module_build_root_name(&self.request.target);
        let hvigor_user_home = self
            .request
            .hvigor_user_home
            .clone()
            .or_else(HvigorPropertiesLoader::user_home_dir)
            .unwrap_or_default();
        let hvigor_cache_dir = self
            .request
            .hvigor_cache_dir
            .clone()
            .unwrap_or_else(|| raw.project_root.join(".hvigor"));
        let resume_sentinel = Self::next_resume_sentinel();

        let host_input = HostEvaluationInput {
            project_root: raw.project_root.clone(),
            project_name,
            build_mode: self.request.mode.as_str().to_string(),
            selected_product_name: self.request.product.clone(),
            requested_module_filter: self
                .request
                .requested_module_filter
                .clone()
                .or_else(|| self.request.module.clone()),
            requested_build_target_name: self.request.requested_build_target_name.clone(),
            command_entry_tasks,
            module_build_root_name: module_build_root_name.to_string(),
            hvigor_user_home,
            hvigor_cache_dir,
            ext_params: self.request.extra_params.clone(),
            properties: raw.hvigor_properties.clone(),
            explicit_properties: raw.explicit_hvigor_properties.clone(),
            start_params: HostStartParams {
                daemon: self.request.daemon,
                analyze: self.request.analyze.clone(),
                parallel: true,
                incremental: true,
                log_level: "info".to_string(),
                type_check: false,
                optimization_strategy: "memory".to_string(),
                hot_compile: self.request.action.is_watch_hot_reload(),
                hot_reload_build: matches!(self.request.action, BuildAction::HotReloadBuild),
            },
            debug_line: self.request.debug_line,
            sdk_details,
            sdk_details_error,
            project_build_profile: raw.project_build_profile.clone(),
            app_json: raw.app_json.clone(),
            root_package_json: raw.root_package_value.clone(),
            hvigorconfig_scripts,
            root_hvigorfile,
            modules: host_modules,
            resume_sentinel: resume_sentinel.clone(),
        };

        let response = self
            .invoke_node_host_single_isolate(
                &raw,
                &host_input,
                &resume_sentinel,
                &initial_raw_modules_by_root,
                &mut snapshots_by_root,
                &mut all_bundled_files,
                &mut script_fingerprints,
            )
            .await?;

        let mut script_files = all_bundled_files;
        for file in response.script_files {
            script_files.insert(arkdown_path::lexical_normalize(&file));
        }

        let mut evaluated_modules = Vec::with_capacity(response.modules.len());
        for host_mod in response.modules {
            let root = arkdown_path::lexical_normalize(&host_mod.root);
            let base_snap = snapshots_by_root.get(&root);
            let build_profile_path = base_snap
                .map(|s| s.build_profile_path.clone())
                .unwrap_or_else(|| root.join("build-profile.json5"));
            let module_json_path =
                base_snap
                    .and_then(|s| s.module_json_path.clone())
                    .or_else(|| {
                        host_mod
                            .module_json
                            .as_ref()
                            .map(|_| root.join("src").join("main").join("module.json5"))
                    });
            let package_path = base_snap.and_then(|s| s.package_path.clone()).or_else(|| {
                host_mod
                    .package_json
                    .as_ref()
                    .map(|_| root.join("oh-package.json5"))
            });
            evaluated_modules.push(EvaluatedModuleProfile {
                name: host_mod.name,
                declared_src_path: host_mod.declared_src_path,
                root,
                build_profile: host_mod.build_profile,
                build_profile_path,
                module_json: host_mod.module_json,
                module_json_path,
                ohos_test_module_json: base_snap.and_then(|s| s.ohos_test_module_json.clone()),
                syscap: base_snap.and_then(|s| s.syscap.clone()),
                package_json: host_mod.package_json,
                package_path,
                build_option_override: host_mod.build_option_override,
            });
        }

        let compile_plugins = response
            .compile_plugins
            .into_iter()
            .map(|plugin| EvaluatedCompilePlugin {
                file: arkdown_path::lexical_normalize(&plugin.file),
                module_name: plugin.module_name,
                module_root: arkdown_path::lexical_normalize(&plugin.module_root),
                target_name: plugin.target_name,
            })
            .collect();

        let delta = HvigorEvaluationDelta {
            project_build_profile: response
                .project_build_profile
                .unwrap_or_else(|| raw.project_build_profile.clone()),
            app_json: response.app_json.unwrap_or_else(|| raw.app_json.clone()),
            root_package_json: response.root_package_json,
            project_overrides: response.project_overrides.unwrap_or_default(),
            modules: evaluated_modules,
            compile_plugins,
            properties: response
                .properties
                .unwrap_or_else(|| raw.hvigor_properties.clone()),
            explicit_properties: response
                .explicit_properties
                .unwrap_or_else(|| raw.explicit_hvigor_properties.clone()),
            script_files,
            script_fingerprints,
            env_reads: response.env_reads,
            env_writes: response.env_writes,
        };

        EvaluatedProjectModel::resolve(
            &raw,
            delta,
            EvaluatedProjectOptions {
                mode: self.request.mode.clone(),
                target: self.request.target.clone(),
                product_name: self.request.product.as_deref(),
                module_name: self.request.module.as_deref(),
                evaluation_mode: HvigorEvaluationMode::Dynamic,
            },
        )
        .map_err(|error| anyhow::anyhow!("{error}"))
    }

    #[allow(clippy::too_many_arguments)]
    async fn invoke_node_host_single_isolate(
        &self,
        raw: &RawProjectSnapshot,
        payload: &HostEvaluationInput,
        resume_sentinel: &str,
        initial_raw_modules_by_root: &BTreeMap<PathBuf, RawModuleSnapshot>,
        snapshots_by_root: &mut BTreeMap<PathBuf, RawModuleSnapshot>,
        all_bundled_files: &mut BTreeSet<PathBuf>,
        script_fingerprints: &mut BTreeMap<PathBuf, [u8; 32]>,
    ) -> Result<HostEvaluationResponse> {
        // Write the embedded host to a temporary `.cjs` script file instead of
        // passing `-e <60KB>` so Windows `CreateProcessW`'s 32K command-line
        // length limit is never exceeded.
        let host_script_file = tempfile::Builder::new()
            .prefix("arkdown-hvigor-eval-host-")
            .suffix(".cjs")
            .tempfile()
            .context("failed to create temporary Hvigor evaluation host script")?;
        fs_err::write(host_script_file.path(), HVIGOR_EVAL_HOST_JS)?;

        let input_file = tempfile::NamedTempFile::new()
            .context("failed to create temporary Hvigor evaluation input file")?;
        let output_file = tempfile::NamedTempFile::new()
            .context("failed to create temporary Hvigor evaluation response file")?;
        let resume_file = tempfile::NamedTempFile::new()
            .context("failed to create temporary Hvigor module resume file")?;

        let serialized = serde_json::to_vec(payload)
            .context("failed to serialize Hvigor configuration evaluation request")?;
        fs_err::write(input_file.path(), &serialized)?;

        let host_script_path = host_script_file.path().to_path_buf();
        let input_path = input_file.path().to_path_buf();
        let output_path = output_file.path().to_path_buf();
        let resume_path = resume_file.path().to_path_buf();
        let node_executable = self.request.node_executable.clone();
        let cwd = raw.project_root.clone();

        let mut child = tokio::process::Command::new(&node_executable)
            .arg(&host_script_path)
            .arg(&input_path)
            .arg(&output_path)
            .arg(&resume_path)
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                format!(
                    "failed to spawn Node.js ({}) for Hvigor configuration evaluation",
                    node_executable.display()
                )
            })?;

        let mut child_stdin = child.stdin.take();
        let child_stdout = child
            .stdout
            .take()
            .context("Node.js evaluation host stdout was not piped")?;
        let child_stderr = child
            .stderr
            .take()
            .context("Node.js evaluation host stderr was not piped")?;

        let stdout_task = tokio::spawn(async move {
            let mut reader = BufReader::new(child_stdout);
            let mut collected = String::new();
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                collected.push_str(&line);
                line.clear();
            }
            collected
        });

        let (resume_tx, mut resume_rx) = tokio::sync::mpsc::channel::<()>(2);
        let sentinel_owned = resume_sentinel.to_string();
        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(child_stderr);
            let mut collected = String::new();
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                if let Some(idx) = line.find(&sentinel_owned) {
                    let prefix = &line[..idx];
                    if !prefix.is_empty() {
                        collected.push_str(prefix);
                        if !prefix.ends_with('\n') {
                            collected.push('\n');
                        }
                    }
                    let suffix = &line[idx + sentinel_owned.len()..];
                    let suffix_trimmed = suffix.trim_matches(['\r', '\n']);
                    if !suffix_trimmed.is_empty() {
                        collected.push_str(suffix_trimmed);
                        collected.push('\n');
                    }
                    let _ = resume_tx.send(()).await;
                } else {
                    collected.push_str(&line);
                }
                line.clear();
            }
            collected
        });

        let exit_status = loop {
            tokio::select! {
                Some(()) = resume_rx.recv() => {
                    let resume_result = Self::prepare_deferred_module_bundles(
                        raw,
                        self.request.product.as_deref(),
                        &output_path,
                        &resume_path,
                        initial_raw_modules_by_root,
                        snapshots_by_root,
                        all_bundled_files,
                        script_fingerprints,
                    ).await;
                    if let Err(error) = resume_result {
                        drop(child_stdin.take());
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return Err(error);
                    }
                    if let Some(mut stdin) = child_stdin.take() {
                        let _ = stdin.write_all(b"resume\n").await;
                        let _ = stdin.flush().await;
                        // Dropping `stdin` closes EOF cleanly so Node continues without waiting further.
                    }
                }
                status = child.wait() => {
                    break status.context("failed while waiting for Node.js evaluation host")?;
                }
            }
        };
        drop(child_stdin);

        let stdout_text = stdout_task.await.unwrap_or_default();
        let stderr_text = stderr_task.await.unwrap_or_default();

        for line in stdout_text.lines().filter(|l| !l.trim().is_empty()) {
            tracing::debug!(target: "arkdown_build::hvigor_eval", "[hvigor stdout] {line}");
        }
        for line in stderr_text.lines().filter(|l| !l.trim().is_empty()) {
            tracing::warn!(target: "arkdown_build::hvigor_eval", "[hvigor stderr] {line}");
        }

        let raw_response = fs_err::read_to_string(&output_path).unwrap_or_default();
        if raw_response.trim().is_empty() {
            anyhow::bail!(
                "ARKDOWN_HVIGOR_CONFIG_EVAL_ERROR: Node.js evaluation host exited with status {} without producing a response.\nstderr: {}",
                exit_status,
                stderr_text.trim()
            );
        }

        let parsed: HostEvaluationResponse =
            serde_json::from_str(&raw_response).with_context(|| {
                format!(
                    "failed to parse Hvigor configuration evaluation response from {}",
                    output_path.display()
                )
            })?;
        Self::forward_logs(&parsed.logs);

        if parsed.status == "error" {
            let code = parsed
                .code
                .unwrap_or_else(|| "ARKDOWN_HVIGOR_CONFIG_EVAL_ERROR".to_string());
            let message = parsed
                .message
                .unwrap_or_else(|| "Hvigor configuration evaluation failed".to_string());
            if message.starts_with(&code) {
                anyhow::bail!("{message}");
            } else {
                anyhow::bail!("{code}: {message}");
            }
        }

        if !exit_status.success() {
            anyhow::bail!(
                "ARKDOWN_HVIGOR_CONFIG_EVAL_ERROR: Node.js evaluation host exited with non-zero status {}.\nstderr: {}",
                exit_status,
                stderr_text.trim()
            );
        }

        if parsed.status != "ok" {
            anyhow::bail!(
                "ARKDOWN_HVIGOR_CONFIG_EVAL_ERROR: unexpected evaluation host status '{}'",
                parsed.status
            );
        }

        Ok(parsed)
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_deferred_module_bundles(
        raw: &RawProjectSnapshot,
        selected_product_name: Option<&str>,
        output_path: &Path,
        resume_path: &Path,
        initial_raw_modules_by_root: &BTreeMap<PathBuf, RawModuleSnapshot>,
        snapshots_by_root: &mut BTreeMap<PathBuf, RawModuleSnapshot>,
        all_bundled_files: &mut BTreeSet<PathBuf>,
        script_fingerprints: &mut BTreeMap<PathBuf, [u8; 32]>,
    ) -> Result<()> {
        let pending_text = fs_err::read_to_string(output_path).with_context(|| {
            format!(
                "failed to read deferred module request from {}",
                output_path.display()
            )
        })?;
        let pending_resp: HostEvaluationResponse = serde_json::from_str(&pending_text)
            .with_context(|| {
                format!(
                    "failed to parse deferred module request from {}",
                    output_path.display()
                )
            })?;
        if pending_resp.status != "awaiting_module_bundles" {
            anyhow::bail!(
                "ARKDOWN_HVIGOR_CONFIG_EVAL_ERROR: expected awaiting_module_bundles, got '{}'",
                pending_resp.status
            );
        }

        let mut resumed_modules = Vec::with_capacity(pending_resp.pending_included_modules.len());
        let mut bundled_roots: BTreeSet<PathBuf> = BTreeSet::new();
        for pending in pending_resp.pending_included_modules {
            let resolved_root =
                arkdown_path::lexical_normalize(&raw.project_root.join(&pending.src_path));
            if !bundled_roots.insert(resolved_root.clone()) {
                continue;
            }
            let snap = if let Some(existing) = initial_raw_modules_by_root.get(&resolved_root) {
                let mut cloned = existing.clone();
                cloned.name = pending.name;
                cloned.declared_src_path = pending.src_path;
                cloned
            } else {
                RawModuleSnapshot::load_dynamic(
                    &raw.project_root,
                    pending.name,
                    pending.src_path,
                    Some(&raw.project_build_profile),
                    selected_product_name,
                )
                .map_err(|error| anyhow::anyhow!("{error}"))?
            };
            let hvigorfile =
                Self::bundle_module_script(&snap, all_bundled_files, script_fingerprints).await?;
            resumed_modules.push(HostModuleInput::from_snapshot(&snap, hvigorfile));
            snapshots_by_root.insert(resolved_root, snap);
        }

        let encoded = serde_json::to_vec(&HostResumePayload {
            modules: resumed_modules,
        })
        .context("failed to serialize deferred module bundles")?;
        fs_err::write(resume_path, &encoded)?;
        Ok(())
    }

    async fn bundle_module_script(
        module: &RawModuleSnapshot,
        all_bundled_files: &mut BTreeSet<PathBuf>,
        script_fingerprints: &mut BTreeMap<PathBuf, [u8; 32]>,
    ) -> Result<Option<HostBundledScript>> {
        let Some((path, source)) = module.hvigorfile_script.as_ref() else {
            return Ok(None);
        };
        ScriptFingerprintRecorder::record_in_memory(script_fingerprints, path, source);
        let bundled = HvigorScriptBundler::new(path)
            .bundle()
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        all_bundled_files.extend(bundled.bundled_files.iter().cloned());
        script_fingerprints.extend(bundled.bundled_file_hashes);
        Ok(Some(HostBundledScript {
            path: path.clone(),
            code: bundled.code,
        }))
    }

    fn next_resume_sentinel() -> String {
        let seq = RESUME_SENTINEL_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("__ARKDOWN_AWAIT_MODULES_{pid}_{seq}_{nanos:x}__")
    }

    fn forward_logs(logs: &[HostLogEntry]) {
        for entry in logs {
            match entry.level.as_str() {
                "debug" => {
                    tracing::debug!(target: "arkdown_build::hvigor_eval", tag = %entry.tag, "{}", entry.message)
                }
                "warn" => {
                    tracing::warn!(target: "arkdown_build::hvigor_eval", tag = %entry.tag, "{}", entry.message)
                }
                "error" => {
                    tracing::error!(target: "arkdown_build::hvigor_eval", tag = %entry.tag, "{}", entry.message)
                }
                _ => {
                    tracing::info!(target: "arkdown_build::hvigor_eval", tag = %entry.tag, "{}", entry.message)
                }
            }
        }
    }

    fn command_entry_tasks(
        target_name: &str,
        target: &OutputTarget,
        action: BuildAction,
    ) -> Vec<String> {
        let task = match action {
            BuildAction::HotReloadBaseline
            | BuildAction::HotReload
            | BuildAction::HotReloadCompile
            | BuildAction::HotReloadBuild => "HotReloadArkTS",
            BuildAction::ColdReload => "ColdReloadArkTS",
            BuildAction::PrepareQuickfix
            | BuildAction::PackageQuickfix
            | BuildAction::SignQuickfix
            | BuildAction::AssembleQuickfix => "assembleHqf",
            BuildAction::DeviceTest => "assembleOhosTest",
            BuildAction::Assemble => match (target_name, target) {
                ("app", _) => "assembleApp",
                (_, OutputTarget::Hsp) => "assembleHsp",
                (_, OutputTarget::Har) => "assembleHar",
                (_, OutputTarget::Test) => "test",
                (_, OutputTarget::Preview) => "PreviewBuild",
                (_, OutputTarget::Hap) => "assembleHap",
            },
        };
        vec![task.to_string()]
    }

    fn module_build_root_name(target: &OutputTarget) -> &'static str {
        match target {
            OutputTarget::Test => ".test",
            OutputTarget::Preview => ".preview",
            _ => "build",
        }
    }

    fn probe_sdk_details(&self, raw: &RawProjectSnapshot) -> (HostSdkDetails, Option<String>) {
        let products = raw
            .project_build_profile
            .pointer("/app/products")
            .and_then(serde_json::Value::as_array);
        let selected_product = products.and_then(|list| {
            self.request
                .product
                .as_deref()
                .and_then(|wanted| {
                    list.iter().find(|entry| {
                        entry.get("name").and_then(serde_json::Value::as_str) == Some(wanted)
                    })
                })
                .or_else(|| list.first())
        });

        let is_ohos = selected_product
            .and_then(|p| p.get("runtimeOS"))
            .and_then(serde_json::Value::as_str)
            .map(|os| !arkdown_core::is_harmony_os(os))
            .unwrap_or(false);
        let explicit_target_api_version = selected_product
            .and_then(|p| p.get("targetSdkVersion"))
            .and_then(serde_json::Value::as_str)
            .and_then(parse_api_version);

        let hvigor_sdk_cache = HvigorSdkCache::load(&raw.project_root);
        let target_api_version = explicit_target_api_version.or_else(|| {
            hvigor_sdk_cache
                .as_ref()
                .and_then(|cache| cache.compile_api_version)
        });
        let selection = SdkSelection {
            target_api_version,
            compile_sdk_version: hvigor_sdk_cache
                .as_ref()
                .and_then(|cache| cache.toolchains_version.clone()),
            preferred_sdk_root: hvigor_sdk_cache
                .as_ref()
                .and_then(|cache| cache.preferred_sdk_root.clone()),
        };

        let empty_details = || HostSdkDetails {
            is_ohos,
            sdk_dir: PathBuf::new(),
            ets_loader_path: None,
            sdk_version: String::new(),
            ets_component_version: String::new(),
            ets_component_release_type: "Release".to_string(),
        };

        match discover_sdk_with_selection(selection) {
            Ok(sdk) => {
                let ets_loader_path = sdk.ets_loader_path.clone();
                let inventory = HvigorSdkDetailsInventory::new(HvigorSdkDetailsRequest {
                    project_root: raw.project_root.clone(),
                    sdk_path: None,
                    ets_loader_path: Some(ets_loader_path.clone()),
                    is_ohos,
                    requested_api: sdk.compile_api_version,
                })
                .inspect();

                match inventory {
                    Ok(snapshot) => {
                        let sdk_version = snapshot
                            .metadata
                            .as_ref()
                            .and_then(|m| m.api_version)
                            .map(|api| api.to_string())
                            .unwrap_or_else(|| sdk.compile_api_version.to_string());
                        let ets_component_version = snapshot
                            .metadata
                            .as_ref()
                            .and_then(|m| m.version.as_deref())
                            .map(str::to_string)
                            .unwrap_or_else(|| sdk.compile_sdk_version.clone());
                        let ets_component_release_type = snapshot
                            .metadata
                            .as_ref()
                            .and_then(|m| m.release_type.as_deref())
                            .map(str::to_string)
                            .unwrap_or_else(|| "Release".to_string());
                        (
                            HostSdkDetails {
                                is_ohos,
                                sdk_dir: snapshot.sdk_dir,
                                ets_loader_path: Some(ets_loader_path),
                                sdk_version,
                                ets_component_version,
                                ets_component_release_type,
                            },
                            None,
                        )
                    }
                    Err(error) => (
                        empty_details(),
                        Some(format!(
                            "failed to inspect SDK details for '{}': {error}",
                            sdk.ets_loader_path.display()
                        )),
                    ),
                }
            }
            Err(error) => (
                empty_details(),
                Some(format!(
                    "failed to discover HarmonyOS/OpenHarmony SDK: {error}"
                )),
            ),
        }
    }
}

/// Applies dynamically evaluated Hvigor properties (`hvigor-config.json5` +
/// `hvigor.getParameter().setProperty(...)`) onto a [`BuildRequest`] or
/// standalone [`HvigorRuntimeProperties`].
pub struct HvigorRuntimePropertyApplier;

impl HvigorRuntimePropertyApplier {
    pub fn apply(
        request: &mut BuildRequest,
        properties: &serde_json::Map<String, serde_json::Value>,
    ) {
        Self::apply_runtime_properties(&mut request.hvigor_properties, properties);
        if let Some(keep_dep) = Self::as_bool(properties.get("hvigor.keepDependency")) {
            request.keep_dependency = keep_dep;
        }
        if let Some(device_types) = properties.get("ohos.align.deviceTypes") {
            let parsed = Self::as_string_list(device_types);
            if !parsed.is_empty() {
                request.align_device_types = parsed;
            }
        }
        if let Some(level) = Self::as_non_empty_str(properties.get("ohos.pack.compressLevel")) {
            request.pack_compress_level = match level {
                "fast" => Some(1),
                "standard" => Some(5),
                "ultimate" => Some(9),
                other => other.parse::<u32>().ok().or(request.pack_compress_level),
            };
        }
        if let Some(collect) = Self::as_bool(properties.get("ohos.collect.debugSymbol")) {
            request.collect_debug_symbol = Some(collect);
        }
    }

    pub fn extract_runtime_properties(
        properties: &serde_json::Map<String, serde_json::Value>,
    ) -> HvigorRuntimeProperties {
        let mut runtime = HvigorRuntimeProperties::default();
        Self::apply_runtime_properties(&mut runtime, properties);
        runtime
    }

    pub fn apply_runtime_properties(
        target_props: &mut HvigorRuntimeProperties,
        properties: &serde_json::Map<String, serde_json::Value>,
    ) {
        if let Some(enabled) = Self::as_bool(properties.get("enableSignTask")) {
            target_props.enable_sign_task = Some(enabled);
        }
        if let Some(sign_har) = Self::as_bool(properties.get("ohos.sign.har")) {
            target_props.sign_har = sign_har;
        }
        if let Some(dir) = Self::as_non_empty_str(properties.get("ohos.arkCompile.sourceMapDir")) {
            target_props.source_map_dir = Some(PathBuf::from(dir));
        }
        if let Some(target) = Self::as_non_empty_str(properties.get("ohos.align.target")) {
            target_props.align_target = Some(target.to_string());
        }
        if let Some(enabled) = Self::as_bool(properties.get("ohos.dependencies.types.enable")) {
            target_props.dependencies_types_enable = enabled;
        }
        if let Some(enabled) = Self::as_bool(properties.get("ohos.compile.lib.entryfile")) {
            target_props.compile_lib_entry_file = Some(enabled);
        }
        if let Some(cmake_type) =
            Self::as_non_empty_str(properties.get("ohos.defaults.release.cmakebuildtype"))
        {
            target_props.release_cmake_build_type = Some(cmake_type.to_string());
        }
        if let Some(exclude) = Self::as_bool(properties.get("ohos.har.excludeHspDependencies")) {
            target_props.har_exclude_hsp_dependencies = exclude;
        }
        if let Some(opt) = Self::as_bool(properties.get("ohos.obfuscationRules.optimization")) {
            target_props.obfuscation_rules_optimization = opt;
        }
        if let Some(opt) = Self::as_bool(properties.get("ohos.processLib.optimization")) {
            target_props.process_lib_optimization = opt;
        }
        if let Some(fallback) = properties.get("ohos.fallback.target") {
            let parsed = Self::as_string_list(fallback);
            if !parsed.is_empty() {
                target_props.fallback_targets = parsed;
            }
        }
    }

    fn as_string_list(value: &serde_json::Value) -> Vec<String> {
        match value {
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            serde_json::Value::String(s) => s
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    fn as_bool(value: Option<&serde_json::Value>) -> Option<bool> {
        match value? {
            serde_json::Value::Bool(b) => Some(*b),
            serde_json::Value::String(s) => match s.trim() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    fn as_non_empty_str(value: Option<&serde_json::Value>) -> Option<&str> {
        value?.as_str().map(str::trim).filter(|s| !s.is_empty())
    }
}

// ---------------------------------------------------------------------------
// Wire protocol between Rust evaluator and embedded Node.js host
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostBundledScript {
    path: PathBuf,
    code: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostModuleInput {
    name: String,
    src_path: String,
    root: PathBuf,
    build_profile: Option<serde_json::Value>,
    module_json: Option<serde_json::Value>,
    package_json: Option<serde_json::Value>,
    hvigorfile: Option<HostBundledScript>,
}

impl HostModuleInput {
    fn from_snapshot(snapshot: &RawModuleSnapshot, hvigorfile: Option<HostBundledScript>) -> Self {
        Self {
            name: snapshot.name.clone(),
            src_path: snapshot.declared_src_path.clone(),
            root: snapshot.root.clone(),
            build_profile: snapshot.build_profile.clone(),
            module_json: snapshot.module_json.clone(),
            package_json: snapshot.package_json.clone(),
            hvigorfile,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostResumePayload {
    modules: Vec<HostModuleInput>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostStartParams {
    daemon: bool,
    analyze: String,
    parallel: bool,
    incremental: bool,
    log_level: String,
    type_check: bool,
    optimization_strategy: String,
    hot_compile: bool,
    hot_reload_build: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostSdkDetails {
    is_ohos: bool,
    sdk_dir: PathBuf,
    ets_loader_path: Option<PathBuf>,
    sdk_version: String,
    ets_component_version: String,
    ets_component_release_type: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostEvaluationInput {
    project_root: PathBuf,
    project_name: String,
    build_mode: String,
    selected_product_name: Option<String>,
    requested_module_filter: Option<String>,
    requested_build_target_name: Option<String>,
    command_entry_tasks: Vec<String>,
    module_build_root_name: String,
    hvigor_user_home: PathBuf,
    hvigor_cache_dir: PathBuf,
    ext_params: BTreeMap<String, String>,
    properties: serde_json::Map<String, serde_json::Value>,
    explicit_properties: serde_json::Map<String, serde_json::Value>,
    start_params: HostStartParams,
    debug_line: bool,
    sdk_details: HostSdkDetails,
    sdk_details_error: Option<String>,
    project_build_profile: serde_json::Value,
    app_json: serde_json::Value,
    root_package_json: Option<serde_json::Value>,
    hvigorconfig_scripts: Vec<HostBundledScript>,
    root_hvigorfile: Option<HostBundledScript>,
    modules: Vec<HostModuleInput>,
    resume_sentinel: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostPendingModule {
    name: String,
    src_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostLogEntry {
    level: String,
    tag: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostEvaluatedModule {
    name: String,
    declared_src_path: String,
    root: PathBuf,
    build_profile: Option<serde_json::Value>,
    module_json: Option<serde_json::Value>,
    package_json: Option<serde_json::Value>,
    build_option_override: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostCompilePlugin {
    file: PathBuf,
    module_name: String,
    module_root: PathBuf,
    target_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostEvaluationResponse {
    status: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    pending_included_modules: Vec<HostPendingModule>,
    #[serde(default)]
    project_build_profile: Option<serde_json::Value>,
    #[serde(default)]
    app_json: Option<serde_json::Value>,
    #[serde(default)]
    root_package_json: Option<serde_json::Value>,
    #[serde(default)]
    project_overrides: Option<RawProjectOhosOverrides>,
    #[serde(default)]
    modules: Vec<HostEvaluatedModule>,
    #[serde(default)]
    compile_plugins: Vec<HostCompilePlugin>,
    #[serde(default)]
    properties: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    explicit_properties: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    script_files: Vec<PathBuf>,
    #[serde(default)]
    env_reads: BTreeMap<String, Option<String>>,
    #[serde(default)]
    env_writes: BTreeMap<String, Option<String>>,
    #[serde(default)]
    logs: Vec<HostLogEntry>,
}
