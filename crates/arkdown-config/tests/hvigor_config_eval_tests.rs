use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use arkdown_config::build_profile::{
    BuildOptionProfileInventory, EffectiveModuleBuildOptionResolver,
};
use arkdown_config::{
    ArkdownCustomConfig, ConfigError, EvaluatedProjectModel, EvaluatedProjectOptions,
    HvigorEvaluationDelta, HvigorEvaluationMode, HvigorScriptClassifier, RawAppOptOverride,
    RawProjectOhosOverrides, RawProjectSnapshot, RawSigningConfigOverride,
    RawSigningMaterialOverride,
};
use arkdown_core::{BuildMode, OutputTarget};

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(path, content).expect("write file");
}

fn create_minimal_project(root: &Path) -> PathBuf {
    let sdk_raw = root.join("fake-sdk");
    std::fs::create_dir_all(sdk_raw.join("ets/api")).expect("create sdk ets/api");
    std::fs::create_dir_all(sdk_raw.join("ets/build-tools/ets-loader/declarations"))
        .expect("create sdk ets-loader");
    std::fs::create_dir_all(sdk_raw.join("toolchains")).expect("create sdk toolchains");
    write_file(
        &sdk_raw.join("ets/oh-uni-package.json"),
        r#"{"apiVersion":"17","version":"5.0.5.165","releaseType":"Release"}"#,
    );
    let sdk = arkdown_path::canonicalize_or_owned(&sdk_raw);
    write_file(
        &root.join(".hvigor/cache/meta.json"),
        r#"{"compileSdkVersion":"5.0.5(17)","toolChainsVersion":"5.0.5.165"}"#,
    );
    write_file(
        &root.join(".hvigor/cache/project-config.json"),
        &serde_json::json!({ "sdkPath": sdk }).to_string(),
    );
    write_file(
        &root.join("build-profile.json5"),
        r#"{
            app: {
                signingConfigs: [
                    {
                        name: "default",
                        type: "HarmonyOS",
                        material: {
                            certpath: "./Sign/base.cer",
                            keyAlias: "baseAlias",
                            keyPassword: "baseKeyPassword",
                            profile: "./Sign/base.p7b",
                            signAlg: "SHA256withECDSA",
                            storeFile: "./Sign/base.p12",
                            storePassword: "baseStorePassword",
                        },
                    },
                ],
                products: [
                    {
                        name: "default",
                        signingConfig: "prefix.default",
                        compatibleSdkVersion: "5.0.5(17)",
                        targetSdkVersion: "5.0.5(17)",
                        runtimeOS: "HarmonyOS",
                    },
                ],
                buildModeSet: [{ name: "debug" }, { name: "release" }],
            },
            modules: [
                {
                    name: "entry",
                    srcPath: "./entry",
                    targets: [{ name: "default", applyToProducts: ["default"] }],
                },
            ],
        }"#,
    );
    write_file(
        &root.join("AppScope/app.json5"),
        r#"{
            app: {
                bundleName: "com.example.baseapp",
                vendor: "baseVendor",
                versionCode: 100,
                versionName: "1.0.0",
                bundleType: "app",
            },
        }"#,
    );
    write_file(
        &root.join("entry/src/main/module.json5"),
        r#"{
            module: {
                name: "entry",
                type: "entry",
                deviceTypes: ["phone"],
            },
        }"#,
    );
    write_file(
        &root.join("entry/build-profile.json5"),
        r#"{
            apiType: "stageMode",
            buildOption: {
                arkOptions: {
                    buildProfileFields: {
                        FROM_MODULE: "module",
                        SHARED: "from-module",
                    },
                },
            },
            targets: [
                {
                    name: "default",
                    config: {
                        buildOption: {
                            arkOptions: {
                                buildProfileFields: {
                                    SHARED: "from-target",
                                    OVERRIDE_ME: "from-target",
                                },
                            },
                        },
                    },
                },
            ],
        }"#,
    );
    sdk
}

#[test]
fn classifier_accepts_pure_default_templates_and_rejects_dynamic_scripts() {
    let pure_cases = [
        (
            "hvigorfile.ts",
            r#"
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            export default {
                system: appTasks,
                plugins: []
            }
            "#,
        ),
        (
            "hvigorfile.ts",
            r#"
            import type { HvigorPlugin } from '@ohos/hvigor';
            import { hapTasks as myHap } from '@ohos/hvigor-ohos-plugin';
            type LocalCfg = { system: typeof myHap; plugins: HvigorPlugin[] };
            export default ({
                system: myHap,
                plugins: [],
                config: { ohos: { overrides: {} } }
            }) satisfies LocalCfg;
            "#,
        ),
        (
            "hvigorfile.js",
            r#"
            "use strict";
            const { harTasks } = require('@ohos/hvigor-ohos-plugin');
            module.exports = { system: harTasks, plugins: [], config: {} };
            "#,
        ),
        (
            "hvigorfile.cjs",
            r#"
            const hsp = require('@ohos/hvigor-ohos-plugin').hspTasks;
            exports.default = { system: hsp };
            "#,
        ),
        (
            "hvigorfile.js",
            r#"
            const { "harTasks": har } = require('@ohos/hvigor-ohos-plugin');
            module.exports = { "system": har, "plugins": [], "config": { "ohos": { "overrides": {} } } };
            "#,
        ),
    ];

    for (name, source) in pure_cases {
        assert!(
            HvigorScriptClassifier::is_pure_default_hvigorfile(Path::new(name), source),
            "expected FastPath for {name}:\n{source}"
        );
    }

    let dynamic_cases = [
        (
            "hvigorfile.ts",
            r#"
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            export default { system: appTasks, plugins: [customPlugin()] };
            "#,
        ),
        (
            "hvigorfile.ts",
            r#"
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            export default {
                system: appTasks,
                config: { ohos: { overrides: { signingConfig: { name: 'x' } } } },
                plugins: [],
            };
            "#,
        ),
        (
            "hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate(() => {});
            export default { system: appTasks, plugins: [] };
            "#,
        ),
        (
            "hvigorfile.ts",
            r#"
            import { legacyAppTasks } from '@ohos/hvigor-ohos-plugin';
            export default { system: legacyAppTasks, plugins: [] };
            "#,
        ),
        (
            "hvigorfile.ts",
            r#"
            import './hvigor/helper';
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            export default { system: appTasks, plugins: [] };
            "#,
        ),
        (
            "hvigorfile.ts",
            r#"
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            export default { system: appTasks, config() {} };
            "#,
        ),
        (
            "hvigorfile.ts",
            r#"
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            export default { ["system"]: appTasks, plugins: [] };
            "#,
        ),
        (
            "hvigorfile.ts",
            "export default { system: appTasks, broken syntax (((",
        ),
    ];

    for (name, source) in dynamic_cases {
        assert!(
            !HvigorScriptClassifier::is_pure_default_hvigorfile(Path::new(name), source),
            "expected Dynamic for {name}:\n{source}"
        );
    }
}

#[test]
fn classifier_switches_to_dynamic_when_hvigorconfig_exists() {
    let temp = tempfile::tempdir().expect("tempdir");
    create_minimal_project(temp.path());
    write_file(
        &temp.path().join("hvigorfile.ts"),
        "import { appTasks } from '@ohos/hvigor-ohos-plugin';\nexport default { system: appTasks, plugins: [] };\n",
    );
    let raw_fast = RawProjectSnapshot::load(temp.path()).expect("load fast");
    assert_eq!(
        HvigorScriptClassifier::classify(&raw_fast),
        HvigorEvaluationMode::FastPath
    );

    write_file(&temp.path().join("hvigorconfig.ts"), "// empty config\n");
    let raw_dyn = RawProjectSnapshot::load(temp.path()).expect("load dyn");
    assert_eq!(
        HvigorScriptClassifier::classify(&raw_dyn),
        HvigorEvaluationMode::Dynamic
    );
}

#[test]
fn signing_config_partial_material_merge_standalone_override_and_app_opt_precedence() {
    let temp = tempfile::tempdir().expect("tempdir");
    let sdk = create_minimal_project(temp.path());
    let raw = RawProjectSnapshot::load(temp.path()).expect("load raw");

    // 1. Partial material override preserves unspecified base fields & normalizes paths
    let mut delta = HvigorEvaluationDelta::fast_path(&raw);
    delta.project_overrides = RawProjectOhosOverrides {
        signing_config: Some(RawSigningConfigOverride {
            name: Some("overrideName".to_string()),
            config_type: None,
            material: Some(RawSigningMaterialOverride {
                cert_path: Some("./Sign/override.cer".to_string()),
                key_password: Some("overrideKeyPass".to_string()),
                ..Default::default()
            }),
        }),
        app_opt: Some(RawAppOptOverride {
            bundle_name: Some("com.example.overrideapp".to_string()),
            vendor: Some("overrideVendor".to_string()),
            version_code: Some(999),
            version_name: Some("9.9.9".to_string()),
            bundle_type: Some("atomicService".to_string()),
            icon: Some("$media:ov_icon".to_string()),
            label: Some("$string:ov_label".to_string()),
        }),
    };

    let evaluated = EvaluatedProjectModel::resolve(
        &raw,
        delta,
        EvaluatedProjectOptions {
            mode: BuildMode::Debug,
            target: OutputTarget::Hap,
            product_name: Some("default"),
            module_name: None,
            evaluation_mode: HvigorEvaluationMode::Dynamic,
        },
    )
    .expect("resolve with partial signing + appOpt overrides");

    let sc = evaluated
        .config
        .product
        .signing_config
        .as_ref()
        .expect("merged signingConfig");
    assert!(
        evaluated
            .config
            .sdk_config
            .ets_loader_path
            .starts_with(&sdk),
        "SDK must resolve hermetically from .hvigor/cache: {:?}",
        evaluated.config.sdk_config.ets_loader_path
    );
    // Base name preserved over override name per upstream mergeSigningConfig
    assert_eq!(sc.name.as_deref(), Some("default"));
    // Overridden fields take override values & normalize against project root
    assert_eq!(sc.cert_path, raw.project_root.join("Sign/override.cer"));
    assert_eq!(sc.key_password, "overrideKeyPass");
    // Omitted fields in override preserve base values!
    assert_eq!(sc.key_alias, "baseAlias");
    assert_eq!(sc.profile_path, raw.project_root.join("Sign/base.p7b"));
    assert_eq!(sc.sign_alg, "SHA256withECDSA");
    assert_eq!(sc.store_file, raw.project_root.join("Sign/base.p12"));
    assert_eq!(sc.store_password, "baseStorePassword");

    assert_eq!(
        evaluated.config.product.bundle_name,
        "com.example.overrideapp"
    );
    assert_eq!(evaluated.config.product.version_code, Some(999));
    assert_eq!(
        evaluated.config.product.version_name.as_deref(),
        Some("9.9.9")
    );
    assert_eq!(
        evaluated.config.product.app_options.vendor.as_deref(),
        Some("overrideVendor")
    );
    assert_eq!(
        evaluated.config.product.app_options.bundle_type.as_deref(),
        Some("atomicService")
    );
    assert_eq!(
        evaluated.config.product.app_options.icon.as_deref(),
        Some("$media:ov_icon")
    );
    assert_eq!(
        evaluated.config.product.app_options.label.as_deref(),
        Some("$string:ov_label")
    );

    // 2. Standalone signing override when product.signingConfig is absent
    let mut standalone_delta = HvigorEvaluationDelta::fast_path(&raw);
    standalone_delta.project_build_profile["app"]["products"][0]
        .as_object_mut()
        .unwrap()
        .remove("signingConfig");
    standalone_delta.project_overrides.signing_config = Some(RawSigningConfigOverride {
        name: Some("standalone".to_string()),
        config_type: Some("HarmonyOS".to_string()),
        material: Some(RawSigningMaterialOverride {
            cert_path: Some("./Sign/standalone.cer".to_string()),
            key_alias: Some("standaloneAlias".to_string()),
            key_password: Some("standaloneKeyPass".to_string()),
            profile: Some("./Sign/standalone.p7b".to_string()),
            sign_alg: Some("SHA256withECDSA".to_string()),
            store_file: Some("./Sign/standalone.p12".to_string()),
            store_password: Some("standaloneStorePass".to_string()),
        }),
    });

    let standalone_eval = EvaluatedProjectModel::resolve(
        &raw,
        standalone_delta,
        EvaluatedProjectOptions {
            mode: BuildMode::Debug,
            target: OutputTarget::Hap,
            product_name: Some("default"),
            module_name: None,
            evaluation_mode: HvigorEvaluationMode::Dynamic,
        },
    )
    .expect("resolve standalone signing override");
    let standalone_sc = standalone_eval
        .config
        .product
        .signing_config
        .as_ref()
        .expect("standalone signingConfig");
    assert_eq!(standalone_sc.name.as_deref(), Some("standalone"));
    assert_eq!(
        standalone_sc.cert_path,
        raw.project_root.join("Sign/standalone.cer")
    );
    assert_eq!(standalone_sc.key_alias, "standaloneAlias");
}

#[test]
fn resolve_enforces_check_build_profile_invariants_and_invalid_bundle_name() {
    let temp = tempfile::tempdir().expect("tempdir");
    create_minimal_project(temp.path());
    let raw = RawProjectSnapshot::load(temp.path()).expect("load raw");

    // Adding a product -> CAN_NOT_ADD_OR_DELETE_PRODUCTS
    let mut add_delta = HvigorEvaluationDelta::fast_path(&raw);
    add_delta.project_build_profile["app"]["products"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "name": "extra",
            "compatibleSdkVersion": "5.0.5(17)",
            "runtimeOS": "HarmonyOS"
        }));
    let err = EvaluatedProjectModel::resolve(
        &raw,
        add_delta,
        EvaluatedProjectOptions {
            mode: BuildMode::Debug,
            target: OutputTarget::Hap,
            product_name: None,
            module_name: None,
            evaluation_mode: HvigorEvaluationMode::Dynamic,
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, ConfigError::ValidationError { ref message, .. } if message.contains("CAN_NOT_ADD_OR_DELETE_PRODUCTS")),
        "unexpected error: {err:?}"
    );

    // Changing runtimeOS -> CAN_NOT_CHANGE_NAME_OR_RUNTIME_PRODUCTS
    let mut os_delta = HvigorEvaluationDelta::fast_path(&raw);
    os_delta.project_build_profile["app"]["products"][0]["runtimeOS"] =
        serde_json::json!("OpenHarmony");
    let err = EvaluatedProjectModel::resolve(
        &raw,
        os_delta,
        EvaluatedProjectOptions {
            mode: BuildMode::Debug,
            target: OutputTarget::Hap,
            product_name: None,
            module_name: None,
            evaluation_mode: HvigorEvaluationMode::Dynamic,
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, ConfigError::ValidationError { ref message, .. } if message.contains("CAN_NOT_CHANGE_NAME_OR_RUNTIME_PRODUCTS")),
        "unexpected error: {err:?}"
    );

    // Invalid bundleName via appOpt override -> ValidationError
    let mut bad_bundle = HvigorEvaluationDelta::fast_path(&raw);
    bad_bundle.project_overrides.app_opt = Some(RawAppOptOverride {
        bundle_name: Some("invalid-bundle".to_string()),
        ..Default::default()
    });
    let err = EvaluatedProjectModel::resolve(
        &raw,
        bad_bundle,
        EvaluatedProjectOptions {
            mode: BuildMode::Debug,
            target: OutputTarget::Hap,
            product_name: None,
            module_name: None,
            evaluation_mode: HvigorEvaluationMode::Dynamic,
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, ConfigError::ValidationError { ref message, .. } if message.contains("app.bundleName")),
        "unexpected error: {err:?}"
    );
}

#[test]
fn build_option_inventory_from_evaluated_model_merges_module_override_with_zero_disk_reads() {
    let temp = tempfile::tempdir().expect("tempdir");
    create_minimal_project(temp.path());
    let raw = RawProjectSnapshot::load(temp.path()).expect("load raw");

    let mut delta = HvigorEvaluationDelta::fast_path(&raw);
    delta.modules[0].build_option_override = Some(serde_json::json!({
        "arkOptions": {
            "buildProfileFields": {
                "OVERRIDE_ME": "from-hvigorfile-override",
                "CUSTOM_PRECEDENCE": "from-hvigorfile-override"
            }
        }
    }));

    let evaluated = EvaluatedProjectModel::resolve(
        &raw,
        delta,
        EvaluatedProjectOptions {
            mode: BuildMode::Debug,
            target: OutputTarget::Hap,
            product_name: Some("default"),
            module_name: None,
            evaluation_mode: HvigorEvaluationMode::Dynamic,
        },
    )
    .expect("resolve evaluated model");

    // Delete build-profile.json5 files on disk to prove zero disk re-reads!
    std::fs::remove_file(temp.path().join("build-profile.json5")).expect("remove root bp");
    std::fs::remove_file(temp.path().join("entry/build-profile.json5")).expect("remove entry bp");

    let mut custom = ArkdownCustomConfig::default();
    custom.build_profile_fields.insert(
        "CUSTOM_PRECEDENCE".to_string(),
        serde_json::json!("from-arkdown-toml"),
    );

    let inventory =
        BuildOptionProfileInventory::from_evaluated_model(&evaluated, &custom).expect("inventory");
    let resolver =
        EffectiveModuleBuildOptionResolver::new(&inventory, "entry", "default", "debug", "default");

    for value in [
        resolver.resolve_value().expect("resolve_value"),
        resolver
            .resolve_display_value()
            .expect("resolve_display_value"),
    ] {
        let fields = value
            .pointer("/arkOptions/buildProfileFields")
            .and_then(serde_json::Value::as_object)
            .expect("buildProfileFields");
        assert_eq!(fields["FROM_MODULE"], "module");
        assert_eq!(fields["SHARED"], "from-target");
        assert_eq!(fields["OVERRIDE_ME"], "from-hvigorfile-override");
        assert_eq!(fields["CUSTOM_PRECEDENCE"], "from-arkdown-toml");
    }

    // Sanity check unused imports kept tidy
    let _ = (
        BTreeMap::<String, String>::new(),
        BTreeSet::<PathBuf>::new(),
    );
}

#[test]
fn classifier_enforces_role_specific_system_tasks_and_api_aware_package_selector() {
    let temp = tempfile::tempdir().expect("tempdir");
    create_minimal_project(temp.path());

    // Root hvigorfile using module task `hapTasks` must NOT take FastPath
    write_file(
        &temp.path().join("hvigorfile.ts"),
        "import { hapTasks } from '@ohos/hvigor-ohos-plugin';\nexport default { system: hapTasks, plugins: [] };\n",
    );
    let raw_bad_root = RawProjectSnapshot::load(temp.path()).expect("load bad root");
    assert_eq!(
        HvigorScriptClassifier::classify(&raw_bad_root),
        HvigorEvaluationMode::Dynamic
    );

    // Fix root to appTasks, remove module.json5, and give module `harTasks` -> Dynamic
    write_file(
        &temp.path().join("hvigorfile.ts"),
        "import { appTasks } from '@ohos/hvigor-ohos-plugin';\nexport default { system: appTasks, plugins: [] };\n",
    );
    std::fs::remove_file(temp.path().join("entry/src/main/module.json5")).expect("rm module.json5");
    write_file(
        &temp.path().join("entry/hvigorfile.ts"),
        "import { harTasks } from '@ohos/hvigor-ohos-plugin';\nexport default { system: harTasks, plugins: [] };\n",
    );
    let raw_har_no_mod = RawProjectSnapshot::load(temp.path()).expect("load har no mod");
    assert_eq!(
        HvigorScriptClassifier::classify(&raw_har_no_mod),
        HvigorEvaluationMode::Dynamic
    );

    // Module without module.json5 using `hapTasks` is allowed on FastPath
    write_file(
        &temp.path().join("entry/hvigorfile.ts"),
        "import { hapTasks } from '@ohos/hvigor-ohos-plugin';\nexport default { system: hapTasks, plugins: [] };\n",
    );
    let raw_hap_no_mod = RawProjectSnapshot::load(temp.path()).expect("load hap no mod");
    assert_eq!(
        HvigorScriptClassifier::classify(&raw_hap_no_mod),
        HvigorEvaluationMode::FastPath
    );

    // API < 9 project prefers package.json over oh-package.json5 when present
    let api8_temp = tempfile::tempdir().expect("api8 tempdir");
    create_minimal_project(api8_temp.path());
    write_file(
        &api8_temp.path().join("build-profile.json5"),
        r#"{
            app: {
                compileSdkVersion: 8,
                products: [{ name: "default", compatibleSdkVersion: "8", runtimeOS: "OpenHarmony" }],
                buildModeSet: [{ name: "debug" }],
            },
            modules: [{ name: "entry", srcPath: "./entry" }],
        }"#,
    );
    write_file(
        &api8_temp.path().join("package.json"),
        r#"{"name":"api8-root","version":"1.0.0"}"#,
    );
    write_file(
        &api8_temp.path().join("oh-package.json5"),
        r#"{"name":"should-not-pick"}"#,
    );
    write_file(
        &api8_temp.path().join("entry/package.json"),
        r#"{"name":"api8-entry","version":"1.0.0"}"#,
    );
    let api8_raw = RawProjectSnapshot::load(api8_temp.path()).expect("load api8");
    assert_eq!(
        api8_raw
            .root_package_path
            .as_deref()
            .and_then(Path::file_name),
        Some(std::ffi::OsStr::new("package.json"))
    );
    assert_eq!(
        api8_raw.modules[0]
            .package_path
            .as_deref()
            .and_then(Path::file_name),
        Some(std::ffi::OsStr::new("package.json"))
    );
}

#[test]
fn compile_plugin_collector_discovers_module_only_targets_and_skips_inapplicable_product_targets() {
    let temp = tempfile::tempdir().expect("tempdir");
    let sdk = create_minimal_project(temp.path());
    write_file(
        &temp.path().join("entry/phone-plugin.ts"),
        "export default { name: 'phone-plugin' };\n",
    );
    write_file(
        &temp.path().join("entry/other-prod-plugin.ts"),
        "export default { name: 'other-prod-plugin' };\n",
    );
    write_file(
        &temp.path().join("build-profile.json5"),
        r#"{
            app: {
                products: [
                    { name: "default", compatibleSdkVersion: "5.0.5(17)", targetSdkVersion: "5.0.5(17)", runtimeOS: "HarmonyOS" },
                    { name: "pro", compatibleSdkVersion: "5.0.5(17)", targetSdkVersion: "5.0.5(17)", runtimeOS: "HarmonyOS" },
                ],
                buildModeSet: [{ name: "debug" }],
            },
            modules: [{
                name: "entry",
                srcPath: "./entry",
                targets: [
                    { name: "default", applyToProducts: ["default"] },
                    { name: "proOnly", applyToProducts: ["pro"] },
                ],
            }],
        }"#,
    );
    write_file(
        &temp.path().join("entry/build-profile.json5"),
        r#"{
            apiType: "stageMode",
            targets: [
                { name: "default" },
                {
                    name: "phone",
                    config: {
                        buildOption: {
                            arkOptions: { compilePluginFile: "./phone-plugin.ts" },
                        },
                    },
                },
                {
                    name: "proOnly",
                    config: {
                        buildOption: {
                            arkOptions: { compilePluginFile: "./other-prod-plugin.ts" },
                        },
                    },
                },
            ],
        }"#,
    );

    let raw = RawProjectSnapshot::load(temp.path()).expect("load raw");
    let delta = HvigorEvaluationDelta::fast_path(&raw);
    let model = EvaluatedProjectModel::resolve(
        &raw,
        delta,
        EvaluatedProjectOptions {
            mode: BuildMode::Debug,
            target: OutputTarget::Hap,
            product_name: Some("default"),
            module_name: None,
            evaluation_mode: HvigorEvaluationMode::FastPath,
        },
    )
    .expect("resolve model");

    assert!(model.config.sdk_config.ets_loader_path.starts_with(&sdk));
    assert_eq!(
        model.compile_plugins.len(),
        1,
        "{:?}",
        model.compile_plugins
    );
    assert_eq!(
        model.compile_plugins[0].target_name.as_deref(),
        Some("phone")
    );
    assert!(model.compile_plugins[0]
        .file
        .ends_with("entry/phone-plugin.ts"));
    assert!(
        model.script_files.contains(&model.compile_plugins[0].file),
        "discovered compile plugin must be added to script_files"
    );
    assert!(
        model
            .script_fingerprints
            .contains_key(&model.compile_plugins[0].file),
        "discovered compile plugin must have pre-computed SHA-256 fingerprint"
    );
}
