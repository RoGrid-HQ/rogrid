use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;
use crate::ir::{ModuleIR, ProjectIR, Realm};

/// Generates:
/// 1. Single root `.luaurc` (NEVER nested `.luaurc`).
/// 2. `.rogrid/default.project.json` (Rojo 7.7+ compatible, with optional `rogrid.toml` `[tree]` merge).
/// 3. `.rogrid/sourcemap.json` mapped directly to `src/` (NOT `.rogrid/out/`).
pub fn emit_project_files(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
) -> Result<(), Diagnostic> {
    emit_project_files_with_packages(ir, config, rogrid_dir, None)
}

pub fn emit_project_files_with_packages(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
    cached_packages: Option<&CachedPackageNodes>,
) -> Result<(), Diagnostic> {
    emit_root_luaurc(&ir.project_root, config)?;
    emit_rojo_project_json(ir, config, rogrid_dir)?;
    emit_sourcemap_json_with_packages(ir, config, rogrid_dir, cached_packages)?;
    Ok(())
}

fn emit_root_luaurc(project_root: &Path, config: &RoGridConfig) -> Result<(), Diagnostic> {
    let pm = crate::adapters::create_package_manager(config.package_manager);
    let mut aliases = Map::new();
    aliases.insert("server".to_string(), json!(config.paths.server));
    aliases.insert("client".to_string(), json!(config.paths.client));
    aliases.insert("shared".to_string(), json!(config.paths.shared));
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

pub fn build_rojo_project_json_value(
    project_name: &str,
    project_root: &Path,
    config: &RoGridConfig,
    out_prefix: &str,
    pkg_parent_prefix: &str,
) -> Value {
    let pm = crate::adapters::create_package_manager(config.package_manager);
    let mut rep_storage = Map::new();
    rep_storage.insert("$className".to_string(), json!("ReplicatedStorage"));
    rep_storage.insert(
        "RoGrid".to_string(),
        json!({ "$path": format!("{out_prefix}/ReplicatedStorage/RoGrid") }),
    );
    rep_storage.insert(
        "Shared".to_string(),
        json!({ "$path": format!("{out_prefix}/ReplicatedStorage/Shared") }),
    );
    rep_storage.insert(
        "Net".to_string(),
        json!({ "$path": format!("{out_prefix}/ReplicatedStorage/Net") }),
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
    tree.insert("ReplicatedStorage".to_string(), Value::Object(rep_storage));
    tree.insert(
        "ServerScriptService".to_string(),
        json!({
            "$className": "ServerScriptService",
            "$path": format!("{out_prefix}/ServerScriptService")
        }),
    );

    if let Some(spkg_dir) = pm.server_packages_dir(project_root, config) {
        let rel = spkg_dir
            .strip_prefix(project_root)
            .map(fs_util::to_posix)
            .unwrap_or_else(|_| config.resolved_server_packages_rel());
        tree.insert(
            "ServerStorage".to_string(),
            json!({
                "$className": "ServerStorage",
                "ServerPackages": { "$path": format!("{pkg_parent_prefix}{rel}") }
            }),
        );
    }

    tree.insert(
        "StarterPlayer".to_string(),
        json!({
            "$className": "StarterPlayer",
            "StarterPlayerScripts": {
                "$className": "StarterPlayerScripts",
                "$path": format!("{out_prefix}/StarterPlayer/StarterPlayerScripts")
            }
        }),
    );

    // Optional `tree` escape hatch from `rogrid.toml`.
    // Rebase `$path` entries (relative to project root in `rogrid.toml`) against the emitted
    // project JSON location (`../` for `.rogrid/*.project.json`, `""` for ejected root project).
    if let Some(toml_tree) = &config.tree
        && let Ok(mut json_tree) = serde_json::to_value(toml_tree)
    {
        rebase_tree_paths(&mut json_tree, pkg_parent_prefix);
        if let Value::Object(extra_map) = json_tree {
            merge_json_objects(&mut tree, extra_map);
        }
    }

    json!({
        "name": project_name,
        "tree": Value::Object(tree)
    })
}

fn emit_rojo_project_json(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
) -> Result<(), Diagnostic> {
    emit_rojo_project_json_to(ir, config, rogrid_dir, "out", "default.project.json")
}

pub fn emit_rojo_project_json_to(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
    out_prefix: &str,
    filename: &str,
) -> Result<(), Diagnostic> {
    let project = build_rojo_project_json_value(
        &ir.project_name,
        &ir.project_root,
        config,
        out_prefix,
        "../",
    );
    let pretty = serde_json::to_string_pretty(&project).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!("failed to serialize `.rogrid/{filename}`: {e}"),
        )
    })?;
    fs_util::safe_write_file_if_changed(
        &ir.project_root,
        &rogrid_dir.join(filename),
        format!("{pretty}\n"),
    )?;
    Ok(())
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

fn merge_json_objects(base: &mut Map<String, Value>, extra: Map<String, Value>) {
    for (k, v) in extra {
        match (base.get_mut(&k), v) {
            (Some(Value::Object(base_obj)), Value::Object(extra_obj)) => {
                merge_json_objects(base_obj, extra_obj);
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

const MAX_SOURCEMAP_FS_DEPTH: usize = 32;
const MAX_SOURCEMAP_PACKAGE_NODES: usize = 50_000;

/// Pre-scanned sourcemap subtrees for `ReplicatedStorage.Packages` and `ServerStorage.ServerPackages`,
/// cached across `rogrid dev` rebuilds and live Studio world updates until package directories change.
#[derive(Debug, Clone, Default)]
pub struct CachedPackageNodes {
    pub packages: Option<Value>,
    pub server_packages: Option<Value>,
}

struct WalkCtx<'a> {
    project_root: &'a Path,
    canon_root: Option<&'a Path>,
    canon_pkg_root: Option<&'a Path>,
    visited_symlinks: HashSet<PathBuf>,
    remaining_nodes: usize,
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

fn build_rojo_project_tree_node(
    tree: &Map<String, Value>,
    base_dir: &Path,
    node_name: &str,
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
        let target = base_dir.join(raw_rel);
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
    }

    let mut children: Vec<Value> = match obj.remove("children") {
        Some(Value::Array(arr)) => arr,
        _ => Vec::new(),
    };

    for (key, val) in tree {
        if key.starts_with('$') {
            continue;
        }
        if let Some(sub_tree) = val.as_object()
            && let Some(child_node) =
                build_rojo_project_tree_node(sub_tree, base_dir, key, ctx, depth + 1)
        {
            children.push(child_node);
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

    let is_regular_or_file = |p: &Path, ft: &fs::FileType| -> bool {
        if ft.is_file() {
            true
        } else if ft.is_symlink() {
            p.is_file()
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
            .find(|(n, p, ft)| n == init_name && is_regular_or_file(p, ft))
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
                .find(|(n, p, ft)| n == meta_name && is_regular_or_file(p, ft))
                && let Ok(raw) = fs::read_to_string(meta_path)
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
                entry_path.is_file()
            } else {
                false
            };
            if is_file
                && let Some((stem, child_cls)) = classify_rojo_file(&name)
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
        if !ctx.take_node() {
            return None;
        }
        let file_name = path.file_name()?.to_str()?;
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
    // regular directory while still preventing symlink escapes and diamond-symlink blowups.
    if check_symlink_target {
        let canon_dir = fs::canonicalize(path).ok()?;
        let bound = ctx.canon_pkg_root.or(ctx.canon_root);
        if let Some(b) = bound
            && !canon_dir.starts_with(b)
        {
            return None;
        }
        if !ctx.visited_symlinks.insert(canon_dir) {
            return None;
        }
    }

    // Respect nested Rojo `default.project.json` / `.jsonc` inside Pesde/Wally packages
    // (e.g. `"name": "Roact"`, `"tree": { "$path": "src" }`).
    for proj_name in ["default.project.json", "default.project.jsonc"] {
        let nested_project = path.join(proj_name);
        if nested_project.is_file()
            && let Ok(raw) = fs::read_to_string(&nested_project)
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
            return build_rojo_project_tree_node(tree, path, effective_name, ctx, depth + 1);
        }
    }

    build_rojo_dir_contents(path, node_name, ctx, depth)
}

/// Scans `Packages` and `ServerPackages` directories into Rojo-compatible sourcemap JSON subtrees.
pub fn scan_package_sourcemap_nodes(
    project_root: &Path,
    config: &RoGridConfig,
) -> CachedPackageNodes {
    let pm = crate::adapters::create_package_manager(config.package_manager);
    let canon_root = fs::canonicalize(project_root).ok();

    let scan_one = |dir: PathBuf, node_name: &str| -> Option<Value> {
        let canon_pkg = fs::canonicalize(&dir).ok();
        let mut ctx = WalkCtx {
            project_root,
            canon_root: canon_root.as_deref(),
            canon_pkg_root: canon_pkg.as_deref(),
            visited_symlinks: HashSet::new(),
            remaining_nodes: MAX_SOURCEMAP_PACKAGE_NODES,
        };
        if let Some(cp) = &canon_pkg {
            ctx.visited_symlinks.insert(cp.clone());
        }
        build_rojo_fs_node(&dir, node_name, false, false, &mut ctx, 0)
    };

    let packages = pm
        .packages_dir(project_root, config)
        .and_then(|d| scan_one(d, "Packages"));
    let server_packages = pm
        .server_packages_dir(project_root, config)
        .and_then(|d| scan_one(d, "ServerPackages"));

    CachedPackageNodes {
        packages,
        server_packages,
    }
}

pub fn emit_sourcemap_json(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
) -> Result<(), Diagnostic> {
    emit_sourcemap_json_with_packages(ir, config, rogrid_dir, None)
}

pub fn emit_sourcemap_json_with_packages(
    ir: &ProjectIR,
    config: &RoGridConfig,
    rogrid_dir: &Path,
    cached_packages: Option<&CachedPackageNodes>,
) -> Result<(), Diagnostic> {
    let owned_packages;
    let pkg_nodes = match cached_packages {
        Some(cached) => cached,
        None => {
            owned_packages = scan_package_sourcemap_nodes(&ir.project_root, config);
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

    let server_net_mods = ir.server_net_modules();
    let client_ep_mods = ir.client_endpoint_modules();

    let mut rep_children: Vec<Value> = vec![
        json!({
            "name": "RoGrid",
            "className": "ModuleScript",
            "filePaths": [".rogrid/stubs/rogrid/init.luau"]
        }),
        json!({
            "name": "Shared",
            "className": "Folder",
            "children": build_realm_tree(&shared_mods, &ir.project_root)
        }),
        json!({
            "name": "Net",
            "className": "Folder",
            "children": [
                {
                    "name": "Server",
                    "className": "Folder",
                    "children": build_net_stub_tree(&server_net_mods, ".rogrid/stubs/net/server")
                },
                {
                    "name": "Client",
                    "className": "Folder",
                    "children": build_net_stub_tree(&client_ep_mods, ".rogrid/stubs/net/client")
                }
            ]
        }),
    ];

    let has_packages_node = if let Some(pkg_node) = &pkg_nodes.packages {
        rep_children.push(pkg_node.clone());
        true
    } else {
        false
    };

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
                    "name": "Server",
                    "className": "Folder",
                    "children": build_realm_tree(&server_mods, &ir.project_root)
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
                            "name": "Client",
                            "className": "Folder",
                            "children": build_realm_tree(&client_mods, &ir.project_root)
                        }
                    ]
                }
            ]
        }),
    ];

    let has_server_packages_node = if let Some(spkg_node) = &pkg_nodes.server_packages {
        root_children.push(json!({
            "name": "ServerStorage",
            "className": "ServerStorage",
            "children": [spkg_node.clone()]
        }));
        true
    } else {
        false
    };

    // Merge Studio place DataModel services (Workspace, StarterGui, ServerStorage, user assets in
    // ReplicatedStorage, etc.) without overwriting RoGrid's own `src/` script or package trees.
    for world_service in &ir.world.services {
        merge_world_node_into_children(
            &mut root_children,
            world_service,
            0,
            None,
            has_packages_node,
            has_server_packages_node,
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
            format!("failed to serialize `.rogrid/sourcemap.json`: {e}"),
        )
    })?;
    fs_util::safe_write_file_if_changed(
        &ir.project_root,
        &rogrid_dir.join("sourcemap.json"),
        format!("{pretty}\n"),
    )?;
    Ok(())
}

fn merge_world_node_into_children(
    existing_children: &mut Vec<Value>,
    world_node: &crate::world::WorldNode,
    depth: usize,
    service_name: Option<&str>,
    has_packages_node: bool,
    has_server_packages_node: bool,
) {
    // Never overwrite RoGrid's filesystem-backed `Packages` / `ServerPackages` trees with
    // Studio world snapshots that lack `filePaths`.
    if depth == 1
        && ((service_name == Some("ReplicatedStorage")
            && world_node.name == "Packages"
            && has_packages_node)
            || (service_name == Some("ServerStorage")
                && world_node.name == "ServerPackages"
                && has_server_packages_node))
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
        let next_service = if depth == 0 {
            Some(world_node.name.as_str())
        } else {
            service_name
        };
        if let Some(obj) = existing.as_object_mut() {
            let children_val = obj
                .entry("children".to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = children_val.as_array_mut() {
                for child in &world_node.children {
                    merge_world_node_into_children(
                        arr,
                        child,
                        depth + 1,
                        next_service,
                        has_packages_node,
                        has_server_packages_node,
                    );
                }
            }
        }
    } else {
        existing_children.push(world_node.to_sourcemap_json());
    }
}
