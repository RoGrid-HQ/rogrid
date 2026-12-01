pub mod config;
pub mod diagnostics;
pub mod emitter;
pub mod fs_util;
pub mod ir;
pub mod parser;
pub mod roblox_api;
pub mod summary;
pub mod traits;

use std::path::{Path, PathBuf};

use crate::config::RoGridConfig;
use crate::diagnostics::Diagnostic;
use crate::emitter::EmitOutput;
use crate::ir::ProjectIR;
use crate::traits::create_sync_backend;

pub struct CheckResult {
    pub config: RoGridConfig,
    pub ir: ProjectIR,
    pub emitted: EmitOutput,
}

pub struct BuildResult {
    pub check: CheckResult,
    pub output_path: PathBuf,
}

/// Runs `rogrid check`: loads `rogrid.toml`, parses & validates all modules/types/boundaries,
/// and emits `.rogrid/` (runtime, validators, stubs, project.json, sourcemap.json, root `.luaurc`).
pub fn check_project(project_root: &Path) -> Result<CheckResult, Vec<Diagnostic>> {
    let config = RoGridConfig::load_from_dir(project_root).map_err(|d| vec![d])?;
    let ir = parser::parse_project(project_root, &config)?;
    let emitted = emitter::emit_project(&ir, &config).map_err(|e| {
        vec![Diagnostic::error(
            "RG030",
            format!("failed to emit `.rogrid/` artifacts: {e}"),
        )]
    })?;

    Ok(CheckResult {
        config,
        ir,
        emitted,
    })
}

/// Runs `rogrid build`: executes `check_project` and builds the `.rbxl` via the configured `SyncBackend`.
pub fn build_project(
    project_root: &Path,
    output_override: Option<PathBuf>,
) -> Result<BuildResult, Vec<Diagnostic>> {
    let check = check_project(project_root)?;
    let output_path = output_override
        .unwrap_or_else(|| check.config.output_rbxl_path(project_root));
    let backend = create_sync_backend(check.config.sync.backend);
    backend
        .build(&check.emitted.project_json, &output_path)
        .map_err(|d| vec![d])?;

    Ok(BuildResult { check, output_path })
}
