//! Watch mode coordinator.
//!
//! Wraps `arkdown-watcher`'s `SessionWatcher` and drives incremental rebuilds
//! when source files change.  This is a thin coordinator that:
//!
//! 1. Determines which directories to watch based on the build mode
//!    (full watch vs preview resources plus SuperVisual inputs).
//! 2. Tracks the live in-memory compile/source graph from `BundleRuntime` and
//!    `ProjectSemanticRuntime` plus content fingerprints for incremental delta
//!    gating.
//! 3. Classifies each change batch as **hot** (ETS/TS source only) or **cold**
//!    (config/resource change) using `classify_watch_change`.
//!    - Hot → skips resource + profile stages (bundle-only rebuild).
//!    - Cold → full pipeline rebuild.
//! 4. Calls `BuildService::execute` with the appropriate `skip_*` flags set.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use rustc_hash::FxHashSet;

use arkdown_core::{ArkdownConfig, ArktsLanguageVersion};
use arkdown_path::ArtifactPathSerializer;
use arkdown_session::BuildSession;
use arkdown_watcher::{
    InvalidationReason, SessionWatcher, WatchChangeKind, WatchEvent, WatchEventKind,
    WatchFingerprintTracker, WatchInput, WatchInvalidationBatch, WatchPathNormalizer,
    WatchStopHandle,
};

use arkdown::plugins::factory::PackagePlugin;

use crate::layout::ModuleBuildLayout;
use crate::request::{
    AbcBackendChoice, AnalyzeModeChoice, BuildAction, BuildRequest, SigningPolicy,
};

use super::BuildService;
use crate::bundle_plan::BundleRuntime;
use crate::project_checker::ProjectSemanticRuntime;

/// Input for the watch stage.
///
/// Individual fields keep the long-lived watcher independent from transient
/// N-API request values and avoid retaining unrelated build state.
pub(super) struct WatchStageInput {
    pub(super) bundle_runtime: BundleRuntime,
    pub(super) semantic_runtime: ProjectSemanticRuntime,
    pub(super) config: Arc<ArkdownConfig>,
    pub(super) session: Arc<BuildSession>,
    /// Build target string (e.g. "hap", "hsp", "har").
    pub(super) target: String,
    /// Build mode string (e.g. "debug", "release").
    pub(super) mode: String,
    pub(super) analyze: AnalyzeModeChoice,
    pub(super) arkts_version: Option<ArktsLanguageVersion>,
    /// Optional module filter.
    pub(super) module_filter: Option<String>,
    /// Optional product filter.
    pub(super) product_filter: Option<String>,
    /// Project root path.
    pub(super) project_root: PathBuf,
    /// ABC backend choice for incremental rebuilds.
    pub(super) abc_backend: AbcBackendChoice,
    pub(super) build_target_name: Option<String>,
    pub(super) build_version: Option<String>,
    pub(super) coverage: bool,
    pub(super) scope: Option<String>,
    pub(super) ohos_test_coverage: Option<bool>,
    pub(super) ohos_debug_asan: bool,
    pub(super) ohos_enable_hwasan: bool,
    pub(super) ohos_enable_tsan: bool,
    pub(super) ohos_enable_ubsan: bool,
    pub(super) ohos_enable_binxo: bool,
    pub(super) enable_zig: bool,
    pub(super) disable_abc_cache: bool,
    pub(super) cache_file: Option<PathBuf>,
    pub(super) is_crossplatform: bool,
    pub(super) ignore_crossplatform_check: bool,
    pub(super) skip_checker: bool,
    pub(super) skip_linter: arkdown_ets_checker::SkipLinter,
    pub(super) cache: bool,
    pub(super) package_plugins: Vec<PackagePlugin>,
    pub(super) node_executable: Option<PathBuf>,
    pub(super) heap_reclaimer: Option<Arc<dyn crate::request::BuildHeapReclaimer>>,
    pub(super) sdk_plugin_host: Option<Arc<dyn arkdown_ets_checker::NativeOhSdkPluginHost>>,
    pub(super) compile_plugin_host: Option<Arc<dyn crate::request::CompilePluginHost>>,
    pub(super) coverage_path_filter: Option<String>,
    pub(super) coverage_mode: Option<String>,
    pub(super) unit_test_replace_page: Option<String>,
    pub(super) pack_compress_level: Option<u32>,
    pub(super) align_device_types: Vec<String>,
    pub(super) signing_policy: SigningPolicy,
    pub(super) collect_debug_symbol: Option<bool>,
    pub(super) ui_transform_optimization: bool,
    pub(super) integrated_hsp_use_get_current_bundle_name: bool,
    pub(super) byte_code_har_integrated_optimization: bool,
    pub(super) keep_dependency: bool,
    pub(super) hvigor_properties: crate::request::HvigorRuntimeProperties,
    pub(super) parameter_file_override: Option<PathBuf>,
    pub(super) hvigor_cache_dir: Option<PathBuf>,
    pub(super) action: BuildAction,
    /// When `true`, only `src/main/resources/` directories are watched.
    pub(super) preview_mode: bool,
    pub(super) check_entry: bool,
    pub(super) debug_line: bool,
    /// Persistent Hvigor HotReloadArkTS worker semantics.
    pub(super) hot_reload_mode: bool,
}

pub(super) struct WatchStageBuildInput<'a> {
    pub(super) bundle_runtime: BundleRuntime,
    pub(super) semantic_runtime: ProjectSemanticRuntime,
    pub(super) config: Arc<ArkdownConfig>,
    pub(super) session: Arc<BuildSession>,
    pub(super) args: &'a BuildRequest,
    pub(super) project_root: PathBuf,
    pub(super) abc_backend: AbcBackendChoice,
    pub(super) coverage: bool,
    pub(super) disable_abc_cache: bool,
    pub(super) cache_file: Option<PathBuf>,
    pub(super) package_plugins: Vec<PackagePlugin>,
    pub(super) preview_mode: bool,
    pub(super) hot_reload_mode: bool,
}

impl WatchStageInput {
    pub(super) fn from_build(input: WatchStageBuildInput<'_>) -> Self {
        let WatchStageBuildInput {
            bundle_runtime,
            semantic_runtime,
            config,
            session,
            args,
            project_root,
            abc_backend,
            coverage,
            disable_abc_cache,
            cache_file,
            package_plugins,
            preview_mode,
            hot_reload_mode,
        } = input;
        Self {
            bundle_runtime,
            semantic_runtime,
            config,
            session,
            target: args.target.clone(),
            mode: args.mode.clone(),
            analyze: args.analyze,
            arkts_version: args.arkts_version,
            module_filter: args.module.clone(),
            product_filter: args.product.clone(),
            project_root,
            abc_backend,
            build_target_name: args.build_target_name.clone(),
            build_version: args.build_version.clone(),
            coverage,
            scope: args.scope.clone(),
            ohos_test_coverage: args.ohos_test_coverage,
            ohos_debug_asan: args.ohos_debug_asan,
            ohos_enable_hwasan: args.ohos_enable_hwasan,
            ohos_enable_tsan: args.ohos_enable_tsan,
            ohos_enable_ubsan: args.ohos_enable_ubsan,
            ohos_enable_binxo: args.ohos_enable_binxo,
            enable_zig: args.enable_zig,
            disable_abc_cache,
            cache_file,
            is_crossplatform: args.is_crossplatform,
            ignore_crossplatform_check: args.ignore_crossplatform_check,
            skip_checker: args.skip_checker,
            skip_linter: args.skip_linter.clone(),
            cache: args.cache,
            package_plugins,
            node_executable: args.node_executable.clone(),
            sdk_plugin_host: args.sdk_plugin_host.clone(),
            compile_plugin_host: args.compile_plugin_host.clone(),
            coverage_path_filter: args.coverage_path_filter.clone(),
            coverage_mode: args.coverage_mode.clone(),
            unit_test_replace_page: args.unit_test_replace_page.clone(),
            heap_reclaimer: args.heap_reclaimer.clone(),
            pack_compress_level: args.pack_compress_level,
            align_device_types: args.align_device_types.clone(),
            signing_policy: args.signing_policy,
            collect_debug_symbol: args.collect_debug_symbol,
            ui_transform_optimization: args.ui_transform_optimization,
            integrated_hsp_use_get_current_bundle_name: args
                .integrated_hsp_use_get_current_bundle_name,
            byte_code_har_integrated_optimization: args.byte_code_har_integrated_optimization,
            keep_dependency: args.keep_dependency,
            hvigor_properties: args.hvigor_properties.clone(),
            parameter_file_override: args.parameter_file_override.clone(),
            hvigor_cache_dir: args.hvigor_cache_dir.clone(),
            action: args.action,
            preview_mode,
            check_entry: args.check_entry,
            debug_line: args.debug_line,
            hot_reload_mode,
        }
    }
}

/// Watch stage coordinator.
pub(super) struct WatchStage;

impl WatchStage {
    /// Start watching for file changes and drive incremental rebuilds.
    ///
    /// This call blocks until the user sends `Ctrl+C` or the watcher
    /// encounters a fatal error.
    pub(super) async fn run(input: WatchStageInput) -> Result<()> {
        let mut bundle_runtime = input.bundle_runtime;
        let mut semantic_runtime = input.semantic_runtime;
        let config_for_watch = input.config.clone();
        let arkts_version = input.arkts_version;
        let session = input.session;
        let preview_mode = input.preview_mode;
        let check_entry = input.check_entry;
        let debug_line = input.debug_line;
        let target = input.target;
        let mode = input.mode;
        let analyze = input.analyze;
        let module_filter = input.module_filter;
        let product_filter = input.product_filter;
        let project_root = input.project_root;
        let abc_backend = input.abc_backend;
        let build_target_name = input.build_target_name;
        let build_version = input.build_version;
        let coverage = input.coverage;
        let scope = input.scope;
        let ohos_test_coverage = input.ohos_test_coverage;
        let ohos_debug_asan = input.ohos_debug_asan;
        let ohos_enable_hwasan = input.ohos_enable_hwasan;
        let ohos_enable_tsan = input.ohos_enable_tsan;
        let ohos_enable_ubsan = input.ohos_enable_ubsan;
        let ohos_enable_binxo = input.ohos_enable_binxo;
        let enable_zig = input.enable_zig;
        let disable_abc_cache = input.disable_abc_cache;
        let cache_file = input.cache_file;
        let is_crossplatform = input.is_crossplatform;
        let ignore_crossplatform_check = input.ignore_crossplatform_check;
        let skip_checker = input.skip_checker;
        let skip_linter = input.skip_linter;
        let cache = input.cache;
        let package_plugins = input.package_plugins;
        let node_executable = input.node_executable;
        let sdk_plugin_host = input.sdk_plugin_host;
        let compile_plugin_host = input.compile_plugin_host;
        let coverage_path_filter = input.coverage_path_filter;
        let coverage_mode = input.coverage_mode;
        let unit_test_replace_page = input.unit_test_replace_page;
        let heap_reclaimer = input.heap_reclaimer;
        let pack_compress_level = input.pack_compress_level;
        let align_device_types = input.align_device_types;
        let signing_policy = input.signing_policy;
        let collect_debug_symbol = input.collect_debug_symbol;
        let ui_transform_optimization = input.ui_transform_optimization;
        let integrated_hsp_use_get_current_bundle_name =
            input.integrated_hsp_use_get_current_bundle_name;
        let byte_code_har_integrated_optimization = input.byte_code_har_integrated_optimization;
        let keep_dependency = input.keep_dependency;
        let hvigor_properties = input.hvigor_properties;
        let parameter_file_override = input.parameter_file_override;
        let hvigor_cache_dir = input.hvigor_cache_dir;
        let action = input.action;
        let hot_reload_mode = input.hot_reload_mode;

        let watch_plan = WatchSessionPlan::from_session(&session, preview_mode, hot_reload_mode);
        let config_files: FxHashSet<PathBuf> = watch_plan
            .input
            .watch_files
            .iter()
            .map(|path| WatchPathNormalizer::normalize(path))
            .collect();
        let mut graph_tracker = WatchGraphTracker::new(
            &bundle_runtime,
            &semantic_runtime,
            watch_plan.input.fingerprint_baseline.clone(),
            config_files,
        );
        let watcher = SessionWatcher::new(watch_plan.input);
        let _stop_guard = WatchStopGuard::new(watcher.stop_handle());

        tracing::info!("watching for changes");
        if preview_mode {
            tracing::info!("preview watch enabled for resources and SuperVisual inputs");
        } else if hot_reload_mode {
            tracing::info!("Hvigor HotReloadArkTS persistent worker enabled");
        }

        let rt = tokio::runtime::Handle::current();

        crate::service::BuildService::spawn_blocking(move || {
            let watch_result = watcher.watch(|events| {
                let invalidation = graph_tracker.filter_batch(events, preview_mode);
                if invalidation.is_empty() {
                    return Ok(());
                }
                let changed = &invalidation.changed_files;
                let change_kind = if preview_mode {
                    WatchChangeKind::Cold
                } else {
                    invalidation.change_kind()
                };
                let affected_graph_count = graph_tracker.affected_graph_count(&invalidation);

                // M3: Preview mode — write changed resource list for IDE polling.
                if preview_mode {
                    let preview_json = serde_json::json!({
                        "type": "resource_changed",
                        "files": changed
                            .iter()
                            .map(|path| ArtifactPathSerializer::path_to_slash_string(path))
                            .collect::<std::result::Result<Vec<_>, _>>()
                            .map_err(|error| {
                                format!("serialize preview changed path failed: {error}")
                            })?,
                    });
                    for module in &config_for_watch.modules {
                        let out_dir = ModuleBuildLayout::for_product(
                            &module.src_path,
                            &config_for_watch.product.name,
                        )
                        .outputs_root();
                        let _ = std::fs::create_dir_all(&out_dir);
                        let _ = std::fs::write(
                            out_dir.join("preview_changes.json"),
                            serde_json::to_string_pretty(&preview_json).unwrap_or_default(),
                        );
                    }
                }

                let mode_label = if hot_reload_mode {
                    "hot reload patch"
                } else {
                    match change_kind {
                        WatchChangeKind::Hot => "hot rebuild (bundle-only)",
                        WatchChangeKind::Cold => {
                            if preview_mode {
                                "resource reload"
                            } else {
                                "full rebuild"
                            }
                        }
                    }
                };
                tracing::info!(
                    changed_files = changed.len(),
                    mode = mode_label,
                    affected_chunks = if affected_graph_count == 0 {
                        "all".to_string()
                    } else {
                        affected_graph_count.to_string()
                    },
                    "watch rebuild started"
                );

                // For hot changes, skip resource and profile stages to only
                // rerun the bundle → bytecode → package pipeline.
                let is_hot = hot_reload_mode || matches!(change_kind, WatchChangeKind::Hot);
                let rebuild_args = BuildRequest {
                    action,
                    target: target.clone(),
                    mode: mode.clone(),
                    analyze,
                    arkts_version,
                    module: module_filter.clone(),
                    product: product_filter.clone(),
                    project: Some(project_root.clone()),
                    build_target_name: build_target_name.clone(),
                    build_version: build_version.clone(),
                    watch: false,
                    coverage,
                    scope: scope.clone(),
                    ohos_test_coverage,
                    coverage_path_filter: coverage_path_filter.clone(),
                    coverage_mode: coverage_mode.clone(),
                    unit_test_replace_page: unit_test_replace_page.clone(),
                    fast_build_app: false,
                    signing_policy,
                    ohos_debug_asan,
                    ohos_enable_hwasan,
                    ohos_enable_tsan,
                    ohos_enable_ubsan,
                    ohos_enable_binxo,
                    enable_zig,
                    preview: false,
                    check_entry,
                    debug_line,
                    preview_transform_mode: preview_mode,
                    disable_abc_cache,
                    cache_file: cache_file.clone(),
                    abc_backend,
                    is_crossplatform,
                    ignore_crossplatform_check,
                    skip_checker,
                    skip_linter: skip_linter.clone(),
                    cache,
                    skip_resource: is_hot,
                    skip_profile: is_hot,
                    watch_invalidation: Some(invalidation),
                    pack_compress_level,
                    align_device_types: align_device_types.clone(),
                    collect_debug_symbol,
                    ui_transform_optimization,
                    integrated_hsp_use_get_current_bundle_name,
                    byte_code_har_integrated_optimization,
                    keep_dependency,
                    hvigor_properties: hvigor_properties.clone(),
                    parameter_file_override: parameter_file_override.clone(),
                    node_executable: node_executable.clone(),
                    sdk_plugin_host: sdk_plugin_host.clone(),
                    compile_plugin_host: compile_plugin_host.clone(),
                    heap_reclaimer: heap_reclaimer.clone(),
                    hvigor_cache_dir: hvigor_cache_dir.clone(),
                };
                let command =
                    BuildService::new(rebuild_args).with_package_plugins(package_plugins.clone());
                match rt.block_on(
                    command.execute_with_runtimes(&mut bundle_runtime, &mut semantic_runtime),
                ) {
                    Ok(_) => {
                        graph_tracker.on_rebuild_succeeded(&bundle_runtime, &semantic_runtime);
                    }
                    Err(e) => {
                        graph_tracker.on_rebuild_failed(&mut bundle_runtime);
                        tracing::error!(error = %format!("{e:#}"), "watch rebuild failed");
                    }
                }
                Ok(())
            });
            semantic_runtime.close();
            let bundle_close_result = rt
                .block_on(bundle_runtime.close())
                .map_err(|error| arkdown_watcher::WatchError::Build(error.to_string()));
            watch_result?;
            bundle_close_result
        })
        .await
        .map_err(|error| anyhow::anyhow!("watch stage task failed: {error}"))?
        .map_err(|error| anyhow::anyhow!("watch stage error: {error}"))
    }
}

struct WatchSessionPlan {
    input: WatchInput,
}

impl WatchSessionPlan {
    fn from_session(session: &BuildSession, preview_mode: bool, hot_reload_mode: bool) -> Self {
        let mut watch_dirs = FxHashSet::default();
        let mut watch_files = FxHashSet::default();
        for plan in session.watch_inputs.iter() {
            if preview_mode {
                watch_dirs.extend(plan.resource_roots.iter().cloned());
                watch_dirs.extend(plan.visual_roots.iter().cloned());
            } else {
                watch_dirs.extend(plan.source_roots.iter().cloned());
                watch_dirs.extend(plan.visual_roots.iter().cloned());
                if !hot_reload_mode {
                    watch_dirs.extend(plan.resource_roots.iter().cloned());
                    watch_files.extend(plan.config_files.iter().cloned());
                }
            }
        }
        let mut watch_dirs = watch_dirs.into_iter().collect::<Vec<_>>();
        watch_dirs.sort();
        let mut watch_files = watch_files.into_iter().collect::<Vec<_>>();
        watch_files.sort();
        let mut known_files = FxHashSet::default();
        let mut fingerprint_baseline = HashMap::new();
        for source in session.source_store.source_files() {
            known_files.insert(source.path.clone());
            if let Ok(hash) = u64::from_str_radix(&source.fingerprint.content_hash, 16) {
                fingerprint_baseline.insert(source.path.clone(), hash);
            }
        }
        for config_file in &watch_files {
            known_files.insert(config_file.clone());
        }
        let mut known_files = known_files.into_iter().collect::<Vec<_>>();
        known_files.sort();
        Self {
            input: WatchInput::new()
                .with_dirs(watch_dirs)
                .with_files(watch_files)
                .with_known_files(known_files)
                .with_fingerprints(fingerprint_baseline)
                .with_prune_unknown_deletions(hot_reload_mode),
        }
    }
}

/// Owns the live in-memory compile/source graph and fingerprint tracker used
/// to filter watcher invalidations across consecutive watch rebuilds.
///
/// Mirrors upstream Rollup's `Task.updateWatchedFiles` (`result.watchFiles`)
/// combined with `ets_checker.ts::hotReloadSupportFiles`: events for source
/// files outside the active compile graph (including split-batch atomic-save
/// temporary files) are ignored without extra disk walks, while edits and
/// genuine deletions of compiled sources are preserved.
struct WatchGraphTracker {
    compile_graph: FxHashSet<PathBuf>,
    fingerprints: WatchFingerprintTracker,
    config_files: FxHashSet<PathBuf>,
    last_rebuild_failed: bool,
}

impl WatchGraphTracker {
    fn new(
        bundle_runtime: &BundleRuntime,
        semantic_runtime: &ProjectSemanticRuntime,
        fingerprint_baseline: HashMap<PathBuf, u64>,
        config_files: FxHashSet<PathBuf>,
    ) -> Self {
        let mut tracker = Self {
            compile_graph: FxHashSet::default(),
            fingerprints: WatchFingerprintTracker::from_baseline(fingerprint_baseline),
            config_files,
            last_rebuild_failed: false,
        };
        tracker.refresh_compile_graph(bundle_runtime, semantic_runtime);
        tracker
    }

    fn filter_batch(
        &mut self,
        events: &[WatchEvent],
        preview_mode: bool,
    ) -> WatchInvalidationBatch {
        let mut batch = WatchInvalidationBatch::from_watch_events_with_tracker_and_config_files(
            events,
            &mut self.fingerprints,
            &self.config_files,
        );
        if preview_mode || self.compile_graph.is_empty() {
            return batch;
        }
        let compile_graph = &self.compile_graph;
        let last_rebuild_failed = self.last_rebuild_failed;
        batch.retain_events(|raw, event| {
            if !matches!(event.reason, InvalidationReason::SourceFileChanged { .. }) {
                return true;
            }
            if raw.path.extension().and_then(|ext| ext.to_str()) == Some("visual") {
                return true;
            }
            let normalized = WatchPathNormalizer::normalize(&raw.path);
            if compile_graph.contains(&normalized) {
                return true;
            }
            // When the previous rebuild failed (e.g. a compiled source imported
            // a missing file), allow existing created/modified source files to
            // trigger a recovery rebuild.
            last_rebuild_failed
                && !matches!(raw.kind, WatchEventKind::Deleted)
                && normalized.is_file()
        });
        batch
    }

    fn affected_graph_count(&self, batch: &WatchInvalidationBatch) -> usize {
        batch
            .changed_files
            .iter()
            .filter(|path| {
                let normalized = WatchPathNormalizer::normalize(path);
                self.compile_graph.contains(&normalized)
            })
            .count()
    }

    fn on_rebuild_succeeded(
        &mut self,
        bundle_runtime: &BundleRuntime,
        semantic_runtime: &ProjectSemanticRuntime,
    ) {
        self.last_rebuild_failed = false;
        self.refresh_compile_graph(bundle_runtime, semantic_runtime);
    }

    fn on_rebuild_failed(&mut self, bundle_runtime: &mut BundleRuntime) {
        self.last_rebuild_failed = true;
        bundle_runtime.mark_needs_full_scan();
    }

    fn refresh_compile_graph(
        &mut self,
        bundle_runtime: &BundleRuntime,
        semantic_runtime: &ProjectSemanticRuntime,
    ) {
        let mut graph = bundle_runtime.active_module_paths();
        graph.extend(semantic_runtime.checked_source_paths());
        if !graph.is_empty() {
            self.compile_graph = graph;
        }
    }
}

/// Signals [`SessionWatcher`] to exit if the enclosing `WatchStage::run`
/// future is cancelled or dropped before the blocking watch thread returns.
struct WatchStopGuard {
    handle: WatchStopHandle,
}

impl WatchStopGuard {
    fn new(handle: WatchStopHandle) -> Self {
        Self { handle }
    }
}

impl Drop for WatchStopGuard {
    fn drop(&mut self) {
        self.handle.stop();
    }
}
