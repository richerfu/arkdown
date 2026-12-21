//! In-process tsrs check application regression. Uses linked compiler crates and the configured
//! OpenHarmony SDK.

#![recursion_limit = "256"]

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use arkdown_build::check::{CheckApplication, CheckRequest};
use arkdown_ets_checker::{
    NativeCheckError, NativeCompilerOptions, NativeOhSdkClassCheckPlugin,
    NativeOhSdkPluginCompletion, NativeOhSdkPluginHost, NativeOhSdkPluginRequest,
    NativeOhSdkPluginResponse, NativeTypeSession,
};
use walkdir::WalkDir;

#[derive(Debug)]
struct UnavailableSdkPluginHost;

impl NativeOhSdkPluginHost for UnavailableSdkPluginHost {
    fn invoke_batch(
        &self,
        requests: Vec<NativeOhSdkPluginRequest>,
    ) -> Result<Vec<NativeOhSdkPluginResponse>, NativeCheckError> {
        Ok(vec![NativeOhSdkPluginResponse::default(); requests.len()])
    }
}

fn sdk_plugin_host() -> Option<Arc<dyn NativeOhSdkPluginHost>> {
    Some(Arc::new(UnavailableSdkPluginHost))
}

#[test]
fn check_distinguishes_unknown_modules_from_modules_without_sources() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path();
    copy_fixture(
        &repo_root().join("tests/fixtures/multi-module-hap"),
        project,
    )
    .unwrap();
    // Keep the library configured, with no sources. Only entry has a type error.
    fs::remove_file(project.join("library/Index.ets")).unwrap();
    fs::remove_file(project.join("library/BuildProfile.ets")).unwrap();
    fs::remove_dir_all(project.join("library/src/main/ets")).unwrap();
    fs::write(
        project.join("entry/src/main/ets/pages/Index.ets"),
        r#"const wrong: number = "not-a-number";"#,
    )
    .unwrap();

    let check = |module: Option<&str>| {
        CheckApplication::new(CheckRequest {
            module: module.map(str::to_owned),
            project: Some(project.to_path_buf()),
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
    };

    // source-package is a dependency, but not a module in build-profile.json5.
    let error = check(Some("source-package")).expect_err("unknown project module");
    assert!(error.to_string().contains("source-package"), "{error:#}");
    check(Some("library")).expect("an empty library can be checked in a HAP project");
    for module in [Some("entry"), None] {
        let error = check(module).expect_err("entry must be checked");
        assert!(
            error
                .to_string()
                .contains("not assignable to type 'number'"),
            "{error:#}"
        );
    }
}

#[test]
fn check_reports_native_typescript_semantic_diagnostics() {
    let fixture = repo_root().join("tests/fixtures/minimal-hap");
    let temp = tempfile::tempdir().expect("temporary semantic-check fixture");
    copy_fixture(&fixture, temp.path()).expect("copy minimal HAP fixture");
    fs::write(
        temp.path().join("oh-package.json5"),
        r#"{
  "modelVersion": "6.0.0",
  "description": "Isolated semantic-check fixture.",
  "dependencies": {},
  "devDependencies": {}
}
"#,
    )
    .expect("remove unrelated test-runner dependency from semantic-check fixture");
    let source = temp.path().join("entry/src/main/ets/pages/Index.ets");
    let original = fs::read_to_string(&source).expect("read copied ArkTS source");
    fs::write(
        &source,
        format!("{original}\nconst semanticTypeError: number = \"not-a-number\";\n"),
    )
    .expect("inject TypeScript semantic error");

    let error = CheckApplication::new(CheckRequest {
        project: Some(temp.path().to_path_buf()),
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .expect_err("native TypeScript checker must reject a TypeScript type mismatch");
    let diagnostics = format!("{error:#}");

    assert!(
        diagnostics.contains("ARKDOWN_ETS_CHECK_FAILED"),
        "check must report its semantic-check failure boundary; output:\n{diagnostics}"
    );
    assert!(
        diagnostics.contains("not assignable to type 'number'"),
        "failure must originate from the native semantic checker; output:\n{diagnostics}"
    );
}

#[test]
fn check_defaults_to_native_typescript_without_a_node_runtime() {
    let fixture = repo_root().join("tests/fixtures/minimal-hap");
    CheckApplication::new(CheckRequest {
        project: Some(fixture.clone()),
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .expect("native TypeScript check must accept the SDK fixture without Node");
}

#[tokio::test]
async fn check_and_build_use_the_same_product_target_and_mode() {
    use arkdown_build::request::BuildRequest;

    let temp = tempfile::tempdir().unwrap();
    let project = temp.path();
    let fixtures = repo_root().join("tests/fixtures");
    copy_fixture(&fixtures.join("minimal-hap"), project).unwrap();
    copy_fixture(&fixtures.join("check-configuration"), project).unwrap();

    // The lite target supplies LiteValue only in release and staging.
    // The project also lowers staging's targetESVersion to ES2017.
    for (product, target, mode, expected) in [
        ("pro", "lite", "release", None),
        ("pro", "lite", "staging", Some("TS2737")),
        ("pro", "lite", "local", Some("TS2304")),
        ("pro", "missing", "release", Some("build target 'missing'")),
        ("default", "lite", "release", Some("build target 'lite'")),
    ] {
        let check = CheckApplication::new(CheckRequest {
            project: Some(project.into()),
            module: Some("entry".into()),
            product: Some(product.into()),
            build_target_name: Some(target.into()),
            mode: mode.into(),
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute();
        let build = arkdown_build::BuildService::new(BuildRequest {
            project: Some(project.into()),
            module: Some("entry".into()),
            target: "hap".into(),
            product: Some(product.into()),
            build_target_name: Some(target.into()),
            mode: mode.into(),
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .map(|_| ());
        for (action, result) in [("check", check), ("build", build)] {
            let context = format!("{action} {product}/{target}/{mode}");
            if let Some(diagnostic) = expected {
                let error = result.expect_err(&context);
                let message = format!("{error:#}");
                assert!(message.contains(diagnostic), "{context}: {message}");
                for code in ["TS2304", "TS2737"] {
                    assert_eq!(
                        message.contains(code),
                        code == diagnostic,
                        "{context}: {message}"
                    );
                }
            } else {
                result.expect(&context);
            }
        }
        if expected.is_none() {
            // ProcessProfile encodes pro's 5.1.0(18) in the lite module manifest.
            let profile =
                project.join("entry/build/pro/intermediates/process_profile/lite/module.json");
            let manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(profile).unwrap()).unwrap();
            assert_eq!(manifest["app"]["minAPIVersion"], 50_100_018);
            assert_eq!(manifest["app"]["targetAPIVersion"], 50_100_018);
        }
    }
}

#[test]
fn check_matches_sdk_for_imported_record_aliases_and_enum_objects() {
    // SDK ArkTSLinter_1_1::isStdRecordType follows target.aliasSymbol;
    // isEnumType also accepts the enum symbol of typeof Enum.
    let temp = tempfile::tempdir().unwrap();
    copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path()).unwrap();
    let pages = temp.path().join("entry/src/main/ets/pages");
    fs::write(
        pages.join("LinterTypes.ets"),
        r#"
export type Result = Record<string, Object>;
export type GenericResult<T> = Record<string, T>;
export enum Status { SUCCESS = 0, ERROR = 1 }
"#,
    )
    .unwrap();
    fs::write(
        pages.join("LinterCase.ets"),
        r#"
import { Result, GenericResult, Status } from './LinterTypes';
export type ChainedResult = Result;
export const result: Result = { "code": 0 };
export const chained: ChainedResult = { "code": 0 };
export const generic: GenericResult<number> = { "code": 0 };
export const code: number = generic["code"];
export const statusName: string = Status[0];
"#,
    )
    .unwrap();
    prepend_entry_import(temp.path(), "./LinterCase");
    CheckApplication::new(CheckRequest {
        project: Some(temp.path().into()),
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .expect("SDK-valid Record aliases and enum indexing must pass full checking");
}

#[test]
fn check_preserves_sdk_record_key_and_ordinary_field_index_errors() {
    for (source, diagnostic) in [
        (
            "export type Result = Record<string, Object>; export const result: Result = { code: 0 };",
            "arkts-no-untyped-obj-literals",
        ),
        (
            "export class Fields { code: number = 0; } export const result: number = new Fields()[0];",
            "arkts-no-props-by-index",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path()).unwrap();
        fs::write(temp.path().join("entry/src/main/ets/pages/LinterCase.ets"), source)
            .unwrap();
        prepend_entry_import(temp.path(), "./LinterCase");
        let error = CheckApplication::new(CheckRequest {
            project: Some(temp.path().into()),
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .expect_err("source-owned ArkTS restrictions must remain enabled");
        assert!(format!("{error:#}").contains(diagnostic), "{error:#}");
    }
}

#[test]
fn check_uses_module_target_and_its_source_owned_standard_library() {
    // ets_checker.ts::getTargetESVersionLib pairs ES2017 with ES2020. A
    // module-level override must affect the tsrs program, not only OXC emit.
    for target in ["ES2017", "ES2021"] {
        let temp = tempfile::tempdir().expect("module target fixture");
        copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path()).unwrap();
        fs::write(
            temp.path().join("oh-package.json5"),
            r#"{"modelVersion":"6.0.0","dependencies":{},"devDependencies":{}}"#,
        )
        .unwrap();
        fs::write(temp.path().join("entry/build-profile.json5"), format!(
            r#"{{"apiType":"stageMode","buildOption":{{"arkOptions":{{"tscConfig":{{"targetESVersion":"{target}"}}}}}},"targets":[{{"name":"default"}}]}}"#
        )).unwrap();
        fs::write(temp.path().join("entry/src/main/ets/Target.ets"),
            "export const value: bigint = 1n;\nexport const promise: Promise<number> = Promise.any([Promise.resolve(1)]);\n").unwrap();
        prepend_entry_import(temp.path(), "../Target");
        let result = CheckApplication::new(CheckRequest {
            project: Some(temp.path().to_path_buf()),
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute();
        if target == "ES2017" {
            let diagnostic = format!("{:#}", result.expect_err("ES2017 target restrictions"));
            assert!(
                diagnostic.contains("BigInt literals are not available"),
                "{diagnostic}"
            );
            assert!(
                diagnostic.contains("Property 'any' does not exist"),
                "{diagnostic}"
            );
        } else {
            result.expect("ES2021 supports bigint literals and Promise.any");
        }
    }
}

#[test]
fn check_applies_source_owned_flow_limit_and_invalid_range_default() {
    // ets_checker.ts::getMaxFlowDepth normalizes an out-of-range module value
    // to 2000. Go checker.ts::getTypeAtFlowNode must consume the chosen limit.
    for limit in [1999, 65535] {
        let temp = tempfile::tempdir().expect("flow limit fixture");
        copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path()).unwrap();
        fs::write(
            temp.path().join("oh-package.json5"),
            r#"{"modelVersion":"6.0.0","dependencies":{},"devDependencies":{}}"#,
        )
        .unwrap();
        fs::write(temp.path().join("entry/build-profile.json5"), format!(
            r#"{{"apiType":"stageMode","buildOption":{{"arkOptions":{{"tscConfig":{{"maxFlowDepth":{limit}}}}}}},"targets":[{{"name":"default"}}]}}"#
        )).unwrap();
        fs::write(
            temp.path().join("entry/src/main/ets/Flow.ets"),
            format!(
                "export function f(x: string | number, condition: boolean) {{\n{}return x; }}",
                "if (condition) { x = 1; }\n".repeat(2050)
            ),
        )
        .unwrap();
        prepend_entry_import(temp.path(), "../Flow");
        let result = CheckApplication::new(CheckRequest {
            project: Some(temp.path().to_path_buf()),
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute();
        if limit == 1999 {
            let diagnostic = format!("{:#}", result.expect_err("out-of-range defaults to 2000"));
            assert!(
                diagnostic.contains("too large for control flow analysis"),
                "{diagnostic}"
            );
        } else {
            result.expect("configured flow depth reaches the native checker");
        }
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates directory")
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn prepend_entry_import(project: &Path, specifier: &str) {
    let entry = project.join("entry/src/main/ets/pages/Index.ets");
    let source = fs::read_to_string(&entry).expect("read entry source");
    fs::write(&entry, format!("import \"{specifier}\";\n{source}"))
        .expect("make test source reachable from the configured page entry");
}

fn copy_fixture(source: &Path, destination: &Path) -> std::io::Result<()> {
    for entry in WalkDir::new(source).follow_links(false) {
        let entry = entry?;
        let relative = entry
            .path()
            .strip_prefix(source)
            .expect("fixture entry is nested");
        if relative.as_os_str().is_empty() || is_generated_fixture_path(relative) {
            continue;
        }
        let output = destination.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(output)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), output)?;
        }
    }
    Ok(())
}

fn is_generated_fixture_path(relative: &Path) -> bool {
    relative.components().any(|component| {
    matches!(component, Component::Normal(name) if name == "build" || name == ".hvigor")
  })
}

#[derive(Default)]
struct RecordingSdkHost {
    operations: std::sync::Mutex<Vec<String>>,
    pending: std::sync::Mutex<Vec<NativeOhSdkPluginCompletion>>,
}

impl std::fmt::Debug for RecordingSdkHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingSdkHost").finish_non_exhaustive()
    }
}

impl NativeOhSdkPluginHost for RecordingSdkHost {
    fn invoke_batch(
        &self,
        requests: Vec<NativeOhSdkPluginRequest>,
    ) -> Result<Vec<NativeOhSdkPluginResponse>, NativeCheckError> {
        Ok(requests
            .into_iter()
            .map(|request| {
                assert!(
                    !matches!(
                        request.operation.as_str(),
                        "compactSession" | "releaseSources"
                    ),
                    "session maintenance must not wait on JS"
                );
                self.operations
                    .lock()
                    .unwrap()
                    .push(request.operation.clone());
                NativeOhSdkPluginResponse {
                    found: true,
                    // An uncached load error makes strict-only retry syscap.
                    error: if request.operation == "syscap" {
                        "plugin unavailable".into()
                    } else {
                        String::new()
                    },
                    phase: "load".into(),
                    ..Default::default()
                }
            })
            .collect())
    }

    fn submit_batch(
        &self,
        requests: Vec<NativeOhSdkPluginRequest>,
        complete: NativeOhSdkPluginCompletion,
    ) {
        if requests.len() == 1
            && matches!(
                requests[0].operation.as_str(),
                "compactSession" | "releaseSources"
            )
        {
            self.operations
                .lock()
                .unwrap()
                .push(requests[0].operation.clone());
            self.pending.lock().unwrap().push(complete);
        } else {
            complete(self.invoke_batch(requests));
        }
    }
}

#[derive(Debug, Default)]
struct RecordingReclaimer {
    boundaries: std::sync::Mutex<Vec<arkdown_build::request::BuildHeapBoundary>>,
    sdk: Arc<RecordingSdkHost>,
}

impl arkdown_build::request::BuildHeapReclaimer for RecordingReclaimer {
    fn reclaim(&self, boundary: arkdown_build::request::BuildHeapBoundary) {
        self.boundaries.lock().unwrap().push(boundary);
        if boundary == arkdown_build::request::BuildHeapBoundary::NormalCheckerReleased {
            assert_eq!(
                self.sdk.operations.lock().unwrap().last().unwrap(),
                "releaseSources",
                "one-shot source release must be queued before pre-strict reclaim"
            );
        }
    }
}

#[tokio::test]
async fn build_request_reclaims_after_checker_bundle_before_bytecode_and_pack() {
    use arkdown_build::request::{BuildHeapBoundary, BuildRequest};
    let temp = tempfile::tempdir().unwrap();
    copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path()).unwrap();
    fs::write(
        temp.path().join("oh-package.json5"),
        r#"{"modelVersion":"6.0.0","dependencies":{},"devDependencies":{}}"#,
    )
    .unwrap();
    let reclaimer = Arc::new(RecordingReclaimer::default());
    arkdown_build::BuildService::new(BuildRequest {
        project: Some(temp.path().into()),
        target: "hap".into(),
        mode: "debug".into(),
        sdk_plugin_host: Some(reclaimer.sdk.clone()),
        heap_reclaimer: Some(reclaimer.clone()),
        ..Default::default()
    })
    .execute()
    .await
    .unwrap();
    assert_eq!(
        *reclaimer.boundaries.lock().unwrap(),
        [
            BuildHeapBoundary::NormalCheckerReleased,
            BuildHeapBoundary::CheckerReleased,
            BuildHeapBoundary::BundleCompleted,
            BuildHeapBoundary::BeforeBytecode,
            BuildHeapBoundary::BeforePack,
        ]
    );
    let operations = reclaimer.sdk.operations.lock().unwrap();
    assert_eq!(
        operations
            .iter()
            .filter(|op| *op == "releaseSources")
            .count(),
        1
    );
    assert_eq!(operations.last().unwrap(), "releaseSession");
}

#[test]
fn one_shot_sdk_source_release_respects_strict_only_and_disabled_linter_options() {
    // Build configuration fixes strictCheckerOnly=false. Drive the same native
    // boundary with explicit options to protect callers that enable strict-only.
    for (linter, strict_only, release) in [
        (true, false, true),
        (true, true, false),
        (false, false, false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let sdk = temp.path().join("api.d.ets");
        let app = temp.path().join("entry.ets");
        let normal_app = temp.path().join("entry.ts");
        let sources = std::collections::BTreeMap::from([
            (
                sdk.clone(),
                Arc::from("/** @syscap base */ declare function sdkCall(): void;"),
            ),
            (app.clone(), Arc::from("export {}; sdkCall();")),
            (normal_app.clone(), Arc::from("export {}; sdkCall();")),
        ]);
        let mut options = NativeCompilerOptions::arkts11(temp.path());
        options.need_do_ark_ts_linter = linter;
        options.strict_checker_only = strict_only;
        options.ets_loader_path = temp.path().join("ets-loader");
        options.oh_compile_mode = "moduleJson".into();
        options.oh_device_types = vec!["phone".into()];
        options.oh_syscap_intersection = vec!["base".into()];
        options.oh_all_module_paths = vec![sdk.clone()];
        options.oh_sdk_class_check_plugins = vec![NativeOhSdkClassCheckPlugin {
            tag_name: "syscap".into(),
            path: temp.path().join("checker.cjs"),
            class_name: "Checker".into(),
        }];
        let host = Arc::new(RecordingSdkHost::default());
        let mut session =
            NativeTypeSession::start(temp.path(), sources, Some(host.clone())).unwrap();
        let program = session
            .create_program(&[sdk, app, normal_app], &options)
            .unwrap();
        let normal = session.arkts_normal_diagnostics(&program).unwrap();
        assert!(host
            .operations
            .lock()
            .unwrap()
            .iter()
            .any(|op| op == "syscap"));
        session.release_arkts_build_checkers(&program).unwrap();
        session.release_sdk_sources_before_strict(&options);
        let strict_start = host.operations.lock().unwrap().len();
        session.arkts_strict_diagnostics(&program, normal).unwrap();
        drop(program);
        drop(session);
        let operations = host.operations.lock().unwrap();
        assert_eq!(
            operations
                .iter()
                .filter(|op| *op == "releaseSources")
                .count(),
            usize::from(release)
        );
        assert_eq!(
            operations[strict_start..].iter().any(|op| op == "syscap"),
            strict_only
        );
        assert_eq!(operations.last().unwrap(), "releaseSession");
    }
}

#[tokio::test]
async fn build_skip_linter_disables_all_or_selected_rules_while_keeping_ts_checks() {
    use arkdown_build::request::BuildRequest;
    use arkdown_ets_checker::SkipLinter;

    let temp = tempfile::tempdir().unwrap();
    copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path()).unwrap();
    fs::write(
        temp.path().join("oh-package.json5"),
        r#"{"modelVersion":"6.0.0","dependencies":{},"devDependencies":{}}"#,
    )
    .unwrap();
    let linter_case = temp.path().join("entry/src/main/ets/pages/LinterCase.ets");
    fs::write(
        &linter_case,
        "export type Result = Record<string, Object>;\nexport const result: Result = { code: 0 };\nexport class Fields { code: number = 0; }\nexport const indexed: number = new Fields()[0];\n",
    )
    .unwrap();
    prepend_entry_import(temp.path(), "./LinterCase");

    // Skipping only one rule still fails on the remaining linter rule.
    let partial_err = arkdown_build::BuildService::new(BuildRequest {
        project: Some(temp.path().into()),
        target: "hap".into(),
        mode: "debug".into(),
        skip_linter: SkipLinter::parse_rules(["arkts-no-untyped-obj-literals"]).unwrap(),
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .await
    .expect_err("unskipped linter rule must still fail the build");
    let partial_msg = format!("{partial_err:#}");
    assert!(
        !partial_msg.contains("arkts-no-untyped-obj-literals"),
        "{partial_msg}"
    );
    assert!(
        partial_msg.contains("arkts-no-props-by-index"),
        "{partial_msg}"
    );

    // Skipping all linter rules allows the build to succeed.
    arkdown_build::BuildService::new(BuildRequest {
        project: Some(temp.path().into()),
        target: "hap".into(),
        mode: "debug".into(),
        skip_linter: SkipLinter::All,
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .await
    .expect("skipping all linter rules must allow build to succeed");

    // TypeScript type errors must still fail even when all linter rules are skipped.
    fs::write(
        &linter_case,
        "export const badType: number = 'not-a-number';\n",
    )
    .unwrap();
    let ts_err = arkdown_build::BuildService::new(BuildRequest {
        project: Some(temp.path().into()),
        target: "hap".into(),
        mode: "debug".into(),
        skip_linter: SkipLinter::All,
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .await
    .expect_err("TypeScript type errors must remain active when --skip-linter is set");
    assert!(
        format!("{ts_err:#}").contains("not assignable to type 'number'"),
        "{ts_err:#}"
    );
}

/// Regression for issue #32: an `atomicService` variant of `minimal-hap` must
/// accept basic ArkUI and OHOS SDK APIs marked `@atomicservice [since 11]` and
/// build a valid atomicService `.hap`, while still rejecting APIs that lack
/// `@atomicservice` or carry an expired bounded `@atomicservice [since M - N]`.
#[tokio::test]
async fn build_accepts_minimal_hap_atomic_service_and_rejects_unsupported_apis() {
    use arkdown_build::request::BuildRequest;
    use std::io::Read;

    let temp = tempfile::tempdir().expect("temporary atomicService fixture");
    copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path())
        .expect("copy minimal-hap fixture");
    fs::write(
        temp.path().join("oh-package.json5"),
        r#"{"modelVersion":"6.0.0","dependencies":{},"devDependencies":{}}"#,
    )
    .expect("write minimal oh-package.json5");

    let app_json5_path = temp.path().join("AppScope/app.json5");
    let app_json5 = fs::read_to_string(&app_json5_path).expect("read app.json5");
    let updated_app = app_json5.replacen(
        "\"bundleName\":",
        "\"bundleType\": \"atomicService\",\n    \"bundleName\":",
        1,
    );
    assert_ne!(updated_app, app_json5, "app.json5 must contain bundleName");
    fs::write(&app_json5_path, updated_app).expect("set bundleType to atomicService");

    let module_json5_path = temp.path().join("entry/src/main/module.json5");
    let module_json5 = fs::read_to_string(&module_json5_path).expect("read module.json5");
    let updated_module =
        module_json5.replacen("installationFree: false", "installationFree: true", 1);
    assert_ne!(
        updated_module, module_json5,
        "module.json5 must contain installationFree"
    );
    fs::write(&module_json5_path, updated_module).expect("set installationFree to true");

    // 1. Unmodified ETS files pass semantic checking and produce an atomicService HAP.
    CheckApplication::new(CheckRequest {
        project: Some(temp.path().to_path_buf()),
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .expect("minimal-hap atomicService variant must pass native SDK checking");

    let build_output = arkdown_build::BuildService::new(BuildRequest {
        project: Some(temp.path().to_path_buf()),
        target: "hap".into(),
        mode: "debug".into(),
        cache: false,
        disable_abc_cache: true,
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .await
    .expect("minimal-hap atomicService variant must build a HAP");

    let hap_path = build_output
        .artifact_paths
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("hap"))
        .expect("build output must include a .hap artifact");
    let mut archive =
        zip::ZipArchive::new(fs::File::open(hap_path).expect("open built .hap")).expect("read zip");
    let mut module_json_text = String::new();
    archive
        .by_name("module.json")
        .expect("module.json inside .hap")
        .read_to_string(&mut module_json_text)
        .expect("read module.json");
    let module_json: serde_json::Value =
        serde_json::from_str(&module_json_text).expect("parse module.json");
    assert_eq!(module_json["app"]["bundleType"], "atomicService");
    assert_eq!(module_json["module"]["installationFree"], true);

    let mut pack_info_text = String::new();
    archive
        .by_name("pack.info")
        .expect("pack.info inside .hap")
        .read_to_string(&mut pack_info_text)
        .expect("read pack.info");
    let pack_info: serde_json::Value =
        serde_json::from_str(&pack_info_text).expect("parse pack.info");
    assert_eq!(pack_info["summary"]["app"]["bundleType"], "atomicService");
    assert_eq!(
        pack_info["summary"]["modules"][0]["distro"]["installationFree"],
        true
    );

    // 2. Genuinely unsupported APIs (missing @atomicservice or expired bounded
    //    @atomicservice [since 11 - 11]) must still be rejected with TS28007 11706010.
    let index_path = temp.path().join("entry/src/main/ets/pages/Index.ets");
    let original_index = fs::read_to_string(&index_path).expect("read Index.ets");
    let unsupported_index = original_index.replacen(
        "Text(this.message)",
        "GridContainer() {}\n        RichText(this.message)\n        Text(this.message)",
        1,
    );
    assert_ne!(unsupported_index, original_index);
    fs::write(&index_path, unsupported_index).expect("inject unsupported atomicService APIs");

    let error = CheckApplication::new(CheckRequest {
        project: Some(temp.path().to_path_buf()),
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    })
    .execute()
    .expect_err("unsupported atomicService APIs must still fail semantic checking");
    let diagnostics = format!("{error:#}");
    assert!(
        diagnostics.contains("11706010#'GridContainer' can't support atomicservice application."),
        "missing @atomicservice API must fail; diagnostics:\n{diagnostics}"
    );
    assert!(
        diagnostics.contains("11706010#'RichText' can't support atomicservice application."),
        "expired bounded @atomicservice [since 11 - 11] API must fail; diagnostics:\n{diagnostics}"
    );
    for supported in ["'Entry'", "'Component'", "'Text'", "'UIAbility'", "'hilog'"] {
        assert!(
            !diagnostics.contains(&format!(
                "11706010#{supported} can't support atomicservice application."
            )),
            "supported API {supported} must not trigger 11706010; diagnostics:\n{diagnostics}"
        );
    }
}
