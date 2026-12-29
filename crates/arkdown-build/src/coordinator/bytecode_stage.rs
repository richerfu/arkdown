//! Bytecode (ABC) compilation stage implementation.

use super::*;

pub(super) struct CoordinatorBytecodeStageInput<'a> {
    pub(super) bundle_runtime: Option<&'a mut BundleRuntime>,
    pub(super) semantic_runtime: Option<&'a mut ProjectSemanticRuntime>,
    pub(super) args: &'a BuildRequest,
    pub(super) config: &'a Arc<ArkdownConfig>,
    pub(super) session: &'a Arc<BuildSession>,
    pub(super) package_plugins: &'a [PackagePlugin],
    pub(super) hot_reload_mode: bool,
    pub(super) coverage_mode: bool,
    pub(super) disable_abc_cache: bool,
    pub(super) cli_cache_file: &'a Option<PathBuf>,
    pub(super) abc_backend: AbcBackendChoice,
    pub(super) project_root: &'a Path,
    pub(super) progress: &'a mut Progress,
    pub(super) intermediate_writer: &'a IntermediateArtifactWriter,
    pub(super) har_dedup_project_plan: &'a HarDedupProjectPlan,
    pub(super) standalone_reloads: &'a [StandaloneHotReload],
    pub(super) loader_jsons: &'a [ModuleBuildRecord],
    pub(super) local_native_dependencies: &'a BTreeMap<String, Arc<[NativeCmakeLocalDependency]>>,
    pub(super) all_bc_har_deps: &'a [Vec<ByteCodeHarScanEntry>],
    pub(super) bundle_outs: &'a mut Vec<(BundleStageOutput,)>,
    pub(super) widget_bundle_outs: &'a [Option<WidgetCompileArktsOutput>],
    pub(super) module_obfuscation_contexts: &'a [ModuleObfuscationContext],
    pub(super) pending_bytecode_obfuscations: &'a mut [Option<PendingBytecodeObfuscation>],
}

pub(super) struct CoordinatorBytecodeStageOutput {
    pub(super) early_output: Option<BuildOutput>,
    pub(super) bundle_package_outs: Vec<(BundlePackageOutput,)>,
}

impl BuildCoordinator {
    pub(super) async fn run_bytecode_stage(
        &self,
        input: CoordinatorBytecodeStageInput<'_>,
    ) -> Result<CoordinatorBytecodeStageOutput> {
        let CoordinatorBytecodeStageInput {
            bundle_runtime,
            semantic_runtime,
            args,
            config,
            session,
            package_plugins,
            hot_reload_mode,
            coverage_mode,
            disable_abc_cache,
            cli_cache_file,
            abc_backend,
            project_root,
            progress,
            intermediate_writer,
            har_dedup_project_plan,
            standalone_reloads,
            loader_jsons,
            local_native_dependencies,
            all_bc_har_deps,
            bundle_outs,
            widget_bundle_outs,
            module_obfuscation_contexts,
            pending_bytecode_obfuscations,
        } = input;

        // ── Step 5: ABC compilation ───────────────────────────────────────
        progress.step(5, 6, "Compiling ABC");
        let mut reload_artifacts = Vec::new();
        for (
            bundle_index,
            (
                (
                    (
                        module,
                        manifest,
                        loader_json,
                        _resource_refs,
                        module_target_name,
                        module_config,
                    ),
                    (bundle_out,),
                ),
                bc_har_deps,
            ),
        ) in loader_jsons
            .iter()
            .zip(bundle_outs.iter_mut())
            .zip(all_bc_har_deps.iter())
            .enumerate()
        {
            let quickfix_task_plan = QuickFixTaskPlan::for_action(args.action);
            let hot_reload_task_plan = HotReloadTaskPlan::for_action(args.action);
            let module_layout = ModuleBuildLayout::for_output_target_product(
                &config.output_target,
                &module.src_path,
                &config.product.name,
                module_target_name,
            );
            let module_package_plugins = package_plugins
                .iter()
                .filter(|plugin| {
                    plugin.applies_to_module_target(&module.src_path, module_target_name)
                })
                .collect::<Vec<_>>();
            let module_har_dedup_plan = har_dedup_project_plan.module(&module.name);
            let module_obfuscation = &module_obfuscation_contexts[bundle_index];
            let standalone = standalone_reloads.get(bundle_index);
            if bundle_out.bypasses_compilation() {
                if standalone.is_some() {
                    return Err(crate::hot_reload::HotReloadError::RestartRequired(format!(
                        "{} has no compilable ArkTS sources",
                        module.name
                    ))
                    .into());
                }
                continue;
            }
            let compile_target = HvigorCompileTarget::from_loader_json(loader_json, module_config);
            let effective_cache_file = if disable_abc_cache {
                None
            } else if let Some(run) = standalone {
                Some(run.cache_dir().join("modules.cache"))
            } else {
                cli_cache_file
                    .clone()
                    .or_else(|| Some(PathBuf::from(&loader_json.cache_path).join("modules.cache")))
            };

            let abc_ts2abc_backend_inner = match abc_backend {
                AbcBackendChoice::Auto => RolldownBytecodeBackendChoice::Auto,
                AbcBackendChoice::Sdk => RolldownBytecodeBackendChoice::Sdk,
            };
            let bytecode_cache_dir = PathBuf::from(&loader_json.cache_path);
            let bytecode_project_root = PathBuf::from(&loader_json.project_root_path);
            let abc_input_files = bc_har_deps
                .iter()
                .map(|dep| {
                    BytecodeAbcInput::from_project_cache(
                        dep.abc_path.clone(),
                        dep.package_name.clone(),
                        &bytecode_project_root,
                        &bytecode_cache_dir,
                    )
                    .map_err(|error| anyhow::anyhow!(error))
                })
                .collect::<Result<Vec<_>>>()?;
            let hot_reload_compile_plan = if hot_reload_task_plan.is_some() {
                let hot_reload = HotReloadProcessor::new(&module_layout, project_root);
                hot_reload
                    .with_standalone(standalone)
                    .compile_plan(HotReloadCompileInput {
                        patch_config: loader_json.patch_config.as_ref(),
                        compile_mode: &loader_json.compile_mode,
                        compile_api: config.sdk_config.compile_api_version,
                        incremental: args.watch_invalidation.is_some(),
                        module_source_files: &bundle_out.bundle_output.module_source_files,
                        base_modules_abc_path: &bundle_out.bundle_output.modules_abc_path,
                        source_maps_path: bundle_out.bundle_output.source_maps_path.as_deref(),
                    })?
            } else {
                None
            };
            let compile_context_info_path = if loader_json.use_normalized_ohm_url
                && (hot_reload_task_plan.is_none() || hot_reload_compile_plan.is_some())
            {
                let module_context = session.module_context(&module.name).ok_or_else(|| {
                    anyhow::anyhow!("missing module compile context for {}", module.name)
                })?;
                let pkg_context_input = PkgContextInfoInputBuilder::new(
                    module_config.as_ref(),
                    session,
                    module,
                    &module_context,
                )
                .with_local_native_dependencies(
                    local_native_dependencies
                        .get(&module.name)
                        .cloned()
                        .unwrap_or_else(|| Arc::from([])),
                )
                .excluding_package_roots(module_har_dedup_plan.duplicate_package_roots())
                .build()?;
                let pkg_context_info = PkgContextInfoGenerator::new()
                    .generate(&pkg_context_input)
                    .map_err(|e| anyhow::anyhow!("GeneratePkgContextInfo failed: {}", e))?;
                let path = PathBuf::from(&loader_json.cache_path).join("compileContextInfo.json");
                CompileContextInfoWriter::new(
                    loader_json,
                    &bundle_out.bundle_output.module_source_files,
                    &pkg_context_info,
                    &session.project.bundle_type,
                    &config.product.bundle_name,
                    matches!(module.module_type, OhosModuleType::Shared)
                        && Self::module_has_form_extension_module(session, module),
                )
                .with_compile_entry_override(
                    hot_reload_compile_plan
                        .as_ref()
                        .and_then(|plan| plan.compile_entry_override.as_deref()),
                )
                .write(&path)
                .map_err(|e| anyhow::anyhow!("GenerateCompileContextInfo failed: {}", e))?;
                Some(path)
            } else {
                None
            };
            #[cfg(feature = "memory-diagnostics")]
            arkdown::memory_diagnostics::dump_with(
                "build:before-bytecode-stage",
                format_args!(
                    "module={} chunks={} module_sources={} external_requests={} npm_entries={}",
                    module.name,
                    bundle_out.bundle_output.chunk_files.len(),
                    bundle_out.bundle_output.module_source_files.len(),
                    bundle_out.bundle_output.external_module_requests.len(),
                    bundle_out.bundle_output.npm_entries.len()
                ),
            );
            // `module_mode.js` es2abc command construction: `--branch-elimination`
            // only for non-debuggable builds without bytecode obfuscation, and
            // `--transform-lib` when `arkOptions.transformLib` is configured.
            let ark_options = &module_config.product.build_option.ark_options;
            let branch_elimination = module_config.is_release_like()
                && pending_bytecode_obfuscations[bundle_index].is_none()
                && ark_options
                    .as_ref()
                    .and_then(|options| options.branch_elimination)
                    .unwrap_or(false);
            let transform_lib = ark_options
                .as_ref()
                .and_then(|options| options.transform_lib.clone());
            let cold_reload_plan = if quickfix_task_plan.is_some() {
                ColdReloadProcessor::new(&module_layout, &bytecode_cache_dir).compile_plan(
                    loader_json.patch_config.as_ref(),
                    &bundle_out.bundle_output.module_source_files,
                    bundle_out.bundle_output.source_maps_path.as_deref(),
                )?
            } else {
                None
            };
            let bytecode_result = if session.arkts_language_version.is_static() {
                if hot_reload_task_plan.is_some() || quickfix_task_plan.is_some() {
                    anyhow::bail!(
            "ARKDOWN_ARKTS12_RELOAD_UNSUPPORTED: the static SDK driver does not expose the 1.1 hot/cold reload protocol"
          );
                }
                let module_context = session.module_context(&module.name).ok_or_else(|| {
                    anyhow::anyhow!("missing module compile context for {}", module.name)
                })?;
                let requires_dynamic_abc = module_layout
                    .arkts_interop_dir()
                    .join("declgen-v2-request.json")
                    .is_file();
                let dynamic_abc = bundle_out.bundle_output.modules_abc_path.clone();
                if requires_dynamic_abc {
                    Self::compile_bytecode(
                        RolldownBytecodeCompiler::new(
                            abc_ts2abc_backend_inner,
                            config.sdk_config.es2abc_path.clone(),
                            Arc::clone(&session.sdk.es2abc_options),
                            compile_target.api_version(),
                            module_config.is_debug(),
                        )
                        .with_target_api_sub_version(compile_target.api_sub_version())
                        .with_branch_elimination(branch_elimination)
                        .with_transform_lib(transform_lib.clone()),
                        RolldownBytecodeCompileInput {
                            module_source_files: bundle_out
                                .bundle_output
                                .module_source_files
                                .clone(),
                            external_module_requests: bundle_out
                                .bundle_output
                                .external_module_requests
                                .clone(),
                            npm_entries: bundle_out.bundle_output.npm_entries.clone(),
                            modules_abc_path: bundle_out.bundle_output.modules_abc_path.clone(),
                            cache_dir: bytecode_cache_dir.clone(),
                            cache_file: effective_cache_file.clone(),
                            abc_input_files: abc_input_files.clone(),
                            compile_context_info_path: compile_context_info_path.clone(),
                            byte_code_har: loader_json.byte_code_har.unwrap_or(false),
                        },
                    )?;
                }
                let loader_json_path = module_layout.loader_json();
                let static_abc = StaticArktsCompiler::new(StaticArktsCompileInput {
                    config: module_config.as_ref(),
                    module,
                    manifest,
                    loader_json,
                    module_context: &module_context,
                    module_layout: &module_layout,
                    loader_json_path: &loader_json_path,
                    module_source_files: &bundle_out.bundle_output.module_source_files,
                    node_executable: args.resolved_node_executable(),
                    output_abc: &bundle_out.bundle_output.modules_abc_path,
                    preview_mode: args.preview
                        || args.preview_transform_mode
                        || matches!(config.output_target, arkdown_core::OutputTarget::Preview),
                    check_entry: args.check_entry,
                    is_crossplatform: args.is_crossplatform,
                    ui_transform_optimization: args.ui_transform_optimization,
                    bundle_type: &session.project.bundle_type,
                    obfuscation: pending_bytecode_obfuscations[bundle_index]
                        .as_ref()
                        .and_then(PendingBytecodeObfuscation::static_driver_plan),
                })?
                .compile()?;
                if let Some(static_abc) = static_abc {
                    // The dynamic SDK invokes Hvigor's `beforeObfuscate`
                    // callback before its own BytecodeObfuscator. Execute the
                    // static driver plan at the same boundary so both sides
                    // can share the ordered name cache without overwriting the
                    // static driver's config before it is consumed.
                    if let Some(pending) = pending_bytecode_obfuscations[bundle_index].as_mut() {
                        pending.run_static(&module.name, &static_abc)?;
                    }
                    bundle_out.bundle_output.modules_abc_path = static_abc;
                    bundle_out.additional_abc_paths = requires_dynamic_abc
                        .then_some(dynamic_abc)
                        .into_iter()
                        .collect();
                } else if requires_dynamic_abc {
                    if !dynamic_abc.is_file() {
                        anyhow::bail!(
                            "ARKDOWN_ARKTS12_DYNAMIC_OUTPUT_MISSING: {}",
                            dynamic_abc.display()
                        );
                    }
                    bundle_out.bundle_output.modules_abc_path = dynamic_abc;
                    bundle_out.additional_abc_paths.clear();
                } else {
                    anyhow::bail!(
                        "ARKDOWN_ARKTS12_OUTPUT_EMPTY: module '{}' has no dynamic sources, static compiler roots, or linkable ByteCode HAR inputs",
                        module.name
                    );
                }
                Ok(())
            } else if let Some(reload_plan) = hot_reload_compile_plan.as_ref() {
                let initial = reload_plan.phase == HotReloadCompilePhase::Initial;
                Self::compile_bytecode(
                    RolldownBytecodeCompiler::new(
                        abc_ts2abc_backend_inner,
                        config.sdk_config.es2abc_path.clone(),
                        Arc::clone(&session.sdk.es2abc_options),
                        compile_target.api_version(),
                        module_config.is_debug(),
                    )
                    .with_target_api_sub_version(compile_target.api_sub_version())
                    .with_branch_elimination(false)
                    .with_transform_lib(transform_lib.clone())
                    .with_reload(Some(reload_plan.reload.clone())),
                    RolldownBytecodeCompileInput {
                        module_source_files: reload_plan.module_source_files.clone(),
                        external_module_requests: bundle_out
                            .bundle_output
                            .external_module_requests
                            .clone(),
                        npm_entries: bundle_out.bundle_output.npm_entries.clone(),
                        modules_abc_path: reload_plan.modules_abc_path.clone(),
                        cache_dir: bytecode_cache_dir.clone(),
                        cache_file: effective_cache_file.clone(),
                        abc_input_files: if initial {
                            abc_input_files.clone()
                        } else {
                            Vec::new()
                        },
                        compile_context_info_path: compile_context_info_path.clone(),
                        byte_code_har: initial && loader_json.byte_code_har.unwrap_or(false),
                    },
                )
            } else if hot_reload_task_plan.is_some() {
                Ok(())
            } else if let Some(reload_plan) = cold_reload_plan.as_ref() {
                Self::compile_bytecode(
                    RolldownBytecodeCompiler::new(
                        abc_ts2abc_backend_inner,
                        config.sdk_config.es2abc_path.clone(),
                        Arc::clone(&session.sdk.es2abc_options),
                        compile_target.api_version(),
                        module_config.is_debug(),
                    )
                    .with_target_api_sub_version(compile_target.api_sub_version())
                    .with_branch_elimination(false)
                    .with_transform_lib(transform_lib.clone())
                    .with_reload(Some(reload_plan.reload.clone())),
                    RolldownBytecodeCompileInput {
                        module_source_files: reload_plan.module_source_files.clone(),
                        external_module_requests: bundle_out
                            .bundle_output
                            .external_module_requests
                            .clone(),
                        npm_entries: bundle_out.bundle_output.npm_entries.clone(),
                        modules_abc_path: reload_plan.modules_abc_path.clone(),
                        cache_dir: bytecode_cache_dir.clone(),
                        cache_file: effective_cache_file.clone(),
                        abc_input_files: Vec::new(),
                        compile_context_info_path: compile_context_info_path.clone(),
                        byte_code_har: false,
                    },
                )
            } else if quickfix_task_plan.is_some() {
                Ok(())
            } else {
                Self::compile_bytecode(
                    RolldownBytecodeCompiler::new(
                        abc_ts2abc_backend_inner,
                        config.sdk_config.es2abc_path.clone(),
                        Arc::clone(&session.sdk.es2abc_options),
                        compile_target.api_version(),
                        module_config.is_debug(),
                    )
                    .with_target_api_sub_version(compile_target.api_sub_version())
                    .with_branch_elimination(branch_elimination)
                    .with_transform_lib(transform_lib.clone()),
                    RolldownBytecodeCompileInput {
                        module_source_files: bundle_out.bundle_output.module_source_files.clone(),
                        external_module_requests: bundle_out
                            .bundle_output
                            .external_module_requests
                            .clone(),
                        npm_entries: bundle_out.bundle_output.npm_entries.clone(),
                        modules_abc_path: bundle_out.bundle_output.modules_abc_path.clone(),
                        cache_dir: bytecode_cache_dir,
                        cache_file: effective_cache_file,
                        abc_input_files: abc_input_files.clone(),
                        compile_context_info_path,
                        byte_code_har: loader_json.byte_code_har.unwrap_or(false),
                    },
                )
            };
            // On ABC compile failure, remove the task-inputs cache so the next build
            // is forced to recompile (mirrors hvigor's removeCompileFailedFilesFromCache).
            if bytecode_result.is_err() {
                let cache_dir_path = PathBuf::from(&loader_json.cache_path);
                let task_inputs_file = cache_dir_path.join(".task_inputs");
                if task_inputs_file.exists() {
                    tracing::debug!(
                        "removing failed-build cache: {} (removeCompileFailedFilesFromCache)",
                        task_inputs_file.display()
                    );
                    let _ = std::fs::remove_file(&task_inputs_file);
                }
            }
            #[cfg(feature = "memory-diagnostics")]
            arkdown::memory_diagnostics::dump_with(
                "build:after-bytecode-stage",
                format_args!("module={} ok={}", module.name, bytecode_result.is_ok()),
            );
            if args.action == BuildAction::HotReload {
                bytecode_result.map_err(|error| {
                    crate::hot_reload::HotReloadError::RestartRequired(format!(
                        "es2abc rejected the hot patch: {error:#}"
                    ))
                })?;
            } else {
                bytecode_result?;
            }

            if quickfix_task_plan.is_none() && hot_reload_task_plan.is_none() {
                let aot_output_dir = module_layout.aot_output_dir();
                AotArtifactWriter::new(
                    &module.name,
                    loader_json.an_build_mode.as_deref(),
                    loader_json.an_build_out_put.as_deref(),
                    loader_json.ap_path.as_deref(),
                    &aot_output_dir,
                    coverage_mode,
                )
                .generate(&bundle_out.bundle_output.modules_abc_path)?;

                if let Some(pending) = pending_bytecode_obfuscations[bundle_index].take() {
                    pending.run_dynamic(&module.name)?;
                }
            }

            if let Some(run) = standalone {
                let plan = hot_reload_compile_plan.as_ref().ok_or_else(|| {
                    crate::hot_reload::HotReloadError::RestartRequired(
                        "no hot reload compilation plan".into(),
                    )
                })?;
                reload_artifacts.extend(run.publish(plan)?);
                continue;
            }
            if hot_reload_task_plan.is_some() {
                // HotReloadArkTS owns a persistent SDK watch worker. Its lifecycle
                // remains open across incremental callbacks and closes only when the
                // watcher terminates, so do not run normal post-ABC/AOT/package work.
                continue;
            }

            if quickfix_task_plan.is_some() {
                if args.action == BuildAction::ColdReload {
                    if let Some(plan) = cold_reload_plan {
                        reload_artifacts
                            .push(plan.modules_abc_path.with_file_name("sourceMaps.map"));
                        reload_artifacts.push(plan.modules_abc_path);
                    }
                }
                continue;
            }

            // ── P12: Widget compile pass ──────────────────────────────────
            if let Some(widget_out) = widget_bundle_outs
                .get(bundle_index)
                .and_then(Option::as_ref)
            {
                let widget_abc_input_files = bc_har_deps
                    .iter()
                    .map(|dep| {
                        BytecodeAbcInput::from_project_cache(
                            dep.abc_path.clone(),
                            dep.package_name.clone(),
                            &bytecode_project_root,
                            &widget_out.plan.cache_dir,
                        )
                        .map_err(|error| anyhow::anyhow!(error))
                    })
                    .collect::<Result<Vec<_>>>()?;
                let module_context = session.module_context(&module.name).ok_or_else(|| {
                    anyhow::anyhow!("missing module compile context for {}", module.name)
                })?;
                let widget_loader_json = WidgetCompileArktsPass::new(
                    module_config.as_ref(),
                    module,
                    manifest,
                    loader_json,
                    &module_context.deps,
                    module_context.module.module_json.as_ref(),
                )
                .compile_context_loader_json(&widget_out.plan)?;
                // 6.24.3 `GenerateLoaderJson.doTaskAction()` writes the widget loader
                // JSON alongside the common one (`aceWidgetLoaderJson`) whenever the
                // module submits ArkTS widgets.
                let widget_loader_path =
                    ModuleBuildLayout::for_product(&module.src_path, &module_config.product.name)
                        .widget_loader_json();
                let widget_loader_value =
                    serde_json::to_value(&widget_loader_json).map_err(|error| {
                        anyhow::anyhow!("serialize widget_loader.json failed: {}", error)
                    })?;
                intermediate_writer
                    .write_json_pretty(&widget_loader_path, &widget_loader_value)
                    .map_err(|error| {
                        anyhow::anyhow!("write widget_loader.json failed: {}", error)
                    })?;
                let widget_compile_context_info_path = if loader_json.use_normalized_ohm_url {
                    let module_context = session.module_context(&module.name).ok_or_else(|| {
                        anyhow::anyhow!("missing module compile context for {}", module.name)
                    })?;
                    let pkg_context_input = PkgContextInfoInputBuilder::new(
                        module_config.as_ref(),
                        session,
                        module,
                        &module_context,
                    )
                    .with_local_native_dependencies(
                        local_native_dependencies
                            .get(&module.name)
                            .cloned()
                            .unwrap_or_else(|| Arc::from([])),
                    )
                    .excluding_package_roots(module_har_dedup_plan.duplicate_package_roots())
                    .build()?;
                    let pkg_context_info = PkgContextInfoGenerator::new()
                        .generate(&pkg_context_input)
                        .map_err(|e| anyhow::anyhow!("GeneratePkgContextInfo failed: {}", e))?;
                    let path = widget_out.plan.cache_dir.join("compileContextInfo.json");
                    CompileContextInfoWriter::new(
                        &widget_loader_json,
                        &widget_out.bundle_out.bundle_output.module_source_files,
                        &pkg_context_info,
                        &session.project.bundle_type,
                        &config.product.bundle_name,
                        true,
                    )
                    .write(&path)
                    .map_err(|e| {
                        anyhow::anyhow!("GenerateWidgetCompileContextInfo failed: {}", e)
                    })?;
                    Some(path)
                } else {
                    None
                };
                Self::compile_bytecode(
                    RolldownBytecodeCompiler::new(
                        abc_ts2abc_backend_inner,
                        config.sdk_config.es2abc_path.clone(),
                        Arc::clone(&session.sdk.es2abc_options),
                        compile_target.api_version(),
                        module_config.is_debug(),
                    )
                    .with_target_api_sub_version(compile_target.api_sub_version())
                    .with_branch_elimination(branch_elimination)
                    .with_transform_lib(transform_lib.clone()),
                    RolldownBytecodeCompileInput {
                        module_source_files: widget_out
                            .bundle_out
                            .bundle_output
                            .module_source_files
                            .clone(),
                        external_module_requests: widget_out
                            .bundle_out
                            .bundle_output
                            .external_module_requests
                            .clone(),
                        npm_entries: widget_out.bundle_out.bundle_output.npm_entries.clone(),
                        modules_abc_path: widget_out.plan.modules_abc_path.clone(),
                        cache_dir: widget_out.plan.cache_dir.clone(),
                        cache_file: Some(widget_out.plan.cache_file.clone()),
                        abc_input_files: widget_abc_input_files,
                        compile_context_info_path: widget_compile_context_info_path,
                        byte_code_har: widget_loader_json.byte_code_har.unwrap_or(false),
                    },
                )?;
            }

            if bundle_out.bundle_output.source_maps_path.is_some() {
                let compile_source_maps_cache =
                    PathBuf::from(&loader_json.cache_path).join("sourceMaps.json");
                intermediate_writer.commit_source_map_input_fingerprints(
                    &compile_source_maps_cache,
                    &bundle_out.bundle_output.source_map_input_fingerprints,
                )?;
            }

            for (_chunk_name, path) in &bundle_out.bundle_output.chunk_files {
                if path.extension().and_then(|e| e.to_str()) == Some("js") && path.exists() {
                    match fs_err::remove_file(path) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(err) => {
                            return Err(err).with_context(|| {
                                format!("failed to remove Rolldown temp chunk {}", path.display())
                            });
                        }
                    }
                }
            }

            let cache_dir = PathBuf::from(&loader_json.cache_path);
            let task_plugin_hash =
                module_package_plugins
                    .iter()
                    .fold(0xcbf29ce484222325u64, |mut hash, plugin| {
                        for byte in plugin.cache_identity().bytes() {
                            hash ^= u64::from(byte);
                            hash = hash.wrapping_mul(0x100000001b3);
                        }
                        hash
                    });
            let task_input_snapshot = TaskInputSnapshot::for_module(session.as_ref(), &module.name)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "missing session input fingerprints for module '{}'",
                        module.name
                    )
                })?;
            let task_compile_env = CompileEnvKeyBuilder::new(
                module_config.as_ref(),
                module,
                loader_json,
                module_obfuscation.is_enabled(module_config.is_debug()),
                module_target_name,
                args.hvigor_properties.rollup_cache_use_source_hash,
                self.session.arkts_language_version,
            )
            .with_preview_mode(
                args.preview
                    || args.preview_transform_mode
                    || matches!(config.output_target, arkdown_core::OutputTarget::Preview),
            )
            .with_check_entry(args.check_entry)
            .with_debug_line(args.debug_line)
            .with_crossplatform(args.is_crossplatform, args.ignore_crossplatform_check)
            .with_ui_transform_optimization(args.ui_transform_optimization)
            .with_use_get_current_bundle_name(args.integrated_hsp_use_get_current_bundle_name)
            .build()?;
            let task_inputs =
                TaskInputs::compute(module_config.as_ref(), loader_json, &task_input_snapshot)
                    .with_arkts_language_version(self.session.arkts_language_version)
                    .with_effective_obfuscation(
                        module_obfuscation.config.as_ref(),
                        module_config.is_debug(),
                    )
                    .with_compile_env(task_compile_env)
                    .with_plugin_hash(task_plugin_hash)
                    .with_diagnostics_checked(!args.skip_checker)
                    .with_skip_linter(args.skip_linter.clone())
                    .with_additional_obfuscation_rule_files(
                        &module_obfuscation.dependency_rule_files,
                    )
                    .with_custom_type_inputs(
                        &loader_json.compiler_types,
                        &loader_json.compiler_type_declaration_inputs,
                    )?;
            let compile_outputs =
                TaskInputs::compile_outputs(&module_layout.loader_out_dir(), &cache_dir)?;
            let completion =
                arkdown_cache::ArtifactCacheStore::new(cache_dir.join("compile-outputs-v1.json"));
            if let Err(error) = completion.commit("compiled", &compile_outputs) {
                tracing::warn!(%error, "compile output completion commit failed");
            }
            if let Err(e) = task_inputs.save(&cache_dir) {
                tracing::warn!(error = %e, "failed to save task inputs cache");
            }

            let build_mode_str = module_config.build_mode.as_str();
            let compile_info_path = cache_dir.join("compileInfo.json");
            let compile_info = serde_json::json!({ "buildMode": build_mode_str });
            if let Err(e) = fs_err::write(
                &compile_info_path,
                serde_json::to_string(&compile_info).unwrap_or_default(),
            ) {
                tracing::warn!(
                    path = %compile_info_path.display(),
                    error = %e,
                    "failed to write compileInfo.json"
                );
            }

            // ByteCode HAR validation (SPEC-041).
            if !bc_har_deps.is_empty() {
                for dep in bc_har_deps {
                    if !dep.abc_path.exists() {
                        anyhow::bail!(
                            "ByteCode HAR '{}': ABC file not found at '{}'. \
                             Ensure the HAR was built with bytecode output enabled (SPEC-041).",
                            dep.package_name,
                            dep.abc_path.display()
                        );
                    }
                    tracing::debug!(
                        package = %dep.package_name,
                        abc_path = %dep.abc_path.display(),
                        "ByteCode HAR dep exists; loaded via byteCodeHarInfo for SDK es2abc (SPEC-041)"
                    );
                }
            }

            if matches!(config.output_target, OutputTarget::Test) {
                let artifacts = crate::unit_test::UnitTestArtifactWriter::new(
                    &module.src_path,
                    &module_config.product.name,
                );
                if matches!(module.module_type, OhosModuleType::Shared) {
                    artifacts.write_hsp_build_config()?;
                }
            }
        }
        progress.done();

        if args.action.is_standalone_reload() || args.action == BuildAction::ColdReload {
            return Ok(CoordinatorBytecodeStageOutput {
                early_output: Some(
                    BuildOutput::new(Vec::new())
                        .with_additional_artifacts(reload_artifacts)
                        .with_signing_policy(args.signing_policy),
                ),
                bundle_package_outs: Vec::new(),
            });
        }

        if hot_reload_mode {
            if args.watch_invalidation.is_some() {
                // Incremental callbacks execute inside the lifetime of the initial
                // HotReloadArkTS task and therefore never emit a second task cycle or
                // enter packaging.
                return Ok(CoordinatorBytecodeStageOutput {
                    early_output: Some(
                        BuildOutput::new(Vec::new()).with_signing_policy(args.signing_policy),
                    ),
                    bundle_package_outs: Vec::new(),
                });
            }

            let watch_args = self.watch_baseline_request.as_ref().unwrap_or(args);
            let watch_plugins = self
                .watch_baseline_plugins
                .clone()
                .unwrap_or_else(|| package_plugins.to_vec());
            WatchStage::run(WatchStageInput::from_build(WatchStageBuildInput {
                bundle_runtime: bundle_runtime.map(std::mem::take).unwrap_or_default(),
                semantic_runtime: semantic_runtime.map(std::mem::take).unwrap_or_default(),
                config: config.clone(),
                session: session.clone(),
                args: watch_args,
                project_root: project_root.to_path_buf(),
                abc_backend,
                coverage: coverage_mode,
                disable_abc_cache,
                cache_file: cli_cache_file.as_ref().cloned(),
                package_plugins: watch_plugins,
                preview_mode: false,
                hot_reload_mode: true,
            }))
            .await?;

            return Ok(CoordinatorBytecodeStageOutput {
                early_output: Some(
                    BuildOutput::new(Vec::new()).with_signing_policy(args.signing_policy),
                ),
                bundle_package_outs: Vec::new(),
            });
        }

        if matches!(config.output_target, OutputTarget::Preview) {
            return Ok(CoordinatorBytecodeStageOutput {
                early_output: Some(
                    BuildOutput::new(Vec::new()).with_signing_policy(args.signing_policy),
                ),
                bundle_package_outs: Vec::new(),
            });
        }
        let bundle_package_outs: Vec<(BundlePackageOutput,)> = std::mem::take(bundle_outs)
            .into_iter()
            .map(|(bundle_out,)| (bundle_out.into_package_output(),))
            .collect();
        Ok(CoordinatorBytecodeStageOutput {
            early_output: None,
            bundle_package_outs,
        })
    }

    fn compile_bytecode(
        compiler: RolldownBytecodeCompiler,
        input: RolldownBytecodeCompileInput,
    ) -> Result<()> {
        compiler
            .compile(input)
            .map(drop)
            .map_err(|error| anyhow::anyhow!("bytecode stage failed: {error}"))
    }
}
