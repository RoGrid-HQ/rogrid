pub mod bootstrap;
pub mod codecs;
pub mod project;
pub mod stubs;
pub mod validators;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context as _;
use walkdir::WalkDir;

use crate::assets;

use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;
use crate::ir::{ProjectIR, Realm};

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Guard that cleans up a temporary staging directory on drop.
struct StagingDirGuard<'a> {
    project_root: &'a Path,
    dir: PathBuf,
}

impl Drop for StagingDirGuard<'_> {
    fn drop(&mut self) {
        let _ = fs_util::safe_remove_dir_all(self.project_root, &self.dir);
    }
}

/// Incrementally syncs `staging_dir` into `target_dir` without deleting mapped directories or
/// rewriting unchanged files:
/// - Verifies no symlink/junction exists anywhere inside `target_dir`.
/// - Atomically writes only files whose bytes changed (via `safe_write_file`).
/// - Removes stale files and empty non-preserved subdirectories that are no longer in `staging_dir`.
fn sync_dir_incremental(
    project_root: &Path,
    staging_dir: &Path,
    target_dir: &Path,
    preserved_rel_dirs: &[&str],
) -> Result<(), Diagnostic> {
    fs_util::safe_create_dir_all(project_root, target_dir)?;

    let mut expected_files: HashSet<PathBuf> = HashSet::new();
    let mut expected_dirs: HashSet<PathBuf> = HashSet::new();
    for rel in preserved_rel_dirs {
        let p = PathBuf::from(rel);
        let mut cursor = PathBuf::new();
        for comp in p.components() {
            cursor.push(comp);
            expected_dirs.insert(cursor.clone());
        }
    }

    // 1. Walk staging first to collect exact-case expected files and directories.
    let mut staged_dirs: Vec<PathBuf> = Vec::new();
    let mut staged_files: Vec<(PathBuf, PathBuf)> = Vec::new();
    for entry in WalkDir::new(staging_dir).follow_links(false) {
        let entry = entry.map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!(
                    "failed to walk staging dir `{}`: {e}",
                    fs_util::to_posix(staging_dir)
                ),
            )
        })?;
        let Ok(rel) = entry.path().strip_prefix(staging_dir) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        if entry.file_type().is_dir() {
            expected_dirs.insert(rel.to_path_buf());
            staged_dirs.push(rel.to_path_buf());
        } else if entry.file_type().is_file() {
            expected_files.insert(rel.to_path_buf());
            if let Some(parent) = rel.parent()
                && !parent.as_os_str().is_empty()
            {
                let mut cursor = PathBuf::new();
                for comp in parent.components() {
                    cursor.push(comp);
                    expected_dirs.insert(cursor.clone());
                }
            }
            staged_files.push((rel.to_path_buf(), entry.path().to_path_buf()));
        }
    }

    // 2. Walk `target_dir` once: reject any symlink/junction before any mutation, and collect
    //    stale files and empty non-expected subdirectories to delete before copying.
    let mut existing_files: Vec<PathBuf> = Vec::new();
    let mut existing_dirs: Vec<PathBuf> = Vec::new();
    for entry in WalkDir::new(target_dir).follow_links(false) {
        let entry = entry.map_err(|e| {
            Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!("failed to walk `{}`: {e}", fs_util::to_posix(target_dir)),
            )
        })?;
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| {
            Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "failed to inspect `{}`: {e}",
                    fs_util::to_posix(entry.path())
                ),
            )
        })?;
        if fs_util::is_symlink_or_reparse(&meta) {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "refusing to sync across symlink/junction `{}`",
                    fs_util::to_posix(entry.path())
                ),
            ));
        }
        let Ok(rel) = entry.path().strip_prefix(target_dir) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        if meta.is_file() {
            if !expected_files.contains(rel) {
                existing_files.push(entry.path().to_path_buf());
            }
        } else if meta.is_dir() && !expected_dirs.contains(rel) {
            existing_dirs.push(entry.path().to_path_buf());
        }
    }

    for rel in preserved_rel_dirs {
        fs_util::safe_create_dir_all(project_root, &target_dir.join(rel))?;
    }

    for stale_file in existing_files {
        fs_util::safe_remove_file(project_root, &stale_file)?;
    }

    // Remove deepest stale directories first.
    existing_dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for stale_dir in existing_dirs {
        // Only remove if now empty (non-empty dirs are ignored safely).
        let _ = fs::remove_dir(&stale_dir);
    }

    // 3. Create expected directories and atomically write only new or changed files.
    for rel in staged_dirs {
        fs_util::safe_create_dir_all(project_root, &target_dir.join(rel))?;
    }
    for (rel, src_path) in staged_files {
        let dest = target_dir.join(&rel);
        let new_bytes = fs::read(&src_path).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!(
                    "failed to read staged file `{}`: {e}",
                    fs_util::to_posix(&src_path)
                ),
            )
        })?;
        fs_util::safe_write_file_if_changed(project_root, &dest, &new_bytes)?;
    }

    Ok(())
}

/// Removes leftover `.staging-*` directories older than 10 seconds (e.g. from Ctrl+C / killed runs).
fn sweep_stale_staging_dirs(project_root: &Path, rogrid_dir: &Path) {
    let Ok(entries) = fs::read_dir(rogrid_dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(".staging-") {
            continue;
        }
        let path = entry.path();
        let is_stale = fs::symlink_metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_none_or(|age| age >= std::time::Duration::from_secs(10));
        if is_stale {
            let _ = fs_util::safe_remove_dir_all(project_root, &path);
        }
    }
}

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
/// validators/schema, typed editor stubs, auto-boot scripts, root `.luaurc`, `default.project.json`,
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
    emit_project_with_packages(ir, config, mode, dev_build_id, dev_keys, None)
}

/// Emits compiled project artifacts with optional pre-scanned package sourcemap nodes.
pub fn emit_project_with_packages(
    ir: &ProjectIR,
    config: &RoGridConfig,
    mode: EmitMode,
    dev_build_id: u64,
    dev_keys: Option<&crate::inspector_commands::DevInspectorKeys>,
    cached_packages: Option<&project::CachedPackageNodes>,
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
    fs_util::ensure_no_symlink_or_escape(project_root, &out_dir)?;
    if mode == EmitMode::Dev {
        fs_util::ensure_no_symlink_or_escape(project_root, &stubs_dir)?;
    }
    sweep_stale_staging_dirs(project_root, &rogrid_dir);

    // Emit into isolated staging dirs inside `.rogrid/`, then sync incrementally into `out_dir` /
    // `stubs_dir` so Rojo / Argon / Luau-LSP never observe mapped directories disappearing mid-rebuild.
    let stage_id = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stage_out = rogrid_dir.join(format!(".staging-{out_name}-{pid}-{stage_id}"));
    let _stage_out_guard = StagingDirGuard {
        project_root,
        dir: stage_out.clone(),
    };
    let stage_stubs = rogrid_dir.join(format!(".staging-stubs-{pid}-{stage_id}"));
    let _stage_stubs_guard = if mode == EmitMode::Dev {
        Some(StagingDirGuard {
            project_root,
            dir: stage_stubs.clone(),
        })
    } else {
        None
    };

    fs_util::safe_create_dir_all(
        project_root,
        &stage_out.join("ReplicatedStorage").join("Shared"),
    )?;
    fs_util::safe_create_dir_all(
        project_root,
        &stage_out.join("ServerScriptService").join("Server"),
    )?;
    fs_util::safe_create_dir_all(
        project_root,
        &stage_out
            .join("StarterPlayer")
            .join("StarterPlayerScripts")
            .join("Client"),
    )?;
    if ir.has_first_modules() {
        fs_util::safe_create_dir_all(
            project_root,
            &stage_out.join("ReplicatedFirst").join("First"),
        )?;
    }
    if mode == EmitMode::Dev {
        fs_util::safe_create_dir_all(project_root, &stage_stubs)?;
    }

    // 1. Emit compiled user modules (exact line-preserving output)
    for m in &ir.modules {
        let realm_out_base = match m.realm {
            Realm::Shared => stage_out.join("ReplicatedStorage").join("Shared"),
            Realm::Server => stage_out.join("ServerScriptService").join("Server"),
            Realm::Client => stage_out
                .join("StarterPlayer")
                .join("StarterPlayerScripts")
                .join("Client"),
            Realm::First => stage_out.join("ReplicatedFirst").join("First"),
        };

        let dest = stubs::module_file_path(&realm_out_base, &m.module_path, m.is_init);

        // Entry scripts (`src/server/main.luau` / `src/client/main.luau` / `src/first/main.luau`),
        // tag behavior modules, `RoGrid.onPlayer(...)` hook modules, and modules importing auto-boot
        // `@rogrid/*` submodules are required as ModuleScripts by `RoGridBoot.*` / `RoGridFirst`.
        // Append `\nreturn nil\n` at the VERY END if they don't already end with a return statement
        // — preserving line numbers 1..N 1:1 with `src/`.
        let is_auto_booted = match m.realm {
            Realm::Server | Realm::Client => m.module_path == "main" || m.is_auto_booted(),
            Realm::First => m.module_path == "main",
            Realm::Shared => false,
        };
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
    // and tree-shaken `@rogrid/*` submodules actually imported by user code.
    emit_runtime(&stage_out, mode).map_err(|e| {
        Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit runtime: {e}"))
    })?;
    emit_submodules(ir, config, &stage_out).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to emit submodules: {e}"),
        )
    })?;

    // 3. Emit generated Schema.luau with runtime validators & revision hash
    validators::emit_schema(ir, &stage_out).map_err(|e| {
        Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit schema: {e}"))
    })?;

    // 4. Emit typed editor stubs (Dev) & runtime Net proxies
    match mode {
        EmitMode::Dev => {
            stubs::emit_stubs_and_proxies(ir, &stage_stubs, &stage_out).map_err(|e| {
                Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit stubs: {e}"))
            })?;
        }
        EmitMode::Release => {
            stubs::emit_proxies_only(ir, &stage_out).map_err(|e| {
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
        &stage_out,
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

    // Sync staged trees atomically into the live target dirs without removing mapped realm dirs.
    sync_dir_incremental(
        project_root,
        &stage_out,
        &out_dir,
        &[
            "ReplicatedStorage/Shared",
            "ReplicatedStorage/RoGrid",
            "ReplicatedStorage/Net",
            "ServerScriptService/Server",
            "StarterPlayer/StarterPlayerScripts/Client",
        ],
    )?;
    if mode == EmitMode::Dev {
        sync_dir_incremental(project_root, &stage_stubs, &stubs_dir, &[])?;
    }

    // 6. Emit project files (Release writes isolated `.rogrid/release.project.json` without clobbering dev files)
    match mode {
        EmitMode::Dev => {
            project::emit_project_files_with_packages(ir, config, &rogrid_dir, cached_packages)?;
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

/// Emits the bundled Luau runtime directly into `<out_dir>/ReplicatedStorage/RoGrid/`.
/// In `EmitMode::Dev`, also emits the server-only dev inspector module into
/// `<out_dir>/ServerScriptService/RoGridInspector.luau` (never under `ReplicatedStorage`).
fn emit_runtime(out_dir: &Path, mode: EmitMode) -> anyhow::Result<()> {
    let rogrid_dir = out_dir.join("ReplicatedStorage").join("RoGrid");
    fs::create_dir_all(&rogrid_dir)
        .with_context(|| format!("failed to create {}", rogrid_dir.display()))?;

    for &(name, embedded) in assets::REPLICATED_RUNTIME_FILES {
        let content = assets::runtime_source(name, embedded);
        fs::write(rogrid_dir.join(name), content.as_ref())?;
    }

    if mode == EmitMode::Dev {
        let server_dir = out_dir.join("ServerScriptService");
        fs::create_dir_all(&server_dir)
            .with_context(|| format!("failed to create {}", server_dir.display()))?;
        let inspector_src = assets::runtime_source("Inspector.luau", assets::RUNTIME_INSPECTOR);
        fs::write(
            server_dir.join("RoGridInspector.luau"),
            inspector_src.as_ref(),
        )?;
    }

    Ok(())
}

/// Emits only the `@rogrid/*` submodules actually imported by user modules in `ir`:
/// - Client submodules -> `<out_dir>/ReplicatedStorage/RoGrid/Modules/<name>.luau`
/// - Server submodules -> `<out_dir>/ServerScriptService/RoGridModules/<name>.luau`
fn emit_submodules(ir: &ProjectIR, config: &RoGridConfig, out_dir: &Path) -> anyhow::Result<()> {
    let used: HashSet<&str> = ir
        .modules
        .iter()
        .flat_map(|m| m.rogrid_submodules.iter().map(String::as_str))
        .collect();
    if used.is_empty() {
        return Ok(());
    }

    let server_packages_dir = ir.project_root.join(config.resolved_server_packages_rel());

    for sub in assets::SUBMODULES {
        if !used.contains(sub.name) {
            continue;
        }
        let raw = assets::submodule_source(sub);
        let mut rewritten = if sub.uses_runtime {
            assets::rewrite_submodule_runtime_require(
                raw.as_ref(),
                "@game/ReplicatedStorage/RoGrid",
            )
        } else {
            raw.into_owned()
        };

        // Compile-time library auto-resolution for first-party DataStore adapters:
        // when the library exists in `ServerPackages/`, emit a static lazy require so
        // `ProfileStore.store(...)` / `Lapis.store(...)` / `Lyra.store(...)` work with
        // one import and eject cleanly to standalone Rojo Luau.
        let canonical_pkg = match sub.name {
            "profilestore" => Some("ProfileStore"),
            "lapis" => Some("Lapis"),
            "lyra" => Some("Lyra"),
            _ => None,
        };
        if let Some(pkg_name) = canonical_pkg
            && let Some(exact_name) =
                fs_util::find_package_module_exact_name(&server_packages_dir, pkg_name)
        {
            let req_lit = validators::luau_string_literal(&format!(
                "@game/ServerStorage/ServerPackages/{exact_name}"
            ));
            let injected = format!(
                "local _loadDefaultLib: (() -> any)? = function()\n\treturn require({req_lit})\nend"
            );
            rewritten = rewritten.replace("local _loadDefaultLib: (() -> any)? = nil", &injected);
        }

        let target_dir = match sub.realm {
            assets::SubmoduleRealm::Client => out_dir
                .join("ReplicatedStorage")
                .join("RoGrid")
                .join("Modules"),
            assets::SubmoduleRealm::ClientAndFirst => {
                if ir.boot_in_replicated_first() {
                    out_dir.join("ReplicatedFirst").join("RoGrid")
                } else {
                    out_dir
                        .join("ReplicatedStorage")
                        .join("RoGrid")
                        .join("Modules")
                }
            }
            assets::SubmoduleRealm::Server => {
                out_dir.join("ServerScriptService").join("RoGridModules")
            }
        };
        fs::create_dir_all(&target_dir)
            .with_context(|| format!("failed to create {}", target_dir.display()))?;
        fs::write(target_dir.join(format!("{}.luau", sub.name)), rewritten)?;
    }

    Ok(())
}
