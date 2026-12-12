use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::config::SyncBackendKind;
use crate::diagnostics::{Diagnostic, codes};
use crate::ir::{ProjectIR, TypeIR};

static BUILD_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Managed child process for live sync backends (`rojo serve`, `argon serve`).
/// Automatically terminates the child process cleanly when dropped or stopped.
pub struct SyncProcess {
    label: &'static str,
    child: Option<Child>,
    started_at: Option<Instant>,
}

impl SyncProcess {
    pub fn none(label: &'static str) -> Self {
        Self {
            label,
            child: None,
            started_at: None,
        }
    }

    pub fn from_child(label: &'static str, child: Child) -> Self {
        Self {
            label,
            child: Some(child),
            started_at: Some(Instant::now()),
        }
    }

    pub fn label(&self) -> &'static str {
        self.label
    }

    pub fn is_running(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        matches!(child.try_wait(), Ok(None))
    }

    /// Non-blocking poll that reaps the child if it exited, returning `(status, uptime)`.
    pub fn poll_exit(&mut self) -> Option<(ExitStatus, Duration)> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => {
                let uptime = self
                    .started_at
                    .take()
                    .map(|t| t.elapsed())
                    .unwrap_or_default();
                self.child = None;
                Some((status, uptime))
            }
            Ok(None) | Err(_) => None,
        }
    }

    pub fn stop(&mut self) {
        self.started_at = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SyncProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Sync backend abstraction (Rojo, Argon, Native Roblox Studio Script Sync).
pub trait SyncBackend {
    fn name(&self) -> &'static str;

    /// Build a `.rbxl` (or `.rbxlx`) artifact from `.rogrid/default.project.json`.
    fn build(
        &self,
        project_json: &Path,
        output_path: &Path,
        ir: &ProjectIR,
    ) -> Result<Vec<String>, Diagnostic>;

    /// Start live dev sync (`rojo serve`, `argon serve`, or no-op for Studio Script Sync).
    fn start_dev(
        &self,
        project_json: &Path,
        out_dir: &Path,
        sync_port: Option<u16>,
    ) -> Result<(SyncProcess, String), Diagnostic>;
}

/// Checks whether any endpoint in `ir` uses the modern Roblox `Content` DataType.
pub fn ir_uses_content_type(ir: &ProjectIR) -> bool {
    fn contains_content(ty: &TypeIR) -> bool {
        match ty {
            TypeIR::RobloxDataType(name) => name == "Content",
            TypeIR::Optional(inner) | TypeIR::Array(inner) => contains_content(inner),
            TypeIR::Map { key, value } => contains_content(key) || contains_content(value),
            TypeIR::Record(fields) => fields.iter().any(|f| contains_content(&f.ty)),
            TypeIR::Union(variants) => variants.iter().any(contains_content),
            _ => false,
        }
    }

    ir.modules.iter().any(|m| {
        m.endpoints.iter().any(|ep| {
            ep.params.iter().any(|p| contains_content(&p.ty))
                || ep.return_type.as_ref().is_some_and(contains_content)
        })
    })
}

/// Parses a `MAJOR.MINOR.PATCH` semver triple out of a tool's `--version` output (e.g. `Rojo 7.7.0`).
pub fn parse_semver_triple(version_output: &str) -> Option<(u32, u32, u32)> {
    for token in version_output.split_whitespace() {
        let base = token
            .trim_start_matches('v')
            .split(['-', '+'])
            .next()
            .unwrap_or("");
        let clean = base.trim_end_matches(|c: char| !c.is_ascii_digit());
        let mut parts = clean.split('.');
        if let (Some(maj), Some(min), Some(pat)) = (parts.next(), parts.next(), parts.next())
            && let (Ok(a), Ok(b), Ok(c)) = (maj.parse(), min.parse(), pat.parse())
        {
            return Some((a, b, c));
        }
    }
    None
}

// -----------------------------------------------------------------------------
// Rojo Adapter
// -----------------------------------------------------------------------------

// -----------------------------------------------------------------------------
// Shared CLI Sync Helper (Rojo & Argon)
// -----------------------------------------------------------------------------

fn atomic_replace_file(tmp_path: &Path, dest_path: &Path) -> Result<(), Diagnostic> {
    if let Err(err) = std::fs::rename(tmp_path, dest_path) {
        // On Windows, `rename` fails if destination exists; move the previous artifact aside first
        // so it can be restored if moving the new artifact in fails.
        #[cfg(windows)]
        if dest_path.exists() {
            let backup_path = dest_path.with_extension(format!(
                "{}.rogrid-bak.{}",
                dest_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("tmp"),
                std::process::id()
            ));
            let _ = std::fs::remove_file(&backup_path);
            std::fs::rename(dest_path, &backup_path).map_err(|bak_err| {
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!(
                        "failed to stage backup while replacing `{}`: {bak_err} (rename error: {err})",
                        dest_path.display()
                    ),
                )
            })?;
            if let Err(ren_err) = std::fs::rename(tmp_path, dest_path) {
                let _ = std::fs::rename(&backup_path, dest_path);
                return Err(Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!(
                        "failed to move built artifact into `{}`: {ren_err}",
                        dest_path.display()
                    ),
                ));
            }
            let _ = std::fs::remove_file(&backup_path);
            return Ok(());
        }
        return Err(Diagnostic::error(
            codes::BUILD_FAILED,
            format!(
                "failed to move built artifact into `{}`: {err}",
                dest_path.display()
            ),
        ));
    }
    Ok(())
}

fn run_cli_sync_build(
    bin: &str,
    install_help: &str,
    project_json: &Path,
    output_path: &Path,
) -> Result<(), Diagnostic> {
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| {
        Diagnostic::error(
            codes::BUILD_FAILED,
            format!(
                "failed to create output directory {}: {e}",
                parent.display()
            ),
        )
    })?;

    let ext = output_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "rbxl".to_string());
    let is_rbx_archive = ext == "rbx";
    let build_ext = if is_rbx_archive { "rbxl" } else { ext.as_str() };

    let pid = std::process::id();
    let nonce = BUILD_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    // Preserve exact `.rbxl` / `.rbxlx` extension so Rojo/Argon infer binary vs XML format.
    let tmp_build_path = parent.join(format!(".rogrid-tmp-{pid}-{nonce}.{build_ext}"));
    let _tmp_build_guard = TempFileGuard(tmp_build_path.clone());

    let output = Command::new(bin)
        .arg("build")
        .arg(project_json)
        .arg("-o")
        .arg(&tmp_build_path)
        .output()
        .map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("failed to invoke `{bin} build`: {e}"),
            )
            .with_help(install_help)
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(Diagnostic::error(
            codes::BUILD_FAILED,
            format!("`{bin} build` failed: {detail}"),
        ));
    }

    if is_rbx_archive {
        let rbxl_bytes = std::fs::read(&tmp_build_path).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("failed to read temporary `.rbxl` before packing `.rbx`: {e}"),
            )
        })?;
        let rbx_bytes = crate::rbx_archive::pack_place_to_rbx_bytes(&rbxl_bytes, "Place.rbxl")
            .map_err(|e| {
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!("failed to pack Roblox Archive `.rbx`: {e}"),
                )
            })?;
        let tmp_rbx_path = parent.join(format!(".rogrid-tmp-{pid}-{nonce}.rbx"));
        let _tmp_rbx_guard = TempFileGuard(tmp_rbx_path.clone());
        std::fs::write(&tmp_rbx_path, rbx_bytes).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!(
                    "failed to write temporary `.rbx` `{}`: {e}",
                    tmp_rbx_path.display()
                ),
            )
        })?;
        atomic_replace_file(&tmp_rbx_path, output_path)?;
    } else {
        atomic_replace_file(&tmp_build_path, output_path)?;
    }

    Ok(())
}

fn spawn_cli_sync_serve(
    bin: &'static str,
    install_help: &str,
    project_json: &Path,
    sync_port: Option<u16>,
) -> Result<(SyncProcess, String), Diagnostic> {
    let mut cmd = Command::new(bin);
    cmd.arg("serve").arg(project_json);
    if let Some(port) = sync_port {
        cmd.arg("--port").arg(port.to_string());
    }
    let child = cmd
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("failed to start `{bin} serve`: {e}"),
            )
            .with_help(install_help)
        })?;
    let port_note = match sync_port {
        Some(p) => format!(" --port {p}"),
        None => String::new(),
    };
    Ok((SyncProcess::from_child(bin, child), port_note))
}

// -----------------------------------------------------------------------------
// Rojo Adapter (Default)
// -----------------------------------------------------------------------------

pub struct RojoAdapter;

impl RojoAdapter {
    fn detect_version() -> Option<(u32, u32, u32)> {
        let out = Command::new("rojo").arg("--version").output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        parse_semver_triple(&text)
    }
}

impl SyncBackend for RojoAdapter {
    fn name(&self) -> &'static str {
        "rojo"
    }

    fn build(
        &self,
        project_json: &Path,
        output_path: &Path,
        ir: &ProjectIR,
    ) -> Result<Vec<String>, Diagnostic> {
        let mut notices = Vec::new();
        if ir_uses_content_type(ir)
            && let Some(ver) = Self::detect_version()
            && ver < (7, 7, 1)
        {
            notices.push(format!(
                "note: detected Rojo {}.{}.{}; Rojo 7.7.1+ is recommended when serializing Roblox `Content` types",
                ver.0, ver.1, ver.2
            ));
        }

        run_cli_sync_build(
            "rojo",
            "install Rojo 7.7.1+ (e.g. `rokit add rojo-rbx/rojo`) and ensure `rojo` is on PATH",
            project_json,
            output_path,
        )?;
        Ok(notices)
    }

    fn start_dev(
        &self,
        project_json: &Path,
        _out_dir: &Path,
        sync_port: Option<u16>,
    ) -> Result<(SyncProcess, String), Diagnostic> {
        let (proc_handle, port_note) = spawn_cli_sync_serve(
            "rojo",
            "install Rojo 7.7.1+ (`rokit add rojo-rbx/rojo`) or pass `--no-sync` to run the watcher without Rojo",
            project_json,
            sync_port,
        )?;
        let banner = format!(
            "Sync: Rojo (`rojo serve {}{port_note}`) — connect the Rojo plugin in Roblox Studio.",
            project_json.display()
        );
        Ok((proc_handle, banner))
    }
}

// -----------------------------------------------------------------------------
// Argon Adapter (One-Way Sync Mode)
// -----------------------------------------------------------------------------

pub struct ArgonAdapter;

impl SyncBackend for ArgonAdapter {
    fn name(&self) -> &'static str {
        "argon"
    }

    fn build(
        &self,
        project_json: &Path,
        output_path: &Path,
        _ir: &ProjectIR,
    ) -> Result<Vec<String>, Diagnostic> {
        run_cli_sync_build(
            "argon",
            "install Argon CLI (`rokit add DervexHero/Argon`) and ensure `argon` is on PATH",
            project_json,
            output_path,
        )?;
        Ok(Vec::new())
    }

    fn start_dev(
        &self,
        project_json: &Path,
        _out_dir: &Path,
        sync_port: Option<u16>,
    ) -> Result<(SyncProcess, String), Diagnostic> {
        let (proc_handle, port_note) = spawn_cli_sync_serve(
            "argon",
            "install Argon CLI (`rokit add DervexHero/Argon`) or pass `--no-sync` to run the watcher without Argon",
            project_json,
            sync_port,
        )?;
        let banner = format!(
            "Sync: Argon one-way (`argon serve {}{port_note}`) — keep Two-Way Sync OFF in the Argon Studio plugin so Studio never overwrites `.rogrid/out/`.",
            project_json.display()
        );
        Ok((proc_handle, banner))
    }
}

// -----------------------------------------------------------------------------
// Native Roblox Studio Script Sync Adapter (Zero-Plugin Mode)
// -----------------------------------------------------------------------------

pub struct StudioScriptSyncAdapter;

impl StudioScriptSyncAdapter {
    pub fn instructions(out_dir: &Path) -> String {
        let rep = out_dir.join("ReplicatedStorage").join("RoGrid");
        let rf = out_dir.join("ReplicatedFirst").join("RoGrid");
        let sss = out_dir.join("ServerScriptService").join("RoGrid");
        let sps = out_dir
            .join("StarterPlayer")
            .join("StarterPlayerScripts")
            .join("RoGrid");
        let mut msg = format!(
            "Sync: Native Roblox Studio Script Sync (zero plugins required)\n\
             In Roblox Studio Explorer, create a `RoGrid` Folder inside each service, then right-click each `RoGrid` Folder -> Script Sync -> Sync with Directory...:\n\
               - ReplicatedStorage/RoGrid      -> {}\n\
               - ServerScriptService/RoGrid    -> {}\n\
               - StarterPlayerScripts/RoGrid   -> {}",
            rep.display(),
            sss.display(),
            sps.display()
        );
        if rf.exists() {
            msg.push_str(&format!(
                "\n               - ReplicatedFirst/RoGrid        -> {}",
                rf.display()
            ));
        }
        msg
    }
}

impl SyncBackend for StudioScriptSyncAdapter {
    fn name(&self) -> &'static str {
        "studio"
    }

    fn build(
        &self,
        project_json: &Path,
        _output_path: &Path,
        _ir: &ProjectIR,
    ) -> Result<Vec<String>, Diagnostic> {
        Err(Diagnostic::error(
            codes::BUILD_FAILED,
            "native Studio Script Sync does not produce `.rbxl` files directly (your compiled scripts are ready in `.rogrid/release-out/`)",
        )
        .with_help(format!(
            "save your place from Roblox Studio, or build a `.rbxl` via `rojo build {}` / setting `sync = \"rojo\"` under `[project]`",
            project_json.display()
        )))
    }

    fn start_dev(
        &self,
        _project_json: &Path,
        out_dir: &Path,
        _sync_port: Option<u16>,
    ) -> Result<(SyncProcess, String), Diagnostic> {
        // Ensure all three target `RoGrid` container directories exist cleanly on disk.
        let _ = std::fs::create_dir_all(out_dir.join("ReplicatedStorage").join("RoGrid"));
        let _ = std::fs::create_dir_all(out_dir.join("ServerScriptService").join("RoGrid"));
        let _ = std::fs::create_dir_all(
            out_dir
                .join("StarterPlayer")
                .join("StarterPlayerScripts")
                .join("RoGrid"),
        );

        Ok((SyncProcess::none("studio"), Self::instructions(out_dir)))
    }
}

pub fn create_sync_backend(kind: SyncBackendKind) -> Box<dyn SyncBackend> {
    match kind {
        SyncBackendKind::Rojo => Box::new(RojoAdapter),
        SyncBackendKind::Argon => Box::new(ArgonAdapter),
        SyncBackendKind::Studio => Box::new(StudioScriptSyncAdapter),
    }
}
