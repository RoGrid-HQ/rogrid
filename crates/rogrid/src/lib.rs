pub mod adapters;
pub mod assets;
pub mod companion;
pub mod config;
pub mod dev;
pub mod diagnostics;
pub mod eject;
pub mod emitter;
pub mod fs_util;
pub mod init;
pub mod ir;
pub mod parser;
pub mod plugin;
pub mod roblox_api;
pub mod summary;
pub mod traits;
pub mod world;

use std::path::{Path, PathBuf};

use crate::adapters::{PackageSyncReport, create_package_manager, create_sync_backend};
use crate::config::RoGridConfig;
use crate::diagnostics::Diagnostic;
use crate::emitter::EmitOutput;
use crate::ir::ProjectIR;

pub struct CheckResult {
    pub config: RoGridConfig,
    pub ir: ProjectIR,
    pub emitted: EmitOutput,
    pub package_report: PackageSyncReport,
}

pub struct BuildResult {
    pub check: CheckResult,
    pub output_path: PathBuf,
    pub notices: Vec<String>,
}

/// Runs `rogrid check`: loads `rogrid.toml`, parses & validates all modules/types/boundaries,
/// and emits `.rogrid/` (runtime, validators, stubs, default.project.json, sourcemap.json, root `.luaurc`).
pub fn check_project(project_root: &Path) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_with_live_world(project_root, None)
}

/// Runs `rogrid check`, optionally merging a live Studio world snapshot (from the companion
/// plugin) into the emitted `.rogrid/sourcemap.json` and `WorldTag` stub.
pub fn check_project_with_live_world(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    let config = RoGridConfig::load_from_dir(project_root).map_err(|d| vec![d])?;
    let mut ir = parser::parse_project(project_root, &config)?;
    if let Some(live) = live_world {
        companion::merge_live_world(&mut ir.world, live, &config.project.extra_tags);
    }
    let emitted = emitter::emit_project(&ir, &config).map_err(|d| vec![d])?;
    let pm = create_package_manager(config.effective_package_manager());
    let package_report = pm.post_emit_typegen(project_root, &emitted.sourcemap_json, &config);

    Ok(CheckResult {
        config,
        ir,
        emitted,
        package_report,
    })
}

/// Runs `rogrid build`: executes `check_project` and builds the `.rbxl` via the configured `SyncBackend`.
pub fn build_project(
    project_root: &Path,
    output_override: Option<PathBuf>,
) -> Result<BuildResult, Vec<Diagnostic>> {
    let check = check_project(project_root)?;
    let output_path =
        output_override.unwrap_or_else(|| check.config.output_rbxl_path(project_root));
    let backend = create_sync_backend(check.config.effective_sync_backend());
    let notices = backend
        .build(&check.emitted.project_json, &output_path, &check.ir)
        .map_err(|d| vec![d])?;

    Ok(BuildResult {
        check,
        output_path,
        notices,
    })
}
