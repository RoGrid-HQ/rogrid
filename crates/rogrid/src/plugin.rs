use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::{InstanceBuilder, WeakDom};

use crate::assets;
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;

pub const PLUGIN_SOURCE: &str = assets::PLUGIN_SOURCE;
pub const PLUGIN_FILENAME: &str = "RoGrid.rbxm";
pub const PLUGIN_INSTALL_TIP: &str = "tip: run 'rogrid plugin install' for live Workspace autocomplete & Studio Output in your terminal";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginStatus {
    NotInstalled {
        path: PathBuf,
    },
    UpToDate {
        path: PathBuf,
        version: &'static str,
    },
    Outdated {
        path: PathBuf,
        version: &'static str,
    },
    Invalid {
        path: PathBuf,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UninstallOutcome {
    Removed(PathBuf),
    NotInstalled(PathBuf),
}

mod paths;

pub use paths::{
    PLUGINS_DIR_ENV, default_studio_plugins_dir, default_studio_plugins_dirs,
    detect_linux_studio_plugins_dir_in, detect_linux_studio_plugins_dirs_in,
};

/// Returns `true` when at least one default Studio Plugins folder is detected
/// and `RoGrid.rbxm` is not yet installed in any of them.
pub fn should_show_plugin_install_tip() -> bool {
    let dirs = default_studio_plugins_dirs();
    should_show_plugin_install_tip_in(&dirs)
}

/// Returns `true` when `dirs` is non-empty and none of them contain `RoGrid.rbxm`.
pub fn should_show_plugin_install_tip_in(dirs: &[PathBuf]) -> bool {
    !dirs.is_empty() && dirs.iter().all(|dir| !dir.join(PLUGIN_FILENAME).exists())
}

/// Builds the binary `RoGrid.rbxm` model directly in memory using `rbx_dom_weak` + `rbx_binary`.
/// Structure: `Folder("RoGrid")` -> `Script("init")` with `Source = current plugin source`.
pub fn build_plugin_rbxm_bytes() -> Result<Vec<u8>, Diagnostic> {
    let source = assets::plugin_source();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root_ref = dom.root_ref();
    let folder_ref = dom.insert(root_ref, InstanceBuilder::new("Folder").with_name("RoGrid"));
    dom.insert(
        folder_ref,
        InstanceBuilder::new("Script")
            .with_name("init")
            .with_property("Source", normalize_lf(source.as_ref())),
    );

    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[folder_ref]).map_err(|e| {
        Diagnostic::error(
            codes::PLUGIN_ERROR,
            format!("failed to serialize `{PLUGIN_FILENAME}`: {e}"),
        )
    })?;
    Ok(bytes)
}

/// If `RoGrid.rbxm` is already installed in any detected Studio Plugins folder and differs from
/// the current CLI's plugin source, reinstalls it automatically.
/// Never installs into folders that do not already contain a valid RoGrid plugin.
pub fn sync_installed_plugins_if_outdated() -> Vec<Result<PathBuf, Diagnostic>> {
    let dirs = default_studio_plugins_dirs();
    sync_installed_plugins_if_outdated_in(&dirs)
}

/// Updates any outdated, already-installed `RoGrid.rbxm` copies within `dirs`.
/// Leaves up-to-date, absent, and invalid/non-RoGrid files untouched.
pub fn sync_installed_plugins_if_outdated_in(dirs: &[PathBuf]) -> Vec<Result<PathBuf, Diagnostic>> {
    let mut results = Vec::new();
    let mut cached_bytes: Option<Vec<u8>> = None;
    for dir in dirs {
        match plugin_status(Some(dir)) {
            Ok(PluginStatus::Outdated { .. }) => {
                let bytes = match cached_bytes.as_deref() {
                    Some(bytes) => bytes,
                    None => match build_plugin_rbxm_bytes() {
                        Ok(built) => cached_bytes.insert(built).as_slice(),
                        Err(diag) => {
                            results.push(Err(diag));
                            continue;
                        }
                    },
                };
                results.push(install_plugin_bytes_to_dir(dir, bytes));
            }
            Ok(
                PluginStatus::UpToDate { .. }
                | PluginStatus::NotInstalled { .. }
                | PluginStatus::Invalid { .. },
            ) => {}
            Err(diag) => results.push(Err(diag)),
        }
    }
    results
}

/// If `RoGrid.rbxm` is already installed in the first detected Studio Plugins folder and differs
/// from the current CLI's plugin source, reinstalls it automatically and returns the updated path.
/// Returns `Ok(None)` when already up to date, not installed, or on headless platforms.
pub fn sync_installed_plugin_if_outdated() -> Result<Option<PathBuf>, Diagnostic> {
    let Some(dir) = default_studio_plugins_dir() else {
        return Ok(None);
    };
    match plugin_status(Some(&dir))? {
        PluginStatus::Outdated { .. } => install_plugin(Some(&dir)).map(Some),
        PluginStatus::UpToDate { .. }
        | PluginStatus::NotInstalled { .. }
        | PluginStatus::Invalid { .. } => Ok(None),
    }
}

/// Installs `RoGrid.rbxm` into the target Plugins folder (or first default Studio Plugins folder).
/// Refuses symlinks and Windows junctions and writes atomically via temp file + rename.
pub fn install_plugin(custom_dir: Option<&Path>) -> Result<PathBuf, Diagnostic> {
    let dir = resolve_target_dir(custom_dir)?;
    let bytes = build_plugin_rbxm_bytes()?;
    install_plugin_bytes_to_dir(&dir, &bytes)
}

/// Installs `RoGrid.rbxm` into the explicit `custom_dir` or all detected default Studio Plugins folders.
pub fn install_plugins(
    custom_dir: Option<&Path>,
) -> Result<Vec<Result<PathBuf, Diagnostic>>, Diagnostic> {
    let dirs = resolve_target_dirs(custom_dir)?;
    install_plugins_in(&dirs)
}

/// Installs `RoGrid.rbxm` into each directory in `dirs`, reporting per-directory errors individually.
pub fn install_plugins_in(
    dirs: &[PathBuf],
) -> Result<Vec<Result<PathBuf, Diagnostic>>, Diagnostic> {
    let bytes = build_plugin_rbxm_bytes()?;
    Ok(dirs
        .iter()
        .map(|dir| install_plugin_bytes_to_dir(dir, &bytes))
        .collect())
}

fn install_plugin_bytes_to_dir(dir: &Path, bytes: &[u8]) -> Result<PathBuf, Diagnostic> {
    ensure_dir_not_symlink(dir)?;
    let dest = dir.join(PLUGIN_FILENAME);
    write_file_atomically_no_symlink(&dest, bytes)?;
    Ok(dest)
}

/// Removes `RoGrid.rbxm` from the explicit `custom_dir` or all detected default Studio Plugins folders.
pub fn uninstall_plugins(
    custom_dir: Option<&Path>,
) -> Result<Vec<Result<UninstallOutcome, Diagnostic>>, Diagnostic> {
    let dirs = resolve_target_dirs(custom_dir)?;
    Ok(uninstall_plugins_in(&dirs))
}

/// Removes `RoGrid.rbxm` from each directory in `dirs`, reporting per-directory errors individually.
pub fn uninstall_plugins_in(dirs: &[PathBuf]) -> Vec<Result<UninstallOutcome, Diagnostic>> {
    dirs.iter().map(|dir| uninstall_plugin(Some(dir))).collect()
}

/// Reports `RoGrid.rbxm` status for the explicit `custom_dir` or all detected default Studio Plugins folders.
pub fn plugin_statuses(
    custom_dir: Option<&Path>,
) -> Result<Vec<Result<PluginStatus, Diagnostic>>, Diagnostic> {
    let dirs = resolve_target_dirs(custom_dir)?;
    Ok(plugin_statuses_in(&dirs))
}

/// Reports `RoGrid.rbxm` status for each directory in `dirs`, reporting per-directory errors individually.
pub fn plugin_statuses_in(dirs: &[PathBuf]) -> Vec<Result<PluginStatus, Diagnostic>> {
    dirs.iter().map(|dir| plugin_status(Some(dir))).collect()
}

/// Removes `RoGrid.rbxm` safely from the target Plugins folder, refusing symlinks/junctions.
pub fn uninstall_plugin(custom_dir: Option<&Path>) -> Result<UninstallOutcome, Diagnostic> {
    let dir = resolve_target_dir(custom_dir)?;
    if let Ok(meta) = fs::symlink_metadata(&dir)
        && fs_util::is_symlink_or_reparse(&meta)
    {
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "refusing to traverse symlink/junction `{}`",
                fs_util::to_posix(&dir)
            ),
        ));
    }

    let dest = dir.join(PLUGIN_FILENAME);
    match fs::symlink_metadata(&dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(UninstallOutcome::NotInstalled(dest))
        }
        Err(e) => Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!("failed to inspect `{}`: {e}", fs_util::to_posix(&dest)),
        )),
        Ok(meta) => {
            if fs_util::is_symlink_or_reparse(&meta) {
                return Err(Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!(
                        "refusing to remove symlink/junction `{}`",
                        fs_util::to_posix(&dest)
                    ),
                ));
            }
            if !meta.is_file() {
                return Err(Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!(
                        "refusing to remove non-file target `{}`",
                        fs_util::to_posix(&dest)
                    ),
                ));
            }
            fs::remove_file(&dest).map_err(|e| {
                Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!("failed to remove `{}`: {e}", fs_util::to_posix(&dest)),
                )
            })?;
            Ok(UninstallOutcome::Removed(dest))
        }
    }
}

/// Reports whether `RoGrid.rbxm` is installed and matches the current CLI's embedded plugin source.
pub fn plugin_status(custom_dir: Option<&Path>) -> Result<PluginStatus, Diagnostic> {
    let dir = resolve_target_dir(custom_dir)?;
    if let Ok(meta) = fs::symlink_metadata(&dir)
        && fs_util::is_symlink_or_reparse(&meta)
    {
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "refusing to inspect symlink/junction `{}`",
                fs_util::to_posix(&dir)
            ),
        ));
    }

    let dest = dir.join(PLUGIN_FILENAME);
    let meta = match fs::symlink_metadata(&dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PluginStatus::NotInstalled { path: dest });
        }
        Err(e) => {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!("failed to inspect `{}`: {e}", fs_util::to_posix(&dest)),
            ));
        }
        Ok(m) => m,
    };

    if fs_util::is_symlink_or_reparse(&meta) {
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "refusing to read symlink/junction `{}`",
                fs_util::to_posix(&dest)
            ),
        ));
    }

    let file = File::open(&dest).map_err(|e| {
        Diagnostic::error(
            codes::PLUGIN_ERROR,
            format!("failed to open `{}`: {e}", fs_util::to_posix(&dest)),
        )
    })?;

    let dom = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rbx_binary::from_reader(BufReader::new(file))
    })) {
        Ok(Ok(dom)) => dom,
        Ok(Err(e)) => {
            return Ok(PluginStatus::Invalid {
                path: dest,
                reason: format!("corrupt or unreadable `.rbxm`: {e}"),
            });
        }
        Err(_) => {
            return Ok(PluginStatus::Invalid {
                path: dest,
                reason: "corrupt `.rbxm` triggered binary parser error".to_string(),
            });
        }
    };

    let expected_source = assets::plugin_source();
    let installed_source = extract_plugin_script_source(&dom);
    match installed_source {
        Some(source) if normalize_lf(&source) == normalize_lf(expected_source.as_ref()) => {
            Ok(PluginStatus::UpToDate {
                path: dest,
                version: env!("CARGO_PKG_VERSION"),
            })
        }
        Some(_) => Ok(PluginStatus::Outdated {
            path: dest,
            version: env!("CARGO_PKG_VERSION"),
        }),
        None => Ok(PluginStatus::Invalid {
            path: dest,
            reason: "missing `RoGrid/init` Script inside `.rbxm`".to_string(),
        }),
    }
}

/// Exports `RoGrid.rbxm` to a given output file path atomically, refusing symlinks/junctions.
pub fn export_plugin(out_path: &Path) -> Result<PathBuf, Diagnostic> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_dir_not_symlink(parent)?;
    }
    let bytes = build_plugin_rbxm_bytes()?;
    write_file_atomically_no_symlink(out_path, &bytes)?;
    Ok(out_path.to_path_buf())
}

fn resolve_target_dirs(custom_dir: Option<&Path>) -> Result<Vec<PathBuf>, Diagnostic> {
    if let Some(dir) = custom_dir {
        return Ok(vec![dir.to_path_buf()]);
    }
    let dirs = default_studio_plugins_dirs();
    if dirs.is_empty() {
        return Err(Diagnostic::error(
            codes::PLUGIN_ERROR,
            "could not determine the default Roblox Studio Plugins directory on this platform",
        )
        .with_help("pass `--path <plugins-dir>` or set the `ROGRID_PLUGINS_DIR` environment variable to your Roblox Studio Plugins folder"));
    }
    Ok(dirs)
}

fn resolve_target_dir(custom_dir: Option<&Path>) -> Result<PathBuf, Diagnostic> {
    resolve_target_dirs(custom_dir).map(|mut dirs| dirs.remove(0))
}

fn ensure_dir_not_symlink(dir: &Path) -> Result<(), Diagnostic> {
    // Check existing path and any parent we might create without rejecting OS root symlinks
    // (like macOS `/var` -> `/private/var`).
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if fs_util::is_symlink_or_reparse(&meta) {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "refusing to write through symlink/junction directory `{}`",
                    fs_util::to_posix(dir)
                ),
            ));
        }
        if !meta.is_dir() {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "target directory `{}` exists and is not a directory",
                    fs_util::to_posix(dir)
                ),
            ));
        }
        return Ok(());
    }

    // Walk ancestors up to the first existing ancestor to ensure no symlink blocks creation.
    let mut missing_tail = Vec::new();
    let mut cursor = dir.to_path_buf();
    while !cursor.as_os_str().is_empty() {
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if fs_util::is_symlink_or_reparse(&meta) {
                    return Err(Diagnostic::error(
                        codes::FS_UNSAFE_PATH,
                        format!(
                            "refusing to traverse symlink/junction `{}`",
                            fs_util::to_posix(&cursor)
                        ),
                    ));
                }
                if !meta.is_dir() {
                    return Err(Diagnostic::error(
                        codes::FS_UNSAFE_PATH,
                        format!(
                            "ancestor `{}` is not a directory",
                            fs_util::to_posix(&cursor)
                        ),
                    ));
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(name) = cursor.file_name() {
                    missing_tail.push(name.to_os_string());
                }
                if !cursor.pop() {
                    break;
                }
            }
            Err(e) => {
                return Err(Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!("failed to inspect `{}`: {e}", fs_util::to_posix(&cursor)),
                ));
            }
        }
    }

    for seg in missing_tail.into_iter().rev() {
        cursor.push(seg);
        fs::create_dir(&cursor).map_err(|e| {
            Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "failed to create directory `{}`: {e}",
                    fs_util::to_posix(&cursor)
                ),
            )
        })?;
    }

    Ok(())
}

fn write_file_atomically_no_symlink(dest: &Path, content: &[u8]) -> Result<(), Diagnostic> {
    fs_util::atomic_write_no_symlink(dest, ".rogrid-plugin-tmp", content)
}

fn extract_plugin_script_source(dom: &WeakDom) -> Option<String> {
    let root = dom.root();
    for &child_ref in root.children() {
        let folder = dom.get_by_ref(child_ref)?;
        if folder.class.as_str() == "Folder" && folder.name == "RoGrid" {
            for &script_ref in folder.children() {
                if let Some(script) = dom.get_by_ref(script_ref)
                    && script.class.as_str() == "Script"
                    && script.name == "init"
                    && let Some(Variant::String(src)) = script.properties.get(&"Source".into())
                {
                    return Some(src.clone());
                }
            }
        }
    }
    None
}

fn normalize_lf(s: &str) -> String {
    s.replace("\r\n", "\n")
}
