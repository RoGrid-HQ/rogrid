use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::diagnostics::{Diagnostic, codes, sanitize_terminal_text};
use crate::inspector::CompanionLockfile;

pub struct InspectClient {
    base_url: String,
    token: String,
    port: u16,
}

impl InspectClient {
    /// Connects to the running `rogrid dev` companion server by reading `.rogrid/companion.json`
    /// (or `.rogrid/places/<id>/companion.json` in multi-place projects) and verifying liveness via
    /// authenticated `GET /v1/inspect/ping`.
    pub fn connect(project_root: &Path) -> Result<Self, Diagnostic> {
        Self::connect_place(project_root, None)
    }

    pub fn connect_place(project_root: &Path, place: Option<&str>) -> Result<Self, Diagnostic> {
        let candidates: Vec<(Option<String>, std::path::PathBuf, CompanionLockfile)> = if let Some(
            place_id,
        ) = place
        {
            if place_id.is_empty()
                || place_id.contains('/')
                || place_id.contains('\\')
                || place_id.contains("..")
                || !place_id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(Diagnostic::error(
                    codes::INSPECT_ERROR,
                    format!("invalid `--place` value `{place_id}`"),
                )
                .with_help("use a valid lowercase place ID declared under `[places.<id>]` in `rogrid.toml`"));
            }
            let lock_path = CompanionLockfile::path_for_place(project_root, Some(place_id));
            crate::fs_util::ensure_no_symlink_or_escape(project_root, &lock_path)?;
            match CompanionLockfile::read_from(&lock_path) {
                Some(lock) => vec![(Some(place_id.to_string()), lock_path, lock)],
                None => {
                    return Err(Diagnostic::error(
                            codes::INSPECT_ERROR,
                            format!(
                                "no active `rogrid dev --place {place_id}` companion server found (missing `{}`)",
                                lock_path.display()
                            ),
                        )
                        .with_help(format!(
                            "start `rogrid dev --place {place_id}` first (or omit `--place` if only one dev session is running)"
                        )));
                }
            }
        } else {
            CompanionLockfile::list_active_place_lockfiles(project_root)
        };

        if candidates.is_empty() {
            if let Ok(cfg) = crate::config::RoGridConfig::load_from_dir(project_root)
                && cfg.is_multi_place()
            {
                let target_id = cfg
                    .project
                    .default_place
                    .as_deref()
                    .or_else(|| cfg.places.keys().next().map(String::as_str))
                    .unwrap_or("<id>");
                let expected = CompanionLockfile::path_for_place(project_root, Some(target_id));
                return Err(Diagnostic::error(
                    codes::INSPECT_ERROR,
                    format!(
                        "no active `rogrid dev` companion server found (missing `{}`)",
                        expected.display()
                    ),
                )
                .with_help(format!(
                    "start `rogrid dev --place {target_id}` first (or pass `--path <dir>`)"
                )));
            }
            let expected = project_root.join(".rogrid").join("companion.json");
            return Err(Diagnostic::error(
                codes::INSPECT_ERROR,
                format!(
                    "no active `rogrid dev` companion server found (missing `{}`)",
                    expected.display()
                ),
            )
            .with_help("start `rogrid dev` in this project first (or pass `--path <dir>`)"));
        }

        let mut live: Vec<(Option<String>, Self)> = Vec::new();
        let mut last_port = 0u16;
        for (place_id, _path, lock) in candidates {
            last_port = lock.port;
            let client = Self {
                base_url: format!("http://127.0.0.1:{}", lock.port),
                token: lock.token,
                port: lock.port,
            };
            if client.get_json("/v1/inspect/ping").is_ok() {
                live.push((place_id.or(lock.place), client));
            }
        }

        match live.len() {
            0 => Err(Diagnostic::error(
                codes::INSPECT_ERROR,
                format!(
                    "`rogrid dev` companion server on 127.0.0.1:{last_port} is not responding (stale companion lockfile)"
                ),
            )
            .with_help("start `rogrid dev` in this project first")),
            1 => Ok(live.remove(0).1),
            _ => {
                // If `--place` was omitted and `project.default_place` matches one of the live
                // sessions, target that default place automatically.
                if place.is_none()
                    && let Ok(cfg) = crate::config::RoGridConfig::load_from_dir(project_root)
                    && let Some(default_place) = cfg.project.default_place.as_deref()
                    && let Some(pos) = live
                        .iter()
                        .position(|(p, _)| p.as_deref() == Some(default_place))
                {
                    return Ok(live.remove(pos).1);
                }
                let names: Vec<String> = live
                    .iter()
                    .map(|(p, c)| {
                        format!(
                            "{} (port {})",
                            p.as_deref().unwrap_or("default"),
                            c.port()
                        )
                    })
                    .collect();
                Err(Diagnostic::error(
                    codes::INSPECT_ERROR,
                    format!(
                        "multiple `rogrid dev` sessions are running: {}",
                        names.join(", ")
                    ),
                )
                .with_help("pass `--place <id>` to select which session to inspect"))
            }
        }
    }

    pub fn inspector_url(&self) -> String {
        format!("{}/inspector#t={}", self.base_url, self.token)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    fn send_http(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&[u8]>,
        read_timeout_secs: u64,
    ) -> Result<(u16, String), Diagnostic> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut stream =
            TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| {
                Diagnostic::error(
                    codes::INSPECT_ERROR,
                    format!(
                        "failed to connect to inspector server on 127.0.0.1:{}: {e}",
                        self.port
                    ),
                )
            })?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(read_timeout_secs)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let head = match body {
            Some(bytes) => format!(
                "{method} {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                self.port,
                self.token,
                bytes.len()
            ),
            None => format!(
                "{method} {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
                self.port, self.token
            ),
        };
        let write_res = match body {
            Some(bytes) => stream
                .write_all(head.as_bytes())
                .and_then(|()| stream.write_all(bytes)),
            None => stream.write_all(head.as_bytes()),
        };
        write_res.map_err(|e| {
            Diagnostic::error(
                codes::INSPECT_ERROR,
                format!("failed to send inspector request to `{path_and_query}`: {e}"),
            )
        })?;

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(|e| {
            Diagnostic::error(
                codes::INSPECT_ERROR,
                format!("failed to read inspector response from `{path_and_query}`: {e}"),
            )
        })?;

        let raw_str = String::from_utf8(raw).map_err(|e| {
            Diagnostic::error(
                codes::INSPECT_ERROR,
                format!("invalid UTF-8 response from inspector server: {e}"),
            )
        })?;
        let (resp_head, body_str) = raw_str.split_once("\r\n\r\n").ok_or_else(|| {
            Diagnostic::error(
                codes::INSPECT_ERROR,
                "malformed HTTP response from inspector server",
            )
        })?;
        let status_code = resp_head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        Ok((status_code, body_str.to_string()))
    }

    pub fn get_json(&self, path_and_query: &str) -> Result<Value, Diagnostic> {
        let (status_code, body_str) = self.send_http("GET", path_and_query, None, 5)?;
        if status_code != 200 {
            return Err(Diagnostic::error(
                codes::INSPECT_ERROR,
                format!(
                    "inspector request to `{path_and_query}` returned HTTP {status_code}: {body_str}"
                ),
            ));
        }

        serde_json::from_str(&body_str).map_err(|e| {
            Diagnostic::error(
                codes::INSPECT_ERROR,
                format!("invalid JSON from inspector server: {e}"),
            )
        })
    }

    pub fn post_json(&self, path: &str, payload: &Value) -> Result<(u16, Value), Diagnostic> {
        let body_bytes = serde_json::to_vec(payload).map_err(|e| {
            Diagnostic::error(
                codes::INSPECT_ERROR,
                format!("failed to serialize command payload: {e}"),
            )
        })?;
        let (status_code, body_str) = self.send_http("POST", path, Some(&body_bytes), 6)?;
        let parsed: Value = serde_json::from_str(&body_str)
            .unwrap_or_else(|_| json!({ "ok": false, "error": body_str.trim() }));
        Ok((status_code, parsed))
    }

    /// Submits a command to `POST /v1/inspect/command` (202 Accepted) and polls
    /// `GET /v1/inspect/command/<id>` until completion or timeout.
    pub fn run_command(&self, payload: &Value, timeout_ms: u64) -> Result<Value, Diagnostic> {
        let (status, submitted) = self.post_json("/v1/inspect/command", payload)?;
        if status != 202 && status != 200 {
            let err_msg = submitted
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("command rejected by companion server");
            return Err(Diagnostic::error(
                codes::INSPECT_ERROR,
                format!("inspector command failed (HTTP {status}): {err_msg}"),
            ));
        }
        let Some(cmd_id) = submitted.get("id").and_then(Value::as_str) else {
            return Err(Diagnostic::error(
                codes::INSPECT_ERROR,
                "companion server did not return a command id",
            ));
        };

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let poll_path = format!("/v1/inspect/command/{cmd_id}");
        loop {
            let resp = self.get_json(&poll_path)?;
            let st = resp
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            if st != "pending" {
                return Ok(resp);
            }
            if Instant::now() >= deadline {
                return Err(Diagnostic::error(
                    codes::INSPECT_ERROR,
                    format!(
                        "timed out waiting for Roblox Studio to execute command `{cmd_id}` (command may still complete in Studio)"
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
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

fn jstr<'a>(v: &'a Value, key: &str, default: &'a str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn ju64(v: &Value, key: &str, default: u64) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn jf64(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn jbool(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Formats `/v1/inspect/events` JSON for human terminal display with ANSI/control sanitization.
pub fn format_events_table(data: &Value) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Session: {} (latestSeq={}{})",
        sanitize_terminal_text(jstr(data, "sessionId", "none")),
        ju64(data, "latestSeq", 0),
        if jbool(data, "staleBuild") {
            ", STALE BUILD"
        } else {
            ""
        }
    );

    let events = data
        .get("events")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if events.is_empty() {
        let _ = writeln!(out, "  (no matching events)");
        return out;
    }

    for ev in events {
        let ep = jstr(ev, "endpoint", "?").replace("::", ".");
        let player = ev
            .get("player")
            .map(|p| jstr(p, "name", "-"))
            .unwrap_or("-");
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
        let agg = if jbool(ev, "aggregated") {
            format!(" x{}", ju64(ev, "count", 1))
        } else {
            String::new()
        };
        let warn_tag = if jbool(ev, "sizeWarn") {
            format!(" [SIZE WARN {}B]", ju64(ev, "approxBytes", 0))
        } else {
            String::new()
        };

        let _ = write!(
            out,
            "  #{:<5} {:<3} {:<10} {:<26} {:<14} {:<9} {:>6.1}ms{}{}",
            ju64(ev, "seq", 0),
            jstr(ev, "direction", "c2s"),
            jstr(ev, "kind", "event"),
            sanitize_terminal_text(&ep),
            sanitize_terminal_text(player),
            jstr(ev, "outcome", "ok"),
            jf64(ev, "durationMs"),
            agg,
            warn_tag
        );
        if !detail.is_empty() {
            let _ = write!(out, "  \"{detail}\"");
        }
        if !src.is_empty() {
            let _ = write!(out, "  ({src})");
        }
        out.push('\n');
    }
    out
}

/// Formats a JSON value produced by RoGrid's runtime inspector encoder into concise human text
/// (e.g., `{"t":"nil"}` -> `nil`, `{"t":"Vector3","v":[0,0,-1]}` -> `Vector3(0, 0, -1)`).
pub fn format_inspector_value(val: &Value) -> String {
    match val {
        Value::Null => "nil".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\"")),
        Value::Array(arr) => {
            let items: Vec<String> = arr.iter().map(format_inspector_value).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(map) => {
            if let Some(tag) = map.get("t").and_then(Value::as_str)
                && map.len() <= 4
            {
                match tag {
                    "nil" => return "nil".to_string(),
                    "cycle" => return "[cycle]".to_string(),
                    "truncated" => return "[truncated]".to_string(),
                    "number" => {
                        if let Some(v) = map.get("v").and_then(Value::as_str) {
                            return v.to_string();
                        }
                    }
                    "EnumItem" => {
                        if let Some(v) = map.get("v").and_then(Value::as_str) {
                            return v.to_string();
                        }
                    }
                    "Instance" => {
                        let cls = map
                            .get("class")
                            .and_then(Value::as_str)
                            .unwrap_or("Instance");
                        let path = map.get("path").and_then(Value::as_str).unwrap_or("");
                        return if path.is_empty() {
                            format!("Instance<{cls}>")
                        } else {
                            format!("Instance<{cls}>({path})")
                        };
                    }
                    "buffer" => {
                        let len = map.get("len").and_then(Value::as_u64).unwrap_or(0);
                        return format!("<buffer {len}B>");
                    }
                    "bytes" => {
                        let len = map.get("len").and_then(Value::as_u64).unwrap_or(0);
                        return format!("<bytes {len}B>");
                    }
                    "array" => {
                        if let Some(items) = map.get("items").and_then(Value::as_array) {
                            let rendered: Vec<String> =
                                items.iter().map(format_inspector_value).collect();
                            let total = map
                                .get("len")
                                .and_then(Value::as_u64)
                                .unwrap_or(items.len() as u64);
                            return if map.get("truncated").and_then(Value::as_bool) == Some(true) {
                                format!("[{}, ... ({total} total)]", rendered.join(", "))
                            } else {
                                format!("[{}]", rendered.join(", "))
                            };
                        }
                    }
                    other => {
                        if let Some(arr) = map.get("v").and_then(Value::as_array) {
                            let comps: Vec<String> =
                                arr.iter().map(format_inspector_value).collect();
                            return format!("{other}({})", comps.join(", "));
                        }
                        if let Some(s) = map.get("v").and_then(Value::as_str) {
                            return format!("{other}({s})");
                        }
                    }
                }
            }
            let pairs: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{k}: {}", format_inspector_value(v)))
                .collect();
            format!("{{{}}}", pairs.join(", "))
        }
    }
}

pub fn format_state_human(data: &Value) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Session: {}",
        sanitize_terminal_text(jstr(data, "sessionId", "none"))
    );

    if let Some(global) = data.get("global").and_then(Value::as_object)
        && !global.is_empty()
    {
        let _ = writeln!(out, "\nGlobal states (RoGrid.state):");
        for (k, entry) in global {
            let val_str = format_inspector_value(entry.get("value").unwrap_or(&Value::Null));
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
                        format_inspector_value(p_entry.get("value").unwrap_or(&Value::Null));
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
            let key = jstr(m, "key", "?").replace("::", ".");
            let player = m
                .get("player")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str);
            let src = m
                .get("source")
                .and_then(Value::as_str)
                .map(sanitize_terminal_text)
                .unwrap_or_default();
            let via = m
                .get("via")
                .and_then(Value::as_str)
                .map(|v| sanitize_terminal_text(&v.replace("::", ".")))
                .unwrap_or_default();
            let origin = match (src.is_empty(), via.is_empty()) {
                (false, false) => format!("  ({src}, via {via})"),
                (false, true) => format!("  ({src})"),
                (true, false) => format!("  (via {via})"),
                (true, true) => String::new(),
            };
            if let Some(diffs) = m.get("diffs").and_then(Value::as_array) {
                for d in diffs {
                    let path = jstr(d, "path", "");
                    let old_s = format_inspector_value(d.get("old").unwrap_or(&Value::Null));
                    let new_s = format_inspector_value(d.get("new").unwrap_or(&Value::Null));
                    let base = match player {
                        Some(p) => format!("{key}[{p}]"),
                        None => key.clone(),
                    };
                    let target = if path.is_empty() || path == "(root)" {
                        base
                    } else if path.starts_with('[') {
                        format!("{base}{path}")
                    } else {
                        format!("{base}.{path}")
                    };
                    let _ = writeln!(
                        out,
                        "  {} : {} -> {}{}",
                        sanitize_terminal_text(&target),
                        sanitize_terminal_text(&old_s),
                        sanitize_terminal_text(&new_s),
                        origin
                    );
                }
            }
        }
    }

    out
}

pub fn format_endpoints_human(data: &Value) -> String {
    let mut out = String::new();
    let totals = data.get("totals").unwrap_or(&Value::Null);
    let _ = writeln!(
        out,
        "Endpoints: {} declared, {} active, {} rejections",
        ju64(totals, "declared", 0),
        ju64(totals, "active", 0),
        ju64(totals, "rejections", 0)
    );

    if let Some(eps) = data.get("endpoints").and_then(Value::as_array) {
        for ep in eps {
            let key = jstr(ep, "key", "?").replace("::", ".");
            let calls = ju64(ep, "calls", 0);
            let failures =
                ju64(ep, "rejections", 0) + ju64(ep, "invalid", 0) + ju64(ep, "errors", 0);
            let tag = if calls == 0 { " [unused]" } else { "" };
            let _ = writeln!(
                out,
                "  {:<28} {:<10} calls={:<6} fail={:<5} max={:>5.1}ms  {}{}",
                sanitize_terminal_text(&key),
                jstr(ep, "kind", "event"),
                calls,
                failures,
                jf64(ep, "maxMs"),
                sanitize_terminal_text(jstr(ep, "src", "")),
                tag
            );
        }
    }
    out
}

pub fn format_summary_human(data: &Value) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "RoGrid Inspector Summary ({}) — session {}",
        sanitize_terminal_text(jstr(data, "projectName", "RoGrid")),
        sanitize_terminal_text(jstr(data, "sessionId", "none"))
    );
    if jbool(data, "staleBuild") {
        let _ = writeln!(
            out,
            "  WARNING: Studio is running build #{}, latest on disk is build #{} (restart Play Solo to load newer edits, or reconnect Rojo if Play already restarted)",
            ju64(data, "sessionBuildId", 0),
            ju64(data, "latestBuildId", 0)
        );
    }

    if let Some(t) = data.get("totals") {
        let _ = writeln!(
            out,
            "  calls={}  rejections={}  invalid={}  errors={}  sizeWarnings={}",
            ju64(t, "calls", 0),
            ju64(t, "rejections", 0),
            ju64(t, "invalid", 0),
            ju64(t, "errors", 0),
            ju64(t, "sizeWarnings", 0),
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
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if logs.is_empty() {
        let _ = writeln!(out, "(no logs recorded)");
        return out;
    }
    for l in logs {
        let dm = l
            .get("dm")
            .and_then(Value::as_str)
            .map(sanitize_terminal_text)
            .unwrap_or_default();
        let player = l
            .get("player")
            .and_then(Value::as_str)
            .map(sanitize_terminal_text)
            .unwrap_or_default();
        let origin = match (dm.is_empty(), player.is_empty()) {
            (false, false) => format!("[{dm} {player}] "),
            (false, true) => format!("[{dm}] "),
            (true, false) => format!("[{player}] "),
            (true, true) => String::new(),
        };
        let _ = writeln!(
            out,
            "{}[{}] {}",
            origin,
            jstr(l, "level", "output"),
            sanitize_terminal_text(jstr(l, "message", ""))
        );
    }
    out
}

/// Converts a JSON patch object plus optional `--unset` dot-paths into `set`/`unset` command ops.
pub fn build_patch_ops(
    patch_obj: Option<&Value>,
    unset_paths: &[String],
) -> Result<Vec<Value>, Diagnostic> {
    let mut ops = Vec::new();
    if let Some(val) = patch_obj {
        let Some(map) = val.as_object() else {
            return Err(Diagnostic::error(
                codes::INSPECT_ERROR,
                "patch JSON must be an object (e.g. '{\"timeLeft\": 3}'); pass `--replace` to set a non-object value",
            ));
        };
        for (k, v) in map {
            if v.is_null() {
                ops.push(json!({ "op": "unset", "path": [k] }));
            } else {
                ops.push(json!({ "op": "set", "path": [k], "value": v }));
            }
        }
    }
    for raw_path in unset_paths {
        let segs: Vec<String> = raw_path
            .split('.')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        if segs.is_empty() {
            return Err(Diagnostic::error(
                codes::INSPECT_ERROR,
                "`--unset` path cannot be empty",
            ));
        }
        ops.push(json!({ "op": "unset", "path": segs }));
    }
    if ops.is_empty() {
        return Err(Diagnostic::error(
            codes::INSPECT_ERROR,
            "provide a JSON patch object, `--unset <field>`, `--replace`, `--add`, `--remove`, or `--viewers`",
        ));
    }
    Ok(ops)
}

/// Verifies a captured Inspector event is safe to prefill & replay (non-aggregated C->S with non-truncated args).
pub fn extract_replayable_event(
    event: &Value,
) -> Result<(String, Option<Value>, Vec<Value>), Diagnostic> {
    let dir = event
        .get("direction")
        .and_then(Value::as_str)
        .unwrap_or("c2s");
    if dir != "c2s" {
        return Err(Diagnostic::error(
            codes::INSPECT_ERROR,
            "cannot replay a server-to-client (s2c) event; only client-to-server (c2s) events can be replayed",
        ));
    }
    if event
        .get("aggregated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(Diagnostic::error(
            codes::INSPECT_ERROR,
            "cannot replay a burst-aggregated event (only a sample is retained); pass explicit `--args` with `rogrid inspect call` instead",
        ));
    }
    let endpoint = event
        .get("endpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Diagnostic::error(codes::INSPECT_ERROR, "captured event is missing `endpoint`")
        })?
        .to_string();
    let player_sel = event.get("player").and_then(|p| {
        p.get("userId")
            .and_then(Value::as_i64)
            .filter(|&id| id != 0)
            .map(|id| json!(id))
            .or_else(|| p.get("name").and_then(Value::as_str).map(|n| json!(n)))
    });
    let raw_args = event
        .get("args")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut clean_args = Vec::with_capacity(raw_args.len());
    for (idx, item) in raw_args.iter().enumerate() {
        let cleaned = unbox_preview_arg(item).map_err(|reason| {
            Diagnostic::error(
                codes::INSPECT_ERROR,
                format!(
                    "cannot replay event: arg #{} is lossy/non-replayable ({reason}); pass explicit `--args` to override",
                    idx + 1
                ),
            )
        })?;
        clean_args.push(cleaned);
    }
    Ok((endpoint, player_sel, clean_args))
}

fn unbox_preview_arg(val: &Value) -> Result<Value, String> {
    match val {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Ok(val.clone()),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(unbox_preview_arg(it)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            if map.get("truncated").and_then(Value::as_bool) == Some(true)
                || map.get("__truncated").and_then(Value::as_bool) == Some(true)
            {
                return Err("truncated preview".to_string());
            }
            if let Some(tag) = map.get("t").and_then(Value::as_str)
                && map.len() <= 4
            {
                return match tag {
                    "nil" => Ok(Value::Null),
                    "EnumItem" => map
                        .get("v")
                        .and_then(Value::as_str)
                        .map(|s| json!(s))
                        .ok_or_else(|| "malformed EnumItem preview".to_string()),
                    "truncated" | "cycle" | "buffer" | "bytes" | "Instance" | "function"
                    | "thread" => Err(format!("{tag} preview cannot be reconstructed")),
                    other => Err(format!("preview tag `{other}` requires explicit `--args`")),
                };
            }
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), unbox_preview_arg(v)?);
            }
            Ok(Value::Object(out))
        }
    }
}

pub fn format_command_result_human(resp: &Value) -> String {
    let mut out = String::new();
    let status = jstr(resp, "status", "unknown");
    let id = jstr(resp, "id", "?");
    if status == "completed" {
        if let Some(res) = resp.get("result") {
            if let Some(ep) = res.get("endpoint").and_then(Value::as_str) {
                let outcome = jstr(res, "outcome", "ok");
                let _ = writeln!(
                    out,
                    "OK [{id}] call {} -> outcome={outcome}",
                    sanitize_terminal_text(&ep.replace("::", "."))
                );
                if let Some(detail) = res.get("detail").and_then(Value::as_str) {
                    let _ = writeln!(out, "  detail: {}", sanitize_terminal_text(detail));
                }
                if let Some(reply) = res.get("reply")
                    && !reply.is_null()
                {
                    let _ = writeln!(
                        out,
                        "  reply: {}",
                        sanitize_terminal_text(&serde_json::to_string(reply).unwrap_or_default())
                    );
                }
                return out;
            }
            if let Some(store) = res.get("store").and_then(Value::as_str) {
                if let Some(viewers) = res.get("viewers").and_then(Value::as_array) {
                    let names: Vec<String> = viewers
                        .iter()
                        .filter_map(|v| v.get("name").and_then(Value::as_str))
                        .map(sanitize_terminal_text)
                        .collect();
                    let _ = writeln!(
                        out,
                        "OK [{id}] viewers updated on {} -> [{}]",
                        sanitize_terminal_text(&store.replace("::", ".")),
                        names.join(", ")
                    );
                    return out;
                }
                let action = jstr(res, "action", "patch");
                let _ = writeln!(
                    out,
                    "OK [{id}] {action} applied to {}",
                    sanitize_terminal_text(&store.replace("::", "."))
                );
                if let Some(val) = res.get("value")
                    && !val.is_null()
                {
                    let _ = writeln!(
                        out,
                        "  value: {}",
                        sanitize_terminal_text(&serde_json::to_string(val).unwrap_or_default())
                    );
                }
                return out;
            }
        }
        let _ = writeln!(out, "OK [{id}] command completed");
    } else {
        let err = jstr(resp, "error", "command failed");
        let _ = writeln!(
            out,
            "FAILED [{id}] ({status}): {}",
            sanitize_terminal_text(err)
        );
    }
    out
}
