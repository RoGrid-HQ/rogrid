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

/// Environment variable overriding the default Roblox Studio Plugins directory on any platform.
pub const PLUGINS_DIR_ENV: &str = "ROGRID_PLUGINS_DIR";

/// Returns the default Roblox Studio Plugins directory:
/// 1. `ROGRID_PLUGINS_DIR` environment variable (any platform), if set and non-empty.
/// 2. Windows: `%LOCALAPPDATA%\Roblox\Plugins`.
/// 3. macOS: `$HOME/Documents/Roblox/Plugins`.
/// 4. Linux: existing Tuxblox (`~/.tuxblox/roblox/Plugins`) or Vinegar (Flatpak / native) Plugins dir.
///
/// Returns `None` on headless Linux environments where none of those exist.
pub fn default_studio_plugins_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os(PLUGINS_DIR_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(override_dir));
    }

    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .map(|p| p.join("Roblox").join("Plugins"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .map(|p| p.join("Documents").join("Roblox").join("Plugins"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        detect_linux_studio_plugins_dir()
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn detect_linux_studio_plugins_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    detect_linux_studio_plugins_dir_in(&home, std::env::var("USER").ok().as_deref())
}

pub fn detect_linux_studio_plugins_dir_in(home: &Path, username: Option<&str>) -> Option<PathBuf> {
    // 1. Tuxblox
    let tuxblox = home.join(".tuxblox").join("roblox").join("Plugins");
    if tuxblox.is_dir() {
        return Some(tuxblox);
    }

    // 2. Vinegar (Flatpak, then native XDG data dir)
    let vinegar_roots = [
        home.join(".var")
            .join("app")
            .join("org.vinegarhq.Vinegar")
            .join("data")
            .join("vinegar")
            .join("prefixes")
            .join("studio")
            .join("drive_c")
            .join("users"),
        home.join(".local")
            .join("share")
            .join("vinegar")
            .join("prefixes")
            .join("studio")
            .join("drive_c")
            .join("users"),
    ];

    for users_dir in &vinegar_roots {
        if let Some(user) = username.filter(|u| !u.is_empty()) {
            let candidate = users_dir
                .join(user)
                .join("AppData")
                .join("Local")
                .join("Roblox")
                .join("Plugins");
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
        if let Ok(entries) = fs::read_dir(users_dir) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for user_dir in dirs {
                let candidate = user_dir
                    .join("AppData")
                    .join("Local")
                    .join("Roblox")
                    .join("Plugins");
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

/// Returns `true` when we are on a platform with a default Studio Plugins folder
/// and `RoGrid.rbxm` is not yet installed there.
pub fn should_show_plugin_install_tip() -> bool {
    default_studio_plugins_dir().is_some_and(|dir| !dir.join(PLUGIN_FILENAME).exists())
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

/// If `RoGrid.rbxm` is already installed in Studio's Plugins folder and differs from the
/// current CLI's plugin source, reinstalls it automatically and returns the updated path.
/// Returns `Ok(None)` when already up to date, not installed, or on headless platforms.
pub fn sync_installed_plugin_if_outdated() -> Result<Option<PathBuf>, Diagnostic> {
    if default_studio_plugins_dir().is_none() {
        return Ok(None);
    }
    match plugin_status(None)? {
        PluginStatus::Outdated { .. } => install_plugin(None).map(Some),
        PluginStatus::UpToDate { .. }
        | PluginStatus::NotInstalled { .. }
        | PluginStatus::Invalid { .. } => Ok(None),
    }
}

/// Installs `RoGrid.rbxm` into the target Plugins folder (or default Studio Plugins folder).
/// Refuses symlinks and Windows junctions and writes atomically via temp file + rename.
pub fn install_plugin(custom_dir: Option<&Path>) -> Result<PathBuf, Diagnostic> {
    let dir = resolve_target_dir(custom_dir)?;
    ensure_dir_not_symlink(&dir)?;
    let dest = dir.join(PLUGIN_FILENAME);
    let bytes = build_plugin_rbxm_bytes()?;
    write_file_atomically_no_symlink(&dest, &bytes)?;
    Ok(dest)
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

fn resolve_target_dir(custom_dir: Option<&Path>) -> Result<PathBuf, Diagnostic> {
    if let Some(dir) = custom_dir {
        return Ok(dir.to_path_buf());
    }
    default_studio_plugins_dir().ok_or_else(|| {
        Diagnostic::error(
            codes::PLUGIN_ERROR,
            "could not determine the default Roblox Studio Plugins directory on this platform",
        )
        .with_help("pass `--path <plugins-dir>` or set the `ROGRID_PLUGINS_DIR` environment variable to your Roblox Studio Plugins folder")
    })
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
    if let Ok(meta) = fs::symlink_metadata(dest) {
        if fs_util::is_symlink_or_reparse(&meta) {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "refusing to overwrite symlink/junction `{}`",
                    fs_util::to_posix(dest)
                ),
            ));
        }
        if meta.is_dir() {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "refusing to overwrite directory `{}`",
                    fs_util::to_posix(dest)
                ),
            ));
        }
    }

    let parent = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if let Ok(meta) = fs::symlink_metadata(parent)
        && fs_util::is_symlink_or_reparse(&meta)
    {
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "refusing to write inside symlink/junction `{}`",
                fs_util::to_posix(parent)
            ),
        ));
    }

    let tmp_path = fs_util::write_exclusive_temp_file(parent, ".rogrid-plugin-tmp", content)?;

    if let Ok(meta) = fs::symlink_metadata(dest)
        && fs_util::is_symlink_or_reparse(&meta)
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "refusing to overwrite symlink/junction `{}`",
                fs_util::to_posix(dest)
            ),
        ));
    }

    if let Err(rename_err) = fs::rename(&tmp_path, dest) {
        if let Ok(meta) = fs::symlink_metadata(dest)
            && !fs_util::is_symlink_or_reparse(&meta)
            && meta.is_file()
            && fs::remove_file(dest).is_ok()
            && fs::rename(&tmp_path, dest).is_ok()
        {
            return Ok(());
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "failed to replace `{}`: {rename_err}",
                fs_util::to_posix(dest)
            ),
        ));
    }

    Ok(())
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
