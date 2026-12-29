//! [`BuildSessionBuilder`] — orchestrates all startup reads and constructs
//! the immutable [`BuildSession`].

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use thiserror::Error;

use arkdown_config::build_profile::BuildOptionProfileInventory;
use arkdown_config::{ArkdownCustomConfigLoader, EvaluatedProjectModel};
use arkdown_core::{ArkdownConfig, ArktsLanguageVersion};

use crate::fingerprint::{FingerprintError, InputFingerprintRequest, InputFingerprintSet};
use crate::paths::PathResolver;
use crate::profiles::store::{ProfileStore, ProfileStoreError};
use crate::project::snapshot::{ProjectSnapshot, ProjectSnapshotError};
use crate::sdk::snapshot::{SdkSnapshot, SdkSnapshotError};
use crate::session::BuildSession;
use crate::source_store::SourceStore;
use crate::WatchPlanInput;

/// Errors produced during session construction.
#[derive(Debug, Error)]
pub enum BuildSessionError {
    /// The project root directory does not exist.
    #[error("project root not found: {0}")]
    ProjectRootNotFound(PathBuf),

    /// A required config file could not be read.
    #[error("config error: {0}")]
    Config(String),

    /// SDK config could not be converted to a session snapshot.
    #[error("SDK error: {0}")]
    Sdk(#[from] SdkSnapshotError),

    /// Profile store discovery failed.
    #[error("profile store error: {0}")]
    Profile(#[from] ProfileStoreError),

    /// Project/module/package startup snapshot construction failed.
    #[error("project snapshot error: {0}")]
    Project(#[source] Box<ProjectSnapshotError>),

    /// Input fingerprinting failed.
    #[error("fingerprint error: {0}")]
    Fingerprint(#[from] FingerprintError),

    /// An I/O error occurred during startup discovery.
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl From<ProjectSnapshotError> for BuildSessionError {
    fn from(value: ProjectSnapshotError) -> Self {
        Self::Project(Box::new(value))
    }
}

/// Builds an immutable [`BuildSession`] from a project root and configuration.
///
/// All startup I/O (reading manifests, packages, profiles, SDK metadata,
/// resource inventories, and fingerprints) happens inside [`build`].
///
/// Later stages consume the resulting snapshots and never re-read startup
/// inputs.
#[derive(Debug)]
pub struct BuildSessionBuilder {
    /// Normalized build config from startup config loading.
    pub config: Arc<ArkdownConfig>,
    /// Hvigor CLI `parameterFile` extra-parameter override.
    pub parameter_file_override: Option<PathBuf>,
    /// Explicit ArkTS language selected by the arkdown invocation.
    pub arkts_language_version: ArktsLanguageVersion,
    /// Pre-evaluated Hvigor project model (zero second disk reads when present).
    pub evaluated_model: Option<Arc<EvaluatedProjectModel>>,
}

impl BuildSessionBuilder {
    /// Construct a new builder from the normalized build config.
    pub fn new(config: Arc<ArkdownConfig>) -> Self {
        Self {
            config,
            parameter_file_override: None,
            arkts_language_version: ArktsLanguageVersion::default(),
            evaluated_model: None,
        }
    }

    pub fn with_parameter_file_override(mut self, path: PathBuf) -> Self {
        self.parameter_file_override = Some(path);
        self
    }

    /// Select the ArkTS compiler language for the whole build invocation.
    ///
    /// Callers must opt in explicitly; the builder default remains ArkTS 1.1.
    pub fn with_arkts_language_version(mut self, version: ArktsLanguageVersion) -> Self {
        self.arkts_language_version = version;
        self
    }

    /// Supply an already evaluated project model so session construction
    /// consumes in-memory configuration mutations with zero second disk reads
    /// and includes Hvigor script/environment inputs in cache fingerprints.
    pub fn with_evaluated_project_model(mut self, model: Arc<EvaluatedProjectModel>) -> Self {
        self.evaluated_model = Some(model);
        self
    }

    /// Build the session, performing all startup I/O.
    ///
    /// This is the only phase that reads project/module/package metadata,
    /// SDK manifests, profile files, and resource trees.
    ///
    /// # Errors
    ///
    /// Returns a [`BuildSessionError`] if any required startup read fails.
    pub fn build(self) -> Result<BuildSession, BuildSessionError> {
        if !self.config.project_root.is_dir() {
            return Err(BuildSessionError::ProjectRootNotFound(
                self.config.project_root.clone(),
            ));
        }

        // Phase 1: Build project and module snapshots.
        let project = if let Some(evaluated_model) = self.evaluated_model.as_deref() {
            ProjectSnapshot::from_evaluated_model(
                &self.config,
                evaluated_model,
                self.parameter_file_override.clone(),
            )?
        } else {
            ProjectSnapshot::from_config_with_parameter_file(
                &self.config,
                self.parameter_file_override.clone(),
            )?
        };

        // Phase 2: Build SDK snapshot.
        let sdk = SdkSnapshot::from_config_for_runtime_with_arkts(
            &self.config.sdk_config,
            &self.config.product.runtime_os,
            self.arkts_language_version,
        )?;

        // Phase 3: Build path resolver.
        let paths = PathResolver::new(self.config.project_root.clone());

        // Phase 4: Build profile store.
        let profiles = ProfileStore::discover_project(&project)?;

        // Phase 5: Load Arkdown-owned project overrides once. Later stages
        // consume this immutable snapshot rather than re-reading the file.
        let custom_config = ArkdownCustomConfigLoader::new(&self.config.project_root)
            .load()
            .map_err(|error| BuildSessionError::Config(error.to_string()))?;

        // Phase 6: Parse project/module target and build-option models once.
        let build_options = if let Some(evaluated_model) = self.evaluated_model.as_deref() {
            BuildOptionProfileInventory::from_evaluated_model(evaluated_model, &custom_config)
        } else {
            BuildOptionProfileInventory::load_with_custom_config(
                &self.config.project_root,
                &self.config.modules,
                &custom_config,
            )
        }
        .map_err(|error| BuildSessionError::Config(error.to_string()))?;

        // Phase 7: Capture source contents once. Transform snapshots and
        // built-in Rolldown adapters borrow this immutable inventory instead
        // of walking or re-reading project/package source trees.
        let source_inventory_roots = self.sdk_source_inventory_roots(&sdk, &build_options);
        let source_store = SourceStore::discover_project(
            &project,
            &source_inventory_roots,
            self.arkts_language_version,
        )
        .map_err(|source| BuildSessionError::Io {
            path: self.config.project_root.clone(),
            source,
        })?;

        // Phase 8: Build input fingerprints.
        let fingerprints = InputFingerprintSet::build(InputFingerprintRequest {
            config: &self.config,
            project: &project,
            profiles: &profiles,
            sdk: &sdk,
            custom_config: &custom_config,
            arkts_language_version: self.arkts_language_version,
            source_store: &source_store,
            evaluated_model: self.evaluated_model.as_deref(),
        })?;

        let extra_script_files: Vec<PathBuf> = self
            .evaluated_model
            .as_deref()
            .map(|model| model.script_files.iter().cloned().collect())
            .unwrap_or_default();
        let evaluated_env_writes = Arc::new(
            self.evaluated_model
                .as_deref()
                .map(|model| model.env_writes.clone())
                .unwrap_or_default(),
        );

        Ok(BuildSession {
            watch_inputs: Arc::new(WatchPlanInput::from_project_with_scripts(
                &project,
                custom_config.source_path(),
                &extra_script_files,
            )),
            project: Arc::new(project),
            sdk: Arc::new(sdk),
            paths: Arc::new(paths),
            fingerprints: Arc::new(fingerprints),
            profiles: Arc::new(profiles),
            build_options: Arc::new(build_options),
            custom_config: Arc::new(custom_config),
            source_store: Arc::new(source_store),
            arkts_language_version: self.arkts_language_version,
            evaluated_env_writes,
        })
    }

    fn sdk_source_inventory_roots(
        &self,
        sdk: &SdkSnapshot,
        build_options: &BuildOptionProfileInventory,
    ) -> Vec<PathBuf> {
        let mut roots = BTreeSet::new();
        // `ets_checker.ts::serviceChecker` and the source transform both use
        // ets-loader's `globalModulePaths` as their SDK declaration module
        // environment. Capture it for every build mode so the OXC checker and
        // transform stages consume one immutable session snapshot.
        roots.extend(sdk.global_module_paths.iter().cloned());
        // ets_checker.ts::readDeaclareFiles adds the loader's declarations
        // as global roots, independently of import-resolved SDK API modules.
        roots.insert(self.config.sdk_config.ets_loader_path.join("declarations"));
        // `ConfigResolver.collectSystemApiWhitelist` performs this inventory
        // only for non-debuggable (release-like) obfuscated builds. Capture the
        // same inputs once at session startup whenever project-level or any
        // module target's effective buildOption resolves to `debuggable: false`.
        if self.config.is_release_like()
            || build_options.any_module_target_non_debuggable(
                &self.config.product.name,
                &self.config.build_mode,
            )
        {
            roots.extend(sdk.arkguard_source_roots());
        }
        roots.into_iter().collect()
    }
}
