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

use crate::config::{ResolvedPlaceConfig, RoGridConfig};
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

/// Emits only editor-facing artifacts from the full (unfiltered) project IR:
/// - Root `.luaurc`
/// - `.rogrid/stubs/` (union of all scopes so single-place `dev` never deletes sibling stubs)
/// - Root `.rogrid/sourcemap.json` (union of all scopes + active/default place's world/tree)
///
/// Never touches `.rogrid/out/`, `.rogrid/release-out/`, or any `.project.json`.
pub fn emit_editor_files(
    full_ir: &ProjectIR,
    config: &RoGridConfig,
    world_place: &ResolvedPlaceConfig,
    cached_packages: Option<&project::CachedPackageNodes>,
) -> Result<(), Diagnostic> {
    let project_root = &full_ir.project_root;
    let rogrid_dir = project_root.join(".rogrid");
    let stubs_dir = rogrid_dir.join("stubs");

    fs_util::ensure_no_symlink_or_escape(project_root, &rogrid_dir)?;
    fs_util::ensure_no_symlink_or_escape(project_root, &stubs_dir)?;
    sweep_stale_staging_dirs(project_root, &rogrid_dir);

    let stage_id = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stage_stubs = rogrid_dir.join(format!(".staging-stubs-{pid}-{stage_id}"));
    let _stage_stubs_guard = StagingDirGuard {
        project_root,
        dir: stage_stubs.clone(),
    };
    fs_util::safe_create_dir_all(project_root, &stage_stubs)?;

    stubs::emit_editor_stubs(full_ir, config, &stage_stubs).map_err(|e| {
        Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit stubs: {e}"))
    })?;
    sync_dir_incremental(project_root, &stage_stubs, &stubs_dir, &[])?;

    project::emit_root_luaurc(project_root, config, full_ir.has_first_modules())?;
    project::emit_sourcemap_json_to(
        full_ir,
        config,
        world_place,
        &rogrid_dir.join("sourcemap.json"),
        cached_packages,
    )?;

    Ok(())
}

/// Emits `.rogrid/` in `EmitMode::Dev` for a single-place or default-place project.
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
    let place = config.default_or_single_place()?;
    let place_ir = if place.is_multi_place {
        ir.filter_for_place(&place, ir.world.clone())
    } else {
        ir.clone()
    };
    let dev_meta = bootstrap::DevBootMeta {
        build_id: dev_build_id,
        place_name: Some(&place.id),
        companion_port: None,
        keys: if mode == EmitMode::Dev {
            dev_keys
        } else {
            None
        },
    };
    emit_place_with_options(
        &place_ir,
        Some(ir),
        config,
        &place,
        mode,
        &dev_meta,
        false,
        cached_packages,
    )
}

/// Emits compiled artifacts for one resolved place (`place_ir`).
///
/// - When `mode == EmitMode::Dev` and `full_ir` is `Some`, updates `.luaurc`, `.rogrid/stubs/`
///   (across ALL scopes), and root `.rogrid/sourcemap.json` from `full_ir`, and also emits
///   per-place `.rogrid/places/<id>/sourcemap.json` when multi-place.
/// - When `mode == EmitMode::Release`, writes ONLY into `place.release_out_dir()` and
///   `place.release_project_json_path()`, with zero dev inspector code or metadata.
#[allow(clippy::too_many_arguments)]
pub fn emit_place_with_options(
    place_ir: &ProjectIR,
    full_ir: Option<&ProjectIR>,
    config: &RoGridConfig,
    place: &ResolvedPlaceConfig,
    mode: EmitMode,
    dev_meta: &bootstrap::DevBootMeta<'_>,
    allow_local: bool,
    cached_packages: Option<&project::CachedPackageNodes>,
) -> Result<EmitOutput, Diagnostic> {
    let project_root = &place_ir.project_root;
    let rogrid_dir = project_root.join(".rogrid");
    let out_dir = match mode {
        EmitMode::Dev => place.dev_out_dir(project_root),
        EmitMode::Release => place.release_out_dir(project_root),
    };
    let stubs_dir = rogrid_dir.join("stubs");

    fs_util::ensure_no_symlink_or_escape(project_root, &rogrid_dir)?;
    fs_util::ensure_no_symlink_or_escape(project_root, &out_dir)?;
    if mode == EmitMode::Dev {
        fs_util::ensure_no_symlink_or_escape(project_root, &stubs_dir)?;
    }
    sweep_stale_staging_dirs(project_root, &rogrid_dir);

    let stage_id = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mode_tag = match mode {
        EmitMode::Dev => "out",
        EmitMode::Release => "release-out",
    };
    let stage_out = rogrid_dir.join(format!(".staging-{mode_tag}-{pid}-{stage_id}"));
    let _stage_out_guard = StagingDirGuard {
        project_root,
        dir: stage_out.clone(),
    };

    fs_util::safe_create_dir_all(
        project_root,
        &stage_out
            .join("ReplicatedStorage")
            .join("RoGrid")
            .join("Shared"),
    )?;
    fs_util::safe_create_dir_all(
        project_root,
        &stage_out
            .join("ServerScriptService")
            .join("RoGrid")
            .join("Server"),
    )?;
    fs_util::safe_create_dir_all(
        project_root,
        &stage_out
            .join("StarterPlayer")
            .join("StarterPlayerScripts")
            .join("RoGrid")
            .join("Client"),
    )?;
    let first_layout = project::ReplicatedFirstLayout::from_ir(place_ir);
    if first_layout.is_active() {
        fs_util::safe_create_dir_all(
            project_root,
            &stage_out.join("ReplicatedFirst").join("RoGrid"),
        )?;
    }

    // 1. Emit compiled user modules (exact line-preserving output inside `<Service>/RoGrid/`).
    for m in &place_ir.modules {
        let rogrid_base = match m.realm {
            Realm::Shared => stage_out.join("ReplicatedStorage").join("RoGrid"),
            Realm::Server => stage_out.join("ServerScriptService").join("RoGrid"),
            Realm::Client => stage_out
                .join("StarterPlayer")
                .join("StarterPlayerScripts")
                .join("RoGrid"),
            Realm::First => stage_out.join("ReplicatedFirst").join("RoGrid"),
        };

        let rel = m.emitted_rel_path();
        let dest = stubs::module_file_path(&rogrid_base, &rel, m.is_init);

        // Entry scripts (`main.luau` in Global/Group/Place), tag behavior modules,
        // `RoGrid.onPlayer(...)` hook modules, and modules importing auto-boot `@rogrid/*`
        // submodules are required as ModuleScripts by `RoGridBoot.*` / `RoGridFirst`.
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

    // 2. Emit bundled runtime (`ReplicatedStorage/RoGrid/Runtime/` + dev-only
    // `ServerScriptService/RoGrid/RoGridInspector.luau`) and tree-shaken `@rogrid/*` submodules.
    emit_runtime(&stage_out, mode).map_err(|e| {
        Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit runtime: {e}"))
    })?;
    emit_submodules(place_ir, config, place, &stage_out).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to emit submodules: {e}"),
        )
    })?;

    // 3. Emit generated `ReplicatedStorage/RoGrid/Runtime/Schema.luau`.
    validators::emit_schema(place_ir, &stage_out).map_err(|e| {
        Diagnostic::error(codes::BUILD_FAILED, format!("failed to emit schema: {e}"))
    })?;

    // 4. Emit runtime Net proxies into `ReplicatedStorage/RoGrid/Net/`.
    stubs::emit_proxies_only(place_ir, &stage_out).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to emit net proxies: {e}"),
        )
    })?;

    // 5. Emit server, client, and optional ReplicatedFirst auto-boot scripts.
    let effective_dev_meta = if mode == EmitMode::Dev {
        dev_meta.clone()
    } else {
        bootstrap::DevBootMeta::default()
    };
    bootstrap::emit_bootstrap_scripts(
        place_ir,
        &stage_out,
        mode,
        &place.groups,
        &effective_dev_meta,
    )
    .map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to emit boot scripts: {e}"),
        )
    })?;

    // Sync staged tree atomically into live `out_dir` without removing mounted `RoGrid/` folders.
    let mut preserved: Vec<&str> = vec![
        "ReplicatedStorage/RoGrid",
        "ReplicatedStorage/RoGrid/Runtime",
        "ReplicatedStorage/RoGrid/Shared",
        "ReplicatedStorage/RoGrid/Net",
        "ServerScriptService/RoGrid",
        "ServerScriptService/RoGrid/Server",
        "StarterPlayer/StarterPlayerScripts/RoGrid",
        "StarterPlayer/StarterPlayerScripts/RoGrid/Client",
    ];
    if first_layout.is_active() {
        preserved.push("ReplicatedFirst/RoGrid");
    }
    sync_dir_incremental(project_root, &stage_out, &out_dir, &preserved)?;

    // 6. Emit `.project.json` and (in Dev) editor files + per-place sourcemap.
    let is_release = mode == EmitMode::Release;
    let project_json =
        project::emit_place_project_json(place_ir, config, place, is_release, allow_local)?;

    if mode == EmitMode::Dev {
        if let Some(full) = full_ir {
            emit_editor_files(full, config, place, cached_packages)?;
        }
        if place.is_multi_place {
            project::emit_sourcemap_json_to(
                place_ir,
                config,
                place,
                &place.place_sourcemap_path(project_root),
                cached_packages,
            )?;
        }
    }

    Ok(EmitOutput {
        project_json,
        sourcemap_json: rogrid_dir.join("sourcemap.json"),
        rogrid_dir,
        out_dir,
        stubs_dir,
    })
}

/// Emits the bundled Luau runtime directly into `<out_dir>/ReplicatedStorage/RoGrid/Runtime/`.
/// In `EmitMode::Dev`, also emits the server-only dev inspector module into
/// `<out_dir>/ServerScriptService/RoGrid/RoGridInspector.luau` (never under `ReplicatedStorage`).
fn emit_runtime(out_dir: &Path, mode: EmitMode) -> anyhow::Result<()> {
    let runtime_dir = out_dir
        .join("ReplicatedStorage")
        .join("RoGrid")
        .join("Runtime");
    fs::create_dir_all(&runtime_dir)
        .with_context(|| format!("failed to create {}", runtime_dir.display()))?;

    for &(name, embedded) in assets::REPLICATED_RUNTIME_FILES {
        let content = assets::runtime_source(name, embedded);
        fs::write(runtime_dir.join(name), content.as_ref())?;
    }

    if mode == EmitMode::Dev {
        let server_rogrid_dir = out_dir.join("ServerScriptService").join("RoGrid");
        fs::create_dir_all(&server_rogrid_dir)
            .with_context(|| format!("failed to create {}", server_rogrid_dir.display()))?;
        let inspector_src = assets::runtime_source("Inspector.luau", assets::RUNTIME_INSPECTOR);
        fs::write(
            server_rogrid_dir.join("RoGridInspector.luau"),
            inspector_src.as_ref(),
        )?;
    }

    Ok(())
}

/// Emits only the `@rogrid/*` submodules actually imported by user modules in `ir`:
/// - Client submodules -> `<out_dir>/ReplicatedStorage/RoGrid/Modules/<name>.luau`
/// - Server submodules -> `<out_dir>/ServerScriptService/RoGrid/Modules/<name>.luau`
/// - `@rogrid/boot` -> `ReplicatedFirst/RoGrid/boot.luau` if `first` modules exist, else `ReplicatedStorage/RoGrid/Modules/boot.luau`
/// - `@rogrid/place` -> dynamically baked per place into `ReplicatedStorage/RoGrid/Modules/place.luau` and/or `ReplicatedFirst/RoGrid/place.luau`
fn emit_submodules(
    ir: &ProjectIR,
    config: &RoGridConfig,
    place: &ResolvedPlaceConfig,
    out_dir: &Path,
) -> anyhow::Result<()> {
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
        if sub.name == "place" {
            let content = stubs::generate_place_runtime_module(config, place);
            if ir.place_in_replicated_storage() {
                let target = out_dir
                    .join("ReplicatedStorage")
                    .join("RoGrid")
                    .join("Modules");
                fs::create_dir_all(&target)
                    .with_context(|| format!("failed to create {}", target.display()))?;
                fs::write(target.join("place.luau"), &content)?;
            }
            if ir.place_in_replicated_first() {
                let target = out_dir.join("ReplicatedFirst").join("RoGrid");
                fs::create_dir_all(&target)
                    .with_context(|| format!("failed to create {}", target.display()))?;
                fs::write(target.join("place.luau"), &content)?;
            }
            continue;
        }

        let raw = assets::submodule_source(sub);
        let mut rewritten = if sub.uses_runtime {
            assets::rewrite_submodule_runtime_require(
                raw.as_ref(),
                "@game/ReplicatedStorage/RoGrid/Runtime",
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
            assets::SubmoduleRealm::Client | assets::SubmoduleRealm::All => out_dir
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
            assets::SubmoduleRealm::Server => out_dir
                .join("ServerScriptService")
                .join("RoGrid")
                .join("Modules"),
        };
        fs::create_dir_all(&target_dir)
            .with_context(|| format!("failed to create {}", target_dir.display()))?;
        fs::write(target_dir.join(format!("{}.luau", sub.name)), rewritten)?;
    }

    Ok(())
}
