use std::fs;
use std::path::{Component, Path, PathBuf};

use walkdir::WalkDir;

/// Result of checking a target path against the real filesystem casing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathResolution {
    /// Exact match on disk (including exact filename casing on Windows/macOS).
    Exact(PathBuf),
    /// File exists on a case-insensitive filesystem, but the casing differs!
    CaseMismatch {
        requested: String,
        actual: String,
        actual_path: PathBuf,
    },
    /// Path does not exist at all.
    NotFound,
}

/// Converts a relative path to POSIX `/` notation.
pub fn to_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Canonicalizes a path and strips the Windows `\\?\` verbatim prefix if present,
/// so external tools like Rojo and terminal diagnostics get clean paths.
pub fn canonicalize_clean(path: &Path) -> PathBuf {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    resolved
}

/// Collects all `.luau` files under `root`, sorted deterministically by POSIX path.
pub fn collect_luau_files(root: &Path) -> Vec<PathBuf> {
    if !root.exists() {
        return Vec::new();
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(root).into_iter().filter_map(Result::ok) {
        if entry.file_type().is_file() {
            if entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "luau")
            {
                files.push(entry.into_path());
            }
        }
    }
    files.sort_by(|a, b| to_posix(a).cmp(&to_posix(b)));
    files
}

/// Computes the canonical RoGrid module path (e.g. `Lobby`, `ui/Notifications`, `main`)
/// and whether the file is an `init.luau`.
pub fn module_path_from_file(realm_root: &Path, file: &Path) -> Option<(String, bool)> {
    let rel = file.strip_prefix(realm_root).ok()?;
    let rel_posix = to_posix(rel);
    if let Some(prefix) = rel_posix.strip_suffix("/init.luau") {
        Some((prefix.to_string(), true))
    } else if rel_posix == "init.luau" {
        Some(("init".to_string(), true))
    } else {
        rel_posix
            .strip_suffix(".luau")
            .map(|s| (s.to_string(), false))
    }
}

/// Verifies every path component of `rel_segments` under `base_dir` against actual
/// directory entries on disk so Windows case-insensitive lookups never silently pass.
pub fn resolve_exact_path(base_dir: &Path, rel_segments: &[&str]) -> PathResolution {
    if !base_dir.exists() {
        return PathResolution::NotFound;
    }

    let mut current = base_dir.to_path_buf();
    let mut actual_segments: Vec<String> = Vec::with_capacity(rel_segments.len());
    let mut had_case_mismatch = false;

    for seg in rel_segments {
        let Ok(entries) = fs::read_dir(&current) else {
            return PathResolution::NotFound;
        };

        let mut exact_match = None;
        let mut ci_match = None;

        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == *seg {
                exact_match = Some((name, entry.path()));
                break;
            } else if name.eq_ignore_ascii_case(seg) {
                ci_match = Some((name, entry.path()));
            }
        }

        if let Some((name, path)) = exact_match {
            actual_segments.push(name);
            current = path;
        } else if let Some((name, path)) = ci_match {
            had_case_mismatch = true;
            actual_segments.push(name);
            current = path;
        } else {
            return PathResolution::NotFound;
        }
    }

    if had_case_mismatch {
        PathResolution::CaseMismatch {
            requested: rel_segments.join("/"),
            actual: actual_segments.join("/"),
            actual_path: current,
        }
    } else {
        PathResolution::Exact(current)
    }
}

/// Resolves a Luau module path (e.g. `ui/Notifications`) under `base_dir`, checking
/// `<path>.luau` and `<path>/init.luau` with strict case sensitivity.
pub fn resolve_luau_module(base_dir: &Path, module_rel: &str) -> PathResolution {
    let clean = module_rel.trim_matches('/');
    if clean.is_empty() {
        return resolve_exact_path(base_dir, &["init.luau"]);
    }

    let parts: Vec<&str> = clean.split('/').collect();

    // Try `<parts...>.luau`
    let mut file_parts: Vec<String> = parts.iter().map(|s| (*s).to_string()).collect();
    if let Some(last) = file_parts.last_mut() {
        last.push_str(".luau");
    }
    let file_refs: Vec<&str> = file_parts.iter().map(String::as_str).collect();
    match resolve_exact_path(base_dir, &file_refs) {
        PathResolution::Exact(p) => return PathResolution::Exact(p),
        PathResolution::CaseMismatch {
            requested,
            actual,
            actual_path,
        } => {
            return PathResolution::CaseMismatch {
                requested: requested
                    .strip_suffix(".luau")
                    .unwrap_or(&requested)
                    .to_string(),
                actual: actual.strip_suffix(".luau").unwrap_or(&actual).to_string(),
                actual_path,
            };
        }
        PathResolution::NotFound => {}
    }

    // Try `<parts...>/init.luau`
    let mut dir_refs: Vec<&str> = parts;
    dir_refs.push("init.luau");
    match resolve_exact_path(base_dir, &dir_refs) {
        PathResolution::Exact(p) => PathResolution::Exact(p),
        PathResolution::CaseMismatch {
            requested,
            actual,
            actual_path,
        } => PathResolution::CaseMismatch {
            requested: requested
                .strip_suffix("/init.luau")
                .unwrap_or(&requested)
                .to_string(),
            actual: actual
                .strip_suffix("/init.luau")
                .unwrap_or(&actual)
                .to_string(),
            actual_path,
        },
        PathResolution::NotFound => PathResolution::NotFound,
    }
}

/// Normalizes a path by lexically resolving `.` and `..` without touching the filesystem.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}
