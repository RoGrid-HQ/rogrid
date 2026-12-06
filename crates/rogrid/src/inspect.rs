use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::diagnostics::{Diagnostic, codes, sanitize_terminal_text};
use crate::inspector::CompanionLockfile;

pub struct InspectClient {
    base_url: String,
    token: String,
    port: u16,
}

impl InspectClient {
    /// Connects to the running `rogrid dev` companion server by reading `.rogrid/companion.json`
    /// and verifying liveness via authenticated `GET /v1/inspect/ping`.
    pub fn connect(project_root: &Path) -> Result<Self, Diagnostic> {
        let lock = CompanionLockfile::read(project_root).ok_or_else(|| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                "no active `rogrid dev` companion server found (`.rogrid/companion.json` missing)",
            )
            .with_help("start `rogrid dev` in this project first")
        })?;

        let client = Self {
            base_url: format!("http://127.0.0.1:{}", lock.port),
            token: lock.token,
            port: lock.port,
        };

        client.get_json("/v1/inspect/ping").map_err(|_| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!(
                    "`rogrid dev` companion server on 127.0.0.1:{} is not responding (stale `.rogrid/companion.json`)",
                    lock.port
                ),
            )
            .with_help("start `rogrid dev` in this project first")
        })?;

        Ok(client)
    }

    pub fn inspector_url(&self) -> String {
        format!("{}/inspector#t={}", self.base_url, self.token)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn get_json(&self, path_and_query: &str) -> Result<Value, Diagnostic> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut stream =
            TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| {
                Diagnostic::error(
                    codes::BUILD_FAILED,
                    format!(
                        "failed to connect to inspector server on 127.0.0.1:{}: {e}",
                        self.port
                    ),
                )
            })?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let req = format!(
            "GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            self.port, self.token
        );
        stream.write_all(req.as_bytes()).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("failed to send inspector request to `{path_and_query}`: {e}"),
            )
        })?;

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("failed to read inspector response from `{path_and_query}`: {e}"),
            )
        })?;

        let raw_str = String::from_utf8(raw).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("invalid UTF-8 response from inspector server: {e}"),
            )
        })?;
        let (head, body_str) = raw_str.split_once("\r\n\r\n").ok_or_else(|| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                "malformed HTTP response from inspector server",
            )
        })?;
        let status_code = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        if status_code != 200 {
            return Err(Diagnostic::error(
                codes::BUILD_FAILED,
                format!(
                    "inspector request to `{path_and_query}` returned HTTP {status_code}: {body_str}"
                ),
            ));
        }

        serde_json::from_str(body_str).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("invalid JSON from inspector server: {e}"),
            )
        })
    }
}

pub fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub fn build_query_string(pairs: &[(&str, Option<String>)]) -> String {
    let mut parts = Vec::new();
    for (k, v) in pairs {
        if let Some(val) = v
            && !val.is_empty()
        {
            parts.push(format!("{k}={}", percent_encode_query(val)));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

/// Formats `/v1/inspect/events` JSON for human terminal display with ANSI/control sanitization.
pub fn format_events_table(data: &Value) -> String {
    let mut out = String::new();
    let session_id = data
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let latest_seq = data.get("latestSeq").and_then(Value::as_u64).unwrap_or(0);
    let stale = data
        .get("staleBuild")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let _ = writeln!(
        out,
        "Session: {} (latestSeq={}{})",
        sanitize_terminal_text(session_id),
        latest_seq,
        if stale { ", STALE BUILD" } else { "" }
    );

    let events = data
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if events.is_empty() {
        let _ = writeln!(out, "  (no matching events)");
        return out;
    }

    for ev in &events {
        let seq = ev.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let dir = ev.get("direction").and_then(Value::as_str).unwrap_or("c2s");
        let ep = ev
            .get("endpoint")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .replace("::", ".");
        let kind = ev.get("kind").and_then(Value::as_str).unwrap_or("event");
        let player = ev
            .get("player")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("-");
        let outcome = ev.get("outcome").and_then(Value::as_str).unwrap_or("ok");
        let dur = ev.get("durationMs").and_then(Value::as_f64).unwrap_or(0.0);
        let detail = ev
            .get("detail")
            .and_then(Value::as_str)
            .map(sanitize_terminal_text)
            .unwrap_or_default();
        let src = ev
            .get("src")
            .and_then(Value::as_str)
            .map(sanitize_terminal_text)
            .unwrap_or_default();
        let agg = if ev
            .get("aggregated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            format!(" x{}", ev.get("count").and_then(Value::as_u64).unwrap_or(1))
        } else {
            String::new()
        };
        let warn_tag = if ev.get("sizeWarn").and_then(Value::as_bool).unwrap_or(false) {
            format!(
                " [SIZE WARN {}B]",
                ev.get("approxBytes").and_then(Value::as_u64).unwrap_or(0)
            )
        } else {
            String::new()
        };

        let _ = write!(
            out,
            "  #{:<5} {:<3} {:<10} {:<26} {:<14} {:<9} {:>6.1}ms{}{}",
            seq,
            dir,
            kind,
            sanitize_terminal_text(&ep),
            sanitize_terminal_text(player),
            outcome,
            dur,
            agg,
            warn_tag
        );
        if !detail.is_empty() {
            let _ = write!(out, "  \"{}\"", detail);
        }
        if !src.is_empty() {
            let _ = write!(out, "  ({})", src);
        }
        out.push('\n');
    }
    out
}

pub fn format_state_human(data: &Value) -> String {
    let mut out = String::new();
    let session_id = data
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let _ = writeln!(out, "Session: {}", sanitize_terminal_text(session_id));

    if let Some(global) = data.get("global").and_then(Value::as_object)
        && !global.is_empty()
    {
        let _ = writeln!(out, "\nGlobal states (RoGrid.state):");
        for (k, entry) in global {
            let val_str = serde_json::to_string(entry.get("value").unwrap_or(&Value::Null))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  {} = {}",
                sanitize_terminal_text(&k.replace("::", ".")),
                sanitize_terminal_text(&val_str)
            );
        }
    }

    if let Some(player_map) = data.get("player").and_then(Value::as_object)
        && !player_map.is_empty()
    {
        let _ = writeln!(out, "\nPlayer states (RoGrid.playerState):");
        for (k, store) in player_map {
            if let Some(players) = store.get("players").and_then(Value::as_object) {
                for (p_name, p_entry) in players {
                    let val_str =
                        serde_json::to_string(p_entry.get("value").unwrap_or(&Value::Null))
                            .unwrap_or_default();
                    let _ = writeln!(
                        out,
                        "  {}[{}] = {}",
                        sanitize_terminal_text(&k.replace("::", ".")),
                        sanitize_terminal_text(p_name),
                        sanitize_terminal_text(&val_str)
                    );
                }
            }
        }
    }

    if let Some(muts) = data.get("mutations").and_then(Value::as_array)
        && !muts.is_empty()
    {
        let _ = writeln!(out, "\nRecent mutations:");
        for m in muts.iter().take(20) {
            let key = m
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .replace("::", ".");
            let player = m
                .get("player")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str);
            let src = m
                .get("source")
                .and_then(Value::as_str)
                .map(sanitize_terminal_text)
                .unwrap_or_default();
            if let Some(diffs) = m.get("diffs").and_then(Value::as_array) {
                for d in diffs {
                    let path = d.get("path").and_then(Value::as_str).unwrap_or("");
                    let old_s = serde_json::to_string(d.get("old").unwrap_or(&Value::Null))
                        .unwrap_or_default();
                    let new_s = serde_json::to_string(d.get("new").unwrap_or(&Value::Null))
                        .unwrap_or_default();
                    let target = match player {
                        Some(p) => format!("{key}[{p}].{path}"),
                        None => format!("{key}.{path}"),
                    };
                    let _ = writeln!(
                        out,
                        "  {} : {} -> {}{}",
                        sanitize_terminal_text(&target),
                        sanitize_terminal_text(&old_s),
                        sanitize_terminal_text(&new_s),
                        if src.is_empty() {
                            String::new()
                        } else {
                            format!("  ({src})")
                        }
                    );
                }
            }
        }
    }

    out
}

pub fn format_endpoints_human(data: &Value) -> String {
    let mut out = String::new();
    let totals = data.get("totals");
    let declared = totals
        .and_then(|t| t.get("declared"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let active = totals
        .and_then(|t| t.get("active"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let rej = totals
        .and_then(|t| t.get("rejections"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let _ = writeln!(
        out,
        "Endpoints: {declared} declared, {active} active, {rej} rejections"
    );

    if let Some(eps) = data.get("endpoints").and_then(Value::as_array) {
        for ep in eps {
            let key = ep
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .replace("::", ".");
            let kind = ep.get("kind").and_then(Value::as_str).unwrap_or("event");
            let calls = ep.get("calls").and_then(Value::as_u64).unwrap_or(0);
            let failures = ep.get("rejections").and_then(Value::as_u64).unwrap_or(0)
                + ep.get("invalid").and_then(Value::as_u64).unwrap_or(0)
                + ep.get("errors").and_then(Value::as_u64).unwrap_or(0);
            let max_ms = ep.get("maxMs").and_then(Value::as_f64).unwrap_or(0.0);
            let src = ep.get("src").and_then(Value::as_str).unwrap_or("");
            let tag = if calls == 0 { " [unused]" } else { "" };
            let _ = writeln!(
                out,
                "  {:<28} {:<10} calls={:<6} fail={:<5} max={:>5.1}ms  {}{}",
                sanitize_terminal_text(&key),
                kind,
                calls,
                failures,
                max_ms,
                sanitize_terminal_text(src),
                tag
            );
        }
    }
    out
}

pub fn format_summary_human(data: &Value) -> String {
    let mut out = String::new();
    let proj = data
        .get("projectName")
        .and_then(Value::as_str)
        .unwrap_or("RoGrid");
    let sess = data
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let latest_b = data
        .get("latestBuildId")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let sess_b = data
        .get("sessionBuildId")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let stale = data
        .get("staleBuild")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let _ = writeln!(
        out,
        "RoGrid Inspector Summary ({}) — session {}",
        sanitize_terminal_text(proj),
        sanitize_terminal_text(sess)
    );
    if stale {
        let _ = writeln!(
            out,
            "  WARNING: Studio is running build #{sess_b}, latest on disk is build #{latest_b}"
        );
    }

    if let Some(t) = data.get("totals") {
        let _ = writeln!(
            out,
            "  calls={}  rejections={}  invalid={}  errors={}  sizeWarnings={}",
            t.get("calls").and_then(Value::as_u64).unwrap_or(0),
            t.get("rejections").and_then(Value::as_u64).unwrap_or(0),
            t.get("invalid").and_then(Value::as_u64).unwrap_or(0),
            t.get("errors").and_then(Value::as_u64).unwrap_or(0),
            t.get("sizeWarnings").and_then(Value::as_u64).unwrap_or(0),
        );
    }

    if let Some(unused) = data.get("unusedEndpoints").and_then(Value::as_array)
        && !unused.is_empty()
    {
        let names: Vec<String> = unused
            .iter()
            .filter_map(Value::as_str)
            .map(|s| sanitize_terminal_text(&s.replace("::", ".")))
            .collect();
        let _ = writeln!(
            out,
            "  unused endpoints ({}): {}",
            names.len(),
            names.join(", ")
        );
    }
    out
}

pub fn format_logs_human(data: &Value) -> String {
    let mut out = String::new();
    let logs = data
        .get("logs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if logs.is_empty() {
        let _ = writeln!(out, "(no logs recorded)");
        return out;
    }
    for l in &logs {
        let level = l.get("level").and_then(Value::as_str).unwrap_or("output");
        let msg = l.get("message").and_then(Value::as_str).unwrap_or("");
        let _ = writeln!(out, "[{level}] {}", sanitize_terminal_text(msg));
    }
    out
}
