use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::config::SyncBackendKind;
use crate::diagnostics::{Diagnostic, codes};
use crate::ir::{ProjectIR, TypeIR};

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

    pub fn has_child(&self) -> bool {
        self.child.is_some()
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

        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!(
                        "failed to create output directory {}: {e}",
                        parent.display()
                    ),
                )
            })?;
        }

        let output = Command::new("rojo")
            .arg("build")
            .arg(project_json)
            .arg("-o")
            .arg(output_path)
            .output()
            .map_err(|e| {
                Diagnostic::error(codes::BUILD_FAILED, format!("failed to invoke `rojo build`: {e}"))
                    .with_help(
                        "install Rojo 7.7.1+ (e.g. `rokit add rojo-rbx/rojo`) and ensure `rojo` is on PATH",
                    )
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(Diagnostic::error(
                codes::BUILD_FAILED,
                format!("`rojo build` failed: {detail}"),
            ));
        }

        Ok(notices)
    }

    fn start_dev(
        &self,
        project_json: &Path,
        _out_dir: &Path,
        sync_port: Option<u16>,
    ) -> Result<(SyncProcess, String), Diagnostic> {
        let mut cmd = Command::new("rojo");
        cmd.arg("serve").arg(project_json);
        if let Some(port) = sync_port {
            cmd.arg("--port").arg(port.to_string());
        }
        let child = cmd
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| {
                Diagnostic::error(codes::BUILD_FAILED, format!("failed to start `rojo serve`: {e}"))
                    .with_help(
                        "install Rojo 7.7.1+ (`rokit add rojo-rbx/rojo`) or pass `--no-sync` to run the watcher without Rojo",
                    )
            })?;

        let port_note = match sync_port {
            Some(p) => format!(" --port {p}"),
            None => String::new(),
        };
        let banner = format!(
            "Sync: Rojo (`rojo serve {}{port_note}`) — connect the Rojo plugin in Roblox Studio.",
            project_json.display()
        );
        Ok((SyncProcess::from_child("rojo", child), banner))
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
        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!(
                        "failed to create output directory {}: {e}",
                        parent.display()
                    ),
                )
            })?;
        }

        let output = Command::new("argon")
            .arg("build")
            .arg(project_json)
            .arg("-o")
            .arg(output_path)
            .output()
            .map_err(|e| {
                Diagnostic::error(codes::BUILD_FAILED, format!("failed to invoke `argon build`: {e}"))
                    .with_help(
                        "install Argon CLI (`rokit add DervexHero/Argon`) and ensure `argon` is on PATH",
                    )
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(Diagnostic::error(
                codes::BUILD_FAILED,
                format!("`argon build` failed: {detail}"),
            ));
        }

        Ok(Vec::new())
    }

    fn start_dev(
        &self,
        project_json: &Path,
        _out_dir: &Path,
        sync_port: Option<u16>,
    ) -> Result<(SyncProcess, String), Diagnostic> {
        let mut cmd = Command::new("argon");
        cmd.arg("serve").arg(project_json);
        if let Some(port) = sync_port {
            cmd.arg("--port").arg(port.to_string());
        }
        let child = cmd
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| {
                Diagnostic::error(codes::BUILD_FAILED, format!("failed to start `argon serve`: {e}"))
                    .with_help(
                        "install Argon CLI (`rokit add DervexHero/Argon`) or pass `--no-sync` to run the watcher without Argon",
                    )
            })?;

        let port_note = match sync_port {
            Some(p) => format!(" --port {p}"),
            None => String::new(),
        };
        let banner = format!(
            "Sync: Argon one-way (`argon serve {}{port_note}`) — keep Two-Way Sync OFF in the Argon Studio plugin so Studio never overwrites `.rogrid/out/`.",
            project_json.display()
        );
        Ok((SyncProcess::from_child("argon", child), banner))
    }
}

// -----------------------------------------------------------------------------
// Native Roblox Studio Script Sync Adapter (Zero-Plugin Mode)
// -----------------------------------------------------------------------------

pub struct StudioScriptSyncAdapter;

impl StudioScriptSyncAdapter {
    pub fn instructions(out_dir: &Path) -> String {
        let rep = out_dir.join("ReplicatedStorage");
        let sss = out_dir.join("ServerScriptService");
        let sps = out_dir.join("StarterPlayer").join("StarterPlayerScripts");
        format!(
            "Sync: Native Roblox Studio Script Sync (zero plugins required)\n\
             In Roblox Studio Explorer, right-click each service -> Script Sync -> Sync with Directory...:\n\
               - ReplicatedStorage      -> {}\n\
               - ServerScriptService    -> {}\n\
               - StarterPlayerScripts   -> {}",
            rep.display(),
            sss.display(),
            sps.display()
        )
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
            "native Studio Script Sync does not produce `.rbxl` files directly (your compiled scripts are ready in `.rogrid/out/`)",
        )
        .with_help(format!(
            "save your place from Roblox Studio, or build a `.rbxl` via `rojo build {}` / setting `sync = \"rojo\"`",
            project_json.display()
        )))
    }

    fn start_dev(
        &self,
        _project_json: &Path,
        out_dir: &Path,
        _sync_port: Option<u16>,
    ) -> Result<(SyncProcess, String), Diagnostic> {
        // Ensure all three target service directories exist cleanly on disk.
        let _ = std::fs::create_dir_all(out_dir.join("ReplicatedStorage"));
        let _ = std::fs::create_dir_all(out_dir.join("ServerScriptService"));
        let _ = std::fs::create_dir_all(out_dir.join("StarterPlayer").join("StarterPlayerScripts"));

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
