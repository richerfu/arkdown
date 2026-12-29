//! Two-phase project configuration snapshot and evaluated project model.
//!
//! Phase 1 ([`RawProjectSnapshot`]) performs a single startup read of the
//! project manifests, Hvigor property files, module manifests, and Hvigor
//! script sources.
//!
//! Phase 2 ([`EvaluatedProjectModel`]) merges either the zero-Node fast-path
//! delta or the dynamic Node.js Hvigor evaluation delta, verifies upstream
//! `checkBuildProfile` invariants, merges `signingConfig` and `appOpt`
//! overrides, discovers the SDK, and produces the final immutable configuration
//! consumed by `arkdown-session` and `arkdown-build` without second disk reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arkdown_core::{
    AppOptionOverride, ArkdownConfig, BuildMode, ModuleConfig, OhosModuleType, OutputTarget,
    ProductConfig, SigningConfig,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::build_profile::{
    parse_api_version, BuildOptionProfileInventory, BuildProfileValue,
    EffectiveModuleBuildOptionResolver, HvigorBundleName, ProjectBuildModeCatalog,
    ProjectBuildOptionResolver, RawAppJson5, RawBuildProfile, RawSigningConfig, RawSigningMaterial,
};
use crate::custom_config::ArkdownCustomConfig;
use crate::error::ConfigError;
use crate::module_json::RawModuleJson;
use crate::resolve::{HvigorSdkCache, SigningConfigDecoder};
use crate::script_classifier::HvigorEvaluationMode;
use crate::sdk::{discover_sdk_with_selection, SdkSelection};

/// File extension search order matching upstream `HvigorCommonConst`:
/// `HVIGOR_CONFIG_FILE_NAME_SUFFIX` & `BUILD_FILE_NAME_SUFFIX`.
pub const HVIGOR_SCRIPT_SUFFIXES: [&str; 4] = [".ts", ".js", ".cjs", ".mjs"];

/// Single-read raw snapshot of one OHOS module on disk.
#[derive(Debug, Clone)]
pub struct RawModuleSnapshot {
    pub name: String,
    pub declared_src_path: String,
    pub root: PathBuf,
    pub build_profile: Option<serde_json::Value>,
    pub build_profile_path: PathBuf,
    pub module_json: Option<serde_json::Value>,
    pub module_json_path: Option<PathBuf>,
    pub ohos_test_module_json: Option<serde_json::Value>,
    pub syscap: Option<serde_json::Value>,
    pub package_json: Option<serde_json::Value>,
    pub package_path: Option<PathBuf>,
    pub hvigorfile_script: Option<(PathBuf, Arc<str>)>,
}

impl RawModuleSnapshot {
    /// Load one module's configuration files and optional `hvigorfile.*` once.
    pub fn load(
        project_root: &Path,
        name: String,
        declared_src_path: String,
        package_file_name: &str,
    ) -> Result<Self, ConfigError> {
        let root = arkdown_path::lexical_normalize(&project_root.join(&declared_src_path));
        let build_profile_path = root.join("build-profile.json5");
        let build_profile = Self::read_optional_json5(&build_profile_path)?;

        let main_module_json_path = root.join("src").join("main").join("module.json5");
        let (module_json_path, module_json) =
            match Self::read_optional_json5(&main_module_json_path)? {
                Some(value) => (Some(main_module_json_path), Some(value)),
                None => (None, None),
            };

        let ohos_test_module_json =
            Self::read_optional_json5(&root.join("src").join("ohosTest").join("module.json5"))?;
        let syscap = Self::read_optional_json5(&root.join("src").join("main").join("syscap.json"))?;

        let primary_pkg_path = root.join(package_file_name);
        let (package_path, package_json) = match Self::read_optional_json5(&primary_pkg_path)? {
            Some(value) => (Some(primary_pkg_path), Some(value)),
            None => (None, None),
        };

        let hvigorfile_script = HvigorScriptDiscoverer::find_first(&root, "hvigorfile")?;

        Ok(Self {
            name,
            declared_src_path,
            root,
            build_profile,
            build_profile_path,
            module_json,
            module_json_path,
            ohos_test_module_json,
            syscap,
            package_json,
            package_path,
            hvigorfile_script,
        })
    }

    /// Load a module added dynamically by `hvigorConfig.includeNode` or deferred
    /// until after `hvigorconfig.*` + `configEvaluated`.
    pub fn load_dynamic(
        project_root: &Path,
        name: String,
        declared_src_path: String,
        project_build_profile: Option<&serde_json::Value>,
        selected_product_name: Option<&str>,
    ) -> Result<Self, ConfigError> {
        let package_file_name = ProjectPackageManifestSelector::select_file_name(
            project_root,
            project_build_profile,
            selected_product_name,
        );
        Self::load(project_root, name, declared_src_path, package_file_name)
    }

    fn read_optional_json5(path: &Path) -> Result<Option<serde_json::Value>, ConfigError> {
        if !path.is_file() {
            return Ok(None);
        }
        let content = fs_err::read_to_string(path)?;
        let value = crate::error::parse_json5::<serde_json::Value>(&content, path)?;
        Ok(Some(value))
    }
}

/// Single-read raw snapshot of the project configuration surface on disk.
#[derive(Debug, Clone)]
pub struct RawProjectSnapshot {
    pub project_root: PathBuf,
    pub project_build_profile_path: PathBuf,
    pub project_build_profile: serde_json::Value,
    pub app_json_path: PathBuf,
    pub app_json: serde_json::Value,
    pub has_app_json_file: bool,
    pub hvigor_properties: serde_json::Map<String, serde_json::Value>,
    pub explicit_hvigor_properties: serde_json::Map<String, serde_json::Value>,
    pub hvigor_config_files: Vec<PathBuf>,
    pub hvigor_config_fingerprints: BTreeMap<PathBuf, [u8; 32]>,
    pub package_file_name: &'static str,
    pub root_package_path: Option<PathBuf>,
    pub root_package_value: Option<serde_json::Value>,
    pub hvigorconfig_scripts: Vec<(PathBuf, Arc<str>)>,
    pub root_hvigorfile_script: Option<(PathBuf, Arc<str>)>,
    pub modules: Vec<RawModuleSnapshot>,
}

impl RawProjectSnapshot {
    /// Load startup project manifests and script sources from disk once using
    /// default product selection.
    pub fn load(project_root: &Path) -> Result<Self, ConfigError> {
        Self::load_with_product(project_root, None)
    }

    /// Load startup project manifests and script sources using the requested
    /// product for API-aware package manifest selection.
    ///
    /// When `hvigorconfig.*` scripts exist, per-module manifest loading is
    /// deferred (`modules` is returned empty) so modules excluded by
    /// `hvigorConfig.excludeNodeByName` (including modules with broken JSON5
    /// manifests) never abort startup.
    pub fn load_with_product(
        project_root: &Path,
        selected_product_name: Option<&str>,
    ) -> Result<Self, ConfigError> {
        Self::load_inner(project_root, selected_product_name, false)
    }

    /// Load startup project manifests eagerly including all declared modules
    /// (used by static fast-path callers such as [`crate::ArkdownConfigLoader`]
    /// that do not invoke the dynamic Node.js evaluator).
    pub(crate) fn load_eager(
        project_root: &Path,
        selected_product_name: Option<&str>,
    ) -> Result<Self, ConfigError> {
        Self::load_inner(project_root, selected_product_name, true)
    }

    fn load_inner(
        project_root: &Path,
        selected_product_name: Option<&str>,
        eager_modules: bool,
    ) -> Result<Self, ConfigError> {
        if !project_root.is_dir() {
            return Err(ConfigError::FileNotFound(
                project_root.join("build-profile.json5"),
            ));
        }
        let root = arkdown_path::AbsPath::canonicalize(project_root)?.into_path_buf();
        let project_build_profile_path = root.join("build-profile.json5");
        if !project_build_profile_path.is_file() {
            return Err(ConfigError::FileNotFound(project_build_profile_path));
        }
        let bp_content = fs_err::read_to_string(&project_build_profile_path)?;
        let project_build_profile = crate::error::parse_json5::<serde_json::Value>(
            &bp_content,
            &project_build_profile_path,
        )?;
        let parsed_profile =
            RawBuildProfile::from_value(&project_build_profile, &project_build_profile_path)?;

        let app_json_path = root.join("AppScope").join("app.json5");
        let (app_json, has_app_json_file) = if app_json_path.is_file() {
            let content = fs_err::read_to_string(&app_json_path)?;
            let value = crate::error::parse_json5::<serde_json::Value>(&content, &app_json_path)?;
            RawAppJson5::from_value(&value, &app_json_path)?;
            (value, true)
        } else {
            (serde_json::json!({ "app": {} }), false)
        };

        let loaded_props = HvigorPropertiesLoader::new(&root).load_with_fingerprints()?;
        let hvigor_properties = loaded_props.properties;
        let explicit_hvigor_properties = loaded_props.explicit_properties;
        let hvigor_config_files = loaded_props.files;
        let hvigor_config_fingerprints = loaded_props.fingerprints;

        let package_file_name = ProjectPackageManifestSelector::select_file_name(
            &root,
            Some(&project_build_profile),
            selected_product_name,
        );
        let root_pkg_candidate = root.join(package_file_name);
        let (root_package_path, root_package_value) = if root_pkg_candidate.is_file() {
            let content = fs_err::read_to_string(&root_pkg_candidate)?;
            let value =
                crate::error::parse_json5::<serde_json::Value>(&content, &root_pkg_candidate)?;
            (Some(root_pkg_candidate), Some(value))
        } else {
            (None, None)
        };

        // Discover `hvigorconfig.*` BEFORE reading per-module manifests so
        // excluded modules are never parsed upfront during dynamic evaluation.
        let hvigorconfig_scripts = HvigorScriptDiscoverer::find_all(&root, "hvigorconfig")?;
        let root_hvigorfile_script = HvigorScriptDiscoverer::find_first(&root, "hvigorfile")?;

        let modules = if eager_modules || hvigorconfig_scripts.is_empty() {
            let mut loaded = Vec::with_capacity(parsed_profile.modules.len());
            for raw_module in parsed_profile.modules {
                loaded.push(RawModuleSnapshot::load(
                    &root,
                    raw_module.name,
                    raw_module.src_path,
                    package_file_name,
                )?);
            }
            loaded
        } else {
            Vec::new()
        };

        Ok(Self {
            project_root: root,
            project_build_profile_path,
            project_build_profile,
            app_json_path,
            app_json,
            has_app_json_file,
            hvigor_properties,
            explicit_hvigor_properties,
            hvigor_config_files,
            hvigor_config_fingerprints,
            package_file_name,
            root_package_path,
            root_package_value,
            hvigorconfig_scripts,
            root_hvigorfile_script,
            modules,
        })
    }
}

/// Chooses between `oh-package.json5` and legacy `package.json` consistently
/// across the project root and every module, matching `CoreProjectModelImpl.isOhpmProject()`.
struct ProjectPackageManifestSelector;

impl ProjectPackageManifestSelector {
    fn select_file_name(
        project_root: &Path,
        project_build_profile: Option<&serde_json::Value>,
        selected_product_name: Option<&str>,
    ) -> &'static str {
        let api_version =
            Self::detect_api_version(project_root, project_build_profile, selected_product_name);
        let has_oh_package = project_root.join("oh-package.json5").is_file();
        let has_npm_package = project_root.join("package.json").is_file();
        let use_ohpm = api_version >= 9 && (has_oh_package || !has_npm_package);
        if use_ohpm {
            "oh-package.json5"
        } else {
            "package.json"
        }
    }

    fn detect_api_version(
        project_root: &Path,
        project_build_profile: Option<&serde_json::Value>,
        selected_product_name: Option<&str>,
    ) -> u32 {
        if let Some(profile) = project_build_profile {
            let selected_product = profile
                .pointer("/app/products")
                .and_then(serde_json::Value::as_array)
                .and_then(|products| {
                    selected_product_name
                        .and_then(|wanted| {
                            products.iter().find(|entry| {
                                entry.get("name").and_then(serde_json::Value::as_str)
                                    == Some(wanted)
                            })
                        })
                        .or_else(|| products.first())
                });
            if let Some(product) = selected_product {
                for key in [
                    "targetSdkVersion",
                    "compatibleSdkVersion",
                    "compileSdkVersion",
                ] {
                    if let Some(api) = Self::parse_api_value(product.get(key)) {
                        return api;
                    }
                }
            }
            if let Some(api) = Self::parse_api_value(profile.pointer("/app/compileSdkVersion")) {
                return api;
            }
        }
        HvigorSdkCache::load(project_root)
            .and_then(|cache| cache.compile_api_version)
            .unwrap_or(9)
    }

    fn parse_api_value(value: Option<&serde_json::Value>) -> Option<u32> {
        match value? {
            serde_json::Value::Number(num) => num.as_u64().and_then(|v| u32::try_from(v).ok()),
            serde_json::Value::String(text) => parse_api_version(text),
            _ => None,
        }
    }
}

/// Computes and records SHA-256 byte fingerprints for evaluated Hvigor scripts
/// and tracked configuration inputs so downstream session fingerprinting needs
/// zero second disk reads.
pub struct ScriptFingerprintRecorder;

impl ScriptFingerprintRecorder {
    pub fn hash_bytes(bytes: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        out
    }

    pub fn record_in_memory(map: &mut BTreeMap<PathBuf, [u8; 32]>, path: &Path, source: &str) {
        let normalized = arkdown_path::lexical_normalize(path);
        map.insert(normalized, Self::hash_bytes(source.as_bytes()));
    }

    pub fn record_file_if_missing(
        map: &mut BTreeMap<PathBuf, [u8; 32]>,
        path: &Path,
    ) -> Result<(), ConfigError> {
        let normalized = arkdown_path::lexical_normalize(path);
        if map.contains_key(&normalized) || !normalized.is_file() {
            return Ok(());
        }
        let bytes = fs_err::read(&normalized)?;
        map.insert(normalized, Self::hash_bytes(&bytes));
        Ok(())
    }
}

/// Discovers `hvigorconfig.*` and `hvigorfile.*` scripts in upstream suffix order.
struct HvigorScriptDiscoverer;

impl HvigorScriptDiscoverer {
    fn find_all(dir: &Path, stem: &str) -> Result<Vec<(PathBuf, Arc<str>)>, ConfigError> {
        let mut found = Vec::new();
        for suffix in HVIGOR_SCRIPT_SUFFIXES {
            let path = dir.join(format!("{stem}{suffix}"));
            if path.is_file() {
                let source = fs_err::read_to_string(&path)?;
                found.push((path, Arc::from(source)));
            }
        }
        Ok(found)
    }

    fn find_first(dir: &Path, stem: &str) -> Result<Option<(PathBuf, Arc<str>)>, ConfigError> {
        for suffix in HVIGOR_SCRIPT_SUFFIXES {
            let path = dir.join(format!("{stem}{suffix}"));
            if path.is_file() {
                let source = fs_err::read_to_string(&path)?;
                return Ok(Some((path, Arc::from(source))));
            }
        }
        Ok(None)
    }
}

/// Loads merged Hvigor configuration properties following upstream precedence:
/// `defaultProperties` < user home `hvigor-config.json5` < project `hvigor/hvigor-config.json5`.
pub struct HvigorPropertiesLoader<'a> {
    project_root: &'a Path,
}

pub(crate) struct LoadedHvigorProperties {
    pub(crate) properties: serde_json::Map<String, serde_json::Value>,
    pub(crate) explicit_properties: serde_json::Map<String, serde_json::Value>,
    pub(crate) files: Vec<PathBuf>,
    pub(crate) fingerprints: BTreeMap<PathBuf, [u8; 32]>,
}

impl<'a> HvigorPropertiesLoader<'a> {
    pub fn new(project_root: &'a Path) -> Self {
        Self { project_root }
    }

    pub fn load(
        &self,
    ) -> Result<(serde_json::Map<String, serde_json::Value>, Vec<PathBuf>), ConfigError> {
        let loaded = self.load_with_fingerprints()?;
        Ok((loaded.properties, loaded.files))
    }

    pub(crate) fn load_with_fingerprints(&self) -> Result<LoadedHvigorProperties, ConfigError> {
        let mut properties = Self::default_properties();
        let mut explicit_properties = serde_json::Map::new();
        let mut files = Vec::new();
        let mut fingerprints = BTreeMap::new();

        if let Some(user_config) = Self::user_hvigor_config_path() {
            if user_config.is_file() {
                if let Ok(content) = fs_err::read_to_string(&user_config) {
                    if let Ok(value) =
                        crate::error::parse_json5::<serde_json::Value>(&content, &user_config)
                    {
                        Self::merge_properties_from_config(&mut properties, &value);
                        Self::merge_properties_from_config(&mut explicit_properties, &value);
                        ScriptFingerprintRecorder::record_in_memory(
                            &mut fingerprints,
                            &user_config,
                            &content,
                        );
                        files.push(user_config);
                    }
                }
            }
        }

        let project_config = self.project_root.join("hvigor").join("hvigor-config.json5");
        if project_config.is_file() {
            let content = fs_err::read_to_string(&project_config)?;
            let value = crate::error::parse_json5::<serde_json::Value>(&content, &project_config)?;
            Self::merge_properties_from_config(&mut properties, &value);
            Self::merge_properties_from_config(&mut explicit_properties, &value);
            ScriptFingerprintRecorder::record_in_memory(
                &mut fingerprints,
                &project_config,
                &content,
            );
            files.push(project_config);
        }

        Ok(LoadedHvigorProperties {
            properties,
            explicit_properties,
            files,
            fingerprints,
        })
    }

    /// Upstream `global-core-parameters.js::defaultProperties`.
    pub fn default_properties() -> serde_json::Map<String, serde_json::Value> {
        let mut map = serde_json::Map::new();
        map.insert("enableSignTask".to_string(), serde_json::Value::Bool(true));
        map.insert(
            "skipNativeIncremental".to_string(),
            serde_json::Value::Bool(false),
        );
        map.insert(
            "hvigor.keepDependency".to_string(),
            serde_json::Value::Bool(true),
        );
        map
    }

    pub fn user_home_dir() -> Option<PathBuf> {
        if let Some(custom) = std::env::var_os("HVIGOR_USER_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(custom));
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())?;
        Some(PathBuf::from(home).join(".hvigor"))
    }

    fn user_hvigor_config_path() -> Option<PathBuf> {
        Self::user_home_dir().map(|dir| dir.join("hvigor-config.json5"))
    }

    fn merge_properties_from_config(
        target: &mut serde_json::Map<String, serde_json::Value>,
        config_value: &serde_json::Value,
    ) {
        if let Some(props) = config_value
            .get("properties")
            .and_then(serde_json::Value::as_object)
        {
            for (key, value) in props {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Field-level shallow override for `signingConfig.material`.
///
/// Every field is optional so omitted override fields preserve the base
/// material fields from `app.signingConfigs` (matching upstream
/// `sign-util.js::mergeSigningConfig`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RawSigningMaterialOverride {
    #[serde(rename = "certpath", default)]
    pub cert_path: Option<String>,
    #[serde(default)]
    pub key_alias: Option<String>,
    #[serde(default)]
    pub key_password: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub sign_alg: Option<String>,
    #[serde(default)]
    pub store_file: Option<String>,
    #[serde(default)]
    pub store_password: Option<String>,
}

/// Project `config.ohos.overrides.signingConfig` overlay.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RawSigningConfigOverride {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(rename = "type", default)]
    pub config_type: Option<String>,
    #[serde(default)]
    pub material: Option<RawSigningMaterialOverride>,
}

/// Project `config.ohos.overrides.appOpt` overlay.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RawAppOptOverride {
    #[serde(default)]
    pub bundle_name: Option<String>,
    #[serde(default)]
    pub bundle_type: Option<String>,
    #[serde(default)]
    pub vendor: Option<String>,
    #[serde(default)]
    pub version_code: Option<u64>,
    #[serde(default)]
    pub version_name: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

/// Project `hvigorfile.*` `config.ohos.overrides` container.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RawProjectOhosOverrides {
    #[serde(default)]
    pub signing_config: Option<RawSigningConfigOverride>,
    #[serde(default)]
    pub app_opt: Option<RawAppOptOverride>,
}

/// Evaluated in-memory configuration for one module after configuration hooks.
#[derive(Debug, Clone)]
pub struct EvaluatedModuleProfile {
    pub name: String,
    pub declared_src_path: String,
    pub root: PathBuf,
    pub build_profile: Option<serde_json::Value>,
    pub build_profile_path: PathBuf,
    pub module_json: Option<serde_json::Value>,
    pub module_json_path: Option<PathBuf>,
    pub ohos_test_module_json: Option<serde_json::Value>,
    pub syscap: Option<serde_json::Value>,
    pub package_json: Option<serde_json::Value>,
    pub package_path: Option<PathBuf>,
    pub build_option_override: Option<serde_json::Value>,
}

/// Compile plugin discovered via `moduleContext.loadCompilePlugin` or
/// `arkOptions.compilePluginFile`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluatedCompilePlugin {
    pub file: PathBuf,
    pub module_name: String,
    pub module_root: PathBuf,
    pub target_name: Option<String>,
}

/// In-memory configuration mutations and dependency traces produced by either
/// the OXC fast-path or the dynamic Node.js Hvigor evaluation host.
#[derive(Debug, Clone)]
pub struct HvigorEvaluationDelta {
    pub project_build_profile: serde_json::Value,
    pub app_json: serde_json::Value,
    pub root_package_json: Option<serde_json::Value>,
    pub project_overrides: RawProjectOhosOverrides,
    pub modules: Vec<EvaluatedModuleProfile>,
    pub compile_plugins: Vec<EvaluatedCompilePlugin>,
    pub properties: serde_json::Map<String, serde_json::Value>,
    pub explicit_properties: serde_json::Map<String, serde_json::Value>,
    pub script_files: BTreeSet<PathBuf>,
    pub script_fingerprints: BTreeMap<PathBuf, [u8; 32]>,
    pub env_reads: BTreeMap<String, Option<String>>,
    pub env_writes: BTreeMap<String, Option<String>>,
}

impl HvigorEvaluationDelta {
    /// Construct a zero-mutation delta directly from [`RawProjectSnapshot`].
    pub fn fast_path(raw: &RawProjectSnapshot) -> Self {
        let mut script_files = BTreeSet::new();
        let mut script_fingerprints = raw.hvigor_config_fingerprints.clone();
        for path in &raw.hvigor_config_files {
            script_files.insert(arkdown_path::lexical_normalize(path));
        }
        if let Some((path, source)) = raw.root_hvigorfile_script.as_ref() {
            script_files.insert(arkdown_path::lexical_normalize(path));
            ScriptFingerprintRecorder::record_in_memory(&mut script_fingerprints, path, source);
        }
        let modules = raw
            .modules
            .iter()
            .map(|module| {
                if let Some((path, source)) = module.hvigorfile_script.as_ref() {
                    script_files.insert(arkdown_path::lexical_normalize(path));
                    ScriptFingerprintRecorder::record_in_memory(
                        &mut script_fingerprints,
                        path,
                        source,
                    );
                }
                EvaluatedModuleProfile {
                    name: module.name.clone(),
                    declared_src_path: module.declared_src_path.clone(),
                    root: module.root.clone(),
                    build_profile: module.build_profile.clone(),
                    build_profile_path: module.build_profile_path.clone(),
                    module_json: module.module_json.clone(),
                    module_json_path: module.module_json_path.clone(),
                    ohos_test_module_json: module.ohos_test_module_json.clone(),
                    syscap: module.syscap.clone(),
                    package_json: module.package_json.clone(),
                    package_path: module.package_path.clone(),
                    build_option_override: None,
                }
            })
            .collect();

        Self {
            project_build_profile: raw.project_build_profile.clone(),
            app_json: raw.app_json.clone(),
            root_package_json: raw.root_package_value.clone(),
            project_overrides: RawProjectOhosOverrides::default(),
            modules,
            compile_plugins: Vec::new(),
            properties: raw.hvigor_properties.clone(),
            explicit_properties: raw.explicit_hvigor_properties.clone(),
            script_files,
            script_fingerprints,
            env_reads: BTreeMap::new(),
            env_writes: BTreeMap::new(),
        }
    }
}

/// Request options controlling [`EvaluatedProjectModel::resolve`].
#[derive(Debug, Clone)]
pub struct EvaluatedProjectOptions<'a> {
    pub mode: BuildMode,
    pub target: OutputTarget,
    pub product_name: Option<&'a str>,
    pub module_name: Option<&'a str>,
    pub evaluation_mode: HvigorEvaluationMode,
}

/// Immutable post-evaluation project model consumed by `arkdown-session` and
/// `arkdown-build` without re-reading project manifests from disk.
#[derive(Debug, Clone)]
pub struct EvaluatedProjectModel {
    pub config: ArkdownConfig,
    pub project_build_profile: serde_json::Value,
    pub app_json: serde_json::Value,
    pub has_app_json_file: bool,
    pub root_package_json: Option<serde_json::Value>,
    pub root_package_path: Option<PathBuf>,
    pub project_overrides: RawProjectOhosOverrides,
    pub modules: Vec<EvaluatedModuleProfile>,
    pub compile_plugins: Vec<EvaluatedCompilePlugin>,
    pub properties: serde_json::Map<String, serde_json::Value>,
    pub explicit_properties: serde_json::Map<String, serde_json::Value>,
    pub script_files: BTreeSet<PathBuf>,
    pub script_fingerprints: BTreeMap<PathBuf, [u8; 32]>,
    pub env_reads: BTreeMap<String, Option<String>>,
    pub env_writes: BTreeMap<String, Option<String>>,
    pub evaluation_mode: HvigorEvaluationMode,
}

impl EvaluatedProjectModel {
    /// Validate invariants, merge overrides, resolve SDK, and assemble the
    /// complete immutable project model.
    pub fn resolve(
        raw: &RawProjectSnapshot,
        delta: HvigorEvaluationDelta,
        options: EvaluatedProjectOptions<'_>,
    ) -> Result<Self, ConfigError> {
        let root = raw.project_root.as_path();
        let profile_path = raw.project_build_profile_path.as_path();

        let original_profile =
            RawBuildProfile::from_value(&raw.project_build_profile, profile_path)?;
        let evaluated_profile =
            RawBuildProfile::from_value(&delta.project_build_profile, profile_path)?;

        // Upstream `ProjectBuildProfileLoader.checkBuildProfile` invariant.
        BuildProfileInvariantChecker::new(profile_path)
            .verify_products(&original_profile, &evaluated_profile)?;

        ProjectBuildModeCatalog::new(&evaluated_profile.app.build_mode_set, profile_path)
            .validate(&options.mode)?;
        let app_json5 = RawAppJson5::from_value(&delta.app_json, &raw.app_json_path)?;

        let app_signing_configs = evaluated_profile.app.signing_configs;

        let raw_product = match options.product_name {
            Some(name) => evaluated_profile
                .app
                .products
                .into_iter()
                .find(|p| p.name == name)
                .ok_or_else(|| ConfigError::ProductNotFound(name.to_string()))?,
            None => evaluated_profile
                .app
                .products
                .into_iter()
                .next()
                .ok_or_else(|| ConfigError::ProductNotFound("<first>".to_string()))?,
        };

        // Upstream `AbstractMergeProfile`: project_overrides.app_opt > product > app.json5.
        let app_opt = delta.project_overrides.app_opt.as_ref();
        let bundle_name = app_opt
            .and_then(|opt| opt.bundle_name.as_deref())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                (!raw_product.bundle_name.is_empty()).then(|| raw_product.bundle_name.clone())
            })
            .unwrap_or(app_json5.app.bundle_name);
        if !bundle_name.is_empty() && !HvigorBundleName::new(&bundle_name).is_valid() {
            return Err(ConfigError::ValidationError {
                file: raw.app_json_path.clone(),
                message: format!(
                    "app.bundleName must match pattern \"^(?:[a-zA-Z](?:\\\\w*[0-9a-zA-Z])?)(?:\\\\.[0-9a-zA-Z](?:\\\\w*[0-9a-zA-Z])?){{2,}}$\", got {:?}",
                    bundle_name
                ),
            });
        }

        let signing_config = SigningConfigMerger::new(root).resolve(
            raw_product.signing_config.as_deref(),
            &app_signing_configs,
            delta.project_overrides.signing_config.as_ref(),
        );

        let profile_value = BuildProfileValue::from_value(delta.project_build_profile.clone());
        let build_option = ProjectBuildOptionResolver::new(
            &profile_value,
            root,
            profile_path,
            &raw_product.name,
            options.mode.as_str(),
        )
        .with_properties(&delta.properties)
        .resolve()?;
        if build_option.installer_mode && !arkdown_core::is_harmony_os(&raw_product.runtime_os) {
            return Err(ConfigError::ValidationError {
                file: profile_path.to_path_buf(),
                message: "installerMode requires runtimeOS HarmonyOS".into(),
            });
        }
        let arkts_version = raw_product
            .arkts_version
            .as_deref()
            .unwrap_or("1.1")
            .parse()
            .map_err(|error| ConfigError::ValidationError {
                file: profile_path.to_path_buf(),
                message: format!("invalid product arkTSVersion: {error}"),
            })?;

        let version_code = app_opt
            .and_then(|opt| opt.version_code)
            .or(raw_product.version_code);
        let version_name = app_opt
            .and_then(|opt| opt.version_name.clone())
            .filter(|value| !value.is_empty())
            .or(raw_product.version_name);

        let product = ProductConfig {
            name: raw_product.name,
            artifact_name: raw_product
                .output
                .and_then(|output| output.artifact_name)
                .filter(|name| !name.is_empty()),
            arkts_version,
            bundle_name,
            compatible_sdk_version: raw_product.compatible_sdk_version.clone(),
            compatible_sdk_version_stage: raw_product.compatible_sdk_version_stage.clone(),
            target_sdk_version: raw_product.target_sdk_version.clone(),
            runtime_os: raw_product.runtime_os,
            signing_config,
            build_option,
            version_code,
            version_name,
            build_version: raw_product.build_version,
            app_options: AppOptionOverride {
                vendor: app_opt
                    .and_then(|opt| opt.vendor.clone())
                    .or(raw_product.vendor),
                bundle_type: app_opt
                    .and_then(|opt| opt.bundle_type.clone())
                    .or(raw_product.bundle_type),
                icon: app_opt
                    .and_then(|opt| opt.icon.clone())
                    .or(raw_product.icon),
                label: app_opt
                    .and_then(|opt| opt.label.clone())
                    .or(raw_product.label),
            },
        };

        let filtered_modules: Vec<EvaluatedModuleProfile> = match options.module_name {
            Some(name) => delta
                .modules
                .into_iter()
                .filter(|m| m.name == name)
                .collect(),
            None => delta.modules,
        };

        let mut modules = Vec::with_capacity(filtered_modules.len());
        for module in &filtered_modules {
            let module_type = match module.module_json.as_ref() {
                Some(value) => {
                    let path = module.module_json_path.clone().unwrap_or_else(|| {
                        module.root.join("src").join("main").join("module.json5")
                    });
                    let parsed = RawModuleJson::from_value(value, &path)?;
                    OhosModuleType::from_type_str(&parsed.module.module_type)
                }
                None => OhosModuleType::Entry,
            };
            modules.push(ModuleConfig {
                name: module.name.clone(),
                src_path: module.root.clone(),
                module_type,
            });
        }

        let explicit_target_api_version = raw_product
            .target_sdk_version
            .as_deref()
            .and_then(parse_api_version);
        let hvigor_sdk_cache = HvigorSdkCache::load(root);
        let target_api_version = explicit_target_api_version.or_else(|| {
            hvigor_sdk_cache
                .as_ref()
                .and_then(|cache| cache.compile_api_version)
        });
        let sdk_config = discover_sdk_with_selection(SdkSelection {
            target_api_version,
            compile_sdk_version: hvigor_sdk_cache
                .as_ref()
                .and_then(|cache| cache.toolchains_version.clone()),
            preferred_sdk_root: hvigor_sdk_cache
                .as_ref()
                .and_then(|cache| cache.preferred_sdk_root.clone()),
        })?;

        let config = ArkdownConfig {
            project_root: root.to_path_buf(),
            build_mode: options.mode,
            output_target: options.target,
            product,
            modules,
            sdk_config,
        };

        let script_files: BTreeSet<PathBuf> = delta
            .script_files
            .into_iter()
            .map(|path| arkdown_path::lexical_normalize(&path))
            .collect();
        let mut script_fingerprints = raw.hvigor_config_fingerprints.clone();
        for (path, source) in &raw.hvigorconfig_scripts {
            ScriptFingerprintRecorder::record_in_memory(&mut script_fingerprints, path, source);
        }
        if let Some((path, source)) = raw.root_hvigorfile_script.as_ref() {
            ScriptFingerprintRecorder::record_in_memory(&mut script_fingerprints, path, source);
        }
        for module in &raw.modules {
            if let Some((path, source)) = module.hvigorfile_script.as_ref() {
                ScriptFingerprintRecorder::record_in_memory(&mut script_fingerprints, path, source);
            }
        }
        for (path, hash) in delta.script_fingerprints {
            script_fingerprints.insert(arkdown_path::lexical_normalize(&path), hash);
        }

        let mut model = Self {
            config,
            project_build_profile: delta.project_build_profile,
            app_json: delta.app_json,
            has_app_json_file: raw.has_app_json_file,
            root_package_json: delta.root_package_json,
            root_package_path: raw.root_package_path.clone(),
            project_overrides: delta.project_overrides,
            modules: filtered_modules,
            compile_plugins: delta.compile_plugins,
            properties: delta.properties,
            explicit_properties: delta.explicit_properties,
            script_files,
            script_fingerprints,
            env_reads: delta.env_reads,
            env_writes: delta.env_writes,
            evaluation_mode: options.evaluation_mode,
        };

        let discovered_plugins = CompilePluginCollector::new(&model).collect()?;
        model.compile_plugins.extend(discovered_plugins);
        for plugin in &model.compile_plugins {
            model
                .script_files
                .insert(arkdown_path::lexical_normalize(&plugin.file));
        }
        for script_path in &model.script_files {
            ScriptFingerprintRecorder::record_file_if_missing(
                &mut model.script_fingerprints,
                script_path,
            )?;
        }

        Ok(model)
    }

    /// Look up an evaluated module by name.
    pub fn module(&self, name: &str) -> Option<&EvaluatedModuleProfile> {
        self.modules.iter().find(|module| module.name == name)
    }
}

/// Verifies upstream `ProjectBuildProfileLoader.checkBuildProfile` invariants
/// in Rust so neither fast-path nor dynamic evaluation can violate them.
pub struct BuildProfileInvariantChecker<'a> {
    profile_path: &'a Path,
}

impl<'a> BuildProfileInvariantChecker<'a> {
    pub fn new(profile_path: &'a Path) -> Self {
        Self { profile_path }
    }

    pub fn verify_products(
        &self,
        original: &RawBuildProfile,
        updated: &RawBuildProfile,
    ) -> Result<(), ConfigError> {
        if original.app.products.len() != updated.app.products.len() {
            return Err(ConfigError::ValidationError {
                file: self.profile_path.to_path_buf(),
                message: format!(
                    "CAN_NOT_ADD_OR_DELETE_PRODUCTS: cannot add or delete products in build-profile.json5 (expected {}, got {})",
                    original.app.products.len(),
                    updated.app.products.len()
                ),
            });
        }
        for orig_product in &original.app.products {
            let Some(new_product) = updated
                .app
                .products
                .iter()
                .find(|candidate| candidate.name == orig_product.name)
            else {
                return Err(ConfigError::ValidationError {
                    file: self.profile_path.to_path_buf(),
                    message: format!(
                        "CAN_NOT_CHANGE_NAME_OR_RUNTIME_PRODUCTS: product '{}' cannot be renamed or removed",
                        orig_product.name
                    ),
                });
            };
            if new_product.runtime_os != orig_product.runtime_os {
                return Err(ConfigError::ValidationError {
                    file: self.profile_path.to_path_buf(),
                    message: format!(
                        "CAN_NOT_CHANGE_NAME_OR_RUNTIME_PRODUCTS: product '{}' runtimeOS cannot change from '{}' to '{}'",
                        orig_product.name, orig_product.runtime_os, new_product.runtime_os
                    ),
                });
            }
        }
        Ok(())
    }
}

/// Implements exact upstream `sign-util.js::getSigningConfig` and
/// `mergeSigningConfig` semantics.
pub struct SigningConfigMerger<'a> {
    project_root: &'a Path,
}

impl<'a> SigningConfigMerger<'a> {
    pub fn new(project_root: &'a Path) -> Self {
        Self { project_root }
    }

    pub fn resolve(
        &self,
        product_signing_config: Option<&str>,
        app_signing_configs: &[RawSigningConfig],
        override_sc: Option<&RawSigningConfigOverride>,
    ) -> Option<SigningConfig> {
        let base_sc = product_signing_config.and_then(|configured| {
            let lookup = configured.rsplit('.').next().unwrap_or(configured);
            app_signing_configs.iter().find(|sc| sc.name == lookup)
        });

        let decoder = SigningConfigDecoder::new(self.project_root);
        match (base_sc, override_sc) {
            (Some(base), Some(ov)) => {
                if base.material.is_none() && ov.material.is_none() {
                    return None;
                }
                let merged_material =
                    Self::merge_material(base.material.as_ref(), ov.material.as_ref());
                let name = if !base.name.is_empty() {
                    Some(base.name.as_str())
                } else {
                    ov.name.as_deref()
                };
                Some(decoder.decode(name, &merged_material))
            }
            (Some(base), None) => base
                .material
                .as_ref()
                .map(|material| decoder.decode(Some(base.name.as_str()), material)),
            (None, Some(ov)) => ov.material.as_ref().map(|ov_mat| {
                let material = Self::merge_material(None, Some(ov_mat));
                decoder.decode(ov.name.as_deref(), &material)
            }),
            (None, None) => None,
        }
    }

    fn merge_material(
        base: Option<&RawSigningMaterial>,
        ov: Option<&RawSigningMaterialOverride>,
    ) -> RawSigningMaterial {
        let mut merged = base.cloned().unwrap_or_default();
        if let Some(ov) = ov {
            if let Some(value) = &ov.cert_path {
                merged.cert_path = value.clone();
            }
            if let Some(value) = &ov.key_alias {
                merged.key_alias = value.clone();
            }
            if let Some(value) = &ov.key_password {
                merged.key_password = value.clone();
            }
            if let Some(value) = &ov.profile {
                merged.profile = value.clone();
            }
            if let Some(value) = &ov.sign_alg {
                merged.sign_alg = value.clone();
            }
            if let Some(value) = &ov.store_file {
                merged.store_file = value.clone();
            }
            if let Some(value) = &ov.store_password {
                merged.store_password = value.clone();
            }
        }
        merged
    }
}

/// Collects `arkOptions.compilePluginFile` entries from the evaluated
/// project/module build options and merges them with explicit
/// `moduleContext.loadCompilePlugin` registrations.
struct CompilePluginCollector<'a> {
    model: &'a EvaluatedProjectModel,
}

impl<'a> CompilePluginCollector<'a> {
    fn new(model: &'a EvaluatedProjectModel) -> Self {
        Self { model }
    }

    fn collect(&self) -> Result<Vec<EvaluatedCompilePlugin>, ConfigError> {
        let inventory = BuildOptionProfileInventory::from_evaluated_model(
            self.model,
            &ArkdownCustomConfig::default(),
        )?;
        let product_name = self.model.config.product.name.as_str();
        let mode_name = self.model.config.build_mode.as_str();

        let mut seen: BTreeSet<EvaluatedCompilePlugin> =
            self.model.compile_plugins.iter().cloned().collect();
        let mut collected = Vec::new();

        for module in &self.model.modules {
            let Some(module_cfg) = self
                .model
                .config
                .modules
                .iter()
                .find(|candidate| candidate.name == module.name)
            else {
                continue;
            };

            let mut target_names: Vec<String> = inventory
                .applicable_targets(&module.name, product_name, mode_name)
                .into_iter()
                .map(|target| target.name)
                .collect();

            if let Some(mod_targets) = module
                .build_profile
                .as_ref()
                .and_then(|profile| profile.get("targets"))
                .and_then(serde_json::Value::as_array)
            {
                for target in mod_targets {
                    let Some(name) = target
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .filter(|name| !name.is_empty())
                    else {
                        continue;
                    };
                    if target_names.iter().any(|existing| existing == name) {
                        continue;
                    }
                    if inventory
                        .named_target(module_cfg, name, product_name, mode_name)
                        .is_some()
                    {
                        target_names.push(name.to_string());
                    }
                }
            }

            if !target_names.iter().any(|name| name == "default")
                && (inventory
                    .named_target(module_cfg, "default", product_name, mode_name)
                    .is_some()
                    || (inventory.declared_targets(&module.name).is_empty()
                        && target_names.is_empty()))
            {
                target_names.push("default".to_string());
            }

            let mut resolved_per_target: Vec<(String, PathBuf)> = Vec::new();
            for target_name in &target_names {
                let value = EffectiveModuleBuildOptionResolver::new(
                    &inventory,
                    &module.name,
                    product_name,
                    mode_name,
                    target_name,
                )
                .resolve_value()?;
                if let Some(raw_file) = value
                    .pointer("/arkOptions/compilePluginFile")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    let mut path = PathBuf::from(raw_file);
                    if path.is_relative() {
                        path = arkdown_path::lexical_normalize(&module.root.join(&path));
                    } else {
                        path = arkdown_path::lexical_normalize(&path);
                    }
                    if !path.is_file() && path.extension().is_none() {
                        let ts_candidate = path.with_extension("ts");
                        if ts_candidate.is_file() {
                            path = ts_candidate;
                        }
                    }
                    resolved_per_target.push((target_name.clone(), path));
                }
            }

            for (target_name, file) in resolved_per_target {
                let entry = EvaluatedCompilePlugin {
                    file,
                    module_name: module.name.clone(),
                    module_root: module.root.clone(),
                    target_name: Some(target_name),
                };
                if seen.insert(entry.clone()) {
                    collected.push(entry);
                }
            }
        }

        Ok(collected)
    }
}
