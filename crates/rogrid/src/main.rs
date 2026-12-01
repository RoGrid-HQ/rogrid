use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use rogrid::diagnostics::render_diagnostics;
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
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Command::Check { path } => {
            let root = rogrid::fs_util::canonicalize_clean(&path);
            match rogrid::check_project(&root) {
                Ok(res) => {
                    println!(
                        "RoGrid check passed for `{}` ({} modules).",
                        res.ir.project_name,
                        res.ir.modules.len()
                    );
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
    }
}
