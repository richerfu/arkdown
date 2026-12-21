//! N-API-facing build service.
//!
//! The npm JavaScript CLI owns argument parsing and process lifecycle. This
//! service accepts an already typed request and never reads command-line argv.

use std::sync::Arc;

use crate::bundle_plan::BundleRuntime;
use crate::coordinator::BuildOutput;
use crate::project_checker::ProjectSemanticRuntime;
use crate::request::BuildRequest;
use anyhow::Result;
use arkdown::plugins::factory::PackagePlugin;

pub struct BuildService {
    request: BuildRequest,
    package_plugins: Vec<PackagePlugin>,
}

impl BuildService {
    /// Keep request diagnostics attached when handing synchronous work to Tokio.
    pub(crate) fn spawn_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        tokio::task::spawn_blocking(move || tracing::dispatcher::with_default(&dispatch, work))
    }

    pub fn new(request: BuildRequest) -> Self {
        Self {
            request,
            package_plugins: Vec::new(),
        }
    }

    pub fn with_package_plugins(mut self, package_plugins: Vec<PackagePlugin>) -> Self {
        self.package_plugins = package_plugins;
        self
    }

    pub async fn execute(self) -> Result<BuildOutput> {
        let retain_bundle_graph = self.request.watch
            || self.request.preview
            || (self.request.action.is_watch_hot_reload()
                && self.request.watch_invalidation.is_none());
        if retain_bundle_graph {
            let mut bundle_runtime = BundleRuntime::default();
            let mut semantic_runtime = ProjectSemanticRuntime::default();
            // Erase the coordinator future here so the public N-API build
            // future does not recursively embed the complete stage/watch
            // state machine in its layout.
            let result = Box::pin(
                self.execute_inner(Some(&mut bundle_runtime), Some(&mut semantic_runtime)),
            )
            .await;
            semantic_runtime.close();
            let bundle_close_result = bundle_runtime.close().await;
            let output = result?;
            bundle_close_result?;
            Ok(output)
        } else {
            Box::pin(self.execute_inner(None, None)).await
        }
    }

    pub(crate) async fn execute_with_runtimes(
        self,
        bundle_runtime: &mut BundleRuntime,
        semantic_runtime: &mut ProjectSemanticRuntime,
    ) -> Result<BuildOutput> {
        self.execute_inner(Some(bundle_runtime), Some(semantic_runtime))
            .await
    }

    async fn execute_inner(
        self,
        bundle_runtime: Option<&mut BundleRuntime>,
        semantic_runtime: Option<&mut ProjectSemanticRuntime>,
    ) -> Result<BuildOutput> {
        use arkdown_config::ArkdownConfigLoader;
        use arkdown_session::BuildSessionBuilder;

        let request = self.request;
        let mut progress = crate::progress::Progress::new();
        progress.step(1, 6, "Preparing project");
        let package_plugins = self.package_plugins;
        let project_root = request
            .project
            .clone()
            .unwrap_or_else(|| std::env::current_dir().expect("failed to get current directory"));

        let mode = request.build_mode();
        let target = request.output_target()?;
        if request.action.is_standalone_reload()
            && (request.watch
                || request.preview
                || request.watch_invalidation.is_some()
                || !matches!(
                    target,
                    arkdown_core::OutputTarget::Hap | arkdown_core::OutputTarget::Hsp
                ))
        {
            anyhow::bail!("ARKDOWN_HOT_RELOAD_UNSUPPORTED: one-shot hot reload requires a non-watch HAP or HSP build");
        }
        let mut config = ArkdownConfigLoader::new(
            &project_root,
            mode,
            target,
            request.product.as_deref(),
            None,
        )
        .load()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
        if request.action.is_standalone_reload() && !config.is_debug() {
            anyhow::bail!(
                "ARKDOWN_HOT_RELOAD_UNSUPPORTED: one-shot hot reload requires a debug build"
            );
        }
        if let Some(build_version) = request.build_version.as_ref() {
            config.product.build_version = Some(build_version.clone());
        }
        // Language selection: explicit request > selected product > default 1.1.
        // Product-configured 1.2 is intentional and supported without a CLI flag;
        // do not treat this fallback as a parity gap or force it back to 1.1.
        let arkts_version = request
            .arkts_version
            .unwrap_or(config.product.arkts_version);
        if request.action.is_standalone_reload() && arkts_version.is_static() {
            anyhow::bail!("ARKDOWN_ARKTS12_RELOAD_UNSUPPORTED: the static SDK driver does not expose the 1.1 hot/cold reload protocol");
        }
        let config = Arc::new(config);
        crate::signing::BuildSigningPlan::resolve(&request, config.as_ref())?;

        let mut session_builder =
            BuildSessionBuilder::new(config.clone()).with_arkts_language_version(arkts_version);
        if let Some(parameter_file_override) = request.parameter_file_override.clone() {
            session_builder = session_builder.with_parameter_file_override(parameter_file_override);
        }
        let session = Self::spawn_blocking(move || {
            session_builder
                .build()
                .map(Arc::new)
                .map_err(|error| anyhow::anyhow!("{error}"))
        })
        .await
        .map_err(|error| anyhow::anyhow!("build startup worker failed: {error}"))??;
        if let (Some(name), None) = (
            &request.build_target_name,
            &request.hvigor_properties.align_target,
        ) {
            for module in crate::module_plan::ModuleSelectionPlanner::build_modules_for_target(
                &config,
                request.module.as_deref(),
            )? {
                crate::planning::ModuleTargetSelection::requested_target(
                    &config, &session, module, name,
                )?;
            }
        }
        progress.done();

        if request.target == "app" {
            let coordinator =
                super::app_coordinator::AppBuildCoordinator::new(session, config, request)
                    .with_package_plugins(package_plugins);
            return coordinator.execute().await;
        }

        let coordinator = super::coordinator::BuildCoordinator::new(session, config, request)
            .with_package_plugins(package_plugins);
        let output = match bundle_runtime {
            Some(bundle_runtime) => {
                coordinator
                    .execute_with_runtimes(
                        bundle_runtime,
                        semantic_runtime.expect("bundle and semantic runtimes are paired"),
                    )
                    .await?
            }
            None => coordinator.execute().await?,
        };
        tracing::debug!(artifacts = output.artifact_paths.len(), "build completed");
        Ok(output)
    }
}
