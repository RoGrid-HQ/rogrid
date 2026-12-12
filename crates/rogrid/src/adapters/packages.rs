use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{PackageManagerKind, RoGridConfig};

/// Outcome of running package manager typegen / verification hooks after emit.
#[derive(Debug, Default, Clone)]
pub struct PackageSyncReport {
    pub notices: Vec<String>,
    pub warnings: Vec<String>,
}

/// Package manager abstraction (Pesde, Wally, None).
pub trait PackageManager {
    fn name(&self) -> &'static str;

    fn packages_dir(&self, project_root: &Path, config: &RoGridConfig) -> Option<PathBuf>;

    fn server_packages_dir(&self, project_root: &Path, config: &RoGridConfig) -> Option<PathBuf>;

    /// Runs optional post-emit type generation (e.g., `wally-package-types` for Wally).
    fn post_emit_typegen(
        &self,
        project_root: &Path,
        sourcemap_json: &Path,
        config: &RoGridConfig,
    ) -> PackageSyncReport;
}

// -----------------------------------------------------------------------------
// None Adapter (Zero-Setup Beginner Mode)
// -----------------------------------------------------------------------------

pub struct NonePackageManager;

impl PackageManager for NonePackageManager {
    fn name(&self) -> &'static str {
        "none"
    }

    fn packages_dir(&self, project_root: &Path, config: &RoGridConfig) -> Option<PathBuf> {
        let dir = project_root.join(config.resolved_packages_rel());
        dir.exists().then_some(dir)
    }

    fn server_packages_dir(&self, project_root: &Path, config: &RoGridConfig) -> Option<PathBuf> {
        let dir = project_root.join(config.resolved_server_packages_rel());
        dir.exists().then_some(dir)
    }

    fn post_emit_typegen(
        &self,
        _project_root: &Path,
        _sourcemap_json: &Path,
        _config: &RoGridConfig,
    ) -> PackageSyncReport {
        PackageSyncReport::default()
    }
}

// -----------------------------------------------------------------------------
// Pesde Adapter
// -----------------------------------------------------------------------------

pub struct PesdePackageManager;

impl PackageManager for PesdePackageManager {
    fn name(&self) -> &'static str {
        "pesde"
    }

    fn packages_dir(&self, project_root: &Path, config: &RoGridConfig) -> Option<PathBuf> {
        let primary = project_root.join(config.resolved_packages_rel());
        if primary.exists() {
            return Some(primary);
        }
        // Fallback detection if user uses pure-Luau Pesde packages without explicit override
        if config.paths.packages.is_none() {
            let luau_pkgs = project_root.join("luau_packages");
            if luau_pkgs.exists() {
                return Some(luau_pkgs);
            }
        }
        None
    }

    fn server_packages_dir(&self, project_root: &Path, config: &RoGridConfig) -> Option<PathBuf> {
        let dir = project_root.join(config.resolved_server_packages_rel());
        dir.exists().then_some(dir)
    }

    fn post_emit_typegen(
        &self,
        project_root: &Path,
        _sourcemap_json: &Path,
        config: &RoGridConfig,
    ) -> PackageSyncReport {
        let mut report = PackageSyncReport::default();
        if self.packages_dir(project_root, config).is_none()
            && self.server_packages_dir(project_root, config).is_none()
            && project_root.join("pesde.toml").exists()
        {
            report.notices.push(
                "hint: `pesde.toml` found but no `roblox_packages/` directory yet — run `pesde install`".to_string(),
            );
        }
        report
    }
}

// -----------------------------------------------------------------------------
// Wally Adapter (with automatic `wally-package-types` support)
// -----------------------------------------------------------------------------

pub struct WallyPackageManager;

impl WallyPackageManager {
    fn run_wally_package_types(
        project_root: &Path,
        sourcemap_json: &Path,
        dir: &Path,
    ) -> Result<(), String> {
        let output = Command::new("wally-package-types")
            .current_dir(project_root)
            .arg("--sourcemap")
            .arg(sourcemap_json)
            .arg(dir)
            .output()
            .map_err(|e| format!("missing:{e}"))?;

        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(format!("failed:{stderr}"))
        }
    }

    /// Returns true if `dir` contains at least one fresh Wally link file (`require(script.Parent._Index...)`)
    /// that has not already been rewritten by `wally-package-types`.
    /// Prevents re-running `wally-package-types` on already-typed link files (which fails on run 2).
    fn has_untyped_wally_links(dir: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_luau = matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("lua" | "luau")
            );
            if !is_luau || !path.is_file() {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(&path)
                && content.contains("script.Parent._Index")
                && !content.contains("REQUIRED_MODULE")
                && !content.contains("export type ")
            {
                return true;
            }
        }
        false
    }
}

impl PackageManager for WallyPackageManager {
    fn name(&self) -> &'static str {
        "wally"
    }

    fn packages_dir(&self, project_root: &Path, config: &RoGridConfig) -> Option<PathBuf> {
        let dir = project_root.join(config.resolved_packages_rel());
        dir.exists().then_some(dir)
    }

    fn server_packages_dir(&self, project_root: &Path, config: &RoGridConfig) -> Option<PathBuf> {
        let dir = project_root.join(config.resolved_server_packages_rel());
        dir.exists().then_some(dir)
    }

    fn post_emit_typegen(
        &self,
        project_root: &Path,
        sourcemap_json: &Path,
        config: &RoGridConfig,
    ) -> PackageSyncReport {
        let mut report = PackageSyncReport::default();
        let mut target_dirs = Vec::new();
        if let Some(d) = self.packages_dir(project_root, config) {
            target_dirs.push(d);
        }
        if let Some(d) = self.server_packages_dir(project_root, config) {
            target_dirs.push(d);
        }

        if target_dirs.is_empty() {
            if project_root.join("wally.toml").exists() {
                report.notices.push(
                    "hint: `wally.toml` found but `Packages/` does not exist yet — run `wally install`"
                        .to_string(),
                );
            }
            return report;
        }

        for dir in target_dirs {
            if !Self::has_untyped_wally_links(&dir) {
                continue;
            }
            match Self::run_wally_package_types(project_root, sourcemap_json, &dir) {
                Ok(()) => {
                    report.notices.push(format!(
                        "wally-package-types updated {}",
                        dir.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("Packages")
                    ));
                }
                Err(err) if err.starts_with("missing:") => {
                    report.warnings.push(
                        "hint: `wally-package-types` not found on PATH — install it (e.g. `rokit add JohnnyMorganz/wally-package-types`) for full Luau-LSP types on Wally packages".to_string(),
                    );
                    break;
                }
                Err(err) => {
                    let detail = err.strip_prefix("failed:").unwrap_or(&err);
                    report.warnings.push(format!(
                        "warning: `wally-package-types` failed for {}: {detail}",
                        dir.display()
                    ));
                }
            }
        }

        report
    }
}

pub fn create_package_manager(kind: PackageManagerKind) -> Box<dyn PackageManager> {
    match kind {
        PackageManagerKind::None => Box::new(NonePackageManager),
        PackageManagerKind::Wally => Box::new(WallyPackageManager),
        PackageManagerKind::Pesde => Box::new(PesdePackageManager),
    }
}
