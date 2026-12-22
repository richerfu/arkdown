//! End-to-end acceptance tests for per-build signing policy (`--no-sign`,
//! `--sign`, and default `auto`) across HAP, HSP, HAR, and APP (sub-packages).

#![recursion_limit = "256"]

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use arkdown_build::coordinator::{ArtifactSigningStatus, BuildArtifactKind};
use arkdown_build::request::{BuildRequest, SigningPolicy};
use arkdown_build::BuildService;
use arkdown_ets_checker::{
    NativeCheckError, NativeOhSdkPluginHost, NativeOhSdkPluginRequest, NativeOhSdkPluginResponse,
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

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn copy_fixture(src: &Path, dst: &Path) -> std::io::Result<()> {
    for entry in WalkDir::new(src) {
        let entry = entry?;
        let rel = entry.path().strip_prefix(src).expect("relative path");
        if rel.components().any(|component| {
            matches!(
                component,
                Component::Normal(name) if name == "build" || name == ".hvigor"
            )
        }) {
            continue;
        }
        let target = dst.join(rel);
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

fn write_clean_oh_package(project: &Path) {
    fs::write(
        project.join("oh-package.json5"),
        r#"{"modelVersion":"6.0.0","dependencies":{},"devDependencies":{}}"#,
    )
    .expect("write oh-package.json5");
}

fn write_missing_cert_build_profile(
    project: &Path,
    modules_json: &str,
    app_with_signed_pkg: bool,
    artifact_name: Option<&str>,
) {
    let output_field = artifact_name
        .map(|name| format!(r#", "output": {{ "artifactName": "{name}" }}"#))
        .unwrap_or_default();
    let profile = format!(
        r#"{{
  "app": {{
    "signingConfigs": [
      {{
        "name": "default",
        "type": "HarmonyOS",
        "material": {{
          "certpath": "./SignFile/missing.cer",
          "keyAlias": "debugKey",
          "keyPassword": "00000000000000000000000000000000",
          "profile": "./SignFile/missing.p7b",
          "signAlg": "SHA256withECDSA",
          "storeFile": "./SignFile/missing.p12",
          "storePassword": "00000000000000000000000000000000"
        }}
      }}
    ],
    "products": [
      {{
        "name": "default",
        "signingConfig": "default",
        "targetSdkVersion": "5.0.5(17)",
        "compatibleSdkVersion": "5.0.5(17)",
        "runtimeOS": "HarmonyOS"{output_field},
        "buildOption": {{
          "strictMode": {{
            "caseSensitiveCheck": false,
            "useNormalizedOHMUrl": false
          }},
          "packOptions": {{
            "appWithSignedPkg": {app_with_signed_pkg}
          }}
        }}
      }}
    ],
    "buildModeSet": [
      {{ "name": "debug" }},
      {{ "name": "release" }}
    ]
  }},
  "modules": {modules_json}
}}"#
    );
    fs::write(project.join("build-profile.json5"), profile).expect("write build-profile.json5");
}

fn prepare_hap_hsp_app_project(root: &Path) {
    copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), root).expect("copy minimal-hap");
    let shared_root = root.join("shared");
    copy_fixture(
        &repo_root().join("tests/fixtures/minimal-hsp/entry"),
        &shared_root,
    )
    .expect("copy minimal-hsp module");

    // Rename copied HSP module from `entry` to `shared` so entry HAP + shared HSP coexist.
    let shared_module_json = shared_root.join("src/main/module.json5");
    let module_text = fs::read_to_string(&shared_module_json).expect("read shared module.json5");
    fs::write(
        &shared_module_json,
        module_text.replace(r#"name: "entry""#, r#"name: "shared""#),
    )
    .expect("rename shared module.json5");

    let shared_oh_package = shared_root.join("oh-package.json5");
    if shared_oh_package.is_file() {
        let pkg_text = fs::read_to_string(&shared_oh_package).expect("read shared oh-package");
        fs::write(
            &shared_oh_package,
            pkg_text.replace(r#""name": "entry""#, r#""name": "shared""#),
        )
        .expect("rename shared oh-package");
    }

    write_clean_oh_package(root);
    write_missing_cert_build_profile(
        root,
        r#"[
    {
      "name": "shared",
      "srcPath": "./shared",
      "targets": [{ "name": "default", "applyToProducts": ["default"] }]
    },
    {
      "name": "entry",
      "srcPath": "./entry",
      "targets": [{ "name": "default", "applyToProducts": ["default"] }]
    }
  ]"#,
        true,
        None,
    );
}

#[tokio::test]
async fn installer_mode_requires_signed_modules_and_rejects_conflicting_project_options() {
    let temp = tempfile::tempdir().unwrap();
    prepare_hap_hsp_app_project(temp.path());
    let path = temp.path().join("build-profile.json5");
    let mut profile: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    profile["app"]["products"][0]["buildOption"]["packOptions"] = serde_json::json!({
        "installerMode": true,
        "fastBuildApp": false,
        "buildAppSkipSignHap": false,
        "appWithSignedPkg": false
    });
    let request = || BuildRequest {
        project: Some(temp.path().to_path_buf()),
        target: "app".into(),
        mode: "debug".into(),
        sdk_plugin_host: sdk_plugin_host(),
        ..Default::default()
    };
    let reject = async |config: &serde_json::Value, request: BuildRequest, expected: &str| {
        fs::write(&path, serde_json::to_vec(config).unwrap()).unwrap();
        let error = BuildService::new(request).execute().await.unwrap_err();
        assert!(
            format!("{error:#}").contains(expected),
            "expected {expected}, got {error:#}"
        );
    };
    reject(
        &profile,
        BuildRequest {
            signing_policy: SigningPolicy::Skip,
            ..request()
        },
        "ARKDOWN_SIGNING_POLICY_CONFLICT",
    )
    .await;
    reject(&profile, request(), "ARKDOWN_SIGNING_MATERIAL_INVALID").await;
    reject(
        &profile,
        BuildRequest {
            fast_build_app: true,
            ..request()
        },
        "fastBuildApp",
    )
    .await;
    reject(
        &profile,
        BuildRequest {
            align_device_types: vec!["phone".into()],
            ..request()
        },
        "ohos.align.deviceTypes",
    )
    .await;
    profile["app"]["signingConfigs"] = serde_json::json!([]);
    reject(
        &profile,
        request(),
        "installerMode requires a valid signingConfig",
    )
    .await;
    for option in ["fastBuildApp", "buildAppSkipSignHap", "appWithSignedPkg"] {
        let mut conflict = profile.clone();
        conflict["app"]["products"][0]["buildOption"]["packOptions"][option] = true.into();
        reject(&conflict, request(), option).await;
    }
    let settings = temp.path().join("hvigor/hvigor-config.json5");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    for (properties, expected) in [
        (
            serde_json::json!({"enableSignTask": false}),
            "enableSignTask",
        ),
        (
            serde_json::json!({"ohos.align.deviceTypes": "2in1"}),
            "ohos.align.deviceTypes",
        ),
    ] {
        fs::write(
            &settings,
            serde_json::to_vec(&serde_json::json!({"properties": properties})).unwrap(),
        )
        .unwrap();
        reject(&profile, request(), expected).await;
    }
    fs::remove_file(settings).unwrap();
    profile["app"]["products"][0]["runtimeOS"] = "OpenHarmony".into();
    reject(
        &profile,
        request(),
        "installerMode requires runtimeOS HarmonyOS",
    )
    .await;
    assert!(!temp.path().join("build/outputs/default").exists());
}

#[tokio::test]
async fn no_sign_skips_signing_without_touching_missing_certs_and_cleans_stale_outputs_for_hap_hsp_and_app(
) {
    // 1. HAP with missing certificates and pre-planted stale signed artifact.
    {
        let temp = tempfile::tempdir().expect("hap tempdir");
        copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path())
            .expect("copy minimal-hap");
        write_clean_oh_package(temp.path());
        write_missing_cert_build_profile(
            temp.path(),
            r#"[{"name":"entry","srcPath":"./entry","targets":[{"name":"default","applyToProducts":["default"]}]}]"#,
            false,
            None,
        );

        let stale_signed = temp
            .path()
            .join("entry/build/default/outputs/default/entry-default-signed.hap");
        fs::create_dir_all(stale_signed.parent().unwrap()).unwrap();
        fs::write(&stale_signed, b"stale signed hap").unwrap();

        let output = BuildService::new(BuildRequest {
            project: Some(temp.path().to_path_buf()),
            target: "hap".into(),
            mode: "debug".into(),
            signing_policy: SigningPolicy::Skip,
            cache: false,
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .expect("--no-sign HAP build must succeed when configured certificates are missing");

        assert!(
            !stale_signed.exists(),
            "stale signed HAP must be removed when signing is skipped"
        );
        let unsigned_hap = temp
            .path()
            .join("entry/build/default/outputs/default/entry-default-unsigned.hap");
        assert!(unsigned_hap.is_file(), "unsigned HAP must be produced");
        assert_eq!(output.signing_policy, SigningPolicy::Skip);
        assert!(!output.has_signed_artifacts());
        let records = output.all_artifact_records();
        assert!(records.iter().any(|record| {
            record.path.ends_with("entry-default-unsigned.hap")
                && record.kind == BuildArtifactKind::Hap
                && record.signing == ArtifactSigningStatus::Unsigned
                && record.primary
        }));
        assert!(records
            .iter()
            .all(|record| record.signing != ArtifactSigningStatus::Signed));

        let metadata_path = temp
            .path()
            .join("entry/build/default/intermediates/hap_metadata/default/output_metadata.json");
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&metadata_path).expect("read hap output_metadata"))
                .expect("parse hap output_metadata");
        assert_eq!(metadata[0]["isSigned"], false);
        assert_eq!(metadata[0]["hapName"], "entry-default-unsigned.hap");
    }

    // 2. HSP with missing certificates and pre-planted stale signed artifact.
    {
        let temp = tempfile::tempdir().expect("hsp tempdir");
        copy_fixture(&repo_root().join("tests/fixtures/minimal-hsp"), temp.path())
            .expect("copy minimal-hsp");
        write_clean_oh_package(temp.path());
        write_missing_cert_build_profile(
            temp.path(),
            r#"[{"name":"entry","srcPath":"./entry","targets":[{"name":"default","applyToProducts":["default"]}]}]"#,
            false,
            None,
        );

        let stale_signed = temp
            .path()
            .join("entry/build/default/outputs/default/entry-default-signed.hsp");
        fs::create_dir_all(stale_signed.parent().unwrap()).unwrap();
        fs::write(&stale_signed, b"stale signed hsp").unwrap();

        let output = BuildService::new(BuildRequest {
            project: Some(temp.path().to_path_buf()),
            target: "hsp".into(),
            mode: "debug".into(),
            signing_policy: SigningPolicy::Skip,
            cache: false,
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .expect("--no-sign HSP build must succeed when configured certificates are missing");

        assert!(
            !stale_signed.exists(),
            "stale signed HSP must be removed when signing is skipped"
        );
        assert_eq!(output.signing_policy, SigningPolicy::Skip);
        assert!(!output.has_signed_artifacts());
        let records = output.all_artifact_records();
        assert!(records.iter().any(|record| {
            record.path.ends_with("entry-default-unsigned.hsp")
                && record.kind == BuildArtifactKind::Hsp
                && record.signing == ArtifactSigningStatus::Unsigned
                && record.primary
        }));
        assert!(records.iter().any(|record| {
            record.path.ends_with("entry.har")
                && record.kind == BuildArtifactKind::Har
                && record.signing == ArtifactSigningStatus::Unsigned
                && !record.primary
        }));

        let metadata_path = temp
            .path()
            .join("entry/build/default/intermediates/hsp_metadata/default/output_metadata.json");
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&metadata_path).expect("read hsp output_metadata"))
                .expect("parse hsp output_metadata");
        assert_eq!(metadata[0]["isSigned"], false);
        assert_eq!(metadata[0]["hspName"], "entry-default-unsigned.hsp");
    }

    // 3. Multi-module APP (HAP + HSP + appWithSignedPkg=true) with missing certs and stale signed outputs.
    {
        let temp = tempfile::tempdir().expect("app tempdir");
        prepare_hap_hsp_app_project(temp.path());

        let project_name = temp
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .expect("temp project name")
            .to_string();
        let stale_outputs = [
            temp.path()
                .join("entry/build/default/outputs/default/entry-default-signed.hap"),
            temp.path()
                .join("shared/build/default/outputs/default/shared-default-signed.hsp"),
            temp.path().join(format!(
                "build/outputs/default/{project_name}-default-signed.app"
            )),
            temp.path().join(format!(
                "build/outputs/default/{project_name}-default-all-unsigned.app"
            )),
            temp.path().join(format!(
                "build/outputs/default/{project_name}-default-all-signed.app"
            )),
        ];
        for stale in &stale_outputs {
            fs::create_dir_all(stale.parent().unwrap()).unwrap();
            fs::write(stale, b"stale signed artifact").unwrap();
        }

        let output = BuildService::new(BuildRequest {
            project: Some(temp.path().to_path_buf()),
            target: "app".into(),
            mode: "debug".into(),
            signing_policy: SigningPolicy::Skip,
            cache: false,
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .expect("--no-sign APP build must succeed when configured certificates are missing");

        for stale in &stale_outputs {
            assert!(
                !stale.exists(),
                "stale signed output must be deleted: {}",
                stale.display()
            );
        }

        assert_eq!(output.signing_policy, SigningPolicy::Skip);
        assert!(!output.has_signed_artifacts());
        let records = output.all_artifact_records();
        assert!(records.iter().any(|record| {
            record
                .path
                .ends_with(format!("{project_name}-default-unsigned.app"))
                && record.kind == BuildArtifactKind::App
                && record.signing == ArtifactSigningStatus::Unsigned
                && record.primary
        }));
        assert!(records.iter().any(|record| {
            record.path.ends_with("entry-default-unsigned.hap")
                && record.kind == BuildArtifactKind::Hap
                && record.signing == ArtifactSigningStatus::Unsigned
                && !record.primary
        }));
        assert!(records.iter().any(|record| {
            record.path.ends_with("shared-default-unsigned.hsp")
                && record.kind == BuildArtifactKind::Hsp
                && record.signing == ArtifactSigningStatus::Unsigned
                && !record.primary
        }));
        assert!(records
            .iter()
            .all(|record| record.signing != ArtifactSigningStatus::Signed));
    }

    // 4. Custom module target `output.artifactName` (`my-custom-pkg.hap` has no
    //    `-signed` suffix): `--no-sign` must still delete the stale signed
    //    archive and mark the unsigned archive explicitly as Unsigned.
    {
        let temp = tempfile::tempdir().expect("custom-artifact-name tempdir");
        copy_fixture(&repo_root().join("tests/fixtures/minimal-hap"), temp.path())
            .expect("copy minimal-hap");
        write_clean_oh_package(temp.path());
        write_missing_cert_build_profile(
            temp.path(),
            r#"[{"name":"entry","srcPath":"./entry","targets":[{"name":"default","applyToProducts":["default"]}]}]"#,
            false,
            None,
        );
        let entry_profile_path = temp.path().join("entry/build-profile.json5");
        let entry_profile = fs::read_to_string(&entry_profile_path).expect("read entry profile");
        fs::write(
            &entry_profile_path,
            entry_profile.replace(
                r#""name": "default""#,
                r#""name": "default", "output": { "artifactName": "my-custom-pkg" }"#,
            ),
        )
        .expect("write custom artifactName to entry build-profile.json5");

        let stale_signed = temp
            .path()
            .join("entry/build/default/outputs/default/my-custom-pkg.hap");
        fs::create_dir_all(stale_signed.parent().unwrap()).unwrap();
        fs::write(&stale_signed, b"stale custom signed hap").unwrap();

        let output = BuildService::new(BuildRequest {
            project: Some(temp.path().to_path_buf()),
            target: "hap".into(),
            mode: "debug".into(),
            signing_policy: SigningPolicy::Skip,
            cache: false,
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .expect("--no-sign with custom artifactName must succeed without touching certs");

        assert!(
            !stale_signed.exists(),
            "stale custom-named signed HAP must be deleted when signing is skipped"
        );
        assert!(!output.has_signed_artifacts());
        assert!(output.all_artifact_records().iter().any(|record| {
            record.path.ends_with("my-custom-pkg-unsigned.hap")
                && record.kind == BuildArtifactKind::Hap
                && record.signing == ArtifactSigningStatus::Unsigned
                && record.primary
        }));
    }
}

#[tokio::test]
async fn require_sign_fails_explicitly_and_default_auto_behavior_is_preserved() {
    // 1. Configured product with missing certificates:
    //    - `--sign` fails explicitly for HAP, HSP, and APP.
    //    - Default `Auto` still attempts signing and fails (preserving default behavior).
    {
        let app_temp = tempfile::tempdir().expect("missing-cert app tempdir");
        prepare_hap_hsp_app_project(app_temp.path());

        for target in ["hap", "hsp", "app"] {
            let err = BuildService::new(BuildRequest {
                project: Some(app_temp.path().to_path_buf()),
                target: target.into(),
                mode: "debug".into(),
                signing_policy: SigningPolicy::Require,
                cache: false,
                sdk_plugin_host: sdk_plugin_host(),
                ..Default::default()
            })
            .execute()
            .await
            .expect_err("--sign with missing certs must fail explicitly");
            let message = format!("{err:#}");
            assert!(
                message.contains("ARKDOWN_SIGNING_MATERIAL_INVALID"),
                "target={target}: {message}"
            );
        }

        let auto_err = BuildService::new(BuildRequest {
            project: Some(app_temp.path().to_path_buf()),
            target: "hap".into(),
            mode: "debug".into(),
            signing_policy: SigningPolicy::Auto,
            cache: false,
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .expect_err("default auto with configured missing certs must continue to fail");
        assert!(
            format!("{auto_err:#}").contains("Sign failed"),
            "{auto_err:#}"
        );
    }

    // 2. Unconfigured product (`signingConfigs: []`):
    //    - `--sign` fails explicitly with ARKDOWN_SIGNING_CONFIG_MISSING for HAP, HSP, and APP.
    //    - Default `Auto` succeeds unsigned (preserving default behavior).
    {
        let unconfigured = tempfile::tempdir().expect("unconfigured hap tempdir");
        copy_fixture(
            &repo_root().join("tests/fixtures/minimal-hap"),
            unconfigured.path(),
        )
        .expect("copy minimal-hap");
        write_clean_oh_package(unconfigured.path());

        for target in ["hap", "hsp", "app"] {
            let err = BuildService::new(BuildRequest {
                project: Some(unconfigured.path().to_path_buf()),
                target: target.into(),
                mode: "debug".into(),
                signing_policy: SigningPolicy::Require,
                cache: false,
                sdk_plugin_host: sdk_plugin_host(),
                ..Default::default()
            })
            .execute()
            .await
            .expect_err("--sign without signingConfig must fail explicitly");
            let message = format!("{err:#}");
            assert!(
                message.contains("ARKDOWN_SIGNING_CONFIG_MISSING"),
                "target={target}: {message}"
            );
        }

        let auto_output = BuildService::new(BuildRequest {
            project: Some(unconfigured.path().to_path_buf()),
            target: "hap".into(),
            mode: "debug".into(),
            signing_policy: SigningPolicy::Auto,
            cache: false,
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .expect("default auto without signingConfig must succeed unsigned");
        assert_eq!(auto_output.signing_policy, SigningPolicy::Auto);
        assert!(!auto_output.has_signed_artifacts());
    }

    // 3. HAR target:
    //    - `--no-sign` succeeds unsigned even if product configures missing certificates.
    //    - `--sign` fails explicitly as unsupported for normal HAR builds.
    {
        let har_temp = tempfile::tempdir().expect("har tempdir");
        copy_fixture(
            &repo_root().join("tests/fixtures/minimal-har"),
            har_temp.path(),
        )
        .expect("copy minimal-har");
        write_clean_oh_package(har_temp.path());
        write_missing_cert_build_profile(
            har_temp.path(),
            r#"[{"name":"entry","srcPath":"./entry","targets":[{"name":"default","applyToProducts":["default"]}]}]"#,
            false,
            None,
        );

        let har_skip = BuildService::new(BuildRequest {
            project: Some(har_temp.path().to_path_buf()),
            target: "har".into(),
            mode: "debug".into(),
            signing_policy: SigningPolicy::Skip,
            cache: false,
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .expect("--no-sign HAR build must succeed unsigned without reading certs");
        assert_eq!(har_skip.signing_policy, SigningPolicy::Skip);
        assert!(!har_skip.has_signed_artifacts());
        assert!(har_skip.all_artifact_records().iter().any(|record| {
            record.path.ends_with("entry.har")
                && record.kind == BuildArtifactKind::Har
                && record.signing == ArtifactSigningStatus::Unsigned
                && record.primary
        }));

        let har_require_err = BuildService::new(BuildRequest {
            project: Some(har_temp.path().to_path_buf()),
            target: "har".into(),
            mode: "debug".into(),
            signing_policy: SigningPolicy::Require,
            cache: false,
            sdk_plugin_host: sdk_plugin_host(),
            ..Default::default()
        })
        .execute()
        .await
        .expect_err("--sign HAR build must fail explicitly when HAR signing is not enabled");
        assert!(
            format!("{har_require_err:#}").contains("ARKDOWN_SIGNING_UNSUPPORTED_TARGET"),
            "{har_require_err:#}"
        );
    }
}
