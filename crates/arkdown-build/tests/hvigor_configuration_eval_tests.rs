use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use arkdown::plugins::factory::PackagePlugin;
use arkdown_build::check::{CheckApplication, CheckRequest};
use arkdown_build::configuration_evaluator::{
    ConfigurationEvaluationRequest, HvigorRuntimePropertyApplier, ProjectConfigurationEvaluator,
};
use arkdown_build::pre_build::PreBuildValidator;
use arkdown_build::request::{
    BuildAction, BuildRequest, CompilePluginHost, EvaluatedCompilePlugin, SigningPolicy,
};
use arkdown_build::signing::BuildSigningPlan;
use arkdown_build::BuildService;
use arkdown_config::build_profile::EffectiveModuleBuildOptionResolver;
use arkdown_config::HvigorEvaluationMode;
use arkdown_core::{ArktsLanguageVersion, BuildMode, HarArtifactType, OutputTarget};
use arkdown_pack::{HarPackInput, HarPackageParameterInput, HarVariantInput, Packager};
use arkdown_profile::{ProfileDependencyContext, ProfileProcessor};
use arkdown_session::BuildSessionBuilder;
use arkdown_watcher::invalidation::{AffectedStage, InvalidationReason};
use arkdown_watcher::{
    WatchChangeKind, WatchEvent, WatchEventKind, WatchFingerprintTracker, WatchInvalidationBatch,
    WatchPathNormalizer,
};
use rustc_hash::FxHashSet;

const ENCRYPTED_SECRET_STORE_PASS: &str =
    "0000001f020202020202020202020202ff4771a423b05adb5746c34c6306065412c5e5feb2296f6dfb743e3e15096f";
const ENCRYPTED_FALLBACK_KEY_PASS: &str =
    "0000001f020202020202020202020202ea437eba24a56ac47351df4c630606a05e75b2cae16084366d3ef05d086535";
const ENCRYPTED_BASE_KEY_PASS: &str =
    "0000001f020202020202020202020202ee4361b30da170ff5947d56b6d0711867811a60b049450495b658ce7c69128";
const ENCRYPTED_BASE_STORE_PASS: &str =
    "00000021020202020202020202020202ee4361b315b066dd5d64c76f71021a42bc8b0cfcb734fd5e17d1130c03dfc7a670";
const ENCRYPTED_SA_KEY_PASS: &str =
    "0000001d020202020202020202020202ff4359b33f9468dc4b43c96e66c0c58e3e6fdf0d8bf08010888f51efd0";
const ENCRYPTED_SA_STORE_PASS: &str =
    "0000001f020202020202020202020202ff4341a229b66cff5947d56b6d071158285b2e835d42e18af3f5a7f77e9ff4";

fn write_deveco_signing_material_dir(signing_dir: &Path) {
    const COMPONENT: [u8; 16] = [
        49, 243, 9, 115, 214, 175, 91, 184, 211, 190, 177, 88, 101, 131, 192, 119,
    ];
    const PASSWORD_MATERIAL: [u8; 16] = *b"arkdown-sign-key";
    const SALT: [u8; 16] = *b"arkdown-test-slt";
    const ENCRYPTED_WORK_KEY: [u8; 48] = [
        0x00, 0x00, 0x00, 0x20, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0xf9, 0xea, 0xbf, 0x75, 0xcb, 0x61, 0x98, 0xf9, 0xdf, 0x74, 0x97, 0x99, 0x95, 0x74,
        0x0c, 0x4f, 0xb3, 0xd2, 0xe0, 0x14, 0x4f, 0x66, 0xee, 0x25, 0x0d, 0x44, 0xc1, 0xcb, 0x5e,
        0x27, 0x50, 0xc1,
    ];

    let material = signing_dir.join("material");
    for sub in ["fd/0", "fd/1", "fd/2", "ac", "ce"] {
        std::fs::create_dir_all(material.join(sub)).expect("create DevEco material dir");
    }
    let mut fd0 = [0_u8; 16];
    for i in 0..fd0.len() {
        fd0[i] = PASSWORD_MATERIAL[i] ^ COMPONENT[i];
    }
    std::fs::write(material.join("fd/0/value"), fd0).expect("write fd/0");
    std::fs::write(material.join("fd/1/value"), [0_u8; 16]).expect("write fd/1");
    std::fs::write(material.join("fd/2/value"), [0_u8; 16]).expect("write fd/2");
    std::fs::write(material.join("ac/value"), SALT).expect("write ac");
    std::fs::write(material.join("ce/value"), ENCRYPTED_WORK_KEY).expect("write ce");
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(path, content).expect("write file");
}

fn setup_base_project(root: &Path) -> PathBuf {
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
                signingConfigs: [],
                products: [
                    {
                        name: "default",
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
        "export const ok: number = 1;\n",
    );
    write_file(
        &root.join("entry/build-profile.json5"),
        r#"{ apiType: "stageMode", buildOption: {} }"#,
    );
    sdk
}

fn eval_request(root: &Path, node_executable: PathBuf) -> ConfigurationEvaluationRequest {
    ConfigurationEvaluationRequest {
        project_root: root.to_path_buf(),
        action: BuildAction::Assemble,
        mode: BuildMode::Debug,
        target: OutputTarget::Hap,
        target_name: "hap".to_string(),
        product: Some("default".to_string()),
        module: None,
        requested_module_filter: None,
        requested_build_target_name: None,
        node_executable,
        hvigor_user_home: None,
        hvigor_cache_dir: Some(root.join(".hvigor")),
        extra_params: BTreeMap::new(),
        debug_line: false,
        daemon: false,
        analyze: "normal".to_string(),
    }
}

fn resolved_node() -> PathBuf {
    BuildRequest::default().resolved_node_executable()
}

// ---------------------------------------------------------------------------
// 1. OXC AST Fast-Path skips Node.js completely
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fast_path_skips_node_executable_for_pure_default_hvigorfiles() {
    let temp = tempfile::tempdir().expect("tempdir");
    let sdk = setup_base_project(temp.path());
    write_file(
        &temp.path().join("hvigorfile.ts"),
        r#"
        import { appTasks } from '@ohos/hvigor-ohos-plugin';
        export default {
            system: appTasks,
            plugins: []
        }
        "#,
    );
    write_file(
        &temp.path().join("entry/hvigorfile.ts"),
        r#"
        import { hapTasks } from '@ohos/hvigor-ohos-plugin';
        export default {
            system: hapTasks,
            plugins: []
        }
        "#,
    );

    let req = eval_request(temp.path(), PathBuf::from("/nonexistent/arkdown-no-node"));
    let model = ProjectConfigurationEvaluator::new(req)
        .evaluate()
        .await
        .expect("fast-path must succeed without Node");

    assert_eq!(model.evaluation_mode, HvigorEvaluationMode::FastPath);
    assert!(
        model.config.sdk_config.ets_loader_path.starts_with(&sdk),
        "SDK must resolve hermetically from .hvigor/cache: {:?}",
        model.config.sdk_config.ets_loader_path
    );
    assert_eq!(model.config.product.bundle_name, "com.example.baseapp");
    assert_eq!(model.config.modules.len(), 1);
}

// ---------------------------------------------------------------------------
// 2. Dynamic signing injection (afterNodeEvaluate + overrides) & untouched disk
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dynamic_signing_injection_via_after_node_evaluate_and_local_ts_helper() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());

    // Create DevEco-compatible signing material so SignBackendRunner::validate_config
    // (called by BuildSigningPlan::resolve under SigningPolicy::Require) validates paths
    // AND decrypts passwords via DevEcoPasswordResolver.
    let sign_dir = temp.path().join("signing");
    write_deveco_signing_material_dir(&sign_dir);
    write_file(&sign_dir.join("debug.cer"), "cert-bytes");
    write_file(&sign_dir.join("debug.p7b"), "profile-bytes");
    write_file(&sign_dir.join("debug.p12"), "keystore-bytes");
    write_file(
        &sign_dir.join("secret.json"),
        &serde_json::json!({
            "keyAlias": "dynamicKey",
            "storePassword": ENCRYPTED_SECRET_STORE_PASS,
        })
        .to_string(),
    );

    write_file(
        &temp.path().join("hvigor/signing-helper.ts"),
        &format!(
            r#"
        import fs from 'node:fs';
        import path from 'node:path';

        export interface DynamicSigningMaterial {{
            certpath: string;
            keyAlias: string;
            keyPassword: string;
            profile: string;
            signAlg: string;
            storeFile: string;
            storePassword: string;
        }}

        export function loadSigningMaterial(projectDir: string): DynamicSigningMaterial {{
            const secret = JSON.parse(fs.readFileSync(path.join(projectDir, 'signing/secret.json'), 'utf8'));
            return {{
                certpath: './signing/debug.cer',
                keyAlias: secret.keyAlias,
                keyPassword: process.env.ARKDOWN_TEST_SIGN_KEY_PASS || '{ENCRYPTED_FALLBACK_KEY_PASS}',
                profile: './signing/debug.p7b',
                signAlg: 'SHA256withECDSA',
                storeFile: './signing/debug.p12',
                storePassword: secret.storePassword,
            }};
        }}
        "#
        ),
    );

    write_file(
        &temp.path().join("hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { appTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
        import { loadSigningMaterial } from './hvigor/signing-helper';

        const rootNode = getNode(__filename);
        rootNode.afterNodeEvaluate((node) => {
            console.log('noisy stdout inside afterNodeEvaluate must not break IPC');
            const appContext = node.getContext(OhosPluginId.OHOS_APP_PLUGIN);
            const bp = appContext.getBuildProfileOpt();
            bp.app.signingConfigs = [{
                name: 'dynamicSign',
                type: 'HarmonyOS',
                material: loadSigningMaterial(node.getNodePath()),
            }];
            bp.app.products[0].signingConfig = 'dynamicSign';
            appContext.setBuildProfileOpt(bp);
        });

        export default { system: appTasks, plugins: [] };
        "#,
    );

    let disk_bp_before =
        std::fs::read_to_string(temp.path().join("build-profile.json5")).expect("read bp");
    let disk_app_before =
        std::fs::read_to_string(temp.path().join("AppScope/app.json5")).expect("read app");

    let model = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
        .evaluate()
        .await
        .expect("dynamic signing evaluation");

    assert_eq!(model.evaluation_mode, HvigorEvaluationMode::Dynamic);
    let sc = model
        .config
        .product
        .signing_config
        .as_ref()
        .expect("injected signing config");
    assert_eq!(sc.name.as_deref(), Some("dynamicSign"));
    assert_eq!(sc.key_alias, "dynamicKey");
    assert_eq!(sc.store_password, ENCRYPTED_SECRET_STORE_PASS);
    assert!(sc.cert_path.is_absolute());
    assert!(sc.cert_path.ends_with("signing/debug.cer"));
    assert!(sc.profile_path.ends_with("signing/debug.p7b"));
    assert!(sc.store_file.ends_with("signing/debug.p12"));

    // Both SigningPolicy::Require (--sign) and SigningPolicy::Auto resolve cleanly!
    let mut build_req = BuildRequest {
        target: "hap".to_string(),
        mode: "debug".to_string(),
        signing_policy: SigningPolicy::Require,
        ..Default::default()
    };
    let require_plan =
        BuildSigningPlan::resolve(&build_req, &model.config).expect("Require signing plan");
    assert!(require_plan.should_sign_packages());

    build_req.signing_policy = SigningPolicy::Auto;
    let auto_plan =
        BuildSigningPlan::resolve(&build_req, &model.config).expect("Auto signing plan");
    assert!(auto_plan.should_sign_packages());

    // Tracks both local TS helper and external secret.json + env read
    assert!(
        model
            .script_files
            .iter()
            .any(|p| p.ends_with("hvigor/signing-helper.ts")),
        "script_files missing signing-helper.ts: {:?}",
        model.script_files
    );
    assert!(
        model
            .script_files
            .iter()
            .any(|p| p.ends_with("signing/secret.json")),
        "script_files missing signing/secret.json: {:?}",
        model.script_files
    );
    assert!(
        model.env_reads.contains_key("ARKDOWN_TEST_SIGN_KEY_PASS"),
        "env_reads missing ARKDOWN_TEST_SIGN_KEY_PASS: {:?}",
        model.env_reads
    );

    // Disk build-profile.json5 and AppScope/app.json5 remain untouched!
    assert_eq!(
        std::fs::read_to_string(temp.path().join("build-profile.json5")).unwrap(),
        disk_bp_before
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("AppScope/app.json5")).unwrap(),
        disk_app_before
    );
}

#[tokio::test]
async fn dynamic_overrides_signing_config_partial_merge_standalone_and_app_opt() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());
    write_deveco_signing_material_dir(&temp.path().join("signing"));
    write_file(&temp.path().join("signing/base.cer"), "c");
    write_file(&temp.path().join("signing/base.p7b"), "p");
    write_file(&temp.path().join("signing/base.p12"), "k");
    write_file(&temp.path().join("signing/override.cer"), "oc");

    // Case A: Partial material merge over base app.signingConfigs + appOpt override
    write_file(
        &temp.path().join("build-profile.json5"),
        &format!(
            r#"{{
            app: {{
                signingConfigs: [{{
                    name: "baseCfg",
                    type: "HarmonyOS",
                    material: {{
                        certpath: "./signing/base.cer",
                        keyAlias: "baseAlias",
                        keyPassword: "{ENCRYPTED_BASE_KEY_PASS}",
                        profile: "./signing/base.p7b",
                        signAlg: "SHA256withECDSA",
                        storeFile: "./signing/base.p12",
                        storePassword: "{ENCRYPTED_BASE_STORE_PASS}",
                    }},
                }}],
                products: [{{
                    name: "default",
                    signingConfig: "ns.baseCfg",
                    compatibleSdkVersion: "5.0.5(17)",
                    targetSdkVersion: "5.0.5(17)",
                    runtimeOS: "HarmonyOS",
                }}],
                buildModeSet: [{{ name: "debug" }}, {{ name: "release" }}],
            }},
            modules: [{{ name: "entry", srcPath: "./entry" }}],
        }}"#
        ),
    );
    write_file(
        &temp.path().join("hvigorfile.ts"),
        r#"
        import { appTasks } from '@ohos/hvigor-ohos-plugin';
        export default {
            system: appTasks,
            config: {
                ohos: {
                    overrides: {
                        signingConfig: {
                            material: {
                                certpath: './signing/override.cer',
                            },
                        },
                        appOpt: {
                            bundleName: 'com.example.overridden',
                            vendor: 'ovVendor',
                            versionCode: 777,
                            versionName: '7.7.7',
                        },
                    },
                },
            },
            plugins: [],
        };
        "#,
    );

    let model = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
        .evaluate()
        .await
        .expect("partial overrides evaluation");
    let sc = model
        .config
        .product
        .signing_config
        .as_ref()
        .expect("merged signingConfig");
    assert_eq!(sc.name.as_deref(), Some("baseCfg"));
    assert!(sc.cert_path.ends_with("signing/override.cer"));
    assert_eq!(sc.key_alias, "baseAlias");
    assert!(sc.profile_path.ends_with("signing/base.p7b"));
    assert_eq!(model.config.product.bundle_name, "com.example.overridden");
    assert_eq!(
        model.config.product.app_options.vendor.as_deref(),
        Some("ovVendor")
    );
    assert_eq!(model.config.product.version_code, Some(777));
    let merged_require_plan = BuildSigningPlan::resolve(
        &BuildRequest {
            target: "hap".to_string(),
            mode: "debug".to_string(),
            signing_policy: SigningPolicy::Require,
            ..Default::default()
        },
        &model.config,
    )
    .expect("Require plan with partially merged signingConfig override");
    assert!(merged_require_plan.should_sign_packages());

    // Case B: Standalone signingConfig override when product.signingConfig is absent
    write_file(
        &temp.path().join("build-profile.json5"),
        r#"{
            app: {
                signingConfigs: [],
                products: [{
                    name: "default",
                    compatibleSdkVersion: "5.0.5(17)",
                    targetSdkVersion: "5.0.5(17)",
                    runtimeOS: "HarmonyOS",
                }],
                buildModeSet: [{ name: "debug" }],
            },
            modules: [{ name: "entry", srcPath: "./entry" }],
        }"#,
    );
    write_file(
        &temp.path().join("hvigorfile.ts"),
        &format!(
            r#"
        import {{ appTasks }} from '@ohos/hvigor-ohos-plugin';
        export default {{
            system: appTasks,
            config: {{
                ohos: {{
                    overrides: {{
                        signingConfig: {{
                            name: 'standalone',
                            material: {{
                                certpath: './signing/base.cer',
                                keyAlias: 'saAlias',
                                keyPassword: '{ENCRYPTED_SA_KEY_PASS}',
                                profile: './signing/base.p7b',
                                signAlg: 'SHA256withECDSA',
                                storeFile: './signing/base.p12',
                                storePassword: '{ENCRYPTED_SA_STORE_PASS}',
                            }},
                        }},
                    }},
                }},
            }},
            plugins: [],
        }};
        "#
        ),
    );
    let sa_model = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
        .evaluate()
        .await
        .expect("standalone signingConfig override");
    let sa_sc = sa_model
        .config
        .product
        .signing_config
        .as_ref()
        .expect("standalone signingConfig");
    assert_eq!(sa_sc.name.as_deref(), Some("standalone"));
    assert_eq!(sa_sc.key_alias, "saAlias");
    let require_plan = BuildSigningPlan::resolve(
        &BuildRequest {
            target: "hap".to_string(),
            mode: "debug".to_string(),
            signing_policy: SigningPolicy::Require,
            ..Default::default()
        },
        &sa_model.config,
    )
    .expect("Require plan with standalone override");
    assert!(require_plan.should_sign_packages());
}

// ---------------------------------------------------------------------------
// 3. Full multi-module lifecycle order + async hooks + custom context + pluginId isolation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_lifecycle_order_async_hooks_console_noise_and_plugin_context_isolation() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());

    // Add a second HAR submodule `lib`
    write_file(
        &temp.path().join("build-profile.json5"),
        r#"{
            app: {
                signingConfigs: [],
                products: [{
                    name: "default",
                    compatibleSdkVersion: "5.0.5(17)",
                    targetSdkVersion: "5.0.5(17)",
                    runtimeOS: "HarmonyOS",
                }],
                buildModeSet: [{ name: "debug" }, { name: "release" }],
            },
            modules: [
                { name: "entry", srcPath: "./entry" },
                { name: "lib", srcPath: "./lib" },
            ],
        }"#,
    );
    write_file(
        &temp.path().join("lib/src/main/module.json5"),
        r#"{ module: { name: "lib", type: "har", deviceTypes: ["phone"] } }"#,
    );
    write_file(
        &temp.path().join("lib/oh-package.json5"),
        r#"{ name: "lib", version: "1.0.0", dependencies: {} }"#,
    );
    write_file(
        &temp.path().join("lib/build-profile.json5"),
        r#"{ apiType: "stageMode", buildOption: {} }"#,
    );

    let trace_file = temp.path().join("lifecycle-trace.json");

    write_file(
        &temp.path().join("hvigorconfig.ts"),
        r#"
        import fs from 'node:fs';
        import path from 'node:path';
        import { hvigor } from '@ohos/hvigor';
        import { OhosPluginId } from '@ohos/hvigor-ohos-plugin';

        const events: string[] = [];
        (globalThis as any).__trace = events;
        const tick = () => new Promise((r) => setTimeout(r, 2));

        console.log('noise in hvigorconfig');
        events.push('hvigorconfig');

        hvigor.configEvaluated(async () => {
            await tick();
            events.push('configEvaluated');
        });

        hvigor.nodesInitialized(async () => {
            await tick();
            events.push('nodesInitialized');
        });

        hvigor.beforeNodeEvaluate(async (node) => {
            await tick();
            const label = node === hvigor.getRootNode() ? 'root' : node.getNodeName();
            events.push(`${label}:beforeNodeEvaluate:global`);
        });

        hvigor.afterNodeEvaluate(async (node) => {
            await tick();
            const label = node === hvigor.getRootNode() ? 'root' : node.getNodeName();
            events.push(`${label}:afterNodeEvaluate:global`);
        });

        hvigor.nodesEvaluated(async (h) => {
            await tick();
            events.push('nodesEvaluated');
            const root = h.getRootNode();
            const customCtx = root.getContext('custom.trace.plugin');
            const checks: Record<string, boolean> = {
                customCtxMatched: customCtx?.marker === 'hello-custom-ctx',
            };
            root.subNodes((sub) => {
                if (sub.getNodeName() === 'entry') {
                    checks.entryHasHapCtx = sub.getContext(OhosPluginId.OHOS_HAP_PLUGIN) !== undefined;
                    checks.entryNoHarCtx = sub.getContext(OhosPluginId.OHOS_HAR_PLUGIN) === undefined;
                }
                if (sub.getNodeName() === 'lib') {
                    checks.libHasHarCtx = sub.getContext(OhosPluginId.OHOS_HAR_PLUGIN) !== undefined;
                    checks.libNoHapCtx = sub.getContext(OhosPluginId.OHOS_HAP_PLUGIN) === undefined;
                }
            });
            fs.writeFileSync(
                path.join(root.getNodePath(), 'lifecycle-trace.json'),
                JSON.stringify({ events, checks }),
                'utf8',
            );
        });
        "#,
    );

    write_file(
        &temp.path().join("hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { appTasks } from '@ohos/hvigor-ohos-plugin';

        const events: string[] = (globalThis as any).__trace;
        const rootNode = getNode(__filename);
        rootNode.afterNodeEvaluate(async () => {
            console.log('noise in root afterNodeEvaluate');
            events.push('root:afterNodeEvaluate:node');
        });

        export default {
            system: appTasks,
            plugins: [{
                pluginId: 'custom.trace.plugin',
                context() {
                    return { marker: 'hello-custom-ctx' };
                },
                async apply() {
                    events.push('root:plugin.apply');
                },
            }],
        };
        "#,
    );

    write_file(
        &temp.path().join("entry/hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { hapTasks } from '@ohos/hvigor-ohos-plugin';

        const events: string[] = (globalThis as any).__trace;
        getNode(__filename).afterNodeEvaluate(async () => {
            events.push('entry:afterNodeEvaluate:node');
        });

        export default {
            system: hapTasks,
            plugins: [{
                pluginId: 'entry.custom',
                async apply() {
                    events.push('entry:plugin.apply');
                },
            }],
        };
        "#,
    );

    write_file(
        &temp.path().join("lib/hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { harTasks } from '@ohos/hvigor-ohos-plugin';

        const events: string[] = (globalThis as any).__trace;
        getNode(__filename).afterNodeEvaluate(async () => {
            events.push('lib:afterNodeEvaluate:node');
        });

        export default {
            system: harTasks,
            plugins: [{
                pluginId: 'lib.custom',
                async apply() {
                    events.push('lib:plugin.apply');
                },
            }],
        };
        "#,
    );

    ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
        .evaluate()
        .await
        .expect("full lifecycle evaluation");

    let trace: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&trace_file).expect("read trace"))
            .expect("parse trace");

    let expected_events = serde_json::json!([
        "hvigorconfig",
        "configEvaluated",
        "nodesInitialized",
        "root:beforeNodeEvaluate:global",
        "root:plugin.apply",
        "root:afterNodeEvaluate:global",
        "root:afterNodeEvaluate:node",
        "entry:beforeNodeEvaluate:global",
        "entry:plugin.apply",
        "entry:afterNodeEvaluate:global",
        "entry:afterNodeEvaluate:node",
        "lib:beforeNodeEvaluate:global",
        "lib:plugin.apply",
        "lib:afterNodeEvaluate:global",
        "lib:afterNodeEvaluate:node",
        "nodesEvaluated",
    ]);
    assert_eq!(trace["events"], expected_events);
    assert_eq!(trace["checks"]["customCtxMatched"], true);
    assert_eq!(trace["checks"]["entryHasHapCtx"], true);
    assert_eq!(trace["checks"]["entryNoHarCtx"], true);
    assert_eq!(trace["checks"]["libHasHarCtx"], true);
    assert_eq!(trace["checks"]["libNoHapCtx"], true);
}

// ---------------------------------------------------------------------------
// 4. Zero-re-read BuildSession + CheckApplication + includeNode/excludeNodeByName
// ---------------------------------------------------------------------------

#[tokio::test]
async fn in_memory_mutations_and_dynamic_include_exclude_propagate_to_session_and_check() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());

    // Add an excluded module and an unlisted dynamically included module (with its own TS hvigorfile!)
    write_file(
        &temp.path().join("build-profile.json5"),
        r#"{
            app: {
                signingConfigs: [],
                products: [{
                    name: "default",
                    compatibleSdkVersion: "5.0.5(17)",
                    targetSdkVersion: "5.0.5(17)",
                    runtimeOS: "HarmonyOS",
                }],
                buildModeSet: [{ name: "debug" }],
            },
            modules: [
                { name: "entry", srcPath: "./entry" },
                { name: "obsolete", srcPath: "./obsolete" },
            ],
        }"#,
    );
    write_file(
        &temp.path().join("obsolete/src/main/module.json5"),
        r#"{ module: { name: "obsolete", type: "har", deviceTypes: ["phone"] } }"#,
    );
    write_file(
        &temp.path().join("dynmod/src/main/module.json5"),
        r#"{ module: { name: "dynmod", type: "har", deviceTypes: ["phone"] } }"#,
    );
    write_file(
        &temp.path().join("dynmod/oh-package.json5"),
        r#"{ name: "dynmod", version: "1.0.0", dependencies: {} }"#,
    );
    write_file(
        &temp.path().join("dynmod/build-profile.json5"),
        r#"{ apiType: "stageMode", buildOption: {} }"#,
    );
    write_file(
        &temp.path().join("dynmod/hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { harTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
        const tag: string = 'included-ts-hook';
        getNode(__filename).afterNodeEvaluate((node) => {
            const ctx = node.getContext(OhosPluginId.OHOS_HAR_PLUGIN);
            ctx.setVersion('3.2.1');
            ctx.setDependenciesOpt({ [tag]: '1.0.0' });
        });
        export default {
            system: harTasks,
            config: {
                ohos: {
                    overrides: {
                        buildOption: {
                            arkOptions: {
                                buildProfileFields: { DYN_MOD_FLAG: true },
                            },
                        },
                    },
                },
            },
            plugins: [],
        };
        "#,
    );

    write_file(
        &temp.path().join("hvigorconfig.ts"),
        r#"
        import { hvigor } from '@ohos/hvigor';
        hvigor.configEvaluated((cfg) => {
            cfg.excludeNodeByName('obsolete');
            cfg.includeNode('dynmod', './dynmod', {
                targets: [{ name: 'default', applyToProducts: ['default'] }],
            });
        });
        "#,
    );

    write_file(
        &temp.path().join("hvigorfile.ts"),
        r#"
        import { getNode, hvigor } from '@ohos/hvigor';
        import { appTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';

        getNode(__filename).afterNodeEvaluate((node) => {
            const appCtx = node.getContext(OhosPluginId.OHOS_APP_PLUGIN);
            const bp = appCtx.getBuildProfileOpt();
            bp.app.products[0].arkTSVersion = '1.2';
            bp.app.products[0].buildOption = {
                arkOptions: {
                    buildProfileFields: {
                        DYNAMIC_API: 'https://api.example.com',
                    },
                },
            };
            appCtx.setBuildProfileOpt(bp);
            const appJson = appCtx.getAppJsonOpt();
            appJson.app.versionName = '4.5.6';
            appCtx.setAppJsonOpt(appJson);
            hvigor.getParameter().setProperty('ohos.pack.compressLevel', 'ultimate');
            hvigor.getParameter().setProperty('enableSignTask', false);
        });

        export default { system: appTasks, plugins: [] };
        "#,
    );

    write_file(
        &temp.path().join("entry/hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';

        getNode(__filename).afterNodeEvaluate((node) => {
            const ctx = node.getContext(OhosPluginId.OHOS_HAP_PLUGIN);
            const mj = ctx.getModuleJsonOpt();
            mj.module.deviceTypes = ['phone', 'tablet'];
            ctx.setModuleJsonOpt(mj);
        });

        export default {
            system: hapTasks,
            config: {
                ohos: {
                    overrides: {
                        buildOption: {
                            arkOptions: {
                                buildProfileFields: {
                                    ENTRY_OVERRIDE: 'yes',
                                },
                            },
                        },
                    },
                },
            },
            plugins: [],
        };
        "#,
    );

    let evaluated = Arc::new(
        ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
            .evaluate()
            .await
            .expect("evaluate dynamic project"),
    );

    // Check properties applier: enableSignTask=false keeps SigningPolicy::Auto
    // (NOT Skip) while BuildSigningPlan skips HAP Auto signing!
    let mut build_req = BuildRequest {
        target: "hap".to_string(),
        mode: "debug".to_string(),
        signing_policy: SigningPolicy::Auto,
        ..Default::default()
    };
    HvigorRuntimePropertyApplier::apply(&mut build_req, &evaluated.explicit_properties);
    assert_eq!(build_req.pack_compress_level, Some(9));
    assert_eq!(build_req.signing_policy, SigningPolicy::Auto);
    assert_eq!(build_req.hvigor_properties.enable_sign_task, Some(false));
    let mut cfg_with_signing = evaluated.config.clone();
    cfg_with_signing.product.signing_config = Some(arkdown_core::SigningConfig {
        name: Some("default".to_string()),
        cert_path: temp.path().join("dummy.cer"),
        key_alias: "k".to_string(),
        key_password: ENCRYPTED_BASE_KEY_PASS.to_string(),
        profile_path: temp.path().join("dummy.p7b"),
        sign_alg: "SHA256withECDSA".to_string(),
        store_file: temp.path().join("dummy.p12"),
        store_password: ENCRYPTED_BASE_STORE_PASS.to_string(),
    });
    let auto_plan =
        BuildSigningPlan::resolve(&build_req, &cfg_with_signing).expect("Auto signing plan");
    assert_eq!(auto_plan.policy(), SigningPolicy::Auto);
    assert!(
        !auto_plan.should_sign_packages(),
        "enableSignTask=false must disable HAP Auto signing"
    );

    // Check product mutations & includeNode/excludeNodeByName
    assert_eq!(
        evaluated.config.product.arkts_version,
        ArktsLanguageVersion::V1_2
    );
    let mod_names: Vec<&str> = evaluated
        .config
        .modules
        .iter()
        .map(|m| m.name.as_str())
        .collect();
    assert_eq!(mod_names, vec!["entry", "dynmod"]);

    // Verify zero disk re-read into BuildSession
    let session = BuildSessionBuilder::new(Arc::new(evaluated.config.clone()))
        .with_evaluated_project_model(Arc::clone(&evaluated))
        .build()
        .expect("session from evaluated model");

    assert_eq!(session.project.version_name, "4.5.6");
    let entry_snap = session.project.modules.get("entry").expect("entry");
    assert_eq!(
        entry_snap.module_json.as_ref().unwrap().module.device_types,
        vec!["phone", "tablet"]
    );
    let dyn_snap = session.project.modules.get("dynmod").expect("dynmod");
    assert_eq!(dyn_snap.package.as_ref().unwrap().version, "3.2.1");
    assert_eq!(
        dyn_snap
            .package
            .as_ref()
            .unwrap()
            .package_json
            .dependencies
            .get("included-ts-hook")
            .map(String::as_str),
        Some("1.0.0")
    );

    let entry_opts = EffectiveModuleBuildOptionResolver::new(
        session.build_options.as_ref(),
        "entry",
        "default",
        "debug",
        "default",
    )
    .resolve_value()
    .expect("entry build options");
    assert_eq!(
        entry_opts.pointer("/arkOptions/buildProfileFields/DYNAMIC_API"),
        Some(&serde_json::json!("https://api.example.com"))
    );
    assert_eq!(
        entry_opts.pointer("/arkOptions/buildProfileFields/ENTRY_OVERRIDE"),
        Some(&serde_json::json!("yes"))
    );

    let dyn_opts = EffectiveModuleBuildOptionResolver::new(
        session.build_options.as_ref(),
        "dynmod",
        "default",
        "debug",
        "default",
    )
    .resolve_value()
    .expect("dynmod build options");
    assert_eq!(
        dyn_opts.pointer("/arkOptions/buildProfileFields/DYN_MOD_FLAG"),
        Some(&serde_json::json!(true))
    );

    // Also verify CheckApplication::execute runs evaluate_blocking safely inside Tokio
    // and honors hvigorConfig.excludeNodeByName('obsolete') (requesting excluded module fails!)
    let check_err = CheckApplication::new(CheckRequest {
        project: Some(temp.path().to_path_buf()),
        target: "har".to_string(),
        module: Some("obsolete".to_string()),
        mode: "debug".to_string(),
        node_executable: Some(resolved_node()),
        ..Default::default()
    })
    .execute()
    .expect_err("excluded module must be unknown to CheckApplication");
    assert!(
        check_err.to_string().contains("obsolete"),
        "expected unknown module error for excluded module, got: {check_err}"
    );
}

// ---------------------------------------------------------------------------
// 5. Invariant & unsupported-API diagnostic rejections (zero silent stubs)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rejects_invariant_violations_and_unsupported_apis_with_typed_codes() {
    let cases: [(&str, &str, &str); 11] = [
        (
            "add_product",
            "hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { appTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                const ctx = node.getContext(OhosPluginId.OHOS_APP_PLUGIN);
                const bp = ctx.getBuildProfileOpt();
                bp.app.products.push({ name: 'added', runtimeOS: 'HarmonyOS' });
                ctx.setBuildProfileOpt(bp);
            });
            export default { system: appTasks, plugins: [] };
            "#,
        ),
        (
            "change_runtime_os",
            "hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { appTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                const ctx = node.getContext(OhosPluginId.OHOS_APP_PLUGIN);
                const bp = ctx.getBuildProfileOpt();
                bp.app.products[0].runtimeOS = 'OpenHarmony';
                ctx.setBuildProfileOpt(bp);
            });
            export default { system: appTasks, plugins: [] };
            "#,
        ),
        (
            "post_compile_task",
            "hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).registerTask({
                name: 'afterAssemble',
                postDependencies: ['assembleHap'],
                run() {}
            });
            export default { system: appTasks, plugins: [] };
            "#,
        ),
        (
            "builtin_task_mutation",
            "entry/hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { hapTasks } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                node.getTaskByName('default@CompileArkTS').setEnable(false);
            });
            export default { system: hapTasks, plugins: [] };
            "#,
        ),
        (
            "build_finished",
            "hvigorconfig.ts",
            r#"
            import { hvigor } from '@ohos/hvigor';
            hvigor.buildFinished(() => {});
            "#,
        ),
        (
            "task_graph_resolved",
            "hvigorconfig.ts",
            r#"
            import { hvigor } from '@ohos/hvigor';
            hvigor.taskGraphResolved(() => {});
            "#,
        ),
        (
            "transform_abc",
            "entry/hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                node.getContext(OhosPluginId.OHOS_HAP_PLUGIN).transformAbc(() => {});
            });
            export default { system: hapTasks, plugins: [] };
            "#,
        ),
        (
            "fa_mode_modify",
            "hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { legacyAppTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                const ctx = node.getContext(OhosPluginId.OHOS_APP_PLUGIN);
                ctx.setAppJsonOpt({ app: { bundleName: 'com.example.fa' } });
            });
            export default { system: legacyAppTasks, plugins: [] };
            "#,
        ),
        (
            "empty_compile_plugin_path",
            "entry/hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                node.getContext(OhosPluginId.OHOS_HAP_PLUGIN).loadCompilePlugin('');
            });
            export default { system: hapTasks, plugins: [] };
            "#,
        ),
        (
            "missing_compile_plugin_path",
            "entry/hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                node.getContext(OhosPluginId.OHOS_HAP_PLUGIN).loadCompilePlugin('./does-not-exist.ts');
            });
            export default { system: hapTasks, plugins: [] };
            "#,
        ),
        (
            "non_ts_compile_plugin",
            "entry/hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                node.getContext(OhosPluginId.OHOS_HAP_PLUGIN).loadCompilePlugin('./plugin.js');
            });
            export default { system: hapTasks, plugins: [] };
            "#,
        ),
    ];

    let expected_codes = [
        "CAN_NOT_ADD_OR_DELETE_PRODUCTS",
        "CAN_NOT_CHANGE_NAME_OR_RUNTIME_PRODUCTS",
        "ARKDOWN_HVIGOR_POST_COMPILE_TASK_UNSUPPORTED",
        "ARKDOWN_HVIGOR_BUILTIN_TASK_MUTATION_UNSUPPORTED",
        "ARKDOWN_HVIGOR_TASK_LIFECYCLE_UNSUPPORTED",
        "ARKDOWN_HVIGOR_TASK_LIFECYCLE_UNSUPPORTED",
        "ARKDOWN_HVIGOR_TRANSFORM_ABC_UNSUPPORTED",
        "FA_MODE_NOT_SUPPORT_MODIFY_FILE",
        "EMPTY_COMPILE_PLUGIN_PATH",
        "PLUGIN_PATH_NOT_FOUND",
        "PLUGIN_FILE_MUST_END_WITH_TS",
    ];

    for ((name, file, content), expected_code) in cases.iter().zip(expected_codes.iter()) {
        let temp = tempfile::tempdir().expect("tempdir");
        setup_base_project(temp.path());
        if *name == "non_ts_compile_plugin" {
            write_file(
                &temp.path().join("entry/plugin.js"),
                "module.exports = {};\n",
            );
        }
        write_file(&temp.path().join(file), content);

        let err = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
            .evaluate()
            .await
            .expect_err(&format!("case '{name}' must fail with {expected_code}"));
        let msg = format!("{err:#}");
        assert!(
            msg.contains(expected_code),
            "case '{name}': expected code '{expected_code}', got: {msg}"
        );
    }
}

// ---------------------------------------------------------------------------
// 6. loadCompilePlugin end-to-end & ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct RecordingCompilePluginHost {
    recorded: Arc<Mutex<Vec<EvaluatedCompilePlugin>>>,
}

impl CompilePluginHost for RecordingCompilePluginHost {
    fn load_compile_plugins<'a>(
        &'a self,
        plugins: &'a [EvaluatedCompilePlugin],
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Vec<PackagePlugin>>> + Send + 'a>> {
        let recorded = Arc::clone(&self.recorded);
        let owned = plugins.to_vec();
        Box::pin(async move {
            recorded.lock().unwrap().extend(owned);
            // Stop cleanly after proving the host handoff succeeded with exact descriptors
            anyhow::bail!("RECORDING_HOST_HANDOFF_VERIFIED")
        })
    }
}

#[tokio::test]
async fn load_compile_plugin_requires_host_and_hands_off_discovered_plugins() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());
    let plugin_file = temp.path().join("entry/compile-plugin.ts");
    write_file(
        &plugin_file,
        "export default { name: 'entry-plugin', transform(code: string) { return code } };\n",
    );
    write_file(
        &temp.path().join("entry/hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
        getNode(__filename).afterNodeEvaluate((node) => {
            node.getContext(OhosPluginId.OHOS_HAP_PLUGIN).loadCompilePlugin('./compile-plugin.ts');
        });
        export default { system: hapTasks, plugins: [] };
        "#,
    );

    // 1. Without compile_plugin_host -> explicit ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED
    let err = BuildService::new(BuildRequest {
        project: Some(temp.path().to_path_buf()),
        target: "hap".to_string(),
        mode: "debug".to_string(),
        node_executable: Some(resolved_node()),
        compile_plugin_host: None,
        ..Default::default()
    })
    .execute()
    .await
    .expect_err("must reject when no compile_plugin_host is attached");
    assert!(
        format!("{err:#}").contains("ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED"),
        "expected ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED, got: {err:#}"
    );

    // 2. With compile_plugin_host -> receives exact resolved EvaluatedCompilePlugin descriptor
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let host = Arc::new(RecordingCompilePluginHost {
        recorded: Arc::clone(&recorded),
    });
    let err = BuildService::new(BuildRequest {
        project: Some(temp.path().to_path_buf()),
        target: "hap".to_string(),
        mode: "debug".to_string(),
        node_executable: Some(resolved_node()),
        compile_plugin_host: Some(host),
        ..Default::default()
    })
    .execute()
    .await
    .expect_err("recording host stops after verifying handoff");
    assert!(
        format!("{err:#}").contains("RECORDING_HOST_HANDOFF_VERIFIED"),
        "unexpected error: {err:#}"
    );

    let items = recorded.lock().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].module_name, "entry");
    assert!(items[0].file.ends_with("entry/compile-plugin.ts"));
    assert!(items[0].module_root.ends_with("entry"));
    assert_eq!(items[0].target_name, None);
}

// ---------------------------------------------------------------------------
// 7. End-to-end fingerprint sensitivity to read env vars & helper edits,
//    insensitivity to unread env vars
// ---------------------------------------------------------------------------

#[tokio::test]
async fn end_to_end_fingerprint_tracks_read_env_vars_and_imported_helpers_only() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());

    let helper_path = temp.path().join("hvigor/helper.ts");
    write_file(&helper_path, "export const HELPER_TAG = 'rev-1';\n");
    write_file(
        &temp.path().join("hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { appTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
        import { HELPER_TAG } from './hvigor/helper';

        getNode(__filename).afterNodeEvaluate((node) => {
            const ctx = node.getContext(OhosPluginId.OHOS_APP_PLUGIN);
            const bp = ctx.getBuildProfileOpt();
            const readKey = process.env.ARKDOWN_FP_READ_VAR || 'default-val';
            bp.app.products[0].buildOption = {
                arkOptions: {
                    buildProfileFields: {
                        HELPER_TAG,
                        READ_KEY: readKey,
                    },
                },
            };
            ctx.setBuildProfileOpt(bp);
        });

        export default { system: appTasks, plugins: [] };
        "#,
    );

    let eval_fp = || async {
        let model = Arc::new(
            ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
                .evaluate()
                .await
                .expect("evaluate"),
        );
        let session = BuildSessionBuilder::new(Arc::new(model.config.clone()))
            .with_evaluated_project_model(model)
            .build()
            .expect("build session");
        session.fingerprints.config.clone()
    };

    std::env::set_var("ARKDOWN_FP_READ_VAR", "val-A");
    std::env::set_var("ARKDOWN_FP_UNREAD_VAR", "ignore-1");
    let fp_base = eval_fp().await;

    // Changing an UNREAD env var must NOT alter the config fingerprint!
    std::env::set_var("ARKDOWN_FP_UNREAD_VAR", "ignore-2");
    let fp_unread_changed = eval_fp().await;
    assert_eq!(
        fp_base, fp_unread_changed,
        "unread environment variable must not invalidate config fingerprint"
    );

    // Changing a READ env var MUST alter the config fingerprint!
    std::env::set_var("ARKDOWN_FP_READ_VAR", "val-B");
    let fp_read_changed = eval_fp().await;
    assert_ne!(
        fp_base, fp_read_changed,
        "read environment variable change must invalidate config fingerprint"
    );

    // Restoring READ env var reproduces exact fingerprint!
    std::env::set_var("ARKDOWN_FP_READ_VAR", "val-A");
    let fp_restored = eval_fp().await;
    assert_eq!(fp_base, fp_restored);

    // Editing transitively imported ./hvigor/helper.ts MUST alter the config fingerprint!
    write_file(&helper_path, "export const HELPER_TAG = 'rev-2';\n");
    let fp_helper_edited = eval_fp().await;
    assert_ne!(
        fp_base, fp_helper_edited,
        "transitive local TS helper edit must invalidate config fingerprint"
    );

    std::env::remove_var("ARKDOWN_FP_READ_VAR");
    std::env::remove_var("ARKDOWN_FP_UNREAD_VAR");
}

// ---------------------------------------------------------------------------
// 8. Deferred module bundling, single-isolate hvigorconfig.ts (runs once!),
//    broken excluded module skipped, and root-keyed replacement module
// ---------------------------------------------------------------------------

#[tokio::test]
async fn single_isolate_hvigorconfig_runs_once_skips_broken_excluded_and_replaces_module_root() {
    let temp = tempfile::tempdir().expect("tempdir");
    let sdk = setup_base_project(temp.path());

    // Project declares `entry` (to be replaced) and `broken_obsolete` (to be excluded).
    write_file(
        &temp.path().join("build-profile.json5"),
        r#"{
            app: {
                products: [{
                    name: "default",
                    compatibleSdkVersion: "5.0.5(17)",
                    targetSdkVersion: "5.0.5(17)",
                    runtimeOS: "HarmonyOS",
                }],
                buildModeSet: [{ name: "debug" }],
            },
            modules: [
                { name: "entry", srcPath: "./entry", targets: [{ name: "default", applyToProducts: ["default"] }] },
                { name: "broken_obsolete", srcPath: "./broken_obsolete" },
            ],
        }"#,
    );

    // Both `broken_obsolete/src/main/module.json5` and `broken_obsolete/hvigorfile.ts`
    // are intentionally invalid; because `hvigorconfig.ts` excludes `broken_obsolete`
    // before deferred module loading & bundling, neither manifest parsing nor Rolldown
    // bundling may fail startup!
    write_file(
        &temp.path().join("broken_obsolete/src/main/module.json5"),
        "{{{ malformed json5 that must never be parsed!",
    );
    write_file(
        &temp.path().join("broken_obsolete/hvigorfile.ts"),
        "import { nope } from './does-not-exist-anywhere'; export default {{{ broken syntax!\n",
    );

    // Replacement directory `./entry_v2` for excluded `entry`
    write_file(
        &temp.path().join("entry_v2/src/main/module.json5"),
        r#"{ module: { name: "entry", type: "entry", deviceTypes: ["phone", "2in1"] } }"#,
    );
    write_file(
        &temp.path().join("entry_v2/oh-package.json5"),
        r#"{ name: "entry-v2-pkg", version: "2.0.0", dependencies: {} }"#,
    );
    write_file(
        &temp.path().join("entry_v2/build-profile.json5"),
        r#"{ apiType: "stageMode", buildOption: {} }"#,
    );
    write_file(
        &temp.path().join("entry_v2/hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
        getNode(__filename).afterNodeEvaluate((node) => {
            const ctx = node.getContext(OhosPluginId.OHOS_HAP_PLUGIN);
            ctx.setVersion('2.9.9');
        });
        export default { system: hapTasks, plugins: [] };
        "#,
    );

    let counter_file = temp.path().join("hvigorconfig-runs.log");
    write_file(
        &temp.path().join("hvigorconfig.ts"),
        r#"
        import fs from 'node:fs';
        import path from 'node:path';
        import { hvigor } from '@ohos/hvigor';

        const counter = path.join(hvigor.getParameter().getWorkspaceDir(), 'hvigorconfig-runs.log');
        fs.appendFileSync(counter, 'run\n', 'utf8');
        // Partial stderr write without a trailing newline must NOT deadlock the resume sentinel!
        process.stderr.write('partial-without-newline');

        hvigor.configEvaluated((cfg) => {
            cfg.excludeNodeByName('broken_obsolete');
            cfg.excludeNodeByName('entry');
            cfg.includeNode('entry', './entry_v2');
        });
        "#,
    );

    let model = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
        .evaluate()
        .await
        .expect("single-isolate deferred evaluation must succeed");

    assert!(model.config.sdk_config.ets_loader_path.starts_with(&sdk));
    let counter_text = std::fs::read_to_string(&counter_file).expect("read counter");
    let runs: Vec<&str> = counter_text.lines().collect();
    assert_eq!(
        runs.len(),
        1,
        "hvigorconfig.ts must execute EXACTLY ONCE in a single V8 isolate, got: {runs:?}"
    );

    assert_eq!(model.modules.len(), 1);
    assert_eq!(model.modules[0].name, "entry");
    assert_eq!(model.modules[0].declared_src_path, "./entry_v2");
    assert!(model.modules[0].root.ends_with("entry_v2"));
    assert_eq!(
        model.modules[0]
            .package_json
            .as_ref()
            .and_then(|v| v.get("version"))
            .and_then(serde_json::Value::as_str),
        Some("2.9.9")
    );
    assert_eq!(
        model
            .project_build_profile
            .pointer("/modules/0/srcPath")
            .and_then(serde_json::Value::as_str),
        Some("./entry_v2"),
        "replaceTargets must update existing module's srcPath in projectBuildProfile"
    );
}

// ---------------------------------------------------------------------------
// 9. Non-zero process.exitCode, strict public ABI rejections, and deep-merged
//    target.getBuildOption()
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rejects_nonzero_exit_code_dependency_queries_and_internal_subpaths_and_deep_merges_build_options(
) {
    // A. Non-zero process.exitCode = 1 must fail evaluation even if response JSON was written
    {
        let temp = tempfile::tempdir().expect("tempdir");
        setup_base_project(temp.path());
        write_file(
            &temp.path().join("hvigorfile.ts"),
            r#"
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            process.exitCode = 1;
            export default { system: appTasks, plugins: [] };
            "#,
        );
        let err = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
            .evaluate()
            .await
            .expect_err("process.exitCode = 1 must be rejected");
        assert!(
            format!("{err:#}").contains("ARKDOWN_HVIGOR_CONFIG_EVAL_ERROR"),
            "unexpected error: {err:#}"
        );
    }

    // B. Strict public ABI rejections: dependency queries & internal subpaths
    let abi_cases = [
        (
            "project_dep_query",
            "hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { appTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                node.getContext(OhosPluginId.OHOS_APP_PLUGIN).getOhpmDependencyInfo();
            });
            export default { system: appTasks, plugins: [] };
            "#,
            "ARKDOWN_HVIGOR_DEPENDENCY_QUERY_UNSUPPORTED",
        ),
        (
            "module_dep_query",
            "entry/hvigorfile.ts",
            r#"
            import { getNode } from '@ohos/hvigor';
            import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                node.getContext(OhosPluginId.OHOS_HAP_PLUGIN).getAllDependencyInfo();
            });
            export default { system: hapTasks, plugins: [] };
            "#,
            "ARKDOWN_HVIGOR_DEPENDENCY_QUERY_UNSUPPORTED",
        ),
        (
            "hvigor_internal_subpath",
            "hvigorfile.ts",
            r#"
            import '@ohos/hvigor/src/base/internal/core';
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            export default { system: appTasks, plugins: [] };
            "#,
            "ARKDOWN_HVIGOR_INTERNAL_SUBPATH_UNSUPPORTED",
        ),
        (
            "ohos_plugin_internal_subpath",
            "hvigorfile.ts",
            r#"
            import '@ohos/hvigor-ohos-plugin/src/plugin/internal';
            import { appTasks } from '@ohos/hvigor-ohos-plugin';
            export default { system: appTasks, plugins: [] };
            "#,
            "ARKDOWN_HVIGOR_INTERNAL_SUBPATH_UNSUPPORTED",
        ),
    ];
    for (name, file, content, expected_code) in abi_cases {
        let temp = tempfile::tempdir().expect("tempdir");
        setup_base_project(temp.path());
        write_file(&temp.path().join(file), content);
        let err = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
            .evaluate()
            .await
            .expect_err(&format!("ABI case '{name}' must fail with {expected_code}"));
        assert!(
            format!("{err:#}").contains(expected_code),
            "case '{name}': expected {expected_code}, got {err:#}"
        );
    }

    // C. Deep-merged target.getBuildOption() (buildModeBinder + copyFrom + filters concat + overrides)
    {
        let temp = tempfile::tempdir().expect("tempdir");
        setup_base_project(temp.path());
        write_file(
            &temp.path().join("entry/build-profile.json5"),
            r#"{
                apiType: "stageMode",
                buildOption: {
                    arkOptions: { buildProfileFields: { BASE: "from-base", OVER: "from-base" } },
                    resOptions: { compression: { filters: [{ method: { type: "base" } }] } },
                },
                buildOptionSet: [
                    {
                        name: "sharedBase",
                        arkOptions: { buildProfileFields: { FROM_COPY: "yes", OVER: "from-copy" } },
                    },
                    {
                        name: "customDebug",
                        copyFrom: "sharedBase",
                        arkOptions: { buildProfileFields: { FROM_SET: "yes" } },
                    },
                ],
                buildModeBinder: [
                    {
                        buildModeName: "debug",
                        mappings: [{ targetName: "default", buildOptionName: "customDebug" }],
                    },
                ],
                targets: [
                    {
                        name: "default",
                        config: {
                            buildOption: {
                                resOptions: { compression: { filters: [{ method: { type: "target" } }] } },
                            },
                        },
                    },
                ],
            }"#,
        );
        let observed_file = temp.path().join("observed-build-opt.json");
        write_file(
            &temp.path().join("entry/hvigorfile.ts"),
            r#"
            import fs from 'node:fs';
            import path from 'node:path';
            import { getNode, hvigor } from '@ohos/hvigor';
            import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';

            getNode(__filename).afterNodeEvaluate((node) => {
                const ctx = node.getContext(OhosPluginId.OHOS_HAP_PLUGIN);
                ctx.targets((target) => {
                    const opt = target.getBuildOption();
                    fs.writeFileSync(
                        path.join(hvigor.getParameter().getWorkspaceDir(), 'observed-build-opt.json'),
                        JSON.stringify(opt),
                        'utf8',
                    );
                });
            });

            export default {
                system: hapTasks,
                config: {
                    ohos: {
                        overrides: {
                            buildOption: {
                                arkOptions: { buildProfileFields: { OVER: "from-override" } },
                            },
                        },
                    },
                },
                plugins: [],
            };
            "#,
        );

        ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
            .evaluate()
            .await
            .expect("deep-merge target.getBuildOption evaluation");
        let opt: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&observed_file).expect("read opt"))
                .expect("parse opt");
        assert_eq!(opt["debuggable"], serde_json::json!(true));
        assert_eq!(
            opt.pointer("/arkOptions/buildProfileFields/BASE"),
            Some(&serde_json::json!("from-base"))
        );
        assert_eq!(
            opt.pointer("/arkOptions/buildProfileFields/FROM_COPY"),
            Some(&serde_json::json!("yes"))
        );
        assert_eq!(
            opt.pointer("/arkOptions/buildProfileFields/FROM_SET"),
            Some(&serde_json::json!("yes"))
        );
        assert_eq!(
            opt.pointer("/arkOptions/buildProfileFields/OVER"),
            Some(&serde_json::json!("from-override"))
        );
        let filters = opt
            .pointer("/resOptions/compression/filters")
            .and_then(serde_json::Value::as_array)
            .expect("merged filters array");
        assert_eq!(
            filters.len(),
            2,
            "resOptions.compression.filters must concatenate: {filters:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 10. Downstream propagation to PreBuildValidator, ModuleJsonWriter & HAR Packager
// ---------------------------------------------------------------------------

#[tokio::test]
async fn evaluated_in_memory_manifests_propagate_to_prebuild_module_json_writer_and_har_packager() {
    let temp = tempfile::tempdir().expect("tempdir");
    let sdk = setup_base_project(temp.path());

    // Configure entry as a HAR module so we can verify PreBuildValidator, ModuleJsonWriter, AND HarPackager!
    write_file(
        &temp.path().join("entry/src/main/module.json5"),
        r#"{
            module: {
                name: "entry",
                type: "har",
                deviceTypes: ["phone"],
            },
        }"#,
    );
    write_file(
        &temp.path().join("entry/oh-package.json5"),
        r#"{ name: "disk-har-name", version: "0.1.0", main: "Index.ets", dependencies: {} }"#,
    );
    write_file(
        &temp.path().join("entry/Index.ets"),
        "export const value = 1;\n",
    );

    // Dynamically mutate app.json5 (versionCode/versionName), project multiProjects,
    // module.json5 (duplicate ability check), and HAR oh-package.json5 (version/deps)
    write_file(
        &temp.path().join("hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { appTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
        getNode(__filename).afterNodeEvaluate((node) => {
            const ctx = node.getContext(OhosPluginId.OHOS_APP_PLUGIN);
            const bp = ctx.getBuildProfileOpt();
            bp.app.multiProjects = true;
            ctx.setBuildProfileOpt(bp);

            const app = ctx.getAppJsonOpt();
            app.app.versionCode = 888;
            app.app.versionName = '8.8.8';
            ctx.setAppJsonOpt(app);
        });
        export default { system: appTasks, plugins: [] };
        "#,
    );
    write_file(
        &temp.path().join("entry/hvigorfile.ts"),
        r#"
        import { getNode } from '@ohos/hvigor';
        import { harTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
        getNode(__filename).afterNodeEvaluate((node) => {
            const ctx = node.getContext(OhosPluginId.OHOS_HAR_PLUGIN);
            const modJson = ctx.getModuleJsonOpt();
            modJson.module.deviceTypes = ['phone', 'tablet'];
            modJson.module.abilities = [
                { name: 'DupAbility', srcEntry: './ets/Index.ets' },
                { name: 'DupAbility', srcEntry: './ets/Index.ets' },
            ];
            ctx.setModuleJsonOpt(modJson);
            ctx.setVersion('7.6.5');
            ctx.setDependenciesOpt({ '@dynamic/dep': '^3.0.0' });
        });
        export default { system: harTasks, plugins: [] };
        "#,
    );

    let mut req = eval_request(temp.path(), resolved_node());
    req.target = OutputTarget::Har;
    req.target_name = "har".to_string();

    let evaluated = Arc::new(
        ProjectConfigurationEvaluator::new(req)
            .evaluate()
            .await
            .expect("evaluate har project"),
    );
    assert!(evaluated
        .config
        .sdk_config
        .ets_loader_path
        .starts_with(&sdk));

    let config = Arc::new(evaluated.config.clone());
    let session = Arc::new(
        BuildSessionBuilder::new(Arc::clone(&config))
            .with_evaluated_project_model(Arc::clone(&evaluated))
            .build()
            .expect("build session"),
    );
    let module_cfg = &config.modules[0];
    let module_ctx = session.module_context("entry").expect("entry module_ctx");

    // 1. PreBuildValidator must see the in-memory duplicated abilities injected via setModuleJsonOpt
    //    (even though disk module.json5 has NO abilities!).
    let prebuild_err = PreBuildValidator::new(
        config.as_ref(),
        session.as_ref(),
        module_cfg,
        &config.product.build_option,
    )
    .validate()
    .expect_err("PreBuildValidator must validate in-memory module_json_value");
    assert!(
        format!("{prebuild_err:#}").contains("ABILITY_NAME_DUPLICATED"),
        "expected ABILITY_NAME_DUPLICATED from in-memory setModuleJsonOpt, got: {prebuild_err:#}"
    );

    // 2. ModuleJsonWriter via ProfileProcessor must consume in-memory app_json_value + multi_projects
    //    (versionCode 888, versionName 8.8.8, multiProjects true — NOT stale disk 100 / 1.0.0!).
    let dep_ctx = ProfileDependencyContext::from_session_graph(
        config.as_ref(),
        module_cfg,
        Arc::clone(&module_ctx.deps),
        session.project.version_code,
    );
    let processor = ProfileProcessor::new(Arc::clone(&config))
        .with_app_json_value(session.project.app_json_value.clone())
        .with_multi_projects(session.project.multi_projects)
        .with_module_package_name(
            module_ctx
                .module
                .package
                .as_ref()
                .map(|p| p.name.clone())
                .filter(|n| !n.is_empty()),
        );
    let (manifest, _) = processor
        .process_module_with_dependency_context_and_target(
            module_cfg,
            module_ctx.module.module_json.as_ref().expect("module_json"),
            &dep_ctx,
            "default",
        )
        .expect("process_module");
    let module_json_out = processor
        .module_json_value_with_session_context(
            &manifest,
            None,
            &dep_ctx,
            module_ctx.module.module_json_value.as_deref(),
            &[],
        )
        .expect("module_json_value_with_session_context");
    assert_eq!(
        module_json_out.pointer("/app/versionCode"),
        Some(&serde_json::json!(888))
    );
    assert_eq!(
        module_json_out.pointer("/app/versionName"),
        Some(&serde_json::json!("8.8.8"))
    );
    assert_eq!(
        module_json_out.pointer("/app/multiProjects"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(
        module_json_out.pointer("/module/packageName"),
        Some(&serde_json::json!("disk-har-name"))
    );

    // 3. Packager (HAR) must consume in-memory oh_package_json_value (version 7.6.5 & @dynamic/dep)
    //    rather than stale disk oh-package.json5 (version 0.1.0, empty dependencies)!
    let staging_dir = temp.path().join("har-staging");
    let har_input = HarPackInput {
        module_name: "entry".to_string(),
        source_dir: module_cfg.src_path.join("src/main/ets"),
        resources_dir: module_cfg.src_path.join("src/main/resources"),
        resource_str_dir: None,
        oh_package_json: module_cfg.src_path.join("oh-package.json5"),
        oh_package_json_value: module_ctx.module.package_json_value.as_deref().cloned(),
        output_path: temp.path().join("entry.har"),
        declarations_dir: None,
        consumer_rules_path: None,
    };
    let har_variant = HarVariantInput {
        artifact_type: HarArtifactType::Original,
        module_root: module_cfg.src_path.clone(),
        compiled_output_dir: PathBuf::new(),
        processed_module_json: None,
        resource_table_path: None,
        native_libs: Vec::new(),
        native_header_dirs: Vec::new(),
        preload_system_so_json: None,
        source_maps_path: None,
        build_profile_path: None,
        declaration_entries: Vec::new(),
        package_parameters: HarPackageParameterInput::default(),
        worker_entries: Vec::new(),
        runtime_only: None,
        resource_directories: Vec::new(),
        bundled_dependency_rewrite: None,
        dependency_pkg_version: Default::default(),
        bundled_dependencies: false,
        bundled_resources: Vec::new(),
        bundled_resource_directories: Vec::new(),
        compiled_package_names: Vec::new(),
        extra_importees: Vec::new(),
        global_dependencies: Vec::new(),
        ignore_resource_patterns: Vec::new(),
        debug: true,
        target_name: "default".to_string(),
        package_cache_dir: None,
    };
    Packager::new(Arc::clone(&config))
        .process_har_artifacts(&har_input, &har_variant, &staging_dir)
        .expect("process_har_artifacts");
    let packaged_pkg: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(staging_dir.join("oh-package.json5")).expect("read staged pkg"),
    )
    .expect("parse staged pkg");
    assert_eq!(packaged_pkg["version"], serde_json::json!("7.6.5"));
    assert_eq!(
        packaged_pkg.pointer("/dependencies/@dynamic~1dep"),
        Some(&serde_json::json!("^3.0.0"))
    );
}

// ---------------------------------------------------------------------------
// 11. Watch invalidation classifies hvigorconfig.ts & hvigor/helper.ts as cold
//     global configuration invalidations (never dropped by compile-graph filter)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn watch_invalidation_classifies_hvigorconfig_and_helper_as_cold_global_config() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());

    let hvigorconfig_path = temp.path().join("hvigorconfig.ts");
    let helper_path = temp.path().join("hvigor/helper.ts");
    write_file(&helper_path, "export const FLAG = 1;\n");
    write_file(&hvigorconfig_path, "export {};\n");
    write_file(
        &temp.path().join("hvigorfile.ts"),
        r#"
        import { appTasks } from '@ohos/hvigor-ohos-plugin';
        import { FLAG } from './hvigor/helper';
        void FLAG;
        export default { system: appTasks, plugins: [] };
        "#,
    );

    let evaluated = Arc::new(
        ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
            .evaluate()
            .await
            .expect("evaluate"),
    );
    let session = BuildSessionBuilder::new(Arc::new(evaluated.config.clone()))
        .with_evaluated_project_model(Arc::clone(&evaluated))
        .build()
        .expect("session");

    let config_files: FxHashSet<PathBuf> = session
        .watch_inputs
        .iter()
        .flat_map(|plan| plan.config_files.iter())
        .map(|path| WatchPathNormalizer::normalize(path))
        .collect();

    let mut tracker = WatchFingerprintTracker::default();
    let events = vec![
        WatchEvent::new(hvigorconfig_path.clone(), WatchEventKind::Modified),
        WatchEvent::new(helper_path.clone(), WatchEventKind::Modified),
    ];
    let batch = WatchInvalidationBatch::from_watch_events_with_tracker_and_config_files(
        &events,
        &mut tracker,
        &config_files,
    );

    assert_eq!(batch.events.len(), 2);
    assert_eq!(batch.change_kind(), WatchChangeKind::Cold);
    for event in &batch.events {
        assert!(
            matches!(event.reason, InvalidationReason::ManifestChanged { .. }),
            "hvigorconfig.ts and helper.ts must NEVER be classified as SourceFileChanged: {:?}",
            event.reason
        );
        assert!(event.affected_stages.contains(&AffectedStage::All));
        assert!(event.affected_modules_set.is_global);
    }
}

// ---------------------------------------------------------------------------
// 12. Round-2 regressions: default buildOption without override, invalid
//     system export, post-nodesInitialized module mutation guard, explicit-only
//     runtime property application, and target-scoped compile plugin filtering
// ---------------------------------------------------------------------------

#[tokio::test]
async fn default_build_option_without_override_keeps_debuggable_and_preserves_caller_keep_dependency(
) {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());

    let observed_file = temp.path().join("no-override-build-opt.json");
    write_file(
        &temp.path().join("entry/hvigorfile.ts"),
        r#"
        import fs from 'node:fs';
        import path from 'node:path';
        import { getNode, hvigor } from '@ohos/hvigor';
        import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';

        getNode(__filename).afterNodeEvaluate((node) => {
            const ctx = node.getContext(OhosPluginId.OHOS_HAP_PLUGIN);
            ctx.targets((target) => {
                const opt = target.getBuildOption();
                fs.writeFileSync(
                    path.join(hvigor.getParameter().getWorkspaceDir(), 'no-override-build-opt.json'),
                    JSON.stringify({
                        debuggable: opt && opt.debuggable,
                        defaultKeepDep: hvigor.getParameter().getProperty('hvigor.keepDependency'),
                    }),
                    'utf8',
                );
            });
        });

        export default { system: hapTasks, plugins: [] };
        "#,
    );

    let evaluated = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
        .evaluate()
        .await
        .expect("evaluate module without buildOptionOverride");

    let observed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&observed_file).expect("read observed"))
            .expect("parse observed");
    assert_eq!(
        observed["debuggable"],
        serde_json::json!(true),
        "module without config.ohos.overrides.buildOption must NOT clobber target.getBuildOption() with null"
    );
    assert_eq!(
        observed["defaultKeepDep"],
        serde_json::json!(true),
        "hvigor.getParameter().getProperty('hvigor.keepDependency') still sees upstream default true"
    );

    // Caller explicitly setting keep_dependency: false on a project with no hvigor-config.json5
    // must NOT be overwritten by default_properties!
    let mut build_req = BuildRequest {
        target: "hap".to_string(),
        mode: "debug".to_string(),
        keep_dependency: false,
        ..Default::default()
    };
    HvigorRuntimePropertyApplier::apply(&mut build_req, &evaluated.explicit_properties);
    assert!(
        !build_req.keep_dependency,
        "caller BuildRequest.keep_dependency=false must not be overwritten by default properties"
    );
}

#[tokio::test]
async fn rejects_invalid_system_export_and_post_init_module_mutation() {
    // 1. Invalid `system: {}` in hvigorfile.ts must fail with NO_SYSTEM_PLUGINS_WERE_FOUND_IN_HVIGORFILE
    {
        let temp = tempfile::tempdir().expect("tempdir");
        setup_base_project(temp.path());
        write_file(
            &temp.path().join("hvigorfile.ts"),
            "export default { system: {}, plugins: [] };\n",
        );
        let err = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
            .evaluate()
            .await
            .expect_err("invalid system: {} must fail");
        assert!(
            format!("{err:#}").contains("NO_SYSTEM_PLUGINS_WERE_FOUND_IN_HVIGORFILE"),
            "expected NO_SYSTEM_PLUGINS_WERE_FOUND_IN_HVIGORFILE, got: {err:#}"
        );
    }

    // 2. Adding or mutating modules in appContext.setBuildProfileOpt after nodesInitialized
    //    must fail with ARKDOWN_HVIGOR_DYNAMIC_MODULE_MUTATION_UNSUPPORTED
    {
        let temp = tempfile::tempdir().expect("tempdir");
        setup_base_project(temp.path());
        write_file(
            &temp.path().join("hvigorfile.ts"),
            r#"
            import { getNode } from '@ohos/hvigor';
            import { appTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';
            getNode(__filename).afterNodeEvaluate((node) => {
                const ctx = node.getContext(OhosPluginId.OHOS_APP_PLUGIN);
                const bp = ctx.getBuildProfileOpt();
                bp.modules.push({ name: 'late_module', srcPath: './late_module' });
                ctx.setBuildProfileOpt(bp);
            });
            export default { system: appTasks, plugins: [] };
            "#,
        );
        let err = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
            .evaluate()
            .await
            .expect_err("post-nodesInitialized module addition must fail");
        assert!(
            format!("{err:#}").contains("ARKDOWN_HVIGOR_DYNAMIC_MODULE_MUTATION_UNSUPPORTED"),
            "expected ARKDOWN_HVIGOR_DYNAMIC_MODULE_MUTATION_UNSUPPORTED, got: {err:#}"
        );
    }
}

#[tokio::test]
async fn inactive_target_compile_plugin_file_is_not_loaded_during_scoped_build() {
    let temp = tempfile::tempdir().expect("tempdir");
    setup_base_project(temp.path());

    let phone_plugin = temp.path().join("entry/phone-only-plugin.ts");
    write_file(&phone_plugin, "export default { name: 'phone-plugin' };\n");
    write_file(
        &temp.path().join("build-profile.json5"),
        r#"{
            app: {
                products: [{
                    name: "default",
                    compatibleSdkVersion: "5.0.5(17)",
                    targetSdkVersion: "5.0.5(17)",
                    runtimeOS: "HarmonyOS",
                }],
                buildModeSet: [{ name: "debug" }],
            },
            modules: [{
                name: "entry",
                srcPath: "./entry",
                targets: [
                    { name: "default", applyToProducts: ["default"] },
                    { name: "phone", applyToProducts: ["default"] },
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
                            arkOptions: {
                                compilePluginFile: "./phone-only-plugin.ts",
                            },
                        },
                    },
                },
            ],
        }"#,
    );

    // 1. Evaluated model preserves target_name = Some("phone") on the compile plugin
    let evaluated = ProjectConfigurationEvaluator::new(eval_request(temp.path(), resolved_node()))
        .evaluate()
        .await
        .expect("evaluate project with target-scoped compilePluginFile");
    assert_eq!(evaluated.compile_plugins.len(), 1);
    assert_eq!(
        evaluated.compile_plugins[0].target_name.as_deref(),
        Some("phone")
    );

    // 2. Building target `phone` without compile_plugin_host MUST reject with ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED
    let phone_err = BuildService::new(BuildRequest {
        project: Some(temp.path().to_path_buf()),
        target: "hap".to_string(),
        mode: "debug".to_string(),
        module: Some("entry".to_string()),
        build_target_name: Some("phone".to_string()),
        node_executable: Some(resolved_node()),
        compile_plugin_host: None,
        ..Default::default()
    })
    .execute()
    .await
    .expect_err("building phone target without host must fail");
    assert!(
        format!("{phone_err:#}").contains("ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED"),
        "expected ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED for phone target, got: {phone_err:#}"
    );

    // 3. Building target `default` without compile_plugin_host must NOT fail with ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED
    let default_res = BuildService::new(BuildRequest {
        project: Some(temp.path().to_path_buf()),
        target: "hap".to_string(),
        mode: "debug".to_string(),
        module: Some("entry".to_string()),
        build_target_name: Some("default".to_string()),
        node_executable: Some(resolved_node()),
        compile_plugin_host: None,
        ..Default::default()
    })
    .execute()
    .await;
    if let Err(err) = default_res {
        assert!(
            !format!("{err:#}").contains("ARKDOWN_COMPILE_PLUGIN_HOST_REQUIRED"),
            "default target must not attempt to load phone-only compilePluginFile: {err:#}"
        );
    }
}

#[tokio::test]
async fn workspace_node_modules_typescript_plugins_env_writes_and_pre_compile_tasks_execute() {
    use sha2::{Digest, Sha256};

    let temp = tempfile::tempdir().expect("tempdir");
    let project_root = temp.path().join("app");
    std::fs::create_dir_all(&project_root).expect("create project root");
    let sdk = setup_base_project(&project_root);

    // Provide minimal fake TypeScript transpiler inside fake SDK ets-loader so
    // external `.ts` packages with ESM `export` syntax inside workspace/node_modules
    // work hermetically on any Node version without host SDK dependencies.
    write_file(
        &sdk.join("ets/build-tools/ets-loader/node_modules/typescript/index.js"),
        r#"
        'use strict';
        exports.ModuleKind = { CommonJS: 1 };
        exports.ScriptTarget = { ES2020: 7 };
        exports.transpileModule = function(source) {
            const transformed = source
                .replace(/export\s+\{\s*([A-Za-z0-9_]+)\s*\}\s+from\s+['"]([^'"]+)['"]\s*;?/g,
                    "Object.assign(exports, { $1: require('$2').$1 });")
                .replace(/export\s+function\s+([A-Za-z0-9_]+)/g,
                    "exports.$1 = function $1");
            return { outputText: transformed, diagnostics: [] };
        };
        "#,
    );

    let canonical_project = arkdown_path::canonicalize_or_owned(&project_root);
    let mut hasher = Sha256::new();
    hasher.update(canonical_project.to_string_lossy().as_bytes());
    let sha256_32 = format!("{:x}", hasher.finalize())[..32].to_string();

    let fake_hvigor_home = temp.path().join("fake-hvigor-home");
    let ws_node_modules = fake_hvigor_home
        .join("project_caches")
        .join(&sha256_32)
        .join("workspace")
        .join("node_modules");

    // 1. Package shipping only `.ts` files while `package.json` points `"main": "index.js"`,
    //    mutating `process.env` using `__dirname`.
    let env_pkg = ws_node_modules.join("@acme/native-env-plugin");
    write_file(
        &env_pkg.join("package.json"),
        r#"{"name":"@acme/native-env-plugin","version":"1.0.0","main":"index.js"}"#,
    );
    write_file(
        &env_pkg.join("tools/custom.cmake"),
        "# custom cmake helper\n",
    );
    write_file(
        &env_pkg.join("index.ts"),
        "export { setupNativeEnv } from './src/index';\n",
    );
    write_file(
        &env_pkg.join("src/index.ts"),
        r#"
        const path = require('path');
        export function setupNativeEnv() {
            process.env['ACME_CMAKE_HELPER'] = path.resolve(__dirname, '../tools/custom.cmake');
        }
        "#,
    );

    // 2. Host plugin package in workspace/node_modules registering a pre-compile task
    //    (`postDependencies: ['default@CompileArkTS']`), an unattached task, a disabled task,
    //    and calling `hapContext.loadCompilePlugin(...)`.
    let host_pkg = ws_node_modules.join("acme-host-plugin");
    write_file(
        &host_pkg.join("package.json"),
        r#"{"name":"acme-host-plugin","version":"1.0.0","main":"dist/index.js"}"#,
    );
    write_file(
        &host_pkg.join("src/compile/InjectPlugin.ts"),
        "export default { name: 'injectPlugin' };\n",
    );
    write_file(
        &host_pkg.join("dist/index.js"),
        r#"
        'use strict';
        const fs = require('fs');
        const path = require('path');
        const { hvigor } = require('@ohos/hvigor');
        const { OhosPluginId } = require('@ohos/hvigor-ohos-plugin');

        exports.acmeHostPlugin = function acmeHostPlugin() {
            return {
                pluginId: 'acmeHostPlugin',
                async apply(node) {
                    hvigor.nodesEvaluated(() => {
                        const hapCtx = node.getContext(OhosPluginId.OHOS_HAP_PLUGIN);
                        if (!hapCtx) return;
                        const trace = [];
                        node.registerTask({
                            name: 'unattachedUtility',
                            run() { trace.push('unattached'); }
                        });
                        node.registerTask({
                            name: 'default@seedStep',
                            run(ctx) {
                                trace.push(`seed:${ctx.moduleName}`);
                            }
                        });
                        if (!node.getTaskByName('default@prepareHost')) {
                            node.registerTask({
                                name: 'default@prepareHost',
                                dependencies: ['default@seedStep'],
                                postDependencies: ['default@CompileArkTS'],
                                beforeRun() { trace.push('before:spec'); },
                                run(ctx) {
                                    const cfg = fs.readFileSync(path.join(ctx.modulePath, 'prepare-input.json'), 'utf8');
                                    trace.push(`run:${JSON.parse(cfg).tag}`);
                                    fs.mkdirSync(path.join(ctx.modulePath, 'build/prepared'), { recursive: true });
                                    fs.writeFileSync(
                                        path.join(ctx.modulePath, 'build/prepared/order.json'),
                                        JSON.stringify(trace),
                                        'utf8'
                                    );
                                },
                                afterRun() {
                                    trace.push('after:spec');
                                }
                            });
                            const handle = node.getTaskByName('default@prepareHost');
                            handle.beforeRun(() => { trace.push('before:lifo'); });
                            handle.afterRun(() => {
                                trace.push('after:fifo');
                                fs.writeFileSync(
                                    path.join(node.nodeDir.filePath, 'build/prepared/order.json'),
                                    JSON.stringify(trace),
                                    'utf8'
                                );
                            });
                        }
                        node.registerTask({
                            name: 'default@disabledStep',
                            postDependencies: ['default@CompileArkTS'],
                            run() { trace.push('disabled'); }
                        });
                        node.getTaskByName('default@disabledStep').setEnable(false);

                        hapCtx.loadCompilePlugin(path.resolve(__dirname, '../src/compile/InjectPlugin.ts'));
                    });
                }
            };
        };
        "#,
    );

    write_file(
        &project_root.join("entry/prepare-input.json"),
        r#"{"tag":"ready"}"#,
    );
    write_file(
        &project_root.join("hvigorfile.ts"),
        r#"
        import { appTasks } from '@ohos/hvigor-ohos-plugin';
        import { setupNativeEnv } from '@acme/native-env-plugin';
        setupNativeEnv();
        export default { system: appTasks, plugins: [] };
        "#,
    );
    write_file(
        &project_root.join("entry/hvigorfile.ts"),
        r#"
        import { hapTasks } from '@ohos/hvigor-ohos-plugin';
        import { acmeHostPlugin } from 'acme-host-plugin';
        export default { system: hapTasks, plugins: [acmeHostPlugin()] };
        "#,
    );

    let mut req = eval_request(&project_root, resolved_node());
    req.hvigor_user_home = Some(fake_hvigor_home);

    let evaluated = ProjectConfigurationEvaluator::new(req)
        .evaluate()
        .await
        .expect("workspace node_modules and pre-compile tasks should succeed");

    let expected_cmake = arkdown_path::canonicalize_or_owned(&env_pkg.join("tools/custom.cmake"));
    let actual_cmake = evaluated
        .env_writes
        .get("ACME_CMAKE_HELPER")
        .and_then(Option::as_deref)
        .map(Path::new)
        .map(arkdown_path::canonicalize_or_owned);
    assert_eq!(
        actual_cmake.as_ref(),
        Some(&expected_cmake),
        "env_writes must capture process.env mutations with real external package __dirname"
    );

    let order_path = project_root.join("entry/build/prepared/order.json");
    let order: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(&order_path).expect("read order.json"))
            .expect("parse order.json");
    assert_eq!(
        order,
        vec![
            "seed:entry",
            "before:lifo",
            "before:spec",
            "run:ready",
            "after:spec",
            "after:fifo"
        ],
        "pre-compile tasks must execute in topological order with LIFO beforeRun and FIFO afterRun while skipping unattached and disabled tasks"
    );

    let tracked_prepare_input =
        arkdown_path::canonicalize_or_owned(&project_root.join("entry/prepare-input.json"));
    assert!(
        evaluated
            .script_files
            .contains(&arkdown_path::lexical_normalize(&tracked_prepare_input)),
        "files read by pre-compile tasks must be recorded in script_files for watch invalidation"
    );
    assert_eq!(evaluated.compile_plugins.len(), 1);
    assert!(
        evaluated.compile_plugins[0]
            .file
            .ends_with("src/compile/InjectPlugin.ts"),
        "compile plugin loaded from external workspace package __dirname must resolve cleanly"
    );
}

#[tokio::test]
async fn pre_compile_task_write_if_changed_under_build_keeps_script_files_stable_across_cold_and_hot_runs(
) {
    let temp = tempfile::tempdir().expect("tempdir");
    let project_root = temp.path().join("app");
    std::fs::create_dir_all(&project_root).expect("create project root");
    let _sdk = setup_base_project(&project_root);

    // Mirror the idiomatic incremental Hvigor task pattern (`writeFileIfChanged`):
    // - Cold run (after clean): report file under `entry/build/` does not exist,
    //   so the task writes it without calling `fs.readFileSync`.
    // - Hot run (unchanged inputs): report file already exists, so the task calls
    //   `fs.readFileSync` to verify content equality and returns early without writing.
    // Because files under module/project build output directories are task outputs
    // rather than configuration inputs, `script_files` must stay identical across
    // cold and hot runs so the first hot rebuild hits the compile cache.
    write_file(
        &project_root.join("entry/report-input.json"),
        r#"{"version":1}"#,
    );
    write_file(
        &project_root.join("entry/hvigorfile.ts"),
        r#"
        import fs from 'fs';
        import path from 'path';
        import { hvigor } from '@ohos/hvigor';
        import { hapTasks, OhosPluginId } from '@ohos/hvigor-ohos-plugin';

        function writeFileIfChanged(filePath: string, content: string): void {
            if (fs.existsSync(filePath)) {
                const current = fs.readFileSync(filePath, 'utf8');
                if (current === content) {
                    return;
                }
            }
            fs.mkdirSync(path.dirname(filePath), { recursive: true });
            fs.writeFileSync(filePath, content, 'utf8');
        }

        const reportPlugin = {
            pluginId: 'reportPlugin',
            apply(node: any) {
                hvigor.nodesEvaluated(() => {
                    if (!node.getContext(OhosPluginId.OHOS_HAP_PLUGIN)) return;
                    node.registerTask({
                        name: 'default@prepareReport',
                        postDependencies: ['default@CompileArkTS'],
                        run(ctx: any) {
                            const cfg = fs.readFileSync(
                                path.join(ctx.modulePath, 'report-input.json'),
                                'utf8',
                            );
                            const reportPath = path.join(
                                ctx.modulePath,
                                'build',
                                'reports',
                                'summary.json',
                            );
                            writeFileIfChanged(reportPath, cfg);
                        },
                    });
                });
            },
        };

        export default { system: hapTasks, plugins: [reportPlugin] };
        "#,
    );

    let cold = ProjectConfigurationEvaluator::new(eval_request(&project_root, resolved_node()))
        .evaluate()
        .await
        .expect("cold evaluation should succeed");
    let report_path = project_root.join("entry/build/reports/summary.json");
    assert!(
        report_path.is_file(),
        "pre-compile task must write its build report on cold run"
    );

    let hot = ProjectConfigurationEvaluator::new(eval_request(&project_root, resolved_node()))
        .evaluate()
        .await
        .expect("hot evaluation should succeed");

    let canonical_report = arkdown_path::canonicalize_or_owned(&report_path);
    assert!(
        !hot.script_files
            .contains(&arkdown_path::lexical_normalize(&canonical_report))
            && !hot
                .script_files
                .contains(&arkdown_path::lexical_normalize(&report_path)),
        "build output read by writeFileIfChanged must not enter script_files: {:?}",
        hot.script_files
    );
    assert_eq!(
        cold.script_files, hot.script_files,
        "cold and hot evaluations with unchanged inputs must produce identical script_files"
    );
    let canonical_input =
        arkdown_path::canonicalize_or_owned(&project_root.join("entry/report-input.json"));
    assert!(
        cold.script_files
            .contains(&arkdown_path::lexical_normalize(&canonical_input)),
        "real non-build task input must still be tracked in script_files"
    );
}
