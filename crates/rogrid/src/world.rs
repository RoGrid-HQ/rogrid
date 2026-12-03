use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::{Instance, WeakDom};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, codes};

/// Safety limits when parsing Studio `.rbxl` / `.rbxlx` place files.
pub const MAX_PLACE_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_WORLD_DEPTH: usize = 64;
pub const MAX_UNIQUE_TAGS: usize = 4_096;

/// A simplified Roblox Instance node extracted from a `.rbxl` / `.rbxlx` place file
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

/// Extracted DataModel hierarchy and CollectionService tags from `project.place` + `project.extra_tags`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorldData {
    /// Top-level DataModel services from the place file (Workspace, StarterGui, etc.).
    pub services: Vec<WorldNode>,
    /// All unique sorted CollectionService tag names (place tags + `project.extra_tags`).
    pub tags: Vec<String>,
    /// Non-fatal warnings (e.g. configured `project.place` file does not exist yet).
    pub warnings: Vec<String>,
}

/// Top-level services worth surfacing in `.rogrid/sourcemap.json` for `luau-lsp`.
const SYNCED_SERVICES: &[&str] = &[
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

/// Reads `project.place` (`.rbxl` or `.rbxlx`) if configured, collects all `CollectionService`
/// tags across every instance in the place + `project.extra_tags`, and extracts the DataModel
/// instance tree for merging into `.rogrid/sourcemap.json`.
pub fn load_world_data(
    project_root: &Path,
    config: &RoGridConfig,
) -> Result<WorldData, Diagnostic> {
    let mut tag_set: BTreeSet<String> = BTreeSet::new();
    for extra in &config.project.extra_tags {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            insert_bounded_tag(&mut tag_set, trimmed, None)?;
        }
    }

    let mut data = WorldData::default();

    let Some(place_path) = config.place_path(project_root) else {
        data.tags = tag_set.into_iter().collect();
        return Ok(data);
    };

    if !place_path.exists() {
        data.warnings.push(format!(
            "configured `project.place` file `{}` does not exist yet — skipping world sourcemap sync",
            place_path.display()
        ));
        data.tags = tag_set.into_iter().collect();
        return Ok(data);
    }

    let dom = parse_place_file(&place_path)?;
    let root = dom.root();

    // Collect tags from EVERY instance in the entire place DOM (bounded by depth and tag cap).
    collect_tags_recursive(&dom, root, &mut tag_set, 0, &place_path)?;

    // Extract top-level services for sourcemap merging.
    // Standard `.rbxl`/`.rbxlx` files place services directly under `dom.root()`;
    // also unwrap a nested `DataModel` child if present.
    for &child_ref in root.children() {
        if let Some(child) = dom.get_by_ref(child_ref) {
            if child.class.as_str() == "DataModel" {
                for &nested_ref in child.children() {
                    if let Some(nested) = dom.get_by_ref(nested_ref)
                        && SYNCED_SERVICES.contains(&nested.class.as_str())
                    {
                        data.services
                            .push(build_world_node(&dom, nested, 1, &place_path)?);
                    }
                }
            } else if SYNCED_SERVICES.contains(&child.class.as_str()) {
                data.services
                    .push(build_world_node(&dom, child, 1, &place_path)?);
            }
        }
    }

    data.tags = tag_set.into_iter().collect();
    Ok(data)
}

fn insert_bounded_tag(
    out: &mut BTreeSet<String>,
    tag: &str,
    place_path: Option<&Path>,
) -> Result<(), Diagnostic> {
    if out.contains(tag) {
        return Ok(());
    }
    if out.len() >= MAX_UNIQUE_TAGS {
        let mut d = Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!("world place exceeds maximum supported unique tag count ({MAX_UNIQUE_TAGS})"),
        );
        if let Some(p) = place_path {
            d = d.with_file(p.to_path_buf());
        }
        return Err(d);
    }
    out.insert(tag.to_string());
    Ok(())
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
        // Skip comments (`<!-- ... -->`) and CDATA (`<![CDATA[ ... ]]>`)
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

        // Advance to closing `>`, respecting quoted attribute values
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

fn parse_place_file(path: &Path) -> Result<WeakDom, Diagnostic> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let file = File::open(path).map_err(|e| {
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
    if meta.len() > MAX_PLACE_FILE_BYTES {
        return Err(Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!(
                "place file `{}` ({} bytes) exceeds maximum supported size ({MAX_PLACE_FILE_BYTES} bytes)",
                path.display(),
                meta.len()
            ),
        )
        .with_file(path.to_path_buf()));
    }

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
            file.take(MAX_PLACE_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| {
                    Diagnostic::error(
                        codes::WORLD_INVALID_PLACE,
                        format!("failed to read XML Roblox place `{}`: {e}", path.display()),
                    )
                    .with_file(path.to_path_buf())
                })?;
            if bytes.len() as u64 > MAX_PLACE_FILE_BYTES {
                return Err(Diagnostic::error(
                    codes::WORLD_INVALID_PLACE,
                    format!(
                        "place file `{}` exceeds maximum supported size ({MAX_PLACE_FILE_BYTES} bytes)",
                        path.display()
                    ),
                )
                .with_file(path.to_path_buf()));
            }
            check_xml_item_depth(&bytes, path)?;
            rbx_xml::from_reader_default(bytes.as_slice()).map_err(|e| {
                Diagnostic::error(
                    codes::WORLD_INVALID_PLACE,
                    format!("failed to parse XML Roblox place `{}`: {e}", path.display()),
                )
                .with_file(path.to_path_buf())
            })
        }
        other => Err(Diagnostic::error(
            codes::WORLD_INVALID_PLACE,
            format!(
                "unsupported `project.place` extension `.{other}` for `{}` (expected `.rbxl` or `.rbxlx`)",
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
                            insert_bounded_tag(out, trimmed, Some(place_path))?;
                        }
                    }
                }
                Variant::BinaryString(bytes) => {
                    let slice: &[u8] = bytes.as_ref();
                    for raw in slice.split(|b| *b == 0) {
                        if let Ok(s) = std::str::from_utf8(raw) {
                            let trimmed = s.trim();
                            if !trimmed.is_empty() {
                                insert_bounded_tag(out, trimmed, Some(place_path))?;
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
