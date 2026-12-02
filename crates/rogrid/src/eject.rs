use std::fs;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::check_project;
use crate::diagnostics::Diagnostic;
use crate::emitter::project::build_rojo_project_json_value;

#[derive(Debug, Clone, Default)]
pub struct EjectOptions {
    pub force: bool,
}

pub struct EjectResult {
    pub project_name: String,
    pub ejected_dir: PathBuf,
    pub project_json: PathBuf,
    pub files_copied: usize,
}

/// Materializes a standalone Rojo project (`ejected/` + root `default.project.json`)
/// containing all compiled Luau scripts, generated net proxies, schema validators,
/// auto-boot scripts, and the bundled RoGrid runtime — giving teams a zero-lock-in exit ramp.
pub fn eject_project(
    project_root: &Path,
    options: EjectOptions,
) -> Result<EjectResult, Vec<Diagnostic>> {
    let check = check_project(project_root)?;

    let ejected_dir = project_root.join("ejected");
    let project_json = project_root.join("default.project.json");

    if !options.force {
        if ejected_dir.exists() {
            return Err(vec![
                Diagnostic::error(
                    "RG030",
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
                    "RG030",
                    format!(
                        "`{}` already exists; refusing to overwrite without `--force`",
                        project_json.display()
                    ),
                )
                .with_help("re-run with `rogrid eject --force` to overwrite"),
            ]);
        }
    }

    if ejected_dir.exists() {
        fs::remove_dir_all(&ejected_dir).map_err(|e| {
            vec![Diagnostic::error(
                "RG030",
                format!("failed to clean {}: {e}", ejected_dir.display()),
            )]
        })?;
    }

    let files_copied = copy_dir_recursive(&check.emitted.out_dir, &ejected_dir).map_err(|e| {
        vec![Diagnostic::error(
            "RG030",
            format!("failed to copy compiled output to `ejected/`: {e}"),
        )]
    })?;

    let standalone_json = build_rojo_project_json_value(
        &check.ir.project_name,
        project_root,
        &check.config,
        "ejected",
        "",
    );
    let pretty = serde_json::to_string_pretty(&standalone_json).map_err(|e| {
        vec![Diagnostic::error(
            "RG030",
            format!("failed to serialize standalone `default.project.json`: {e}"),
        )]
    })?;
    fs::write(&project_json, format!("{pretty}\n")).map_err(|e| {
        vec![Diagnostic::error(
            "RG030",
            format!("failed to write {}: {e}", project_json.display()),
        )]
    })?;

    Ok(EjectResult {
        project_name: check.ir.project_name,
        ejected_dir,
        project_json,
        files_copied,
    })
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<usize> {
    let mut copied = 0usize;
    fs::create_dir_all(dst)?;
    for entry in WalkDir::new(src).into_iter().filter_map(Result::ok) {
        let rel = entry.path().strip_prefix(src).unwrap();
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
            copied += 1;
        }
    }
    Ok(copied)
}
