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
        /// Debounce window in milliseconds for filesystem events
        #[arg(long, default_value_t = 150)]
        debounce_ms: u64,
        /// Localhost port for the Roblox Studio companion plugin server
        #[arg(long, default_value_t = DEFAULT_COMPANION_PORT)]
        plugin_port: u16,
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
            plugin_port,
            no_plugin,
        } => {
            let root = rogrid::fs_util::canonicalize_clean(&path);
            let options = DevOptions {
                no_sync,
                once,
                debounce_ms,
                plugin_port,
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
            } => {
                let root = rogrid::fs_util::canonicalize_clean(&path);
                let client = match InspectClient::connect(&root) {
                    Ok(c) => c,
                    Err(d) => {
                        eprint!("{}", d.render());
                        return ExitCode::FAILURE;
                    }
                };
                let qs = build_query_string(&[
                    ("since", (since > 0).then(|| since.to_string())),
                    ("limit", Some(limit.to_string())),
                    ("endpoint", endpoint),
                    ("player", player),
                    ("outcome", outcome),
                    ("kind", kind),
                    ("session", session),
                    ("failures", failures.then(|| "1".to_string())),
                ]);
                match client.get_json(&format!("/v1/inspect/events{qs}")) {
                    Ok(data) => {
                        if ndjson {
                            if let Some(arr) = data.get("events").and_then(|v| v.as_array()) {
                                for item in arr {
                                    println!("{item}");
                                }
                            }
                        } else if json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&data)
                                    .unwrap_or_else(|_| data.to_string())
                            );
                        } else {
                            print!("{}", format_events_table(&data));
                        }
                        ExitCode::SUCCESS
                    }
                    Err(d) => {
                        eprint!("{}", d.render());
                        ExitCode::FAILURE
                    }
                }
            }
            InspectCommand::State {
                path,
                store,
                player,
                session,
                json,
            } => {
                let root = rogrid::fs_util::canonicalize_clean(&path);
                let client = match InspectClient::connect(&root) {
                    Ok(c) => c,
                    Err(d) => {
                        eprint!("{}", d.render());
                        return ExitCode::FAILURE;
                    }
                };
                let qs = build_query_string(&[
                    ("store", store),
                    ("player", player),
                    ("session", session),
                ]);
                match client.get_json(&format!("/v1/inspect/state{qs}")) {
                    Ok(data) => {
                        if json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&data)
                                    .unwrap_or_else(|_| data.to_string())
                            );
                        } else {
                            print!("{}", format_state_human(&data));
                        }
                        ExitCode::SUCCESS
                    }
                    Err(d) => {
                        eprint!("{}", d.render());
                        ExitCode::FAILURE
                    }
                }
            }
            InspectCommand::Endpoints {
                path,
                unused,
                session,
                json,
            } => {
                let root = rogrid::fs_util::canonicalize_clean(&path);
                let client = match InspectClient::connect(&root) {
                    Ok(c) => c,
                    Err(d) => {
                        eprint!("{}", d.render());
                        return ExitCode::FAILURE;
                    }
                };
                let qs = build_query_string(&[
                    ("unused", unused.then(|| "1".to_string())),
                    ("session", session),
                ]);
                match client.get_json(&format!("/v1/inspect/endpoints{qs}")) {
                    Ok(data) => {
                        if json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&data)
                                    .unwrap_or_else(|_| data.to_string())
                            );
                        } else {
                            print!("{}", format_endpoints_human(&data));
                        }
                        ExitCode::SUCCESS
                    }
                    Err(d) => {
                        eprint!("{}", d.render());
                        ExitCode::FAILURE
                    }
                }
            }
            InspectCommand::Summary {
                path,
                session,
                json,
            } => {
                let root = rogrid::fs_util::canonicalize_clean(&path);
                let client = match InspectClient::connect(&root) {
                    Ok(c) => c,
                    Err(d) => {
                        eprint!("{}", d.render());
                        return ExitCode::FAILURE;
                    }
                };
                let qs = build_query_string(&[("session", session)]);
                match client.get_json(&format!("/v1/inspect/summary{qs}")) {
                    Ok(data) => {
                        if json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&data)
                                    .unwrap_or_else(|_| data.to_string())
                            );
                        } else {
                            print!("{}", format_summary_human(&data));
                        }
                        ExitCode::SUCCESS
                    }
                    Err(d) => {
                        eprint!("{}", d.render());
                        ExitCode::FAILURE
                    }
                }
            }
            InspectCommand::Logs {
                path,
                level,
                limit,
                session,
                json,
            } => {
                let root = rogrid::fs_util::canonicalize_clean(&path);
                let client = match InspectClient::connect(&root) {
                    Ok(c) => c,
                    Err(d) => {
                        eprint!("{}", d.render());
                        return ExitCode::FAILURE;
                    }
                };
                let qs = build_query_string(&[
                    ("level", level),
                    ("limit", Some(limit.to_string())),
                    ("session", session),
                ]);
                match client.get_json(&format!("/v1/inspect/logs{qs}")) {
                    Ok(data) => {
                        if json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&data)
                                    .unwrap_or_else(|_| data.to_string())
                            );
                        } else {
                            print!("{}", format_logs_human(&data));
                        }
                        ExitCode::SUCCESS
                    }
                    Err(d) => {
                        eprint!("{}", d.render());
                        ExitCode::FAILURE
                    }
                }
            }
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

        Command::Eject { path, force } => {
            let root = rogrid::fs_util::canonicalize_clean(&path);
            match eject_project(&root, EjectOptions { force }) {
                Ok(res) => {
                    println!(
                        "Ejected standalone Rojo project `{}` ({} files):",
                        res.project_name, res.files_copied
                    );
                    println!("  output directory : {}", res.ejected_dir.display());
                    println!("  Rojo project file: {}", res.project_json.display());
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
