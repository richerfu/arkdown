//! `arkdown-config` — parse OHOS project configuration files into [`arkdown_core::ArkdownConfig`].
//!
//! Entry point: [`load_config`].

pub mod build_profile;
pub mod custom_config;
pub mod error;
pub mod module_json;
pub mod project_model;
pub mod resolve;
pub mod script_classifier;
pub mod sdk;

pub use custom_config::{ArkdownCustomConfig, ArkdownCustomConfigLoader, ArkdownPluginsConfig};
pub use error::ConfigError;
pub use project_model::{
    BuildProfileInvariantChecker, EvaluatedCompilePlugin, EvaluatedModuleProfile,
    EvaluatedProjectModel, EvaluatedProjectOptions, HvigorEvaluationDelta, HvigorPropertiesLoader,
    RawAppOptOverride, RawModuleSnapshot, RawProjectOhosOverrides, RawProjectSnapshot,
    RawSigningConfigOverride, RawSigningMaterialOverride, ScriptFingerprintRecorder,
    SigningConfigMerger, HVIGOR_SCRIPT_SUFFIXES,
};
pub use resolve::{load_config, ArkdownConfigLoader, HvigorSdkCache};
pub use script_classifier::{HvigorEvaluationMode, HvigorScriptClassifier};
