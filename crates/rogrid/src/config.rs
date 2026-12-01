use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::diagnostics::Diagnostic;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct RoGridConfig {
    pub project: ProjectConfig,
    pub paths: PathsConfig,
    pub network: NetworkConfig,
    pub sync: SyncConfig,
    pub packages: PackagesConfig,
    /// Optional Rojo tree escape hatch merged into `.rogrid/project.json` under `tree`.
    #[serde(default)]
    pub tree: Option<toml::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub name: String,
    pub out: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct PathsConfig {
    pub src: String,
    pub server: String,
    pub client: String,
    pub shared: String,
    pub packages: String,
    pub server_packages: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncBackendKind {
    Rojo,
    Argon,
    Studio,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct PackagesConfig {
    pub manager: PackageManagerKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageManagerKind {
    None,
    Wally,
    Pesde,
}

impl Default for RoGridConfig {
    fn default() -> Self {
        Self {
            project: ProjectConfig::default(),
            paths: PathsConfig::default(),
            network: NetworkConfig::default(),
            sync: SyncConfig::default(),
            packages: PackagesConfig::default(),
            tree: None,
        }
    }
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            name: "rogrid-game".to_string(),
            out: None,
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
            packages: "Packages".to_string(),
            server_packages: "ServerPackages".to_string(),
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
            .with_help("create a `rogrid.toml` file in your project root"));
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
            return Err(
                Diagnostic::error("RG001", "`project.name` in `rogrid.toml` cannot be empty")
                    .with_file(config_path),
            );
        }
        if !cfg.network.default_timeout.is_finite() || cfg.network.default_timeout <= 0.0 {
            return Err(Diagnostic::error(
                "RG001",
                "`network.default_timeout` must be a positive finite number",
            )
            .with_file(config_path));
        }
        if cfg.network.max_in_flight == 0 {
            return Err(Diagnostic::error(
                "RG001",
                "`network.max_in_flight` must be at least 1",
            )
            .with_file(config_path));
        }

        Ok(cfg)
    }

    pub fn output_rbxl_path(&self, project_root: &Path) -> PathBuf {
        let filename = self
            .project
            .out
            .clone()
            .unwrap_or_else(|| format!("{}.rbxl", self.project.name));
        project_root.join(filename)
    }
}
