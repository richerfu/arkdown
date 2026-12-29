//! Signing policy planning and validation for a single build invocation.
//!
//! Owns the mapping from per-build [`SigningPolicy`] + resolved
//! [`ArkdownConfig`] to concrete signing execution decisions across HAP, HSP,
//! APP, HQF, and HAR builds.

use anyhow::Result;
use arkdown_config::build_profile::parse_api_version;
use arkdown_core::{ArkdownConfig, SigningConfig};
use arkdown_sign::SignBackendRunner;

use crate::request::{BuildAction, BuildRequest, SigningPolicy};

/// Resolved signing execution plan for a single build invocation.
#[derive(Debug, Clone)]
pub struct BuildSigningPlan {
    policy: SigningPolicy,
    signing_config: Option<SigningConfig>,
}

impl BuildSigningPlan {
    /// Resolve and validate the signing plan, including fail-fast material
    /// validation when [`SigningPolicy::Require`] is requested.
    pub fn resolve(request: &BuildRequest, config: &ArkdownConfig) -> Result<Self> {
        Self::resolve_inner(request, config, true)
    }

    /// Resolve the signing plan without re-reading signing material files.
    ///
    /// Used by stage coordinators after [`crate::BuildService`] has already
    /// performed startup validation, and by direct coordinator callers.
    pub fn resolve_without_material_check(
        request: &BuildRequest,
        config: &ArkdownConfig,
    ) -> Result<Self> {
        Self::resolve_inner(request, config, false)
    }

    fn resolve_inner(
        request: &BuildRequest,
        config: &ArkdownConfig,
        validate_material: bool,
    ) -> Result<Self> {
        let policy = request.signing_policy;
        // Hvigor 00303014 / 00303008: an installer always signs both the
        // HAP/HSP inputs and the resulting APP, including under Auto.
        let installer = request.target == "app" && config.product.build_option.installer_mode;
        if installer {
            if request.fast_build_app || !request.align_device_types.is_empty() {
                return Err(arkdown_pack::PackError::InvalidAppPlan(
                    "installerMode cannot use fastBuildApp or ohos.align.deviceTypes".into(),
                )
                .into());
            }
            if policy == SigningPolicy::Skip {
                anyhow::bail!("ARKDOWN_SIGNING_POLICY_CONFLICT: installerMode requires signing, --no-sign is incompatible");
            }
        }
        if policy == SigningPolicy::Skip && request.action == BuildAction::SignQuickfix {
            anyhow::bail!(
                "ARKDOWN_SIGNING_POLICY_CONFLICT: --no-sign conflicts with action '{}'",
                request.action.as_str()
            );
        }

        match policy {
            SigningPolicy::Skip => Ok(Self {
                policy,
                signing_config: None,
            }),
            SigningPolicy::Auto if !installer => {
                // `enableSignTask = false` disables automatic HAP/HSP/APP signing
                // without changing the caller's SigningPolicy to Skip, so HAR
                // signing (`ohos.sign.har`) remains governed independently by
                // `PackageSignHarPlan`.
                let disabled_by_property = request.target != "har"
                    && request.hvigor_properties.enable_sign_task == Some(false);
                Ok(Self {
                    policy,
                    signing_config: (!disabled_by_property)
                        .then(|| config.product.signing_config.clone())
                        .flatten(),
                })
            }
            SigningPolicy::Auto | SigningPolicy::Require => {
                Self::validate_required_target(request, config)?;
                let Some(signing_config) = config.product.signing_config.as_ref() else {
                    let requirement = if installer { "installerMode" } else { "--sign" };
                    anyhow::bail!(
                        "ARKDOWN_SIGNING_CONFIG_MISSING: {requirement} requires a valid signingConfig with material for product '{}' in build-profile.json5",
                        config.product.name
                    );
                };
                if validate_material {
                    SignBackendRunner::new()
                        .validate_config(signing_config)
                        .map_err(|error| {
                            anyhow::anyhow!("ARKDOWN_SIGNING_MATERIAL_INVALID: {error}")
                        })?;
                }
                Ok(Self {
                    policy,
                    signing_config: Some(signing_config.clone()),
                })
            }
        }
    }

    fn validate_required_target(request: &BuildRequest, config: &ArkdownConfig) -> Result<()> {
        if request.preview
            || request.fast_build_app
            || matches!(request.target.as_str(), "test" | "preview")
            || matches!(
                request.action,
                BuildAction::HotReloadBaseline
                    | BuildAction::HotReload
                    | BuildAction::HotReloadCompile
                    | BuildAction::HotReloadBuild
                    | BuildAction::ColdReload
                    | BuildAction::PrepareQuickfix
                    | BuildAction::PackageQuickfix
            )
        {
            anyhow::bail!(
                "ARKDOWN_SIGNING_UNSUPPORTED_TARGET: --sign is not supported for target '{}' with action '{}'",
                request.target,
                request.action.as_str()
            );
        }

        if request.target == "har" {
            let compatible_api =
                parse_api_version(&config.product.compatible_sdk_version).unwrap_or_default();
            let har_signing_enabled = request.action == BuildAction::Assemble
                && request.hvigor_properties.daemon
                && request.hvigor_properties.sign_har
                && config.sdk_config.compile_api_version >= 12
                && compatible_api >= 12
                && arkdown_core::is_harmony_os(&config.product.runtime_os);
            if !har_signing_enabled {
                anyhow::bail!(
                    "ARKDOWN_SIGNING_UNSUPPORTED_TARGET: --sign is not supported for target 'har' unless HarmonyOS API 12+ HAR signing (ohos.sign.har with daemon) is enabled"
                );
            }
        }

        Ok(())
    }

    pub fn policy(&self) -> SigningPolicy {
        self.policy
    }

    /// True when standard package signing tasks (`SignHap`, `SignHsp`,
    /// `SignApp`, `SignPackagesFromApp`, `SignRemoteHsp`, `SignHqf`) should
    /// execute for this build.
    pub fn should_sign_packages(&self) -> bool {
        self.signing_config.is_some()
    }

    pub fn signing_config(&self) -> Option<&SigningConfig> {
        self.signing_config.as_ref()
    }

    pub fn require_signing_config(&self) -> Result<&SigningConfig> {
        self.signing_config.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "ARKDOWN_SIGNING_CONFIG_MISSING: signing is required for this build, but no signingConfig is resolved"
            )
        })
    }
}
