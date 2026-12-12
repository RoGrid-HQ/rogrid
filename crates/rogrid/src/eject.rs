use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use walkdir::WalkDir;

use crate::config::{ResolvedPlaceConfig, RoGridConfig, SyncBackendKind, WireEncoding};
use crate::diagnostics::{Diagnostic, codes};
use crate::emitter::bootstrap::DevBootMeta;
use crate::emitter::project::{ReplicatedFirstLayout, build_rojo_project_json_value};
use crate::emitter::{self, EmitMode};
use crate::fs_util;
use crate::{parser, world};

const EJECT_MARKER_FILE: &str = ".rogrid-eject.json";

#[derive(Debug, Clone, Default)]
pub struct EjectOptions {
    pub force: bool,
    pub wire: Option<WireEncoding>,
    pub place: Option<String>,
}

pub struct EjectedPlace {
    pub place_id: String,
    pub ejected_dir: PathBuf,
    pub project_json: PathBuf,
    pub files_copied: usize,
    pub has_buffer_endpoints: bool,
}

pub struct EjectResult {
    pub project_name: String,
    pub is_multi_place: bool,
    pub sync: SyncBackendKind,
    pub ejected_dir: PathBuf,
    pub project_json: PathBuf,
    pub files_copied: usize,
    pub wire: WireEncoding,
    pub has_buffer_endpoints: bool,
    pub places: Vec<EjectedPlace>,
}

/// Materializes a standalone Rojo/Argon project (`ejected/` + `default.project.json`, or
/// `ejected/<id>/` + `<id>.project.json` for multi-place projects) containing all compiled Luau
/// scripts, generated net proxies, schema validators, auto-boot scripts, and the bundled RoGrid
/// runtime — giving teams a zero-lock-in exit ramp.
pub fn eject_project(
    project_root: &Path,
    options: EjectOptions,
) -> Result<EjectResult, Vec<Diagnostic>> {
    let mut config = RoGridConfig::load_from_dir(project_root).map_err(|d| vec![d])?;
    let tree_diags = config.validate_tree_targets_exist(project_root);
    if !tree_diags.is_empty() {
        return Err(tree_diags);
    }
    if let Some(wire) = options.wire {
        config.network.wire = wire;
    }

    let target_places: Vec<ResolvedPlaceConfig> = if let Some(id) = options.place.as_deref() {
        if !config.is_multi_place() {
            return Err(vec![Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`--place {id}` cannot be used because `[places]` is not configured in `rogrid.toml`"
                ),
            )]);
        }
        vec![
            config
                .resolve_place(Some(id), project_root)
                .map_err(|d| vec![d])?,
        ]
    } else {
        config.all_resolved_places()
    };

    let full_ir = parser::parse_project_with_wire_override(project_root, &config, options.wire)?;

    // Pre-check all destination targets before mutating anything on disk.
    let mut planned_targets: Vec<(ResolvedPlaceConfig, PathBuf, PathBuf, String)> =
        Vec::with_capacity(target_places.len());
    for place in target_places {
        let (ejected_dir, project_json, out_rel_from_json) = if place.is_multi_place {
            (
                project_root.join("ejected").join(&place.id),
                project_root.join(format!("{}.project.json", place.id)),
                format!("ejected/{}", place.id),
            )
        } else {
            (
                project_root.join("ejected"),
                project_root.join("default.project.json"),
                "ejected".to_string(),
            )
        };

        fs_util::ensure_no_symlink_or_escape(project_root, &ejected_dir).map_err(|d| vec![d])?;
        fs_util::ensure_no_symlink_or_escape(project_root, &project_json).map_err(|d| vec![d])?;

        let force_hint = match options.place.as_deref() {
            Some(id) => format!("re-run with `rogrid eject --place {id} --force` to overwrite"),
            None => "re-run with `rogrid eject --force` to overwrite".to_string(),
        };

        if ejected_dir.exists() {
            if !options.force {
                return Err(vec![
                    Diagnostic::error(
                        codes::BUILD_FAILED,
                        format!(
                            "`{}` already exists; refusing to overwrite without `--force`",
                            ejected_dir.display()
                        ),
                    )
                    .with_help(force_hint),
                ]);
            }
            // Refuse deleting a pre-existing directory that does not look like a RoGrid eject dir
            // (must either contain `.rogrid-eject.json` or be empty).
            let marker = ejected_dir.join(EJECT_MARKER_FILE);
            let is_empty = fs::read_dir(&ejected_dir)
                .map(|mut rd| rd.next().is_none())
                .unwrap_or(false);
            if !marker.is_file() && !is_empty {
                return Err(vec![
                    Diagnostic::error(
                        codes::BUILD_FAILED,
                        format!(
                            "refusing to delete `{}` with `--force` because it does not appear to be a RoGrid eject directory (missing `{EJECT_MARKER_FILE}`)",
                            ejected_dir.display()
                        ),
                    )
                    .with_help("remove or move that directory manually before running `rogrid eject`"),
                ]);
            }
        }
        if !options.force && project_json.exists() {
            return Err(vec![
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!(
                        "`{}` already exists; refusing to overwrite without `--force`",
                        project_json.display()
                    ),
                )
                .with_help(force_hint),
            ]);
        }

        planned_targets.push((place, ejected_dir, project_json, out_rel_from_json));
    }

    let mut ejected_places = Vec::with_capacity(planned_targets.len());
    let mut total_files = 0usize;
    let mut any_buffer = false;

    for (place, ejected_dir, project_json, out_rel_from_json) in planned_targets {
        let place_world =
            world::load_world_data_for_place(project_root, &config, &place).map_err(|d| vec![d])?;
        let place_ir = if place.is_multi_place {
            full_ir.filter_for_place(&place, place_world)
        } else {
            let mut ir = full_ir.clone();
            ir.world = place_world;
            ir
        };

        let emitted = emitter::emit_place_with_options(
            &place_ir,
            None,
            &config,
            &place,
            EmitMode::Release,
            &DevBootMeta::default(),
            false,
            None,
        )
        .map_err(|d| vec![d])?;

        fs_util::safe_remove_dir_all(project_root, &ejected_dir).map_err(|d| vec![d])?;
        let files_copied = copy_dir_recursive_safe(project_root, &emitted.out_dir, &ejected_dir)
            .map_err(|d| vec![d])?;

        let marker_doc = json!({
            "generator": "rogrid",
            "version": env!("CARGO_PKG_VERSION"),
            "project": config.project.name,
            "place": place.id,
        });
        fs_util::safe_write_file(
            project_root,
            &ejected_dir.join(EJECT_MARKER_FILE),
            format!("{}\n", serde_json::to_string_pretty(&marker_doc).unwrap()),
        )
        .map_err(|d| vec![d])?;

        let standalone_json = build_rojo_project_json_value(
            &place_ir.project_name,
            project_root,
            &config,
            &place,
            &out_rel_from_json,
            "",
            ReplicatedFirstLayout::from_ir(&place_ir),
            false,
            false,
        );
        let pretty = serde_json::to_string_pretty(&standalone_json).map_err(|e| {
            vec![Diagnostic::error(
                codes::BUILD_FAILED,
                format!(
                    "failed to serialize standalone `{}`: {e}",
                    project_json.display()
                ),
            )]
        })?;
        fs_util::safe_write_file(project_root, &project_json, format!("{pretty}\n"))
            .map_err(|d| vec![d])?;

        let place_has_buf = place_ir.has_any_buffer_endpoint();
        any_buffer |= place_has_buf;
        total_files += files_copied;
        ejected_places.push(EjectedPlace {
            place_id: place.id,
            ejected_dir,
            project_json,
            files_copied,
            has_buffer_endpoints: place_has_buf,
        });
    }

    let first_dir = if config.is_multi_place() && options.place.is_none() {
        project_root.join("ejected")
    } else {
        ejected_places[0].ejected_dir.clone()
    };
    let first_json = ejected_places[0].project_json.clone();

    Ok(EjectResult {
        project_name: config.project.name.clone(),
        is_multi_place: config.is_multi_place(),
        sync: config.sync_backend(),
        ejected_dir: first_dir,
        project_json: first_json,
        files_copied: total_files,
        wire: full_ir.wire,
        has_buffer_endpoints: any_buffer,
        places: ejected_places,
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
