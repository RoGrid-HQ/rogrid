use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use rogrid::config::{PackageManagerKind, SyncBackendKind};
use rogrid::dev::{DevOptions, run_dev};
use rogrid::diagnostics::render_diagnostics;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::init::{InitOptions, init_project};
use rogrid::summary::format_endpoint_summary;

#[derive(Parser)]
#[command(
    name = "rogrid",
    version,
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
        } => {
            let root = rogrid::fs_util::canonicalize_clean(&path);
            let options = DevOptions {
                no_sync,
                once,
                debounce_ms,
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
