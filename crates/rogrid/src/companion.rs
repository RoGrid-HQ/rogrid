use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use crate::config::RoGridConfig;
use crate::diagnostics::sanitize_terminal_text;
use crate::emitter::{project as emit_project, stubs as emit_stubs};
use crate::ir::{ProjectIR, Realm};
use crate::world::{MAX_UNIQUE_TAGS, MAX_WORLD_DEPTH, WorldData, WorldNode};

pub const DEFAULT_COMPANION_PORT: u16 = 34873;
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_WORLD_NODES: usize = 25_000;
pub const MAX_LOG_ENTRIES_PER_REQUEST: usize = 500;
pub const MAX_LOG_ENTRY_BYTES: usize = 16 * 1024;
pub const MAX_CONCURRENT_CONNECTIONS: usize = 8;
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
const MAX_MODULE_PATH_BYTES: usize = 256;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveWorldNode {
    pub name: String,
    pub class_name: String,
    #[serde(default)]
    pub children: Vec<LiveWorldNode>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LiveWorldPayload {
    #[serde(default)]
    pub services: Vec<LiveWorldNode>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StudioLogEntry {
    pub message: String,
    #[serde(default = "default_log_level")]
    pub level: String,
}

fn default_log_level() -> String {
    "output".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct StudioLogsPayload {
    pub entries: Vec<StudioLogEntry>,
}

/// Shared state synchronized between the `rogrid dev` build loop and the localhost companion server.
pub struct CompanionSharedState {
    pub project_root: PathBuf,
    pub project_name: String,
    pub config: RoGridConfig,
    pub latest_ir: Option<ProjectIR>,
    pub live_world: Option<WorldData>,
}

impl CompanionSharedState {
    pub fn new(project_root: PathBuf, config: RoGridConfig, latest_ir: Option<ProjectIR>) -> Self {
        let project_name = latest_ir
            .as_ref()
            .map(|ir| ir.project_name.clone())
            .unwrap_or_else(|| config.project.name.clone());
        Self {
            project_root,
            project_name,
            config,
            latest_ir,
            live_world: None,
        }
    }
}

pub type LogEmitter = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub fn default_log_emitter() -> LogEmitter {
    Arc::new(|level: &str, message: &str| {
        for line in message.lines() {
            match level {
                "error" => eprintln!("[Studio] [error] {line}"),
                "warning" => eprintln!("[Studio] [warn] {line}"),
                "info" => println!("[Studio] [info] {line}"),
                _ => println!("[Studio] {line}"),
            }
        }
        if message.is_empty() {
            println!("[Studio]");
        }
    })
}

/// Handle to a running localhost companion HTTP server.
/// Stops cleanly on `shutdown()` or `Drop`.
pub struct CompanionServer {
    local_addr: SocketAddr,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CompanionServer {
    /// Starts the companion server strictly on `127.0.0.1:<port>`.
    /// Pass `port = 0` to bind an OS-assigned ephemeral port (useful in tests).
    pub fn start(
        port: u16,
        shared: Arc<Mutex<CompanionSharedState>>,
        emit_lock: Arc<Mutex<()>>,
        log_emitter: LogEmitter,
    ) -> std::io::Result<Self> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let listener = TcpListener::bind(addr)?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let running = Arc::new(AtomicBool::new(true));
        let running_thread = Arc::clone(&running);
        let active_workers = Arc::new(AtomicUsize::new(0));
        let bound_port = local_addr.port();

        let thread = thread::Builder::new()
            .name("rogrid-companion".to_string())
            .spawn(move || {
                while running_thread.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _peer)) => {
                            if try_acquire_worker(&active_workers) {
                                let shared_ref = Arc::clone(&shared);
                                let emit_ref = Arc::clone(&emit_lock);
                                let log_ref = Arc::clone(&log_emitter);
                                let workers_ref = Arc::clone(&active_workers);
                                let spawned = thread::Builder::new()
                                    .name("rogrid-companion-worker".to_string())
                                    .spawn(move || {
                                        struct WorkerGuard(Arc<AtomicUsize>);
                                        impl Drop for WorkerGuard {
                                            fn drop(&mut self) {
                                                self.0.fetch_sub(1, Ordering::AcqRel);
                                            }
                                        }
                                        let _guard = WorkerGuard(workers_ref);
                                        handle_connection(
                                            stream,
                                            bound_port,
                                            &shared_ref,
                                            &emit_ref,
                                            &log_ref,
                                        );
                                    });
                                if spawned.is_err() {
                                    active_workers.fetch_sub(1, Ordering::AcqRel);
                                }
                            } else {
                                let _ = stream.set_nonblocking(false);
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                                write_json_response(
                                    &mut stream,
                                    503,
                                    "Service Unavailable",
                                    &json!({ "ok": false, "error": "companion server busy" }),
                                );
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })?;

        Ok(Self {
            local_addr,
            running,
            thread: Some(thread),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn port(&self) -> u16 {
        self.local_addr.port()
    }

    pub fn shutdown(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CompanionServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Validates and converts an incoming Studio live world payload into `WorldData`,
/// enforcing the same `MAX_WORLD_DEPTH` (64), `MAX_UNIQUE_TAGS` (4,096), and node limits.
pub fn parse_live_world(payload: LiveWorldPayload) -> Result<WorldData, String> {
    let mut node_count = 0usize;
    let mut services = Vec::with_capacity(payload.services.len());
    for svc in payload.services {
        services.push(convert_live_node(svc, 1, &mut node_count)?);
    }

    let mut tag_set: BTreeSet<String> = BTreeSet::new();
    for raw_tag in payload.tags {
        let trimmed = raw_tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !tag_set.contains(trimmed) {
            if tag_set.len() >= MAX_UNIQUE_TAGS {
                return Err(format!(
                    "live world snapshot exceeds maximum unique tag count ({MAX_UNIQUE_TAGS})"
                ));
            }
            tag_set.insert(trimmed.to_string());
        }
    }

    Ok(WorldData {
        services,
        tags: tag_set.into_iter().collect(),
        warnings: Vec::new(),
    })
}

fn convert_live_node(
    node: LiveWorldNode,
    depth: usize,
    node_count: &mut usize,
) -> Result<WorldNode, String> {
    if depth > MAX_WORLD_DEPTH {
        return Err(format!(
            "live world snapshot exceeds maximum nesting depth ({MAX_WORLD_DEPTH})"
        ));
    }
    *node_count += 1;
    if *node_count > MAX_WORLD_NODES {
        return Err(format!(
            "live world snapshot exceeds maximum node count ({MAX_WORLD_NODES})"
        ));
    }

    let mut children = Vec::with_capacity(node.children.len());
    for child in node.children {
        children.push(convert_live_node(child, depth + 1, node_count)?);
    }

    Ok(WorldNode {
        name: node.name,
        class_name: node.class_name,
        children,
    })
}

/// Merges a live Studio `WorldData` snapshot into a project's `WorldData`, combining live tags
/// with any configured `project.extra_tags` (respecting `MAX_UNIQUE_TAGS`).
pub fn merge_live_world(base: &mut WorldData, live: &WorldData, extra_tags: &[String]) {
    base.services = live.services.clone();
    base.warnings.clear();

    let mut tag_set: BTreeSet<String> = BTreeSet::new();
    for tag in &live.tags {
        if tag_set.len() >= MAX_UNIQUE_TAGS {
            break;
        }
        let trimmed = tag.trim();
        if !trimmed.is_empty() {
            tag_set.insert(trimmed.to_string());
        }
    }
    for extra in extra_tags {
        if tag_set.len() >= MAX_UNIQUE_TAGS {
            break;
        }
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            tag_set.insert(trimmed.to_string());
        }
    }
    base.tags = tag_set.into_iter().collect();
}

/// Sanitizes ANSI escape sequences / control characters and rewrites compiled Roblox runtime paths
/// in Studio messages and stack traces back to clickable `src/` paths:
/// - `ServerScriptService.Server.<Path>:<line>` -> `<paths.server>/<path>.luau:<line>`
/// - `Players.<name>.PlayerScripts.Client.<Path>:<line>` -> `<paths.client>/<path>.luau:<line>`
/// - `StarterPlayer.StarterPlayerScripts.Client.<Path>:<line>` -> `<paths.client>/<path>.luau:<line>`
/// - `ReplicatedStorage.Shared.<Path>:<line>` -> `<paths.shared>/<path>.luau:<line>`
pub fn map_studio_log_message(
    raw_message: &str,
    config: &RoGridConfig,
    ir: Option<&ProjectIR>,
    project_root: Option<&Path>,
) -> String {
    let clean = sanitize_terminal_text(raw_message);
    let mut out = String::with_capacity(clean.len());
    let mut i = 0usize;
    let bytes = clean.as_bytes();

    while i < bytes.len() {
        if let Some((realm, after_prefix_idx, strip_game_prefix)) = match_roblox_prefix(&clean, i)
            && let Some((mod_path, line_num, end_idx)) =
                parse_module_and_line(&clean, after_prefix_idx)
        {
            if strip_game_prefix && out.ends_with("game.") {
                out.truncate(out.len() - "game.".len());
            }
            let mapped = format_source_path(realm, &mod_path, config, ir, project_root);
            out.push_str(&mapped);
            out.push(':');
            out.push_str(&line_num);
            i = end_idx;
            continue;
        }

        let ch = clean[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn match_roblox_prefix(s: &str, idx: usize) -> Option<(Realm, usize, bool)> {
    let rest = &s[idx..];
    if let Some(after) = rest.strip_prefix("ServerScriptService.Server.") {
        return Some((Realm::Server, s.len() - after.len(), true));
    }
    if let Some(after) = rest.strip_prefix("StarterPlayer.StarterPlayerScripts.Client.") {
        return Some((Realm::Client, s.len() - after.len(), true));
    }
    if let Some(after) = rest.strip_prefix("ReplicatedStorage.Shared.") {
        return Some((Realm::Shared, s.len() - after.len(), true));
    }
    if let Some(after_players) = rest.strip_prefix("Players.") {
        // Match `<playerName>.PlayerScripts.Client.` where `<playerName>` has no `.`, `:`, `/`, or whitespace
        let mut name_len = 0usize;
        for ch in after_players.chars() {
            if ch == '.' {
                break;
            }
            if ch == ':' || ch == '/' || ch.is_whitespace() {
                return None;
            }
            name_len += ch.len_utf8();
        }
        if name_len > 0 {
            let after_name = &after_players[name_len..];
            if let Some(after) = after_name.strip_prefix(".PlayerScripts.Client.") {
                return Some((Realm::Client, s.len() - after.len(), true));
            }
        }
    }
    None
}

fn try_acquire_worker(active: &AtomicUsize) -> bool {
    let mut current = active.load(Ordering::Acquire);
    while current < MAX_CONCURRENT_CONNECTIONS {
        match active.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(next) => current = next,
        }
    }
    false
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn parse_module_and_line(s: &str, start: usize) -> Option<(String, String, usize)> {
    let rest = &s[start..];
    let mut mod_end = 0usize;
    for ch in rest.chars() {
        if ch == ':' {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
            mod_end += ch.len_utf8();
            if mod_end > MAX_MODULE_PATH_BYTES {
                return None;
            }
        } else {
            return None;
        }
    }

    if mod_end == 0 {
        return None;
    }

    let raw_mod = &rest[..mod_end];
    if raw_mod.starts_with('.') || raw_mod.ends_with('.') || raw_mod.contains("..") {
        return None;
    }

    let after_mod = &rest[mod_end..];
    let after_colon = after_mod.strip_prefix(':')?;
    let mut digit_len = 0usize;
    for ch in after_colon.chars() {
        if ch.is_ascii_digit() {
            digit_len += 1;
        } else {
            break;
        }
    }
    if digit_len == 0 {
        return None;
    }

    let line_str = after_colon[..digit_len].to_string();
    let mod_path = raw_mod.replace('.', "/");
    let total_consumed = mod_end + 1 + digit_len;
    Some((mod_path, line_str, start + total_consumed))
}

fn format_source_path(
    realm: Realm,
    module_path: &str,
    config: &RoGridConfig,
    ir: Option<&ProjectIR>,
    project_root: Option<&Path>,
) -> String {
    let base_rel = match realm {
        Realm::Server => config.paths.server.trim_end_matches('/'),
        Realm::Client => config.paths.client.trim_end_matches('/'),
        Realm::Shared => config.paths.shared.trim_end_matches('/'),
    };

    let is_init = if let Some(project_ir) = ir {
        project_ir
            .modules
            .iter()
            .find(|m| m.realm == realm && m.module_path == module_path)
            .map(|m| m.is_init)
            .unwrap_or(false)
    } else if let Some(root) = project_root {
        let mut init_candidate = root.join(base_rel);
        for seg in module_path.split('/') {
            init_candidate.push(seg);
        }
        init_candidate.push("init.luau");
        init_candidate.is_file()
    } else {
        false
    };

    if is_init {
        format!("{base_rel}/{module_path}/init.luau")
    } else {
        format!("{base_rel}/{module_path}.luau")
    }
}

enum HttpParseError {
    BadRequest(&'static str),
    Forbidden(&'static str),
    UnsupportedMediaType(&'static str),
    PayloadTooLarge,
    Io,
}

struct ParsedRequest {
    method: String,
    path: String,
    body: Vec<u8>,
}

fn is_allowed_loopback_host(host: &str, expected_port: u16) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{expected_port}")
        || h == format!("localhost:{expected_port}")
        || h == format!("[::1]:{expected_port}")
        || h == "127.0.0.1"
        || h == "localhost"
}

fn apply_remaining_timeout(stream: &TcpStream, deadline: Instant) -> Result<(), HttpParseError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(HttpParseError::Io);
    }
    let _ = stream.set_read_timeout(Some(remaining.min(IO_TIMEOUT)));
    Ok(())
}

/// Reads a single LF-terminated header line without ever allocating beyond `max_bytes`.
fn read_bounded_line(
    reader: &mut BufReader<&mut TcpStream>,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Option<String>, HttpParseError> {
    let mut line = Vec::new();
    loop {
        apply_remaining_timeout(reader.get_ref(), deadline)?;
        let buf = reader.fill_buf().map_err(|_| HttpParseError::Io)?;
        if buf.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return Err(HttpParseError::BadRequest("unexpected EOF in headers"));
        }
        let newline_pos = buf.iter().position(|&b| b == b'\n');
        let to_take = match newline_pos {
            Some(pos) => pos + 1,
            None => buf.len(),
        };
        if line.len() + to_take > max_bytes {
            return Err(HttpParseError::BadRequest("request headers too large"));
        }
        line.extend_from_slice(&buf[..to_take]);
        reader.consume(to_take);
        if newline_pos.is_some() {
            let text = String::from_utf8(line)
                .map_err(|_| HttpParseError::BadRequest("invalid UTF-8 in headers"))?;
            return Ok(Some(text));
        }
    }
}

fn read_http_request(
    stream: &mut TcpStream,
    expected_port: u16,
    deadline: Instant,
) -> Result<ParsedRequest, HttpParseError> {
    let mut reader = BufReader::new(stream);
    let mut remaining_header_bytes = MAX_HEADER_BYTES;

    let Some(request_line) = read_bounded_line(&mut reader, remaining_header_bytes, deadline)?
    else {
        return Err(HttpParseError::Io);
    };
    remaining_header_bytes = remaining_header_bytes.saturating_sub(request_line.len());

    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or(HttpParseError::BadRequest("missing HTTP method"))?
        .to_string();
    let raw_target = parts
        .next()
        .ok_or(HttpParseError::BadRequest("missing HTTP target"))?;
    let path = raw_target
        .split('?')
        .next()
        .unwrap_or(raw_target)
        .to_string();

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    let mut host_header: Option<String> = None;
    let mut has_origin = false;
    let mut forbidden_fetch_site = false;
    let mut content_type: Option<String> = None;

    loop {
        if remaining_header_bytes == 0 {
            return Err(HttpParseError::BadRequest("request headers too large"));
        }
        let Some(line) = read_bounded_line(&mut reader, remaining_header_bytes, deadline)? else {
            return Err(HttpParseError::BadRequest("unexpected EOF in headers"));
        };
        remaining_header_bytes = remaining_header_bytes.saturating_sub(line.len());
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, val)) = line.split_once(':') {
            let name_lower = name.trim().to_ascii_lowercase();
            let val_trimmed = val.trim();
            match name_lower.as_str() {
                "content-length" => {
                    let parsed = val_trimmed
                        .parse::<usize>()
                        .map_err(|_| HttpParseError::BadRequest("invalid Content-Length"))?;
                    if parsed > MAX_BODY_BYTES {
                        return Err(HttpParseError::PayloadTooLarge);
                    }
                    if let Some(prev) = content_length
                        && prev != parsed
                    {
                        return Err(HttpParseError::BadRequest(
                            "conflicting Content-Length headers",
                        ));
                    }
                    content_length = Some(parsed);
                }
                "transfer-encoding" => {
                    if val_trimmed.to_ascii_lowercase().contains("chunked") {
                        chunked = true;
                    }
                }
                "host" => {
                    if host_header.is_some() {
                        return Err(HttpParseError::BadRequest("duplicate Host header"));
                    }
                    host_header = Some(val_trimmed.to_string());
                }
                "origin" => {
                    has_origin = true;
                }
                "sec-fetch-site" => {
                    let site = val_trimmed.to_ascii_lowercase();
                    if site != "none" && site != "same-origin" {
                        forbidden_fetch_site = true;
                    }
                }
                "content-type" => {
                    content_type = Some(val_trimmed.to_string());
                }
                _ => {}
            }
        }
    }

    let Some(host) = host_header else {
        return Err(HttpParseError::BadRequest("missing Host header"));
    };
    if !is_allowed_loopback_host(&host, expected_port) {
        return Err(HttpParseError::Forbidden("disallowed Host header"));
    }
    if has_origin || forbidden_fetch_site {
        return Err(HttpParseError::Forbidden(
            "cross-origin requests are not allowed",
        ));
    }
    if method == "POST" {
        let is_json = content_type
            .as_deref()
            .and_then(|ct| ct.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
        if !is_json {
            return Err(HttpParseError::UnsupportedMediaType(
                "POST requests must use Content-Type: application/json",
            ));
        }
    }

    if chunked {
        return Err(HttpParseError::BadRequest(
            "chunked transfer encoding is not supported",
        ));
    }

    let mut body = Vec::new();
    if let Some(len) = content_length {
        if len > 0 {
            body.reserve_exact(len);
            let mut remaining = len;
            let mut chunk = [0u8; 8192];
            while remaining > 0 {
                apply_remaining_timeout(reader.get_ref(), deadline)?;
                let want = remaining.min(chunk.len());
                let n = reader
                    .read(&mut chunk[..want])
                    .map_err(|_| HttpParseError::BadRequest("truncated request body"))?;
                if n == 0 {
                    return Err(HttpParseError::BadRequest("truncated request body"));
                }
                body.extend_from_slice(&chunk[..n]);
                remaining -= n;
            }
        }
    } else if method == "POST" {
        let mut chunk = [0u8; 8192];
        loop {
            apply_remaining_timeout(reader.get_ref(), deadline)?;
            let n = reader.read(&mut chunk).map_err(|_| HttpParseError::Io)?;
            if n == 0 {
                break;
            }
            if body.len() + n > MAX_BODY_BYTES {
                return Err(HttpParseError::PayloadTooLarge);
            }
            body.extend_from_slice(&chunk[..n]);
        }
    }

    Ok(ParsedRequest { method, path, body })
}

fn write_json_response(
    stream: &mut TcpStream,
    status_code: u16,
    reason: &str,
    body: &serde_json::Value,
) {
    let payload = body.to_string();
    let response = format!(
        "HTTP/1.1 {status_code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn handle_connection(
    mut stream: TcpStream,
    expected_port: u16,
    shared: &Arc<Mutex<CompanionSharedState>>,
    emit_lock: &Arc<Mutex<()>>,
    log_emitter: &LogEmitter,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let deadline = Instant::now() + REQUEST_DEADLINE;

    let req = match read_http_request(&mut stream, expected_port, deadline) {
        Ok(r) => r,
        Err(HttpParseError::PayloadTooLarge) => {
            write_json_response(
                &mut stream,
                413,
                "Payload Too Large",
                &json!({ "ok": false, "error": format!("request body exceeds {MAX_BODY_BYTES} byte limit") }),
            );
            return;
        }
        Err(HttpParseError::Forbidden(msg)) => {
            write_json_response(
                &mut stream,
                403,
                "Forbidden",
                &json!({ "ok": false, "error": msg }),
            );
            return;
        }
        Err(HttpParseError::UnsupportedMediaType(msg)) => {
            write_json_response(
                &mut stream,
                415,
                "Unsupported Media Type",
                &json!({ "ok": false, "error": msg }),
            );
            return;
        }
        Err(HttpParseError::BadRequest(msg)) => {
            write_json_response(
                &mut stream,
                400,
                "Bad Request",
                &json!({ "ok": false, "error": msg }),
            );
            return;
        }
        Err(HttpParseError::Io) => return,
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/ping") => {
            let project_name = shared
                .lock()
                .map(|s| s.project_name.clone())
                .unwrap_or_else(|_| "RoGrid".to_string());
            write_json_response(
                &mut stream,
                200,
                "OK",
                &json!({
                    "ok": true,
                    "projectName": project_name,
                    "version": env!("CARGO_PKG_VERSION"),
                }),
            );
        }

        ("POST", "/v1/world") => {
            let payload: LiveWorldPayload = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "ok": false, "error": format!("invalid world JSON: {e}") }),
                    );
                    return;
                }
            };

            let live_world = match parse_live_world(payload) {
                Ok(w) => w,
                Err(msg) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "ok": false, "error": msg }),
                    );
                    return;
                }
            };

            let service_count = live_world.services.len();
            let tag_count = live_world.tags.len();

            // Serialize disk writes with `rogrid dev` build cycles to avoid file races.
            let _emit_guard = emit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let emit_result = {
                let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                state.live_world = Some(live_world.clone());

                let extra_tags = state.config.project.extra_tags.clone();
                let rogrid_dir = state.project_root.join(".rogrid");
                let stubs_dir = rogrid_dir.join("stubs");

                if let Some(ir) = state.latest_ir.as_mut() {
                    merge_live_world(&mut ir.world, &live_world, &extra_tags);
                    emit_project::emit_sourcemap_json(ir, &rogrid_dir)
                        .and_then(|()| emit_stubs::emit_rogrid_stub(ir, &stubs_dir))
                } else {
                    Ok(())
                }
            };

            match emit_result {
                Ok(()) => {
                    write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        &json!({
                            "ok": true,
                            "services": service_count,
                            "tags": tag_count,
                        }),
                    );
                }
                Err(diag) => {
                    write_json_response(
                        &mut stream,
                        500,
                        "Internal Server Error",
                        &json!({ "ok": false, "error": diag.message }),
                    );
                }
            }
        }

        ("POST", "/v1/logs") => {
            let payload: StudioLogsPayload = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "ok": false, "error": format!("invalid logs JSON: {e}") }),
                    );
                    return;
                }
            };

            if payload.entries.len() > MAX_LOG_ENTRIES_PER_REQUEST {
                write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({
                        "ok": false,
                        "error": format!("log batch exceeds maximum entry count ({MAX_LOG_ENTRIES_PER_REQUEST})")
                    }),
                );
                return;
            }

            // Clone config/IR out of the shared lock before mapping log messages.
            let (config, latest_ir, project_root) = {
                let state = shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    state.config.clone(),
                    state.latest_ir.clone(),
                    state.project_root.clone(),
                )
            };

            let mapped_entries: Vec<(String, String)> = payload
                .entries
                .iter()
                .map(|entry| {
                    let capped = truncate_utf8(&entry.message, MAX_LOG_ENTRY_BYTES);
                    let mapped = map_studio_log_message(
                        capped,
                        &config,
                        latest_ir.as_ref(),
                        Some(&project_root),
                    );
                    (entry.level.to_ascii_lowercase(), mapped)
                })
                .collect();

            for (level, msg) in &mapped_entries {
                log_emitter(level, msg);
            }

            write_json_response(
                &mut stream,
                200,
                "OK",
                &json!({ "ok": true, "received": mapped_entries.len() }),
            );
        }

        (_, "/v1/ping" | "/v1/world" | "/v1/logs") => {
            write_json_response(
                &mut stream,
                405,
                "Method Not Allowed",
                &json!({ "ok": false, "error": "method not allowed" }),
            );
        }

        _ => {
            write_json_response(
                &mut stream,
                404,
                "Not Found",
                &json!({ "ok": false, "error": "not found" }),
            );
        }
    }
}
