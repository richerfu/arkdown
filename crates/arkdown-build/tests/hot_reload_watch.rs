//! End-to-end Hot Reload watcher regression tests for GitHub issue #36.
//!
//! Exercises the real `BuildService` + `WatchStage` + `SessionWatcher` +
//! `BundleRuntime` + `ProjectSemanticRuntime` + `HotReloadProcessor` pipeline
//! against copied `tests/fixtures/minimal-hap` projects.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use arkdown_build::request::{BuildAction, BuildRequest};
use arkdown_build::BuildService;
use arkdown_ets_checker::{
    NativeCheckError, NativeOhSdkPluginHost, NativeOhSdkPluginRequest, NativeOhSdkPluginResponse,
};
use serde_json::{json, Value};
use tracing::field::{Field, Visit};
use tracing::Subscriber;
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

struct LogCaptureSubscriber {
    logs: Arc<Mutex<Vec<String>>>,
}

#[derive(Default)]
struct MessageVisitor {
    parts: Vec<String>,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.parts.push(format!("{}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.parts.push(format!("{}={value}", field.name()));
    }
}

impl Subscriber for LogCaptureSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let line = format!("[{}] {}", event.metadata().level(), visitor.parts.join(" "));
        if let Ok(mut guard) = self.logs.lock() {
            guard.push(line);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

fn captured_logs() -> &'static Arc<Mutex<Vec<String>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<String>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let _ = tracing::subscriber::set_global_default(LogCaptureSubscriber {
            logs: Arc::clone(&logs),
        });
        logs
    })
}

fn serial_watch_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn copy_minimal_hap(dest: &Path) {
    let source = repo_root().join("tests/fixtures/minimal-hap");
    for entry in WalkDir::new(&source).into_iter().filter_map(Result::ok) {
        let relative = entry.path().strip_prefix(&source).expect("relative path");
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = dest.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target).expect("create fixture dir");
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).expect("create fixture parent");
            }
            fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
    fs::write(
        dest.join("oh-package.json5"),
        r#"{
  "modelVersion": "6.0.0",
  "description": "Isolated hot-reload test fixture.",
  "dependencies": {},
  "devDependencies": {}
}
"#,
    )
    .expect("strip unrelated devDependencies");
}

fn write_hot_reload_build_config(project_root: &Path) {
    let config_path = project_root.join("entry/build/config/buildConfig.json");
    fs::create_dir_all(config_path.parent().expect("config dir")).expect("create config dir");
    fs::create_dir_all(project_root.join("entry/build/default/config/maps"))
        .expect("create oldMapFilePath dir");
    fs::write(
        &config_path,
        serde_json::to_vec_pretty(&json!({
            "patchConfig": {
                "mode": "hotReload",
                "oldMapFilePath": "entry/build/default/config/maps",
                "changedFileList": "entry/build/default/config/changed.json",
                "patchAbcPath": "entry/build/default/config/patch"
            }
        }))
        .expect("serialize buildConfig"),
    )
    .expect("write buildConfig.json");
}

fn hot_reload_request(project_root: &Path) -> BuildRequest {
    BuildRequest {
        action: BuildAction::HotReloadBuild,
        target: "hap".to_string(),
        mode: "debug".to_string(),
        module: Some("entry".to_string()),
        project: Some(project_root.to_path_buf()),
        sdk_plugin_host: Some(Arc::new(UnavailableSdkPluginHost)),
        ..BuildRequest::default()
    }
}

fn logs_since(start: usize) -> Vec<String> {
    captured_logs()
        .lock()
        .expect("lock logs")
        .iter()
        .skip(start)
        .cloned()
        .collect()
}

fn log_len() -> usize {
    captured_logs().lock().expect("lock logs").len()
}

async fn wait_until<T, F>(
    timeout: Duration,
    description: &str,
    handle: &mut tokio::task::JoinHandle<anyhow::Result<T>>,
    mut predicate: F,
) where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while !predicate() {
        if handle.is_finished() {
            let outcome = handle.await.map(|res| res.map(|_| ()));
            panic!(
                "build service exited before {description}: {outcome:?}\nrecent logs:\n{}",
                logs_since(0)
                    .into_iter()
                    .rev()
                    .take(40)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}; recent logs:\n{}",
            logs_since(0)
                .into_iter()
                .rev()
                .take(40)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<anyhow::Result<T>>>);

impl<T> AbortOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<anyhow::Result<T>>) -> Self {
        Self(Some(handle))
    }

    fn handle_mut(&mut self) -> &mut tokio::task::JoinHandle<anyhow::Result<T>> {
        self.0.as_mut().expect("active build service handle")
    }

    async fn shutdown(mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

fn read_json(path: &Path) -> Value {
    let bytes = fs::read(path).expect("read json file");
    serde_json::from_slice(&bytes).expect("parse json file")
}

fn source_map_contains_index(value: &Value) -> bool {
    let expected_source = Path::new("pages").join("Index.ets");
    value.as_object().is_some_and(|map| {
        map.iter().any(|(key, entry)| {
            let key_matches = key.ends_with("pages/Index.ts") || key.ends_with("pages/Index.ets");
            let source_matches =
                entry
                    .get("sources")
                    .and_then(Value::as_array)
                    .is_some_and(|sources| {
                        sources
                            .iter()
                            .filter_map(Value::as_str)
                            .any(|src| Path::new(src).ends_with(&expected_source))
                    });
            key_matches && source_matches
        })
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_reload_handles_atomic_save_split_batch_temp_and_direct_overwrite() {
    let _guard = serial_watch_test_lock().lock().await;
    let _ = captured_logs();

    let temp = tempfile::tempdir().expect("tempdir");
    copy_minimal_hap(temp.path());
    write_hot_reload_build_config(temp.path());

    let index = temp.path().join("entry/src/main/ets/pages/Index.ets");
    let original = fs::read_to_string(&index).expect("read Index.ets");
    let symbol_map = temp
        .path()
        .join("entry/build/default/config/maps/symbolMap.map");
    let changed_json = temp.path().join("entry/build/default/config/changed.json");
    let patch_abc = temp
        .path()
        .join("entry/build/default/config/patch/modules.abc");
    let patch_map = temp
        .path()
        .join("entry/build/default/config/patch/sourceMaps.map");

    let start_log = log_len();
    let request = hot_reload_request(temp.path());
    let mut handle = AbortOnDrop::new(tokio::spawn(async move {
        BuildService::new(request).execute().await
    }));

    wait_until(
        Duration::from_secs(60),
        "initial hot reload build and session-watcher start",
        handle.handle_mut(),
        || {
            symbol_map.is_file()
                && changed_json.is_file()
                && logs_since(start_log)
                    .iter()
                    .any(|line| line.contains("session-watcher started"))
        },
    )
    .await;
    assert_eq!(
        read_json(&changed_json),
        json!({ "modifiedFiles": [], "removedFiles": [] })
    );
    // Allow OS watcher registration to settle before the first edit.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 1. Same-batch atomic replace (exact issue #36 reproduction).
    let atomic_log = log_len();
    let atomic_temp = index.with_file_name(".!1234!Index.ets");
    fs::write(
        &atomic_temp,
        original.replace("Hello World", "Atomic Save 1"),
    )
    .expect("write atomic temp");
    fs::rename(&atomic_temp, &index).expect("atomic replace Index.ets");

    wait_until(
        Duration::from_secs(45),
        "atomic replace patch modules.abc and sourceMaps.map",
        handle.handle_mut(),
        || patch_abc.is_file() && patch_map.is_file(),
    )
    .await;
    let first_abc = fs::read(&patch_abc).expect("read first patch abc");
    assert!(!first_abc.is_empty());
    let first_map = read_json(&patch_map);
    assert!(
        source_map_contains_index(&first_map),
        "patch sourceMaps.map must contain Index.ets; got {first_map}"
    );
    assert_eq!(
        read_json(&changed_json),
        json!({
            "modifiedFiles": [Path::new("pages").join("Index.ets").to_string_lossy()],
            "removedFiles": []
        })
    );
    let atomic_logs = logs_since(atomic_log).join("\n");
    assert!(
        !atomic_logs.contains("UNRESOLVED_ENTRY") && !atomic_logs.contains("watch rebuild failed"),
        "atomic save must not fail; logs:\n{atomic_logs}"
    );

    // 2. Split-batch temp file: temp exists longer than debounce window, then replaces Index.ets.
    let split_log = log_len();
    let split_temp = index.with_file_name(".!9999!Index.ets");
    fs::write(
        &split_temp,
        original.replace("Hello World", "Split Atomic 2"),
    )
    .expect("write split-batch temp");
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(
        read_json(&changed_json)["removedFiles"],
        json!([]),
        "unreferenced temp file must not pollute changed.json"
    );
    fs::rename(&split_temp, &index).expect("rename split-batch temp over Index.ets");

    wait_until(
        Duration::from_secs(45),
        "split-batch atomic replace patch update",
        handle.handle_mut(),
        || fs::read(&patch_abc).is_ok_and(|bytes| !bytes.is_empty() && bytes != first_abc),
    )
    .await;
    let second_abc = fs::read(&patch_abc).expect("read second patch abc");
    assert_eq!(
        read_json(&changed_json),
        json!({
            "modifiedFiles": [Path::new("pages").join("Index.ets").to_string_lossy()],
            "removedFiles": []
        })
    );
    let split_logs = logs_since(split_log).join("\n");
    assert!(
        !split_logs.contains("UNRESOLVED_ENTRY") && !split_logs.contains("watch rebuild failed"),
        "split-batch atomic save must not fail; logs:\n{split_logs}"
    );

    // 3. Direct overwrite on Index.ets.
    let direct_log = log_len();
    fs::write(
        &index,
        original.replace("Hello World", "Direct Overwrite 3"),
    )
    .expect("direct overwrite Index.ets");

    wait_until(
        Duration::from_secs(45),
        "direct overwrite patch update",
        handle.handle_mut(),
        || fs::read(&patch_abc).is_ok_and(|bytes| !bytes.is_empty() && bytes != second_abc),
    )
    .await;
    assert_eq!(
        read_json(&changed_json),
        json!({
            "modifiedFiles": [Path::new("pages").join("Index.ets").to_string_lossy()],
            "removedFiles": []
        })
    );
    let third_map = read_json(&patch_map);
    assert!(
        source_map_contains_index(&third_map),
        "direct overwrite sourceMaps.map must contain Index.ets; got {third_map}"
    );
    let direct_logs = logs_since(direct_log).join("\n");
    assert!(
        !direct_logs.contains("UNRESOLVED_ENTRY") && !direct_logs.contains("watch rebuild failed"),
        "direct overwrite must not fail; logs:\n{direct_logs}"
    );

    handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_reload_preserves_genuine_deletion_of_compiled_source_and_recovers() {
    let _guard = serial_watch_test_lock().lock().await;
    let _ = captured_logs();

    let temp = tempfile::tempdir().expect("tempdir");
    copy_minimal_hap(temp.path());
    write_hot_reload_build_config(temp.path());

    let pages = temp.path().join("entry/src/main/ets/pages");
    let helper = pages.join("Helper.ets");
    let index = pages.join("Index.ets");
    fs::write(&helper, "export const LABEL: string = \"FromHelper\";\n").expect("write Helper.ets");
    fs::write(
        &index,
        r#"import { LABEL } from './Helper';

@Entry
@Component
struct Index {
  @State message: string = LABEL;

  build() {
    Row() {
      Column() {
        Text(this.message)
          .fontSize(50)
          .fontWeight(FontWeight.Bold)
      }.width("100%")
    }.height("100%");
  }
}
"#,
    )
    .expect("write Index.ets importing Helper");

    let symbol_map = temp
        .path()
        .join("entry/build/default/config/maps/symbolMap.map");
    let changed_json = temp.path().join("entry/build/default/config/changed.json");
    let patch_abc = temp
        .path()
        .join("entry/build/default/config/patch/modules.abc");
    let patch_map = temp
        .path()
        .join("entry/build/default/config/patch/sourceMaps.map");

    let start_log = log_len();
    let request = hot_reload_request(temp.path());
    let mut handle = AbortOnDrop::new(tokio::spawn(async move {
        BuildService::new(request).execute().await
    }));

    wait_until(
        Duration::from_secs(60),
        "initial hot reload build with Helper.ets",
        handle.handle_mut(),
        || {
            symbol_map.is_file()
                && logs_since(start_log)
                    .iter()
                    .any(|line| line.contains("session-watcher started"))
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 1. Genuinely delete compiled Helper.ets while Index.ets still imports it.
    let delete_log = log_len();
    fs::remove_file(&helper).expect("delete Helper.ets");

    wait_until(
        Duration::from_secs(45),
        "genuine deletion failure diagnostic",
        handle.handle_mut(),
        || {
            logs_since(delete_log)
                .iter()
                .any(|line| line.contains("watch rebuild failed"))
        },
    )
    .await;
    assert_eq!(
        read_json(&changed_json)["removedFiles"],
        json!([Path::new("pages").join("Helper.ets").to_string_lossy()]),
        "genuinely deleting an existing compiled source must record it in removedFiles"
    );
    let delete_logs = logs_since(delete_log).join("\n");
    assert!(
        !delete_logs.contains("UNRESOLVED_ENTRY"),
        "deleting a compiled dependency must report a broken import, not UNRESOLVED_ENTRY:\n{delete_logs}"
    );

    // 2. Remove the broken import from Index.ets via atomic replace; hot reload
    //    must recover via full graph rescan and emit a valid patch.
    let recover_log = log_len();
    let temp_index = index.with_file_name(".!5678!Index.ets");
    fs::write(
        &temp_index,
        r#"@Entry
@Component
struct Index {
  @State message: string = "Recovered Without Helper";

  build() {
    Row() {
      Column() {
        Text(this.message)
          .fontSize(50)
          .fontWeight(FontWeight.Bold)
      }.width("100%")
    }.height("100%");
  }
}
"#,
    )
    .expect("write recovered temp Index.ets");
    fs::rename(&temp_index, &index).expect("atomic replace recovered Index.ets");

    wait_until(
        Duration::from_secs(45),
        "recovery patch modules.abc and sourceMaps.map",
        handle.handle_mut(),
        || patch_abc.is_file() && patch_map.is_file(),
    )
    .await;
    assert!(!fs::read(&patch_abc).expect("read recovered abc").is_empty());
    assert_eq!(
        read_json(&changed_json),
        json!({
            "modifiedFiles": [Path::new("pages").join("Index.ets").to_string_lossy()],
            "removedFiles": []
        })
    );
    let recover_logs = logs_since(recover_log).join("\n");
    assert!(
        !recover_logs.contains("UNRESOLVED_ENTRY")
            && !recover_logs.contains("watch rebuild failed"),
        "recovery after genuine deletion must succeed; logs:\n{recover_logs}"
    );

    handle.shutdown().await;
}
