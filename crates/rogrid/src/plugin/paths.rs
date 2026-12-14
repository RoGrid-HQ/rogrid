use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Environment variable overriding the default Roblox Studio Plugins directory on any platform.
pub const PLUGINS_DIR_ENV: &str = "ROGRID_PLUGINS_DIR";

/// Known Linux Roblox Studio runners.
/// Update this list when the Linux Roblox community adopts a new runner or changes paths.
#[derive(Debug, Clone, Copy)]
enum LinuxRunner {
    /// Fixed Roblox data directory relative to `$HOME` (contains `Plugins/`).
    RobloxDir(&'static str),
    /// Wine-style `drive_c/users` directory relative to `$HOME`
    /// (`<user>/AppData/Local/Roblox/Plugins`).
    WineUsersDir(&'static str),
}

const LINUX_RUNNERS: &[LinuxRunner] = &[
    // TuxBlox: ~/.tuxblox/roblox/Plugins
    LinuxRunner::RobloxDir(".tuxblox/roblox"),
    // Vinegar (Flatpak)
    LinuxRunner::WineUsersDir(
        ".var/app/org.vinegarhq.Vinegar/data/vinegar/prefixes/studio/drive_c/users",
    ),
    // Vinegar (native XDG data dir)
    LinuxRunner::WineUsersDir(".local/share/vinegar/prefixes/studio/drive_c/users"),
];

/// Returns all default Roblox Studio Plugins directories for the current platform:
/// 1. `ROGRID_PLUGINS_DIR` environment variable (any platform), if set and non-empty.
/// 2. Windows: `%LOCALAPPDATA%\Roblox\Plugins`.
/// 3. macOS: `$HOME/Documents/Roblox/Plugins`.
/// 4. Linux: all detected TuxBlox and Vinegar Studio installations (including fresh installs
///    where the parent `roblox` / `Roblox` folder exists but `Plugins/` has not been created yet).
///
/// Returns an empty `Vec` on headless Linux environments where none of those exist.
pub fn default_studio_plugins_dirs() -> Vec<PathBuf> {
    if let Some(override_dir) = std::env::var_os(PLUGINS_DIR_ENV).filter(|v| !v.is_empty()) {
        return vec![PathBuf::from(override_dir)];
    }

    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .map(|p| windows_studio_plugins_dir(&p))
            .into_iter()
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .map(|p| macos_studio_plugins_dir(&p))
            .into_iter()
            .collect()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        detect_linux_studio_plugins_dirs()
    }
}

/// Returns the first default Roblox Studio Plugins directory, if any.
pub fn default_studio_plugins_dir() -> Option<PathBuf> {
    default_studio_plugins_dirs().into_iter().next()
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn windows_studio_plugins_dir(local_appdata: &Path) -> PathBuf {
    local_appdata.join("Roblox").join("Plugins")
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn macos_studio_plugins_dir(home: &Path) -> PathBuf {
    home.join("Documents").join("Roblox").join("Plugins")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn detect_linux_studio_plugins_dirs() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    detect_linux_studio_plugins_dirs_in(&home, std::env::var("USER").ok().as_deref())
}

/// Detects all Linux Roblox Studio Plugins directories under `home`.
///
/// Recognizes runners where either `<roblox_dir>/Plugins` already exists or `<roblox_dir>`
/// exists and `Plugins` has not yet been created (so `rogrid plugin install` can create it).
pub fn detect_linux_studio_plugins_dirs_in(home: &Path, username: Option<&str>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();

    for runner in LINUX_RUNNERS {
        match runner {
            LinuxRunner::RobloxDir(rel) => {
                consider_roblox_dir(&join_rel(home, rel), &mut seen, &mut found);
            }
            LinuxRunner::WineUsersDir(rel) => {
                let users_dir = join_rel(home, rel);
                if let Some(user) = username.filter(|u| !u.is_empty()) {
                    let roblox_dir = users_dir
                        .join(user)
                        .join("AppData")
                        .join("Local")
                        .join("Roblox");
                    consider_roblox_dir(&roblox_dir, &mut seen, &mut found);
                }
                if let Ok(entries) = fs::read_dir(&users_dir) {
                    let mut dirs: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.is_dir())
                        .collect();
                    dirs.sort();
                    for user_dir in dirs {
                        let roblox_dir = user_dir.join("AppData").join("Local").join("Roblox");
                        consider_roblox_dir(&roblox_dir, &mut seen, &mut found);
                    }
                }
            }
        }
    }

    found
}

/// Detects the first Linux Roblox Studio Plugins directory under `home`, if any.
pub fn detect_linux_studio_plugins_dir_in(home: &Path, username: Option<&str>) -> Option<PathBuf> {
    detect_linux_studio_plugins_dirs_in(home, username)
        .into_iter()
        .next()
}

fn join_rel(base: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .fold(base.to_path_buf(), |p, seg| p.join(seg))
}

fn consider_roblox_dir(roblox_dir: &Path, seen: &mut BTreeSet<PathBuf>, out: &mut Vec<PathBuf>) {
    let plugins = roblox_dir.join("Plugins");
    let usable = if plugins.is_dir() {
        true
    } else {
        roblox_dir.is_dir()
            && matches!(
                fs::symlink_metadata(&plugins),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            )
    };
    if !usable {
        return;
    }
    // Deduplicate by canonical parent directory so symlinked runner aliases (for example
    // `~/.local/share/vinegar` -> Flatpak data dir) are only targeted once, while keeping
    // the non-canonical `plugins` path intact for downstream symlink safety checks.
    let dedup_key = fs::canonicalize(roblox_dir)
        .map(|canon| canon.join("Plugins"))
        .unwrap_or_else(|_| plugins.clone());
    if seen.insert(dedup_key) {
        out.push(plugins);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_and_macos_default_helpers_build_expected_paths() {
        assert_eq!(
            windows_studio_plugins_dir(Path::new("/users/alice/AppData/Local")),
            PathBuf::from("/users/alice/AppData/Local/Roblox/Plugins")
        );
        assert_eq!(
            macos_studio_plugins_dir(Path::new("/Users/alice")),
            PathBuf::from("/Users/alice/Documents/Roblox/Plugins")
        );
    }
}
