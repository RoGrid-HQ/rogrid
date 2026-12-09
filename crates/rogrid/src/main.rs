use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

use rogrid::add_datastore::{
    AddDatastoreOptions, AddDatastoreOutcome, DatastoreLibrary, add_datastore,
};
use rogrid::companion::DEFAULT_COMPANION_PORT;
use rogrid::config::{PackageManagerKind, SyncBackendKind};
use rogrid::dev::{DevOptions, run_dev};
use rogrid::diagnostics::render_diagnostics;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::init::{InitOptions, init_project};
use rogrid::inspect::{
    InspectClient, build_patch_ops, build_query_string, extract_replayable_event,
    format_command_result_human, format_endpoints_human, format_events_table, format_logs_human,
    format_state_human, format_summary_human,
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
    about = "RoGrid - The modern strict-Luau framework for Roblox games"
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
    /// Add optional user-owned integrations (such as DataStore templates) to an existing project
    Add {
        #[command(subcommand)]
        action: AddCommand,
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
        /// Disable interactive Inspector write commands (`set-state`, `call`, `replay`) for this session
        #[arg(long)]
        read_only: bool,
    },
    /// Manage the optional Roblox Studio live companion plugin (`RoGrid.rbxm`)
    Plugin {
        #[command(subcommand)]
        action: PluginCommand,
    },
    /// Validate RoGrid endpoints, state schemas, realm boundaries, and tags; emit `.rogrid/` stubs (use `luau-lsp analyze` for general Luau type checking)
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
enum AddCommand {
    /// Generate an updatable, user-owned `DataStore.luau` wired to `RoGrid.savedState` / `RoGrid.mirrorState`
    Datastore {
        /// DataStore library (`profilestore`, `profileservice`, `lapis`, `documentservice`, `datakeep`, `lyra`, `raw`)
        #[arg(value_enum)]
        library: DatastoreLibrary,
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Server state module name (defaults to `Data` or the stamped module on `--diff`/`--update`)
        #[arg(long)]
        module: Option<String>,
        /// Exported savedState/mirrorState field name (defaults to `profile` or the stamped field on `--diff`/`--update`)
        #[arg(long)]
        state: Option<String>,
        /// Output server module name for the generated DataStore wiring (defaults to `DataStore`)
        #[arg(long, default_value = "DataStore")]
        out: String,
        /// Show a unified diff against the latest RoGrid template without modifying files
        #[arg(long, conflicts_with = "update")]
        diff: bool,
        /// Update an unmodified stamped `DataStore.luau` to the latest RoGrid template
        #[arg(long, conflicts_with = "diff")]
        update: bool,
        /// Overwrite a customized `DataStore.luau` or switch to a different library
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

#[derive(Debug, Clone, Copy, ValueEnum)]
enum InspectLogLevel {
    Error,
    #[value(alias = "warn")]
    Warning,
    Info,
    Output,
}

impl InspectLogLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
            Self::Output => "output",
        }
    }
}

#[derive(Subcommand)]
enum InspectCommand {
    /// Print recent network events (C->S and S->C) from the active or ended Studio session
    Events {
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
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
    /// Print live replicated state (`state`, `playerState`, `savedState`, `mirrorState`, `publicMap`, `privateMap`) snapshots and recent mutations
    State {
        /// Optional state store filter (e.g. `Profile.data`, `Profile`, or `Match`)
        store: Option<String>,
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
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
        #[arg(long, default_value = ".")]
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
        #[arg(long, default_value = ".")]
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
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Filter by log level
        #[arg(long, value_enum)]
        level: Option<InspectLogLevel>,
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
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Edit live replicated state (`state`, `playerState`, `publicMap`, `privateMap`) or `privateMap` viewers in Play Solo
    SetState {
        /// Target state store (e.g. `Match.state`, `Profile.data`, `Roles.secret`)
        store: String,
        /// JSON patch object (or full value with `--replace` / optional initial row with `--add`)
        value: Option<String>,
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Target player name or UserId (for `playerState`)
        #[arg(long)]
        player: Option<String>,
        /// Target map key (for `publicMap` / `privateMap`)
        #[arg(long)]
        key: Option<String>,
        /// Replace the entire value/row instead of patching individual fields
        #[arg(long)]
        replace: bool,
        /// Explicitly clear an optional field or map entry to `nil` (repeatable, dot-separated path)
        #[arg(long = "unset")]
        unset: Vec<String>,
        /// Add a new row to a `string`/`number` map
        #[arg(long)]
        add: bool,
        /// Remove a row from a `string`/`number` map
        #[arg(long)]
        remove: bool,
        /// Update `privateMap` viewers (comma-separated player names/UserIds; pass `""` to clear all viewers)
        #[arg(long)]
        viewers: Option<String>,
        /// Target a specific session ID
        #[arg(long)]
        session: Option<String>,
        /// Emit raw JSON output
        #[arg(long)]
        json: bool,
    },
    /// Invoke a client-to-server endpoint inside live Play Solo as a chosen player
    Call {
        /// Target endpoint (e.g. `Shop.buyItem`)
        endpoint: String,
        /// Target player name or UserId to impersonate
        #[arg(long)]
        player: String,
        /// JSON array of arguments (defaults to `[]`)
        #[arg(long, default_value = "[]")]
        args: String,
        /// Bypass compiled arg typing and feed raw JSON values to server validation (standard wire only)
        #[arg(long)]
        raw: bool,
        /// Target a specific session ID
        #[arg(long)]
        session: Option<String>,
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit raw JSON output
        #[arg(long)]
        json: bool,
    },
    /// Replay a captured client-to-server event by sequence number (prefills `call`, refuses truncated/aggregated events)
    Replay {
        /// Sequence number (`seq`) of the captured event
        seq: u64,
        /// Target a specific session ID (defaults to latest session)
        #[arg(long)]
        session: Option<String>,
        /// Override player name or UserId
        #[arg(long)]
        player: Option<String>,
        /// Override arguments JSON array
        #[arg(long)]
        args: Option<String>,
        /// Bypass compiled arg typing (standard wire only)
        #[arg(long)]
        raw: bool,
        /// Path to the RoGrid project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit raw JSON output
        #[arg(long)]
        json: bool,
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
            read_only,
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
                read_only,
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

        Command::Add { action } => match action {
            AddCommand::Datastore {
                library,
                path,
                module,
                state,
                out,
                diff,
                update,
                force,
            } => {
                let root = rogrid::fs_util::canonicalize_clean(&path);
                let opts = AddDatastoreOptions {
                    library,
                    module,
                    state,
                    out,
                    diff,
                    update,
                    force,
                };
                match add_datastore(&root, &opts) {
                    Ok(AddDatastoreOutcome::Created {
                        data_file,
                        datastore_file,
                        install_hint,
                        warnings,
                    }) => {
                        println!(
                            "Added {} DataStore template (v{}, targets {}):",
                            library.display_name(),
                            library.latest_version(),
                            library.tested_upstream_version()
                        );
                        if let Some(df) = data_file {
                            println!("  created {}", df.display());
                        }
                        println!("  created {}", datastore_file.display());
                        for w in warnings {
                            eprintln!("  warning: {w}");
                        }
                        if let Some(hint) = install_hint {
                            println!("  note: {hint}");
                        }
                        println!(
                            "  next: run `rogrid check` to verify types and stubs (`{}` auto-loads on server boot).",
                            datastore_file
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("DataStore.luau")
                        );
                        ExitCode::SUCCESS
                    }
                    Ok(AddDatastoreOutcome::Updated {
                        datastore_file,
                        from_version,
                        to_version,
                        switched_from,
                        warnings,
                    }) => {
                        if let Some(prev) = switched_from {
                            eprintln!(
                                "  warning: switched template from `{}` to `{}`; existing Roblox DataStore saves are NOT migrated and may be overwritten or reset on first join (for example, ProfileStore resets non-profile-shaped keys). Change `CONFIG.storeName` or migrate existing saves before publishing.",
                                prev.display_name(),
                                library.display_name()
                            );
                        }
                        for w in warnings {
                            eprintln!("  warning: {w}");
                        }
                        println!(
                            "Updated {} -> datastore/{} v{} (was v{}).",
                            datastore_file.display(),
                            library.slug(),
                            to_version,
                            from_version
                        );
                        ExitCode::SUCCESS
                    }
                    Ok(AddDatastoreOutcome::UpToDate {
                        datastore_file,
                        version,
                    }) => {
                        println!(
                            "{} is already up to date (datastore/{} v{}).",
                            datastore_file.display(),
                            library.slug(),
                            version
                        );
                        ExitCode::SUCCESS
                    }
                    Ok(AddDatastoreOutcome::Diff {
                        datastore_file,
                        from_version,
                        to_version,
                        unified_diff,
                        locally_modified,
                    }) => {
                        if unified_diff.is_empty() {
                            println!(
                                "{} matches datastore/{} v{} with no differences.",
                                datastore_file.display(),
                                library.slug(),
                                to_version
                            );
                        } else {
                            if locally_modified {
                                println!(
                                    "note: {} has local edits (template v{} -> v{}):",
                                    datastore_file.display(),
                                    from_version,
                                    to_version
                                );
                            }
                            print!("{unified_diff}");
                        }
                        ExitCode::SUCCESS
                    }
                    Err(diag) => {
                        eprint!("{}", diag.render());
                        ExitCode::FAILURE
                    }
                }
            }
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
                    for notice in &res.template_notices {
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
                store,
                path,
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
                    ("level", level.map(|lv| lv.as_str().to_string())),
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
            InspectCommand::SetState {
                store,
                value,
                path,
                player,
                key,
                replace,
                unset,
                add,
                remove,
                viewers,
                session,
                json,
            } => run_inspect_set_state(
                &path,
                &store,
                value.as_deref(),
                player.as_deref(),
                key.as_deref(),
                replace,
                &unset,
                add,
                remove,
                viewers.as_deref(),
                session.as_deref(),
                json,
            ),
            InspectCommand::Call {
                endpoint,
                player,
                args,
                raw,
                session,
                path,
                json,
            } => run_inspect_call(
                &path,
                &endpoint,
                &player,
                &args,
                raw,
                session.as_deref(),
                json,
            ),
            InspectCommand::Replay {
                seq,
                session,
                player,
                args,
                raw,
                path,
                json,
            } => run_inspect_replay(
                &path,
                seq,
                session.as_deref(),
                player.as_deref(),
                args.as_deref(),
                raw,
                json,
            ),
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

fn print_command_outcome(resp: &serde_json::Value, json: bool) -> ExitCode {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(resp).unwrap_or_else(|_| resp.to_string())
        );
    } else {
        print!("{}", format_command_result_human(resp));
    }
    let completed = resp.get("status").and_then(|v| v.as_str()) == Some("completed");
    if !completed {
        return ExitCode::FAILURE;
    }
    if let Some(ep_outcome) = resp
        .get("result")
        .and_then(|r| r.get("outcome"))
        .and_then(|v| v.as_str())
        && ep_outcome != "ok"
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[allow(clippy::too_many_arguments)]
fn run_inspect_set_state(
    path: &std::path::Path,
    store: &str,
    value_raw: Option<&str>,
    player: Option<&str>,
    key: Option<&str>,
    replace: bool,
    unset: &[String],
    add: bool,
    remove: bool,
    viewers: Option<&str>,
    session: Option<&str>,
    json: bool,
) -> ExitCode {
    let root = rogrid::fs_util::canonicalize_clean(path);
    let client = match InspectClient::connect(&root) {
        Ok(c) => c,
        Err(d) => {
            eprint!("{}", d.render());
            return ExitCode::FAILURE;
        }
    };

    let parsed_value: Option<serde_json::Value> = match value_raw {
        Some(raw) => match serde_json::from_str(raw) {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!("error: invalid JSON value: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    let mut last_resp: Option<serde_json::Value> = None;

    let has_state_write = parsed_value.is_some() || !unset.is_empty() || add || remove || replace;
    if has_state_write {
        let mut payload = serde_json::Map::new();
        payload.insert("kind".to_string(), serde_json::json!("setState"));
        payload.insert("store".to_string(), serde_json::json!(store));
        if let Some(s) = session {
            payload.insert("sessionId".to_string(), serde_json::json!(s));
        }
        if let Some(p) = player {
            payload.insert("player".to_string(), serde_json::json!(p));
        }
        if let Some(k) = key {
            payload.insert("key".to_string(), serde_json::json!(k));
        }

        if remove {
            payload.insert("action".to_string(), serde_json::json!("remove"));
        } else if add {
            payload.insert("action".to_string(), serde_json::json!("add"));
            if let Some(v) = parsed_value {
                payload.insert("value".to_string(), v);
            }
        } else if replace {
            let Some(v) = parsed_value else {
                eprintln!("error: `--replace` requires a JSON value");
                return ExitCode::FAILURE;
            };
            payload.insert("action".to_string(), serde_json::json!("replace"));
            payload.insert("value".to_string(), v);
        } else {
            let ops = match build_patch_ops(parsed_value.as_ref(), unset) {
                Ok(o) => o,
                Err(d) => {
                    eprint!("{}", d.render());
                    return ExitCode::FAILURE;
                }
            };
            payload.insert("action".to_string(), serde_json::json!("patch"));
            payload.insert("ops".to_string(), serde_json::Value::Array(ops));
        }

        match client.run_command(&serde_json::Value::Object(payload), 16_000) {
            Ok(resp) => {
                let ok = resp.get("status").and_then(|v| v.as_str()) == Some("completed");
                if !ok || viewers.is_none() {
                    return print_command_outcome(&resp, json);
                }
                last_resp = Some(resp);
            }
            Err(d) => {
                eprint!("{}", d.render());
                return ExitCode::FAILURE;
            }
        }
    }

    if let Some(raw_viewers) = viewers {
        let viewer_list: Vec<serde_json::Value> = raw_viewers
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| serde_json::json!(s))
            .collect();
        let mut payload = serde_json::Map::new();
        payload.insert("kind".to_string(), serde_json::json!("setViewers"));
        payload.insert("store".to_string(), serde_json::json!(store));
        if let Some(s) = session {
            payload.insert("sessionId".to_string(), serde_json::json!(s));
        }
        if let Some(k) = key.or(player) {
            payload.insert("key".to_string(), serde_json::json!(k));
        }
        payload.insert("viewers".to_string(), serde_json::Value::Array(viewer_list));
        match client.run_command(&serde_json::Value::Object(payload), 16_000) {
            Ok(resp) => return print_command_outcome(&resp, json),
            Err(d) => {
                eprint!("{}", d.render());
                return ExitCode::FAILURE;
            }
        }
    }

    if let Some(resp) = last_resp {
        return print_command_outcome(&resp, json);
    }

    eprintln!(
        "error: provide a JSON patch object, `--unset <field>`, `--replace`, `--add`, `--remove`, or `--viewers`"
    );
    ExitCode::FAILURE
}

fn run_inspect_call(
    path: &std::path::Path,
    endpoint: &str,
    player: &str,
    args_raw: &str,
    raw: bool,
    session: Option<&str>,
    json: bool,
) -> ExitCode {
    let root = rogrid::fs_util::canonicalize_clean(path);
    let client = match InspectClient::connect(&root) {
        Ok(c) => c,
        Err(d) => {
            eprint!("{}", d.render());
            return ExitCode::FAILURE;
        }
    };
    let parsed_args: Vec<serde_json::Value> =
        match serde_json::from_str::<serde_json::Value>(args_raw) {
            Ok(serde_json::Value::Array(arr)) => arr,
            Ok(_) => {
                eprintln!("error: `--args` must be a JSON array (e.g. '[\"Sword\", 1]')");
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("error: invalid `--args` JSON: {e}");
                return ExitCode::FAILURE;
            }
        };
    let mut payload = serde_json::json!({
        "kind": "callEndpoint",
        "endpoint": endpoint,
        "player": player,
        "args": parsed_args,
        "raw": raw,
    });
    if let Some(s) = session {
        payload["sessionId"] = serde_json::json!(s);
    }
    match client.run_command(&payload, 16_000) {
        Ok(resp) => print_command_outcome(&resp, json),
        Err(d) => {
            eprint!("{}", d.render());
            ExitCode::FAILURE
        }
    }
}

fn run_inspect_replay(
    path: &std::path::Path,
    seq: u64,
    session: Option<&str>,
    player_override: Option<&str>,
    args_override: Option<&str>,
    raw: bool,
    json: bool,
) -> ExitCode {
    let root = rogrid::fs_util::canonicalize_clean(path);
    let client = match InspectClient::connect(&root) {
        Ok(c) => c,
        Err(d) => {
            eprint!("{}", d.render());
            return ExitCode::FAILURE;
        }
    };
    let qs = build_query_string(&[
        ("seq", Some(seq.to_string())),
        ("session", session.map(String::from)),
    ]);
    let data = match client.get_json(&format!("/v1/inspect/events{qs}")) {
        Ok(v) => v,
        Err(d) => {
            eprint!("{}", d.render());
            return ExitCode::FAILURE;
        }
    };
    if data.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let msg = data
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("event not found");
        eprintln!("error: {msg}");
        return ExitCode::FAILURE;
    }
    let Some(event) = data.get("event") else {
        eprintln!("error: event #{seq} not found");
        return ExitCode::FAILURE;
    };

    let (endpoint, captured_player, captured_args) = match extract_replayable_event(event) {
        Ok(t) => t,
        Err(d) => {
            // If user explicitly provided --args, allow replaying even if captured args were truncated
            if args_override.is_some()
                && event.get("direction").and_then(|v| v.as_str()) == Some("c2s")
                && let Some(ep) = event.get("endpoint").and_then(|v| v.as_str())
            {
                let p = event.get("player").and_then(|p| {
                    p.get("userId")
                        .and_then(|v| v.as_i64())
                        .filter(|&id| id != 0)
                        .map(|id| serde_json::json!(id))
                        .or_else(|| {
                            p.get("name")
                                .and_then(|v| v.as_str())
                                .map(|n| serde_json::json!(n))
                        })
                });
                (ep.to_string(), p, Vec::new())
            } else {
                eprint!("{}", d.render());
                return ExitCode::FAILURE;
            }
        }
    };

    let target_player = if let Some(p) = player_override {
        serde_json::json!(p)
    } else if let Some(p) = captured_player {
        p
    } else {
        eprintln!("error: captured event has no player; pass `--player <name|id>`");
        return ExitCode::FAILURE;
    };

    let target_args: Vec<serde_json::Value> = if let Some(raw_args) = args_override {
        match serde_json::from_str::<serde_json::Value>(raw_args) {
            Ok(serde_json::Value::Array(arr)) => arr,
            Ok(_) => {
                eprintln!("error: `--args` must be a JSON array");
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("error: invalid `--args` JSON: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        captured_args
    };

    let mut payload = serde_json::json!({
        "kind": "callEndpoint",
        "endpoint": endpoint,
        "player": target_player,
        "args": target_args,
        "raw": raw,
    });
    if let Some(s) = session {
        payload["sessionId"] = serde_json::json!(s);
    }
    match client.run_command(&payload, 16_000) {
        Ok(resp) => print_command_outcome(&resp, json),
        Err(d) => {
            eprint!("{}", d.render());
            ExitCode::FAILURE
        }
    }
}
