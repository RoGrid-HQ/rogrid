use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use notify_debouncer_mini::notify::RecursiveMode;
use notify_debouncer_mini::{DebouncedEventBatch, new_debouncer};
use serde::Deserialize;

pub struct DevArgs {
    pub project: Option<PathBuf>,
    pub no_sync: bool,
    pub no_plugin: bool,
    pub plugin_port: u16,
}

#[derive(Default, Deserialize)]
struct PartialConfig {
    #[serde(default)]
    sync: PartialSyncConfig,
}

#[derive(Default, Deserialize)]
struct PartialSyncConfig {
    backend: Option<String>,
}

fn exe_suffix() -> &'static str {
    if cfg!(windows) { ".exe" } else { "" }
}

fn check_stale_path_rogrid() {
    let expected = env!("CARGO_PKG_VERSION");
    let Ok(output) = Command::new("rogrid")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let found = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !found.is_empty() && !found.contains(expected) {
        println!(
            "[dev] note: `rogrid` on PATH is `{found}` — this session runs local workspace source (v{expected}-dev)."
        );
    }
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str()
            && let Some(stripped) = s.strip_prefix(r"\\?\")
        {
            return PathBuf::from(stripped);
        }
    }
    path
}

fn resolve_project_root(workspace_root: &Path, project: Option<PathBuf>) -> Result<PathBuf> {
    let raw = match project {
        Some(p) if p.is_absolute() => p,
        Some(p) => {
            let cwd =
                std::env::current_dir().context("failed to read current working directory")?;
            let from_cwd = cwd.join(&p);
            if from_cwd.exists() {
                from_cwd
            } else {
                workspace_root.join(&p)
            }
        }
        None => workspace_root.join("examples").join("basic"),
    };

    if !raw.exists() {
        bail!(
            "project directory `{}` does not exist (pass a path to any RoGrid game, e.g. `cargo dev C:/path/to/my-game`)",
            raw.display()
        );
    }
    if !raw.join("rogrid.toml").exists() {
        bail!(
            "`{}` does not contain a `rogrid.toml` — pass a RoGrid project folder (or run `cargo rg init <dir>` first)",
            raw.display()
        );
    }
    Ok(strip_verbatim_prefix(fs::canonicalize(&raw).unwrap_or(raw)))
}

fn uses_rojo_backend(project_root: &Path) -> bool {
    let Ok(text) = fs::read_to_string(project_root.join("rogrid.toml")) else {
        return true;
    };
    let Ok(cfg) = toml::from_str::<PartialConfig>(&text) else {
        return true;
    };
    match cfg.sync.backend.as_deref() {
        None | Some("rojo") => true,
        Some(_) => false,
    }
}

fn build_rogrid(workspace_root: &Path) -> Result<bool> {
    let status = Command::new("cargo")
        .args(["build", "-p", "rogrid"])
        .current_dir(workspace_root)
        .stdin(Stdio::null())
        .status()
        .context("failed to run `cargo build -p rogrid`")?;
    Ok(status.success())
}

/// Copies `target/debug/rogrid[.exe]` into an alternating slot under `target/dev/`
/// so running the dev server never locks `target/debug/rogrid.exe` on Windows
/// (letting `cargo test` and background rebuilds succeed while `cargo dev` runs).
fn stage_runnable_copy(workspace_root: &Path, slot: usize) -> Result<PathBuf> {
    let suffix = exe_suffix();
    let built = workspace_root
        .join("target")
        .join("debug")
        .join(format!("rogrid{suffix}"));
    let dev_dir = workspace_root.join("target").join("dev");
    fs::create_dir_all(&dev_dir)?;
    let name = if slot.is_multiple_of(2) {
        format!("rogrid-run-a{suffix}")
    } else {
        format!("rogrid-run-b{suffix}")
    };
    let dest = dev_dir.join(name);
    fs::copy(&built, &dest).with_context(|| {
        format!(
            "failed to copy `{}` to `{}`",
            built.display(),
            dest.display()
        )
    })?;
    Ok(dest)
}

fn stop_child(child: &mut Option<Child>) {
    if let Some(mut c) = child.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn spawn_rogrid_dev(
    exe: &Path,
    project_root: &Path,
    no_sync: bool,
    no_plugin: bool,
    plugin_port: u16,
) -> Result<Child> {
    let mut cmd = Command::new(exe);
    cmd.arg("dev").arg(project_root);
    if no_sync {
        cmd.arg("--no-sync");
    }
    if no_plugin {
        cmd.arg("--no-plugin");
    }
    cmd.arg("--plugin-port").arg(plugin_port.to_string());
    cmd.env("ROGRID_DEV_ASSETS", "1");
    cmd.stdin(Stdio::null());
    cmd.spawn()
        .with_context(|| format!("failed to start `{}`", exe.display()))
}

fn spawn_rojo_serve(project_root: &Path) -> Option<Child> {
    let project_json = project_root.join(".rogrid").join("default.project.json");
    match Command::new("rojo")
        .arg("serve")
        .arg(&project_json)
        .stdin(Stdio::null())
        .spawn()
    {
        Ok(child) => Some(child),
        Err(err) => {
            eprintln!(
                "[dev] warning: could not start `rojo serve` ({err}) — continuing without Rojo"
            );
            None
        }
    }
}

fn should_rebuild_rust(crate_dir: &Path, changed: &Path) -> bool {
    let rel = match changed.strip_prefix(crate_dir) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if rel == Path::new("Cargo.toml") {
        return true;
    }
    rel.starts_with("src") && rel.extension().and_then(|e| e.to_str()) == Some("rs")
}

pub fn run_dev(workspace_root: &Path, args: DevArgs) -> Result<()> {
    check_stale_path_rogrid();
    let project_root = resolve_project_root(workspace_root, args.project)?;

    println!("[dev] Building local RoGrid CLI...");
    if !build_rogrid(workspace_root)? {
        bail!("initial `cargo build -p rogrid` failed");
    }

    let mut slot = 0usize;
    let mut active_exe = stage_runnable_copy(workspace_root, slot)?;

    // When the project uses Rojo, own `rojo serve` outside the Rust restart cycle so Studio's
    // Rojo connection stays alive while RoGrid rebuilds its Rust binary.
    let manage_rojo = !args.no_sync && uses_rojo_backend(&project_root);
    let mut rojo_child: Option<Child> = None;

    if manage_rojo {
        let _ = Command::new(&active_exe)
            .arg("check")
            .arg(&project_root)
            .env("ROGRID_DEV_ASSETS", "1")
            .stdin(Stdio::null())
            .status();
        rojo_child = spawn_rojo_serve(&project_root);
    }

    println!();
    println!(
        "RoGrid dev · v{}-dev (local source · live Luau runtime & plugin)",
        env!("CARGO_PKG_VERSION")
    );
    println!("  project    {}", project_root.display());
    if manage_rojo && rojo_child.is_some() {
        println!("  rojo       managed by `cargo dev` (stays connected across Rust rebuilds)");
    }
    println!("  watching   crates/rogrid/src (Rust), crates/rogrid/luau (runtime & plugin)");
    println!("  tip        enable Studio Settings > Studio > 'Reload plugins on file changed'");
    println!();

    let child_no_sync = args.no_sync || manage_rojo;
    let mut rogrid_child = Some(spawn_rogrid_dev(
        &active_exe,
        &project_root,
        child_no_sync,
        args.no_plugin,
        args.plugin_port,
    )?);

    let running = Arc::new(AtomicBool::new(true));
    let running_flag = Arc::clone(&running);
    let _ = ctrlc::set_handler(move || {
        running_flag.store(false, Ordering::SeqCst);
    });

    let crate_dir = fs::canonicalize(workspace_root.join("crates").join("rogrid"))
        .unwrap_or_else(|_| workspace_root.join("crates").join("rogrid"));
    let (tx, rx) = mpsc::channel();
    let mut debouncer = new_debouncer(Duration::from_millis(250), tx)
        .context("failed to initialize Rust source watcher")?;
    debouncer
        .watcher()
        .watch(&crate_dir.join("src"), RecursiveMode::Recursive)?;
    debouncer
        .watcher()
        .watch(&crate_dir.join("Cargo.toml"), RecursiveMode::NonRecursive)?;

    while running.load(Ordering::SeqCst) {
        if let Some(ref mut child) = rogrid_child
            && let Ok(Some(status)) = child.try_wait()
        {
            eprintln!("[dev] rogrid dev exited unexpectedly ({status}).");
            rogrid_child = None;
            break;
        }

        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Ok(batch)) => {
                let rust_changed = match batch {
                    DebouncedEventBatch::Events(events) => events.iter().any(|ev| {
                        let clean = fs::canonicalize(&ev.path).unwrap_or_else(|_| ev.path.clone());
                        should_rebuild_rust(&crate_dir, &clean)
                    }),
                    DebouncedEventBatch::Rescan => true,
                    _ => false,
                };
                if !rust_changed {
                    continue;
                }

                println!("\n[dev] Rust source changed — rebuilding in background...");
                match build_rogrid(workspace_root) {
                    Ok(true) => {
                        slot += 1;
                        match stage_runnable_copy(workspace_root, slot) {
                            Ok(next_exe) => {
                                println!("[dev] Build succeeded — restarting RoGrid server...");
                                stop_child(&mut rogrid_child);
                                active_exe = next_exe;
                                match spawn_rogrid_dev(
                                    &active_exe,
                                    &project_root,
                                    child_no_sync,
                                    args.no_plugin,
                                    args.plugin_port,
                                ) {
                                    Ok(child) => rogrid_child = Some(child),
                                    Err(err) => {
                                        eprintln!("[dev] failed to restart rogrid dev: {err}");
                                    }
                                }
                            }
                            Err(err) => {
                                eprintln!("[dev] failed to stage rebuilt binary: {err}");
                            }
                        }
                    }
                    Ok(false) => {
                        eprintln!(
                            "[dev] Rust build failed — keeping previous dev server running.\n"
                        );
                    }
                    Err(err) => {
                        eprintln!("[dev] failed to invoke cargo build: {err}");
                    }
                }
            }
            Ok(Err(err)) => {
                eprintln!("[dev] watcher error: {err}");
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    println!("\n[dev] Stopping RoGrid dev session...");
    stop_child(&mut rogrid_child);
    stop_child(&mut rojo_child);
    Ok(())
}
