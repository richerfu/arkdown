//! Integration tests for custom `app.buildModeSet` modes (`--mode <custom>`).
//!
//! Protects GitHub issue #33 and upstream hvigor parity:
//! - Custom modes declared in `app.buildModeSet` build end-to-end for HAR and HAP.
//! - Option merging honors `app.buildModeSet[mode].buildOption` (`debuggable`,
//!   `arkOptions.buildProfileFields`, etc.), defaulting unbound custom modes to
//!   `debuggable: true` (`TargetTaskService.isDebug()`).
//! - Generated `BuildProfile.ets` uses the declared `BUILD_MODE_NAME` with effective
//!   `DEBUG`, while `module.json` `app.buildMode` is strictly `"debug"` or `"release"`.
//! - Alternating between modes isolates `esmodule/<mode>` and
//!   `bundle/<target>/<mode>/oxc-transform` caches without serving stale outputs.
//! - Undeclared modes fail with a diagnostic listing the available mode names.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use arkdown_build::request::BuildRequest;
use arkdown_build::BuildService;
use arkdown_ets_checker::{
    NativeCheckError, NativeOhSdkPluginHost, NativeOhSdkPluginRequest, NativeOhSdkPluginResponse,
};
use walkdir::WalkDir;

#[derive(Debug)]
struct NoopSdkPluginHost;

impl NativeOhSdkPluginHost for NoopSdkPluginHost {
    fn invoke_batch(
        &self,
        requests: Vec<NativeOhSdkPluginRequest>,
    ) -> Result<Vec<NativeOhSdkPluginResponse>, NativeCheckError> {
        Ok(vec![NativeOhSdkPluginResponse::default(); requests.len()])
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn copy_fixture(source: &Path, destination: &Path) {
    for entry in WalkDir::new(source).into_iter().filter_entry(|entry| {
        let name = entry.file_name().to_string_lossy();
        !matches!(name.as_ref(), "build" | ".hvigor" | "oh_modules")
    }) {
        let entry = entry.expect("walk fixture");
        let relative = entry
            .path()
            .strip_prefix(source)
            .expect("strip fixture prefix");
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            continue;
        }
        let target = destination.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target).expect("create fixture dir");
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).expect("create parent dir");
            }
            fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

fn read_har_entries(har_path: &Path) -> BTreeMap<String, String> {
    let extracted = tempfile::tempdir().expect("tempdir for HAR extraction");
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(har_path)
        .arg("-C")
        .arg(extracted.path())
        .status()
        .expect("invoke tar to inspect generated .har");
    assert!(
        status.success(),
        "tar failed to extract {}: {status}",
        har_path.display()
    );
    let mut entries = BTreeMap::new();
    for entry in WalkDir::new(extracted.path()) {
        let entry = entry.expect("walk extracted .har");
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = arkdown_path::ArtifactPathSerializer::rel_to_slash(
            entry
                .path()
                .strip_prefix(extracted.path())
                .expect("strip extract root"),
        );
        if let Ok(content) = fs::read_to_string(entry.path()) {
            entries.insert(relative, content);
        }
    }
    entries
}

fn read_zip_text(archive_path: &Path, entry_name: &str) -> String {
    let file = fs::File::open(archive_path).expect("open generated .hap");
    let mut archive = zip::ZipArchive::new(file).expect("parse .hap zip");
    let mut entry = archive.by_name(entry_name).unwrap_or_else(|error| {
        panic!(
            "missing '{entry_name}' in {}: {error}",
            archive_path.display()
        )
    });
    let mut content = String::new();
    entry
        .read_to_string(&mut content)
        .expect("read zip text entry");
    content
}

fn har_request(project: &Path, mode: &str) -> BuildRequest {
    BuildRequest {
        target: "har".to_string(),
        mode: mode.to_string(),
        project: Some(project.to_path_buf()),
        cache: true,
        skip_checker: true,
        sdk_plugin_host: Some(Arc::new(NoopSdkPluginHost)),
        ..Default::default()
    }
}

fn hap_request(project: &Path, mode: &str) -> BuildRequest {
    BuildRequest {
        target: "hap".to_string(),
        mode: mode.to_string(),
        project: Some(project.to_path_buf()),
        cache: true,
        skip_checker: true,
        sdk_plugin_host: Some(Arc::new(NoopSdkPluginHost)),
        ..Default::default()
    }
}

fn read_normalized_text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .replace("\r\n", "\n")
}

fn is_sdk_missing(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains("OpenHarmony SDK not found")
}

#[tokio::test]
async fn minimal_har_custom_staging_mode_without_build_option_defaults_to_debug() {
    let temp = tempfile::tempdir().expect("tempdir");
    copy_fixture(&repo_root().join("tests/fixtures/minimal-har"), temp.path());

    // Exact issue #33 scenario: rename `release` in `app.buildModeSet` to `staging`.
    let profile_path = temp.path().join("build-profile.json5");
    let profile = read_normalized_text(&profile_path);
    assert!(profile.contains(r#"name: "release""#));
    fs::write(
        &profile_path,
        profile.replace(r#"name: "release""#, r#"name: "staging""#),
    )
    .expect("rewrite buildModeSet with staging");

    let output = match BuildService::new(har_request(temp.path(), "staging"))
        .execute()
        .await
    {
        Ok(output) => output,
        Err(error) if is_sdk_missing(&error) => return,
        Err(error) => panic!("staging HAR build failed: {error:#}"),
    };

    let har_path = output
        .artifact_paths
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("har"))
        .expect("HAR artifact emitted");
    let entries = read_har_entries(har_path);
    let build_profile = entries
        .get("package/BuildProfile.ets")
        .expect("package/BuildProfile.ets inside .har");
    assert!(
        build_profile.contains("export const BUILD_MODE_NAME = 'staging';"),
        "BuildProfile.ets:\n{build_profile}"
    );
    assert!(
        build_profile.contains("export const DEBUG = true;"),
        "unbound custom mode without debuggable must default to DEBUG = true:\n{build_profile}"
    );
}

#[tokio::test]
async fn minimal_har_custom_staging_mode_merges_options_and_switches_cleanly_with_debug() {
    let temp = tempfile::tempdir().expect("tempdir");
    copy_fixture(&repo_root().join("tests/fixtures/minimal-har"), temp.path());

    let profile_path = temp.path().join("build-profile.json5");
    let profile = read_normalized_text(&profile_path);
    let staging_profile = profile.replace(
        r#"      {
        name: "release"
      }"#,
        r#"      {
        name: "staging",
        buildOption: {
          debuggable: false,
          arkOptions: {
            buildProfileFields: {
              DEPLOY_ENV: "staging"
            }
          }
        }
      }"#,
    );
    assert_ne!(staging_profile, profile, "failed to inject staging mode");
    fs::write(&profile_path, staging_profile).expect("write staging build-profile.json5");

    // 1. Build in custom `staging` mode (`debuggable: false`).
    let staging_output = match BuildService::new(har_request(temp.path(), "staging"))
        .execute()
        .await
    {
        Ok(output) => output,
        Err(error) if is_sdk_missing(&error) => return,
        Err(error) => panic!("staging HAR build failed: {error:#}"),
    };
    let har_path = staging_output
        .artifact_paths
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("har"))
        .expect("staging HAR emitted");
    let staging_entries = read_har_entries(har_path);
    let staging_bp = staging_entries
        .get("package/BuildProfile.ets")
        .expect("staging BuildProfile.ets");
    assert!(staging_bp.contains("export const BUILD_MODE_NAME = 'staging';"));
    assert!(staging_bp.contains("export const DEBUG = false;"));
    assert!(staging_bp.contains("export const DEPLOY_ENV = 'staging';"));

    // 2. Switch to `debug` mode in the same workspace.
    let debug_output = BuildService::new(har_request(temp.path(), "debug"))
        .execute()
        .await
        .expect("debug HAR build after staging");
    let debug_har = debug_output
        .artifact_paths
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("har"))
        .expect("debug HAR emitted");
    let debug_entries = read_har_entries(debug_har);
    let debug_bp = debug_entries
        .get("package/BuildProfile.ets")
        .expect("debug BuildProfile.ets");
    assert!(debug_bp.contains("export const BUILD_MODE_NAME = 'debug';"));
    assert!(debug_bp.contains("export const DEBUG = true;"));
    assert!(
        !debug_bp.contains("DEPLOY_ENV"),
        "debug mode must not inherit staging buildProfileFields:\n{debug_bp}"
    );

    // 3. Switch back to `staging` mode; caches must not serve stale debug outputs.
    let staging_again = BuildService::new(har_request(temp.path(), "staging"))
        .execute()
        .await
        .expect("second staging HAR build");
    let staging_har_again = staging_again
        .artifact_paths
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("har"))
        .expect("second staging HAR emitted");
    let staging_entries_again = read_har_entries(staging_har_again);
    let staging_bp_again = staging_entries_again
        .get("package/BuildProfile.ets")
        .expect("second staging BuildProfile.ets");
    assert!(staging_bp_again.contains("export const BUILD_MODE_NAME = 'staging';"));
    assert!(staging_bp_again.contains("export const DEBUG = false;"));
    assert!(staging_bp_again.contains("export const DEPLOY_ENV = 'staging';"));
}

#[tokio::test]
async fn minimal_hap_custom_staging_mode_isolates_compile_and_transform_caches() {
    let temp = tempfile::tempdir().expect("tempdir");
    copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path());
    fs::write(
        temp.path().join("oh-package.json5"),
        r#"{
  "modelVersion": "6.0.0",
  "description": "Isolated custom build mode HAP fixture.",
  "dependencies": {},
  "devDependencies": {}
}
"#,
    )
    .expect("strip unrelated devDependencies");

    let profile_path = temp.path().join("build-profile.json5");
    let profile = read_normalized_text(&profile_path);
    let updated = profile.replace(
        r#"        name: "release""#,
        r#"        name: "staging",
        buildOption: {
          debuggable: false,
          arkOptions: {
            buildProfileFields: {
              CHANNEL: "staging"
            }
          }
        }"#,
    );
    assert_ne!(
        updated, profile,
        "failed to inject staging mode in minimal-hap"
    );
    fs::write(&profile_path, updated).expect("write minimal-hap staging profile");

    let staging_out = match BuildService::new(hap_request(temp.path(), "staging"))
        .execute()
        .await
    {
        Ok(output) => output,
        Err(error) if is_sdk_missing(&error) => return,
        Err(error) => panic!("staging HAP build failed: {error:#}"),
    };
    let staging_hap = staging_out
        .artifact_paths
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("hap"))
        .expect("staging HAP emitted");
    let staging_module_json: serde_json::Value =
        serde_json::from_str(&read_zip_text(staging_hap, "module.json"))
            .expect("parse staging module.json");
    assert_eq!(
        staging_module_json["app"]["buildMode"], "release",
        "hvigor MergeProfile must emit 'release' (not raw custom mode name) when debuggable=false"
    );
    assert_eq!(staging_module_json["app"]["debug"], false);

    let generated_bp = fs::read_to_string(
        temp.path()
            .join("entry/build/default/generated/profile/default/BuildProfile.ets"),
    )
    .expect("read staging BuildProfile.ets");
    assert!(generated_bp.contains("export const BUILD_MODE_NAME = 'staging';"));
    assert!(generated_bp.contains("export const DEBUG = false;"));
    assert!(generated_bp.contains("export const CHANNEL = 'staging';"));

    // Build `debug` mode in the same workspace and verify isolated caches & updated module.json.
    let debug_out = BuildService::new(hap_request(temp.path(), "debug"))
        .execute()
        .await
        .expect("debug HAP build");
    let debug_hap = debug_out
        .artifact_paths
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("hap"))
        .expect("debug HAP emitted");
    let debug_module_json: serde_json::Value =
        serde_json::from_str(&read_zip_text(debug_hap, "module.json"))
            .expect("parse debug module.json");
    assert_eq!(debug_module_json["app"]["buildMode"], "debug");
    assert_eq!(debug_module_json["app"]["debug"], true);

    let cache_root = temp.path().join("entry/build/default/cache");
    assert!(
        cache_root
            .join("default/default@CompileArkTS/esmodule/staging")
            .is_dir(),
        "missing staging CompileArkTS cache directory"
    );
    assert!(
        cache_root
            .join("default/default@CompileArkTS/esmodule/debug")
            .is_dir(),
        "missing debug CompileArkTS cache directory"
    );
    assert!(
        cache_root
            .join("bundle/default/staging/oxc-transform")
            .is_dir(),
        "missing staging OXC transform cache directory"
    );
    assert!(
        cache_root
            .join("bundle/default/debug/oxc-transform")
            .is_dir(),
        "missing debug OXC transform cache directory"
    );

    // Switch back to `staging`: must regenerate release-like module.json & BuildProfile.ets.
    let staging_again = BuildService::new(hap_request(temp.path(), "staging"))
        .execute()
        .await
        .expect("second staging HAP build");
    let staging_hap_again = staging_again
        .artifact_paths
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("hap"))
        .expect("second staging HAP emitted");
    let staging_module_json_again: serde_json::Value =
        serde_json::from_str(&read_zip_text(staging_hap_again, "module.json"))
            .expect("parse second staging module.json");
    assert_eq!(staging_module_json_again["app"]["buildMode"], "release");
    assert_eq!(staging_module_json_again["app"]["debug"], false);
}

#[tokio::test]
async fn undeclared_build_mode_fails_with_available_mode_list() {
    let temp = tempfile::tempdir().expect("tempdir");
    copy_fixture(&repo_root().join("tests/fixtures/minimal-har"), temp.path());
    let profile_path = temp.path().join("build-profile.json5");
    let profile = read_normalized_text(&profile_path);
    fs::write(
        &profile_path,
        profile.replace(r#"name: "release""#, r#"name: "staging""#),
    )
    .expect("rewrite buildModeSet");

    let error = BuildService::new(har_request(temp.path(), "nonexistent"))
        .execute()
        .await
        .expect_err("undeclared mode must fail");
    let message = format!("{error:#}");
    assert!(message.contains("'nonexistent'"), "message: {message}");
    for expected in ["'debug'", "'staging'", "'release'", "'test'"] {
        assert!(
            message.contains(expected),
            "expected available mode {expected} in error: {message}"
        );
    }
}
