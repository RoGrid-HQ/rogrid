use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{PackageManagerKind, SyncBackendKind};
use crate::diagnostics::Diagnostic;

/// Sync backend abstraction (Rojo, Argon, Native Roblox Studio Script Sync).
pub trait SyncBackend {
    fn name(&self) -> &'static str;

    /// Build a `.rbxl` (or `.rbxlx`) artifact from `.rogrid/project.json`.
    fn build(&self, project_json: &Path, output_path: &Path) -> Result<(), Diagnostic>;
}

/// Package manager abstraction (Wally, Pesde, None).
pub trait PackageManager {
    fn name(&self) -> &'static str;
    fn packages_dir(&self, project_root: &Path) -> Option<PathBuf>;
    fn server_packages_dir(&self, project_root: &Path) -> Option<PathBuf>;
}

pub struct RojoBackend;

impl SyncBackend for RojoBackend {
    fn name(&self) -> &'static str {
        "rojo"
    }

    fn build(&self, project_json: &Path, output_path: &Path) -> Result<(), Diagnostic> {
        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    Diagnostic::error(
                        "RG030",
                        format!("failed to create output directory {}: {e}", parent.display()),
                    )
                })?;
            }
        }

        let output = Command::new("rojo")
            .arg("build")
            .arg(project_json)
            .arg("-o")
            .arg(output_path)
            .output()
            .map_err(|e| {
                Diagnostic::error("RG030", format!("failed to invoke `rojo build`: {e}"))
                    .with_help("ensure Rojo (7.7.0+) is installed and available on PATH")
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(Diagnostic::error(
                "RG030",
                format!("`rojo build` failed: {detail}"),
            ));
        }

        Ok(())
    }
}

pub struct UnsupportedBackend {
    pub label: &'static str,
}

impl SyncBackend for UnsupportedBackend {
    fn name(&self) -> &'static str {
        self.label
    }

    fn build(&self, _project_json: &Path, _output_path: &Path) -> Result<(), Diagnostic> {
        Err(Diagnostic::error(
            "RG030",
            format!(
                "sync backend `{}` build is planned for Milestone 2 (`.rogrid/out/` is already ready for manual sync)",
                self.label
            ),
        )
        .with_help("use `backend = \"rojo\"` in `rogrid.toml` to build `.rbxl` files directly"))
    }
}

pub fn create_sync_backend(kind: SyncBackendKind) -> Box<dyn SyncBackend> {
    match kind {
        SyncBackendKind::Rojo => Box::new(RojoBackend),
        SyncBackendKind::Argon => Box::new(UnsupportedBackend { label: "argon" }),
        SyncBackendKind::Studio => Box::new(UnsupportedBackend { label: "studio" }),
    }
}

pub struct NoPackageManager;

impl PackageManager for NoPackageManager {
    fn name(&self) -> &'static str {
        "none"
    }

    fn packages_dir(&self, _project_root: &Path) -> Option<PathBuf> {
        None
    }

    fn server_packages_dir(&self, _project_root: &Path) -> Option<PathBuf> {
        None
    }
}

pub struct WallyPackageManager {
    pub packages_rel: String,
    pub server_packages_rel: String,
}

impl PackageManager for WallyPackageManager {
    fn name(&self) -> &'static str {
        "wally"
    }

    fn packages_dir(&self, project_root: &Path) -> Option<PathBuf> {
        let dir = project_root.join(&self.packages_rel);
        dir.exists().then_some(dir)
    }

    fn server_packages_dir(&self, project_root: &Path) -> Option<PathBuf> {
        let dir = project_root.join(&self.server_packages_rel);
        dir.exists().then_some(dir)
    }
}

pub struct PesdePackageManager {
    pub packages_rel: String,
    pub server_packages_rel: String,
}

impl PackageManager for PesdePackageManager {
    fn name(&self) -> &'static str {
        "pesde"
    }

    fn packages_dir(&self, project_root: &Path) -> Option<PathBuf> {
        let dir = project_root.join(&self.packages_rel);
        dir.exists().then_some(dir)
    }

    fn server_packages_dir(&self, project_root: &Path) -> Option<PathBuf> {
        let dir = project_root.join(&self.server_packages_rel);
        dir.exists().then_some(dir)
    }
}

pub fn create_package_manager(
    kind: PackageManagerKind,
    packages_rel: String,
    server_packages_rel: String,
) -> Box<dyn PackageManager> {
    match kind {
        PackageManagerKind::None => Box::new(NoPackageManager),
        PackageManagerKind::Wally => Box::new(WallyPackageManager {
            packages_rel,
            server_packages_rel,
        }),
        PackageManagerKind::Pesde => Box::new(PesdePackageManager {
            packages_rel,
            server_packages_rel,
        }),
    }
}
