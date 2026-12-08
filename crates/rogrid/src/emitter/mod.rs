pub mod bootstrap;
pub mod codecs;
pub mod project;
pub mod runtime;
pub mod stubs;
pub mod validators;

use std::path::PathBuf;

use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;
use crate::ir::{ProjectIR, Realm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitMode {
    /// Development emit (`rogrid dev` / `rogrid check`): writes `.rogrid/out/`, `.rogrid/stubs/`,
    /// `.rogrid/default.project.json`, `.rogrid/sourcemap.json`, and attaches the Studio-only
    /// server inspector module (`ServerScriptService/RoGridInspector.luau`).
    Dev,
    /// Release emit (`rogrid build` / `rogrid eject`): writes isolated `.rogrid/release-out/` and
    /// `.rogrid/release.project.json` with zero dev inspector code or metadata, never clobbering
    /// an active `rogrid dev` session's `.rogrid/out/`.
    Release,
}

pub struct EmitOutput {
    pub rogrid_dir: PathBuf,
    pub out_dir: PathBuf,
    pub stubs_dir: PathBuf,
    pub project_json: PathBuf,
    pub sourcemap_json: PathBuf,
}

/// Emits `.rogrid/` in `EmitMode::Dev` (compiled line-preserved output, bundled runtime,
/// validators/schema, `read`-only stubs, auto-boot scripts, root `.luaurc`, `default.project.json`,
/// `sourcemap.json`). Refuses symlinks and Windows junctions across all target paths.
pub fn emit_project(ir: &ProjectIR, config: &RoGridConfig) -> Result<EmitOutput, Diagnostic> {
    emit_project_with_mode(ir, config, EmitMode::Dev, 1)
}

/// Emits compiled project artifacts in either `EmitMode::Dev` or isolated `EmitMode::Release`.
pub fn emit_project_with_mode(
    ir: &ProjectIR,
    config: &RoGridConfig,
    mode: EmitMode,
    dev_build_id: u64,
) -> Result<EmitOutput, Diagnostic> {
    emit_project_with_options(ir, config, mode, dev_build_id, None)
}

/// Emits compiled project artifacts with optional dev-only inspector command/poll keys.
/// In `EmitMode::Release`, `dev_keys` is ignored and never written to disk.
pub fn emit_project_with_options(
    ir: &ProjectIR,
    config: &RoGridConfig,
    mode: EmitMode,
    dev_build_id: u64,
    dev_keys: Option<&crate::inspector_commands::DevInspectorKeys>,
) -> Result<EmitOutput, Diagnostic> {
    let project_root = &ir.project_root;
    let rogrid_dir = project_root.join(".rogrid");
    let (out_name, project_json_name) = match mode {
        EmitMode::Dev => ("out", "default.project.json"),
        EmitMode::Release => ("release-out", "release.project.json"),
    };
    let out_dir = rogrid_dir.join(out_name);
    let stubs_dir = rogrid_dir.join("stubs");

    // Verify `.rogrid`, target out dir, and (in Dev) `.rogrid/stubs` are not symlinks/junctions.
    fs_util::ensure_no_symlink_or_escape(project_root, &rogrid_dir)?;
    fs_util::safe_remove_dir_all(project_root, &out_dir)?;
    if mode == EmitMode::Dev {
        fs_util::safe_remove_dir_all(project_root, &stubs_dir)?;
    }

    fs_util::safe_create_dir_all(
        project_root,
        &out_dir.join("ReplicatedStorage").join("Shared"),
    )?;
    fs_util::safe_create_dir_all(
        project_root,
        &out_dir.join("ServerScriptService").join("Server"),
    )?;
    fs_util::safe_create_dir_all(
        project_root,
        &out_dir
            .join("StarterPlayer")
            .join("StarterPlayerScripts")
            .join("Client"),
    )?;
    if mode == EmitMode::Dev {
        fs_util::safe_create_dir_all(project_root, &stubs_dir)?;
    }

    // 1. Emit compiled user modules (exact line-preserving output)
    for m in &ir.modules {
        let realm_out_base = match m.realm {
            Realm::Shared => out_dir.join("ReplicatedStorage").join("Shared"),
            Realm::Server => out_dir.join("ServerScriptService").join("Server"),
            Realm::Client => out_dir
                .join("StarterPlayer")
                .join("StarterPlayerScripts")
                .join("Client"),
        };

        let dest = stubs::module_file_path(&realm_out_base, &m.module_path, m.is_init);

        // Entry scripts (`src/server/main.luau` / `src/client/main.luau`), tag behavior modules,
        // and `RoGrid.onPlayer(...)` hook modules are required as ModuleScripts by `RoGridBoot.*`.
        // Append `\nreturn nil\n` at the VERY END if they don't already end with a return
        // statement — preserving line numbers 1..N 1:1 with `src/`.
        let is_auto_booted = (m.realm == Realm::Server || m.realm == Realm::Client)
            && (m.module_path == "main" || !m.tags.is_empty() || m.has_player_hooks);
        let content = if is_auto_booted && !m.has_top_level_return {
            if m.rewritten_source.ends_with('\n') {
                format!("{}return nil\n", m.rewritten_source)
            } else {
                format!("{}\nreturn nil\n", m.rewritten_source)
            }
        } else {
            m.rewritten_source.clone()
        };

        fs_util::safe_write_file(project_root, &dest, content)?;
    }

    // 2. Emit bundled runtime (Dev also emits server-only `ServerScriptService/RoGridInspector.luau`)
    runtime::emit_runtime(&out_dir, mode).map_err(|e| {
        Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit runtime: {e}"))
    })?;

    // 3. Emit generated Schema.luau with runtime validators & revision hash
    validators::emit_schema(ir, &out_dir).map_err(|e| {
        Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit schema: {e}"))
    })?;

    // 4. Emit editor `read`-only stubs (Dev) & runtime Net proxies
    match mode {
        EmitMode::Dev => {
            stubs::emit_stubs_and_proxies(ir, &stubs_dir, &out_dir).map_err(|e| {
                Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit stubs: {e}"))
            })?;
        }
        EmitMode::Release => {
            stubs::emit_proxies_only(ir, &out_dir).map_err(|e| {
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!("failed to emit net proxies: {e}"),
                )
            })?;
        }
    }

    // 5. Emit server & client auto-boot scripts (including server-only tag metadata & dev inspector hook)
    bootstrap::emit_bootstrap_scripts(
        ir,
        &out_dir,
        mode,
        dev_build_id,
        if mode == EmitMode::Dev {
            dev_keys
        } else {
            None
        },
    )
    .map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to emit boot scripts: {e}"),
        )
    })?;

    // 6. Emit project files (Release writes isolated `.rogrid/release.project.json` without clobbering dev files)
    match mode {
        EmitMode::Dev => {
            project::emit_project_files(ir, config, &rogrid_dir)?;
        }
        EmitMode::Release => {
            project::emit_rojo_project_json_to(
                ir,
                config,
                &rogrid_dir,
                out_name,
                project_json_name,
            )?;
        }
    }

    Ok(EmitOutput {
        project_json: rogrid_dir.join(project_json_name),
        sourcemap_json: rogrid_dir.join("sourcemap.json"),
        rogrid_dir,
        out_dir,
        stubs_dir,
    })
}
