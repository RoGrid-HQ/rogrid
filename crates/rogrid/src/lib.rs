pub mod adapters;
pub mod assets;
pub mod companion;
pub mod config;
pub mod defaults;
pub mod dev;
pub mod diagnostics;
pub mod eject;
pub mod emitter;
pub mod fs_util;
pub mod init;
pub mod inspect;
pub mod inspector;
pub mod inspector_commands;
pub mod ir;
pub mod parser;
pub mod plugin;
pub mod roblox_api;
pub mod summary;
pub mod world;

use std::path::{Path, PathBuf};

use crate::adapters::{PackageSyncReport, create_package_manager, create_sync_backend};
use crate::config::RoGridConfig;
use crate::diagnostics::Diagnostic;
use crate::emitter::{EmitMode, EmitOutput};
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
/// and emits `.rogrid/` in `EmitMode::Dev` (runtime, validators, stubs, default.project.json, sourcemap.json, root `.luaurc`).
pub fn check_project(project_root: &Path) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_with_options(project_root, None, EmitMode::Dev, 1)
}

/// Runs project parsing/validation and emits artifacts in the requested `EmitMode` (`Dev` or `Release`).
pub fn check_project_with_options(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_build_id: u64,
) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_with_wire_override(project_root, live_world, mode, dev_build_id, None)
}

/// Runs project parsing/validation with an optional `WireEncoding` override (used by `rogrid eject --wire`).
pub fn check_project_with_wire_override(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_build_id: u64,
    wire_override: Option<crate::config::WireEncoding>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_with_all_options(
        project_root,
        live_world,
        mode,
        dev_build_id,
        wire_override,
        None,
    )
}

/// Runs project parsing/validation with full emit options including optional dev-only inspector keys.
pub fn check_project_with_all_options(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_build_id: u64,
    wire_override: Option<crate::config::WireEncoding>,
    dev_keys: Option<&crate::inspector_commands::DevInspectorKeys>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_with_packages(
        project_root,
        live_world,
        mode,
        dev_build_id,
        wire_override,
        dev_keys,
        None,
    )
}

/// Runs project parsing/validation with optional pre-scanned package sourcemap nodes (used by `rogrid dev`).
pub fn check_project_with_packages(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_build_id: u64,
    wire_override: Option<crate::config::WireEncoding>,
    dev_keys: Option<&crate::inspector_commands::DevInspectorKeys>,
    cached_packages: Option<&crate::emitter::project::CachedPackageNodes>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    let mut config = RoGridConfig::load_from_dir(project_root).map_err(|d| vec![d])?;
    let tree_diags = config.validate_tree_targets_exist(project_root);
    if !tree_diags.is_empty() {
        return Err(tree_diags);
    }
    if let Some(wire) = wire_override {
        config.network.wire = wire;
    }
    let mut ir = parser::parse_project_with_wire_override(project_root, &config, wire_override)?;
    if let Some(live) = live_world {
        companion::merge_live_world(&mut ir.world, live, &config.project.extra_tags);
    }
    let emitted = emitter::emit_project_with_packages(
        &ir,
        &config,
        mode,
        dev_build_id,
        dev_keys,
        cached_packages,
    )
    .map_err(|d| vec![d])?;
    let package_report = if mode == EmitMode::Dev {
        let pm = create_package_manager(config.package_manager);
        pm.post_emit_typegen(project_root, &emitted.sourcemap_json, &config)
    } else {
        PackageSyncReport::default()
    };

    Ok(CheckResult {
        config,
        ir,
        emitted,
        package_report,
    })
}

/// Runs `rogrid build`: executes an isolated `EmitMode::Release` emit (zero dev inspector code,
/// separate `.rogrid/release-out/`) and builds the `.rbxl` via the configured `SyncBackend`.
pub fn build_project(
    project_root: &Path,
    output_override: Option<PathBuf>,
) -> Result<BuildResult, Vec<Diagnostic>> {
    let check = check_project_with_options(project_root, None, EmitMode::Release, 0)?;
    let output_path =
        output_override.unwrap_or_else(|| check.config.output_rbxl_path(project_root));
    let backend = create_sync_backend(check.config.sync);
    let notices = backend
        .build(&check.emitted.project_json, &output_path, &check.ir)
        .map_err(|d| vec![d])?;

    Ok(BuildResult {
        check,
        output_path,
        notices,
    })
}
