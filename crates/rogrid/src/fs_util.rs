use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use walkdir::WalkDir;

use crate::diagnostics::{Diagnostic, codes};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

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

/// Returns `true` if `meta` represents a symlink or (on Windows) an NTFS reparse point / junction.
#[cfg(windows)]
pub fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

/// Returns `true` if `meta` represents a symlink.
#[cfg(not(windows))]
pub fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Verifies that `target` resolves strictly inside `project_root` and that neither `target`
/// nor any intermediate path segment inside `project_root` is a symlink or Windows junction.
pub fn ensure_no_symlink_or_escape(
    project_root: &Path,
    target: &Path,
) -> Result<PathBuf, Diagnostic> {
    let canon_root = canonicalize_clean(project_root);
    let norm_root = normalize_lexical(project_root);
    let abs_target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        canon_root.join(target)
    };
    let raw_norm_target = normalize_lexical(&abs_target);

    // Rebase un-canonicalized absolute paths rooted at `project_root` onto `canon_root`
    // (handles Windows 8.3 short paths like `RUNNER~1` vs `runneradmin` and macOS `/var` -> `/private/var`).
    let (norm_target, rel) = if let Some(rel) = strip_prefix_clean(&raw_norm_target, &canon_root) {
        (raw_norm_target, rel)
    } else if let Some(rel) = strip_prefix_clean(&raw_norm_target, &norm_root) {
        (normalize_lexical(&canon_root.join(&rel)), rel)
    } else {
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "refusing to access path `{}` outside project root `{}`",
                to_posix(&raw_norm_target),
                to_posix(&canon_root)
            ),
        ));
    };

    // Check every segment inside `project_root` via symlink_metadata
    let mut cursor = canon_root.clone();
    let mut deepest_existing = canon_root.clone();
    for comp in rel.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(seg) => {
                cursor.push(seg);
                match fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if is_symlink_or_reparse(&meta) {
                            return Err(Diagnostic::error(
                                codes::FS_UNSAFE_PATH,
                                format!(
                                    "refusing to traverse or modify symlink/junction `{}`",
                                    to_posix(&cursor)
                                ),
                            )
                            .with_help(
                                "remove the symlink or junction inside the project directory before running RoGrid",
                            ));
                        }
                        deepest_existing = cursor.clone();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => {
                        return Err(Diagnostic::error(
                            codes::FS_UNSAFE_PATH,
                            format!("failed to inspect `{}`: {e}", to_posix(&cursor)),
                        ));
                    }
                }
            }
            _ => {
                return Err(Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!(
                        "refusing invalid path component in `{}`",
                        to_posix(&norm_target)
                    ),
                ));
            }
        }
    }

    // Verify canonical deepest existing ancestor stays inside canonical project root
    let canon_existing = canonicalize_clean(&deepest_existing);
    if !path_starts_with_clean(&canon_existing, &canon_root) {
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "canonical path `{}` escapes project root `{}`",
                to_posix(&canon_existing),
                to_posix(&canon_root)
            ),
        ));
    }

    Ok(norm_target)
}

/// Safely creates a directory tree inside `project_root`, refusing symlinks and junctions.
pub fn safe_create_dir_all(project_root: &Path, dir: &Path) -> Result<PathBuf, Diagnostic> {
    let safe_dir = ensure_no_symlink_or_escape(project_root, dir)?;
    fs::create_dir_all(&safe_dir).map_err(|e| {
        Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!("failed to create directory `{}`: {e}", to_posix(&safe_dir)),
        )
    })?;
    ensure_no_symlink_or_escape(project_root, &safe_dir)
}

/// Safely deletes a directory inside `project_root` after verifying neither the directory
/// nor any descendant inside it is a symlink or Windows junction.
pub fn safe_remove_dir_all(project_root: &Path, dir: &Path) -> Result<(), Diagnostic> {
    let canon_root = canonicalize_clean(project_root);
    let safe_dir = ensure_no_symlink_or_escape(project_root, dir)?;
    if paths_equal_clean(&safe_dir, &canon_root) {
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            "refusing to delete project root directory",
        ));
    }

    match fs::symlink_metadata(&safe_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!("failed to inspect `{}`: {e}", to_posix(&safe_dir)),
            ));
        }
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                return Err(Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!(
                        "refusing to remove symlink/junction `{}`",
                        to_posix(&safe_dir)
                    ),
                ));
            }
        }
    }

    // Refuse if any descendant is a symlink/junction so recursive removal can never cross links.
    for entry in WalkDir::new(&safe_dir).follow_links(false) {
        let entry = entry.map_err(|e| {
            Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!("failed to walk `{}`: {e}", to_posix(&safe_dir)),
            )
        })?;
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| {
            Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!("failed to inspect `{}`: {e}", to_posix(entry.path())),
            )
        })?;
        if is_symlink_or_reparse(&meta) {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "refusing to remove directory containing symlink/junction `{}`",
                    to_posix(entry.path())
                ),
            ));
        }
    }

    fs::remove_dir_all(&safe_dir).map_err(|e| {
        Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!("failed to remove directory `{}`: {e}", to_posix(&safe_dir)),
        )
    })
}

/// Safely removes a single file inside `project_root`, refusing symlinks and junctions.
pub fn safe_remove_file(project_root: &Path, path: &Path) -> Result<(), Diagnostic> {
    let safe_path = ensure_no_symlink_or_escape(project_root, path)?;
    match fs::symlink_metadata(&safe_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!("failed to inspect `{}`: {e}", to_posix(&safe_path)),
        )),
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                return Err(Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!(
                        "refusing to remove symlink/junction `{}`",
                        to_posix(&safe_path)
                    ),
                ));
            }
            fs::remove_file(&safe_path).map_err(|e| {
                Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!("failed to remove `{}`: {e}", to_posix(&safe_path)),
                )
            })
        }
    }
}

/// Safely writes a file inside `project_root` using a same-directory temp file + rename
/// after verifying no ancestor or target path is a symlink/junction.
/// Creates a brand-new temporary file in `parent` using `create_new(true)` and an unpredictable
/// suffix so pre-planted symlinks cannot redirect the write.
pub fn write_exclusive_temp_file(
    parent: &Path,
    prefix: &str,
    content: &[u8],
) -> Result<PathBuf, Diagnostic> {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::io::Write as _;
    use std::time::{SystemTime, UNIX_EPOCH};

    for _ in 0..16 {
        let id = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        hasher.write_u64(id);
        hasher.write_u128(nanos);
        let nonce = hasher.finish();
        let tmp_path = parent.join(format!("{prefix}-{nonce:016x}"));

        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(mut file) => {
                if let Err(e) = file.write_all(content).and_then(|()| file.flush()) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(Diagnostic::error(
                        codes::FS_UNSAFE_PATH,
                        format!(
                            "failed to write temporary file `{}`: {e}",
                            to_posix(&tmp_path)
                        ),
                    ));
                }
                return Ok(tmp_path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(Diagnostic::error(
                    codes::FS_UNSAFE_PATH,
                    format!(
                        "failed to create temporary file in `{}`: {e}",
                        to_posix(parent)
                    ),
                ));
            }
        }
    }

    Err(Diagnostic::error(
        codes::FS_UNSAFE_PATH,
        format!(
            "failed to allocate unique temporary file in `{}` after 16 attempts",
            to_posix(parent)
        ),
    ))
}

/// Atomically writes `content` to `dest` via an exclusive temporary file in `dest`'s parent,
/// refusing to follow or overwrite symlinks/junctions (or existing directories).
pub fn atomic_write_no_symlink(
    dest: &Path,
    tmp_prefix: &str,
    content: &[u8],
) -> Result<(), Diagnostic> {
    if let Ok(meta) = fs::symlink_metadata(dest) {
        if is_symlink_or_reparse(&meta) {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "refusing to overwrite symlink/junction `{}`",
                    to_posix(dest)
                ),
            ));
        }
        if meta.is_dir() {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!("refusing to overwrite directory `{}`", to_posix(dest)),
            ));
        }
    }

    let parent = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if let Ok(meta) = fs::symlink_metadata(parent)
        && is_symlink_or_reparse(&meta)
    {
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "refusing to write inside symlink/junction `{}`",
                to_posix(parent)
            ),
        ));
    }

    let tmp_path = write_exclusive_temp_file(parent, tmp_prefix, content)?;

    // Final non-symlink check immediately before replacing destination
    if let Ok(meta) = fs::symlink_metadata(dest)
        && is_symlink_or_reparse(&meta)
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!(
                "refusing to overwrite symlink/junction `{}`",
                to_posix(dest)
            ),
        ));
    }

    if let Err(rename_err) = fs::rename(&tmp_path, dest) {
        // On Windows, replacing an existing file can fail if destination is read-only;
        // verify it is still a regular non-symlink file before retrying.
        if let Ok(meta) = fs::symlink_metadata(dest)
            && !is_symlink_or_reparse(&meta)
            && meta.is_file()
            && fs::remove_file(dest).is_ok()
            && fs::rename(&tmp_path, dest).is_ok()
        {
            return Ok(());
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!("failed to replace `{}`: {rename_err}", to_posix(dest)),
        ));
    }

    Ok(())
}

pub fn safe_write_file(
    project_root: &Path,
    path: &Path,
    content: impl AsRef<[u8]>,
) -> Result<(), Diagnostic> {
    let safe_path = ensure_no_symlink_or_escape(project_root, path)?;
    let parent = safe_path.parent().ok_or_else(|| {
        Diagnostic::error(
            codes::FS_UNSAFE_PATH,
            format!("invalid target path `{}`", to_posix(&safe_path)),
        )
    })?;
    safe_create_dir_all(project_root, parent)?;
    atomic_write_no_symlink(&safe_path, ".rogrid-tmp", content.as_ref())
}

/// Like `safe_write_file`, but skips the atomic temp-file write and rename when the existing
/// regular non-symlink file already contains byte-identical content.
pub fn safe_write_file_if_changed(
    project_root: &Path,
    path: &Path,
    content: impl AsRef<[u8]>,
) -> Result<bool, Diagnostic> {
    let bytes = content.as_ref();
    let safe_path = ensure_no_symlink_or_escape(project_root, path)?;
    if let Ok(meta) = fs::symlink_metadata(&safe_path)
        && !is_symlink_or_reparse(&meta)
        && meta.is_file()
        && meta.len() == bytes.len() as u64
        && fs::read(&safe_path).is_ok_and(|old| old == bytes)
    {
        return Ok(false);
    }
    safe_write_file(project_root, path, bytes)?;
    Ok(true)
}

fn path_starts_with_clean(path: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        let p = to_posix(path).to_ascii_lowercase();
        let b = to_posix(base).to_ascii_lowercase();
        let b_trimmed = b.trim_end_matches('/');
        p == b_trimmed || p.starts_with(&format!("{b_trimmed}/"))
    }
    #[cfg(not(windows))]
    {
        path.starts_with(base)
    }
}

fn paths_equal_clean(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        to_posix(a)
            .trim_end_matches('/')
            .eq_ignore_ascii_case(to_posix(b).trim_end_matches('/'))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn strip_prefix_clean(path: &Path, base: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(base) {
        return Some(rel.to_path_buf());
    }
    #[cfg(windows)]
    {
        let p = to_posix(path);
        let b = to_posix(base);
        let b_trimmed = b.trim_end_matches('/');
        if p.eq_ignore_ascii_case(b_trimmed) {
            return Some(PathBuf::new());
        }
        let p_lower = p.to_ascii_lowercase();
        let b_prefix = format!("{}/", b_trimmed.to_ascii_lowercase());
        if p_lower.starts_with(&b_prefix) {
            return Some(PathBuf::from(&p[b_prefix.len()..]));
        }
    }
    None
}

/// Collects all `.luau` files under `root`, sorted deterministically by POSIX path.
/// Does not follow symlinks or junctions.
pub fn collect_luau_files(root: &Path) -> Vec<PathBuf> {
    if !root.exists() {
        return Vec::new();
    }
    if let Ok(meta) = fs::symlink_metadata(root)
        && is_symlink_or_reparse(&meta)
    {
        return Vec::new();
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        if let Ok(meta) = fs::symlink_metadata(entry.path())
            && is_symlink_or_reparse(&meta)
        {
            continue;
        }
        if entry.file_type().is_file()
            && entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "luau")
        {
            files.push(entry.into_path());
        }
    }
    files.sort_by_key(|a| to_posix(a));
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

fn strip_suffix_ignore_ascii_case<'a>(s: &'a str, suffix: &str) -> &'a str {
    if s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix) {
        &s[..s.len() - suffix.len()]
    } else {
        s
    }
}

fn resolve_module_with_exts(
    base_dir: &Path,
    module_rel: &str,
    file_exts: &[&str],
    init_files: &[&str],
) -> PathResolution {
    let clean = module_rel.trim_matches('/');
    let mut first_mismatch: Option<PathResolution> = None;

    if clean.is_empty() {
        for init_name in init_files {
            match resolve_exact_path(base_dir, &[init_name]) {
                PathResolution::Exact(p) => return PathResolution::Exact(p),
                mismatch @ PathResolution::CaseMismatch { .. } => {
                    if first_mismatch.is_none() {
                        first_mismatch = Some(mismatch);
                    }
                }
                PathResolution::NotFound => {}
            }
        }
        return first_mismatch.unwrap_or(PathResolution::NotFound);
    }

    let parts: Vec<&str> = clean.split('/').collect();

    for ext in file_exts {
        let mut file_parts: Vec<String> = parts.iter().map(|s| (*s).to_string()).collect();
        if let Some(last) = file_parts.last_mut() {
            last.push_str(ext);
        }
        let file_refs: Vec<&str> = file_parts.iter().map(String::as_str).collect();
        match resolve_exact_path(base_dir, &file_refs) {
            PathResolution::Exact(p) => return PathResolution::Exact(p),
            PathResolution::CaseMismatch {
                requested,
                actual,
                actual_path,
            } => {
                if first_mismatch.is_none() {
                    first_mismatch = Some(PathResolution::CaseMismatch {
                        requested: strip_suffix_ignore_ascii_case(&requested, ext).to_string(),
                        actual: strip_suffix_ignore_ascii_case(&actual, ext).to_string(),
                        actual_path,
                    });
                }
            }
            PathResolution::NotFound => {}
        }
    }

    for init_name in init_files {
        let mut dir_refs: Vec<&str> = parts.clone();
        dir_refs.push(init_name);
        let init_suffix = format!("/{init_name}");
        match resolve_exact_path(base_dir, &dir_refs) {
            PathResolution::Exact(p) => return PathResolution::Exact(p),
            PathResolution::CaseMismatch {
                requested,
                actual,
                actual_path,
            } => {
                if first_mismatch.is_none() {
                    first_mismatch = Some(PathResolution::CaseMismatch {
                        requested: strip_suffix_ignore_ascii_case(&requested, &init_suffix)
                            .to_string(),
                        actual: strip_suffix_ignore_ascii_case(&actual, &init_suffix).to_string(),
                        actual_path,
                    });
                }
            }
            PathResolution::NotFound => {}
        }
    }

    first_mismatch.unwrap_or(PathResolution::NotFound)
}

/// Resolves a user Luau module path (e.g. `ui/Notifications`) under `base_dir`, checking
/// `<path>.luau` and `<path>/init.luau` with strict case sensitivity.
pub fn resolve_luau_module(base_dir: &Path, module_rel: &str) -> PathResolution {
    resolve_module_with_exts(base_dir, module_rel, &[".luau"], &["init.luau"])
}

/// Resolves a third-party package module path under `Packages/` or `ServerPackages/`,
/// accepting both `.luau` and Wally-generated `.lua` linker files with strict case sensitivity.
pub fn resolve_package_module(base_dir: &Path, module_rel: &str) -> PathResolution {
    resolve_module_with_exts(
        base_dir,
        module_rel,
        &[".luau", ".lua"],
        &["init.luau", "init.lua"],
    )
}

fn dir_has_init_script(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(s) = fname.to_str() else {
            continue;
        };
        if (s.eq_ignore_ascii_case("init.luau") || s.eq_ignore_ascii_case("init.lua"))
            && entry.file_type().is_ok_and(|ft| ft.is_file())
        {
            return true;
        }
    }
    false
}

/// Searches `base_dir` in a single `read_dir` pass for a top-level package matching
/// `canonical_name` (exact casing first, then case-insensitive fallback), supporting
/// `.luau`, `.lua`, `/init.luau`, and `/init.lua`.
/// Returns the exact Roblox module stem name on disk (e.g. `"ProfileStore"` or `"profilestore"`).
pub fn find_package_module_exact_name(base_dir: &Path, canonical_name: &str) -> Option<String> {
    let entries = fs::read_dir(base_dir).ok()?;
    let mut fallback: Option<String> = None;

    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(fname_str) = fname.to_str() else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let stem = if ft.is_file() {
            let s1 = strip_suffix_ignore_ascii_case(fname_str, ".luau");
            if s1.len() != fname_str.len() {
                Some(s1)
            } else {
                let s2 = strip_suffix_ignore_ascii_case(fname_str, ".lua");
                if s2.len() != fname_str.len() {
                    Some(s2)
                } else {
                    None
                }
            }
        } else if ft.is_dir() && dir_has_init_script(&entry.path()) {
            Some(fname_str)
        } else {
            None
        };

        let Some(stem) = stem else {
            continue;
        };
        if stem == canonical_name {
            return Some(stem.to_string());
        }
        if stem.eq_ignore_ascii_case(canonical_name) {
            match &fallback {
                None => fallback = Some(stem.to_string()),
                Some(prev) if stem < prev.as_str() => fallback = Some(stem.to_string()),
                _ => {}
            }
        }
    }

    fallback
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
