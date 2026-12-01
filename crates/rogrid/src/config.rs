use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::diagnostics::Diagnostic;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
#[derive(Default)]
pub struct RoGridConfig {
    pub project: ProjectConfig,
    pub paths: PathsConfig,
    pub network: NetworkConfig,
    /// Supports both `[sync] backend = "rojo"` and top-level `sync = "rojo"`.
    pub sync: SyncConfigField,
    /// Supports both `[packages] manager = "wally"` and top-level `package_manager = "wally"`.
    pub packages: PackagesConfig,
    #[serde(default)]
    pub package_manager: Option<PackageManagerKind>,
    /// Optional Rojo tree escape hatch merged into `.rogrid/default.project.json` under `tree`.
    #[serde(default)]
    pub tree: Option<toml::Value>,
}

/// Accepts either `sync = "rojo"` (string shorthand) or `[sync]\nbackend = "rojo"` (table).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum SyncConfigField {
    Shorthand(SyncBackendKind),
    Table(SyncConfig),
}

impl Default for SyncConfigField {
    fn default() -> Self {
        Self::Table(SyncConfig::default())
    }
}

impl SyncConfigField {
    pub fn backend(&self) -> SyncBackendKind {
        match self {
            SyncConfigField::Shorthand(kind) => *kind,
            SyncConfigField::Table(tbl) => tbl.backend,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub name: String,
    pub out: Option<String>,
    /// Optional path to a Studio-authored `.rbxl` or `.rbxlx` place file for world sourcemap & tag sync.
    pub place: Option<String>,
    /// Additional CollectionService tag names created purely at runtime.
    pub extra_tags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct PathsConfig {
    pub src: String,
    pub server: String,
    pub client: String,
    pub shared: String,
    /// Optional override for shared packages folder (defaults based on `package_manager`).
    pub packages: Option<String>,
    /// Optional override for server-only packages folder (defaults based on `package_manager`).
    pub server_packages: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub default_timeout: f64,
    pub max_in_flight: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct SyncConfig {
    pub backend: SyncBackendKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum SyncBackendKind {
    Rojo,
    Argon,
    Studio,
}

impl SyncBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SyncBackendKind::Rojo => "rojo",
            SyncBackendKind::Argon => "argon",
            SyncBackendKind::Studio => "studio",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct PackagesConfig {
    pub manager: PackageManagerKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum PackageManagerKind {
    None,
    Wally,
    Pesde,
}

impl PackageManagerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PackageManagerKind::None => "none",
            PackageManagerKind::Wally => "wally",
            PackageManagerKind::Pesde => "pesde",
        }
    }
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            name: "rogrid-game".to_string(),
            out: None,
            place: None,
            extra_tags: Vec::new(),
        }
    }
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            src: "src".to_string(),
            server: "src/server".to_string(),
            client: "src/client".to_string(),
            shared: "src/shared".to_string(),
            packages: None,
            server_packages: None,
        }
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            default_timeout: 10.0,
            max_in_flight: 16,
        }
    }
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            backend: SyncBackendKind::Rojo,
        }
    }
}

impl Default for PackagesConfig {
    fn default() -> Self {
        Self {
            manager: PackageManagerKind::None,
        }
    }
}

impl RoGridConfig {
    pub fn load_from_dir(project_root: &Path) -> Result<Self, Diagnostic> {
        let config_path = project_root.join("rogrid.toml");
        if !config_path.exists() {
            return Err(Diagnostic::error(
                "RG001",
                format!("missing `rogrid.toml` in {}", project_root.display()),
            )
            .with_help("run `rogrid init` or create a `rogrid.toml` file in your project root"));
        }

        let raw = fs::read_to_string(&config_path).map_err(|e| {
            Diagnostic::error("RG001", format!("failed to read `rogrid.toml`: {e}"))
                .with_file(config_path.clone())
        })?;

        let cfg: RoGridConfig = toml::from_str(&raw).map_err(|e| {
            Diagnostic::error("RG001", format!("invalid `rogrid.toml`: {e}"))
                .with_file(config_path.clone())
        })?;

        if cfg.project.name.trim().is_empty() {
            return Err(Diagnostic::error(
                "RG001",
                "`project.name` in `rogrid.toml` cannot be empty",
            )
            .with_file(config_path));
        }
        if !cfg.network.default_timeout.is_finite() || cfg.network.default_timeout <= 0.0 {
            return Err(Diagnostic::error(
                "RG001",
                "`network.default_timeout` must be a positive finite number",
            )
            .with_file(config_path));
        }
        if cfg.network.max_in_flight == 0 {
            return Err(
                Diagnostic::error("RG001", "`network.max_in_flight` must be at least 1")
                    .with_file(config_path),
            );
        }

        Ok(cfg)
    }

    pub fn effective_sync_backend(&self) -> SyncBackendKind {
        self.sync.backend()
    }

    pub fn effective_package_manager(&self) -> PackageManagerKind {
        self.package_manager.unwrap_or(self.packages.manager)
    }

    /// Relative path to shared packages directory (used for `@packages/*`).
    pub fn resolved_packages_rel(&self) -> String {
        if let Some(explicit) = &self.paths.packages {
            return explicit.clone();
        }
        match self.effective_package_manager() {
            PackageManagerKind::Pesde => "roblox_packages".to_string(),
            PackageManagerKind::Wally | PackageManagerKind::None => "Packages".to_string(),
        }
    }

    /// Relative path to server-only packages directory (used for `@serverpackages/*`).
    pub fn resolved_server_packages_rel(&self) -> String {
        if let Some(explicit) = &self.paths.server_packages {
            return explicit.clone();
        }
        match self.effective_package_manager() {
            PackageManagerKind::Pesde => "roblox_server_packages".to_string(),
            PackageManagerKind::Wally | PackageManagerKind::None => "ServerPackages".to_string(),
        }
    }

    pub fn output_rbxl_path(&self, project_root: &Path) -> PathBuf {
        let filename = self
            .project
            .out
            .clone()
            .unwrap_or_else(|| format!("{}.rbxl", self.project.name));
        project_root.join(filename)
    }

    pub fn place_path(&self, project_root: &Path) -> Option<PathBuf> {
        self.project
            .place
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|rel| project_root.join(rel))
    }
}
