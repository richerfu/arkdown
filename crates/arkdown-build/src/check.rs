//! Native OXC-backed standalone ArkTS checking.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;

use arkdown::plugins::ets_transform::{ArktsSourceChecker, ComponentMetadata};
use arkdown_core::{ArkdownConfig, ModuleConfig};
use arkdown_ets_checker::NativeOhSdkPluginHost;
use arkdown_path::ArtifactPathSerializer;
use arkdown_profile::{ProfileDependencyContext, ProfileProcessor};
use arkdown_session::{
    dependency_graph::snapshot::DependencyNodeType, BuildSession, BuildSessionBuilder,
    ModuleCompileContext,
};

use crate::compile_project_config::CompileProjectEntryCollector;
use crate::module_plan::ModuleSelectionPlanner;
use crate::package_resolution::{LocalPackageSourceRootInventory, ModulePackageResolutionPlanner};
use crate::planning::{ModuleBuildConfiguration, ModuleTargetSelection};
use crate::project_checker::ProjectSemanticChecker;
use crate::source_snapshot::TransformSourceSnapshotBuilder;

#[derive(Debug)]
pub struct CheckRequest {
    /// Build target context: hap, hsp, har
    pub target: String,
    /// Scope to a specific module
    pub module: Option<String>,
    /// Select the product providing the SDK and ArkTS language version.
    pub product: Option<String>,
    /// Named module target, independent of the artifact kind.
    pub build_target_name: Option<String>,
    /// Built-in or project-defined build mode.
    pub mode: String,
    /// Project root (default: current directory)
    pub project: Option<PathBuf>,
    /// Enable ArkUI-X cross-platform API validation.
    pub is_crossplatform: bool,
    /// Downgrade cross-platform API diagnostics to warnings.
    pub ignore_crossplatform_check: bool,
    /// Same-process JavaScript host for SDK CommonJS checker plugins.
    pub sdk_plugin_host: Option<Arc<dyn NativeOhSdkPluginHost>>,
    pub heap_reclaimer: Option<Arc<dyn crate::request::BuildHeapReclaimer>>,
    /// Optional Node.js executable for dynamic Hvigor configuration evaluation.
    pub node_executable: Option<PathBuf>,
}

impl Default for CheckRequest {
    fn default() -> Self {
        Self {
            target: "hap".into(),
            module: None,
            product: None,
            build_target_name: None,
            mode: "debug".into(),
            project: None,
            is_crossplatform: false,
            ignore_crossplatform_check: false,
            sdk_plugin_host: None,
            heap_reclaimer: None,
            node_executable: None,
        }
    }
}

impl CheckRequest {
    pub fn resolved_node_executable(&self) -> PathBuf {
        if let Some(executable) = self.node_executable.as_ref() {
            return executable.clone();
        }
        if let Some(node_home) = std::env::var_os("NODE_HOME") {
            return PathBuf::from(node_home)
                .join(arkdown_path::HostPlatform::CURRENT.executable_name("node"));
        }
        PathBuf::from(arkdown_path::HostPlatform::CURRENT.executable_name("node"))
    }
}

pub struct CheckApplication {
    args: CheckRequest,
}

impl CheckApplication {
    pub fn new(args: CheckRequest) -> Self {
        Self { args }
    }

    pub fn execute(self) -> Result<()> {
        let project_root =
            self.args.project.clone().unwrap_or_else(|| {
                std::env::current_dir().expect("failed to get current directory")
            });
        let eval_request =
            crate::configuration_evaluator::ConfigurationEvaluationRequest::from_check_request(
                project_root,
                &self.args,
            )?;
        let evaluated_model = Arc::new(
            crate::configuration_evaluator::ProjectConfigurationEvaluator::new(eval_request)
                .evaluate_blocking()
                .map_err(|error| anyhow::anyhow!("config error: {error}"))?,
        );
        let hvigor_properties =
            crate::configuration_evaluator::HvigorRuntimePropertyApplier::extract_runtime_properties(
                &evaluated_model.explicit_properties,
            );
        let config = Arc::new(evaluated_model.config.clone());
        let modules =
            ModuleSelectionPlanner::select_modules(&config.modules, self.args.module.as_deref())?;
        // Checking follows the configured product language (default 1.1).
        // Product-configured 1.2 is supported without an explicit CLI override;
        // selecting it here is not a parity gap in the version-selection policy.
        let session = Arc::new(
            BuildSessionBuilder::new(config.clone())
                .with_arkts_language_version(config.product.arkts_version)
                .with_evaluated_project_model(Arc::clone(&evaluated_model))
                .build()
                .map_err(|error| anyhow::anyhow!("check session: {error}"))?,
        );
        // Resolve target source roots for all selected packages before checking
        // imports. Keep only their targets and materialize one config at a time.
        let mut local_sources = LocalPackageSourceRootInventory::default();
        let mut targets = Vec::with_capacity(modules.len());
        for module in modules {
            let target = match (
                self.args.build_target_name.as_deref(),
                hvigor_properties.align_target.as_deref(),
            ) {
                (Some(name), None) => {
                    ModuleTargetSelection::requested_target(&config, &session, module, name)?
                }
                (requested, _) => {
                    ModuleTargetSelection::resolve_build(
                        &config,
                        &session.build_options,
                        module,
                        requested,
                        &hvigor_properties,
                    )
                    .target
                }
            };
            local_sources.insert_module(&config, module, &target)?;
            targets.push(target);
        }
        let mut summary = CheckSummary::default();
        for (module, target) in modules.iter().zip(targets) {
            let module_context = session.module_context(&module.name).ok_or_else(|| {
                anyhow::anyhow!(
                    "check session is missing module context for '{}'",
                    module.name
                )
            })?;
            let module_config = ModuleBuildConfiguration::resolve_for_target(
                config.as_ref(),
                session.build_options.as_ref(),
                module,
                target,
            )?;
            let module_summary = CheckModuleRunner {
                config: &module_config.config,
                target_name: &module_config.target_name,
                local_sources: &local_sources,
                session: session.as_ref(),
                module,
                module_context: &module_context,
                is_crossplatform: self.args.is_crossplatform,
                ignore_crossplatform_check: self.args.ignore_crossplatform_check,
                sdk_plugin_host: self.args.sdk_plugin_host.as_ref(),
                heap_reclaimer: self.args.heap_reclaimer.as_ref(),
            }
            .run()?;
            summary.merge(module_summary);
        }
        if summary.errors > 0 {
            let details = if summary.diagnostics.is_empty() {
                String::new()
            } else {
                format!("\n{}", summary.diagnostics.join("\n"))
            };
            anyhow::bail!(
                "ARKDOWN_ETS_CHECK_FAILED: {} error(s) across {} source file(s){}",
                summary.errors,
                summary.files,
                details
            );
        }
        tracing::info!(files = summary.files, "check passed");
        Ok(())
    }
}

struct CheckModuleRunner<'a> {
    config: &'a Arc<ArkdownConfig>,
    target_name: &'a str,
    local_sources: &'a LocalPackageSourceRootInventory,
    session: &'a BuildSession,
    module: &'a ModuleConfig,
    module_context: &'a ModuleCompileContext,
    is_crossplatform: bool,
    ignore_crossplatform_check: bool,
    sdk_plugin_host: Option<&'a Arc<dyn NativeOhSdkPluginHost>>,
    heap_reclaimer: Option<&'a Arc<dyn crate::request::BuildHeapReclaimer>>,
}

impl<'a> CheckModuleRunner<'a> {
    fn run(&self) -> Result<CheckSummary> {
        let package_resolution =
            ModulePackageResolutionPlanner::new(self.module_context, self.local_sources).build()?;
        let module_layout = crate::layout::ModuleBuildLayout::for_output_target_product(
            &self.config.output_target,
            &self.module_context.module.root,
            &self.config.product.name,
            self.target_name,
        );
        let custom_types = ModuleBuildConfiguration::resolve_custom_types(
            self.config,
            self.module,
            self.module_context,
            &module_layout,
            self.target_name,
            &[],
        )?;
        let module_json = self
            .module_context
            .module
            .module_json
            .as_ref()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "check session is missing module.json5 for '{}'",
                    self.module.name
                )
            })?;
        let dependency_context = ProfileDependencyContext::from_session_graph(
            self.config,
            self.module,
            Arc::clone(&self.module_context.deps),
            self.config
                .product
                .version_code
                .unwrap_or(self.session.project.version_code),
        );
        let module_package_name = self
            .module_context
            .module
            .package
            .as_ref()
            .map(|pkg| pkg.name.clone())
            .filter(|name| !name.is_empty());
        let (_, loader_json) = ProfileProcessor::new(Arc::clone(self.config))
            .with_app_json_value(self.session.project.app_json_value.clone())
            .with_multi_projects(self.session.project.multi_projects)
            .with_module_package_name(module_package_name)
            .process_module_with_dependency_context_and_target(
                self.module,
                module_json,
                &dependency_context,
                self.target_name,
            )
            .map_err(|error| anyhow::anyhow!("check profile processing failed: {error}"))?;
        let project_path = PathBuf::from(&loader_json.module_root_path).join("ets");
        let roots = CompileProjectEntryCollector::new(&loader_json, &project_path).collect();
        let mut summary = CheckSummary::default();
        let component_metadata = Arc::new(
            ComponentMetadata::from_ets_loader_path_with_external_declaration_roots(
                &self.config.sdk_config.ets_loader_path,
                self.session.sdk.global_module_paths.as_ref(),
            )?,
        );
        let compile_mode = self
            .module_context
            .module
            .module_json
            .as_ref()
            .and_then(|manifest| manifest.module.compile_mode.as_deref())
            .unwrap_or("esmodule");
        let semantic = ProjectSemanticChecker::new(
            &self.config.project_root,
            &roots,
            &package_resolution,
            component_metadata.as_ref(),
        )
        .with_sdk_plugin_host(self.sdk_plugin_host.cloned())
        .with_heap_reclaimer(self.heap_reclaimer.cloned())
        .with_compile_mode(compile_mode)
        .with_sdk_options(&self.session.sdk)?
        .with_sdk_declaration_roots(
            &self.session.source_store,
            self.session.sdk.global_module_paths.as_ref(),
        )
        .with_builtin_declarations(&self.config.sdk_config.ets_loader_path)
        .with_module_config(
            self.config,
            self.module,
            self.module_context,
            &self.session.project.bundle_type,
        )
        .with_compile_inputs(
            &project_path,
            Some(Path::new(&loader_json.cache_path)),
            &loader_json.package_manager_type,
            Some(&custom_types.compiler_types),
            [
                self.module_context.module.src_main.clone(),
                module_layout
                    .build_profile_for_module(&self.module.module_type, self.target_name)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default(),
                self.module_context.module.root.join("oh_modules"),
                self.config.project_root.join("oh_modules"),
            ],
            loader_json.form_entry_sources.iter().map(PathBuf::from),
        );
        let semantic = if let Some(capabilities) = self
            .module_context
            .module
            .module_json
            .as_ref()
            .and_then(|manifest| {
                self.session
                    .sdk
                    .system_capabilities
                    .select(&manifest.module.device_types)
            }) {
            semantic.with_sdk_validation_context(
                self.is_crossplatform,
                self.ignore_crossplatform_check,
                capabilities.intersection.into_iter().map(String::from),
                capabilities.union.into_iter().map(String::from),
            )
        } else {
            semantic.with_sdk_validation_context(
                self.is_crossplatform,
                self.ignore_crossplatform_check,
                std::iter::empty(),
                std::iter::empty(),
            )
        }
        .run()?;
        summary.files = semantic.checked_sources.len();
        for diagnostic in semantic.diagnostics {
            tracing::error!(module = %self.module.name, diagnostic, "ArkTS native semantic diagnostic");
            summary
                .diagnostics
                .push(format!("[{}] {diagnostic}", self.module.name));
        }
        summary.errors += semantic.errors;
        for warning in semantic.warnings {
            tracing::warn!(module = %self.module.name, diagnostic = warning, "ArkTS native checker warning");
        }
        self.run_oxc_structural_checker(
            &semantic.checked_sources,
            &semantic.type_facts,
            &package_resolution,
            &mut summary,
            component_metadata,
        )?;
        Ok(summary)
    }

    fn run_oxc_structural_checker(
        &self,
        sources: &[PathBuf],
        type_facts: &arkdown_ets_transform::ArktsTypeFactsSnapshot,
        package_resolution: &arkdown_resolver::PackageResolutionPlan,
        summary: &mut CheckSummary,
        component_metadata: Arc<ComponentMetadata>,
    ) -> Result<()> {
        let module_roots: Vec<(String, PathBuf)> = self
            .config
            .modules
            .iter()
            .map(|module| (module.name.clone(), module.src_path.clone()))
            .collect();
        let mut sdk_declaration_roots = self
            .config
            .sdk_config
            .ets_api_dirs_for(self.session.arkts_language_version)
            .into_iter()
            .chain(
                self.config
                    .sdk_config
                    .ets_kits_dirs_for(self.session.arkts_language_version),
            )
            .chain(
                self.config
                    .sdk_config
                    .ets_arkts_dirs_for(self.session.arkts_language_version),
            )
            .collect::<Vec<_>>();
        for root in self.session.sdk.global_module_paths.iter() {
            if !sdk_declaration_roots.contains(root) {
                sdk_declaration_roots.push(root.clone());
            }
        }
        let dependency_source_roots = self
            .module_context
            .deps
            .nodes
            .values()
            .filter(|node| {
                matches!(
                    node.node_type,
                    DependencyNodeType::SourceHar
                        | DependencyNodeType::OhpmSource
                        | DependencyNodeType::IntegratedHsp
                )
            })
            .filter_map(|node| node.package_root.clone())
            .collect::<Vec<_>>();
        let dependency_package_roots = package_resolution
            .sorted_entries()
            .into_iter()
            .filter(|(_, info)| !info.local_source)
            .map(|(name, info)| (name.to_string(), info.pkg_root.clone()))
            .collect::<Vec<_>>();
        let project_sources =
            TransformSourceSnapshotBuilder::new(&module_roots, &dependency_source_roots, &[], &[])
                .with_source_store(&self.session.source_store)
                .with_package_roots(&dependency_package_roots)
                .with_sdk_declaration_roots(&sdk_declaration_roots)
                .build()?;
        let checker = ArktsSourceChecker::new(component_metadata)
            .with_arkts_language_version(self.session.arkts_language_version)
            .with_project_sources(project_sources.clone(), module_roots)
            .with_type_facts(type_facts.clone());
        for path in sources
            .iter()
            .filter(|path| CheckSourceKind::is_arkts_source(path))
        {
            let Some(source) = project_sources.source_text(path) else {
                continue;
            };
            let source_id = match ArtifactPathSerializer::path_to_slash_string(path) {
                Ok(source_id) => source_id,
                Err(error) => {
                    tracing::error!(path = %path.display(), error = %error, "check cannot encode source path");
                    summary.errors += 1;
                    summary
                        .diagnostics
                        .push(format!("[{}] {error}", path.display()));
                    continue;
                }
            };
            let report = checker.check(&source_id, &source);
            for diagnostic in report.diagnostics() {
                if diagnostic.is_error() {
                    tracing::error!(path = %path.display(), diagnostic = %diagnostic, "ArkTS OXC check failed");
                    summary
                        .diagnostics
                        .push(format!("[{}] {diagnostic}", path.display()));
                    summary.errors += 1;
                } else {
                    tracing::warn!(path = %path.display(), diagnostic = %diagnostic, "ArkTS OXC check warning");
                }
            }
        }
        Ok(())
    }
}

struct CheckSourceKind;

impl CheckSourceKind {
    fn is_arkts_source(path: &Path) -> bool {
        matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("ets" | "ts")
        ) && !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".d.ets") || name.ends_with(".d.ts"))
    }
}

#[derive(Default)]
struct CheckSummary {
    files: usize,
    errors: usize,
    diagnostics: Vec<String>,
}

impl CheckSummary {
    fn merge(&mut self, other: Self) {
        self.files += other.files;
        self.errors += other.errors;
        self.diagnostics.extend(other.diagnostics);
    }
}
