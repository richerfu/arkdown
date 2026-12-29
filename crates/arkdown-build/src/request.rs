//! Typed build requests accepted from the JavaScript/N-API boundary.

use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};

use anyhow::Result;
use arkdown::plugins::factory::PackagePlugin;
pub use arkdown_config::EvaluatedCompilePlugin;
use arkdown_core::ArktsLanguageVersion;
use arkdown_ets_checker::{NativeOhSdkPluginHost, SkipLinter};
use arkdown_watcher::WatchInvalidationBatch;

/// Host bridge for loading module-level compile plugins discovered during
/// Hvigor configuration evaluation (`moduleContext.loadCompilePlugin` or
/// `arkOptions.compilePluginFile`).
pub trait CompilePluginHost: std::fmt::Debug + Send + Sync {
    fn load_compile_plugins<'a>(
        &'a self,
        plugins: &'a [EvaluatedCompilePlugin],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<PackagePlugin>>> + Send + 'a>>;
}

/// Allocation owners may reclaim unused pages after a build stage releases its data.
/// This service never changes live build state and must not wait for Tokio workers.
pub trait BuildHeapReclaimer: std::fmt::Debug + Send + Sync {
    fn reclaim(&self, boundary: BuildHeapBoundary);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildHeapBoundary {
    NormalCheckerReleased,
    CheckerReleased,
    BundleCompleted,
    BeforeBytecode,
    BeforePack,
}

/// Properties read directly by hvigor-ohos-plugin from the global Hvigor
/// parameter map. They cross the JS/native boundary as one typed value so a
/// supported property cannot be silently dropped by native orchestration.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HvigorRuntimeProperties {
    pub daemon: bool,
    #[serde(default)]
    pub enable_sign_task: Option<bool>,
    pub align_target: Option<String>,
    pub source_map_dir: Option<PathBuf>,
    pub har_exclude_hsp_dependencies: bool,
    pub dependencies_types_enable: bool,
    pub single_file_emit: bool,
    pub rollup_cache_use_source_hash: bool,
    pub process_lib_optimization: bool,
    pub compile_lib_entry_file: Option<bool>,
    pub release_cmake_build_type: Option<String>,
    pub fallback_targets: Vec<String>,
    pub obfuscation_rules_optimization: bool,
    pub sign_har: bool,
    pub with_deduplicate: Option<bool>,
    pub previewer_replace_page: Option<String>,
    pub previewer_compile_res_incremental: bool,
    /// Exact string comparison used by `PreviewerArkCompile.getWorkerType`.
    /// Only the literal extra parameter `compileHspDependencies=true` enables
    /// normal-worker dependency compilation.
    pub compile_hsp_dependencies: bool,
    /// JavaScript truthiness used independently by
    /// `ReplacePreviewerPage.processPreviewProfile`. Hvigor deliberately treats
    /// a non-empty value such as `"false"` as truthy at this boundary.
    pub compile_hsp_dependencies_truthy: bool,
    pub main_module: Option<String>,
    pub page_type: Option<String>,
    /// Exact extra-config predicates consumed by AbstractMergeProfile and
    /// BuildNativeWithCmake.
    pub asan_config: Option<bool>,
    pub tsan_config: Option<bool>,
    pub ubsan_config: Option<bool>,
    /// Truthy `ohos-enable-hwasan` extra-config override interpreted with
    /// hvigor's exact string comparison (`value === "true"`). `None` means the
    /// option was absent or empty and BinXO validation must fall back to CMake
    /// arguments.
    pub hwasan_config: Option<bool>,
    /// Truthy `ohos-enable-binxo` extra-config override interpreted with
    /// hvigor's exact string comparison. `None` preserves the CMake fallback.
    pub binxo_config: Option<bool>,
}

impl HvigorRuntimeProperties {
    pub fn source_map_output(
        &self,
        project_root: &std::path::Path,
        module_name: &str,
    ) -> Option<PathBuf> {
        let configured = self.source_map_dir.as_ref()?;
        let root = if configured.is_absolute() {
            configured.clone()
        } else {
            project_root.join("hvigor").join(configured)
        };
        Some(arkdown_path::lexical_normalize(
            &root.join(module_name).join("sourceMaps.map"),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AbcBackendChoice {
    Auto,
    #[default]
    Sdk,
}

/// Hvigor analyze mode serialized as `projectConfig.perf` for compile plugins.
/// Numeric values are defined by ets-loader's `AnalyzeMode` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnalyzeModeChoice {
    #[default]
    Normal,
    Verbose,
    False,
    Trace,
}

impl AnalyzeModeChoice {
    pub fn perf_value(self) -> u8 {
        match self {
            Self::Normal => 0,
            Self::Verbose => 1,
            Self::False => 2,
            Self::Trace => 3,
        }
    }

    pub fn from_name(value: &str) -> Option<Self> {
        match value {
            "normal" | "default" => Some(Self::Normal),
            "verbose" => Some(Self::Verbose),
            "false" => Some(Self::False),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }
}

/// Public build goal selected by the JavaScript entry.
///
/// These are product actions rather than Hvigor task names. Rust owns each
/// action's dependency closure and terminal stage directly; the JavaScript
/// layer only selects the goal and carries plugin objects across N-API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BuildAction {
    #[default]
    Assemble,
    HotReloadBaseline,
    HotReload,
    HotReloadCompile,
    HotReloadBuild,
    ColdReload,
    PrepareQuickfix,
    PackageQuickfix,
    SignQuickfix,
    AssembleQuickfix,
    DeviceTest,
}

impl BuildAction {
    pub fn from_name(value: &str) -> Option<Self> {
        match value {
            "assemble" => Some(Self::Assemble),
            "hot-reload-baseline" => Some(Self::HotReloadBaseline),
            "hot-reload" => Some(Self::HotReload),
            "hot-reload-compile" => Some(Self::HotReloadCompile),
            "hot-reload-build" => Some(Self::HotReloadBuild),
            "cold-reload" => Some(Self::ColdReload),
            "prepare-quickfix" => Some(Self::PrepareQuickfix),
            "package-quickfix" => Some(Self::PackageQuickfix),
            "sign-quickfix" => Some(Self::SignQuickfix),
            "assemble-quickfix" => Some(Self::AssembleQuickfix),
            "device-test" => Some(Self::DeviceTest),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assemble => "assemble",
            Self::HotReloadBaseline => "hot-reload-baseline",
            Self::HotReload => "hot-reload",
            Self::HotReloadCompile => "hot-reload-compile",
            Self::HotReloadBuild => "hot-reload-build",
            Self::ColdReload => "cold-reload",
            Self::PrepareQuickfix => "prepare-quickfix",
            Self::PackageQuickfix => "package-quickfix",
            Self::SignQuickfix => "sign-quickfix",
            Self::AssembleQuickfix => "assemble-quickfix",
            Self::DeviceTest => "device-test",
        }
    }

    pub fn is_hot_reload(self) -> bool {
        self.is_watch_hot_reload() || self.is_standalone_reload()
    }

    pub fn is_standalone_reload(self) -> bool {
        matches!(self, Self::HotReloadBaseline | Self::HotReload)
    }

    pub fn is_watch_hot_reload(self) -> bool {
        matches!(self, Self::HotReloadCompile | Self::HotReloadBuild)
    }

    pub fn is_quickfix(self) -> bool {
        matches!(
            self,
            Self::ColdReload
                | Self::PrepareQuickfix
                | Self::PackageQuickfix
                | Self::SignQuickfix
                | Self::AssembleQuickfix
        )
    }
}

/// Per-build signing policy selected by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SigningPolicy {
    /// Sign when the selected product resolves a signing configuration;
    /// otherwise skip signing and emit unsigned artifacts (default behavior).
    #[default]
    Auto,
    /// Skip all signing tasks without reading or validating signing material,
    /// removing stale signed outputs and emitting unsigned packages.
    Skip,
    /// Require signing for this build and fail explicitly if signing is
    /// unsupported for the target/action, no signing configuration is resolved,
    /// or signing material is missing or invalid.
    Require,
}

impl SigningPolicy {
    pub fn from_name(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "skip" => Some(Self::Skip),
            "require" => Some(Self::Require),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Skip => "skip",
            Self::Require => "require",
        }
    }
}

#[derive(Clone, Default)]
pub struct BuildRequest {
    /// Product action selected at the JavaScript CLI/API boundary.
    pub action: BuildAction,
    /// Build target: hap, hsp, har, app, preview, test
    ///
    /// `test` mirrors hvigor's `hvigorw test` task: local unit-test build root
    /// (`.test/`), GenerateUnitTestTemplate, TestAbility injection, and test
    /// compilation (no HAP packaging). Hvigor injects `buildRoot=.test`,
    /// `isLocalTest=true`, `unitTestMode=true`, `ohos-test-coverage=true` and
    /// `unit.test.replace.page` defaults for the `test` task; arkdown derives
    /// the same behavior from the target alone.
    pub target: String,
    /// Scope filter for local unit tests (`-s class` parameter in the generated
    /// `Index.ets`; hvigor extra config `scope`). Optional — hvigor leaves the
    /// template parameter empty when unset.
    pub scope: Option<String>,
    /// Code-coverage instrumentation for local unit tests (hvigor extra config
    /// `ohos-test-coverage`). Defaults to `true` for `--target test`, matching
    /// hvigor's `setTestDefaultParameters` injection.
    pub ohos_test_coverage: Option<bool>,
    /// Optional source-path filter forwarded to hvigor's
    /// `testFrameworkPar.coveragePathFilter`.
    pub coverage_path_filter: Option<String>,
    /// Hvigor coverage selection mode: `black`, `white`, or `full`.
    pub coverage_mode: Option<String>,
    /// Replacement page used by `ReplaceUnitTestIndexFile` and Previewer.
    pub unit_test_replace_page: Option<String>,
    /// Fast build app: hvigor `packOptions.fastBuildApp` — skip the normal HAP
    /// packaging and copy the compiled intermediates into
    /// `intermediates/fastApp/<target>/` for IDE fast deployment
    /// (hvigor `FastPackageHap`).
    pub fast_build_app: bool,
    /// Per-build signing policy (`auto` default, `skip` for `--no-sign`,
    /// `require` for `--sign`).
    pub signing_policy: SigningPolicy,
    /// Build mode name: `debug`, `release`, `test`, or a custom mode declared in `app.buildModeSet`.
    pub mode: String,
    /// Hook performance analysis level. Only `verbose` and `trace` enable
    /// Hvigor's compile-event factory.
    pub analyze: AnalyzeModeChoice,
    /// Explicit ArkTS compiler language override. Omitted builds use the
    /// selected product's `arkTSVersion`, whose schema default is ArkTS 1.1.
    pub arkts_version: Option<ArktsLanguageVersion>,
    /// Scope to a specific module
    pub module: Option<String>,
    /// Product name
    pub product: Option<String>,
    /// Project root (default: current directory)
    pub project: Option<PathBuf>,
    /// Named target configuration to use (from build-profile.json5 targets[].name).
    ///
    /// When specified, overrides the automatic target selection (buildModeSet + product
    /// matching) and forces the use of the named target configuration.
    /// This implements the multi-target product execution model: different targets can
    /// be built separately to produce multiple artifacts from the same source.
    ///
    /// The JavaScript CLI's `--build-target-name phone` option selects the
    /// target named `phone`.
    pub build_target_name: Option<String>,
    /// Override the application build version for this invocation.
    ///
    /// Mirrors hvigor extra config `buildVersion` and takes precedence over the
    /// selected product and `AppScope/app.json5`.
    pub build_version: Option<String>,
    /// Watch mode: rebuild on source file changes.
    pub watch: bool,
    /// Coverage instrumentation mode: inject the Hvigor-compatible BJC coverage runtime
    /// and counters used by `collectCoverage` (F20).
    pub coverage: bool,
    /// Enable AddressSanitizer for the generated package.
    ///
    /// Mirrors hvigor extra config `ohos-debug-asan=true`.
    pub ohos_debug_asan: bool,
    /// Enable HWAddressSanitizer for the generated package.
    ///
    /// Mirrors hvigor extra config `ohos-enable-hwasan=true`.
    pub ohos_enable_hwasan: bool,
    /// Enable ThreadSanitizer (`ohos-enable-tsan=true`).
    pub ohos_enable_tsan: bool,
    /// Enable UndefinedBehaviorSanitizer (`ohos-enable-ubsan=true`).
    pub ohos_enable_ubsan: bool,
    /// Enable the HMS BinXO native post-processor.
    ///
    /// Mirrors hvigor extra config `ohos-enable-binxo=true`. BinXO also
    /// requires HWASan; requesting BinXO without HWASan reaches
    /// `DoNativeBinxo` and fails with the same validation boundary as hvigor.
    pub ohos_enable_binxo: bool,
    /// Compile native C/C++ sources through `zig cc` and `zig c++` while
    /// retaining the selected OHOS SDK sysroot, ABI, CMake, and Ninja setup.
    ///
    /// Zig must be available on `PATH`. Disabled by default so the native
    /// command remains identical to hvigor unless explicitly requested.
    pub enable_zig: bool,
    /// Preview mode: watch resource directories and trigger resource recompilation (M3).
    /// Implies --watch; focuses change detection on src/main/resources/ for faster
    /// resource-only rebuilds during DevEco IDE preview sessions.
    pub preview: bool,
    /// Require the previewed page to use exactly one `@Entry`, matching the
    /// source compiler's `projectConfig.checkEntry` override.
    pub check_entry: bool,
    /// Emit ArkUI Inspector `.debugLine(...)` calls on system components.
    ///
    /// Mirrors hvigor extra config `debugLine=true` (`InjectUtil.isDebugLineEnable`
    /// -> `projectConfig.debugLine` -> `ets-loader` `projectConfig.enableDebugLine`).
    /// Independent of debug/release build mode and defaults to `false`.
    pub debug_line: bool,
    /// Internal Preview transform state retained by incremental rebuilds without
    /// recursively starting another watcher.
    #[doc(hidden)]
    pub preview_transform_mode: bool,
    /// Disable the ABC compile cache (parity mode).
    ///
    /// When set, the ABC compilation step skips the coarse-grained `TaskInputs`
    /// cache hit check and always recompiles from source.  This is the equivalent
    /// of hvigor's `--no-cache` flag for the ABC compilation stage.
    ///
    /// Use this flag when comparing arkdown ABC output with hvigor's output to
    /// ensure both tools run the full compilation pipeline rather than returning
    /// a cached artifact.
    pub disable_abc_cache: bool,
    /// Override the ABC ProgramCache `.protoBin` file path (upstream `es2abc --cache-file`).
    ///
    /// When specified, this path is used as the `--cache-file` argument for the ABC
    /// compilation step instead of the automatically derived per-module cache path.
    /// Supports both a bare path (`file.protoBin`) and a manifest reference
    /// (`@modules.cache`) matching upstream es2abc semantics.
    ///
    pub cache_file: Option<PathBuf>,
    /// ABC compiler backend. `auto` and `sdk` both use SDK es2abc for hvigor parity.
    pub abc_backend: AbcBackendChoice,
    /// Enable the ArkUI-X `projectConfig.isCrossplatform` source contract.
    pub is_crossplatform: bool,
    /// Downgrade cross-platform API contract errors to warnings, matching
    /// `projectConfig.ignoreCrossplatformCheck`.
    pub ignore_crossplatform_check: bool,
    /// Skip ArkTS linter and TypeScript build diagnostics while retaining the
    /// checker-owned type facts required by OXC transforms. This affects build
    /// validation only; emitted-source behavior stays identical.
    pub skip_checker: bool,
    /// Skip built-in ArkTS linter checks during build (`All` disables all rules;
    /// `Rules` disables only the specified canonical rule names). TypeScript
    /// syntactic/semantic diagnostics and transform type facts remain active.
    pub skip_linter: SkipLinter,
    /// Enable coarse build cache and ABC ProgramCache handoff.
    pub cache: bool,

    // ── Watch-mode hot-rebuild flags ──────────────────────────────────────────
    // These are set programmatically by WatchStage for hot (ETS/TS source only)
    // changes; they are not accepted from the public JavaScript CLI.
    /// Skip resource compilation in this rebuild (hot-reload optimization).
    ///
    /// Set by the watch stage when only ETS/TS source files changed and no
    /// resource files need recompilation.  Mirrors hvigor's hot rebuild path.
    pub skip_resource: bool,

    /// Skip profile processing in this rebuild (hot-reload optimization).
    ///
    /// Set by the watch stage when only ETS/TS source files changed and
    /// `module.json5`/`build-profile.json5` have not been modified.
    pub skip_profile: bool,

    /// Typed changed-file batch supplied by the watch coordinator.
    ///
    /// This is intentionally internal: hvigor passes the watcher change set to
    /// `shouldInvalidCache`; it is not a user-facing command-line option.
    pub watch_invalidation: Option<WatchInvalidationBatch>,

    /// Numeric SDK compression level mapped from hvigor-config's
    /// `ohos.pack.compressLevel` (`fast`/`standard`/`ultimate`).
    pub pack_compress_level: Option<u32>,

    /// Device types injected by DevEco through `ohos.align.deviceTypes`.
    pub align_device_types: Vec<String>,

    /// Explicit `ohos.collect.debugSymbol` override.
    pub collect_debug_symbol: Option<bool>,

    /// Runtime-owned `ohos.uiTransform.Optimization` property.
    pub ui_transform_optimization: bool,

    /// Runtime-owned `ohos.integratedHsp.useGetCurrentBundleName` property.
    pub integrated_hsp_use_get_current_bundle_name: bool,

    /// Runtime-owned `ohos.byteCodeHar.integratedOptimization` property.
    pub byte_code_har_integrated_optimization: bool,

    /// Runtime-owned `hvigor.keepDependency` property.
    pub keep_dependency: bool,

    /// Remaining typed OHOS plugin properties supplied by the JS runtime.
    pub hvigor_properties: HvigorRuntimeProperties,

    /// Hvigor `parameterFile` extra-parameter override supplied by the JS entry.
    pub parameter_file_override: Option<PathBuf>,

    /// Node executable supplied by the same-process JavaScript runtime.
    pub node_executable: Option<PathBuf>,

    /// Same-process JavaScript host for source-owned SDK CommonJS checkers.
    /// Rust and tsrs retain all build and type-check orchestration.
    pub sdk_plugin_host: Option<Arc<dyn NativeOhSdkPluginHost>>,

    /// Same-process JavaScript host for loading compile plugins registered via
    /// `moduleContext.loadCompilePlugin` or `arkOptions.compilePluginFile`.
    pub compile_plugin_host: Option<Arc<dyn CompilePluginHost>>,

    /// Allocator-owned page reclamation at typed build lifecycle boundaries.
    pub heap_reclaimer: Option<Arc<dyn BuildHeapReclaimer>>,

    /// Project-scoped Hvigor cache directory resolved by `PathUtil` in the JS
    /// runtime. Direct package builds derive `<project>/.hvigor` at the use site.
    pub hvigor_cache_dir: Option<PathBuf>,
}

impl BuildRequest {
    pub(crate) fn reclaim_heap(&self, boundary: BuildHeapBoundary) {
        if let Some(reclaimer) = &self.heap_reclaimer {
            reclaimer.reclaim(boundary);
        }
    }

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

    /// Resolve the npm launcher exactly where hvigor's `NpmCommandBuilder`
    /// looks for it: beside the Node executable that owns the current build.
    /// Windows Node installations expose `npm.cmd`; Unix installations expose
    /// `npm`. No host installation directory is assumed.
    pub fn resolved_npm_executable(&self) -> PathBuf {
        let node = self.resolved_node_executable();
        let npm = arkdown_path::HostPlatform::CURRENT.command_shim_name("npm");
        match node
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            Some(parent) => parent.join(npm),
            None => PathBuf::from(npm),
        }
    }

    pub fn build_mode(&self) -> arkdown_core::BuildMode {
        arkdown_core::BuildMode::from_name(&self.mode)
    }

    pub fn output_target(&self) -> Result<arkdown_core::OutputTarget> {
        match self.target.as_str() {
            "hap" => Ok(arkdown_core::OutputTarget::Hap),
            "hsp" => Ok(arkdown_core::OutputTarget::Hsp),
            "har" => Ok(arkdown_core::OutputTarget::Har),
            // APP is a project-level aggregate (`assembleApp`); the module-level
            // output target is neutral.
            "app" => Ok(arkdown_core::OutputTarget::Hap),
            "preview" => Ok(arkdown_core::OutputTarget::Preview),
            // Local unit test build (`hvigorw test`): `.test` build root, test
            // template generation, TestAbility injection, no HAP packaging.
            "test" => Ok(arkdown_core::OutputTarget::Test),
            target => {
                anyhow::bail!(
          "unsupported build target '{target}'; expected 'hap', 'hsp', 'har', 'app', 'preview', or 'test'"
        )
            }
        }
    }
}
