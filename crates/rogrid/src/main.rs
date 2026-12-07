use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use rogrid::companion::DEFAULT_COMPANION_PORT;
use rogrid::config::{PackageManagerKind, SyncBackendKind};
use rogrid::dev::{DevOptions, run_dev};
use rogrid::diagnostics::render_diagnostics;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::init::{InitOptions, init_project};
use rogrid::inspect::{
    InspectClient, build_query_string, format_endpoints_human, format_events_table,
    format_logs_human, format_state_human, format_summary_human,
};
use rogrid::plugin::{
    PLUGIN_INSTALL_TIP, PluginStatus, UninstallOutcome, export_plugin, install_plugin,
    plugin_status, should_show_plugin_install_tip, uninstall_plugin,
};
use rogrid::summary::format_endpoint_summary;

#[cfg(debug_assertions)]
const CLI_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-dev");
#[cfg(not(debug_assertions))]
const CLI_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(
    name = "rogrid",
    version = CLI_VERSION,
    about = "RoGrid — Next.js for Luau Roblox games"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scaffold a new RoGrid project with VS Code & Luau-LSP configuration
    Init {
        /// Target project directory (defaults to current directory)
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Project name
        #[arg(long)]
        name: Option<String>,
        /// Sync backend (`rojo`, `argon`, or `studio`)
        #[arg(long, value_enum)]
        sync: Option<SyncBackendKind>,
        /// Package manager (`none`, `pesde`, or `wally`)
        #[arg(long, value_enum)]
        pm: Option<PackageManagerKind>,
        /// Accept defaults/flags non-interactively without prompting
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Watch `src/` for changes, rebuild live, push Studio error overlays, and run sync backend
    Dev {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Run the watcher without spawning Rojo/Argon sync
        #[arg(long)]
        no_sync: bool,
        /// Run a single build cycle (including Studio error overlay on failure) and exit
        #[arg(long)]
        once: bool,
        /// Debounce window in milliseconds for filesystem events (env: ROGRID_DEBOUNCE_MS, default: 150)
        #[arg(long)]
        debounce_ms: Option<u64>,
        /// Port for Rojo/Argon live sync server (env: ROGRID_SYNC_PORT)
        #[arg(long)]
        sync_port: Option<u16>,
        /// Localhost port for the Roblox Studio companion plugin server (env: ROGRID_COMPANION_PORT, default: 34873)
        #[arg(long)]
        plugin_port: Option<u16>,
        /// Disable the localhost Roblox Studio companion plugin server
        #[arg(long)]
        no_plugin: bool,
    },
    /// Manage the optional Roblox Studio live companion plugin (`RoGrid.rbxm`)
    Plugin {
        #[command(subcommand)]
        action: PluginCommand,
    },
    /// Validate types, boundaries, and emit `.rogrid/` stubs, validators, and sourcemap
    Check {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Compile and build a Roblox `.rbxl` place file via the configured sync backend
    Build {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Optional output `.rbxl` path (overrides `project.out` in `rogrid.toml`)
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Inspect live network traffic, replicated state, endpoints, and logs from a running `rogrid dev` session
    Inspect {
        #[command(subcommand)]
        action: InspectCommand,
    },
    /// Materialize a standalone Rojo project (`ejected/` + `default.project.json`) with zero RoGrid dependency
    Eject {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Overwrite existing `ejected/` directory or `default.project.json`
        #[arg(short = 'f', long)]
        force: bool,
        /// Override wire encoding for the ejected project (`standard` emits readable validators)
        #[arg(long, value_enum)]
        wire: Option<rogrid::config::WireEncoding>,
    },
}

#[derive(Subcommand)]
enum PluginCommand {
    /// Install `RoGrid.rbxm` into Roblox Studio's Plugins folder
    Install {
        /// Custom Plugins directory (required on Linux or non-standard setups)
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Remove `RoGrid.rbxm` from Roblox Studio's Plugins folder
    Uninstall {
        /// Custom Plugins directory
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Check whether `RoGrid.rbxm` is installed and up to date
    Status {
        /// Custom Plugins directory
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Export `RoGrid.rbxm` to a given file path
    Export {
        /// Output `.rbxm` path (e.g. `dist/RoGrid.rbxm`)
        out: PathBuf,
    },
}

#[derive(Subcommand)]
enum InspectCommand {
    /// Print recent network events (C->S and S->C) from the active or ended Studio session
    Events {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Filter by endpoint name (substring match, e.g. `Shop.buyItem`)
        #[arg(long)]
        endpoint: Option<String>,
        /// Filter by player name
        #[arg(long)]
        player: Option<String>,
        /// Filter by outcome (`ok`, `rejected`, `invalid`, `error`, `errors`)
        #[arg(long)]
        outcome: Option<String>,
        /// Filter by endpoint kind (`event`, `unreliable`, `request`)
        #[arg(long)]
        kind: Option<String>,
        /// Return only events with sequence number greater than `since`
        #[arg(long, default_value_t = 0)]
        since: u64,
        /// Maximum number of events to return
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Target a specific session ID (defaults to latest session)
        #[arg(long)]
        session: Option<String>,
        /// Read from the protected failure ring only
        #[arg(long)]
        failures: bool,
        /// Emit raw JSON output
        #[arg(long)]
        json: bool,
        /// Emit one JSON event object per line (NDJSON)
        #[arg(long)]
        ndjson: bool,
    },
    /// Print live replicated `RoGrid.state` and `RoGrid.playerState` snapshots and recent mutations
    State {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Filter to a specific state store (e.g. `Profile` or `Match`)
        #[arg(long)]
        store: Option<String>,
        /// Filter per-player state and mutations to a specific player
        #[arg(long)]
        player: Option<String>,
        /// Target a specific session ID
        #[arg(long)]
        session: Option<String>,
        /// Emit raw JSON output
        #[arg(long)]
        json: bool,
    },
    /// Print IR-joined endpoint audit statistics (including declared-but-never-called endpoints)
    Endpoints {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Show only declared endpoints with 0 calls in the session
        #[arg(long)]
        unused: bool,
        /// Target a specific session ID
        #[arg(long)]
        session: Option<String>,
        /// Emit raw JSON output
        #[arg(long)]
        json: bool,
    },
    /// Print a concise numeric and build-sync summary of the session
    Summary {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Target a specific session ID
        #[arg(long)]
        session: Option<String>,
        /// Emit raw JSON output
        #[arg(long)]
        json: bool,
    },
    /// Print recent Studio Output logs captured during the session
    Logs {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Filter by log level (`error`, `warning`, `info`, `output`)
        #[arg(long)]
        level: Option<String>,
        /// Maximum number of log entries to return
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Target a specific session ID
        #[arg(long)]
        session: Option<String>,
        /// Emit raw JSON output
        #[arg(long)]
        json: bool,
    },
    /// Print the tokenized browser URL for the running Inspector UI
    Url {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Command::Init {
            dir,
            name,
            sync,
            pm,
            yes,
        } => {
            let options = InitOptions {
                target_dir: dir.clone(),
                name,
                sync,
                pm,
                yes,
            };
            match init_project(options) {
                Ok(res) => {
                    println!(
                        "Initialized RoGrid project `{}` in {}",
                        res.project_name,
                        res.project_root.display()
                    );
                    println!(
                        "  sync: {} | package_manager: {}",
                        res.sync.as_str(),
                        res.pm.as_str()
                    );
                    println!(
                        "  generated: .luaurc, .vscode/settings.json, .rogrid/stubs/, .rogrid/sourcemap.json"
                    );
                    print!("\n{}", format_endpoint_summary(&res.check.ir));
                    println!("\nNext steps:");
                    if dir != *"." {
                        println!("  cd {}", dir.display());
                    }
                    println!("  rogrid dev");
                    println!("  rogrid build");
                    if should_show_plugin_install_tip() {
                        println!("\n{PLUGIN_INSTALL_TIP}");
                    }
                    ExitCode::SUCCESS
                }
                Err(diags) => {
                    eprint!("{}", render_diagnostics(&diags));
                    ExitCode::FAILURE
                }
            }
        }

        Command::Dev {
            path,
            no_sync,
            once,
            debounce_ms,
            sync_port,
            plugin_port,
            no_plugin,
        } => {
            let root = rogrid::fs_util::canonicalize_clean(&path);
            let resolved_debounce_ms = match resolve_env_u64(debounce_ms, "ROGRID_DEBOUNCE_MS", 150)
            {
                Ok(v) => v,
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::FAILURE;
                }
            };
            let resolved_sync_port = match resolve_optional_env_u16(sync_port, "ROGRID_SYNC_PORT") {
                Ok(v) => v,
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::FAILURE;
                }
            };
            let resolved_plugin_port =
                match resolve_env_u16(plugin_port, "ROGRID_COMPANION_PORT", DEFAULT_COMPANION_PORT)
                {
                    Ok(v) => v,
                    Err(msg) => {
                        eprintln!("error: {msg}");
                        return ExitCode::FAILURE;
                    }
                };
            let options = DevOptions {
                no_sync,
                once,
                debounce_ms: resolved_debounce_ms,
                sync_port: resolved_sync_port,
                plugin_port: resolved_plugin_port,
                no_plugin,
            };
            match run_dev(&root, options) {
                Ok(true) => ExitCode::SUCCESS,
                Ok(false) => ExitCode::FAILURE,
                Err(e) => {
                    eprintln!("error: `rogrid dev` failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }

        Command::Plugin { action } => match action {
            PluginCommand::Install { path } => match install_plugin(path.as_deref()) {
                Ok(dest) => {
                    println!(
                        "Installed RoGrid Studio Companion Plugin (v{}) -> {}",
                        env!("CARGO_PKG_VERSION"),
                        dest.display()
                    );
                    println!(
                        "Tip: enable File > Studio Settings > Studio > 'Reload plugins on file changed' to hot-reload without restarting Studio."
                    );
                    ExitCode::SUCCESS
                }
                Err(diag) => {
                    eprint!("{}", diag.render());
                    ExitCode::FAILURE
                }
            },
            PluginCommand::Uninstall { path } => match uninstall_plugin(path.as_deref()) {
                Ok(UninstallOutcome::Removed(dest)) => {
                    println!(
                        "Removed RoGrid Studio Companion Plugin from {}",
                        dest.display()
                    );
                    ExitCode::SUCCESS
                }
                Ok(UninstallOutcome::NotInstalled(dest)) => {
                    println!(
                        "RoGrid Studio Companion Plugin is not installed at {}",
                        dest.display()
                    );
                    ExitCode::SUCCESS
                }
                Err(diag) => {
                    eprint!("{}", diag.render());
                    ExitCode::FAILURE
                }
            },
            PluginCommand::Status { path } => match plugin_status(path.as_deref()) {
                Ok(PluginStatus::UpToDate { path, version }) => {
                    println!(
                        "RoGrid Studio Companion Plugin: installed and up to date (v{version})"
                    );
                    println!("  path: {}", path.display());
                    ExitCode::SUCCESS
                }
                Ok(PluginStatus::Outdated { path, version }) => {
                    println!(
                        "RoGrid Studio Companion Plugin: outdated (CLI is v{version}) — run `rogrid plugin install` to update"
                    );
                    println!("  path: {}", path.display());
                    ExitCode::SUCCESS
                }
                Ok(PluginStatus::NotInstalled { path }) => {
                    println!("RoGrid Studio Companion Plugin: not installed");
                    println!("  expected path: {}", path.display());
                    println!("  run `rogrid plugin install` to install");
                    ExitCode::SUCCESS
                }
                Ok(PluginStatus::Invalid { path, reason }) => {
                    eprintln!("RoGrid Studio Companion Plugin: invalid ({reason})");
                    eprintln!("  path: {}", path.display());
                    eprintln!("  run `rogrid plugin install` to reinstall");
                    ExitCode::FAILURE
                }
                Err(diag) => {
                    eprint!("{}", diag.render());
                    ExitCode::FAILURE
                }
            },
            PluginCommand::Export { out } => match export_plugin(&out) {
                Ok(dest) => {
                    println!(
                        "Exported RoGrid Studio Companion Plugin (v{}) -> {}",
                        env!("CARGO_PKG_VERSION"),
                        dest.display()
                    );
                    ExitCode::SUCCESS
                }
                Err(diag) => {
                    eprint!("{}", diag.render());
                    ExitCode::FAILURE
                }
            },
        },

        Command::Check { path } => {
            let root = rogrid::fs_util::canonicalize_clean(&path);
            match rogrid::check_project(&root) {
                Ok(res) => {
                    println!(
                        "RoGrid check passed for `{}` ({} modules).",
                        res.ir.project_name,
                        res.ir.modules.len()
                    );
                    for notice in &res.package_report.notices {
                        println!("  {notice}");
                    }
                    for warn in &res.package_report.warnings {
                        eprintln!("  {warn}");
                    }
                    for warn in &res.ir.world.warnings {
                        eprintln!("  warning: {warn}");
                    }
                    print!("\n{}", format_endpoint_summary(&res.ir));
                    ExitCode::SUCCESS
                }
                Err(diags) => {
                    eprint!("{}", render_diagnostics(&diags));
                    eprintln!("\nRoGrid check failed with {} error(s).", diags.len());
                    ExitCode::FAILURE
                }
            }
        }

        Command::Build { path, output } => {
            let root = rogrid::fs_util::canonicalize_clean(&path);
            match rogrid::build_project(&root, output) {
                Ok(res) => {
                    println!(
                        "RoGrid built `{}` -> {}",
                        res.check.ir.project_name,
                        res.output_path.display()
                    );
                    for notice in &res.notices {
                        eprintln!("  {notice}");
                    }
                    for notice in &res.check.package_report.notices {
                        println!("  {notice}");
                    }
                    for warn in &res.check.package_report.warnings {
                        eprintln!("  {warn}");
                    }
                    print!("\n{}", format_endpoint_summary(&res.check.ir));
                    ExitCode::SUCCESS
                }
                Err(diags) => {
                    eprint!("{}", render_diagnostics(&diags));
                    eprintln!("\nRoGrid build failed with {} error(s).", diags.len());
                    ExitCode::FAILURE
                }
            }
        }

        Command::Inspect { action } => match action {
            InspectCommand::Events {
                path,
                endpoint,
                player,
                outcome,
                kind,
                since,
                limit,
                session,
                failures,
                json,
                ndjson,
            } => run_inspect_query(
                &path,
                "/v1/inspect/events",
                &[
                    ("since", (since > 0).then(|| since.to_string())),
                    ("limit", Some(limit.to_string())),
                    ("endpoint", endpoint),
                    ("player", player),
                    ("outcome", outcome),
                    ("kind", kind),
                    ("session", session),
                    ("failures", failures.then(|| "1".to_string())),
                ],
                json,
                ndjson.then_some("events"),
                format_events_table,
            ),
            InspectCommand::State {
                path,
                store,
                player,
                session,
                json,
            } => run_inspect_query(
                &path,
                "/v1/inspect/state",
                &[("store", store), ("player", player), ("session", session)],
                json,
                None,
                format_state_human,
            ),
            InspectCommand::Endpoints {
                path,
                unused,
                session,
                json,
            } => run_inspect_query(
                &path,
                "/v1/inspect/endpoints",
                &[
                    ("unused", unused.then(|| "1".to_string())),
                    ("session", session),
                ],
                json,
                None,
                format_endpoints_human,
            ),
            InspectCommand::Summary {
                path,
                session,
                json,
            } => run_inspect_query(
                &path,
                "/v1/inspect/summary",
                &[("session", session)],
                json,
                None,
                format_summary_human,
            ),
            InspectCommand::Logs {
                path,
                level,
                limit,
                session,
                json,
            } => run_inspect_query(
                &path,
                "/v1/inspect/logs",
                &[
                    ("level", level),
                    ("limit", Some(limit.to_string())),
                    ("session", session),
                ],
                json,
                None,
                format_logs_human,
            ),
            InspectCommand::Url { path } => {
                let root = rogrid::fs_util::canonicalize_clean(&path);
                match InspectClient::connect(&root) {
                    Ok(client) => {
                        println!("{}", client.inspector_url());
                        ExitCode::SUCCESS
                    }
                    Err(d) => {
                        eprint!("{}", d.render());
                        ExitCode::FAILURE
                    }
                }
            }
        },

        Command::Eject { path, force, wire } => {
            let root = rogrid::fs_util::canonicalize_clean(&path);
            match eject_project(&root, EjectOptions { force, wire }) {
                Ok(res) => {
                    println!(
                        "Ejected standalone Rojo project `{}` ({} files):",
                        res.project_name, res.files_copied
                    );
                    println!("  output directory : {}", res.ejected_dir.display());
                    println!("  Rojo project file: {}", res.project_json.display());
                    if res.has_buffer_endpoints {
                        println!(
                            "  note: ejected with binary buffer codecs on packed endpoints; re-run with `--wire standard` for hand-editable validators"
                        );
                    }
                    println!(
                        "\nYou can now build or serve directly with Rojo (zero RoGrid dependency):"
                    );
                    println!("  rojo serve default.project.json");
                    println!(
                        "  rojo build default.project.json -o {}.rbxl",
                        res.project_name
                    );
                    ExitCode::SUCCESS
                }
                Err(diags) => {
                    eprint!("{}", render_diagnostics(&diags));
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn resolve_env_u64(cli: Option<u64>, var: &str, default: u64) -> Result<u64, String> {
    if let Some(v) = cli {
        return Ok(v);
    }
    match std::env::var(var) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid `{var}` value `{raw}` (expected positive integer)")),
        _ => Ok(default),
    }
}

fn resolve_env_u16(cli: Option<u16>, var: &str, default: u16) -> Result<u16, String> {
    if let Some(v) = cli {
        return Ok(v);
    }
    match std::env::var(var) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u16>()
            .map_err(|_| format!("invalid `{var}` value `{raw}` (expected port 1..=65535)")),
        _ => Ok(default),
    }
}

fn resolve_optional_env_u16(cli: Option<u16>, var: &str) -> Result<Option<u16>, String> {
    if let Some(v) = cli {
        return Ok(Some(v));
    }
    match std::env::var(var) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u16>()
            .map(Some)
            .map_err(|_| format!("invalid `{var}` value `{raw}` (expected port 1..=65535)")),
        _ => Ok(None),
    }
}

fn run_inspect_query(
    path: &std::path::Path,
    route: &str,
    params: &[(&str, Option<String>)],
    json: bool,
    ndjson_key: Option<&str>,
    format_fn: fn(&serde_json::Value) -> String,
) -> ExitCode {
    let root = rogrid::fs_util::canonicalize_clean(path);
    let client = match InspectClient::connect(&root) {
        Ok(c) => c,
        Err(d) => {
            eprint!("{}", d.render());
            return ExitCode::FAILURE;
        }
    };
    let qs = build_query_string(params);
    match client.get_json(&format!("{route}{qs}")) {
        Ok(data) => {
            if let Some(key) = ndjson_key {
                if let Some(arr) = data.get(key).and_then(|v| v.as_array()) {
                    for item in arr {
                        println!("{item}");
                    }
                }
            } else if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
                );
            } else {
                print!("{}", format_fn(&data));
            }
            ExitCode::SUCCESS
        }
        Err(d) => {
            eprint!("{}", d.render());
            ExitCode::FAILURE
        }
    }
}
