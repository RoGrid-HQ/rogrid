use std::collections::BTreeMap;
use std::path::Path;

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
    emit_root_luaurc(&ir.project_root, config)?;
    emit_rojo_project_json(ir, config, rogrid_dir)?;
    emit_sourcemap_json(ir, rogrid_dir)?;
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

pub fn emit_sourcemap_json(ir: &ProjectIR, rogrid_dir: &Path) -> Result<(), Diagnostic> {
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

    let mut root_children: Vec<Value> = vec![
        json!({
            "name": "ReplicatedStorage",
            "className": "ReplicatedStorage",
            "children": [
                {
                    "name": "RoGrid",
                    "className": "ModuleScript",
                    "filePaths": [".rogrid/stubs/rogrid/init.luau"]
                },
                {
                    "name": "Shared",
                    "className": "Folder",
                    "children": build_realm_tree(&shared_mods, &ir.project_root)
                },
                {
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
                }
            ]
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

    // Merge Studio place DataModel services (Workspace, StarterGui, ServerStorage, user assets in
    // ReplicatedStorage, etc.) without overwriting RoGrid's own `src/` script nodes.
    for world_service in &ir.world.services {
        merge_world_node_into_children(&mut root_children, world_service);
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
) {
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
        if let Some(obj) = existing.as_object_mut() {
            let children_val = obj
                .entry("children".to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = children_val.as_array_mut() {
                for child in &world_node.children {
                    merge_world_node_into_children(arr, child);
                }
            }
        }
    } else {
        existing_children.push(world_node.to_sourcemap_json());
    }
}
