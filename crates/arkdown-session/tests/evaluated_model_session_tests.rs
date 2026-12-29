use std::path::Path;
use std::sync::Arc;

use arkdown_config::build_profile::EffectiveModuleBuildOptionResolver;
use arkdown_config::{
    EvaluatedModuleProfile, EvaluatedProjectModel, EvaluatedProjectOptions, HvigorEvaluationDelta,
    HvigorEvaluationMode, RawModuleSnapshot, RawProjectSnapshot,
};
use arkdown_core::{BuildMode, OutputTarget};
use arkdown_session::BuildSessionBuilder;

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(path, content).expect("write file");
}

fn setup_session_project(root: &Path) -> std::path::PathBuf {
    let sdk_raw = root.join("fake-sdk");
    std::fs::create_dir_all(sdk_raw.join("ets/api")).expect("sdk ets/api");
    std::fs::create_dir_all(sdk_raw.join("ets/build-tools/ets-loader/declarations"))
        .expect("sdk ets-loader");
    std::fs::create_dir_all(sdk_raw.join("toolchains")).expect("sdk toolchains");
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
                products: [{
                    name: "default",
                    compatibleSdkVersion: "5.0.5(17)",
                    targetSdkVersion: "5.0.5(17)",
                    runtimeOS: "HarmonyOS",
                }],
                buildModeSet: [{ name: "debug" }, { name: "release" }],
            },
            modules: [{
                name: "entry",
                srcPath: "./entry",
                targets: [{ name: "default", applyToProducts: ["default"] }],
            }],
        }"#,
    );
    write_file(
        &root.join("AppScope/app.json5"),
        r#"{
            app: {
                bundleName: "com.example.diskapp",
                vendor: "diskVendor",
                versionCode: 1,
                versionName: "0.0.1",
            },
        }"#,
    );
    write_file(
        &root.join("oh-package.json5"),
        r#"{ modelVersion: "5.0.5", dependencies: {} }"#,
    );
    write_file(
        &root.join("entry/oh-package.json5"),
        r#"{ name: "entry", version: "1.0.0", dependencies: {} }"#,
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
        &root.join("entry/src/main/ets/Index.ets"),
        "export const hello: string = 'world';\n",
    );
    write_file(
        &root.join("entry/build-profile.json5"),
        r#"{ apiType: "stageMode", buildOption: {} }"#,
    );
    sdk
}

#[test]
fn build_session_consumes_evaluated_model_with_zero_disk_rereads_and_tracks_watch_scripts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let sdk = setup_session_project(temp.path());
    let helper = temp.path().join("hvigor/helper.ts");
    let hvigorconfig = temp.path().join("hvigorconfig.js");
    write_file(&helper, "export const v = 1;\n");
    write_file(&hvigorconfig, "// config\n");

    let raw = RawProjectSnapshot::load(temp.path()).expect("raw load");
    // Because hvigorconfig.js is present, module loading is deferred until dynamic evaluation.
    assert!(raw.modules.is_empty());
    let entry_snap = RawModuleSnapshot::load_dynamic(
        temp.path(),
        "entry".to_string(),
        "./entry".to_string(),
        Some(&raw.project_build_profile),
        Some("default"),
    )
    .expect("load_dynamic entry");
    let mut delta = HvigorEvaluationDelta::fast_path(&raw);
    delta.modules.push(EvaluatedModuleProfile {
        name: entry_snap.name,
        declared_src_path: entry_snap.declared_src_path,
        root: entry_snap.root,
        build_profile: entry_snap.build_profile,
        build_profile_path: entry_snap.build_profile_path,
        module_json: entry_snap.module_json,
        module_json_path: entry_snap.module_json_path,
        ohos_test_module_json: entry_snap.ohos_test_module_json,
        syscap: entry_snap.syscap,
        package_json: entry_snap.package_json,
        package_path: entry_snap.package_path,
        build_option_override: None,
    });
    delta.app_json["app"]["bundleName"] = serde_json::json!("com.example.memoryapp");
    delta.app_json["app"]["versionCode"] = serde_json::json!(42);
    delta.app_json["app"]["versionName"] = serde_json::json!("2.5.0");
    delta.modules[0].module_json = Some(serde_json::json!({
        "module": {
            "name": "entry",
            "type": "entry",
            "description": "$string:dynamic_desc",
            "deviceTypes": ["phone", "tablet"]
        }
    }));
    delta.modules[0].package_json = Some(serde_json::json!({
        "name": "entry",
        "version": "9.8.7",
        "dependencies": { "dynamic-pkg": "1.2.3" }
    }));
    delta.modules[0].build_option_override = Some(serde_json::json!({
        "arkOptions": {
            "buildProfileFields": {
                "DYNAMIC_API": "https://api.example.com"
            }
        }
    }));
    delta
        .script_files
        .insert(arkdown_path::lexical_normalize(&helper));
    delta
        .script_files
        .insert(arkdown_path::lexical_normalize(&hvigorconfig));
    delta
        .env_reads
        .insert("SIGN_ENV_KEY".to_string(), Some("v1".to_string()));

    let model = Arc::new(
        EvaluatedProjectModel::resolve(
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
        .expect("resolve model"),
    );

    assert!(
        model.config.sdk_config.ets_loader_path.starts_with(&sdk),
        "SDK must resolve hermetically from .hvigor/cache: {:?}",
        model.config.sdk_config.ets_loader_path
    );
    assert!(
        model
            .script_fingerprints
            .contains_key(&arkdown_path::lexical_normalize(&helper)),
        "helper fingerprint must be pre-computed before BuildSessionBuilder"
    );

    // Corrupt/delete disk manifests AND tracked scripts AFTER EvaluatedProjectModel::resolve
    // so ANY second disk read inside BuildSessionBuilder (including script fingerprinting)
    // would fail or produce stale values!
    let canon_helper = arkdown_path::AbsPath::canonicalize(&helper)
        .unwrap()
        .into_path_buf();
    let canon_cfg = arkdown_path::AbsPath::canonicalize(&hvigorconfig)
        .unwrap()
        .into_path_buf();
    std::fs::remove_file(temp.path().join("build-profile.json5")).expect("rm root bp");
    std::fs::remove_file(temp.path().join("AppScope/app.json5")).expect("rm app.json5");
    std::fs::remove_file(temp.path().join("entry/build-profile.json5")).expect("rm entry bp");
    std::fs::remove_file(temp.path().join("entry/src/main/module.json5")).expect("rm module.json5");
    std::fs::remove_file(temp.path().join("entry/oh-package.json5")).expect("rm entry pkg");
    std::fs::remove_file(temp.path().join("oh-package.json5")).expect("rm root pkg");
    std::fs::remove_file(&helper).expect("rm helper.ts");
    std::fs::remove_file(&hvigorconfig).expect("rm hvigorconfig.js");

    let session = BuildSessionBuilder::new(Arc::new(model.config.clone()))
        .with_evaluated_project_model(Arc::clone(&model))
        .build()
        .expect("zero-reread BuildSession");

    assert_eq!(session.project.bundle_name, "com.example.memoryapp");
    assert_eq!(session.project.version_code, 42);
    assert_eq!(session.project.version_name, "2.5.0");
    assert_eq!(
        session
            .project
            .app_json_value
            .as_deref()
            .and_then(|v| v.pointer("/app/versionName"))
            .and_then(serde_json::Value::as_str),
        Some("2.5.0")
    );
    assert_eq!(session.project.multi_projects, Some(false));

    let entry = session.project.modules.get("entry").expect("entry module");
    assert_eq!(
        entry
            .package_json_value
            .as_deref()
            .and_then(|v| v.get("version"))
            .and_then(serde_json::Value::as_str),
        Some("9.8.7")
    );
    assert_eq!(
        entry
            .module_json
            .as_ref()
            .expect("module_json")
            .module
            .device_types,
        vec!["phone", "tablet"]
    );
    let pkg = entry.package.as_ref().expect("entry package");
    assert_eq!(pkg.version, "9.8.7");
    assert_eq!(
        pkg.package_json
            .dependencies
            .get("dynamic-pkg")
            .map(String::as_str),
        Some("1.2.3")
    );

    let effective_opts = EffectiveModuleBuildOptionResolver::new(
        session.build_options.as_ref(),
        "entry",
        "default",
        "debug",
        "default",
    )
    .resolve_value()
    .expect("effective build options");
    assert_eq!(
        effective_opts
            .pointer("/arkOptions/buildProfileFields/DYNAMIC_API")
            .and_then(serde_json::Value::as_str),
        Some("https://api.example.com")
    );

    // WatchPlanInput includes hvigorconfig.js and transitive helper.ts
    let watch = &session.watch_inputs[0];
    assert!(
        watch
            .config_files
            .iter()
            .any(|p| p == &canon_helper || p == &helper),
        "helper.ts must be in watch config_files: {:?}",
        watch.config_files
    );
    assert!(
        watch
            .config_files
            .iter()
            .any(|p| p == &canon_cfg || p == &hvigorconfig),
        "hvigorconfig.js must be in watch config_files: {:?}",
        watch.config_files
    );
}

#[test]
fn config_fingerprint_tracks_env_reads_and_script_files_deterministically() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_session_project(temp.path());
    let helper = temp.path().join("hvigor/helper.ts");
    write_file(&helper, "export const token = 'v1';\n");

    let build_fp = |env_val: Option<&str>| {
        let raw = RawProjectSnapshot::load(temp.path()).expect("raw");
        let mut delta = HvigorEvaluationDelta::fast_path(&raw);
        delta
            .script_files
            .insert(arkdown_path::lexical_normalize(&helper));
        delta
            .env_reads
            .insert("TEST_SIGN_KEY".to_string(), env_val.map(str::to_string));
        let model = Arc::new(
            EvaluatedProjectModel::resolve(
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
            .expect("resolve"),
        );
        BuildSessionBuilder::new(Arc::new(model.config.clone()))
            .with_evaluated_project_model(model)
            .build()
            .expect("session")
            .fingerprints
            .config
            .clone()
    };

    let fp1 = build_fp(Some("secret-1"));
    let fp1_repeat = build_fp(Some("secret-1"));
    assert_eq!(
        fp1, fp1_repeat,
        "identical inputs must yield identical hash"
    );

    let fp_env_changed = build_fp(Some("secret-2"));
    assert_ne!(
        fp1, fp_env_changed,
        "changed env_reads value must invalidate config hash"
    );

    let fp_env_unset = build_fp(None);
    assert_ne!(
        fp1, fp_env_unset,
        "unset env_reads value must differ from set value"
    );

    write_file(&helper, "export const token = 'v2';\n");
    let fp_helper_changed = build_fp(Some("secret-1"));
    assert_ne!(
        fp1, fp_helper_changed,
        "edited helper script must invalidate config hash"
    );
}
