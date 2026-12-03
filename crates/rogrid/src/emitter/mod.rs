pub mod bootstrap;
pub mod project;
pub mod runtime;
pub mod stubs;
pub mod validators;

use std::path::PathBuf;

use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;
use crate::ir::{ProjectIR, Realm};

pub struct EmitOutput {
    pub rogrid_dir: PathBuf,
    pub out_dir: PathBuf,
    pub stubs_dir: PathBuf,
    pub project_json: PathBuf,
    pub sourcemap_json: PathBuf,
}

/// Emits `.rogrid/` (compiled line-preserved output, bundled runtime, validators/schema,
/// `read`-only stubs, auto-boot scripts, root `.luaurc`, `default.project.json`, `sourcemap.json`).
/// Refuses symlinks and Windows junctions across all target paths.
pub fn emit_project(ir: &ProjectIR, config: &RoGridConfig) -> Result<EmitOutput, Diagnostic> {
    let project_root = &ir.project_root;
    let rogrid_dir = project_root.join(".rogrid");
    let out_dir = rogrid_dir.join("out");
    let stubs_dir = rogrid_dir.join("stubs");

    // Verify `.rogrid`, `.rogrid/out`, and `.rogrid/stubs` are not symlinks/junctions before touching them.
    fs_util::ensure_no_symlink_or_escape(project_root, &rogrid_dir)?;
    fs_util::safe_remove_dir_all(project_root, &out_dir)?;
    fs_util::safe_remove_dir_all(project_root, &stubs_dir)?;

    // Remove any legacy `.rogrid/project.json` superseded by `.rogrid/default.project.json`.
    let legacy_project_json = rogrid_dir.join("project.json");
    fs_util::safe_remove_file(project_root, &legacy_project_json)?;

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
    fs_util::safe_create_dir_all(project_root, &stubs_dir)?;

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

        // Entry scripts (`src/server/main.luau` / `src/client/main.luau`) and tag behavior modules
        // are required as ModuleScripts by `RoGridBoot.*`. Append `\nreturn nil\n` at the VERY END
        // if they don't already end with a return statement — preserving line numbers 1..N 1:1 with `src/`.
        let is_auto_booted = (m.realm == Realm::Server || m.realm == Realm::Client)
            && (m.module_path == "main" || !m.tags.is_empty());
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

    // 2. Emit bundled runtime
    runtime::emit_runtime(&out_dir)
        .map_err(|e| Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit runtime: {e}")))?;

    // 3. Emit generated Schema.luau with runtime validators & revision hash
    validators::emit_schema(ir, &out_dir)
        .map_err(|e| Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit schema: {e}")))?;

    // 4. Emit editor `read`-only stubs & runtime Net proxies
    stubs::emit_stubs_and_proxies(ir, &stubs_dir, &out_dir)
        .map_err(|e| Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit stubs: {e}")))?;

    // 5. Emit server & client auto-boot scripts (including server-only tag metadata)
    bootstrap::emit_bootstrap_scripts(ir, &out_dir)
        .map_err(|e| Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit boot scripts: {e}")))?;

    // 6. Emit root `.luaurc`, `.rogrid/default.project.json`, `.rogrid/sourcemap.json` safely
    project::emit_project_files(ir, config, &rogrid_dir)?;

    Ok(EmitOutput {
        project_json: rogrid_dir.join("default.project.json"),
        sourcemap_json: rogrid_dir.join("sourcemap.json"),
        rogrid_dir,
        out_dir,
        stubs_dir,
    })
}
