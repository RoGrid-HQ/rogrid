use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::assets;
use crate::config::{DEFAULT_MAX_WORLD_NODES, RoGridConfig};
use crate::defaults;
use crate::diagnostics::sanitize_terminal_text;
use crate::emitter::{project as emit_project, stubs as emit_stubs};
use crate::inspector::{
    CompanionLockfile, EndpointIndex, EventQuery, InspectorStore, StateQuery, constant_time_eq,
    generate_session_token, now_unix_ms,
};
use crate::inspector_commands::{
    CommandHub, CommandSubmitError, DevInspectorKeys, SubmitCommandRequest,
};
use crate::ir::{ProjectIR, Realm};
use crate::world::{MAX_WORLD_DEPTH, WorldData, WorldNode};

pub const DEFAULT_COMPANION_PORT: u16 = 34873;
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_WORLD_NODES: usize = DEFAULT_MAX_WORLD_NODES;
pub const MAX_LOG_ENTRIES_PER_REQUEST: usize = 500;
pub const MAX_LOG_ENTRY_BYTES: usize = 16 * 1024;
pub const MAX_CONCURRENT_CONNECTIONS: usize = 12;
pub const MAX_LONG_POLL_CONNECTIONS: usize = 2;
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
    #[serde(default)]
    pub dm: Option<String>,
    pub entries: Vec<StudioLogEntry>,
}

/// Shared state synchronized between the `rogrid dev` build loop and the localhost companion server.
pub struct CompanionSharedState {
    pub project_root: PathBuf,
    pub project_name: String,
    pub config: Arc<RoGridConfig>,
    pub latest_ir: Option<Arc<ProjectIR>>,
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
            config: Arc::new(config),
            latest_ir: latest_ir.map(Arc::new),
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
/// Stops cleanly on `shutdown()` or `Drop` (and removes `.rogrid/companion.json` if still owned).
pub struct CompanionServer {
    local_addr: SocketAddr,
    token: String,
    inspector: Arc<Mutex<InspectorStore>>,
    command_hub: Arc<CommandHub>,
    lockfile_root: Option<PathBuf>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CompanionServer {
    /// Starts the companion server strictly on `127.0.0.1:<port>` with a fresh default
    /// `InspectorStore` and no lockfile (convenient for unit tests).
    pub fn start(
        port: u16,
        shared: Arc<Mutex<CompanionSharedState>>,
        emit_lock: Arc<Mutex<()>>,
        log_emitter: LogEmitter,
    ) -> std::io::Result<Self> {
        let index = shared
            .lock()
            .ok()
            .map(|s| match s.latest_ir.as_ref() {
                Some(ir) => Arc::new(EndpointIndex::from_ir(ir, &s.config, 1)),
                None => Arc::new(EndpointIndex::empty(s.project_name.clone(), 1)),
            })
            .unwrap_or_else(|| Arc::new(EndpointIndex::empty("RoGrid".to_string(), 1)));
        let inspector = Arc::new(Mutex::new(InspectorStore::new(index)));
        Self::start_with_inspector(port, shared, inspector, emit_lock, log_emitter, false)
    }

    /// Starts the companion server strictly on `127.0.0.1:<port>` with an explicit
    /// `InspectorStore`, generating a cryptographic per-run bearer token and optionally
    /// writing `.rogrid/companion.json` after bind succeeds.
    pub fn start_with_inspector(
        port: u16,
        shared: Arc<Mutex<CompanionSharedState>>,
        inspector: Arc<Mutex<InspectorStore>>,
        emit_lock: Arc<Mutex<()>>,
        log_emitter: LogEmitter,
        write_lockfile: bool,
    ) -> std::io::Result<Self> {
        Self::start_with_inspector_options(
            port,
            shared,
            inspector,
            emit_lock,
            log_emitter,
            write_lockfile,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_inspector_options(
        port: u16,
        shared: Arc<Mutex<CompanionSharedState>>,
        inspector: Arc<Mutex<InspectorStore>>,
        emit_lock: Arc<Mutex<()>>,
        log_emitter: LogEmitter,
        write_lockfile: bool,
        read_only: bool,
        dev_keys: Option<DevInspectorKeys>,
    ) -> std::io::Result<Self> {
        let token = generate_session_token().map_err(std::io::Error::other)?;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let listener = TcpListener::bind(addr)?;
        let local_addr = listener.local_addr()?;

        let lockfile_root = if write_lockfile {
            if let Ok(s) = shared.lock() {
                let lock = CompanionLockfile {
                    pid: std::process::id(),
                    port: local_addr.port(),
                    token: token.clone(),
                    project_name: s.project_name.clone(),
                    started_at: now_unix_ms(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                };
                if lock.write(&s.project_root).is_ok() {
                    Some(s.project_root.clone())
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let running = Arc::new(AtomicBool::new(true));
        let running_thread = Arc::clone(&running);
        let active_workers = Arc::new(AtomicUsize::new(0));
        let active_long_polls = Arc::new(AtomicUsize::new(0));
        let bound_port = local_addr.port();
        if let Ok(mut st) = inspector.lock() {
            st.set_read_only(read_only);
        }
        let inspector_thread = Arc::clone(&inspector);
        let command_hub = Arc::new(CommandHub::new(read_only, dev_keys));
        let hub_thread = Arc::clone(&command_hub);
        let token_arc = Arc::new(token.clone());

        let thread = thread::Builder::new()
            .name("rogrid-companion".to_string())
            .spawn(move || {
                while running_thread.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _peer)) => {
                            if !running_thread.load(Ordering::SeqCst) {
                                break;
                            }
                            if try_acquire_worker(&active_workers) {
                                let shared_ref = Arc::clone(&shared);
                                let inspector_ref = Arc::clone(&inspector_thread);
                                let hub_ref = Arc::clone(&hub_thread);
                                let token_ref = Arc::clone(&token_arc);
                                let emit_ref = Arc::clone(&emit_lock);
                                let log_ref = Arc::clone(&log_emitter);
                                let workers_ref = Arc::clone(&active_workers);
                                let lp_ref = Arc::clone(&active_long_polls);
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
                                            &token_ref,
                                            &shared_ref,
                                            &inspector_ref,
                                            &hub_ref,
                                            &lp_ref,
                                            &emit_ref,
                                            &log_ref,
                                        );
                                    });
                                if spawned.is_err() {
                                    active_workers.fetch_sub(1, Ordering::AcqRel);
                                }
                            } else {
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                                write_json_response(
                                    &mut stream,
                                    503,
                                    "Service Unavailable",
                                    &json!({ "ok": false, "error": "companion server busy" }),
                                );
                            }
                        }
                        Err(_) => {
                            if !running_thread.load(Ordering::SeqCst) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })?;

        Ok(Self {
            local_addr,
            token,
            inspector,
            command_hub,
            lockfile_root,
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

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn inspector_url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/inspector#t={}",
            self.port(),
            self.token
        )
    }

    pub fn inspector(&self) -> Arc<Mutex<InspectorStore>> {
        Arc::clone(&self.inspector)
    }

    pub fn command_hub(&self) -> Arc<CommandHub> {
        Arc::clone(&self.command_hub)
    }

    pub fn shutdown(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        self.command_hub.shutdown();
        if let Some(handle) = self.thread.take() {
            // Wake blocking `accept()` immediately via a brief loopback connect.
            let _ = TcpStream::connect_timeout(&self.local_addr, Duration::from_millis(200));
            let _ = handle.join();
        }
        if let Some(root) = self.lockfile_root.take() {
            CompanionLockfile::remove_if_owned(&root, &self.token);
        }
    }
}

impl Drop for CompanionServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Validates and converts an incoming Studio live world payload into `WorldData`,
/// enforcing the `MAX_WORLD_DEPTH` (64) and default node limits.
pub fn parse_live_world(payload: LiveWorldPayload) -> Result<WorldData, String> {
    parse_live_world_with_limit(payload, MAX_WORLD_NODES)
}

/// Validates and converts an incoming Studio live world payload into `WorldData`
/// using the project's configured `world.max_nodes` limit.
pub fn parse_live_world_with_limit(
    payload: LiveWorldPayload,
    max_world_nodes: usize,
) -> Result<WorldData, String> {
    let mut node_count = 0usize;
    let mut services = Vec::with_capacity(payload.services.len());
    for svc in payload.services {
        services.push(convert_live_node(svc, 1, &mut node_count, max_world_nodes)?);
    }

    let mut tag_set: BTreeSet<String> = BTreeSet::new();
    for raw_tag in payload.tags {
        let trimmed = raw_tag.trim();
        if !trimmed.is_empty() {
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
    max_world_nodes: usize,
) -> Result<WorldNode, String> {
    if depth > MAX_WORLD_DEPTH {
        return Err(format!(
            "live world snapshot exceeds maximum nesting depth ({MAX_WORLD_DEPTH})"
        ));
    }
    *node_count += 1;
    if *node_count > max_world_nodes {
        return Err(format!(
            "live world snapshot exceeds maximum node count ({max_world_nodes})"
        ));
    }

    let mut children = Vec::with_capacity(node.children.len());
    for child in node.children {
        children.push(convert_live_node(
            child,
            depth + 1,
            node_count,
            max_world_nodes,
        )?);
    }

    Ok(WorldNode {
        name: node.name,
        class_name: node.class_name,
        children,
    })
}

/// Merges a live Studio `WorldData` snapshot into a project's `WorldData`, combining live tags
/// with any configured `project.extra_tags`.
pub fn merge_live_world(base: &mut WorldData, live: &WorldData, extra_tags: &[String]) {
    base.services = live.services.clone();
    base.warnings.clear();

    let mut tag_set: BTreeSet<String> = BTreeSet::new();
    for tag in &live.tags {
        let trimmed = tag.trim();
        if !trimmed.is_empty() {
            tag_set.insert(trimmed.to_string());
        }
    }
    for extra in extra_tags {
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
    map_studio_log_message_inner(raw_message, config, ir, None, project_root)
}

pub(crate) fn map_studio_log_message_with_init_set(
    raw_message: &str,
    config: &RoGridConfig,
    init_modules: Option<&HashSet<(Realm, String)>>,
    project_root: Option<&Path>,
) -> String {
    map_studio_log_message_inner(raw_message, config, None, init_modules, project_root)
}

fn map_studio_log_message_inner(
    raw_message: &str,
    config: &RoGridConfig,
    ir: Option<&ProjectIR>,
    init_modules: Option<&HashSet<(Realm, String)>>,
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
            let mapped =
                format_source_path(realm, &mod_path, config, ir, init_modules, project_root);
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

pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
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
    init_modules: Option<&HashSet<(Realm, String)>>,
    project_root: Option<&Path>,
) -> String {
    let base_rel = match realm {
        Realm::Server => config.paths.server.trim_end_matches('/'),
        Realm::Client => config.paths.client.trim_end_matches('/'),
        Realm::Shared => config.paths.shared.trim_end_matches('/'),
    };

    let is_init = if let Some(init_set) = init_modules {
        init_set.contains(&(realm, module_path.to_string()))
    } else if let Some(project_ir) = ir {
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
    query: String,
    origin: Option<String>,
    authorization: Option<String>,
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

fn is_allowed_same_origin(origin: &str, expected_port: u16) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    if o == "null" {
        return false;
    }
    o == format!("http://127.0.0.1:{expected_port}")
        || o == format!("http://localhost:{expected_port}")
}

fn try_acquire_bounded(counter: &AtomicUsize, limit: usize) -> bool {
    let mut current = counter.load(Ordering::Acquire);
    while current < limit {
        match counter.compare_exchange_weak(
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
    let (path_str, query_str) = raw_target.split_once('?').unwrap_or((raw_target, ""));
    let path = path_str.to_string();
    let query = query_str.to_string();

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    let mut host_header: Option<String> = None;
    let mut origin_header: Option<String> = None;
    let mut duplicate_origin = false;
    let mut forbidden_fetch_site = false;
    let mut content_type: Option<String> = None;
    let mut authorization: Option<String> = None;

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
                    if origin_header.is_some() {
                        duplicate_origin = true;
                    } else {
                        origin_header = Some(val_trimmed.to_string());
                    }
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
                "authorization" => {
                    authorization = Some(val_trimmed.to_string());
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
    if duplicate_origin || forbidden_fetch_site {
        return Err(HttpParseError::Forbidden(
            "cross-origin requests are not allowed",
        ));
    }
    if let Some(ref origin) = origin_header {
        let is_inspect_api = path.starts_with("/v1/inspect/");
        if !is_inspect_api || !is_allowed_same_origin(origin, expected_port) {
            return Err(HttpParseError::Forbidden(
                "cross-origin requests are not allowed",
            ));
        }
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

    Ok(ParsedRequest {
        method,
        path,
        query,
        origin: origin_header,
        authorization,
        body,
    })
}

fn parse_query_params(raw_query: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in raw_query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        let k = percent_decode(raw_k);
        let v = percent_decode(raw_v);
        if !k.is_empty() {
            map.insert(k, v);
        }
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn has_valid_bearer_token(auth_header: Option<&str>, expected_token: &str) -> bool {
    let Some(header) = auth_header else {
        return false;
    };
    let Some(provided) = header
        .strip_prefix("Bearer ")
        .or_else(|| header.strip_prefix("bearer "))
    else {
        return false;
    };
    constant_time_eq(provided.trim().as_bytes(), expected_token.as_bytes())
}

fn write_json_bytes_response(
    stream: &mut TcpStream,
    status_code: u16,
    reason: &str,
    payload: &[u8],
) {
    let headers = format!(
        "HTTP/1.1 {status_code} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(headers.as_bytes());
    let _ = stream.write_all(payload);
    let _ = stream.flush();
}

fn write_json_response<T: Serialize>(
    stream: &mut TcpStream,
    status_code: u16,
    reason: &str,
    body: &T,
) {
    let payload = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    write_json_bytes_response(stream, status_code, reason, &payload);
}

fn write_asset_response(
    stream: &mut TcpStream,
    content_type: &str,
    extra_headers: &str,
    body: &str,
) {
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nCache-Control: no-store\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(headers.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn write_method_not_allowed(stream: &mut TcpStream) {
    write_json_response(
        stream,
        405,
        "Method Not Allowed",
        &json!({ "ok": false, "error": "method not allowed" }),
    );
}

#[allow(clippy::too_many_arguments)]
fn handle_connection(
    mut stream: TcpStream,
    expected_port: u16,
    session_token: &str,
    shared: &Arc<Mutex<CompanionSharedState>>,
    inspector: &Arc<Mutex<InspectorStore>>,
    command_hub: &Arc<CommandHub>,
    active_long_polls: &Arc<AtomicUsize>,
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

    match req.path.as_str() {
        "/v1/ping" => {
            if req.method != "GET" {
                write_method_not_allowed(&mut stream);
                return;
            }
            let (project_name, world_max_nodes, synced_services) = shared
                .lock()
                .map(|s| {
                    let services: Vec<String> = match &s.config.world.services {
                        Some(custom) => custom.iter().map(|v| v.trim().to_string()).collect(),
                        None => defaults::get().world.live_synced_services.clone(),
                    };
                    (s.project_name.clone(), s.config.world.max_nodes, services)
                })
                .unwrap_or_else(|_| {
                    (
                        "RoGrid".to_string(),
                        MAX_WORLD_NODES,
                        defaults::get().world.live_synced_services.clone(),
                    )
                });
            write_json_response(
                &mut stream,
                200,
                "OK",
                &json!({
                    "ok": true,
                    "projectName": project_name,
                    "version": env!("CARGO_PKG_VERSION"),
                    "worldMaxNodes": world_max_nodes,
                    "syncedServices": synced_services,
                }),
            );
        }

        "/v1/world" => {
            if req.method != "POST" {
                write_method_not_allowed(&mut stream);
                return;
            }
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

            let max_world_nodes = shared
                .lock()
                .map(|s| s.config.world.max_nodes)
                .unwrap_or(MAX_WORLD_NODES);
            let live_world = match parse_live_world_with_limit(payload, max_world_nodes) {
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

                if let Some(ir_arc) = state.latest_ir.as_mut() {
                    let ir = Arc::make_mut(ir_arc);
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

        "/v1/logs" => {
            if req.method != "POST" {
                write_method_not_allowed(&mut stream);
                return;
            }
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

            let (config, latest_ir, project_root) = {
                let state = shared.lock().unwrap_or_else(|e| e.into_inner());
                (
                    Arc::clone(&state.config),
                    state.latest_ir.as_ref().map(Arc::clone),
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
                        latest_ir.as_deref(),
                        Some(&project_root),
                    );
                    (entry.level.to_ascii_lowercase(), mapped)
                })
                .collect();

            let accepted_entries = if let Ok(mut store) = inspector.lock() {
                store.record_standalone_logs_with_dm(&mapped_entries, payload.dm.as_deref())
            } else {
                mapped_entries
            };

            for (level, msg) in &accepted_entries {
                log_emitter(level, msg);
            }

            write_json_response(
                &mut stream,
                200,
                "OK",
                &json!({ "ok": true, "received": accepted_entries.len() }),
            );
        }

        "/v1/telemetry" => {
            if req.method != "POST" {
                write_method_not_allowed(&mut stream);
                return;
            }
            let payload: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "ok": false, "error": format!("invalid telemetry JSON: {e}") }),
                    );
                    return;
                }
            };

            let (config, project_root) = {
                let state = shared.lock().unwrap_or_else(|e| e.into_inner());
                (Arc::clone(&state.config), state.project_root.clone())
            };

            let ingest_res = {
                let mut store = inspector.lock().unwrap_or_else(|e| e.into_inner());
                store.ingest_telemetry(payload, &config, Some(&project_root))
            };

            match ingest_res {
                Ok(outcome) => {
                    for (level, msg) in &outcome.mapped_logs {
                        log_emitter(level, msg);
                    }
                    write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        &json!({
                            "ok": true,
                            "events": outcome.accepted_events,
                            "rejectedEvents": outcome.rejected_events,
                            "mutations": outcome.accepted_mutations,
                            "logs": outcome.accepted_logs,
                        }),
                    );
                }
                Err(msg) => {
                    let status = if msg.contains("project mismatch") {
                        (409, "Conflict")
                    } else {
                        (400, "Bad Request")
                    };
                    write_json_response(
                        &mut stream,
                        status.0,
                        status.1,
                        &json!({ "ok": false, "error": msg }),
                    );
                }
            }
        }

        "/v1/commands" => {
            if req.method != "POST" {
                write_method_not_allowed(&mut stream);
                return;
            }
            if req.origin.is_some() {
                write_json_response(
                    &mut stream,
                    403,
                    "Forbidden",
                    &json!({ "ok": false, "error": "Origin header not allowed on plugin routes" }),
                );
                return;
            }
            let payload: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "ok": false, "error": format!("invalid commands poll JSON: {e}") }),
                    );
                    return;
                }
            };
            let poll_key = payload.get("pollKey").and_then(Value::as_str);
            let session_id = payload
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let build_id = payload.get("buildId").and_then(Value::as_u64).unwrap_or(0);
            let wait_ms = payload
                .get("waitMs")
                .and_then(Value::as_u64)
                .unwrap_or(2_500);
            let expected_proj = shared
                .lock()
                .map(|s| s.project_name.clone())
                .unwrap_or_default();
            if let Some(proj) = payload.get("projectName").and_then(Value::as_str)
                && !proj.is_empty()
                && !expected_proj.is_empty()
                && proj != expected_proj
            {
                write_json_response(
                    &mut stream,
                    409,
                    "Conflict",
                    &json!({ "ok": false, "error": format!("project mismatch: expected '{expected_proj}', got '{proj}'") }),
                );
                return;
            }

            if !try_acquire_bounded(active_long_polls, MAX_LONG_POLL_CONNECTIONS) {
                write_json_response(
                    &mut stream,
                    429,
                    "Too Many Requests",
                    &json!({ "ok": false, "error": "too many concurrent command pollers" }),
                );
                return;
            }
            struct LongPollGuard<'a>(&'a AtomicUsize);
            impl Drop for LongPollGuard<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _lp_guard = LongPollGuard(active_long_polls);

            let req_revision = payload
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            let resolved_revision: String = if !req_revision.is_empty() {
                req_revision.to_string()
            } else if !session_id.is_empty() {
                inspector
                    .lock()
                    .ok()
                    .and_then(|st| st.session_revision(session_id))
                    .unwrap_or_default()
            } else {
                String::new()
            };

            match command_hub.poll_commands(
                poll_key,
                session_id,
                build_id,
                &resolved_revision,
                wait_ms,
            ) {
                Ok(commands) => {
                    write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        &json!({ "ok": true, "commands": commands }),
                    );
                }
                Err(msg) => {
                    write_json_response(
                        &mut stream,
                        403,
                        "Forbidden",
                        &json!({ "ok": false, "error": msg }),
                    );
                }
            }
        }

        "/v1/commands/result" => {
            if req.method != "POST" {
                write_method_not_allowed(&mut stream);
                return;
            }
            if req.origin.is_some() {
                write_json_response(
                    &mut stream,
                    403,
                    "Forbidden",
                    &json!({ "ok": false, "error": "Origin header not allowed on plugin routes" }),
                );
                return;
            }
            let payload: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "ok": false, "error": format!("invalid command result JSON: {e}") }),
                    );
                    return;
                }
            };
            let poll_key = payload.get("pollKey").and_then(Value::as_str);
            let Some(id) = payload.get("id").and_then(Value::as_str) else {
                write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "ok": false, "error": "missing command `id`" }),
                );
                return;
            };
            let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let result = payload.get("result").cloned();
            if let Some(ref res_val) = result
                && serde_json::to_vec(res_val).map(|b| b.len()).unwrap_or(0) > 256 * 1024
            {
                write_json_response(
                    &mut stream,
                    413,
                    "Payload Too Large",
                    &json!({ "ok": false, "error": "command result exceeds 256 KiB limit" }),
                );
                return;
            }
            let error = payload
                .get("error")
                .and_then(Value::as_str)
                .map(|s| truncate_utf8(s, 4096).to_string());
            match command_hub.complete_command(poll_key, id, ok, result, error) {
                Ok(found) => {
                    write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        &json!({ "ok": true, "recorded": found }),
                    );
                }
                Err(msg) => {
                    write_json_response(
                        &mut stream,
                        403,
                        "Forbidden",
                        &json!({ "ok": false, "error": msg }),
                    );
                }
            }
        }

        "/v1/inspect/command" => {
            if req.method != "POST" {
                write_method_not_allowed(&mut stream);
                return;
            }
            if !has_valid_bearer_token(req.authorization.as_deref(), session_token) {
                write_json_response(
                    &mut stream,
                    401,
                    "Unauthorized",
                    &json!({ "ok": false, "error": "missing or invalid bearer token" }),
                );
                return;
            }
            let submit_req: SubmitCommandRequest = match serde_json::from_slice(&req.body) {
                Ok(r) => r,
                Err(e) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "ok": false, "error": format!("invalid command JSON: {e}") }),
                    );
                    return;
                }
            };
            let index = {
                let store = inspector.lock().unwrap_or_else(|e| e.into_inner());
                store.index()
            };
            match command_hub.submit_command(submit_req, &index) {
                Ok((id, summary)) => {
                    log_emitter("info", &format!("[Inspector] {summary}"));
                    write_json_response(
                        &mut stream,
                        202,
                        "Accepted",
                        &json!({ "ok": true, "id": id, "status": "pending" }),
                    );
                }
                Err(CommandSubmitError::ReadOnly(msg)) => {
                    write_json_response(
                        &mut stream,
                        403,
                        "Forbidden",
                        &json!({ "ok": false, "error": msg }),
                    );
                }
                Err(
                    CommandSubmitError::NoLiveSession(msg) | CommandSubmitError::StaleBuild(msg),
                ) => {
                    write_json_response(
                        &mut stream,
                        409,
                        "Conflict",
                        &json!({ "ok": false, "error": msg }),
                    );
                }
                Err(CommandSubmitError::QueueFull(msg)) => {
                    write_json_response(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        &json!({ "ok": false, "error": msg }),
                    );
                }
                Err(CommandSubmitError::BadRequest(msg)) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "ok": false, "error": msg }),
                    );
                }
            }
        }

        path if path.starts_with("/v1/inspect/command/") => {
            if req.method != "GET" {
                write_method_not_allowed(&mut stream);
                return;
            }
            if !has_valid_bearer_token(req.authorization.as_deref(), session_token) {
                write_json_response(
                    &mut stream,
                    401,
                    "Unauthorized",
                    &json!({ "ok": false, "error": "missing or invalid bearer token" }),
                );
                return;
            }
            let cmd_id = &path["/v1/inspect/command/".len()..];
            match command_hub.get_command_status(cmd_id) {
                Some(st) => write_json_response(&mut stream, 200, "OK", &st),
                None => write_json_response(
                    &mut stream,
                    404,
                    "Not Found",
                    &json!({ "ok": false, "error": format!("unknown command `{cmd_id}`") }),
                ),
            }
        }

        "/inspector" | "/inspector/" => {
            if req.method != "GET" {
                write_method_not_allowed(&mut stream);
                return;
            }
            let html = assets::inspector_html();
            write_asset_response(
                &mut stream,
                "text/html; charset=utf-8",
                "Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'\r\n",
                html.as_ref(),
            );
        }

        "/inspector/app.css" => {
            if req.method != "GET" {
                write_method_not_allowed(&mut stream);
                return;
            }
            let css = assets::inspector_css();
            write_asset_response(&mut stream, "text/css; charset=utf-8", "", css.as_ref());
        }

        "/inspector/app.js" => {
            if req.method != "GET" {
                write_method_not_allowed(&mut stream);
                return;
            }
            let js = assets::inspector_js();
            write_asset_response(
                &mut stream,
                "application/javascript; charset=utf-8",
                "",
                js.as_ref(),
            );
        }

        "/v1/inspect/ping"
        | "/v1/inspect/events"
        | "/v1/inspect/state"
        | "/v1/inspect/endpoints"
        | "/v1/inspect/summary"
        | "/v1/inspect/logs" => {
            if req.method != "GET" {
                write_method_not_allowed(&mut stream);
                return;
            }
            if !has_valid_bearer_token(req.authorization.as_deref(), session_token) {
                write_json_response(
                    &mut stream,
                    401,
                    "Unauthorized",
                    &json!({ "ok": false, "error": "missing or invalid bearer token" }),
                );
                return;
            }
            let params = parse_query_params(&req.query);
            let session_id = params.get("session").cloned();

            let body_bytes = {
                let store = inspector.lock().unwrap_or_else(|e| e.into_inner());
                match req.path.as_str() {
                    "/v1/inspect/ping" => {
                        let idx = store.index();
                        serde_json::to_vec(&json!({
                            "ok": true,
                            "projectName": idx.project_name,
                            "latestBuildId": idx.latest_build_id,
                            "version": env!("CARGO_PKG_VERSION"),
                            "readOnly": command_hub.is_read_only(),
                            "livePoller": command_hub.has_live_poller(),
                            "pollerSessionId": command_hub.poller_session_id(),
                        }))
                        .unwrap_or_else(|_| b"{}".to_vec())
                    }
                    "/v1/inspect/events" => {
                        if let Some(seq_num) = params.get("seq").and_then(|s| s.parse::<u64>().ok())
                        {
                            match store.query_event_by_seq_json(session_id.as_deref(), seq_num) {
                                Some(bytes) => bytes,
                                None => serde_json::to_vec(&json!({
                                    "ok": false,
                                    "error": format!("event #{seq_num} not found in session")
                                }))
                                .unwrap_or_else(|_| b"{}".to_vec()),
                            }
                        } else {
                            let q = EventQuery {
                                session_id,
                                since: params
                                    .get("since")
                                    .and_then(|s| s.parse::<u64>().ok())
                                    .unwrap_or(0),
                                limit: params
                                    .get("limit")
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .unwrap_or(0),
                                endpoint: params.get("endpoint").cloned(),
                                player: params.get("player").cloned(),
                                outcome: params.get("outcome").cloned(),
                                kind: params.get("kind").cloned(),
                                failures_only: params
                                    .get("failures")
                                    .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
                            };
                            store.query_events_json(&q)
                        }
                    }
                    "/v1/inspect/state" => {
                        let q = StateQuery {
                            session_id,
                            store: params.get("store").or_else(|| params.get("key")).cloned(),
                            player: params.get("player").cloned(),
                        };
                        store.query_state_json(&q)
                    }
                    "/v1/inspect/endpoints" => {
                        let unused_only = params
                            .get("unused")
                            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                        store.query_endpoints_json(session_id.as_deref(), unused_only)
                    }
                    "/v1/inspect/summary" => store.query_summary_json(session_id.as_deref()),
                    "/v1/inspect/logs" => {
                        let level = params.get("level").map(String::as_str);
                        let limit = params
                            .get("limit")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(100);
                        store.query_logs_json(session_id.as_deref(), level, limit)
                    }
                    _ => unreachable!(),
                }
            };
            write_json_bytes_response(&mut stream, 200, "OK", &body_bytes);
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
