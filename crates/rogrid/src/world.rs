use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::{Instance, WeakDom};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::config::{ResolvedPlaceConfig, RoGridConfig};
use crate::diagnostics::{Diagnostic, codes};
use crate::rbx_archive;

/// Stack-overflow safety guard when parsing deeply nested `.rbxl` / `.rbxlx` / `.rbx` place files.
pub const MAX_WORLD_DEPTH: usize = 64;

/// A simplified Roblox Instance node extracted from a `.rbxl` / `.rbxlx` / `.rbx` place file
/// for merging into `.rogrid/sourcemap.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldNode {
    pub name: String,
    pub class_name: String,
    pub children: Vec<WorldNode>,
}

impl WorldNode {
    pub fn to_sourcemap_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("name".to_string(), json!(self.name));
        obj.insert("className".to_string(), json!(self.class_name));
        if !self.children.is_empty() {
            obj.insert(
                "children".to_string(),
                Value::Array(
                    self.children
                        .iter()
                        .map(WorldNode::to_sourcemap_json)
                        .collect(),
                ),
            );
        }
        Value::Object(obj)
    }
}

/// Extracted DataModel hierarchy and CollectionService tags from a read-only world snapshot + `extra_tags`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorldData {
    /// Top-level DataModel services from the place file (Workspace, StarterGui, etc.).
    pub services: Vec<WorldNode>,
    /// All unique sorted CollectionService tag names (place tags + `extra_tags`).
    pub tags: Vec<String>,
    /// Non-fatal warnings (e.g. configured world file does not exist yet).
    pub warnings: Vec<String>,
}

/// Top-level services worth surfacing in `.rogrid/sourcemap.json` for `luau-lsp`.
pub const SYNCED_SERVICES: &[&str] = &[
    "Workspace",
    "ReplicatedStorage",
    "ReplicatedFirst",
    "ServerStorage",
    "ServerScriptService",
    "StarterGui",
    "StarterPack",
    "StarterPlayer",
    "Lighting",
    "SoundService",
    "Teams",
    "TextChatService",
    "MaterialService",
    "Chat",
];

/// Returns true if a depth-1 child inside `service_class` is a RoGrid-managed runtime container
/// that must be skipped when extracting Studio-authored instances from saved `.rbxl`/`.rbx` files.
pub fn is_skipped_world_child(service_class: &str, child_name: &str) -> bool {
    match service_class {
        "ReplicatedStorage" => matches!(child_name, "RoGrid" | "__RoGridNet"),
        "ServerScriptService" | "ReplicatedFirst" => child_name == "RoGrid",
        _ => false,
    }
}

/// Reads the default/single-place world snapshot if configured.
pub fn load_world_data(
    project_root: &Path,
    config: &RoGridConfig,
) -> Result<WorldData, Diagnostic> {
    let place = config.default_editor_place();
    load_world_data_for_place(project_root, config, &place)
}

/// Reads the read-only world snapshot (`.rbxl`, `.rbxlx`, `.rbx`, `.rbxm`, `.rbxmx`) for a
/// specific resolved place, collects all `CollectionService` tags + `extra_tags`, and extracts
/// the DataModel instance tree for merging into `sourcemap.json`.
pub fn load_world_data_for_place(
    project_root: &Path,
    config: &RoGridConfig,
    place: &ResolvedPlaceConfig,
) -> Result<WorldData, Diagnostic> {
    let mut tag_set: BTreeSet<String> = BTreeSet::new();
    for extra in &place.extra_tags {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            tag_set.insert(trimmed.to_string());
        }
    }

    let mut data = WorldData::default();

    let Some(world_path) = place.world_path(project_root) else {
        // Also try persisted live cache if available
        if let Some(cached) = load_cached_world(project_root, place) {
            data.services = cached.services;
            for t in cached.tags {
                tag_set.insert(t);
            }
        }
        data.tags = tag_set.into_iter().collect();
        return Ok(data);
    };

    if !world_path.exists() {
        let label = if place.is_multi_place {
            format!("places.{}.world", place.id)
        } else {
            "world.file".to_string()
        };
        data.warnings.push(format!(
            "configured `{label}` file `{}` does not exist yet — skipping world sourcemap sync",
            world_path.display()
        ));
        data.tags = tag_set.into_iter().collect();
        return Ok(data);
    }

    let dom = parse_place_file(&world_path)?;
    let root = dom.root();

    collect_tags_recursive(&dom, root, &mut tag_set, 0, &world_path)?;

    let service_allowed = |cls: &str| -> bool {
        match &config.world.services {
            Some(custom) => custom.iter().any(|s| s.trim() == cls),
            None => SYNCED_SERVICES.contains(&cls),
        }
    };
    for &child_ref in root.children() {
        if let Some(child) = dom.get_by_ref(child_ref) {
            if child.class.as_str() == "DataModel" {
                for &nested_ref in child.children() {
                    if let Some(nested) = dom.get_by_ref(nested_ref)
                        && service_allowed(nested.class.as_str())
                    {
                        data.services
                            .push(build_service_world_node(&dom, nested, &world_path)?);
                    }
                }
            } else if service_allowed(child.class.as_str()) {
                data.services
                    .push(build_service_world_node(&dom, child, &world_path)?);
            }
        }
    }

    data.tags = tag_set.into_iter().collect();
    Ok(data)
}

/// Loads the union of `CollectionService` tags across ALL configured places (static world files,
/// cached live world snapshots, and all `[world]`/`[groups]`/`[places]` `extra_tags`).
/// Non-fatal warnings from missing world files are collected in the returned tuple.
pub fn load_union_world_tags(
    project_root: &Path,
    config: &RoGridConfig,
) -> Result<(Vec<String>, Vec<String>), Diagnostic> {
    let mut tags = BTreeSet::new();
    let mut warnings = Vec::new();
    for t in config.all_extra_tags() {
        tags.insert(t);
    }
    for place in config.resolved_places() {
        let wd = load_world_data_for_place(project_root, config, &place)?;
        for t in wd.tags {
            tags.insert(t);
        }
        warnings.extend(wd.warnings);
    }
    Ok((tags.into_iter().collect(), warnings))
}

/// Persists a place's live world snapshot into `.rogrid/worlds/<id>.json`.
pub fn save_cached_world(
    project_root: &Path,
    place: &ResolvedPlaceConfig,
    world: &WorldData,
) -> Result<(), Diagnostic> {
    let cache_path = place.world_cache_path(project_root);
    let json = serde_json::to_string(world).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to serialize world cache: {e}"),
        )
    })?;
    crate::fs_util::safe_write_file(project_root, &cache_path, &json)
}

/// Loads a previously persisted live world snapshot for `place` if present and valid.
pub fn load_cached_world(project_root: &Path, place: &ResolvedPlaceConfig) -> Option<WorldData> {
    let cache_path = place.world_cache_path(project_root);
    let raw = std::fs::read_to_string(cache_path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Pre-scans XML bytes to reject deeply nested `<Item>` tags before `rbx_xml`'s recursive
/// deserializer can exhaust the call stack.
fn check_xml_item_depth(bytes: &[u8], path: &Path) -> Result<(), Diagnostic> {
    let max_item_depth = MAX_WORLD_DEPTH + 4;
    let mut depth = 0usize;
    let mut i = 0usize;
    let len = bytes.len();

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            if let Some(end) = bytes[i + 4..].windows(3).position(|w| w == b"-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        if bytes[i..].starts_with(b"<![CDATA[") {
            if let Some(end) = bytes[i + 9..].windows(3).position(|w| w == b"]]>") {
                i = i + 9 + end + 3;
                continue;
            }
            break;
        }

        let is_close = i + 1 < len && bytes[i + 1] == b'/';
        let name_start = if is_close { i + 2 } else { i + 1 };
        let mut name_end = name_start;
        while name_end < len
            && !bytes[name_end].is_ascii_whitespace()
            && bytes[name_end] != b'>'
            && bytes[name_end] != b'/'
        {
            name_end += 1;
        }
        let tag_name = &bytes[name_start..name_end];

        let mut j = name_end;
        let mut quote: Option<u8> = None;
        while j < len {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            j += 1;
        }
        let self_closing = !is_close && j > name_start && bytes[j.saturating_sub(1)] == b'/';

        if tag_name == b"Item" {
            if is_close {
                depth = depth.saturating_sub(1);
            } else if !self_closing {
                depth += 1;
                if depth > max_item_depth {
                    return Err(Diagnostic::error(
                        codes::WORLD_INVALID_PLACE,
                        format!(
                            "XML Roblox place `{}` exceeds maximum instance nesting depth ({MAX_WORLD_DEPTH})",
                            path.display()
                        ),
                    )
                    .with_file(path.to_path_buf()));
                }
            }
        }

        i = if j < len { j + 1 } else { len };
    }
    Ok(())
}

fn parse_binary_bytes(bytes: &[u8], path: &Path) -> Result<WeakDom, Diagnostic> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rbx_binary::from_reader(bytes)
    })) {
        Ok(Ok(dom)) => Ok(dom),
        Ok(Err(e)) => Err(Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!(
                "failed to parse binary Roblox place `{}`: {e}",
                path.display()
            ),
        )
        .with_file(path.to_path_buf())),
        Err(_) => Err(Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!(
                "corrupt binary Roblox place `{}` triggered binary parser error",
                path.display()
            ),
        )
        .with_file(path.to_path_buf())),
    }
}

fn parse_xml_bytes(bytes: &[u8], path: &Path) -> Result<WeakDom, Diagnostic> {
    check_xml_item_depth(bytes, path)?;
    rbx_xml::from_reader_default(bytes).map_err(|e| {
        Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!("failed to parse XML Roblox place `{}`: {e}", path.display()),
        )
        .with_file(path.to_path_buf())
    })
}

pub fn parse_place_file(path: &Path) -> Result<WeakDom, Diagnostic> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let mut file = File::open(path).map_err(|e| {
        Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!("failed to open place file `{}`: {e}", path.display()),
        )
        .with_file(path.to_path_buf())
    })?;

    let meta = file.metadata().map_err(|e| {
        Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!("failed to stat place file `{}`: {e}", path.display()),
        )
        .with_file(path.to_path_buf())
    })?;

    match ext.as_str() {
        "rbxl" | "rbxm" => {
            let reader = BufReader::new(file);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                rbx_binary::from_reader(reader)
            })) {
                Ok(Ok(dom)) => Ok(dom),
                Ok(Err(e)) => Err(Diagnostic::error(
                    codes::WORLD_INVALID_PLACE,
                    format!(
                        "failed to parse binary Roblox place `{}`: {e}",
                        path.display()
                    ),
                )
                .with_file(path.to_path_buf())),
                Err(_) => Err(Diagnostic::error(
                    codes::WORLD_INVALID_PLACE,
                    format!(
                        "corrupt binary Roblox place `{}` triggered binary parser error",
                        path.display()
                    ),
                )
                .with_file(path.to_path_buf())),
            }
        }
        "rbxlx" | "rbxmx" => {
            use std::io::Read as _;
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            file.read_to_end(&mut bytes).map_err(|e| {
                Diagnostic::error(
                    codes::WORLD_INVALID_PLACE,
                    format!("failed to read XML Roblox place `{}`: {e}", path.display()),
                )
                .with_file(path.to_path_buf())
            })?;
            parse_xml_bytes(&bytes, path)
        }
        "rbx" => {
            let extracted = rbx_archive::extract_place_from_rbx(file, path)?;
            if extracted.bytes.starts_with(b"<roblox!") {
                parse_binary_bytes(&extracted.bytes, path)
            } else {
                let inner_ext = Path::new(&extracted.logical_path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                if matches!(inner_ext.as_str(), "rbxlx" | "rbxmx")
                    || extracted
                        .bytes
                        .iter()
                        .skip_while(|b| b.is_ascii_whitespace())
                        .copied()
                        .take(7)
                        .collect::<Vec<_>>()
                        == b"<roblox"
                {
                    parse_xml_bytes(&extracted.bytes, path)
                } else {
                    parse_binary_bytes(&extracted.bytes, path)
                }
            }
        }
        other => Err(Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!(
                "unsupported world file extension `.{other}` for `{}` (expected `.rbxl`, `.rbxlx`, `.rbx`, `.rbxm`, or `.rbxmx`)",
                path.display()
            ),
        )
        .with_file(path.to_path_buf())),
    }
}

fn collect_tags_recursive(
    dom: &WeakDom,
    inst: &Instance,
    out: &mut BTreeSet<String>,
    depth: usize,
    place_path: &Path,
) -> Result<(), Diagnostic> {
    if depth > MAX_WORLD_DEPTH {
        return Err(Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!(
                "place file `{}` exceeds maximum instance nesting depth ({MAX_WORLD_DEPTH})",
                place_path.display()
            ),
        )
        .with_file(place_path.to_path_buf()));
    }

    for (prop_name, value) in inst.properties.iter() {
        if prop_name.as_str() == "Tags" {
            match value {
                Variant::Tags(tags) => {
                    for tag in tags.iter() {
                        let trimmed = tag.trim();
                        if !trimmed.is_empty() {
                            out.insert(trimmed.to_string());
                        }
                    }
                }
                Variant::BinaryString(bytes) => {
                    let slice: &[u8] = bytes.as_ref();
                    for raw in slice.split(|b| *b == 0) {
                        if let Ok(s) = std::str::from_utf8(raw) {
                            let trimmed = s.trim();
                            if !trimmed.is_empty() {
                                out.insert(trimmed.to_string());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    for &child_ref in inst.children() {
        if let Some(child) = dom.get_by_ref(child_ref) {
            collect_tags_recursive(dom, child, out, depth + 1, place_path)?;
        }
    }
    Ok(())
}

fn build_service_world_node(
    dom: &WeakDom,
    service: &Instance,
    place_path: &Path,
) -> Result<WorldNode, Diagnostic> {
    let svc_class = service.class.as_str();
    let mut children = Vec::with_capacity(service.children().len());
    for &child_ref in service.children() {
        if let Some(child) = dom.get_by_ref(child_ref) {
            if is_skipped_world_child(svc_class, &child.name) {
                continue;
            }
            if svc_class == "StarterPlayer" && child.class.as_str() == "StarterPlayerScripts" {
                let mut sps_children = Vec::with_capacity(child.children().len());
                for &sps_child_ref in child.children() {
                    if let Some(sps_child) = dom.get_by_ref(sps_child_ref) {
                        if sps_child.name == "RoGrid" {
                            continue;
                        }
                        sps_children.push(build_world_node(dom, sps_child, 3, place_path)?);
                    }
                }
                children.push(WorldNode {
                    name: child.name.clone(),
                    class_name: child.class.to_string(),
                    children: sps_children,
                });
            } else {
                children.push(build_world_node(dom, child, 2, place_path)?);
            }
        }
    }
    Ok(WorldNode {
        name: service.name.clone(),
        class_name: service.class.to_string(),
        children,
    })
}

fn build_world_node(
    dom: &WeakDom,
    inst: &Instance,
    depth: usize,
    place_path: &Path,
) -> Result<WorldNode, Diagnostic> {
    if depth > MAX_WORLD_DEPTH {
        return Err(Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!(
                "place file `{}` exceeds maximum instance nesting depth ({MAX_WORLD_DEPTH})",
                place_path.display()
            ),
        )
        .with_file(place_path.to_path_buf()));
    }

    let mut children = Vec::with_capacity(inst.children().len());
    for &child_ref in inst.children() {
        if let Some(child) = dom.get_by_ref(child_ref) {
            children.push(build_world_node(dom, child, depth + 1, place_path)?);
        }
    }
    Ok(WorldNode {
        name: inst.name.clone(),
        class_name: inst.class.to_string(),
        children,
    })
}
