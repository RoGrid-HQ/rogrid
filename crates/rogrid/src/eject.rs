use std::fs;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::check_project_with_wire_override;
use crate::config::WireEncoding;
use crate::diagnostics::{Diagnostic, codes};
use crate::emitter::EmitMode;
use crate::emitter::project::{ReplicatedFirstLayout, build_rojo_project_json_value};
use crate::fs_util;

#[derive(Debug, Clone, Default)]
pub struct EjectOptions {
    pub force: bool,
    pub wire: Option<WireEncoding>,
}

pub struct EjectResult {
    pub project_name: String,
    pub ejected_dir: PathBuf,
    pub project_json: PathBuf,
    pub files_copied: usize,
    pub wire: WireEncoding,
    pub has_buffer_endpoints: bool,
}

/// Materializes a standalone Rojo project (`ejected/` + root `default.project.json`)
/// containing all compiled Luau scripts, generated net proxies, schema validators,
/// auto-boot scripts, and the bundled RoGrid runtime — giving teams a zero-lock-in exit ramp.
pub fn eject_project(
    project_root: &Path,
    options: EjectOptions,
) -> Result<EjectResult, Vec<Diagnostic>> {
    let check =
        check_project_with_wire_override(project_root, None, EmitMode::Release, 0, options.wire)?;

    let ejected_dir = project_root.join("ejected");
    let project_json = project_root.join("default.project.json");

    // Refuse symlinks/junctions on eject targets before inspecting or overwriting
    fs_util::ensure_no_symlink_or_escape(project_root, &ejected_dir).map_err(|d| vec![d])?;
    fs_util::ensure_no_symlink_or_escape(project_root, &project_json).map_err(|d| vec![d])?;

    if !options.force {
        if ejected_dir.exists() {
            return Err(vec![
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!(
                        "`{}` already exists; refusing to overwrite without `--force`",
                        ejected_dir.display()
                    ),
                )
                .with_help("re-run with `rogrid eject --force` to overwrite"),
            ]);
        }
        if project_json.exists() {
            return Err(vec![
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!(
                        "`{}` already exists; refusing to overwrite without `--force`",
                        project_json.display()
                    ),
                )
                .with_help("re-run with `rogrid eject --force` to overwrite"),
            ]);
        }
    }

    fs_util::safe_remove_dir_all(project_root, &ejected_dir).map_err(|d| vec![d])?;

    let files_copied = copy_dir_recursive_safe(project_root, &check.emitted.out_dir, &ejected_dir)
        .map_err(|d| vec![d])?;

    let standalone_json = build_rojo_project_json_value(
        &check.ir.project_name,
        project_root,
        &check.config,
        "ejected",
        "",
        ReplicatedFirstLayout::from_ir(&check.ir),
    );
    let pretty = serde_json::to_string_pretty(&standalone_json).map_err(|e| {
        vec![Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to serialize standalone `default.project.json`: {e}"),
        )]
    })?;
    fs_util::safe_write_file(project_root, &project_json, format!("{pretty}\n"))
        .map_err(|d| vec![d])?;

    Ok(EjectResult {
        project_name: check.ir.project_name.clone(),
        ejected_dir,
        project_json,
        files_copied,
        wire: check.ir.wire,
        has_buffer_endpoints: check.ir.has_any_buffer_endpoint(),
    })
}

fn copy_dir_recursive_safe(
    project_root: &Path,
    src: &Path,
    dst: &Path,
) -> Result<usize, Diagnostic> {
    let mut copied = 0usize;
    fs_util::safe_create_dir_all(project_root, dst)?;
    for entry in WalkDir::new(src)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| {
            Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!("failed to inspect `{}`: {e}", entry.path().display()),
            )
        })?;
        if fs_util::is_symlink_or_reparse(&meta) {
            return Err(Diagnostic::error(
                codes::FS_UNSAFE_PATH,
                format!(
                    "refusing to copy symlink/junction `{}`",
                    entry.path().display()
                ),
            ));
        }

        let rel = entry.path().strip_prefix(src).unwrap();
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs_util::safe_create_dir_all(project_root, &target)?;
        } else if entry.file_type().is_file() {
            let bytes = fs::read(entry.path()).map_err(|e| {
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!("failed to read `{}`: {e}", entry.path().display()),
                )
            })?;
            fs_util::safe_write_file(project_root, &target, bytes)?;
            copied += 1;
        }
    }
    Ok(copied)
}
