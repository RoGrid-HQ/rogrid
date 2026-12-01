pub mod bootstrap;
pub mod project;
pub mod runtime;
pub mod stubs;
pub mod validators;

use std::fs;
use std::path::PathBuf;

use anyhow::Result;

use crate::config::RoGridConfig;
use crate::ir::{ProjectIR, Realm};

pub struct EmitOutput {
    pub rogrid_dir: PathBuf,
    pub out_dir: PathBuf,
    pub stubs_dir: PathBuf,
    pub project_json: PathBuf,
    pub sourcemap_json: PathBuf,
}

/// Emits `.rogrid/` (compiled line-preserved output, bundled runtime, validators/schema,
/// `read`-only stubs, auto-boot scripts, root `.luaurc`, `project.json`, `sourcemap.json`).
pub fn emit_project(ir: &ProjectIR, config: &RoGridConfig) -> Result<EmitOutput> {
    let rogrid_dir = ir.project_root.join(".rogrid");
    let out_dir = rogrid_dir.join("out");
    let stubs_dir = rogrid_dir.join("stubs");

    // Clean previously generated directories so deleted modules never leave stale files.
    if out_dir.exists() {
        fs::remove_dir_all(&out_dir)?;
    }
    if stubs_dir.exists() {
        fs::remove_dir_all(&stubs_dir)?;
    }
    // Remove any legacy `.rogrid/project.json` superseded by `.rogrid/default.project.json`.
    let legacy_project_json = rogrid_dir.join("project.json");
    if legacy_project_json.exists() {
        let _ = fs::remove_file(&legacy_project_json);
    }

    fs::create_dir_all(out_dir.join("ReplicatedStorage").join("Shared"))?;
    fs::create_dir_all(out_dir.join("ServerScriptService").join("Server"))?;
    fs::create_dir_all(
        out_dir
            .join("StarterPlayer")
            .join("StarterPlayerScripts")
            .join("Client"),
    )?;
    fs::create_dir_all(&stubs_dir)?;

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
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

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

        fs::write(dest, content)?;
    }

    // 2. Emit bundled runtime
    runtime::emit_runtime(&out_dir)?;

    // 3. Emit generated Schema.luau with runtime validators & revision hash
    validators::emit_schema(ir, &out_dir)?;

    // 4. Emit editor `read`-only stubs & runtime Net proxies
    stubs::emit_stubs_and_proxies(ir, &stubs_dir, &out_dir)?;

    // 5. Emit server & client auto-boot scripts
    bootstrap::emit_bootstrap_scripts(ir, &out_dir)?;

    // 6. Emit root `.luaurc`, `.rogrid/project.json`, `.rogrid/sourcemap.json`
    project::emit_project_files(ir, config, &rogrid_dir)?;

    Ok(EmitOutput {
        project_json: rogrid_dir.join("default.project.json"),
        sourcemap_json: rogrid_dir.join("sourcemap.json"),
        rogrid_dir,
        out_dir,
        stubs_dir,
    })
}
