pub mod adapters;
pub mod assets;
pub mod companion;
pub mod config;
pub mod defaults;
pub mod dev;
pub mod diagnostics;
pub mod eject;
pub mod emitter;
pub mod fs_util;
pub mod init;
pub mod inspect;
pub mod inspector;
pub mod inspector_commands;
pub mod ir;
pub mod parser;
pub mod plugin;
pub mod rbx_archive;
pub mod roblox_api;
pub mod summary;
pub mod world;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::adapters::{PackageSyncReport, create_package_manager, create_sync_backend};
use crate::config::{ResolvedPlaceConfig, RoGridConfig};
use crate::diagnostics::{Diagnostic, codes};
use crate::emitter::bootstrap::DevBootMeta;
use crate::emitter::{EmitMode, EmitOutput};
use crate::ir::ProjectIR;

pub struct CheckResult {
    pub config: RoGridConfig,
    pub ir: ProjectIR,
    pub full_ir: Option<ProjectIR>,
    pub emitted: EmitOutput,
    pub package_report: PackageSyncReport,
    pub place: ResolvedPlaceConfig,
}

pub struct BuiltPlace {
    pub place: ResolvedPlaceConfig,
    pub ir: ProjectIR,
    pub emitted: EmitOutput,
    pub output_path: PathBuf,
    pub notices: Vec<String>,
}

pub struct BuildResult {
    pub check: CheckResult,
    pub output_path: PathBuf,
    pub notices: Vec<String>,
}

pub struct MultiBuildResult {
    pub config: RoGridConfig,
    pub full_ir: ProjectIR,
    pub built: Vec<BuiltPlace>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct BuildManifest {
    version: u32,
    outputs: BTreeMap<String, String>,
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn manifest_key(project_root: &Path, output_path: &Path) -> String {
    let norm_root = normalize_lexical(project_root);
    let abs_out = if output_path.is_absolute() {
        normalize_lexical(output_path)
    } else {
        normalize_lexical(&norm_root.join(output_path))
    };
    let rel = abs_out
        .strip_prefix(&norm_root)
        .or_else(|_| {
            let canon_root = fs_util::canonicalize_clean(project_root);
            abs_out.strip_prefix(&canon_root)
        })
        .map(fs_util::to_posix)
        .unwrap_or_else(|_| fs_util::to_posix(&abs_out));
    rel.trim_start_matches("./").to_ascii_lowercase()
}

fn load_build_manifest(project_root: &Path) -> BuildManifest {
    let path = project_root.join(".rogrid").join("build-manifest.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BuildManifest {
            version: 1,
            outputs: BTreeMap::new(),
        };
    };
    serde_json::from_str::<BuildManifest>(&raw).unwrap_or(BuildManifest {
        version: 1,
        outputs: BTreeMap::new(),
    })
}

fn save_build_manifest(project_root: &Path, manifest: &BuildManifest) -> Result<(), Diagnostic> {
    let rogrid_dir = project_root.join(".rogrid");
    fs_util::safe_create_dir_all(project_root, &rogrid_dir)?;
    let path = rogrid_dir.join("build-manifest.json");
    fs_util::ensure_no_symlink_or_escape(project_root, &path)?;
    let pretty = serde_json::to_string_pretty(manifest).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to serialize `.rogrid/build-manifest.json`: {e}"),
        )
    })?;
    let tmp_path = rogrid_dir.join(format!(
        "build-manifest.{}.{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs_util::safe_write_file(project_root, &tmp_path, format!("{pretty}\n"))?;
    if let Err(err) = std::fs::rename(&tmp_path, &path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to update `.rogrid/build-manifest.json`: {err}"),
        ));
    }
    Ok(())
}

fn check_build_overwrite_guard(
    project_root: &Path,
    output_path: &Path,
    manifest: &BuildManifest,
    force: bool,
) -> Result<(), Diagnostic> {
    if force || !output_path.exists() {
        return Ok(());
    }
    let key = manifest_key(project_root, output_path);
    let current_hash = rbx_archive::sha256_file(output_path).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to hash existing `{}`: {e}", output_path.display()),
        )
    })?;
    if manifest.outputs.get(&key).map(String::as_str) == Some(current_hash.as_str()) {
        return Ok(());
    }
    Err(Diagnostic::error(
        codes::BUILD_FAILED,
        format!(
            "refusing to overwrite `{}` because it was not generated by RoGrid or was modified since the last build",
            output_path.display()
        ),
    )
    .with_help(
        "if you edited this place in Roblox Studio, save your Studio map into a separate read-only file (e.g. `maps/<place>.rbxl`), or pass `--force` to overwrite this build artifact",
    ))
}

/// Returns true if a `rogrid dev` lockfile exists and belongs to a live companion HTTP server
/// running in another process. Works cross-platform (Linux, macOS, Windows) and avoids PID-reuse
/// false positives by probing authenticated `GET /v1/inspect/ping` with a short timeout.
pub fn is_dev_lock_live(lock_path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(lock_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(pid) = val.get("pid").and_then(serde_json::Value::as_u64) else {
        return false;
    };
    if pid == 0 || pid == u64::from(std::process::id()) {
        return false;
    }
    let Some(port) = val
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
    else {
        return false;
    };
    let Some(token) = val
        .get("token")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };

    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_millis(250);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET /v1/inspect/ping HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 64];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    let head = std::str::from_utf8(&buf[..n]).unwrap_or("");
    head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
}

/// Runs `rogrid check`: loads `rogrid.toml`, parses & validates all modules/types/boundaries,
/// and emits editor files + Dev artifacts (skipping places with a live `rogrid dev` session).
pub fn check_project(project_root: &Path) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_for_place(project_root, None)
}

/// Runs `rogrid check`, optionally focusing on one place ID in multi-place projects.
/// Always validates ALL scopes/places in `rogrid.toml` so cross-place errors are never missed.
pub fn check_project_for_place(
    project_root: &Path,
    place_filter: Option<&str>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    let config = RoGridConfig::load_from_dir(project_root).map_err(|d| vec![d])?;
    let tree_diags = config.validate_tree_targets_exist(project_root);
    if !tree_diags.is_empty() {
        return Err(tree_diags);
    }

    let full_ir = parser::parse_project_with_wire_override(project_root, &config, None)?;

    if !config.is_multi_place() {
        if let Some(p) = place_filter {
            return Err(vec![Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`--place {p}` cannot be used because `[places]` is not configured in `rogrid.toml`"
                ),
            )]);
        }
        let place = config.default_or_single_place().map_err(|d| vec![d])?;
        let emitted = if is_dev_lock_live(&place.companion_lock_path(project_root)) {
            emitter::emit_editor_files(&full_ir, &config, &place, None).map_err(|d| vec![d])?;
            EmitOutput {
                rogrid_dir: project_root.join(".rogrid"),
                out_dir: place.dev_out_dir(project_root),
                stubs_dir: project_root.join(".rogrid").join("stubs"),
                project_json: place.dev_project_json_path(project_root),
                sourcemap_json: project_root.join(".rogrid").join("sourcemap.json"),
            }
        } else {
            let dev_meta = DevBootMeta {
                build_id: 1,
                place_name: Some(&place.id),
                companion_port: None,
                keys: None,
            };
            emitter::emit_place_with_options(
                &full_ir,
                Some(&full_ir),
                &config,
                &place,
                EmitMode::Dev,
                &dev_meta,
                false,
                None,
            )
            .map_err(|d| vec![d])?
        };
        let pm = create_package_manager(config.package_manager());
        let package_report = pm.post_emit_typegen(project_root, &emitted.sourcemap_json, &config);
        return Ok(CheckResult {
            config,
            ir: full_ir,
            full_ir: None,
            emitted,
            package_report,
            place,
        });
    }

    // Multi-place mode: validate & emit for requested place or all places.
    let target_places: Vec<ResolvedPlaceConfig> = if let Some(id) = place_filter {
        vec![
            config
                .resolve_place(Some(id), project_root)
                .map_err(|d| vec![d])?,
        ]
    } else {
        config.all_resolved_places()
    };

    // Always use `default_editor_place` for the union root sourcemap so its `[tree]` overlay
    // stays consistent with `full_ir.world.services`.
    let editor_place = config.default_editor_place();
    emitter::emit_editor_files(&full_ir, &config, &editor_place, None).map_err(|d| vec![d])?;

    let mut primary_emitted: Option<EmitOutput> = None;
    let mut primary_ir: Option<ProjectIR> = None;
    for place in &target_places {
        let place_world =
            world::load_world_data_for_place(project_root, &config, place).map_err(|d| vec![d])?;
        let place_ir = full_ir.filter_for_place(place, place_world);

        let emitted = if is_dev_lock_live(&place.companion_lock_path(project_root)) {
            emitter::project::emit_sourcemap_json_to(
                &place_ir,
                &config,
                place,
                &place.place_sourcemap_path(project_root),
                None,
            )
            .map_err(|d| vec![d])?;
            EmitOutput {
                rogrid_dir: project_root.join(".rogrid"),
                out_dir: place.dev_out_dir(project_root),
                stubs_dir: project_root.join(".rogrid").join("stubs"),
                project_json: place.dev_project_json_path(project_root),
                sourcemap_json: project_root.join(".rogrid").join("sourcemap.json"),
            }
        } else {
            let dev_meta = DevBootMeta {
                build_id: 1,
                place_name: Some(&place.id),
                companion_port: None,
                keys: None,
            };
            emitter::emit_place_with_options(
                &place_ir,
                None,
                &config,
                place,
                EmitMode::Dev,
                &dev_meta,
                false,
                None,
            )
            .map_err(|d| vec![d])?
        };
        if primary_emitted.is_none() {
            primary_emitted = Some(emitted);
            primary_ir = Some(place_ir);
        }
    }

    let emitted = primary_emitted.unwrap();
    let (ir, opt_full_ir) = if place_filter.is_some() {
        (primary_ir.unwrap(), Some(full_ir))
    } else {
        (full_ir, None)
    };
    let pm = create_package_manager(config.package_manager());
    let package_report = pm.post_emit_typegen(project_root, &emitted.sourcemap_json, &config);

    let result_place = if place_filter.is_some() {
        target_places[0].clone()
    } else {
        editor_place
    };

    Ok(CheckResult {
        config,
        ir,
        full_ir: opt_full_ir,
        emitted,
        package_report,
        place: result_place,
    })
}

/// Runs project parsing/validation and emits artifacts in the requested `EmitMode` (`Dev` or `Release`).
pub fn check_project_with_options(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_build_id: u64,
) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_with_wire_override(project_root, live_world, mode, dev_build_id, None)
}

/// Runs project parsing/validation with an optional `WireEncoding` override (used by `rogrid eject --wire`).
pub fn check_project_with_wire_override(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_build_id: u64,
    wire_override: Option<crate::config::WireEncoding>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_with_all_options(
        project_root,
        live_world,
        mode,
        dev_build_id,
        wire_override,
        None,
    )
}

/// Runs project parsing/validation with full emit options including optional dev-only inspector keys.
pub fn check_project_with_all_options(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_build_id: u64,
    wire_override: Option<crate::config::WireEncoding>,
    dev_keys: Option<&crate::inspector_commands::DevInspectorKeys>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    check_project_with_packages(
        project_root,
        live_world,
        mode,
        dev_build_id,
        wire_override,
        dev_keys,
        None,
    )
}

/// Runs project parsing/validation for the single/default place with optional pre-scanned package nodes.
#[allow(clippy::too_many_arguments)]
pub fn check_project_with_packages(
    project_root: &Path,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_build_id: u64,
    wire_override: Option<crate::config::WireEncoding>,
    dev_keys: Option<&crate::inspector_commands::DevInspectorKeys>,
    cached_packages: Option<&crate::emitter::project::CachedPackageNodes>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    check_place_with_packages(
        project_root,
        None,
        live_world,
        mode,
        &DevBootMeta {
            build_id: dev_build_id,
            place_name: None,
            companion_port: None,
            keys: dev_keys,
        },
        wire_override,
        false,
        cached_packages,
    )
}

/// Runs project parsing/validation for one resolved place (used by `rogrid dev` and `rogrid eject`).
#[allow(clippy::too_many_arguments)]
pub fn check_place_with_packages(
    project_root: &Path,
    place_id: Option<&str>,
    live_world: Option<&crate::world::WorldData>,
    mode: EmitMode,
    dev_meta: &DevBootMeta<'_>,
    wire_override: Option<crate::config::WireEncoding>,
    allow_local: bool,
    cached_packages: Option<&crate::emitter::project::CachedPackageNodes>,
) -> Result<CheckResult, Vec<Diagnostic>> {
    let mut config = RoGridConfig::load_from_dir(project_root).map_err(|d| vec![d])?;
    let tree_diags = config.validate_tree_targets_exist(project_root);
    if !tree_diags.is_empty() {
        return Err(tree_diags);
    }
    if let Some(wire) = wire_override {
        config.network.wire = wire;
    }
    let place = config
        .resolve_place(place_id, project_root)
        .map_err(|d| vec![d])?;

    let mut full_ir =
        parser::parse_project_with_wire_override(project_root, &config, wire_override)?;
    let mut place_world =
        world::load_world_data_for_place(project_root, &config, &place).map_err(|d| vec![d])?;
    if let Some(live) = live_world {
        companion::merge_live_world(&mut place_world, live, &place.extra_tags);
        let _ = world::save_cached_world(project_root, &place, &place_world);
        // Merge live tags + active place's world services into `full_ir.world` for editor stubs/sourcemap.
        full_ir.world.services = place_world.services.clone();
        for tag in &place_world.tags {
            if !full_ir.world.tags.iter().any(|existing| existing == tag) {
                full_ir.world.tags.push(tag.clone());
            }
        }
        full_ir.world.tags.sort();
        full_ir.world.tags.dedup();
    } else if place.is_multi_place {
        full_ir.world.services = place_world.services.clone();
    }

    let place_ir = if place.is_multi_place {
        full_ir.filter_for_place(&place, place_world)
    } else {
        let mut ir = full_ir.clone();
        ir.world = place_world;
        ir
    };

    let effective_meta = DevBootMeta {
        build_id: dev_meta.build_id,
        place_name: Some(dev_meta.place_name.unwrap_or(&place.id)),
        companion_port: dev_meta.companion_port,
        keys: if mode == EmitMode::Dev {
            dev_meta.keys
        } else {
            None
        },
    };

    let emitted = emitter::emit_place_with_options(
        &place_ir,
        Some(&full_ir),
        &config,
        &place,
        mode,
        &effective_meta,
        allow_local,
        cached_packages,
    )
    .map_err(|d| vec![d])?;

    let package_report = if mode == EmitMode::Dev {
        let pm = create_package_manager(config.package_manager());
        pm.post_emit_typegen(project_root, &emitted.sourcemap_json, &config)
    } else {
        PackageSyncReport::default()
    };

    Ok(CheckResult {
        config,
        ir: place_ir,
        full_ir: Some(full_ir),
        emitted,
        package_report,
        place,
    })
}

/// Runs `rogrid build`: executes isolated `EmitMode::Release` emits (zero dev inspector code,
/// separate `.rogrid/release-out/`) and builds `.rbxl`/`.rbxlx`/`.rbx` artifacts with
/// SHA-256 overwrite protection.
pub fn build_places(
    project_root: &Path,
    place_filter: Option<&str>,
    output_override: Option<PathBuf>,
    force: bool,
) -> Result<MultiBuildResult, Vec<Diagnostic>> {
    let config = RoGridConfig::load_from_dir(project_root).map_err(|d| vec![d])?;
    let tree_diags = config.validate_tree_targets_exist(project_root);
    if !tree_diags.is_empty() {
        return Err(tree_diags);
    }

    let target_places: Vec<ResolvedPlaceConfig> = if let Some(id) = place_filter {
        vec![
            config
                .resolve_place(Some(id), project_root)
                .map_err(|d| vec![d])?,
        ]
    } else {
        config.all_resolved_places()
    };

    if output_override.is_some() && target_places.len() > 1 {
        return Err(vec![
            Diagnostic::error(
                codes::CONFIG_INVALID,
                "`-o` / `--output` can only be used when building a single place",
            )
            .with_help("pass `--place <id>` alongside `-o <path>`"),
        ]);
    }

    let validated_output_override: Option<PathBuf> = if let Some(out_ov) = &output_override {
        Some(
            config
                .validate_cli_output_path(project_root, out_ov)
                .map_err(|d| vec![d])?,
        )
    } else {
        None
    };

    let full_ir = parser::parse_project_with_wire_override(project_root, &config, None)?;
    let backend = create_sync_backend(config.sync_backend());
    let mut manifest = load_build_manifest(project_root);

    // Pre-check overwrite guards for ALL target places before building any artifact so a refusal
    // on a later place never leaves earlier places partially built.
    let planned_outputs: Vec<(ResolvedPlaceConfig, PathBuf)> = target_places
        .into_iter()
        .map(|place| {
            let output_path = validated_output_override
                .clone()
                .unwrap_or_else(|| place.out_path(project_root));
            (place, output_path)
        })
        .collect();
    for (_, output_path) in &planned_outputs {
        check_build_overwrite_guard(project_root, output_path, &manifest, force)
            .map_err(|d| vec![d])?;
    }

    let mut built = Vec::with_capacity(planned_outputs.len());

    for (place, output_path) in planned_outputs {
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

        let notices = backend
            .build(&emitted.project_json, &output_path, &place_ir)
            .map_err(|d| vec![d])?;

        let hash = rbx_archive::sha256_file(&output_path).map_err(|e| {
            vec![Diagnostic::error(
                codes::BUILD_FAILED,
                format!(
                    "failed to hash built artifact `{}` for `.rogrid/build-manifest.json`: {e}",
                    output_path.display()
                ),
            )]
        })?;
        manifest
            .outputs
            .insert(manifest_key(project_root, &output_path), hash);
        save_build_manifest(project_root, &manifest).map_err(|d| vec![d])?;

        built.push(BuiltPlace {
            place,
            ir: place_ir,
            emitted,
            output_path,
            notices,
        });
    }

    Ok(MultiBuildResult {
        config,
        full_ir,
        built,
    })
}

/// Convenience wrapper for single-place callers/tests.
pub fn build_project(
    project_root: &Path,
    output_override: Option<PathBuf>,
) -> Result<BuildResult, Vec<Diagnostic>> {
    let mut multi = build_places(project_root, None, output_override, false)?;
    let first = multi.built.remove(0);
    Ok(BuildResult {
        check: CheckResult {
            config: multi.config,
            ir: first.ir,
            full_ir: Some(multi.full_ir),
            emitted: first.emitted,
            package_report: PackageSyncReport::default(),
            place: first.place,
        },
        output_path: first.output_path,
        notices: first.notices,
    })
}
