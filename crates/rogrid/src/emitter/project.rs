use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::config::{ResolvedPlaceConfig, RoGridConfig, SyncBackendKind};
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;
use crate::ir::{ModuleIR, ProjectIR, Realm, Scope};

/// Generates:
/// 1. Single root `.luaurc` (NEVER nested `.luaurc`).
/// 2. `.rogrid/default.project.json` (or `.rogrid/places/<id>/dev.project.json`).
/// 3. `.rogrid/sourcemap.json` mapped directly to `src/` (NOT `.rogrid/out/`).
pub fn emit_project_files(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
) -> Result<(), Diagnostic> {
    let place = config.default_or_single_place()?;
    emit_project_files_with_packages(ir, config, &place, rogrid_dir, None, false)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplicatedFirstLayout {
    pub has_first_modules: bool,
    pub has_first_main: bool,
    pub has_first_boot: bool,
    pub has_first_place: bool,
}

impl ReplicatedFirstLayout {
    pub fn from_ir(ir: &ProjectIR) -> Self {
        Self {
            has_first_modules: ir.has_first_modules(),
            has_first_main: ir.has_first_main(),
            has_first_boot: ir.boot_in_replicated_first(),
            has_first_place: ir.place_in_replicated_first(),
        }
    }

    pub fn from_out_dir(out_dir: &Path) -> Self {
        let rf_rogrid = out_dir.join("ReplicatedFirst").join("RoGrid");
        Self {
            has_first_modules: rf_rogrid.join("First").is_dir()
                || rf_rogrid.join("Groups").is_dir()
                || rf_rogrid.join("Places").is_dir(),
            has_first_main: rf_rogrid.join("RoGridFirst.client.luau").is_file(),
            has_first_boot: rf_rogrid.join("boot.luau").is_file(),
            has_first_place: rf_rogrid.join("place.luau").is_file(),
        }
    }

    pub fn is_active(self) -> bool {
        self.has_first_modules || self.has_first_main || self.has_first_boot || self.has_first_place
    }
}

pub fn emit_project_files_with_packages(
    ir: &ProjectIR,
    config: &RoGridConfig,
    place: &ResolvedPlaceConfig,
    rogrid_dir: &Path,
    cached_packages: Option<&CachedPackageNodes>,
    allow_local: bool,
) -> Result<(), Diagnostic> {
    emit_root_luaurc(&ir.project_root, config, ir.has_first_modules())?;
    emit_place_project_json(ir, config, place, false, allow_local)?;
    emit_sourcemap_json_to(
        ir,
        config,
        place,
        &rogrid_dir.join("sourcemap.json"),
        cached_packages,
    )?;
    if place.is_multi_place {
        emit_sourcemap_json_to(
            ir,
            config,
            place,
            &place.place_sourcemap_path(&ir.project_root),
            cached_packages,
        )?;
    }
    Ok(())
}

pub fn emit_root_luaurc(
    project_root: &Path,
    config: &RoGridConfig,
    has_first_modules: bool,
) -> Result<(), Diagnostic> {
    let pm = crate::adapters::create_package_manager(config.package_manager());
    let mut aliases = Map::new();
    aliases.insert("server".to_string(), json!(config.paths.server));
    aliases.insert("client".to_string(), json!(config.paths.client));
    aliases.insert("shared".to_string(), json!(config.paths.shared));
    if has_first_modules || config.is_first_realm_active(project_root) {
        aliases.insert("first".to_string(), json!(config.resolved_first_rel()));
    }
    if config.is_multi_place() {
        aliases.insert("places".to_string(), json!(config.paths.places));
    }
    if !config.groups.is_empty() {
        aliases.insert("groups".to_string(), json!(config.paths.groups));
    }
    aliases.insert("rogrid".to_string(), json!(".rogrid/stubs/rogrid"));
    aliases.insert("net".to_string(), json!(".rogrid/stubs/net"));

    if let Some(pkg_dir) = pm.packages_dir(project_root, config) {
        let rel = pkg_dir
            .strip_prefix(project_root)
            .map(fs_util::to_posix)
            .unwrap_or_else(|_| config.resolved_packages_rel());
        aliases.insert("packages".to_string(), json!(rel));
    }
    if let Some(spkg_dir) = pm.server_packages_dir(project_root, config) {
        let rel = spkg_dir
            .strip_prefix(project_root)
            .map(fs_util::to_posix)
            .unwrap_or_else(|_| config.resolved_server_packages_rel());
        aliases.insert("serverpackages".to_string(), json!(rel));
    }

    let doc = json!({
        "languageMode": "strict",
        "aliases": aliases
    });
    let pretty = serde_json::to_string_pretty(&doc).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to serialize `.luaurc`: {e}"),
        )
    })?;
    fs_util::safe_write_file_if_changed(
        project_root,
        &project_root.join(".luaurc"),
        format!("{pretty}\n"),
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn build_rojo_project_json_value(
    project_name: &str,
    project_root: &Path,
    config: &RoGridConfig,
    place: &ResolvedPlaceConfig,
    out_prefix: &str,
    pkg_parent_prefix: &str,
    first_layout: ReplicatedFirstLayout,
    allow_local: bool,
    is_release: bool,
) -> Value {
    let pm = crate::adapters::create_package_manager(config.package_manager());
    let is_argon = config.sync_backend() == SyncBackendKind::Argon;
    let unknown_key = if is_argon {
        "$keepUnknowns"
    } else {
        "$ignoreUnknownInstances"
    };

    let mut rep_storage = Map::new();
    rep_storage.insert("$className".to_string(), json!("ReplicatedStorage"));
    rep_storage.insert(unknown_key.to_string(), json!(true));
    rep_storage.insert(
        "RoGrid".to_string(),
        json!({ "$path": format!("{out_prefix}/ReplicatedStorage/RoGrid") }),
    );

    if let Some(pkg_dir) = pm.packages_dir(project_root, config) {
        let rel = pkg_dir
            .strip_prefix(project_root)
            .map(fs_util::to_posix)
            .unwrap_or_else(|_| config.resolved_packages_rel());
        rep_storage.insert(
            "Packages".to_string(),
            json!({ "$path": format!("{pkg_parent_prefix}{rel}") }),
        );
    }

    let mut tree = Map::new();
    tree.insert("$className".to_string(), json!("DataModel"));
    tree.insert(unknown_key.to_string(), json!(true));
    tree.insert("ReplicatedStorage".to_string(), Value::Object(rep_storage));

    let mut sss = Map::new();
    sss.insert("$className".to_string(), json!("ServerScriptService"));
    sss.insert(unknown_key.to_string(), json!(true));
    sss.insert(
        "RoGrid".to_string(),
        json!({ "$path": format!("{out_prefix}/ServerScriptService/RoGrid") }),
    );
    tree.insert("ServerScriptService".to_string(), Value::Object(sss));

    if let Some(spkg_dir) = pm.server_packages_dir(project_root, config) {
        let rel = spkg_dir
            .strip_prefix(project_root)
            .map(fs_util::to_posix)
            .unwrap_or_else(|_| config.resolved_server_packages_rel());
        let mut ss = Map::new();
        ss.insert("$className".to_string(), json!("ServerStorage"));
        ss.insert(unknown_key.to_string(), json!(true));
        ss.insert(
            "ServerPackages".to_string(),
            json!({ "$path": format!("{pkg_parent_prefix}{rel}") }),
        );
        tree.insert("ServerStorage".to_string(), Value::Object(ss));
    }

    if first_layout.is_active() {
        let mut rf = Map::new();
        rf.insert("$className".to_string(), json!("ReplicatedFirst"));
        rf.insert(unknown_key.to_string(), json!(true));
        rf.insert(
            "RoGrid".to_string(),
            json!({ "$path": format!("{out_prefix}/ReplicatedFirst/RoGrid") }),
        );
        tree.insert("ReplicatedFirst".to_string(), Value::Object(rf));
    }

    let mut sps = Map::new();
    sps.insert("$className".to_string(), json!("StarterPlayerScripts"));
    sps.insert(unknown_key.to_string(), json!(true));
    sps.insert(
        "RoGrid".to_string(),
        json!({ "$path": format!("{out_prefix}/StarterPlayer/StarterPlayerScripts/RoGrid") }),
    );
    let mut sp = Map::new();
    sp.insert("$className".to_string(), json!("StarterPlayer"));
    sp.insert(unknown_key.to_string(), json!(true));
    sp.insert("StarterPlayerScripts".to_string(), Value::Object(sps));
    tree.insert("StarterPlayer".to_string(), Value::Object(sp));

    // Optional `tree` escape hatch from `rogrid.toml` (already deep-merged with `[places.<id>.tree]`).
    // Rebase `$path` entries against the emitted project JSON location (`../` for single-place,
    // `../../../` for `.rogrid/places/<id>/*.project.json`, `""` for ejected root project),
    // and never let `[tree]` overwrite RoGrid-managed script or package containers.
    let has_packages = pm.packages_dir(project_root, config).is_some();
    let has_server_packages = pm.server_packages_dir(project_root, config).is_some();
    let has_first = first_layout.is_active();
    if let Some(toml_tree) = &place.tree
        && let Ok(mut json_tree) = serde_json::to_value(toml_tree)
    {
        rebase_tree_paths(&mut json_tree, pkg_parent_prefix);
        if let Value::Object(extra_map) = json_tree {
            merge_json_objects_protected(
                &mut tree,
                extra_map,
                &[],
                has_packages,
                has_server_packages,
                has_first,
            );
        }
    }

    let display_name = if place.is_multi_place {
        format!("{project_name} [{}]", place.id)
    } else {
        project_name.to_string()
    };

    let mut root = Map::new();
    root.insert("name".to_string(), json!(display_name));
    if !is_release {
        if is_argon {
            if let Some(ids) = place.effective_serve_place_ids(allow_local) {
                root.insert("placeIds".to_string(), json!(ids));
            }
        } else {
            if let Some(ids) = place.effective_serve_place_ids(allow_local) {
                root.insert("servePlaceIds".to_string(), json!(ids));
            }
            if !place.blocked_place_ids.is_empty() {
                root.insert(
                    "blockedPlaceIds".to_string(),
                    json!(place.blocked_place_ids),
                );
            }
        }
    }
    root.insert("tree".to_string(), Value::Object(tree));
    Value::Object(root)
}

pub fn emit_place_project_json(
    ir: &ProjectIR,
    config: &RoGridConfig,
    place: &ResolvedPlaceConfig,
    is_release: bool,
    allow_local: bool,
) -> Result<PathBuf, Diagnostic> {
    let dest = if is_release {
        place.release_project_json_path(&ir.project_root)
    } else {
        place.dev_project_json_path(&ir.project_root)
    };
    let out_prefix = if is_release {
        place.release_out_rel_from_project_json()
    } else {
        place.dev_out_rel_from_project_json()
    };
    let project = build_rojo_project_json_value(
        &ir.project_name,
        &ir.project_root,
        config,
        place,
        &out_prefix,
        place.project_json_parent_prefix(),
        ReplicatedFirstLayout::from_ir(ir),
        allow_local,
        is_release,
    );
    let pretty = serde_json::to_string_pretty(&project).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to serialize `{}`: {e}", fs_util::to_posix(&dest)),
        )
    })?;
    fs_util::safe_write_file_if_changed(&ir.project_root, &dest, format!("{pretty}\n"))?;
    Ok(dest)
}

fn rebase_relative_tree_path(raw: &str, parent_prefix: &str) -> String {
    let normalized = raw.trim().replace('\\', "/");
    let mut trimmed = normalized.as_str();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    if trimmed.is_empty() || trimmed == "." {
        return if parent_prefix.is_empty() {
            ".".to_string()
        } else {
            parent_prefix.trim_end_matches('/').to_string()
        };
    }
    format!("{parent_prefix}{trimmed}")
}

fn rebase_tree_paths(val: &mut Value, parent_prefix: &str) {
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "$path" {
                    match v {
                        Value::String(s) => {
                            *s = rebase_relative_tree_path(s, parent_prefix);
                        }
                        Value::Object(path_obj) => {
                            if let Some(Value::String(opt)) = path_obj.get_mut("optional") {
                                *opt = rebase_relative_tree_path(opt, parent_prefix);
                            }
                        }
                        _ => {}
                    }
                } else {
                    rebase_tree_paths(v, parent_prefix);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                rebase_tree_paths(item, parent_prefix);
            }
        }
        _ => {}
    }
}

fn merge_json_objects_protected(
    base: &mut Map<String, Value>,
    extra: Map<String, Value>,
    ancestors: &[&str],
    has_packages_node: bool,
    has_server_packages_node: bool,
    has_first_node: bool,
) {
    for (k, v) in extra {
        if is_rogrid_managed_tree_path(
            ancestors,
            &k,
            has_packages_node,
            has_server_packages_node,
            has_first_node,
        ) {
            continue;
        }
        // Protect root DataModel and RoGrid-managed service roots from `$path` overrides or disabling unknown-instance safety.
        if k == "$path"
            && matches!(
                ancestors,
                [] | ["ReplicatedStorage"]
                    | ["ServerScriptService"]
                    | ["StarterPlayer"]
                    | ["StarterPlayer", "StarterPlayerScripts"]
                    | ["ReplicatedFirst"]
            )
        {
            continue;
        }
        if matches!(k.as_str(), "$ignoreUnknownInstances" | "$keepUnknowns")
            && v == Value::Bool(false)
            && matches!(
                ancestors,
                [] | ["ReplicatedStorage"]
                    | ["ServerScriptService"]
                    | ["StarterPlayer"]
                    | ["StarterPlayer", "StarterPlayerScripts"]
                    | ["ReplicatedFirst"]
                    | ["ServerStorage"]
                    | ["Workspace"]
                    | ["Lighting"]
            )
        {
            continue;
        }
        match (base.get_mut(&k), v) {
            (Some(Value::Object(base_obj)), Value::Object(extra_obj)) => {
                let mut next_ancestors = Vec::with_capacity(ancestors.len() + 1);
                next_ancestors.extend_from_slice(ancestors);
                next_ancestors.push(&k);
                merge_json_objects_protected(
                    base_obj,
                    extra_obj,
                    &next_ancestors,
                    has_packages_node,
                    has_server_packages_node,
                    has_first_node,
                );
            }
            (_, val) => {
                base.insert(k, val);
            }
        }
    }
}

#[derive(Default)]
struct TreeNode {
    file_path: Option<String>,
    children: BTreeMap<String, TreeNode>,
}

impl TreeNode {
    fn insert(&mut self, segments: &[&str], file_path: String) {
        if segments.is_empty() {
            self.file_path = Some(file_path);
            return;
        }
        let child = self.children.entry(segments[0].to_string()).or_default();
        child.insert(&segments[1..], file_path);
    }

    fn to_sourcemap_children(&self) -> Vec<Value> {
        self.children
            .iter()
            .map(|(name, node)| {
                let class_name = if node.file_path.is_some() {
                    "ModuleScript"
                } else {
                    "Folder"
                };
                let mut obj = Map::new();
                obj.insert("name".to_string(), json!(name));
                obj.insert("className".to_string(), json!(class_name));
                if let Some(fp) = &node.file_path {
                    obj.insert("filePaths".to_string(), json!([fp]));
                }
                if !node.children.is_empty() {
                    obj.insert(
                        "children".to_string(),
                        Value::Array(node.to_sourcemap_children()),
                    );
                }
                Value::Object(obj)
            })
            .collect()
    }
}

fn build_realm_tree(modules: &[&ModuleIR], project_root: &Path) -> Vec<Value> {
    let mut root = TreeNode::default();
    for m in modules {
        let rel = m
            .source_file
            .strip_prefix(project_root)
            .unwrap_or(&m.source_file);
        let segs: Vec<&str> = m.module_path.split('/').filter(|s| !s.is_empty()).collect();
        root.insert(&segs, fs_util::to_posix(rel));
    }
    root.to_sourcemap_children()
}

fn build_net_stub_tree(modules: &[&ModuleIR], prefix: &str) -> Vec<Value> {
    let mut root = TreeNode::default();
    for m in modules {
        let segs: Vec<&str> = m.module_path.split('/').filter(|s| !s.is_empty()).collect();
        let stub_path = if m.is_init {
            format!("{prefix}/{}/init.luau", m.module_path)
        } else {
            format!("{prefix}/{}.luau", m.module_path)
        };
        root.insert(&segs, stub_path);
    }
    root.to_sourcemap_children()
}

fn build_scoped_realm_children(
    modules: &[&ModuleIR],
    project_root: &Path,
    realm_folder: &str,
    always_include_global: bool,
) -> Vec<Value> {
    let mut global_mods: Vec<&ModuleIR> = Vec::new();
    let mut group_mods: BTreeMap<&str, Vec<&ModuleIR>> = BTreeMap::new();
    let mut place_mods: BTreeMap<&str, Vec<&ModuleIR>> = BTreeMap::new();

    for &m in modules {
        match &m.scope {
            Scope::Global => global_mods.push(m),
            Scope::Group(g) => group_mods.entry(g.as_str()).or_default().push(m),
            Scope::Place(p) => place_mods.entry(p.as_str()).or_default().push(m),
        }
    }

    let mut out = Vec::new();
    if always_include_global || !global_mods.is_empty() {
        out.push(json!({
            "name": realm_folder,
            "className": "Folder",
            "children": build_realm_tree(&global_mods, project_root)
        }));
    }
    if !group_mods.is_empty() {
        let mut group_children = Vec::new();
        for (g, mods) in group_mods {
            group_children.push(json!({
                "name": g,
                "className": "Folder",
                "children": [
                    {
                        "name": realm_folder,
                        "className": "Folder",
                        "children": build_realm_tree(&mods, project_root)
                    }
                ]
            }));
        }
        out.push(json!({
            "name": "Groups",
            "className": "Folder",
            "children": group_children
        }));
    }
    if !place_mods.is_empty() {
        let mut place_children = Vec::new();
        for (p, mods) in place_mods {
            place_children.push(json!({
                "name": p,
                "className": "Folder",
                "children": [
                    {
                        "name": realm_folder,
                        "className": "Folder",
                        "children": build_realm_tree(&mods, project_root)
                    }
                ]
            }));
        }
        out.push(json!({
            "name": "Places",
            "className": "Folder",
            "children": place_children
        }));
    }
    out
}

fn build_scoped_net_children(server_mods: &[&ModuleIR], client_mods: &[&ModuleIR]) -> Vec<Value> {
    let mut global_server: Vec<&ModuleIR> = Vec::new();
    let mut global_client: Vec<&ModuleIR> = Vec::new();
    let mut group_server: BTreeMap<&str, Vec<&ModuleIR>> = BTreeMap::new();
    let mut group_client: BTreeMap<&str, Vec<&ModuleIR>> = BTreeMap::new();
    let mut place_server: BTreeMap<&str, Vec<&ModuleIR>> = BTreeMap::new();
    let mut place_client: BTreeMap<&str, Vec<&ModuleIR>> = BTreeMap::new();

    for &m in server_mods {
        match &m.scope {
            Scope::Global => global_server.push(m),
            Scope::Group(g) => group_server.entry(g.as_str()).or_default().push(m),
            Scope::Place(p) => place_server.entry(p.as_str()).or_default().push(m),
        }
    }
    for &m in client_mods {
        match &m.scope {
            Scope::Global => global_client.push(m),
            Scope::Group(g) => group_client.entry(g.as_str()).or_default().push(m),
            Scope::Place(p) => place_client.entry(p.as_str()).or_default().push(m),
        }
    }

    let mut out = vec![
        json!({
            "name": "Server",
            "className": "Folder",
            "children": build_net_stub_tree(&global_server, ".rogrid/stubs/net/server")
        }),
        json!({
            "name": "Client",
            "className": "Folder",
            "children": build_net_stub_tree(&global_client, ".rogrid/stubs/net/client")
        }),
    ];

    let all_groups: std::collections::BTreeSet<&str> = group_server
        .keys()
        .chain(group_client.keys())
        .copied()
        .collect();
    if !all_groups.is_empty() {
        let mut children = Vec::new();
        for g in all_groups {
            let mut g_children = Vec::new();
            if let Some(mods) = group_server.get(g) {
                g_children.push(json!({
                    "name": "Server",
                    "className": "Folder",
                    "children": build_net_stub_tree(mods, &format!(".rogrid/stubs/net/groups/{g}/server"))
                }));
            }
            if let Some(mods) = group_client.get(g) {
                g_children.push(json!({
                    "name": "Client",
                    "className": "Folder",
                    "children": build_net_stub_tree(mods, &format!(".rogrid/stubs/net/groups/{g}/client"))
                }));
            }
            children.push(json!({
                "name": g,
                "className": "Folder",
                "children": g_children
            }));
        }
        out.push(json!({
            "name": "Groups",
            "className": "Folder",
            "children": children
        }));
    }

    let all_places: std::collections::BTreeSet<&str> = place_server
        .keys()
        .chain(place_client.keys())
        .copied()
        .collect();
    if !all_places.is_empty() {
        let mut children = Vec::new();
        for p in all_places {
            let mut p_children = Vec::new();
            if let Some(mods) = place_server.get(p) {
                p_children.push(json!({
                    "name": "Server",
                    "className": "Folder",
                    "children": build_net_stub_tree(mods, &format!(".rogrid/stubs/net/places/{p}/server"))
                }));
            }
            if let Some(mods) = place_client.get(p) {
                p_children.push(json!({
                    "name": "Client",
                    "className": "Folder",
                    "children": build_net_stub_tree(mods, &format!(".rogrid/stubs/net/places/{p}/client"))
                }));
            }
            children.push(json!({
                "name": p,
                "className": "Folder",
                "children": p_children
            }));
        }
        out.push(json!({
            "name": "Places",
            "className": "Folder",
            "children": children
        }));
    }

    out
}

const MAX_SOURCEMAP_FS_DEPTH: usize = 32;
const MAX_SOURCEMAP_PACKAGE_NODES: usize = 50_000;
const MAX_SOURCEMAP_JSON_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SOURCEMAP_TOTAL_JSON_BYTES: u64 = 16 * 1024 * 1024;

/// Pre-scanned sourcemap subtrees for `ReplicatedStorage.Packages`, `ServerStorage.ServerPackages`,
/// and `[tree.*]` entries from `rogrid.toml`, cached across `rogrid dev` rebuilds and live Studio
/// world updates until package or `[tree.*]` directories change.
#[derive(Debug, Clone, Default)]
pub struct CachedPackageNodes {
    pub packages: Option<Arc<Value>>,
    pub server_packages: Option<Arc<Value>>,
    pub tree_nodes: Arc<Vec<Value>>,
}

struct WalkCtx<'a> {
    project_root: &'a Path,
    canon_root: Option<&'a Path>,
    canon_pkg_root: Option<&'a Path>,
    active_dirs: HashSet<PathBuf>,
    visited_symlinks: HashSet<PathBuf>,
    remaining_nodes: usize,
    remaining_json_bytes: u64,
}

impl<'a> WalkCtx<'a> {
    fn take_node(&mut self) -> bool {
        if self.remaining_nodes == 0 {
            return false;
        }
        self.remaining_nodes -= 1;
        true
    }
}

/// Strips JSONC line comments (`//`), block comments (`/* ... */`), and trailing commas
/// while preserving string literals intact.
fn strip_jsonc(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut no_comments = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            no_comments.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            no_comments.push(b);
            i += 1;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            no_comments.push(b);
            i += 1;
        }
    }

    // Second pass: drop trailing commas before `}` or `]` outside strings.
    let mut out = Vec::with_capacity(no_comments.len());
    i = 0;
    in_string = false;
    escaped = false;
    while i < no_comments.len() {
        let b = no_comments[i];
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
        } else if b == b',' {
            let mut j = i + 1;
            while j < no_comments.len() && no_comments[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < no_comments.len() && (no_comments[j] == b'}' || no_comments[j] == b']') {
                i += 1;
                continue;
            }
            out.push(b);
            i += 1;
        } else {
            out.push(b);
            i += 1;
        }
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn parse_jsonc(raw: &str) -> Option<Value> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .or_else(|| serde_json::from_str::<Value>(&strip_jsonc(raw)).ok())
}

fn classify_rojo_file(file_name: &str) -> Option<(&str, &'static str)> {
    if file_name.ends_with(".meta.json")
        || file_name.ends_with(".meta.jsonc")
        || file_name.ends_with(".project.json")
        || file_name.ends_with(".project.jsonc")
        || file_name.ends_with(".model.json")
        || file_name.ends_with(".model.jsonc")
    {
        return None;
    }
    for (suffix, class_name) in [
        (".server.luau", "Script"),
        (".server.lua", "Script"),
        (".client.luau", "LocalScript"),
        (".client.lua", "LocalScript"),
        (".plugin.luau", "Script"),
        (".plugin.lua", "Script"),
        (".luau", "ModuleScript"),
        (".lua", "ModuleScript"),
        (".jsonc", "ModuleScript"),
        (".json", "ModuleScript"),
        (".toml", "ModuleScript"),
        (".yaml", "ModuleScript"),
        (".yml", "ModuleScript"),
        (".csv", "LocalizationTable"),
        (".txt", "StringValue"),
    ] {
        if let Some(stem) = file_name.strip_suffix(suffix)
            && !stem.is_empty()
        {
            return Some((stem, class_name));
        }
    }
    None
}

fn normalize_rel_posix(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::Normal(os) => {
                parts.push(os.to_string_lossy().into_owned());
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {}
        }
    }
    parts.join("/")
}

fn rel_posix_path(path: &Path, ctx: &WalkCtx<'_>) -> String {
    if let Ok(rel) = path.strip_prefix(ctx.project_root) {
        return normalize_rel_posix(rel);
    }
    if let Some(cr) = ctx.canon_root
        && let Ok(canon) = fs::canonicalize(path)
        && let Ok(rel) = canon.strip_prefix(cr)
    {
        return normalize_rel_posix(rel);
    }
    fs_util::to_posix(path)
}

fn resolve_project_tree_path(val: &Value) -> Option<(&str, bool)> {
    match val {
        Value::String(s) => Some((s.as_str(), false)),
        Value::Object(obj) => obj
            .get("optional")
            .and_then(Value::as_str)
            .map(|s| (s, true)),
        _ => None,
    }
}

fn sort_sourcemap_children(children: &mut [Value]) {
    children.sort_by(|a, b| {
        let an = a.get("name").and_then(Value::as_str).unwrap_or("");
        let bn = b.get("name").and_then(Value::as_str).unwrap_or("");
        an.cmp(bn).then_with(|| {
            let ac = a.get("className").and_then(Value::as_str).unwrap_or("");
            let bc = b.get("className").and_then(Value::as_str).unwrap_or("");
            ac.cmp(bc)
        })
    });
}

fn is_path_within_bound(path: &Path, ctx: &WalkCtx<'_>) -> bool {
    let bound = ctx.canon_pkg_root.or(ctx.canon_root);
    match (bound, fs::canonicalize(path).ok()) {
        (Some(b), Some(canon)) => canon.starts_with(b),
        (None, Some(_)) => true,
        (_, None) => false,
    }
}

fn read_bounded_json_file(path: &Path, ctx: &mut WalkCtx<'_>) -> Option<String> {
    let len = fs::metadata(path).ok()?.len();
    if len > MAX_SOURCEMAP_JSON_BYTES || len > ctx.remaining_json_bytes {
        return None;
    }
    ctx.remaining_json_bytes -= len;
    fs::read_to_string(path).ok()
}

fn model_json_stem(file_name: &str) -> Option<&str> {
    for suffix in [".model.json", ".model.jsonc"] {
        if let Some(stem) = file_name.strip_suffix(suffix)
            && !stem.is_empty()
        {
            return Some(stem);
        }
    }
    None
}

fn build_model_json_child(val: &Value, ctx: &mut WalkCtx<'_>, depth: usize) -> Option<Value> {
    if depth > MAX_SOURCEMAP_FS_DEPTH || !ctx.take_node() {
        return None;
    }
    let map = val.as_object()?;
    let class_name = map
        .get("ClassName")
        .or_else(|| map.get("className"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let name = map
        .get("Name")
        .or_else(|| map.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(class_name);

    let mut obj = Map::new();
    obj.insert("name".to_string(), json!(name));
    obj.insert("className".to_string(), json!(class_name));
    if let Some(raw_children) = map
        .get("Children")
        .or_else(|| map.get("children"))
        .and_then(Value::as_array)
    {
        let mut children: Vec<Value> = Vec::new();
        for child_val in raw_children {
            if let Some(child_node) = build_model_json_child(child_val, ctx, depth + 1) {
                children.push(child_node);
            }
        }
        if !children.is_empty() {
            sort_sourcemap_children(&mut children);
            obj.insert("children".to_string(), Value::Array(children));
        }
    }
    Some(Value::Object(obj))
}

fn build_rojo_model_json_node(
    path: &Path,
    node_name: &str,
    ctx: &mut WalkCtx<'_>,
    depth: usize,
) -> Option<Value> {
    if depth > MAX_SOURCEMAP_FS_DEPTH || !ctx.take_node() {
        return None;
    }
    let raw = read_bounded_json_file(path, ctx)?;
    let Value::Object(map) = parse_jsonc(&raw)? else {
        return None;
    };
    let class_name = map
        .get("ClassName")
        .or_else(|| map.get("className"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;

    let mut obj = Map::new();
    obj.insert("name".to_string(), json!(node_name));
    obj.insert("className".to_string(), json!(class_name));
    obj.insert("filePaths".to_string(), json!([rel_posix_path(path, ctx)]));
    if let Some(raw_children) = map
        .get("Children")
        .or_else(|| map.get("children"))
        .and_then(Value::as_array)
    {
        let mut children: Vec<Value> = Vec::new();
        for child_val in raw_children {
            if let Some(child_node) = build_model_json_child(child_val, ctx, depth + 1) {
                children.push(child_node);
            }
        }
        if !children.is_empty() {
            sort_sourcemap_children(&mut children);
            obj.insert("children".to_string(), Value::Array(children));
        }
    }
    Some(Value::Object(obj))
}

/// Infers Rojo's built-in `className` for well-known Roblox DataModel services and
/// built-in service children (`StarterPlayer.*`, `Workspace.Terrain`) when `$className` is omitted.
fn infer_rojo_builtin_class<'a>(parent_name: Option<&str>, node_name: &'a str) -> Option<&'a str> {
    match parent_name {
        None => {
            if (node_name.ends_with("Service") && crate::roblox_api::is_class(node_name))
                || matches!(
                    node_name,
                    "Chat"
                        | "ContentProvider"
                        | "CoreGui"
                        | "Debris"
                        | "KeyframeSequenceProvider"
                        | "Lighting"
                        | "NetworkClient"
                        | "NetworkServer"
                        | "Players"
                        | "ReplicatedFirst"
                        | "ReplicatedStorage"
                        | "ScriptContext"
                        | "Selection"
                        | "ServerStorage"
                        | "StarterGui"
                        | "StarterPack"
                        | "StarterPlayer"
                        | "Stats"
                        | "StudioData"
                        | "Teams"
                        | "Workspace"
                )
            {
                Some(node_name)
            } else {
                None
            }
        }
        Some("StarterPlayer") => match node_name {
            "StarterPlayerScripts" | "StarterCharacterScripts" => Some(node_name),
            _ => None,
        },
        Some("Workspace") => match node_name {
            "Terrain" => Some("Terrain"),
            _ => None,
        },
        _ => None,
    }
}

fn merge_sourcemap_child(children: &mut Vec<Value>, incoming: Value) {
    let Some(incoming_name) = incoming.get("name").and_then(Value::as_str) else {
        return;
    };
    if let Some(existing) = children
        .iter_mut()
        .find(|c| c.get("name").and_then(Value::as_str) == Some(incoming_name))
    {
        if let (Some(existing_obj), Some(mut incoming_obj)) =
            (existing.as_object_mut(), incoming.as_object().cloned())
        {
            let existing_has_fp = existing_obj.get("filePaths").is_some();
            let incoming_fp = incoming_obj.remove("filePaths");
            if let Some(fp) = incoming_fp {
                existing_obj.insert("filePaths".to_string(), fp);
                if let Some(cls) = incoming_obj.remove("className") {
                    existing_obj.insert("className".to_string(), cls);
                }
            } else if !existing_has_fp
                && let Some(cls) = incoming_obj.remove("className")
                && cls.as_str() != Some("Folder")
            {
                existing_obj.insert("className".to_string(), cls);
            }
            if let Some(Value::Array(incoming_children)) = incoming_obj.remove("children") {
                let mut merged_children = match existing_obj.remove("children") {
                    Some(Value::Array(arr)) => arr,
                    _ => Vec::new(),
                };
                for child in incoming_children {
                    merge_sourcemap_child(&mut merged_children, child);
                }
                if !merged_children.is_empty() {
                    sort_sourcemap_children(&mut merged_children);
                    existing_obj.insert("children".to_string(), Value::Array(merged_children));
                }
            }
        }
    } else {
        children.push(incoming);
    }
}

fn build_rojo_project_tree_node(
    tree: &Map<String, Value>,
    base_dir: &Path,
    node_name: &str,
    datamodel_parent: Option<Option<&str>>,
    ctx: &mut WalkCtx<'_>,
    depth: usize,
) -> Option<Value> {
    if depth > MAX_SOURCEMAP_FS_DEPTH || !ctx.take_node() {
        return None;
    }

    let has_explicit_children = tree.keys().any(|k| !k.starts_with('$'));
    let make_folder = || {
        let mut m = Map::new();
        m.insert("name".to_string(), json!(node_name));
        m.insert("className".to_string(), json!("Folder"));
        m
    };

    let mut obj = if let Some(path_val) = tree.get("$path")
        && let Some((raw_rel, is_optional)) = resolve_project_tree_path(path_val)
    {
        let normalized_rel = raw_rel.trim().replace('\\', "/");
        let target = base_dir.join(&normalized_rel);
        let canon_target = fs::canonicalize(&target).ok();
        let bound = ctx.canon_pkg_root.or(ctx.canon_root);
        let within_bound = match (bound, &canon_target) {
            (Some(b), Some(ct)) => ct.starts_with(b),
            (None, Some(_)) => true,
            (_, None) => false,
        };
        if within_bound {
            let is_self_dir = canon_target
                .as_ref()
                .is_some_and(|ct| fs::canonicalize(base_dir).ok().as_ref() == Some(ct));
            let resolved = if is_self_dir {
                build_rojo_dir_contents(base_dir, node_name, ctx, depth + 1)
            } else {
                build_rojo_fs_node(&target, node_name, false, true, ctx, depth + 1)
            };
            match resolved {
                Some(Value::Object(m)) => m,
                _ if is_optional && !has_explicit_children && tree.get("$className").is_none() => {
                    return None;
                }
                _ => make_folder(),
            }
        } else if is_optional && !has_explicit_children && tree.get("$className").is_none() {
            return None;
        } else {
            make_folder()
        }
    } else {
        make_folder()
    };

    if let Some(cls) = tree.get("$className").and_then(Value::as_str) {
        obj.insert("className".to_string(), json!(cls));
    } else if obj.get("className").and_then(Value::as_str) == Some("Folder")
        && obj.get("filePaths").is_none()
        && let Some(parent_opt) = datamodel_parent
        && let Some(inferred) = infer_rojo_builtin_class(parent_opt, node_name)
    {
        obj.insert("className".to_string(), json!(inferred));
    }

    let next_datamodel_parent = match datamodel_parent {
        Some(None) => Some(Some(node_name)),
        _ => None,
    };

    let mut children: Vec<Value> = match obj.remove("children") {
        Some(Value::Array(arr)) => arr,
        _ => Vec::new(),
    };

    for (key, val) in tree {
        if key.starts_with('$') {
            continue;
        }
        if let Some(sub_tree) = val.as_object()
            && let Some(child_node) = build_rojo_project_tree_node(
                sub_tree,
                base_dir,
                key,
                next_datamodel_parent,
                ctx,
                depth + 1,
            )
        {
            merge_sourcemap_child(&mut children, child_node);
        }
    }

    if !children.is_empty() {
        sort_sourcemap_children(&mut children);
        obj.insert("children".to_string(), Value::Array(children));
    }

    Some(Value::Object(obj))
}

fn build_rojo_dir_contents(
    path: &Path,
    node_name: &str,
    ctx: &mut WalkCtx<'_>,
    depth: usize,
) -> Option<Value> {
    if depth > MAX_SOURCEMAP_FS_DEPTH || !ctx.take_node() {
        return None;
    }

    let mut entries: Vec<(String, PathBuf, fs::FileType)> = match fs::read_dir(path) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let ft = e.file_type().ok()?;
                let name = e.file_name().to_str()?.to_string();
                Some((name, e.path(), ft))
            })
            .collect(),
        Err(_) => return None,
    };
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let is_regular_or_file = |p: &Path, ft: &fs::FileType, ctx: &WalkCtx<'_>| -> bool {
        if ft.is_file() {
            true
        } else if ft.is_symlink() {
            p.is_file() && is_path_within_bound(p, ctx)
        } else {
            false
        }
    };

    // Detect Rojo `init.*` script for this directory (`.luau` preferred over `.lua`).
    let mut class_name: String = "Folder".to_string();
    let mut init_file: Option<PathBuf> = None;
    for (init_name, init_cls) in [
        ("init.luau", "ModuleScript"),
        ("init.lua", "ModuleScript"),
        ("init.server.luau", "Script"),
        ("init.server.lua", "Script"),
        ("init.client.luau", "LocalScript"),
        ("init.client.lua", "LocalScript"),
    ] {
        if let Some((_, p, _)) = entries
            .iter()
            .find(|(n, p, ft)| n == init_name && is_regular_or_file(p, ft, ctx))
        {
            class_name = init_cls.to_string();
            init_file = Some(p.clone());
            break;
        }
    }
    if init_file.is_none() {
        for meta_name in ["init.meta.json", "init.meta.jsonc"] {
            if let Some((_, meta_path, _)) = entries
                .iter()
                .find(|(n, p, ft)| n == meta_name && is_regular_or_file(p, ft, ctx))
                && let Some(raw) = read_bounded_json_file(meta_path, ctx)
                && let Some(meta) = parse_jsonc(&raw)
                && let Some(cls) = meta.get("className").and_then(Value::as_str)
            {
                class_name = cls.to_string();
                break;
            }
        }
    }

    let mut children: Vec<Value> = Vec::new();
    for (name, entry_path, ft) in entries {
        if matches!(
            name.as_str(),
            ".git"
                | ".DS_Store"
                | "Thumbs.db"
                | "init.luau"
                | "init.lua"
                | "init.server.luau"
                | "init.server.lua"
                | "init.client.luau"
                | "init.client.lua"
                | "init.meta.json"
                | "init.meta.jsonc"
        ) {
            continue;
        }
        let is_symlink = ft.is_symlink();
        let is_dir = if ft.is_dir() {
            true
        } else if is_symlink {
            entry_path.is_dir()
        } else {
            false
        };
        if is_dir {
            if let Some(child) =
                build_rojo_fs_node(&entry_path, &name, true, is_symlink, ctx, depth + 1)
            {
                children.push(child);
            }
        } else {
            let is_file = if ft.is_file() {
                true
            } else if is_symlink {
                entry_path.is_file() && is_path_within_bound(&entry_path, ctx)
            } else {
                false
            };
            if is_file {
                if let Some(stem) = model_json_stem(&name) {
                    if let Some(model_node) =
                        build_rojo_model_json_node(&entry_path, stem, ctx, depth + 1)
                    {
                        children.push(model_node);
                    }
                } else if let Some((stem, child_cls)) = classify_rojo_file(&name)
                    && ctx.take_node()
                {
                    children.push(json!({
                        "name": stem,
                        "className": child_cls,
                        "filePaths": [rel_posix_path(&entry_path, ctx)],
                    }));
                }
            }
        }
    }

    let mut obj = Map::new();
    obj.insert("name".to_string(), json!(node_name));
    obj.insert("className".to_string(), json!(class_name));
    if let Some(fp) = init_file {
        obj.insert("filePaths".to_string(), json!([rel_posix_path(&fp, ctx)]));
    }
    if !children.is_empty() {
        sort_sourcemap_children(&mut children);
        obj.insert("children".to_string(), Value::Array(children));
    }
    Some(Value::Object(obj))
}

fn build_rojo_fs_node(
    path: &Path,
    node_name: &str,
    override_name_from_project: bool,
    check_symlink_target: bool,
    ctx: &mut WalkCtx<'_>,
    depth: usize,
) -> Option<Value> {
    if depth > MAX_SOURCEMAP_FS_DEPTH {
        return None;
    }

    if path.is_file() {
        if check_symlink_target && !is_path_within_bound(path, ctx) {
            return None;
        }
        let file_name = path.file_name()?.to_str()?;
        if model_json_stem(file_name).is_some() {
            return build_rojo_model_json_node(path, node_name, ctx, depth);
        }
        if !ctx.take_node() {
            return None;
        }
        let (_, class_name) = classify_rojo_file(file_name)?;
        return Some(json!({
            "name": node_name,
            "className": class_name,
            "filePaths": [rel_posix_path(path, ctx)],
        }));
    }

    if !path.is_dir() {
        return None;
    }

    // Only canonicalize symlinked directories or `$path` targets to avoid an O(N) syscall per
    // regular directory while preventing symlink escapes, `$path` ancestor cycles, and diamond-symlink blowups.
    let mut tracked_active_dir: Option<PathBuf> = None;
    if check_symlink_target {
        let canon_dir = fs::canonicalize(path).ok()?;
        let bound = ctx.canon_pkg_root.or(ctx.canon_root);
        if let Some(b) = bound
            && !canon_dir.starts_with(b)
        {
            return None;
        }
        let is_symlink = fs::symlink_metadata(path)
            .ok()
            .is_some_and(|m| m.file_type().is_symlink());
        // Deduplicate all symlink hops (preventing diamond-symlink blowups) and also deduplicate
        // repeated `$path` targets inside package scans (bounding hostile nested project files),
        // while allowing intentional duplicate plain `$path` entries under user `[tree.*]`.
        if (is_symlink || ctx.canon_pkg_root.is_some())
            && !ctx.visited_symlinks.insert(canon_dir.clone())
        {
            return None;
        }
        if !ctx.active_dirs.insert(canon_dir.clone()) {
            return None;
        }
        tracked_active_dir = Some(canon_dir);
    }

    // Respect nested Rojo `default.project.json` / `.jsonc` inside Pesde/Wally packages
    // (e.g. `"name": "Roact"`, `"tree": { "$path": "src" }`).
    let mut nested_result: Option<Value> = None;
    let mut matched_nested_project = false;
    for proj_name in ["default.project.json", "default.project.jsonc"] {
        let nested_project = path.join(proj_name);
        if nested_project.is_file()
            && is_path_within_bound(&nested_project, ctx)
            && let Some(raw) = read_bounded_json_file(&nested_project, ctx)
            && let Some(Value::Object(proj_doc)) = parse_jsonc(&raw)
            && let Some(tree) = proj_doc.get("tree").and_then(Value::as_object)
        {
            let effective_name = if override_name_from_project {
                proj_doc
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(node_name)
            } else {
                node_name
            };
            nested_result =
                build_rojo_project_tree_node(tree, path, effective_name, None, ctx, depth + 1);
            matched_nested_project = true;
            break;
        }
    }

    let result = if matched_nested_project {
        nested_result
    } else {
        build_rojo_dir_contents(path, node_name, ctx, depth)
    };

    if let Some(canon_dir) = tracked_active_dir {
        ctx.active_dirs.remove(&canon_dir);
    }

    result
}

/// Scans `[tree.*]` entries from a `toml::Value` into Rojo-compatible sourcemap JSON subtrees.
pub fn scan_tree_sourcemap_nodes_from_value(
    project_root: &Path,
    toml_tree: Option<&toml::Value>,
) -> Vec<Value> {
    let Some(toml_tree) = toml_tree else {
        return Vec::new();
    };
    let Ok(Value::Object(json_tree)) = serde_json::to_value(toml_tree) else {
        return Vec::new();
    };

    let canon_root = fs::canonicalize(project_root).ok();
    let mut remaining_nodes = MAX_SOURCEMAP_PACKAGE_NODES;
    let mut remaining_json_bytes = MAX_SOURCEMAP_TOTAL_JSON_BYTES;
    let mut out = Vec::new();

    for (key, val) in &json_tree {
        if key.starts_with('$') {
            continue;
        }
        let Some(sub_tree) = val.as_object() else {
            continue;
        };
        let mut ctx = WalkCtx {
            project_root,
            canon_root: canon_root.as_deref(),
            canon_pkg_root: None,
            active_dirs: HashSet::new(),
            visited_symlinks: HashSet::new(),
            remaining_nodes,
            remaining_json_bytes,
        };
        if let Some(node) =
            build_rojo_project_tree_node(sub_tree, project_root, key, Some(None), &mut ctx, 0)
        {
            out.push(node);
        }
        remaining_nodes = ctx.remaining_nodes;
        remaining_json_bytes = ctx.remaining_json_bytes;
    }

    sort_sourcemap_children(&mut out);
    out
}

/// Scans `[tree.*]` entries from `rogrid.toml` into Rojo-compatible sourcemap JSON subtrees.
pub fn scan_tree_sourcemap_nodes(project_root: &Path, config: &RoGridConfig) -> Vec<Value> {
    scan_tree_sourcemap_nodes_from_value(project_root, config.tree.as_ref())
}

/// Scans `Packages`, `ServerPackages`, and `[tree.*]` directories (including per-place tree overlay)
/// into Rojo-compatible sourcemap JSON subtrees.
pub fn scan_package_sourcemap_nodes_for_place(
    project_root: &Path,
    config: &RoGridConfig,
    place: &ResolvedPlaceConfig,
) -> CachedPackageNodes {
    let pm = crate::adapters::create_package_manager(config.package_manager());
    let canon_root = fs::canonicalize(project_root).ok();

    let scan_one = |dir: PathBuf, node_name: &str| -> Option<Arc<Value>> {
        let canon_pkg = fs::canonicalize(&dir).ok();
        let mut ctx = WalkCtx {
            project_root,
            canon_root: canon_root.as_deref(),
            canon_pkg_root: canon_pkg.as_deref(),
            active_dirs: HashSet::new(),
            visited_symlinks: HashSet::new(),
            remaining_nodes: MAX_SOURCEMAP_PACKAGE_NODES,
            remaining_json_bytes: MAX_SOURCEMAP_TOTAL_JSON_BYTES,
        };
        if let Some(cp) = &canon_pkg {
            ctx.active_dirs.insert(cp.clone());
            ctx.visited_symlinks.insert(cp.clone());
        }
        build_rojo_fs_node(&dir, node_name, false, false, &mut ctx, 0).map(Arc::new)
    };

    let packages = pm
        .packages_dir(project_root, config)
        .and_then(|d| scan_one(d, "Packages"));
    let server_packages = pm
        .server_packages_dir(project_root, config)
        .and_then(|d| scan_one(d, "ServerPackages"));
    let tree_nodes = Arc::new(scan_tree_sourcemap_nodes_from_value(
        project_root,
        place.tree.as_ref(),
    ));

    CachedPackageNodes {
        packages,
        server_packages,
        tree_nodes,
    }
}

/// Scans `Packages`, `ServerPackages`, and global `[tree.*]` directories into Rojo-compatible sourcemap JSON subtrees.
pub fn scan_package_sourcemap_nodes(
    project_root: &Path,
    config: &RoGridConfig,
) -> CachedPackageNodes {
    if let Ok(place) = config.default_or_single_place() {
        scan_package_sourcemap_nodes_for_place(project_root, config, &place)
    } else {
        let pm = crate::adapters::create_package_manager(config.package_manager());
        let canon_root = fs::canonicalize(project_root).ok();
        let scan_one = |dir: PathBuf, node_name: &str| -> Option<Arc<Value>> {
            let canon_pkg = fs::canonicalize(&dir).ok();
            let mut ctx = WalkCtx {
                project_root,
                canon_root: canon_root.as_deref(),
                canon_pkg_root: canon_pkg.as_deref(),
                active_dirs: HashSet::new(),
                visited_symlinks: HashSet::new(),
                remaining_nodes: MAX_SOURCEMAP_PACKAGE_NODES,
                remaining_json_bytes: MAX_SOURCEMAP_TOTAL_JSON_BYTES,
            };
            if let Some(cp) = &canon_pkg {
                ctx.active_dirs.insert(cp.clone());
                ctx.visited_symlinks.insert(cp.clone());
            }
            build_rojo_fs_node(&dir, node_name, false, false, &mut ctx, 0).map(Arc::new)
        };
        let packages = pm
            .packages_dir(project_root, config)
            .and_then(|d| scan_one(d, "Packages"));
        let server_packages = pm
            .server_packages_dir(project_root, config)
            .and_then(|d| scan_one(d, "ServerPackages"));
        let tree_nodes = Arc::new(scan_tree_sourcemap_nodes(project_root, config));
        CachedPackageNodes {
            packages,
            server_packages,
            tree_nodes,
        }
    }
}

pub fn emit_sourcemap_json(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
) -> Result<(), Diagnostic> {
    let place = config.default_or_single_place()?;
    emit_sourcemap_json_to(ir, config, &place, &rogrid_dir.join("sourcemap.json"), None)
}

pub fn emit_sourcemap_json_with_packages(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
    cached_packages: Option<&CachedPackageNodes>,
) -> Result<(), Diagnostic> {
    let place = config.default_or_single_place()?;
    emit_sourcemap_json_to(
        ir,
        config,
        &place,
        &rogrid_dir.join("sourcemap.json"),
        cached_packages,
    )
}

pub fn emit_sourcemap_json_to(
    ir: &ProjectIR,
    config: &RoGridConfig,
    place: &ResolvedPlaceConfig,
    dest_path: &Path,
    cached_packages: Option<&CachedPackageNodes>,
) -> Result<(), Diagnostic> {
    let owned_packages;
    let pkg_nodes = match cached_packages {
        Some(cached) => cached,
        None => {
            owned_packages =
                scan_package_sourcemap_nodes_for_place(&ir.project_root, config, place);
            &owned_packages
        }
    };

    let shared_mods: Vec<&ModuleIR> = ir
        .modules
        .iter()
        .filter(|m| m.realm == Realm::Shared)
        .collect();
    let server_mods: Vec<&ModuleIR> = ir
        .modules
        .iter()
        .filter(|m| m.realm == Realm::Server)
        .collect();
    let client_mods: Vec<&ModuleIR> = ir
        .modules
        .iter()
        .filter(|m| m.realm == Realm::Client)
        .collect();
    let first_mods: Vec<&ModuleIR> = ir
        .modules
        .iter()
        .filter(|m| m.realm == Realm::First)
        .collect();

    let server_net_mods = ir.server_net_modules();
    let client_ep_mods = ir.client_endpoint_modules();

    let mut rep_rogrid_children: Vec<Value> = vec![
        json!({
            "name": "Runtime",
            "className": "ModuleScript",
            "filePaths": [".rogrid/stubs/rogrid/init.luau"]
        }),
        json!({
            "name": "Modules",
            "className": "Folder",
            "children": [
                {
                    "name": "boot",
                    "className": "ModuleScript",
                    "filePaths": [".rogrid/stubs/rogrid/boot.luau"]
                },
                {
                    "name": "place",
                    "className": "ModuleScript",
                    "filePaths": [".rogrid/stubs/rogrid/place.luau"]
                },
                {
                    "name": "react",
                    "className": "ModuleScript",
                    "filePaths": [".rogrid/stubs/rogrid/react.luau"]
                },
                {
                    "name": "fusion",
                    "className": "ModuleScript",
                    "filePaths": [".rogrid/stubs/rogrid/fusion.luau"]
                },
                {
                    "name": "vide",
                    "className": "ModuleScript",
                    "filePaths": [".rogrid/stubs/rogrid/vide.luau"]
                }
            ]
        }),
    ];
    rep_rogrid_children.extend(build_scoped_realm_children(
        &shared_mods,
        &ir.project_root,
        "Shared",
        true,
    ));
    rep_rogrid_children.push(json!({
        "name": "Net",
        "className": "Folder",
        "children": build_scoped_net_children(&server_net_mods, &client_ep_mods)
    }));

    let mut rep_children: Vec<Value> = vec![json!({
        "name": "RoGrid",
        "className": "Folder",
        "children": rep_rogrid_children
    })];

    let has_packages_node = if let Some(pkg_node) = &pkg_nodes.packages {
        rep_children.push(pkg_node.as_ref().clone());
        true
    } else {
        false
    };

    let server_rogrid_children =
        build_scoped_realm_children(&server_mods, &ir.project_root, "Server", true);
    let client_rogrid_children =
        build_scoped_realm_children(&client_mods, &ir.project_root, "Client", true);

    let mut root_children: Vec<Value> = vec![
        json!({
            "name": "ReplicatedStorage",
            "className": "ReplicatedStorage",
            "children": rep_children
        }),
        json!({
            "name": "ServerScriptService",
            "className": "ServerScriptService",
            "children": [
                {
                    "name": "RoGrid",
                    "className": "Folder",
                    "children": server_rogrid_children
                }
            ]
        }),
        json!({
            "name": "StarterPlayer",
            "className": "StarterPlayer",
            "children": [
                {
                    "name": "StarterPlayerScripts",
                    "className": "StarterPlayerScripts",
                    "children": [
                        {
                            "name": "RoGrid",
                            "className": "Folder",
                            "children": client_rogrid_children
                        }
                    ]
                }
            ]
        }),
    ];

    let first_layout = ReplicatedFirstLayout::from_ir(ir);
    let has_first_node = if first_layout.is_active() {
        let mut rf_rogrid_children =
            build_scoped_realm_children(&first_mods, &ir.project_root, "First", false);
        if first_layout.has_first_boot {
            rf_rogrid_children.push(json!({
                "name": "boot",
                "className": "ModuleScript",
                "filePaths": [".rogrid/stubs/rogrid/boot.luau"]
            }));
        }
        if first_layout.has_first_place {
            rf_rogrid_children.push(json!({
                "name": "place",
                "className": "ModuleScript",
                "filePaths": [".rogrid/stubs/rogrid/place.luau"]
            }));
        }
        root_children.push(json!({
            "name": "ReplicatedFirst",
            "className": "ReplicatedFirst",
            "children": [
                {
                    "name": "RoGrid",
                    "className": "Folder",
                    "children": rf_rogrid_children
                }
            ]
        }));
        true
    } else {
        false
    };

    let has_server_packages_node = if let Some(spkg_node) = &pkg_nodes.server_packages {
        root_children.push(json!({
            "name": "ServerStorage",
            "className": "ServerStorage",
            "children": [spkg_node.as_ref().clone()]
        }));
        true
    } else {
        false
    };

    // Merge `[tree.*]` entries from `rogrid.toml` without overwriting RoGrid's managed script
    // or package containers (`RoGrid`, `Packages`, `ServerPackages`).
    for tree_node in pkg_nodes.tree_nodes.iter() {
        merge_tree_node_into_children(
            &mut root_children,
            tree_node,
            &[],
            has_packages_node,
            has_server_packages_node,
            has_first_node,
        );
    }

    // Merge Studio place DataModel services (Workspace, StarterGui, ServerStorage, user assets in
    // ReplicatedStorage, etc.) without overwriting RoGrid's own `RoGrid/` script or package trees.
    for world_service in &ir.world.services {
        merge_world_node_into_children(
            &mut root_children,
            world_service,
            &[],
            has_packages_node,
            has_server_packages_node,
            has_first_node,
        );
    }

    let sourcemap = json!({
        "name": ir.project_name,
        "className": "DataModel",
        "children": root_children
    });

    let pretty = serde_json::to_string_pretty(&sourcemap).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!(
                "failed to serialize `{}`: {e}",
                fs_util::to_posix(dest_path)
            ),
        )
    })?;
    fs_util::safe_write_file_if_changed(&ir.project_root, dest_path, format!("{pretty}\n"))?;
    Ok(())
}

fn is_rogrid_managed_tree_path(
    ancestors: &[&str],
    name: &str,
    has_packages_node: bool,
    has_server_packages_node: bool,
    has_first_node: bool,
) -> bool {
    match ancestors {
        ["ReplicatedStorage"] => name == "RoGrid" || (has_packages_node && name == "Packages"),
        ["ReplicatedFirst"] => has_first_node && name == "RoGrid",
        ["ServerScriptService"] => name == "RoGrid",
        ["StarterPlayer", "StarterPlayerScripts"] => name == "RoGrid",
        ["ServerStorage"] => has_server_packages_node && name == "ServerPackages",
        _ => false,
    }
}

fn merge_tree_node_into_children(
    existing_children: &mut Vec<Value>,
    tree_node: &Value,
    ancestors: &[&str],
    has_packages_node: bool,
    has_server_packages_node: bool,
    has_first_node: bool,
) {
    let Some(node_name) = tree_node.get("name").and_then(Value::as_str) else {
        return;
    };
    if is_rogrid_managed_tree_path(
        ancestors,
        node_name,
        has_packages_node,
        has_server_packages_node,
        has_first_node,
    ) {
        return;
    }

    if let Some(existing) = existing_children
        .iter_mut()
        .find(|c| c.get("name").and_then(Value::as_str) == Some(node_name))
    {
        if existing.get("filePaths").is_some() {
            return;
        }
        let Some(incoming_children) = tree_node.get("children").and_then(Value::as_array) else {
            return;
        };
        if incoming_children.is_empty() {
            return;
        }
        let mut next_ancestors = Vec::with_capacity(ancestors.len() + 1);
        next_ancestors.extend_from_slice(ancestors);
        next_ancestors.push(node_name);
        if let Some(obj) = existing.as_object_mut() {
            let children_val = obj
                .entry("children".to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = children_val.as_array_mut() {
                for child in incoming_children {
                    merge_tree_node_into_children(
                        arr,
                        child,
                        &next_ancestors,
                        has_packages_node,
                        has_server_packages_node,
                        has_first_node,
                    );
                }
            }
        }
    } else {
        existing_children.push(tree_node.clone());
    }
}

fn merge_world_node_into_children(
    existing_children: &mut Vec<Value>,
    world_node: &crate::world::WorldNode,
    ancestors: &[&str],
    has_packages_node: bool,
    has_server_packages_node: bool,
    has_first_node: bool,
) {
    // Never overwrite RoGrid's managed `RoGrid/` containers, `__RoGridNet`, or filesystem-backed
    // `Packages` / `ServerPackages` with Studio world snapshots that lack `filePaths`.
    let is_skipped_rogrid = matches!(
        (ancestors, world_node.name.as_str()),
        (["ReplicatedStorage"], "RoGrid" | "__RoGridNet")
            | (["ServerScriptService"], "RoGrid")
            | (["StarterPlayer", "StarterPlayerScripts"], "RoGrid")
            | (["ReplicatedFirst"], "RoGrid")
    );
    if is_skipped_rogrid
        || is_rogrid_managed_tree_path(
            ancestors,
            &world_node.name,
            has_packages_node,
            has_server_packages_node,
            has_first_node,
        )
    {
        return;
    }

    if let Some(existing) = existing_children
        .iter_mut()
        .find(|c| c.get("name").and_then(Value::as_str) == Some(world_node.name.as_str()))
    {
        // Never replace a RoGrid-managed script node (one carrying `filePaths`) or reserved script container.
        if existing.get("filePaths").is_some() {
            return;
        }
        if world_node.children.is_empty() {
            return;
        }
        let mut next_ancestors = Vec::with_capacity(ancestors.len() + 1);
        next_ancestors.extend_from_slice(ancestors);
        next_ancestors.push(&world_node.name);
        if let Some(obj) = existing.as_object_mut() {
            let children_val = obj
                .entry("children".to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = children_val.as_array_mut() {
                for child in &world_node.children {
                    merge_world_node_into_children(
                        arr,
                        child,
                        &next_ancestors,
                        has_packages_node,
                        has_server_packages_node,
                        has_first_node,
                    );
                }
            }
        }
    } else {
        existing_children.push(world_node.to_sourcemap_json());
    }
}
