//! End-to-end regression tests for `--debug-line` / `BuildRequest::debug_line` (Issue #35).
//!
//! Verifies upstream hvigor + `developtools_ace_ets2bundle` (`process_component_build.ts::processDebug`)
//! parity on `tests/fixtures/minimal-hap`:
//! - Default (`debug_line: false`) emits no `debugLine` calls even in `debug` mode and sets
//!   `share.projectConfig.debugLine = false`.
//! - Enabling `debug_line: true` propagates `share.projectConfig.debugLine = true`, invalidates
//!   compile/transform/package caches, emits exact `Row/Column/Text.debugLine(...)` calls in the
//!   transformed `Index.ts`, embeds them in `modules.abc`, and repacks the `.hap`.
//! - Repeating `debug_line: true` hits both compile and package caches.
//! - Toggling back to `debug_line: false` invalidates stale caches and restores the exact baseline
//!   `modules.abc` and `.hap` `ets/modules.abc`.
//! - `debug_line: true` works in `release` mode too (hvigor does not gate `debugLine` on debug mode).

#![recursion_limit = "256"]

use std::borrow::Cow;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use arkdown::plugins::factory::{
    HvigorHookFuture, HvigorPluginGapHooks, HvigorPluginOrder, PackagePlugin,
};
use arkdown::plugins::hvigor_compile::HvigorCompilePluginShare;
use arkdown_build::request::BuildRequest;
use arkdown_build::BuildService;
use arkdown_ets_checker::{
    NativeCheckError, NativeOhSdkPluginHost, NativeOhSdkPluginRequest, NativeOhSdkPluginResponse,
};
use rolldown_plugin::{HookUsage, Plugin, Pluginable};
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

#[derive(Debug, Default)]
struct DebugLineShareRecorder {
    observed_debug_lines: Mutex<Vec<Option<bool>>>,
}

impl DebugLineShareRecorder {
    fn take(&self) -> Vec<Option<bool>> {
        std::mem::take(&mut *self.observed_debug_lines.lock().unwrap())
    }
}

impl Plugin for DebugLineShareRecorder {
    fn name(&self) -> Cow<'static, str> {
        Cow::Borrowed("debug-line-share-recorder")
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::empty()
    }
}

impl HvigorPluginGapHooks for DebugLineShareRecorder {
    fn seed_hvigor_context<'a>(
        &'a self,
        share: &'a HvigorCompilePluginShare,
    ) -> HvigorHookFuture<'a, anyhow::Result<()>> {
        let value = share
            .project_config
            .get("debugLine")
            .and_then(serde_json::Value::as_bool);
        self.observed_debug_lines.lock().unwrap().push(value);
        Box::pin(async { Ok(()) })
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn copy_fixture(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in WalkDir::new(from).follow_links(false) {
        let entry = entry.map_err(std::io::Error::other)?;
        let rel = entry
            .path()
            .strip_prefix(from)
            .expect("entry must remain inside fixture root");
        if rel.components().any(|component| {
            matches!(
                component,
                Component::Normal(name) if name == ".hvigor" || name == "build" || name == "oh_modules"
            )
        }) {
            continue;
        }
        let target = to.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn read_transformed_index_source(project: &Path, mode: &str) -> String {
    let manifest = project.join(format!(
        "entry/build/default/cache/default/default@CompileArkTS/esmodule/{mode}/filesInfo.txt"
    ));
    let content = fs::read_to_string(&manifest)
        .unwrap_or_else(|error| panic!("read {}: {error}", manifest.display()));
    let index_source_path = content
        .lines()
        .filter_map(|line| line.split(';').next())
        .find(|path| path.ends_with("pages/Index.ts") || path.ends_with("pages/Index.js"))
        .unwrap_or_else(|| panic!("Index.ts/js entry not found in filesInfo.txt:\n{content}"));
    fs::read_to_string(index_source_path)
        .unwrap_or_else(|error| panic!("read {index_source_path}: {error}"))
}

fn read_hap_entry_bytes(hap_path: &Path, entry_name: &str) -> Vec<u8> {
    let file = fs::File::open(hap_path)
        .unwrap_or_else(|error| panic!("open {}: {error}", hap_path.display()));
    let mut archive = zip::ZipArchive::new(file).expect("open HAP archive");
    let mut entry = archive
        .by_name(entry_name)
        .unwrap_or_else(|error| panic!("read {entry_name} from {}: {error}", hap_path.display()));
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).expect("read zip entry bytes");
    bytes
}

fn bytes_contain(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[tokio::test]
async fn minimal_hap_debug_line_propagates_emits_locations_and_invalidates_cache_on_toggle() {
    let temp = tempfile::tempdir().expect("temp minimal-hap workspace");
    copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path())
        .expect("copy minimal-hap fixture");
    fs::write(
        temp.path().join("oh-package.json5"),
        r#"{"modelVersion":"6.0.0","dependencies":{},"devDependencies":{}}"#,
    )
    .expect("strip unrelated devDependencies");

    let recorder = Arc::new(DebugLineShareRecorder::default());
    let plugin = PackagePlugin::with_gap_hooks(
        Pluginable::new_shared(DebugLineShareRecorder::default()),
        HvigorPluginOrder::Last,
        recorder.clone(),
    );

    let run_build = |mode: &str, debug_line: bool, plugin: PackagePlugin| {
        let project = temp.path().to_path_buf();
        let mode = mode.to_string();
        async move {
            BuildService::new(BuildRequest {
                project: Some(project),
                target: "hap".into(),
                mode,
                module: Some("entry".into()),
                debug_line,
                cache: true,
                sdk_plugin_host: Some(Arc::new(UnavailableSdkPluginHost)),
                ..Default::default()
            })
            .with_package_plugins(vec![plugin])
            .execute()
            .await
        }
    };

    let abc_path = temp
        .path()
        .join("entry/build/default/intermediates/loader_out/default/ets/modules.abc");
    let hap_path = temp
        .path()
        .join("entry/build/default/outputs/default/entry-default-unsigned.hap");
    let task_inputs_path = temp
        .path()
        .join("entry/build/default/cache/default/default@CompileArkTS/esmodule/debug/.task_inputs");

    // 1. Default build (debug mode, debug_line = false): no debugLine emitted.
    run_build("debug", false, plugin.clone())
        .await
        .expect("baseline debug build");
    assert_eq!(
        recorder.take(),
        vec![Some(false)],
        "default debug mode alone must keep projectConfig.debugLine = false"
    );
    let baseline_index = read_transformed_index_source(temp.path(), "debug");
    assert!(
        !baseline_index.contains(".debugLine("),
        "baseline transformed Index must not emit debugLine:\n{baseline_index}"
    );
    let baseline_abc = fs::read(&abc_path).expect("read baseline modules.abc");
    assert!(
        !bytes_contain(&baseline_abc, b"entry/src/main/ets/pages/Index.ets(7:5)"),
        "baseline modules.abc must not contain debugLine coordinates"
    );
    assert_eq!(
        read_hap_entry_bytes(&hap_path, "ets/modules.abc"),
        baseline_abc
    );
    let baseline_task_inputs = fs::read_to_string(&task_inputs_path).expect("read .task_inputs");
    assert!(
        baseline_task_inputs.contains("#debugLine=false#"),
        "task inputs compile_env must record debugLine=false:\n{baseline_task_inputs}"
    );

    // 2. Enable debug_line = true in the same workspace: must invalidate cache and emit debugLine.
    run_build("debug", true, plugin.clone())
        .await
        .expect("debug_line=true build");
    assert_eq!(
        recorder.take(),
        vec![Some(true)],
        "debug_line=true must propagate to share.projectConfig.debugLine"
    );
    let debug_line_index = read_transformed_index_source(temp.path(), "debug");
    for expected in [
        r#"Row.debugLine("entry/src/main/ets/pages/Index.ets(7:5)", "entry");"#,
        r#"Column.debugLine("entry/src/main/ets/pages/Index.ets(8:7)", "entry");"#,
        r#"Text.debugLine("entry/src/main/ets/pages/Index.ets(9:9)", "entry");"#,
    ] {
        assert!(
            debug_line_index.contains(expected),
            "expected `{expected}` in transformed Index.ts:\n{debug_line_index}"
        );
    }
    let debug_line_abc = fs::read(&abc_path).expect("read debug_line modules.abc");
    assert_ne!(
        debug_line_abc, baseline_abc,
        "enabling debug_line must regenerate modules.abc instead of reusing cached bytecode"
    );
    assert!(
        bytes_contain(&debug_line_abc, b"debugLine")
            && bytes_contain(&debug_line_abc, b"entry/src/main/ets/pages/Index.ets(7:5)"),
        "modules.abc must contain compiled debugLine call and location string"
    );
    assert_eq!(
        read_hap_entry_bytes(&hap_path, "ets/modules.abc"),
        debug_line_abc,
        "packaged HAP must contain regenerated debugLine modules.abc"
    );
    let enabled_task_inputs = fs::read_to_string(&task_inputs_path).expect("read .task_inputs");
    assert!(
        enabled_task_inputs.contains("#debugLine=true#"),
        "task inputs compile_env must record debugLine=true:\n{enabled_task_inputs}"
    );

    // 3. Repeating debug_line = true must hit both compile and package caches.
    let sentinel = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&abc_path)
        .expect("open abc for sentinel mtime")
        .set_modified(sentinel)
        .expect("set abc sentinel mtime");
    fs::File::options()
        .write(true)
        .open(&hap_path)
        .expect("open hap for sentinel mtime")
        .set_modified(sentinel)
        .expect("set hap sentinel mtime");
    run_build("debug", true, plugin.clone())
        .await
        .expect("repeated debug_line=true build");
    assert_eq!(recorder.take(), vec![Some(true)]);
    assert_eq!(
        fs::metadata(&abc_path).unwrap().modified().unwrap(),
        sentinel,
        "unchanged debug_line=true rebuild must hit compile cache"
    );
    assert_eq!(
        fs::metadata(&hap_path).unwrap().modified().unwrap(),
        sentinel,
        "unchanged debug_line=true rebuild must hit package cache"
    );

    // 4. Toggling back to debug_line = false must invalidate stale caches and restore baseline output.
    run_build("debug", false, plugin.clone())
        .await
        .expect("toggle back to debug_line=false build");
    assert_eq!(recorder.take(), vec![Some(false)]);
    let restored_index = read_transformed_index_source(temp.path(), "debug");
    assert!(
        !restored_index.contains(".debugLine("),
        "disabling debug_line must stop emitting debugLine:\n{restored_index}"
    );
    let restored_abc = fs::read(&abc_path).expect("read restored modules.abc");
    assert_eq!(
        restored_abc, baseline_abc,
        "toggling debug_line back off must restore original modules.abc without stale cache reuse"
    );
    assert_eq!(
        read_hap_entry_bytes(&hap_path, "ets/modules.abc"),
        baseline_abc,
        "packaged HAP must match baseline modules.abc after disabling debug_line"
    );

    // 5. Release mode + debug_line = true must also work (hvigor does not gate debugLine on debug mode).
    run_build("release", true, plugin)
        .await
        .expect("release debug_line=true build");
    assert_eq!(recorder.take(), vec![Some(true)]);
    let release_index = read_transformed_index_source(temp.path(), "release");
    assert!(
        release_index
            .contains(r#"Row.debugLine("entry/src/main/ets/pages/Index.ets(7:5)", "entry");"#),
        "release mode with debug_line=true must emit debugLine:\n{release_index}"
    );
    let release_abc = fs::read(&abc_path).expect("read release debug_line modules.abc");
    assert!(
        bytes_contain(&release_abc, b"entry/src/main/ets/pages/Index.ets(7:5)"),
        "release modules.abc must contain compiled debugLine location"
    );
}
