mod ci;
mod dev;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde::Deserialize;

const DEFAULT_API_DUMP_URL: &str =
    "https://raw.githubusercontent.com/MaximumADHD/Roblox-Client-Tracker/roblox/API-Dump.json";

#[derive(Parser)]
#[command(name = "xtask", about = "RoGrid workspace automation tasks")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the live local dev loop (rebuilds Rust, live-reloads runtime & Studio plugin)
    Dev {
        /// Path to any RoGrid game folder (defaults to `examples/basic`)
        project: Option<PathBuf>,
        /// Run without spawning Rojo/Argon sync
        #[arg(long)]
        no_sync: bool,
        /// Disable the localhost Roblox Studio companion server
        #[arg(long)]
        no_plugin: bool,
        /// Localhost port for the Roblox Studio companion server
        #[arg(long, default_value_t = 34873)]
        plugin_port: u16,
    },
    /// Run the full CI verification suite locally (fmt, clippy, Rust tests, Lune runtime & E2E)
    Ci,
    /// Fetch the official Roblox API dump and regenerate crates/rogrid/src/roblox_api.rs
    UpdateRobloxApi {
        /// Optional local API-Dump.json file path instead of downloading
        #[arg(long)]
        input: Option<PathBuf>,
        /// Custom API-Dump.json URL
        #[arg(long, default_value = DEFAULT_API_DUMP_URL)]
        url: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiDump {
    #[serde(default)]
    version: Option<u64>,
    classes: Vec<ApiClass>,
    enums: Vec<ApiEnum>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiClass {
    name: String,
    superclass: String,
    #[serde(default)]
    members: Vec<ApiMember>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiMember {
    #[serde(default)]
    value_type: Option<ApiValueType>,
    #[serde(default)]
    return_type: Option<serde_json::Value>,
    #[serde(default)]
    parameters: Vec<ApiParameter>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiParameter {
    #[serde(rename = "Type")]
    param_type: ApiValueType,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiValueType {
    category: String,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiEnum {
    name: String,
    items: Vec<ApiEnumItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ApiEnumItem {
    name: String,
}

fn collect_datatypes_from_value(val: &serde_json::Value, out: &mut BTreeSet<String>) {
    match val {
        serde_json::Value::Object(map) => {
            if let (Some(cat), Some(name)) = (
                map.get("Category").and_then(|v| v.as_str()),
                map.get("Name").and_then(|v| v.as_str()),
            ) && cat == "DataType"
                && !name.is_empty()
                && name != "Tuple"
                && name != "Objects"
            {
                let clean = name.trim_end_matches('?');
                if clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    out.insert(clean.to_string());
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                collect_datatypes_from_value(item, out);
            }
        }
        _ => {}
    }
}

fn generate_roblox_api_rs(dump: &ApiDump, source_label: &str) -> String {
    let mut classes: BTreeMap<String, String> = BTreeMap::new();
    let mut datatypes: BTreeSet<String> = BTreeSet::new();

    for cls in &dump.classes {
        let super_name = if cls.superclass == "<<<ROOT>>>" {
            String::new()
        } else {
            cls.superclass.clone()
        };
        classes.insert(cls.name.clone(), super_name);

        for member in &cls.members {
            if let Some(vt) = &member.value_type
                && vt.category == "DataType"
            {
                let clean = vt.name.trim_end_matches('?');
                if clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    datatypes.insert(clean.to_string());
                }
            }
            if let Some(rt) = &member.return_type {
                collect_datatypes_from_value(rt, &mut datatypes);
            }
            for param in &member.parameters {
                if param.param_type.category == "DataType" {
                    let clean = param.param_type.name.trim_end_matches('?');
                    if clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                        datatypes.insert(clean.to_string());
                    }
                }
            }
        }
    }

    // Ensure modern Roblox datatypes exposed in Luau (like Content) are present
    // if referenced as Content/ContentId, while keeping everything derived from the dump.
    // Note: API-Dump already includes Content as a DataType in modern Roblox dumps.

    let mut enums: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in &dump.enums {
        let items = enums.entry(e.name.clone()).or_default();
        for item in &e.items {
            items.insert(item.name.clone());
        }
    }

    let mut buf = String::with_capacity(256 * 1024);
    writeln!(
        buf,
        "// @generated by `cargo run -p xtask -- update-roblox-api`."
    )
    .unwrap();
    let safe_source = source_label.replace(['\r', '\n'], " ");
    writeln!(buf, "// Source: {safe_source}").unwrap();
    writeln!(buf, "// Dump schema version: {}", dump.version.unwrap_or(0)).unwrap();
    writeln!(buf, "// Do not edit by hand.\n").unwrap();
    writeln!(buf, "#![allow(dead_code)]\n").unwrap();

    writeln!(
        buf,
        "pub const ROBLOX_API_DUMP_VERSION: u64 = {};\n",
        dump.version.unwrap_or(0)
    )
    .unwrap();

    // Classes table: (ClassName, SuperclassName) sorted lexicographically by ClassName
    writeln!(
        buf,
        "/// Sorted table of `(ClassName, SuperclassName)` for all Roblox `Instance` classes."
    )
    .unwrap();
    writeln!(buf, "pub const ROBLOX_CLASSES: &[(&str, &str)] = &[").unwrap();
    for (name, superclass) in &classes {
        writeln!(buf, "    ({name:?}, {superclass:?}),").unwrap();
    }
    writeln!(buf, "];\n").unwrap();

    // DataTypes table: sorted lexicographically
    writeln!(
        buf,
        "/// Sorted table of Roblox `DataType` names extracted from the official API dump."
    )
    .unwrap();
    writeln!(buf, "pub const ROBLOX_DATATYPES: &[&str] = &[").unwrap();
    for dt in &datatypes {
        writeln!(buf, "    {dt:?},").unwrap();
    }
    writeln!(buf, "];\n").unwrap();

    // Enums table: (EnumName, &[ItemNames]) sorted lexicographically
    writeln!(
        buf,
        "/// Sorted table of `(EnumName, &[ItemNames])` for all Roblox `Enum` types."
    )
    .unwrap();
    writeln!(buf, "pub const ROBLOX_ENUMS: &[(&str, &[&str])] = &[").unwrap();
    for (enum_name, items) in &enums {
        write!(buf, "    ({enum_name:?}, &[").unwrap();
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                buf.push_str(", ");
            }
            write!(buf, "{item:?}").unwrap();
        }
        writeln!(buf, "]),").unwrap();
    }
    writeln!(buf, "];\n").unwrap();

    // Lookup helpers
    buf.push_str(
        r#"/// Returns `true` if `name` is a known Roblox `Instance` class.
pub fn is_class(name: &str) -> bool {
    ROBLOX_CLASSES
        .binary_search_by_key(&name, |(cls, _)| *cls)
        .is_ok()
}

/// Returns the immediate superclass of a Roblox `Instance` class, if any.
pub fn superclass_of(name: &str) -> Option<&'static str> {
    let idx = ROBLOX_CLASSES
        .binary_search_by_key(&name, |(cls, _)| *cls)
        .ok()?;
    let super_name = ROBLOX_CLASSES[idx].1;
    if super_name.is_empty() {
        None
    } else {
        Some(super_name)
    }
}

/// Returns `true` if `class` is equal to or inherits from `ancestor`.
pub fn is_subclass_of(class: &str, ancestor: &str) -> bool {
    let mut current = Some(class);
    let mut depth = 0;
    while let Some(c) = current {
        if c == ancestor {
            return true;
        }
        depth += 1;
        if depth > 64 {
            break;
        }
        current = superclass_of(c);
    }
    false
}

/// Returns `true` if `name` is a known Roblox `DataType` (e.g. `Vector3`, `CFrame`, `Content`).
pub fn is_datatype(name: &str) -> bool {
    ROBLOX_DATATYPES.binary_search(&name).is_ok()
}

/// Returns `true` if `name` is a known Roblox `Enum` type (e.g. `KeyCode`, `Material`).
pub fn is_enum(name: &str) -> bool {
    ROBLOX_ENUMS
        .binary_search_by_key(&name, |(e, _)| *e)
        .is_ok()
}

/// Returns `true` if `enum_name` has an enum item named `item_name`.
pub fn is_enum_item(enum_name: &str, item_name: &str) -> bool {
    let Ok(idx) = ROBLOX_ENUMS.binary_search_by_key(&enum_name, |(e, _)| *e) else {
        return false;
    };
    ROBLOX_ENUMS[idx].1.binary_search(&item_name).is_ok()
}
"#,
    );

    buf
}

fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .context("xtask must live directly under workspace root")
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = workspace_root()?;
    match cli.command {
        Command::Dev {
            project,
            no_sync,
            no_plugin,
            plugin_port,
        } => {
            dev::run_dev(
                &root,
                dev::DevArgs {
                    project,
                    no_sync,
                    no_plugin,
                    plugin_port,
                },
            )?;
        }
        Command::Ci => {
            ci::run_ci(&root)?;
        }
        Command::UpdateRobloxApi { input, url } => {
            let (raw_json, source_label) = if let Some(path) = input {
                let text = fs::read_to_string(&path)
                    .with_context(|| format!("failed to read {}", path.display()))?;
                (text, format!("file:{}", path.display()))
            } else {
                println!("Fetching Roblox API dump from {url}...");
                let mut resp = ureq::get(&url)
                    .call()
                    .with_context(|| format!("HTTP GET failed for {url}"))?;
                let text = resp
                    .body_mut()
                    .with_config()
                    .limit(64 * 1024 * 1024)
                    .read_to_string()
                    .context("failed to read Roblox API dump response body")?;
                (text, url)
            };

            let dump: ApiDump =
                serde_json::from_str(&raw_json).context("failed to parse Roblox API-Dump.json")?;
            let generated = generate_roblox_api_rs(&dump, &source_label);

            let out_path = workspace_root()?
                .join("crates")
                .join("rogrid")
                .join("src")
                .join("roblox_api.rs");
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&out_path, generated)
                .with_context(|| format!("failed to write {}", out_path.display()))?;

            println!(
                "Generated {} ({} classes, {} enums).",
                out_path.display(),
                dump.classes.len(),
                dump.enums.len()
            );
        }
    }
    Ok(())
}
