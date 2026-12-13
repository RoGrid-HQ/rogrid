use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use dialoguer::{Input, Select, theme::ColorfulTheme};
use serde_json::{Map, Value, json};

use crate::config::{PackageManagerKind, SyncBackendKind};
use crate::diagnostics::{Diagnostic, codes};
use crate::{CheckResult, check_project};

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub target_dir: PathBuf,
    pub name: Option<String>,
    pub sync: Option<SyncBackendKind>,
    pub pm: Option<PackageManagerKind>,
    pub yes: bool,
}

pub struct InitResult {
    pub project_root: PathBuf,
    pub project_name: String,
    pub sync: SyncBackendKind,
    pub pm: PackageManagerKind,
    pub check: CheckResult,
}

fn sanitize_project_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "rogrid-game".to_string()
    } else {
        trimmed.to_string()
    }
}

fn default_name_for_dir(dir: &Path) -> String {
    let abs = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(dir))
            .unwrap_or_else(|_| dir.to_path_buf())
    };
    let normalized = crate::fs_util::normalize_lexical(&abs);
    normalized
        .file_name()
        .and_then(|n| n.to_str())
        .map(sanitize_project_name)
        .unwrap_or_else(|| "rogrid-game".to_string())
}

fn prompt_line(prompt: &str, default: &str) -> Result<String, Diagnostic> {
    print!("{prompt} [{default}]: ");
    let _ = io::stdout().flush();
    let stdin = io::stdin();
    let mut line = String::new();
    stdin.lock().read_line(&mut line).map_err(|e| {
        Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("failed to read user input: {e}"),
        )
    })?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

fn resolve_init_choices(
    options: &InitOptions,
) -> Result<(String, SyncBackendKind, PackageManagerKind), Diagnostic> {
    let default_name = default_name_for_dir(&options.target_dir);

    if options.yes {
        let name = options
            .name
            .as_deref()
            .map(sanitize_project_name)
            .unwrap_or(default_name);
        let sync = options.sync.unwrap_or(SyncBackendKind::Rojo);
        let pm = options.pm.unwrap_or(PackageManagerKind::None);
        return Ok((name, sync, pm));
    }

    let interactive_tty = io::stdin().is_terminal() && io::stdout().is_terminal();

    if interactive_tty {
        let theme = ColorfulTheme::default();

        let name = match &options.name {
            Some(n) => sanitize_project_name(n),
            None => {
                let raw: String = Input::with_theme(&theme)
                    .with_prompt("Project name")
                    .default(default_name)
                    .interact_text()
                    .map_err(|e| {
                        Diagnostic::error(codes::CONFIG_INVALID, format!("setup cancelled: {e}"))
                    })?;
                sanitize_project_name(&raw)
            }
        };

        let sync = match options.sync {
            Some(s) => s,
            None => {
                let items = [
                    "Rojo (Recommended — live sync + .rbxl builds)",
                    "Studio Script Sync (Zero plugins — built into Roblox Studio)",
                    "Argon (One-way sync + .rbxl builds)",
                ];
                let selection = Select::with_theme(&theme)
                    .with_prompt("Sync backend")
                    .items(&items)
                    .default(0)
                    .interact()
                    .map_err(|e| {
                        Diagnostic::error(codes::CONFIG_INVALID, format!("setup cancelled: {e}"))
                    })?;
                match selection {
                    0 => SyncBackendKind::Rojo,
                    1 => SyncBackendKind::Studio,
                    2 => SyncBackendKind::Argon,
                    _ => unreachable!(),
                }
            }
        };

        let pm = match options.pm {
            Some(p) => p,
            None => {
                let items = [
                    "None (Zero setup — add libraries later)",
                    "Pesde (Modern Luau package manager)",
                    "Wally (Classic Roblox package manager)",
                ];
                let selection = Select::with_theme(&theme)
                    .with_prompt("Package manager")
                    .items(&items)
                    .default(0)
                    .interact()
                    .map_err(|e| {
                        Diagnostic::error(codes::CONFIG_INVALID, format!("setup cancelled: {e}"))
                    })?;
                match selection {
                    0 => PackageManagerKind::None,
                    1 => PackageManagerKind::Pesde,
                    2 => PackageManagerKind::Wally,
                    _ => unreachable!(),
                }
            }
        };

        return Ok((name, sync, pm));
    }

    let name = match &options.name {
        Some(n) => sanitize_project_name(n),
        None => sanitize_project_name(&prompt_line("Project name", &default_name)?),
    };

    let sync = match options.sync {
        Some(s) => s,
        None => {
            let answer = prompt_line("Sync backend (rojo / studio / argon)", "rojo")?;
            match answer.to_ascii_lowercase().as_str() {
                "rojo" => SyncBackendKind::Rojo,
                "studio" => SyncBackendKind::Studio,
                "argon" => SyncBackendKind::Argon,
                other => {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "unknown sync backend `{other}`; expected `rojo`, `studio`, or `argon`"
                        ),
                    ));
                }
            }
        }
    };

    let pm = match options.pm {
        Some(p) => p,
        None => {
            let answer = prompt_line("Package manager (none / pesde / wally)", "none")?;
            match answer.to_ascii_lowercase().as_str() {
                "none" => PackageManagerKind::None,
                "pesde" => PackageManagerKind::Pesde,
                "wally" => PackageManagerKind::Wally,
                other => {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "unknown package manager `{other}`; expected `none`, `pesde`, or `wally`"
                        ),
                    ));
                }
            }
        }
    };

    Ok((name, sync, pm))
}

/// Scaffolds a fresh RoGrid v0.6 project (config, `.gitignore`, `.vscode/settings.json`,
/// starter Luau modules) and runs an immediate compile so `.luaurc` and `.rogrid/stubs/`
/// exist from second zero.
pub fn init_project(options: InitOptions) -> Result<InitResult, Vec<Diagnostic>> {
    let (project_name, sync, pm) = resolve_init_choices(&options).map_err(|d| vec![d])?;

    let target_dir = if options.target_dir.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        options.target_dir.clone()
    };

    fs::create_dir_all(&target_dir).map_err(|e| {
        vec![Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("failed to create directory {}: {e}", target_dir.display()),
        )]
    })?;

    let project_root = crate::fs_util::canonicalize_clean(&target_dir);

    if project_root.join("rogrid.toml").exists() {
        return Err(vec![
            Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`rogrid.toml` already exists in {}", project_root.display()),
            )
            .with_help("choose an empty directory or edit the existing `rogrid.toml`"),
        ]);
    }

    // 1. rogrid.toml
    let rogrid_toml = format!(
        r#"[project]
name = "{project_name}"
sync = "{}"
package_manager = "{}"
"#,
        sync.as_str(),
        pm.as_str()
    );
    write_init_file(&project_root.join("rogrid.toml"), &rogrid_toml)?;

    // 2. .gitignore (merge cleanly if already present)
    update_gitignore(&project_root, pm)?;

    // 3. .vscode/settings.json (hide .rogrid/out/, ignore package internals, and point Luau-LSP at .rogrid/sourcemap.json)
    write_vscode_settings(&project_root, pm)?;

    // 4. Starter src/ files (only write if absent so existing code is never clobbered)
    write_if_missing(
        &project_root.join("src/shared/Types.luau"),
        r#"--!strict

export type Greeting = {
	message: string,
	serverTime: number,
}

local Types = {}

return Types
"#,
    )?;

    write_if_missing(
        &project_root.join("src/server/Hello.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Hello = {}

Hello.ping = RoGrid.event(function(player: Player, note: string)
	print(`[Server] Ping from {player.Name}: {note}`)
end)

Hello.getGreeting = RoGrid.request(function(player: Player, target: string): Types.Greeting
	return {
		message = `Hello, {target}! (from {player.Name})`,
		serverTime = os.time(),
	}
end)

return Hello
"#,
    )?;

    write_if_missing(
        &project_root.join("src/client/Banner.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")

local Banner = {}

Banner.announce = RoGrid.event(function(text: string)
	print(`[Banner] {text}`)
end)

return Banner
"#,
    )?;

    write_if_missing(
        &project_root.join("src/server/main.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")
local Banner = require("@net/client/Banner")

RoGrid.onPlayer(function(player: Player)
	Banner.announce.fire(player, `Welcome to the game, {player.Name}!`)
end)
"#,
    )?;

    write_if_missing(
        &project_root.join("src/client/main.luau"),
        r#"--!strict
local Hello = require("@net/server/Hello")

Hello.ping.fire("client-ready")

local ok, greeting = pcall(Hello.getGreeting.invoke, "RoGrid")
if ok then
	print(greeting.message)
end
"#,
    )?;

    // 5. Run initial compile so `.luaurc`, `.rogrid/stubs/`, `.rogrid/default.project.json`,
    //    and `.rogrid/sourcemap.json` exist immediately!
    let check = check_project(&project_root)?;

    Ok(InitResult {
        project_root,
        project_name,
        sync,
        pm,
        check,
    })
}

fn write_init_file(path: &Path, content: &str) -> Result<(), Vec<Diagnostic>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            vec![Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("failed to create directory {}: {e}", parent.display()),
            )]
        })?;
    }
    fs::write(path, content).map_err(|e| {
        vec![Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("failed to write {}: {e}", path.display()),
        )]
    })
}

fn write_if_missing(path: &Path, content: &str) -> Result<(), Vec<Diagnostic>> {
    if path.exists() {
        return Ok(());
    }
    write_init_file(path, content)
}

fn update_gitignore(project_root: &Path, pm: PackageManagerKind) -> Result<(), Vec<Diagnostic>> {
    let gitignore_path = project_root.join(".gitignore");
    let mut lines: Vec<String> = if gitignore_path.exists() {
        fs::read_to_string(&gitignore_path)
            .unwrap_or_default()
            .lines()
            .map(ToString::to_string)
            .collect()
    } else {
        Vec::new()
    };

    let mut required = vec![".rogrid/", "dist/", "ejected/", "*.rbxl.lock"];
    match pm {
        PackageManagerKind::Wally => {
            required.push("Packages/");
            required.push("ServerPackages/");
        }
        PackageManagerKind::Pesde => {
            required.push("roblox_packages/");
            required.push("roblox_server_packages/");
            required.push("luau_packages/");
            required.push("/lune_packages/");
            required.push("/.pesde/");
        }
        PackageManagerKind::None => {}
    }

    for entry in required {
        if !lines.iter().any(|l| l.trim() == entry) {
            lines.push(entry.to_string());
        }
    }

    let mut out = lines.join("\n");
    out.push('\n');
    write_init_file(&gitignore_path, &out)
}

fn write_vscode_settings(
    project_root: &Path,
    pm: PackageManagerKind,
) -> Result<(), Vec<Diagnostic>> {
    let settings_path = project_root.join(".vscode").join("settings.json");
    let mut obj: Map<String, Value> = if settings_path.exists() {
        fs::read_to_string(&settings_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    } else {
        Map::new()
    };

    obj.insert("luau-lsp.sourcemap.enabled".to_string(), json!(true));
    obj.insert("luau-lsp.sourcemap.autogenerate".to_string(), json!(false));
    obj.insert(
        "luau-lsp.sourcemap.sourcemapFile".to_string(),
        json!(".rogrid/sourcemap.json"),
    );

    // Ensure generated output and third-party package internals are ignored by Luau-LSP
    // without clobbering existing globs (package types still resolve via the sourcemap).
    let mut ignore_globs: Vec<Value> = obj
        .get("luau-lsp.ignoreGlobs")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut required_globs = vec![
        ".rogrid/out/**",
        ".rogrid/release-out/**",
        ".rogrid/places/**",
        ".rogrid/worlds/**",
        ".rogrid/.staging-*/**",
        "ejected/**",
    ];
    match pm {
        PackageManagerKind::Pesde => {
            required_globs.push("roblox_packages/**");
            required_globs.push("roblox_server_packages/**");
            required_globs.push("luau_packages/**");
            required_globs.push("lune_packages/**");
            required_globs.push(".pesde/**");
        }
        PackageManagerKind::Wally | PackageManagerKind::None => {
            required_globs.push("Packages/**");
            required_globs.push("ServerPackages/**");
        }
    }
    for glob in required_globs {
        if !ignore_globs.iter().any(|v| v.as_str() == Some(glob)) {
            ignore_globs.push(json!(glob));
        }
    }
    obj.insert(
        "luau-lsp.ignoreGlobs".to_string(),
        Value::Array(ignore_globs),
    );

    let mut search_exclude = obj
        .get("search.exclude")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    search_exclude.insert("**/.rogrid/out".to_string(), json!(true));
    search_exclude.insert("**/.rogrid/release-out".to_string(), json!(true));
    search_exclude.insert("**/.rogrid/places".to_string(), json!(true));
    search_exclude.insert("**/.rogrid/worlds".to_string(), json!(true));
    search_exclude.insert("**/.rogrid/.staging-*".to_string(), json!(true));
    obj.insert("search.exclude".to_string(), Value::Object(search_exclude));

    let mut watcher_exclude = obj
        .get("files.watcherExclude")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    watcher_exclude.insert("**/.rogrid/out/**".to_string(), json!(true));
    watcher_exclude.insert("**/.rogrid/release-out/**".to_string(), json!(true));
    watcher_exclude.insert("**/.rogrid/places/**".to_string(), json!(true));
    watcher_exclude.insert("**/.rogrid/worlds/**".to_string(), json!(true));
    watcher_exclude.insert("**/.rogrid/.staging-*/**".to_string(), json!(true));
    obj.insert(
        "files.watcherExclude".to_string(),
        Value::Object(watcher_exclude),
    );

    let pretty = serde_json::to_string_pretty(&Value::Object(obj)).map_err(|e| {
        vec![Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("failed to serialize `.vscode/settings.json`: {e}"),
        )]
    })?;
    write_init_file(&settings_path, &format!("{pretty}\n"))
}
