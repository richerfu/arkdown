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
        use arkdown_session::BuildSessionBuilder;

        let mut request = self.request;
        let mut progress = crate::progress::Progress::new();
        progress.step(1, 6, "Preparing project");
        let mut package_plugins = self.package_plugins;
        // Preserve the caller's unmutated baseline request and explicit plugins
        // so watch rebuild cycles re-evaluate Hvigor scripts and properties
        // cleanly without accumulating stale properties or duplicate plugins.
        let watch_baseline_request = request.clone();
        let watch_baseline_plugins = package_plugins.clone();
        let project_root = request
            .project
            .clone()
            .unwrap_or_else(|| std::env::current_dir().expect("failed to get current directory"));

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

        let eval_request =
            crate::configuration_evaluator::ConfigurationEvaluationRequest::from_build_request(
                project_root,
                &request,
            )?;
        let mut evaluated_model =
            crate::configuration_evaluator::ProjectConfigurationEvaluator::new(eval_request)
                .evaluate()
                .await?;
        crate::configuration_evaluator::HvigorRuntimePropertyApplier::apply(
            &mut request,
            &evaluated_model.explicit_properties,
        );

        if request.action.is_standalone_reload() && !evaluated_model.config.is_debug() {
            anyhow::bail!(
                "ARKDOWN_HOT_RELOAD_UNSUPPORTED: one-shot hot reload requires a debug build"
            );
        }
        if let Some(build_version) = request.build_version.as_ref() {
            evaluated_model.config.product.build_version = Some(build_version.clone());
        }
        // Language selection: explicit request > selected product > default 1.1.
        // Product-configured 1.2 is intentional and supported without a CLI flag;
        // do not treat this fallback as a parity gap or force it back to 1.1.
        let arkts_version = request
            .arkts_version
            .unwrap_or(evaluated_model.config.product.arkts_version);
        if request.action.is_standalone_reload() && arkts_version.is_static() {
            anyhow::bail!("ARKDOWN_ARKTS12_RELOAD_UNSUPPORTED: the static SDK driver does not expose the 1.1 hot/cold reload protocol");
        }

        let config = Arc::new(evaluated_model.config.clone());
        let evaluated_model = Arc::new(evaluated_model);
        crate::signing::BuildSigningPlan::resolve(&request, config.as_ref())?;

        let mut session_builder = BuildSessionBuilder::new(config.clone())
            .with_arkts_language_version(arkts_version)
            .with_evaluated_project_model(Arc::clone(&evaluated_model));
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
        let active_compile_plugins = ActiveCompilePluginSelector::select(
            &evaluated_model.compile_plugins,
            &config,
            &session,
            &request,
        )?;
        if !active_compile_plugins.is_empty() {
            let Some(host) = request.compile_plugin_host.as_ref() else {
                anyhow::bail!(
                    "ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED: build discovered {} Hvigor compile plugin(s), but no JavaScript compile plugin host is attached",
                    active_compile_plugins.len()
                );
            };
            let loaded_plugins = host.load_compile_plugins(&active_compile_plugins).await?;
            let mut merged = Vec::with_capacity(loaded_plugins.len() + package_plugins.len());
            merged.extend(loaded_plugins);
            merged.extend(package_plugins);
            package_plugins = merged;
        }
        progress.done();

        if request.target == "app" {
            let coordinator =
                super::app_coordinator::AppBuildCoordinator::new(session, config, request)
                    .with_package_plugins(package_plugins);
            return coordinator.execute().await;
        }

        let coordinator = super::coordinator::BuildCoordinator::new(session, config, request)
            .with_package_plugins(package_plugins)
            .with_watch_baseline(watch_baseline_request, watch_baseline_plugins);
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

/// Filters discovered Hvigor compile plugins down to only the modules and
/// targets participating in the active build invocation (including transitive
/// local source dependency modules).
struct ActiveCompilePluginSelector;

impl ActiveCompilePluginSelector {
    fn select(
        discovered: &[crate::request::EvaluatedCompilePlugin],
        config: &arkdown_core::ArkdownConfig,
        session: &arkdown_session::BuildSession,
        request: &BuildRequest,
    ) -> Result<Vec<crate::request::EvaluatedCompilePlugin>> {
        if discovered.is_empty() {
            return Ok(Vec::new());
        }

        let primary_modules: Vec<&arkdown_core::ModuleConfig> = if request.target == "app" {
            config
                .modules
                .iter()
                .filter(|module| {
                    module
                        .module_type
                        .matches_output_target(&arkdown_core::OutputTarget::Hap)
                        || module
                            .module_type
                            .matches_output_target(&arkdown_core::OutputTarget::Hsp)
                })
                .collect()
        } else {
            crate::module_plan::ModuleSelectionPlanner::build_modules_for_target(
                config,
                request.module.as_deref(),
            )?
        };

        let planned_targets =
            crate::planning::TargetBuildExecutionPlan::new(config, &session.build_options, request)
                .target_names;
        let mut active_targets_by_module: std::collections::BTreeMap<
            String,
            std::collections::BTreeSet<String>,
        > = std::collections::BTreeMap::new();

        for module in &primary_modules {
            let entry = active_targets_by_module
                .entry(module.name.clone())
                .or_default();
            if planned_targets.is_empty() {
                let resolved = crate::planning::ModuleTargetSelection::resolve_build(
                    config,
                    &session.build_options,
                    module,
                    request.build_target_name.as_deref(),
                    &request.hvigor_properties,
                );
                entry.insert(resolved.target.name);
            } else {
                for target_name in &planned_targets {
                    let resolved = crate::planning::ModuleTargetSelection::resolve_build(
                        config,
                        &session.build_options,
                        module,
                        Some(target_name.as_str()),
                        &request.hvigor_properties,
                    );
                    entry.insert(resolved.target.name);
                }
            }
        }

        let modules_by_root: std::collections::BTreeMap<
            std::path::PathBuf,
            &arkdown_core::ModuleConfig,
        > = config
            .modules
            .iter()
            .map(|module| {
                (
                    arkdown_path::canonicalize_or_owned(&module.src_path),
                    module,
                )
            })
            .collect();

        let mut dep_modules: Vec<&arkdown_core::ModuleConfig> = Vec::new();
        for module in &primary_modules {
            for dep in
                crate::module_plan::ModuleSelectionPlanner::resource_modules_for_build_with_session(
                    config,
                    Some(session),
                    module,
                )
            {
                if dep.name != module.name {
                    dep_modules.push(dep);
                }
            }
            if let Some(module_ctx) = session.module_context(&module.name) {
                for node in module_ctx.deps.nodes.values() {
                    if let Some(pkg_root) = node.package_root.as_deref() {
                        let canonical = arkdown_path::canonicalize_or_owned(pkg_root);
                        if let Some(&dep_mod) = modules_by_root.get(&canonical) {
                            dep_modules.push(dep_mod);
                        }
                    }
                }
            }
        }

        for dep_module in dep_modules {
            let resolved = crate::planning::ModuleTargetSelection::resolve_build(
                config,
                &session.build_options,
                dep_module,
                None,
                &request.hvigor_properties,
            );
            active_targets_by_module
                .entry(dep_module.name.clone())
                .or_default()
                .insert(resolved.target.name);
        }

        Ok(discovered
            .iter()
            .filter(|plugin| {
                let Some(targets) = active_targets_by_module.get(&plugin.module_name) else {
                    return false;
                };
                match plugin.target_name.as_deref() {
                    None => true,
                    Some(target_name) => targets.contains(target_name),
                }
            })
            .cloned()
            .collect())
    }
}
