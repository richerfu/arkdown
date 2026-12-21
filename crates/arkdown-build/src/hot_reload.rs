//! HotReload compilation for watch workers and IDE-owned change lists.
//!
//! Upstream owners:
//! - `tasks/debugger/build-hot-reload-resource.js`
//! - `tasks/hot-reload-ark-compile.js`
//! - SDK `module_hotreload_mode.js`

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};

use arkdown_abc::bytecode::{Ts2abcReloadMode, Ts2abcReloadPlan};
use arkdown_core::HvigorModuleSourceFile;
use arkdown_path::{lexical_normalize, AbsPath};
use arkdown_watcher::{WatchEvent, WatchEventKind};
use indexmap::IndexSet;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::layout::ModuleBuildLayout;
use crate::request::BuildAction;

#[derive(Debug, thiserror::Error)]
pub enum HotReloadError {
    #[error(
    "ARKDOWN_HOT_RELOAD_PROHIBIT: HotReload requires a Stage-model esmodule with compile API >= 9 (compileMode={compile_mode}, compileApi={compile_api})"
  )]
    Prohibited {
        compile_mode: String,
        compile_api: u32,
    },
    #[error("ARKDOWN_HOT_RELOAD_BASELINE_MISSING: missing or empty debug symbol table: {0}")]
    MissingBaseline(PathBuf),
    #[error("ARKDOWN_HOT_RELOAD_NO_CHANGES: no modified files in {0}")]
    NoChanges(PathBuf),
    #[error("ARKDOWN_HOT_RELOAD_RESTART_REQUIRED: {0}")]
    RestartRequired(String),
    #[error("ARKDOWN_RELOAD_REINSTALL_REQUIRED: removedFiles contains '{0}', reinstall the application to apply deletions")]
    ReinstallRequired(String),
    #[error("ARKDOWN_HOT_RELOAD_OUTPUT: missing or empty compiler output: {0}")]
    MissingOutput(PathBuf),
    #[error("ARKDOWN_HOT_RELOAD_PATCH_CONFIG: HotReload requires buildConfig.patchConfig")]
    MissingPatchConfig,
    #[error(
        "ARKDOWN_HOT_RELOAD_PATCH_MODE: HotReload requires patchConfig.mode=hotReload, got {0}"
    )]
    InvalidPatchMode(String),
    #[error("ARKDOWN_HOT_RELOAD_PATCH_FIELD: patchConfig.{field} must be a non-empty path")]
    InvalidPatchPath { field: &'static str },
    #[error("ARKDOWN_HOT_RELOAD_CHANGED_LIST: {path}: {message}")]
    InvalidChangedList { path: PathBuf, message: String },
    #[error("ARKDOWN_HOT_RELOAD_SOURCE_MAP_MISSING: HotReload source map is missing: {0}")]
    MissingSourceMap(PathBuf),
    #[error("ARKDOWN_HOT_RELOAD_IO: {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("ARKDOWN_HOT_RELOAD_JSON: {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

pub type HotReloadResult<T> = Result<T, HotReloadError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotReloadTaskBoundary {
    Compile,
    Build,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotReloadTaskPlan {
    boundary: HotReloadTaskBoundary,
}

impl HotReloadTaskPlan {
    pub fn for_action(action: BuildAction) -> Option<Self> {
        let boundary = match action {
            BuildAction::HotReloadBaseline
            | BuildAction::HotReload
            | BuildAction::HotReloadCompile => HotReloadTaskBoundary::Compile,
            BuildAction::HotReloadBuild => HotReloadTaskBoundary::Build,
            _ => return None,
        };
        Some(Self { boundary })
    }

    pub fn boundary(self) -> HotReloadTaskBoundary {
        self.boundary
    }
}

/// The targetless resource hook is a dependency of both hot- and cold-reload
/// compilation. It may also be selected directly by DevEco.
pub struct ReloadResourceTaskPlan;

impl ReloadResourceTaskPlan {
    pub fn requested(action: BuildAction) -> bool {
        action.is_hot_reload() || action.is_quickfix()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotReloadCompilePhase {
    Initial,
    Incremental,
}

#[derive(Debug, Clone)]
pub struct HotReloadCompilePlan {
    pub phase: HotReloadCompilePhase,
    pub module_source_files: Vec<HvigorModuleSourceFile>,
    pub modules_abc_path: PathBuf,
    pub reload: Ts2abcReloadPlan,
    /// Exact `entryObj` replacement used by the normalized-OHM compile-context
    /// generator on incremental builds.
    pub compile_entry_override: Option<Vec<String>>,
}

pub struct HotReloadCompileInput<'a> {
    pub patch_config: Option<&'a serde_json::Value>,
    pub compile_mode: &'a str,
    pub compile_api: u32,
    pub incremental: bool,
    pub module_source_files: &'a [HvigorModuleSourceFile],
    pub base_modules_abc_path: &'a Path,
    pub source_maps_path: Option<&'a Path>,
}

struct HotReloadPatchConfig {
    old_map_dir: PathBuf,
    changed_file_list: Option<PathBuf>,
    patch_abc_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangedFileListVersion {
    V1,
    V2,
}

struct HotReloadChangedFiles {
    version: ChangedFileListVersion,
    paths: Vec<String>,
}

/// A non-watch run owns its compiler scratch space. Publish only files produced
/// by this invocation, after es2abc has accepted the entire change list.
pub(crate) struct StandaloneHotReload {
    stage: tempfile::TempDir,
    destination: PathBuf,
    changed: Option<HotReloadChangedFiles>,
}

impl StandaloneHotReload {
    pub(crate) fn cache_dir(&self) -> PathBuf {
        self.stage.path().join("cache")
    }

    pub(crate) fn bundle_dir(&self) -> PathBuf {
        self.stage.path().join("ets")
    }

    pub(crate) fn publish(&self, plan: &HotReloadCompilePlan) -> HotReloadResult<Vec<PathBuf>> {
        let mut outputs = vec![plan.modules_abc_path.with_file_name("sourceMaps.map")];
        if plan.phase == HotReloadCompilePhase::Initial {
            outputs.push(plan.reload.symbol_table_path.clone());
        }
        outputs.push(plan.modules_abc_path.clone());
        for path in &outputs {
            if !path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
                return Err(HotReloadError::MissingOutput(path.clone()));
            }
        }
        let mut paths = Vec::with_capacity(outputs.len());
        for path in outputs {
            let output = self
                .destination
                .join(path.file_name().expect("compiler output file"));
            std::fs::rename(&path, &output).map_err(|source| HotReloadError::Io {
                path: output.clone(),
                source,
            })?;
            paths.push(output);
        }
        Ok(paths)
    }
}

pub struct HotReloadProcessor<'a> {
    standalone: Option<&'a StandaloneHotReload>,
    layout: &'a ModuleBuildLayout<'a>,
    project_root: &'a Path,
}

/// Persists the source-graph state shared by HotReload and ColdReload.
///
/// The behavior is owned by current ets2bundle
/// `collect-importers-plugin.js`: the initial build records every module
/// reachable from the Rolldown inputs, while a reload filters newly-added
/// source files from `changedFileList.json` and records whether an existing
/// changed source imports a module absent from the initial graph.
pub struct ReloadImporterStateWriter<'a> {
    layout: &'a ModuleBuildLayout<'a>,
    source_root: &'a Path,
    project_root: Option<&'a Path>,
    patch_config: Option<&'a serde_json::Value>,
    entry_module_ids: &'a [String],
    module_imports: &'a FxHashMap<String, Vec<String>>,
}

impl<'a> ReloadImporterStateWriter<'a> {
    pub fn new(
        layout: &'a ModuleBuildLayout<'a>,
        source_root: &'a Path,
        patch_config: Option<&'a serde_json::Value>,
        entry_module_ids: &'a [String],
        module_imports: &'a FxHashMap<String, Vec<String>>,
    ) -> Self {
        Self {
            layout,
            source_root,
            project_root: None,
            patch_config,
            entry_module_ids,
            module_imports,
        }
    }

    pub fn with_project_root(mut self, project_root: &'a Path) -> Self {
        self.project_root = Some(project_root);
        self
    }

    pub fn write(&self, is_reload: bool) -> HotReloadResult<()> {
        let Some(config) = self.patch_config.and_then(serde_json::Value::as_object) else {
            return Ok(());
        };
        if config
            .get("oldMapFilePath")
            .and_then(serde_json::Value::as_str)
            .is_none_or(str::is_empty)
            || !config.contains_key("mode")
        {
            return Ok(());
        }

        let state_path = self.layout.patch_ets_state_json();
        if let Some(parent) = state_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| HotReloadError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        if !is_reload {
            let compiled_file_list = self.compiled_file_list();
            return self.write_json(
                &state_path,
                &serde_json::json!({ "compiledFileList": compiled_file_list }),
            );
        }

        let mut state = if state_path.is_file() {
            self.read_json(&state_path)?
        } else {
            serde_json::json!({})
        };
        let state_object =
            state
                .as_object_mut()
                .ok_or_else(|| HotReloadError::InvalidChangedList {
                    path: state_path.clone(),
                    message: "ets.json root must be an object".to_string(),
                })?;
        let compiled_file_list = state_object
            .get("compiledFileList")
            .and_then(serde_json::Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let compiled = compiled_file_list
            .iter()
            .map(|path| Self::normalize_module_path(path))
            .collect::<FxHashSet<_>>();
        let normalized_imports = self
            .module_imports
            .iter()
            .map(|(importer, imports)| {
                (
                    Self::normalize_module_path(importer),
                    imports
                        .iter()
                        .map(|imported| Self::normalize_module_path(imported))
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<FxHashMap<_, _>>();
        let modified = self.filter_modified_files(config, &compiled)?;
        let is_import_new_file = modified.iter().any(|relative| {
            let absolute = self.resolve_source_path(relative);
            normalized_imports
                .get(&absolute)
                .is_some_and(|imports| imports.iter().any(|imported| !compiled.contains(imported)))
        });
        state_object.insert(
            "isImportNewFile".to_string(),
            serde_json::Value::Bool(is_import_new_file),
        );
        self.write_json(&state_path, &state)
    }

    fn compiled_file_list(&self) -> Vec<String> {
        let mut compiled = IndexSet::new();
        let mut pending = self
            .entry_module_ids
            .iter()
            .map(String::as_str)
            .collect::<VecDeque<_>>();
        while let Some(module_id) = pending.pop_front() {
            if !compiled.insert(module_id.to_string()) {
                continue;
            }
            if let Some(imports) = self.module_imports.get(module_id) {
                pending.extend(imports.iter().map(String::as_str));
            }
        }
        compiled.into_iter().collect()
    }

    fn filter_modified_files(
        &self,
        config: &serde_json::Map<String, serde_json::Value>,
        compiled: &FxHashSet<PathBuf>,
    ) -> HotReloadResult<Vec<String>> {
        let Some(changed_file_list) = config
            .get("changedFileList")
            .and_then(serde_json::Value::as_str)
            .filter(|path| !path.is_empty())
            .map(|raw| {
                let path = PathBuf::from(raw);
                if path.is_absolute() {
                    lexical_normalize(&path)
                } else if let Some(project_root) = self.project_root {
                    lexical_normalize(&project_root.join(path))
                } else {
                    path
                }
            })
        else {
            return Ok(Vec::new());
        };
        if !changed_file_list.is_file() {
            return Ok(Vec::new());
        }
        let mut changed = self.read_json(&changed_file_list)?;
        let changed_object =
            changed
                .as_object_mut()
                .ok_or_else(|| HotReloadError::InvalidChangedList {
                    path: changed_file_list.clone(),
                    message: "root must be an object".to_string(),
                })?;
        let modified = changed_object
            .get("modifiedFiles")
            .and_then(serde_json::Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let retained = modified
            .iter()
            .filter(|relative| compiled.contains(&self.resolve_source_path(relative)))
            .cloned()
            .collect::<Vec<_>>();
        if retained.len() != modified.len() {
            changed_object.insert(
                "modifiedFiles".to_string(),
                serde_json::Value::Array(
                    retained
                        .iter()
                        .cloned()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
            self.write_json(&changed_file_list, &changed)?;
        }
        Ok(retained)
    }

    fn resolve_source_path(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.source_root.join(path)
        };
        AbsPath::canonicalize_or_existing_ancestor(&resolved)
    }

    fn normalize_module_path(path: &str) -> PathBuf {
        if path.starts_with('\0') {
            return PathBuf::from(path);
        }
        AbsPath::canonicalize_or_existing_ancestor(Path::new(path))
    }

    fn read_json(&self, path: &Path) -> HotReloadResult<serde_json::Value> {
        let bytes = std::fs::read(path).map_err(|source| HotReloadError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        serde_json::from_slice(&bytes).map_err(|source| HotReloadError::Json {
            path: path.to_path_buf(),
            source,
        })
    }

    fn write_json(&self, path: &Path, value: &serde_json::Value) -> HotReloadResult<()> {
        let bytes = serde_json::to_vec_pretty(value).map_err(|source| HotReloadError::Json {
            path: path.to_path_buf(),
            source,
        })?;
        std::fs::write(path, bytes).map_err(|source| HotReloadError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

impl<'a> HotReloadProcessor<'a> {
    pub fn new(layout: &'a ModuleBuildLayout<'a>, project_root: &'a Path) -> Self {
        Self {
            layout,
            project_root,
            standalone: None,
        }
    }

    pub(crate) fn with_standalone(mut self, run: Option<&'a StandaloneHotReload>) -> Self {
        self.standalone = run;
        self
    }

    /// ModuleHotreloadMode.generateAbc uses isFirstBuild independently of
    /// watch mode. Snapshot the IDE's change list before running any plugins.
    pub(crate) fn prepare_standalone(
        &self,
        action: BuildAction,
        patch_config: Option<&serde_json::Value>,
    ) -> HotReloadResult<StandaloneHotReload> {
        let config = self.parse_patch_config(patch_config)?;
        let (destination, changed) = if action == BuildAction::HotReload {
            let path = config
                .changed_file_list
                .ok_or(HotReloadError::InvalidPatchPath {
                    field: "changedFileList",
                })?;
            let changed = self.read_changed_files(&path, true)?;
            if changed.paths.is_empty() {
                return Err(HotReloadError::NoChanges(path));
            }
            if changed.paths.iter().any(|path| path.ends_with(".json")) {
                return Err(HotReloadError::RestartRequired(
                    "JSON updates cannot be hot reloaded".into(),
                ));
            }
            let symbols = config.old_map_dir.join("symbolMap.map");
            if !symbols.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
                return Err(HotReloadError::MissingBaseline(symbols));
            }
            let patch = config
                .patch_abc_dir
                .ok_or(HotReloadError::InvalidPatchPath {
                    field: "patchAbcPath",
                })?;
            if self.canonical_or_lexical(&patch) == self.canonical_or_lexical(&config.old_map_dir) {
                return Err(HotReloadError::RestartRequired(
                    "patchAbcPath would overwrite the debug baseline".into(),
                ));
            }
            (patch, Some(changed))
        } else {
            (config.old_map_dir, None)
        };
        if self.canonical_or_lexical(&destination)
            == self.canonical_or_lexical(&self.layout.loader_out_dir().join("ets"))
        {
            return Err(HotReloadError::RestartRequired(
                "use a separate output directory to preserve normal build artifacts".into(),
            ));
        }
        std::fs::create_dir_all(&destination).map_err(|source| HotReloadError::Io {
            path: destination.clone(),
            source,
        })?;
        let stage = tempfile::Builder::new()
            .prefix(".arkdown-")
            .tempdir_in(&destination)
            .map_err(|source| HotReloadError::Io {
                path: destination.clone(),
                source,
            })?;
        Ok(StandaloneHotReload {
            stage,
            destination,
            changed,
        })
    }

    pub fn compile_plan(
        &self,
        input: HotReloadCompileInput<'_>,
    ) -> HotReloadResult<Option<HotReloadCompilePlan>> {
        let standalone = self.standalone;
        self.validate_resource_model(input.compile_mode, input.compile_api)?;
        let config = self.parse_patch_config(input.patch_config)?;
        let symbol_map_path = config.old_map_dir.join("symbolMap.map");
        if !standalone.map_or(input.incremental, |run| run.changed.is_some()) {
            return Ok(Some(HotReloadCompilePlan {
                phase: HotReloadCompilePhase::Initial,
                module_source_files: input.module_source_files.to_vec(),
                modules_abc_path: input.base_modules_abc_path.to_path_buf(),
                reload: Ts2abcReloadPlan {
                    mode: Ts2abcReloadMode::Dump,
                    symbol_table_path: standalone.map_or(symbol_map_path, |run| {
                        run.stage.path().join("symbolMap.map")
                    }),
                },
                compile_entry_override: None,
            }));
        }

        let watch_changes;
        let changed = if let Some(changes) = standalone.and_then(|run| run.changed.as_ref()) {
            changes
        } else {
            let changed_file_list =
                config
                    .changed_file_list
                    .ok_or(HotReloadError::InvalidPatchPath {
                        field: "changedFileList",
                    })?;
            if !changed_file_list.is_file() {
                return Ok(None);
            }
            watch_changes = self.read_changed_files(&changed_file_list, false)?;
            if watch_changes.paths.is_empty()
                || watch_changes
                    .paths
                    .iter()
                    .any(|path| path.ends_with(".json"))
            {
                return Ok(None);
            }
            &watch_changes
        };
        let compile_entry_override = changed
            .paths
            .iter()
            .map(|path| match changed.version {
                ChangedFileListVersion::V1 => self
                    .layout
                    .source()
                    .ets()
                    .join(path)
                    .to_string_lossy()
                    .into_owned(),
                ChangedFileListVersion::V2 => path.clone(),
            })
            .collect::<Vec<_>>();
        let changed_paths = changed
            .paths
            .iter()
            .map(|path| self.resolve_changed_path(path, changed.version))
            .collect::<Vec<_>>();
        let selected = self.select_module_sources(input.module_source_files, &changed_paths)?;
        if selected.is_empty() {
            return Ok(None);
        }

        let Some(patch_abc_dir) = config.patch_abc_dir else {
            return Err(HotReloadError::InvalidPatchPath {
                field: "patchAbcPath",
            });
        };
        let source_maps_path = input
            .source_maps_path
            .filter(|path| path.is_file())
            .ok_or_else(|| {
                HotReloadError::MissingSourceMap(
                    input
                        .source_maps_path
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| self.layout.loader_out_source_maps()),
                )
            })?;
        let patch_abc_dir = standalone.map_or(patch_abc_dir, |run| run.stage.path().to_owned());
        self.write_patch_source_maps(source_maps_path, &patch_abc_dir, &selected)?;

        Ok(Some(HotReloadCompilePlan {
            phase: HotReloadCompilePhase::Incremental,
            module_source_files: selected,
            modules_abc_path: patch_abc_dir.join("modules.abc"),
            reload: Ts2abcReloadPlan {
                mode: Ts2abcReloadMode::Hot,
                symbol_table_path: symbol_map_path,
            },
            compile_entry_override: Some(compile_entry_override),
        }))
    }

    /// Initialize `changedFileList` to an empty v1 payload on the first
    /// hot-reload build, matching upstream `developtools_ace_ets2bundle`
    /// `compiler/src/interop/main.js:704-708`.
    pub fn initialize_watch_changed_file_list(
        &self,
        patch_config: Option<&serde_json::Value>,
    ) -> HotReloadResult<()> {
        let config = self.parse_patch_config(patch_config)?;
        if patch_config
            .and_then(|config| config.get("removeChangedFileListInSdk"))
            .and_then(serde_json::Value::as_str)
            == Some("true")
        {
            return Ok(());
        }
        let Some(changed_file_list) = config.changed_file_list else {
            return Ok(());
        };
        if let Some(parent) = changed_file_list.parent() {
            std::fs::create_dir_all(parent).map_err(|source| HotReloadError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let bytes = serde_json::to_vec(&serde_json::json!({
          "modifiedFiles": [],
          "removedFiles": [],
        }))
        .map_err(|source| HotReloadError::Json {
            path: changed_file_list.clone(),
            source,
        })?;
        std::fs::write(&changed_file_list, bytes).map_err(|source| HotReloadError::Io {
            path: changed_file_list,
            source,
        })
    }

    /// Materialize the same v1 changed-file handoff produced by the SDK
    /// `watchChangedFiles.beforeBuild` plugin. The plugin accumulates modified
    /// files for the lifetime of the watch worker and records paths relative to
    /// `projectConfig.projectPath` (`src/main/ets`).
    pub fn write_watch_changed_file_list(
        &self,
        patch_config: Option<&serde_json::Value>,
        events: &[WatchEvent],
    ) -> HotReloadResult<()> {
        let config = self.parse_patch_config(patch_config)?;
        if patch_config
            .and_then(|config| config.get("removeChangedFileListInSdk"))
            .and_then(serde_json::Value::as_str)
            == Some("true")
        {
            return Ok(());
        }
        let changed_file_list =
            config
                .changed_file_list
                .ok_or(HotReloadError::InvalidPatchPath {
                    field: "changedFileList",
                })?;
        let mut modified_files = IndexSet::new();
        if changed_file_list.is_file() {
            let bytes = std::fs::read(&changed_file_list).map_err(|source| HotReloadError::Io {
                path: changed_file_list.clone(),
                source,
            })?;
            let value: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|source| HotReloadError::Json {
                    path: changed_file_list.clone(),
                    source,
                })?;
            if let Some(paths) = value
                .get("modifiedFiles")
                .and_then(serde_json::Value::as_array)
            {
                modified_files.extend(
                    paths
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_string),
                );
            }
        }
        let source_root = self.canonical_or_lexical(&self.layout.source().ets());
        // `rollup-plugin-watch-change.js::watchChangeFiles` resets each cache
        // array while `projectConfig.hotReload` is true. Consequently only the
        // last update and the last create/delete event reach `beforeBuild`.
        // Drop `Created` events whose path already vanished on disk so a
        // short-lived temp file cannot leak into `removedFiles`.
        let modified = events
            .iter()
            .rev()
            .find(|event| matches!(event.kind, WatchEventKind::Modified) && event.path.is_file());
        let removed = events.iter().rev().find(|event| match event.kind {
            WatchEventKind::Deleted => true,
            WatchEventKind::Created => event.path.is_file(),
            WatchEventKind::Modified => false,
        });
        if let Some(event) = modified {
            let normalized = self.canonical_or_lexical(&event.path);
            modified_files.insert(
                Self::relative_path(&source_root, &normalized)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        let removed_files = removed
            .map(|event| {
                let normalized = self.canonical_or_lexical(&event.path);
                Self::relative_path(&source_root, &normalized)
                    .to_string_lossy()
                    .into_owned()
            })
            .into_iter()
            .collect::<IndexSet<_>>();
        modified_files.retain(|path| !removed_files.contains(path));
        if let Some(parent) = changed_file_list.parent() {
            std::fs::create_dir_all(parent).map_err(|source| HotReloadError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let bytes = serde_json::to_vec(&serde_json::json!({
          "modifiedFiles": modified_files,
          "removedFiles": removed_files,
        }))
        .map_err(|source| HotReloadError::Json {
            path: changed_file_list.clone(),
            source,
        })?;
        std::fs::write(&changed_file_list, bytes).map_err(|source| HotReloadError::Io {
            path: changed_file_list,
            source,
        })
    }

    pub fn validate_resource_model(
        &self,
        compile_mode: &str,
        compile_api: u32,
    ) -> HotReloadResult<()> {
        if compile_mode.eq_ignore_ascii_case("esmodule") && compile_api >= 9 {
            return Ok(());
        }
        Err(HotReloadError::Prohibited {
            compile_mode: compile_mode.to_string(),
            compile_api,
        })
    }

    fn parse_patch_config(
        &self,
        patch_config: Option<&serde_json::Value>,
    ) -> HotReloadResult<HotReloadPatchConfig> {
        let patch_config = patch_config
            .and_then(serde_json::Value::as_object)
            .ok_or(HotReloadError::MissingPatchConfig)?;
        let mode = patch_config
            .get("mode")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if mode != "hotReload" {
            return Err(HotReloadError::InvalidPatchMode(mode.to_string()));
        }
        let old_map_dir = self.required_config_path(patch_config, "oldMapFilePath")?;
        let changed_file_list = self.optional_config_path(patch_config, "changedFileList")?;
        let patch_abc_dir = self.optional_config_path(patch_config, "patchAbcPath")?;
        Ok(HotReloadPatchConfig {
            old_map_dir,
            changed_file_list,
            patch_abc_dir,
        })
    }

    fn required_config_path(
        &self,
        patch_config: &serde_json::Map<String, serde_json::Value>,
        field: &'static str,
    ) -> HotReloadResult<PathBuf> {
        self.optional_config_path(patch_config, field)?
            .ok_or(HotReloadError::InvalidPatchPath { field })
    }

    fn optional_config_path(
        &self,
        patch_config: &serde_json::Map<String, serde_json::Value>,
        field: &'static str,
    ) -> HotReloadResult<Option<PathBuf>> {
        let Some(value) = patch_config.get(field) else {
            return Ok(None);
        };
        let raw = value
            .as_str()
            .filter(|path| !path.is_empty())
            .ok_or(HotReloadError::InvalidPatchPath { field })?;
        let path = PathBuf::from(raw);
        Ok(Some(if path.is_absolute() {
            lexical_normalize(&path)
        } else {
            lexical_normalize(&self.project_root.join(path))
        }))
    }

    fn read_changed_files(
        &self,
        path: &Path,
        standalone: bool,
    ) -> HotReloadResult<HotReloadChangedFiles> {
        let bytes = std::fs::read(path).map_err(|source| HotReloadError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|source| HotReloadError::Json {
                path: path.to_path_buf(),
                source,
            })?;
        let object = value
            .as_object()
            .ok_or_else(|| HotReloadError::InvalidChangedList {
                path: path.to_path_buf(),
                message: "root must be an object".to_string(),
            })?;
        if standalone {
            if let Some(removed) = object.get("removedFiles") {
                let removed =
                    removed
                        .as_array()
                        .ok_or_else(|| HotReloadError::InvalidChangedList {
                            path: path.to_owned(),
                            message: "removedFiles must be an array".into(),
                        })?;
                if let Some(file) = removed.first() {
                    let file = file
                        .as_str()
                        .ok_or_else(|| HotReloadError::InvalidChangedList {
                            path: path.to_owned(),
                            message: "removedFiles[] must be a string".into(),
                        })?;
                    return Err(HotReloadError::ReinstallRequired(file.into()));
                }
            }
            if let Some(resources) = object.get("resources") {
                if ["resFile", "rawFile"].iter().any(|key| {
                    resources
                        .get(key)
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|items| !items.is_empty())
                }) {
                    return Err(HotReloadError::RestartRequired(
                        "resource changes cannot be hot reloaded as bytecode".into(),
                    ));
                }
            }
        }
        if let Some(v2) = object.get("modifiedFilesV2") {
            let entries = v2
                .as_array()
                .ok_or_else(|| HotReloadError::InvalidChangedList {
                    path: path.to_path_buf(),
                    message: "modifiedFilesV2 must be an array".to_string(),
                })?;
            let mut paths = Vec::new();
            for entry in entries {
                let Some(entry) = entry.as_object() else {
                    continue;
                };
                let Some(file_path) = entry.get("filePath") else {
                    continue;
                };
                let file_path =
                    file_path
                        .as_str()
                        .ok_or_else(|| HotReloadError::InvalidChangedList {
                            path: path.to_path_buf(),
                            message: "modifiedFilesV2[].filePath must be a string".to_string(),
                        })?;
                paths.push(file_path.to_string());
            }
            return Ok(HotReloadChangedFiles {
                version: ChangedFileListVersion::V2,
                paths,
            });
        }
        if let Some(v1) = object.get("modifiedFiles") {
            let entries = v1
                .as_array()
                .ok_or_else(|| HotReloadError::InvalidChangedList {
                    path: path.to_path_buf(),
                    message: "modifiedFiles must be an array".to_string(),
                })?;
            let paths = entries
                .iter()
                .map(|entry| {
                    entry.as_str().map(str::to_string).ok_or_else(|| {
                        HotReloadError::InvalidChangedList {
                            path: path.to_path_buf(),
                            message: "modifiedFiles[] must be a string".to_string(),
                        }
                    })
                })
                .collect::<HotReloadResult<Vec<_>>>()?;
            return Ok(HotReloadChangedFiles {
                version: ChangedFileListVersion::V1,
                paths,
            });
        }
        Ok(HotReloadChangedFiles {
            version: ChangedFileListVersion::V1,
            paths: Vec::new(),
        })
    }

    fn resolve_changed_path(&self, path: &str, version: ChangedFileListVersion) -> PathBuf {
        let path = Path::new(path);
        let resolved = match version {
            ChangedFileListVersion::V1 => self.layout.source().ets().join(path),
            ChangedFileListVersion::V2 if path.is_absolute() => path.to_path_buf(),
            ChangedFileListVersion::V2 => self.project_root.join(path),
        };
        self.canonical_or_lexical(&resolved)
    }

    fn select_module_sources(
        &self,
        module_source_files: &[HvigorModuleSourceFile],
        changed_paths: &[PathBuf],
    ) -> HotReloadResult<Vec<HvigorModuleSourceFile>> {
        let mut source_by_path = HashMap::with_capacity(module_source_files.len());
        for (index, source) in module_source_files.iter().enumerate() {
            let module_id = source
                .module_id
                .split(['?', '#'])
                .next()
                .unwrap_or(source.module_id.as_str());
            source_by_path
                .entry(self.canonical_or_lexical(Path::new(module_id)))
                .or_insert(index);
        }
        let mut selected = Vec::new();
        let mut selected_indices = BTreeSet::new();
        for path in changed_paths {
            let Some(index) = source_by_path.get(path).copied() else {
                if self.standalone.is_some() {
                    return Err(HotReloadError::RestartRequired(format!(
                        "{} is outside the compiled module graph",
                        path.display()
                    )));
                }
                continue;
            };
            if selected_indices.insert(index) {
                selected.push(module_source_files[index].clone());
            }
        }
        Ok(selected)
    }

    fn write_patch_source_maps(
        &self,
        input: &Path,
        patch_abc_dir: &Path,
        selected: &[HvigorModuleSourceFile],
    ) -> HotReloadResult<()> {
        let bytes = std::fs::read(input).map_err(|source| HotReloadError::Io {
            path: input.to_path_buf(),
            source,
        })?;
        let source_maps: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|source| HotReloadError::Json {
                path: input.to_path_buf(),
                source,
            })?;
        let source_maps =
            source_maps
                .as_object()
                .ok_or_else(|| HotReloadError::InvalidChangedList {
                    path: input.to_path_buf(),
                    message: "sourceMaps.map root must be an object".to_string(),
                })?;
        let mut filtered = serde_json::Map::new();
        for source in selected {
            if let Some(value) = source_maps.get(&source.source_file) {
                filtered.insert(source.source_file.clone(), value.clone());
            } else if self.standalone.is_some() {
                return Err(HotReloadError::RestartRequired(format!(
                    "missing source map for {}",
                    source.source_file
                )));
            }
        }
        std::fs::create_dir_all(patch_abc_dir).map_err(|source| HotReloadError::Io {
            path: patch_abc_dir.to_path_buf(),
            source,
        })?;
        let output = patch_abc_dir.join("sourceMaps.map");
        let bytes =
            serde_json::to_vec_pretty(&serde_json::Value::Object(filtered)).map_err(|source| {
                HotReloadError::Json {
                    path: output.clone(),
                    source,
                }
            })?;
        std::fs::write(&output, bytes).map_err(|source| HotReloadError::Io {
            path: output,
            source,
        })
    }

    fn canonical_or_lexical(&self, path: &Path) -> PathBuf {
        AbsPath::canonicalize_or_existing_ancestor(path)
    }

    /// Platform-native lexical equivalent of Node's `path.relative`.
    fn relative_path(from: &Path, to: &Path) -> PathBuf {
        let from = lexical_normalize(from);
        let to = lexical_normalize(to);
        let from_components = from.components().collect::<Vec<_>>();
        let to_components = to.components().collect::<Vec<_>>();
        let same_anchor = match (from_components.first(), to_components.first()) {
            (Some(Component::Prefix(left)), Some(Component::Prefix(right))) => left == right,
            (Some(Component::RootDir), Some(Component::RootDir)) => true,
            (Some(Component::Prefix(_) | Component::RootDir), _)
            | (_, Some(Component::Prefix(_) | Component::RootDir)) => false,
            _ => true,
        };
        if !same_anchor {
            return to;
        }
        let common = from_components
            .iter()
            .zip(&to_components)
            .take_while(|(left, right)| left == right)
            .count();
        let mut relative = PathBuf::new();
        for component in &from_components[common..] {
            if matches!(component, Component::Normal(_)) {
                relative.push("..");
            }
        }
        for component in &to_components[common..] {
            relative.push(component.as_os_str());
        }
        relative
    }
}
