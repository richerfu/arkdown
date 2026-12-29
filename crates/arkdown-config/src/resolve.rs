use std::path::{Path, PathBuf};

use arkdown_core::{ArkdownConfig, BuildMode, OutputTarget, SigningConfig};

use crate::build_profile::{parse_api_version, RawSigningMaterial};
use crate::error::ConfigError;
use crate::project_model::{
    EvaluatedProjectModel, EvaluatedProjectOptions, HvigorEvaluationDelta, RawProjectSnapshot,
};
use crate::script_classifier::HvigorEvaluationMode;
use serde::Deserialize;

/// Owns one complete configuration load from the project model on disk.
pub struct ArkdownConfigLoader<'a> {
    root: &'a Path,
    mode: BuildMode,
    target: OutputTarget,
    product_name: Option<&'a str>,
    module_name: Option<&'a str>,
}

/// Resolves signing material at the same project boundary as Hvigor.
///
/// `SignUtil.getSigningConfigInputFiles` passes every configured material path
/// through `FileUtil.convertToAbsolutePath(path, projectDir)`. Keeping that
/// conversion in the config owner makes signing independent of the caller's
/// current working directory.
pub(crate) struct SigningConfigDecoder<'a> {
    project_root: &'a Path,
}

impl<'a> SigningConfigDecoder<'a> {
    pub(crate) fn new(project_root: &'a Path) -> Self {
        Self { project_root }
    }

    pub(crate) fn decode(
        &self,
        name: Option<&str>,
        material: &RawSigningMaterial,
    ) -> SigningConfig {
        SigningConfig {
            name: name.map(str::to_string),
            cert_path: self.path(&material.cert_path),
            key_alias: material.key_alias.clone(),
            key_password: material.key_password.clone(),
            profile_path: self.path(&material.profile),
            sign_alg: material.sign_alg.clone(),
            store_file: self.path(&material.store_file),
            store_password: material.store_password.clone(),
        }
    }

    fn path(&self, configured: &str) -> PathBuf {
        if configured.trim().is_empty() {
            return PathBuf::new();
        }
        let path = PathBuf::from(configured);
        if path.has_root() {
            arkdown_path::lexical_normalize(&path)
        } else {
            arkdown_path::lexical_normalize(&self.project_root.join(path))
        }
    }
}

impl<'a> ArkdownConfigLoader<'a> {
    pub fn new(
        root: &'a Path,
        mode: BuildMode,
        target: OutputTarget,
        product_name: Option<&'a str>,
        module_name: Option<&'a str>,
    ) -> Self {
        Self {
            root,
            mode,
            target,
            product_name,
            module_name,
        }
    }

    /// Parse and resolve the complete project configuration using the static
    /// fast-path pipeline.
    pub fn load(self) -> Result<ArkdownConfig, ConfigError> {
        let Self {
            root,
            mode,
            target,
            product_name,
            module_name,
        } = self;
        let raw = RawProjectSnapshot::load_eager(root, product_name)?;
        let delta = HvigorEvaluationDelta::fast_path(&raw);
        let evaluated = EvaluatedProjectModel::resolve(
            &raw,
            delta,
            EvaluatedProjectOptions {
                mode,
                target,
                product_name,
                module_name,
                evaluation_mode: HvigorEvaluationMode::FastPath,
            },
        )?;
        Ok(evaluated.config)
    }
}

/// Parse the project at `root` and return a fully resolved [`ArkdownConfig`].
pub fn load_config(
    root: &Path,
    mode: BuildMode,
    target: OutputTarget,
    product_name: Option<&str>,
    module_name: Option<&str>,
) -> Result<ArkdownConfig, ConfigError> {
    ArkdownConfigLoader::new(root, mode, target, product_name, module_name).load()
}

#[derive(Debug)]
pub struct HvigorSdkCache {
    pub compile_api_version: Option<u32>,
    pub toolchains_version: Option<String>,
    pub preferred_sdk_root: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHvigorCacheMeta {
    #[serde(default)]
    tool_chains_version: Option<String>,
    #[serde(default)]
    compile_sdk_version: Option<String>,
}

/// SDK selection materialized by hvigor's ArkTS task configuration.
///
/// `sdkPath` is the SDK distribution root while `etsLoaderPath` identifies
/// the exact OpenHarmony component. Both are emitted with host-native path
/// syntax, so arkdown keeps them as `PathBuf` and never rewrites separators.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHvigorProjectConfig {
    #[serde(default)]
    sdk_path: Option<PathBuf>,
    #[serde(default)]
    ets_loader_path: Option<PathBuf>,
}

impl RawHvigorProjectConfig {
    fn existing_sdk_root(self, project_root: &Path) -> Option<PathBuf> {
        self.sdk_path
            .and_then(|path| Self::existing_path(project_root, path))
            .or_else(|| {
                self.ets_loader_path
                    .and_then(|path| Self::existing_path(project_root, path))
                    .and_then(|loader| {
                        loader
                            .ancestors()
                            .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "ets"))
                            .and_then(Path::parent)
                            .map(Path::to_path_buf)
                    })
            })
    }

    fn existing_path(project_root: &Path, path: PathBuf) -> Option<PathBuf> {
        let path = if path.is_absolute() {
            path
        } else {
            project_root.join(path)
        };
        path.is_dir().then_some(path)
    }
}

impl HvigorSdkCache {
    pub fn load(project_root: &Path) -> Option<Self> {
        let cache_dir = project_root.join(".hvigor").join("cache");
        let contents = fs_err::read_to_string(cache_dir.join("meta.json")).ok()?;
        let raw = serde_json::from_str::<RawHvigorCacheMeta>(&contents).ok()?;
        let compile_api_version = raw
            .compile_sdk_version
            .as_deref()
            .and_then(parse_api_version);
        let preferred_sdk_root = fs_err::read_to_string(cache_dir.join("project-config.json"))
            .ok()
            .and_then(|contents| serde_json::from_str::<RawHvigorProjectConfig>(&contents).ok())
            .and_then(|config| config.existing_sdk_root(project_root));
        Some(Self {
            compile_api_version,
            toolchains_version: raw.tool_chains_version.filter(|value| !value.is_empty()),
            preferred_sdk_root,
        })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_material_paths_follow_hvigor_project_directory_resolution() {
        let project_root = std::env::temp_dir().join("arkdown-signing-material");
        let material = RawSigningMaterial {
            cert_path: "./SignFile/debug.cer".to_string(),
            key_alias: "debug".to_string(),
            key_password: "key-password".to_string(),
            profile: "SignFile/debug.p7b".to_string(),
            sign_alg: "SHA256withECDSA".to_string(),
            store_file: "./SignFile/debug.p12".to_string(),
            store_password: "store-password".to_string(),
        };

        let signing = SigningConfigDecoder::new(&project_root).decode(Some("default"), &material);

        assert_eq!(signing.name.as_deref(), Some("default"));
        assert_eq!(signing.cert_path, project_root.join("SignFile/debug.cer"));
        assert_eq!(
            signing.profile_path,
            project_root.join("SignFile/debug.p7b")
        );
        assert_eq!(signing.store_file, project_root.join("SignFile/debug.p12"));

        let empty = RawSigningMaterial {
            cert_path: "   ".to_string(),
            key_alias: "debug".to_string(),
            key_password: String::new(),
            profile: String::new(),
            sign_alg: "SHA256withECDSA".to_string(),
            store_file: String::new(),
            store_password: String::new(),
        };
        let empty_signing = SigningConfigDecoder::new(&project_root).decode(Some("empty"), &empty);
        assert!(empty_signing.cert_path.as_os_str().is_empty());
        assert!(empty_signing.profile_path.as_os_str().is_empty());
        assert!(empty_signing.store_file.as_os_str().is_empty());
    }

    /// Smoke test: `load_config` on a non-existent root returns `FileNotFound`.
    #[test]
    fn test_load_config_missing_root() {
        let result = load_config(
            Path::new("/nonexistent/project"),
            BuildMode::Debug,
            OutputTarget::Hap,
            None,
            None,
        );
        assert!(
            matches!(result, Err(ConfigError::FileNotFound(_))),
            "expected FileNotFound, got: {result:?}"
        );
    }

    #[test]
    fn selected_product_arkts_version_reaches_the_resolved_config() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().join("project");
        let sdk = temp.path().join("sdk");
        std::fs::create_dir_all(project.join("AppScope")).expect("AppScope");
        std::fs::create_dir_all(project.join(".hvigor/cache")).expect("hvigor cache");
        std::fs::create_dir_all(sdk.join("ets")).expect("SDK ETS component");
        std::fs::write(
            project.join("build-profile.json5"),
            r#"{
                app: {
                    products: [{
                        name: "default",
                        arkTSVersion: "1.2",
                        targetSdkVersion: "26",
                        compatibleSdkVersion: "23",
                        runtimeOS: "OpenHarmony",
                    }],
                },
                modules: [],
            }"#,
        )
        .expect("build profile");
        std::fs::write(
            project.join("AppScope/app.json5"),
            r#"{ app: { bundleName: "com.example.static" } }"#,
        )
        .expect("app profile");
        std::fs::write(
            project.join(".hvigor/cache/project-config.json"),
            serde_json::json!({ "sdkPath": sdk }).to_string(),
        )
        .expect("SDK selection cache");

        let config = load_config(&project, BuildMode::Debug, OutputTarget::Hap, None, None)
            .expect("resolve ArkTS 1.2 product");

        assert_eq!(
            config.product.arkts_version,
            arkdown_core::ArktsLanguageVersion::V1_2
        );
    }

    #[test]
    fn test_hvigor_sdk_cache_loads_toolchain_api_selection() {
        let tmp =
            std::env::temp_dir().join(format!("arkdown_hvigor_sdk_cache_{}", std::process::id()));
        let cache_dir = tmp.join(".hvigor").join("cache");
        std::fs::create_dir_all(&cache_dir).expect("create hvigor cache dir");
        std::fs::write(
            cache_dir.join("meta.json"),
            r#"{"toolChainsVersion":"6.0.0.47","compileSdkVersion":"6.0.0(20)"}"#,
        )
        .expect("write hvigor cache meta");
        let sdk_root = tmp.join("selected-sdk");
        std::fs::create_dir_all(&sdk_root).expect("create selected SDK root");
        std::fs::write(
            cache_dir.join("project-config.json"),
            serde_json::json!({ "sdkPath": sdk_root }).to_string(),
        )
        .expect("write hvigor project config");

        let cache = HvigorSdkCache::load(&tmp).expect("load hvigor sdk cache");

        assert_eq!(cache.compile_api_version, Some(20));
        assert_eq!(cache.toolchains_version.as_deref(), Some("6.0.0.47"));
        assert_eq!(
            cache.preferred_sdk_root.as_deref(),
            Some(sdk_root.as_path())
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Smoke test: `load_config` with a valid temp project directory (old format, bundleName in product).
    #[test]
    fn test_load_config_temp_project() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("arkdown_config_test_project");
        std::fs::create_dir_all(&tmp).unwrap();

        // Write build-profile.json5
        let bp_content = r#"{
            app: {
                products: [{
                    name: "default",
                    bundleName: "com.example.testapp",
                    compatibleSdkVersion: "5.0.0(12)",
                    runtimeOS: "HarmonyOS",
                }],
            },
            modules: [{
                name: "entry",
                srcPath: "./entry",
            }]
        }"#;
        let mut f = std::fs::File::create(tmp.join("build-profile.json5")).unwrap();
        f.write_all(bp_content.as_bytes()).unwrap();

        // No module.json5 — should fall back to Entry type, and SDK may or may not be found.
        let result = load_config(&tmp, BuildMode::Debug, OutputTarget::Hap, None, None);

        match result {
            Ok(cfg) => {
                assert_eq!(cfg.product.bundle_name, "com.example.testapp");
                assert_eq!(cfg.modules.len(), 1);
                assert_eq!(cfg.modules[0].name, "entry");
                assert_eq!(
                    cfg.modules[0].src_path,
                    arkdown_path::AbsPath::canonicalize(&tmp)
                        .unwrap()
                        .join("entry")
                        .into_path_buf()
                );
                assert_eq!(
                    cfg.modules[0].module_type,
                    arkdown_core::OhosModuleType::Entry
                );
            }
            Err(ConfigError::SdkNotFound) => {
                // Acceptable on machines without DevEco Studio
            }
            Err(e) => panic!("unexpected error: {e}"),
        }

        // Cleanup
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// load_config with real OHOS format: bundleName from AppScope/app.json5,
    /// signingConfigs at app level, product references signing by name.
    #[test]
    fn test_load_config_real_format_appscope_bundle_name() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("arkdown_config_real_format_test");
        std::fs::create_dir_all(tmp.join("AppScope")).unwrap();

        // AppScope/app.json5
        let app_content = r#"{
            "app": {
                "bundleName": "com.example.realapp",
                "vendor": "example",
                "versionCode": 1000000,
                "versionName": "1.0.0"
            }
        }"#;
        let mut f = std::fs::File::create(tmp.join("AppScope/app.json5")).unwrap();
        f.write_all(app_content.as_bytes()).unwrap();

        // build-profile.json5 — no bundleName in product, signingConfigs at app level
        let bp_content = r#"{
            app: {
                signingConfigs: [
                    {
                        name: "default",
                        type: "HarmonyOS",
                        material: {
                            certpath: "/test/cert.cer",
                            keyAlias: "testKey",
                            keyPassword: "enc_kp",
                            profile: "/test/debug.p7b",
                            signAlg: "SHA256withECDSA",
                            storeFile: "/test/debug.p12",
                            storePassword: "enc_sp"
                        }
                    }
                ],
                products: [{
                    name: "default",
                    signingConfig: "default",
                    targetSdkVersion: "5.0.5(17)",
                    compatibleSdkVersion: "5.0.5(17)",
                    runtimeOS: "HarmonyOS",
                }],
                buildModeSet: [{ name: "debug" }, { name: "release" }]
            },
            modules: [{
                name: "entry",
                srcPath: "./entry",
            }]
        }"#;
        let mut f = std::fs::File::create(tmp.join("build-profile.json5")).unwrap();
        f.write_all(bp_content.as_bytes()).unwrap();

        let result = load_config(&tmp, BuildMode::Debug, OutputTarget::Hap, None, None);

        match result {
            Ok(cfg) => {
                // bundleName comes from AppScope/app.json5
                assert_eq!(cfg.product.bundle_name, "com.example.realapp");
                // Signing config resolved by name
                let sc = cfg
                    .product
                    .signing_config
                    .as_ref()
                    .expect("signing config present");
                assert_eq!(sc.name.as_deref(), Some("default"));
                assert_eq!(sc.key_alias, "testKey");
                assert_eq!(sc.cert_path, std::path::Path::new("/test/cert.cer"));
                // targetSdkVersion used for compile_api_version
                assert_eq!(cfg.sdk_config.compile_api_version, 17);
                assert_eq!(cfg.product.target_sdk_version.as_deref(), Some("5.0.5(17)"));
            }
            Err(ConfigError::SdkNotFound) => {
                // Acceptable on machines without DevEco Studio
            }
            Err(e) => panic!("unexpected error: {e}"),
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Verify that `ruleOptions.rules` and `consumerFiles` paths are resolved
    /// relative to the project root and stored in `ObfuscationConfig`.
    #[test]
    fn test_load_config_obfuscation_rule_files_resolved() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join("arkdown_config_obf_rules_test");
        std::fs::create_dir_all(&tmp).unwrap();

        let bp_content = r#"{
            app: {
                products: [{
                    name: "default",
                    bundleName: "com.example.obftest",
                    compatibleSdkVersion: "5.0.0(12)",
                    runtimeOS: "HarmonyOS",
                    buildOption: {
                        arkOptions: {
                            integratedHsp: true,
                            obfuscation: {
                                ruleOptions: {
                                    enable: true,
                                    rules: ["./obfuscation-rules.txt", "./extra-rules.txt"]
                                },
                                consumerFiles: "./consumer-rules.txt"
                            },
                            runtimeOnly: {
                                packages: ["@ohos/runtime-only"],
                                sources: ["src/main/ets/runtime"]
                            }
                        }
                    }
                }],
            },
            modules: []
        }"#;
        let mut f = std::fs::File::create(tmp.join("build-profile.json5")).unwrap();
        f.write_all(bp_content.as_bytes()).unwrap();

        let result = load_config(&tmp, BuildMode::Release, OutputTarget::Hap, None, None);

        match result {
            Ok(cfg) => {
                let ark_opts = cfg
                    .product
                    .build_option
                    .ark_options
                    .as_ref()
                    .expect("ark_options present");
                let obf = ark_opts.obfuscation.as_ref().expect("obfuscation present");
                assert!(obf.enable_obfuscation);
                assert_eq!(obf.rule_files.len(), 2);
                // Paths must be absolute (resolved against project root).
                assert!(obf.rule_files[0].is_absolute());
                assert!(obf.rule_files[0].ends_with("obfuscation-rules.txt"));
                assert!(obf.rule_files[1].ends_with("extra-rules.txt"));
                assert_eq!(obf.consumer_rule_files.len(), 1);
                assert!(obf.consumer_rule_files[0].is_absolute());
                assert!(obf.consumer_rule_files[0].ends_with("consumer-rules.txt"));
                let runtime_only = ark_opts.runtime_only.as_ref().expect("runtimeOnly present");
                assert_eq!(runtime_only.packages, vec!["@ohos/runtime-only"]);
                assert_eq!(runtime_only.sources, vec!["src/main/ets/runtime"]);
                assert_eq!(ark_opts.integrated_hsp, Some(true));
            }
            Err(ConfigError::SdkNotFound) => {
                // Acceptable on machines without DevEco Studio
            }
            Err(e) => panic!("unexpected error: {e}"),
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_module_type_matches_output_target() {
        use arkdown_core::OhosModuleType;
        assert!(OhosModuleType::Entry.matches_output_target(&OutputTarget::Hap));
        assert!(OhosModuleType::Feature.matches_output_target(&OutputTarget::Hap));
        assert!(!OhosModuleType::Har.matches_output_target(&OutputTarget::Hap));
        assert!(OhosModuleType::Har.matches_output_target(&OutputTarget::Har));
        assert!(OhosModuleType::Shared.matches_output_target(&OutputTarget::Hsp));
    }

    /// Upstream `BuildModeManager.initProjectBuildOptions`: declared custom modes
    /// in `app.buildModeSet` are accepted and merge `app.buildModeSet[mode].buildOption`
    /// beneath `app.products[product].buildOption`.
    #[test]
    fn test_load_config_custom_build_mode_merges_build_mode_set_and_product_precedence() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("build-profile.json5"),
            r#"{
                app: {
                    products: [{
                        name: "default",
                        bundleName: "com.example.staging",
                        compatibleSdkVersion: "5.0.0(12)",
                        runtimeOS: "HarmonyOS",
                        buildOption: {
                            arkOptions: {
                                buildProfileFields: {
                                    SHARED: "from-product"
                                }
                            }
                        }
                    }],
                    buildModeSet: [
                        { name: "debug" },
                        {
                            name: "staging",
                            buildOption: {
                                debuggable: false,
                                strictMode: { caseSensitiveCheck: true },
                                arkOptions: {
                                    buildProfileFields: {
                                        ENV: "staging",
                                        SHARED: "from-mode"
                                    }
                                }
                            }
                        }
                    ]
                },
                modules: []
            }"#,
        )
        .expect("write build-profile.json5");

        match load_config(
            tmp.path(),
            BuildMode::from_name("staging"),
            OutputTarget::Har,
            None,
            None,
        ) {
            Ok(cfg) => {
                assert_eq!(cfg.build_mode.as_str(), "staging");
                assert!(!cfg.is_debug());
                assert!(cfg.is_release_like());
                assert_eq!(cfg.compiler_build_mode(), "Release");
                assert_eq!(cfg.product.build_option.debuggable, Some(false));
                assert!(cfg.product.build_option.strict_mode.case_sensitive_check);
                let fields = &cfg
                    .product
                    .build_option
                    .ark_options
                    .as_ref()
                    .expect("ark_options")
                    .build_profile_fields;
                assert_eq!(fields["ENV"], "staging");
                assert_eq!(fields["SHARED"], "from-product");
            }
            Err(ConfigError::SdkNotFound) => {
                // Acceptable on machines without DevEco Studio
            }
            Err(error) => panic!("unexpected error: {error}"),
        }
    }

    /// Upstream `BuildOptionUtil.validateBuildMode`: undeclared modes fail with a
    /// typed diagnostic listing all available modes (`app.buildModeSet` union
    /// built-in `debug`, `release`, `test`).
    #[test]
    fn test_load_config_undeclared_build_mode_reports_available_modes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("build-profile.json5"),
            r#"{
                app: {
                    products: [{ name: "default", compatibleSdkVersion: "5.0.0(12)" }],
                    buildModeSet: [{ name: "debug" }, { name: "staging" }]
                },
                modules: []
            }"#,
        )
        .expect("write build-profile.json5");

        let error = load_config(
            tmp.path(),
            BuildMode::from_name("canary"),
            OutputTarget::Har,
            None,
            None,
        )
        .expect_err("undeclared mode must be rejected");
        match &error {
            ConfigError::UnsupportedBuildMode {
                mode,
                available_modes,
                ..
            } => {
                assert_eq!(mode, "canary");
                assert_eq!(available_modes, &["debug", "staging", "release", "test"]);
            }
            other => panic!("expected UnsupportedBuildMode, got {other:?}"),
        }
        let message = error.to_string();
        assert!(message.contains("'canary'"), "message: {message}");
        assert!(
            message.contains("'debug', 'staging', 'release', 'test'"),
            "message: {message}"
        );

        // When buildModeSet is absent, only built-in modes are available.
        std::fs::write(
            tmp.path().join("build-profile.json5"),
            r#"{
                app: {
                    products: [{ name: "default", compatibleSdkVersion: "5.0.0(12)" }]
                },
                modules: []
            }"#,
        )
        .expect("write build-profile.json5 without buildModeSet");
        let absent_error = load_config(
            tmp.path(),
            BuildMode::from_name("staging"),
            OutputTarget::Har,
            None,
            None,
        )
        .expect_err("custom mode without buildModeSet must be rejected");
        match absent_error {
            ConfigError::UnsupportedBuildMode {
                mode,
                available_modes,
                ..
            } => {
                assert_eq!(mode, "staging");
                assert_eq!(available_modes, vec!["debug", "release", "test"]);
            }
            other => panic!("expected UnsupportedBuildMode, got {other:?}"),
        }
    }

    #[test]
    fn test_load_config_rejects_invalid_declared_build_mode_name() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("build-profile.json5"),
            r#"{
                app: {
                    products: [{ name: "default", compatibleSdkVersion: "5.0.0(12)" }],
                    buildModeSet: [{ name: "../escape" }]
                },
                modules: []
            }"#,
        )
        .expect("write build-profile.json5");

        let error = load_config(
            tmp.path(),
            BuildMode::from_name("../escape"),
            OutputTarget::Har,
            None,
            None,
        )
        .expect_err("path-unsafe declared build mode name must fail validation");
        assert!(
            matches!(error, ConfigError::ValidationError { .. }),
            "expected ValidationError, got {error:?}"
        );
    }
}
