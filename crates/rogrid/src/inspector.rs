use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::companion::map_studio_log_message;
use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;
use crate::ir::{ProjectIR, Realm};

pub const COMPANION_LOCKFILE_REL: &str = ".rogrid/companion.json";
const MAX_RETAINED_SESSIONS: usize = 16;
const MAX_GENERAL_EVENTS: usize = 20_000;
const MAX_GENERAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_FAILURE_EVENTS: usize = 1_024;
const MAX_FAILURE_BYTES: usize = 8 * 1024 * 1024;
const MAX_MUTATIONS: usize = 512;
const MAX_LOGS: usize = 2_000;
const MAX_EVENTS_PER_BATCH: usize = 1_000;
const MAX_MUTATIONS_PER_BATCH: usize = 256;
const DEFAULT_QUERY_LIMIT: usize = 200;
const MAX_QUERY_LIMIT: usize = 1_000;

/// Generates a 256-bit cryptographic random hex token using OS entropy (`getrandom`).
pub fn generate_session_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("failed to generate random token: {e}"))?;
    let mut hex = String::with_capacity(64);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

/// Constant-time comparison for bearer tokens.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionLockfile {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub project_name: String,
    pub started_at: u64,
    pub version: String,
}

impl CompanionLockfile {
    pub fn path(project_root: &Path) -> PathBuf {
        project_root.join(".rogrid").join("companion.json")
    }

    pub fn write(&self, project_root: &Path) -> Result<PathBuf, Diagnostic> {
        let dest = Self::path(project_root);
        let json = serde_json::to_string_pretty(self).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("failed to serialize companion lockfile: {e}"),
            )
        })?;
        fs_util::safe_write_file(project_root, &dest, format!("{json}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
        }
        Ok(dest)
    }

    pub fn read(project_root: &Path) -> Option<Self> {
        let dest = Self::path(project_root);
        let meta = fs::symlink_metadata(&dest).ok()?;
        if fs_util::is_symlink_or_reparse(&meta) || !meta.is_file() {
            return None;
        }
        let raw = fs::read_to_string(&dest).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// Removes `.rogrid/companion.json` ONLY if its stored token still matches `expected_token`.
    pub fn remove_if_owned(project_root: &Path, expected_token: &str) {
        if let Some(current) = Self::read(project_root)
            && constant_time_eq(current.token.as_bytes(), expected_token.as_bytes())
        {
            let _ = fs_util::safe_remove_file(project_root, &Self::path(project_root));
        }
    }
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredParamInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredEndpointInfo {
    pub key: String,
    pub module: String,
    pub name: String,
    pub kind: String,
    pub direction: String,
    pub src: String,
    pub params: Vec<DeclaredParamInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredStateInfo {
    pub key: String,
    pub module: String,
    pub name: String,
    pub scope: String,
    pub src: String,
    #[serde(rename = "type")]
    pub ty: String,
}

/// Precomputed immutable index of declared endpoints and states rebuilt once per dev build.
#[derive(Debug, Clone)]
pub struct EndpointIndex {
    pub project_name: String,
    pub latest_build_id: u64,
    pub latest_revision: String,
    pub endpoints: BTreeMap<String, DeclaredEndpointInfo>,
    pub states: BTreeMap<String, DeclaredStateInfo>,
}

impl EndpointIndex {
    pub fn from_ir(ir: &ProjectIR, config: &RoGridConfig, build_id: u64) -> Self {
        let mut endpoints = BTreeMap::new();
        let mut states = BTreeMap::new();

        for m in &ir.modules {
            let rel_src = rel_source_path(
                &ir.project_root,
                &m.source_file,
                config,
                m.realm,
                &m.module_path,
                m.is_init,
            );

            for ep in &m.endpoints {
                let key = format!("{}::{}", m.module_path, ep.name);
                let direction = match m.realm {
                    Realm::Server => "c2s",
                    Realm::Client => "s2c",
                    Realm::Shared => "c2s",
                };
                let params = ep
                    .params
                    .iter()
                    .map(|p| DeclaredParamInfo {
                        name: p.name.clone(),
                        ty: p.display_type.clone(),
                    })
                    .collect();
                endpoints.insert(
                    key.clone(),
                    DeclaredEndpointInfo {
                        key,
                        module: m.module_path.clone(),
                        name: ep.name.clone(),
                        kind: ep.kind.as_str().to_string(),
                        direction: direction.to_string(),
                        src: format!("{rel_src}:{}", ep.line),
                        params,
                        return_type: ep.return_display_type.clone(),
                    },
                );
            }

            for st in &m.states {
                let key = format!("{}::{}", m.module_path, st.name);
                let scope = match st.kind {
                    crate::ir::StateKind::Global => "global",
                    crate::ir::StateKind::Player => "player",
                };
                states.insert(
                    key.clone(),
                    DeclaredStateInfo {
                        key,
                        module: m.module_path.clone(),
                        name: st.name.clone(),
                        scope: scope.to_string(),
                        src: format!("{rel_src}:{}", st.line),
                        ty: st.display_type.clone(),
                    },
                );
            }
        }

        Self {
            project_name: ir.project_name.clone(),
            latest_build_id: build_id,
            latest_revision: ir.revision.clone(),
            endpoints,
            states,
        }
    }

    pub fn empty(project_name: String, build_id: u64) -> Self {
        Self {
            project_name,
            latest_build_id: build_id,
            latest_revision: String::new(),
            endpoints: BTreeMap::new(),
            states: BTreeMap::new(),
        }
    }
}

fn rel_source_path(
    project_root: &Path,
    source_file: &Path,
    config: &RoGridConfig,
    realm: Realm,
    module_path: &str,
    is_init: bool,
) -> String {
    if let Ok(rel) = source_file.strip_prefix(project_root) {
        return fs_util::to_posix(rel);
    }
    let base = match realm {
        Realm::Server => config.paths.server.trim_end_matches('/'),
        Realm::Client => config.paths.client.trim_end_matches('/'),
        Realm::Shared => config.paths.shared.trim_end_matches('/'),
    };
    if is_init {
        format!("{base}/{module_path}/init.luau")
    } else {
        format!("{base}/{module_path}.luau")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerRef {
    pub name: String,
    #[serde(default)]
    pub user_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStepRecord {
    pub index: u32,
    pub label: String,
    pub outcome: String,
    #[serde(default)]
    pub duration_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectorEvent {
    pub seq: u64,
    pub received_at: u64,
    pub t: f64,
    pub direction: String,
    pub module: String,
    pub name: String,
    pub endpoint: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<PlayerRef>,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub duration_ms: f64,
    pub approx_bytes: u64,
    pub size_warn: bool,
    pub aggregated: bool,
    pub count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sum_ms: Option<f64>,
    pub args: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<CheckStepRecord>>,
    #[serde(skip)]
    pub est_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateDiffRecord {
    pub path: String,
    pub old: Value,
    pub new: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateMutationRecord {
    pub seq: u64,
    pub received_at: u64,
    pub t: f64,
    pub scope: String,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<PlayerRef>,
    pub diffs: Vec<StateDiffRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HydratedPlayerInfo {
    pub name: String,
    #[serde(default)]
    pub user_id: i64,
    #[serde(default)]
    pub hydrated_at: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateSnapshotEntry {
    pub value: Value,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerStateSnapshotEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<PlayerRef>,
    pub value: Value,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectorLogEntry {
    pub seq: u64,
    pub received_at: u64,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct EndpointRuntimeStats {
    pub calls: u64,
    pub rejections: u64,
    pub invalid: u64,
    pub errors: u64,
    pub size_warnings: u64,
    pub max_duration_ms: f64,
    pub sum_duration_ms: f64,
    pub last_seen_ms: u64,
}

#[derive(Debug)]
struct InspectorSession {
    session_id: String,
    dm: String,
    build_id: u64,
    revision: String,
    started_at: u64,
    last_seen: u64,
    ended_at: Option<u64>,
    dropped_in_runtime: u64,
    dropped_in_store: u64,
    next_seq: u64,
    oldest_seq: u64,
    events: VecDeque<InspectorEvent>,
    events_bytes: usize,
    failure_events: VecDeque<InspectorEvent>,
    failure_bytes: usize,
    mutations: VecDeque<StateMutationRecord>,
    logs: VecDeque<InspectorLogEntry>,
    global_states: BTreeMap<String, StateSnapshotEntry>,
    player_states: BTreeMap<String, BTreeMap<String, PlayerStateSnapshotEntry>>,
    hydrated_players: Vec<HydratedPlayerInfo>,
    endpoint_stats: BTreeMap<String, EndpointRuntimeStats>,
}

impl InspectorSession {
    fn new(session_id: String, dm: String, build_id: u64, revision: String, now: u64) -> Self {
        Self {
            session_id,
            dm,
            build_id,
            revision,
            started_at: now,
            last_seen: now,
            ended_at: None,
            dropped_in_runtime: 0,
            dropped_in_store: 0,
            next_seq: 0,
            oldest_seq: 0,
            events: VecDeque::new(),
            events_bytes: 0,
            failure_events: VecDeque::new(),
            failure_bytes: 0,
            mutations: VecDeque::new(),
            logs: VecDeque::new(),
            global_states: BTreeMap::new(),
            player_states: BTreeMap::new(),
            hydrated_players: Vec::new(),
            endpoint_stats: BTreeMap::new(),
        }
    }

    fn summary_meta(&self) -> Value {
        json!({
            "sessionId": self.session_id,
            "dm": self.dm,
            "buildId": self.build_id,
            "revision": self.revision,
            "startedAt": self.started_at,
            "lastSeen": self.last_seen,
            "endedAt": self.ended_at,
            "live": self.ended_at.is_none(),
            "eventCount": self.events.len(),
            "failureCount": self.failure_events.len(),
        })
    }

    fn push_event(&mut self, mut ev: InspectorEvent) {
        self.next_seq += 1;
        ev.seq = self.next_seq;

        let stats = self.endpoint_stats.entry(ev.endpoint.clone()).or_default();
        let weight = ev.count.max(1);
        stats.calls = stats.calls.saturating_add(weight);
        match ev.outcome.as_str() {
            "rejected" => stats.rejections = stats.rejections.saturating_add(weight),
            "invalid" => stats.invalid = stats.invalid.saturating_add(weight),
            "error" => stats.errors = stats.errors.saturating_add(weight),
            _ => {}
        }
        if ev.size_warn {
            stats.size_warnings = stats.size_warnings.saturating_add(weight);
        }
        let peak = ev.max_ms.unwrap_or(ev.duration_ms);
        if peak > stats.max_duration_ms {
            stats.max_duration_ms = peak;
        }
        stats.sum_duration_ms += ev.sum_ms.unwrap_or(ev.duration_ms);
        stats.last_seen_ms = ev.received_at;

        let is_failure = ev.outcome != "ok" || ev.size_warn;
        if is_failure {
            let bytes = ev.est_bytes;
            while self.failure_events.len() >= MAX_FAILURE_EVENTS
                || (self.failure_bytes + bytes > MAX_FAILURE_BYTES
                    && !self.failure_events.is_empty())
            {
                if let Some(old) = self.failure_events.pop_front() {
                    self.failure_bytes = self.failure_bytes.saturating_sub(old.est_bytes);
                }
            }
            self.failure_bytes += bytes;
            self.failure_events.push_back(ev.clone());
        }

        let bytes = ev.est_bytes;
        while self.events.len() >= MAX_GENERAL_EVENTS
            || (self.events_bytes + bytes > MAX_GENERAL_BYTES && !self.events.is_empty())
        {
            if let Some(old) = self.events.pop_front() {
                self.events_bytes = self.events_bytes.saturating_sub(old.est_bytes);
                self.dropped_in_store += 1;
            }
        }
        self.events_bytes += bytes;
        self.events.push_back(ev);
        if let Some(first) = self.events.front() {
            self.oldest_seq = first.seq;
        }
    }

    fn push_mutation(&mut self, mut mut_rec: StateMutationRecord) {
        self.next_seq += 1;
        mut_rec.seq = self.next_seq;
        while self.mutations.len() >= MAX_MUTATIONS {
            self.mutations.pop_front();
        }
        self.mutations.push_back(mut_rec);
    }

    fn push_log(&mut self, level: String, message: String, now: u64) {
        self.next_seq += 1;
        while self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(InspectorLogEntry {
            seq: self.next_seq,
            received_at: now,
            level,
            message,
        });
    }
}

#[derive(Debug, Default)]
pub struct EventQuery {
    pub session_id: Option<String>,
    pub since: u64,
    pub limit: usize,
    pub endpoint: Option<String>,
    pub player: Option<String>,
    pub outcome: Option<String>,
    pub kind: Option<String>,
    pub failures_only: bool,
}

#[derive(Debug, Default)]
pub struct StateQuery {
    pub session_id: Option<String>,
    pub store: Option<String>,
    pub player: Option<String>,
}

#[derive(Debug)]
pub struct IngestOutcome {
    pub accepted_events: usize,
    pub rejected_events: usize,
    pub accepted_mutations: usize,
    pub accepted_logs: usize,
    pub mapped_logs: Vec<(String, String)>,
}

/// Thread-safe telemetry store owned by `CompanionServer`, isolated from `emit_lock`.
pub struct InspectorStore {
    epoch: u64,
    index: Arc<EndpointIndex>,
    sessions: Vec<InspectorSession>,
}

impl InspectorStore {
    pub fn new(index: Arc<EndpointIndex>) -> Self {
        Self {
            epoch: now_unix_ms(),
            index,
            sessions: Vec::new(),
        }
    }

    pub fn update_index(&mut self, index: Arc<EndpointIndex>) {
        self.index = index;
    }

    pub fn index(&self) -> Arc<EndpointIndex> {
        Arc::clone(&self.index)
    }

    /// Appends standalone Studio logs (from legacy `/v1/logs` endpoint) to the active session, if any.
    pub fn record_standalone_logs(&mut self, mapped_logs: &[(String, String)]) {
        if mapped_logs.is_empty() {
            return;
        }
        let now = now_unix_ms();
        if let Some(sess) = self.sessions.last_mut() {
            for (level, msg) in mapped_logs {
                sess.push_log(level.clone(), msg.clone(), now);
            }
        }
    }

    /// Validates and ingests a batched `/v1/telemetry` payload from the Studio plugin.
    /// Rejects payloads whose `projectName` does not match this `rogrid dev` workspace.
    /// Validates each event/mutation individually so one malformed entry never drops the batch.
    pub fn ingest_telemetry(
        &mut self,
        payload: &Value,
        config: &RoGridConfig,
        ir: Option<&ProjectIR>,
        project_root: Option<&Path>,
    ) -> Result<IngestOutcome, String> {
        let Some(obj) = payload.as_object() else {
            return Err("telemetry payload must be a JSON object".to_string());
        };

        if let Some(proj) = obj.get("projectName").and_then(Value::as_str)
            && !proj.is_empty()
            && !self.index.project_name.is_empty()
            && proj != self.index.project_name
        {
            return Err(format!(
                "telemetry project mismatch: expected '{}', got '{}'",
                self.index.project_name, proj
            ));
        }

        let now = now_unix_ms();
        let dm = obj
            .get("dm")
            .and_then(Value::as_str)
            .unwrap_or("server")
            .to_string();
        let build_id = obj
            .get("buildId")
            .and_then(Value::as_u64)
            .unwrap_or(self.index.latest_build_id);
        let revision = obj
            .get("revision")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let session_end = obj
            .get("sessionEnd")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let session_id = obj
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                self.sessions
                    .last()
                    .filter(|s| s.ended_at.is_none())
                    .map(|s| s.session_id.clone())
                    .unwrap_or_else(|| format!("s-studio-{now}"))
            });

        let sess_idx = self.get_or_create_session(&session_id, &dm, build_id, &revision, now);
        let sess = &mut self.sessions[sess_idx];
        sess.last_seen = now;
        if build_id > 0 {
            sess.build_id = build_id;
        }
        if !revision.is_empty() {
            sess.revision = revision;
        }
        if let Some(dropped) = obj.get("dropped").and_then(Value::as_u64) {
            sess.dropped_in_runtime = dropped;
        }

        let mut accepted_events = 0usize;
        let mut rejected_events = 0usize;
        if let Some(arr) = obj.get("events").and_then(Value::as_array) {
            for item in arr.iter().take(MAX_EVENTS_PER_BATCH) {
                match parse_event_item(item, now) {
                    Some(ev) => {
                        sess.push_event(ev);
                        accepted_events += 1;
                    }
                    None => {
                        rejected_events += 1;
                    }
                }
            }
        }

        let mut accepted_mutations = 0usize;
        if let Some(arr) = obj.get("mutations").and_then(Value::as_array) {
            for item in arr.iter().take(MAX_MUTATIONS_PER_BATCH) {
                if let Some(mut rec) = parse_mutation_item(item, now) {
                    if let Some(raw_src) = rec.source.as_deref() {
                        rec.source =
                            Some(map_studio_log_message(raw_src, config, ir, project_root));
                    }
                    sess.push_mutation(rec);
                    accepted_mutations += 1;
                }
            }
        }

        if let Some(states_obj) = obj.get("states").and_then(Value::as_object) {
            let full = states_obj
                .get("full")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(global_map) = states_obj.get("global").and_then(Value::as_object) {
                if full {
                    sess.global_states.clear();
                }
                for (key, val) in global_map {
                    sess.global_states.insert(
                        key.clone(),
                        StateSnapshotEntry {
                            value: val.clone(),
                            updated_at: now,
                        },
                    );
                }
            }
            if let Some(player_map) = states_obj.get("player").and_then(Value::as_object) {
                if full {
                    sess.player_states.clear();
                }
                for (store_key, store_val) in player_map {
                    if let Some(players_obj) = store_val.as_object() {
                        let entry_map = sess.player_states.entry(store_key.clone()).or_default();
                        for (player_name, item) in players_obj {
                            if item.get("removed").and_then(Value::as_bool) == Some(true) {
                                entry_map.remove(player_name);
                                continue;
                            }
                            let p_ref = item
                                .get("player")
                                .and_then(|v| serde_json::from_value::<PlayerRef>(v.clone()).ok());
                            let val = item.get("value").cloned().unwrap_or(Value::Null);
                            entry_map.insert(
                                player_name.clone(),
                                PlayerStateSnapshotEntry {
                                    player: p_ref,
                                    value: val,
                                    updated_at: now,
                                },
                            );
                        }
                    }
                }
            }
            if let Some(hydrated_arr) = states_obj.get("hydrated").and_then(Value::as_array) {
                let mut list = Vec::with_capacity(hydrated_arr.len());
                for item in hydrated_arr {
                    if let Ok(info) = serde_json::from_value::<HydratedPlayerInfo>(item.clone()) {
                        list.push(info);
                    }
                }
                sess.hydrated_players = list;
            }
        }

        let mut mapped_logs = Vec::new();
        if let Some(logs_arr) = obj.get("logs").and_then(Value::as_array) {
            for item in logs_arr.iter().take(500) {
                let Some(msg) = item.get("message").and_then(Value::as_str) else {
                    continue;
                };
                let level = item
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_ascii_lowercase();
                let capped = truncate_utf8_str(msg, 16 * 1024);
                let mapped = map_studio_log_message(capped, config, ir, project_root);
                sess.push_log(level.clone(), mapped.clone(), now);
                mapped_logs.push((level, mapped));
            }
        }

        if session_end {
            sess.ended_at = Some(now);
        }

        let accepted_logs = mapped_logs.len();
        Ok(IngestOutcome {
            accepted_events,
            rejected_events,
            accepted_mutations,
            accepted_logs,
            mapped_logs,
        })
    }

    fn get_or_create_session(
        &mut self,
        session_id: &str,
        dm: &str,
        build_id: u64,
        revision: &str,
        now: u64,
    ) -> usize {
        if let Some(pos) = self
            .sessions
            .iter()
            .position(|s| s.session_id == session_id)
        {
            return pos;
        }
        // Mark any previous live session on the same DM as ended when a fresh Play session starts
        for prev in &mut self.sessions {
            if prev.ended_at.is_none() && prev.dm == dm {
                prev.ended_at = Some(now);
            }
        }
        while self.sessions.len() >= MAX_RETAINED_SESSIONS {
            self.sessions.remove(0);
        }
        self.sessions.push(InspectorSession::new(
            session_id.to_string(),
            dm.to_string(),
            build_id,
            revision.to_string(),
            now,
        ));
        self.sessions.len() - 1
    }

    fn resolve_session(&self, requested: Option<&str>) -> Option<&InspectorSession> {
        if let Some(id) = requested.filter(|s| !s.is_empty()) {
            return self.sessions.iter().find(|s| s.session_id == id);
        }
        self.sessions.last()
    }

    fn session_list_json(&self) -> Vec<Value> {
        self.sessions
            .iter()
            .rev()
            .map(InspectorSession::summary_meta)
            .collect()
    }

    pub fn query_events(&self, q: &EventQuery) -> Value {
        let limit = if q.limit == 0 {
            DEFAULT_QUERY_LIMIT
        } else {
            q.limit.min(MAX_QUERY_LIMIT)
        };
        let sessions_meta = self.session_list_json();
        let active_id = self
            .sessions
            .iter()
            .rev()
            .find(|s| s.ended_at.is_none())
            .map(|s| s.session_id.clone());

        let Some(sess) = self.resolve_session(q.session_id.as_deref()) else {
            return json!({
                "ok": true,
                "epoch": self.epoch,
                "projectName": self.index.project_name,
                "latestBuildId": self.index.latest_build_id,
                "latestRevision": self.index.latest_revision,
                "sessionId": null,
                "activeSessionId": active_id,
                "staleBuild": false,
                "oldestSeq": 0,
                "latestSeq": 0,
                "totalInRing": 0,
                "pinnedFailures": 0,
                "sessions": sessions_meta,
                "events": [],
            });
        };

        let source_ring = if q.failures_only {
            &sess.failure_events
        } else {
            &sess.events
        };

        let mut matched: Vec<Value> = Vec::new();
        for ev in source_ring.iter().rev() {
            if ev.seq <= q.since {
                break;
            }
            if !event_matches_query(ev, q) {
                continue;
            }
            matched.push(enrich_event_json(ev, &self.index));
            if matched.len() >= limit {
                break;
            }
        }
        // Return in chronological order (oldest -> newest) so polling clients append cleanly
        matched.reverse();

        let stale_build = sess.build_id > 0
            && self.index.latest_build_id > 0
            && sess.build_id < self.index.latest_build_id;

        json!({
            "ok": true,
            "epoch": self.epoch,
            "projectName": self.index.project_name,
            "latestBuildId": self.index.latest_build_id,
            "latestRevision": self.index.latest_revision,
            "sessionId": sess.session_id,
            "activeSessionId": active_id,
            "sessionBuildId": sess.build_id,
            "sessionRevision": sess.revision,
            "live": sess.ended_at.is_none(),
            "staleBuild": stale_build,
            "oldestSeq": sess.oldest_seq,
            "latestSeq": sess.next_seq,
            "totalInRing": sess.events.len(),
            "pinnedFailures": sess.failure_events.len(),
            "droppedInRuntime": sess.dropped_in_runtime,
            "droppedInStore": sess.dropped_in_store,
            "sessions": sessions_meta,
            "events": matched,
        })
    }

    pub fn query_state(&self, q: &StateQuery) -> Value {
        let sessions_meta = self.session_list_json();
        let declared_states: Vec<&DeclaredStateInfo> = self.index.states.values().collect();

        let Some(sess) = self.resolve_session(q.session_id.as_deref()) else {
            return json!({
                "ok": true,
                "epoch": self.epoch,
                "projectName": self.index.project_name,
                "latestBuildId": self.index.latest_build_id,
                "sessionId": null,
                "staleBuild": false,
                "sessions": sessions_meta,
                "declaredStates": declared_states,
                "global": {},
                "player": {},
                "hydrated": [],
                "mutations": [],
            });
        };

        let mut global_out = Map::new();
        for (k, v) in &sess.global_states {
            if let Some(ref filter) = q.store
                && !matches_store_filter(k, filter)
            {
                continue;
            }
            let src = self.index.states.get(k).map(|d| d.src.as_str());
            let ty = self.index.states.get(k).map(|d| d.ty.as_str());
            global_out.insert(
                k.clone(),
                json!({
                    "key": k,
                    "src": src,
                    "type": ty,
                    "value": v.value,
                    "updatedAt": v.updated_at,
                }),
            );
        }

        let mut player_out = Map::new();
        for (store_key, players_map) in &sess.player_states {
            if let Some(ref filter) = q.store
                && !matches_store_filter(store_key, filter)
            {
                continue;
            }
            let mut per_player = Map::new();
            for (p_name, entry) in players_map {
                if let Some(ref pf) = q.player
                    && !p_name.eq_ignore_ascii_case(pf)
                {
                    continue;
                }
                per_player.insert(
                    p_name.clone(),
                    json!({
                        "player": entry.player,
                        "value": entry.value,
                        "updatedAt": entry.updated_at,
                    }),
                );
            }
            let src = self.index.states.get(store_key).map(|d| d.src.as_str());
            let ty = self.index.states.get(store_key).map(|d| d.ty.as_str());
            player_out.insert(
                store_key.clone(),
                json!({
                    "key": store_key,
                    "src": src,
                    "type": ty,
                    "players": per_player,
                }),
            );
        }

        let mutations: Vec<Value> = sess
            .mutations
            .iter()
            .rev()
            .filter(|m| {
                if let Some(ref sf) = q.store
                    && !matches_store_filter(&m.key, sf)
                {
                    return false;
                }
                if let Some(ref pf) = q.player {
                    let pname = m.player.as_ref().map(|p| p.name.as_str()).unwrap_or("");
                    if !pname.eq_ignore_ascii_case(pf) {
                        return false;
                    }
                }
                true
            })
            .take(100)
            .map(|m| serde_json::to_value(m).unwrap_or(Value::Null))
            .collect();

        let stale_build = sess.build_id > 0
            && self.index.latest_build_id > 0
            && sess.build_id < self.index.latest_build_id;

        json!({
            "ok": true,
            "epoch": self.epoch,
            "projectName": self.index.project_name,
            "latestBuildId": self.index.latest_build_id,
            "sessionId": sess.session_id,
            "sessionBuildId": sess.build_id,
            "live": sess.ended_at.is_none(),
            "staleBuild": stale_build,
            "sessions": sessions_meta,
            "declaredStates": declared_states,
            "global": global_out,
            "player": player_out,
            "hydrated": sess.hydrated_players,
            "mutations": mutations,
        })
    }

    pub fn query_endpoints(&self, session_id: Option<&str>, unused_only: bool) -> Value {
        let sess = self.resolve_session(session_id);
        let mut rows = Vec::new();
        let mut total_calls = 0u64;
        let mut total_rejections = 0u64;
        let mut total_invalid = 0u64;
        let mut total_errors = 0u64;
        let mut total_size_warnings = 0u64;
        let mut active_count = 0usize;

        for (key, decl) in &self.index.endpoints {
            let stats = sess
                .and_then(|s| s.endpoint_stats.get(key))
                .cloned()
                .unwrap_or_default();
            let unused = stats.calls == 0;
            if !unused {
                active_count += 1;
            }
            total_calls += stats.calls;
            total_rejections += stats.rejections;
            total_invalid += stats.invalid;
            total_errors += stats.errors;
            total_size_warnings += stats.size_warnings;

            if unused_only && !unused {
                continue;
            }
            let avg_ms = if stats.calls > 0 {
                stats.sum_duration_ms / (stats.calls as f64)
            } else {
                0.0
            };
            rows.push(json!({
                "key": decl.key,
                "module": decl.module,
                "name": decl.name,
                "kind": decl.kind,
                "direction": decl.direction,
                "src": decl.src,
                "params": decl.params,
                "returnType": decl.return_type,
                "calls": stats.calls,
                "rejections": stats.rejections,
                "invalid": stats.invalid,
                "errors": stats.errors,
                "sizeWarnings": stats.size_warnings,
                "maxMs": stats.max_duration_ms,
                "avgMs": avg_ms,
                "lastSeen": stats.last_seen_ms,
                "unused": unused,
            }));
        }

        let stale_build = sess.is_some_and(|s| {
            s.build_id > 0
                && self.index.latest_build_id > 0
                && s.build_id < self.index.latest_build_id
        });

        json!({
            "ok": true,
            "epoch": self.epoch,
            "projectName": self.index.project_name,
            "latestBuildId": self.index.latest_build_id,
            "sessionId": sess.map(|s| s.session_id.as_str()),
            "sessionBuildId": sess.map(|s| s.build_id),
            "live": sess.is_some_and(|s| s.ended_at.is_none()),
            "staleBuild": stale_build,
            "sessions": self.session_list_json(),
            "totals": {
                "declared": self.index.endpoints.len(),
                "active": active_count,
                "unused": self.index.endpoints.len().saturating_sub(active_count),
                "calls": total_calls,
                "rejections": total_rejections,
                "invalid": total_invalid,
                "errors": total_errors,
                "sizeWarnings": total_size_warnings,
            },
            "endpoints": rows,
        })
    }

    /// Summary composed strictly from IR identifiers and numeric counters (prompt-injection safe).
    pub fn query_summary(&self, session_id: Option<&str>) -> Value {
        let sess = self.resolve_session(session_id);
        let mut total_calls = 0u64;
        let mut total_rejections = 0u64;
        let mut total_invalid = 0u64;
        let mut total_errors = 0u64;
        let mut total_size_warnings = 0u64;
        let mut unused_endpoints: Vec<String> = Vec::new();
        let mut top_rejected: Vec<(&str, u64, u64)> = Vec::new();

        for (key, decl) in &self.index.endpoints {
            let stats = sess
                .and_then(|s| s.endpoint_stats.get(key))
                .cloned()
                .unwrap_or_default();
            total_calls += stats.calls;
            total_rejections += stats.rejections;
            total_invalid += stats.invalid;
            total_errors += stats.errors;
            total_size_warnings += stats.size_warnings;
            if stats.calls == 0 {
                unused_endpoints.push(decl.key.clone());
            }
            if stats.rejections + stats.invalid + stats.errors > 0 {
                top_rejected.push((
                    decl.key.as_str(),
                    stats.rejections + stats.invalid + stats.errors,
                    stats.calls,
                ));
            }
        }
        top_rejected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

        let top_rejected_json: Vec<Value> = top_rejected
            .into_iter()
            .take(5)
            .map(|(ep, failures, calls)| {
                json!({
                    "endpoint": ep,
                    "failures": failures,
                    "calls": calls,
                })
            })
            .collect();

        let stale_build = sess.is_some_and(|s| {
            s.build_id > 0
                && self.index.latest_build_id > 0
                && s.build_id < self.index.latest_build_id
        });

        json!({
            "ok": true,
            "epoch": self.epoch,
            "projectName": self.index.project_name,
            "latestBuildId": self.index.latest_build_id,
            "latestRevision": self.index.latest_revision,
            "sessionId": sess.map(|s| s.session_id.as_str()),
            "sessionBuildId": sess.map(|s| s.build_id),
            "live": sess.is_some_and(|s| s.ended_at.is_none()),
            "staleBuild": stale_build,
            "sessionsCount": self.sessions.len(),
            "declaredEndpoints": self.index.endpoints.len(),
            "declaredStates": self.index.states.len(),
            "unusedEndpoints": unused_endpoints,
            "totals": {
                "calls": total_calls,
                "rejections": total_rejections,
                "invalid": total_invalid,
                "errors": total_errors,
                "sizeWarnings": total_size_warnings,
            },
            "topFailures": top_rejected_json,
        })
    }

    pub fn query_logs(&self, session_id: Option<&str>, level: Option<&str>, limit: usize) -> Value {
        let cap = if limit == 0 {
            100
        } else {
            limit.min(MAX_QUERY_LIMIT)
        };
        let Some(sess) = self.resolve_session(session_id) else {
            return json!({
                "ok": true,
                "epoch": self.epoch,
                "sessionId": null,
                "logs": [],
            });
        };

        let mut logs: Vec<Value> = sess
            .logs
            .iter()
            .rev()
            .filter(|l| {
                level
                    .filter(|lv| !lv.is_empty())
                    .is_none_or(|lv| l.level.eq_ignore_ascii_case(lv))
            })
            .take(cap)
            .map(|l| serde_json::to_value(l).unwrap_or(Value::Null))
            .collect();
        logs.reverse();

        json!({
            "ok": true,
            "epoch": self.epoch,
            "sessionId": sess.session_id,
            "logs": logs,
        })
    }
}

fn matches_store_filter(store_key: &str, filter: &str) -> bool {
    let f = filter.trim().to_ascii_lowercase();
    if f.is_empty() {
        return true;
    }
    let k_lower = store_key.to_ascii_lowercase();
    let dot_key = k_lower.replace("::", ".");
    k_lower == f || dot_key == f || k_lower.ends_with(&format!("::{f}")) || dot_key.contains(&f)
}

fn event_matches_query(ev: &InspectorEvent, q: &EventQuery) -> bool {
    if let Some(ref ep_filter) = q.endpoint {
        let f = ep_filter.trim().to_ascii_lowercase();
        if !f.is_empty() {
            let ep_lower = ev.endpoint.to_ascii_lowercase();
            let dot_lower = ep_lower.replace("::", ".");
            if !ep_lower.contains(&f) && !dot_lower.contains(&f) {
                return false;
            }
        }
    }
    if let Some(ref p_filter) = q.player {
        let f = p_filter.trim().to_ascii_lowercase();
        if !f.is_empty() {
            let pname = ev
                .player
                .as_ref()
                .map(|p| p.name.to_ascii_lowercase())
                .unwrap_or_default();
            if !pname.contains(&f) {
                return false;
            }
        }
    }
    if let Some(ref o_filter) = q.outcome {
        let f = o_filter.trim().to_ascii_lowercase();
        if !f.is_empty() {
            if f == "errors" || f == "failures" {
                if ev.outcome == "ok" && !ev.size_warn {
                    return false;
                }
            } else if !ev.outcome.eq_ignore_ascii_case(&f) {
                return false;
            }
        }
    }
    if let Some(ref k_filter) = q.kind {
        let f = k_filter.trim().to_ascii_lowercase();
        if !f.is_empty() && !ev.kind.eq_ignore_ascii_case(&f) {
            return false;
        }
    }
    true
}

fn enrich_event_json(ev: &InspectorEvent, index: &EndpointIndex) -> Value {
    let mut val = serde_json::to_value(ev).unwrap_or(Value::Null);
    if let Some(obj) = val.as_object_mut()
        && let Some(decl) = index.endpoints.get(&ev.endpoint)
    {
        obj.insert("src".to_string(), json!(decl.src));
        obj.insert("params".to_string(), json!(decl.params));
        if let Some(ref rt) = decl.return_type {
            obj.insert("returnType".to_string(), json!(rt));
        }
    }
    val
}

fn parse_event_item(item: &Value, now: u64) -> Option<InspectorEvent> {
    let obj = item.as_object()?;
    let endpoint = obj.get("endpoint").and_then(Value::as_str)?.to_string();
    if endpoint.is_empty() || endpoint.len() > 256 {
        return None;
    }
    let (default_mod, default_name) = endpoint.split_once("::").unwrap_or(("", &endpoint));
    let module = obj
        .get("module")
        .and_then(Value::as_str)
        .unwrap_or(default_mod)
        .to_string();
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(default_name)
        .to_string();
    let direction = match obj.get("direction").and_then(Value::as_str) {
        Some("s2c") => "s2c".to_string(),
        _ => "c2s".to_string(),
    };
    let kind = match obj.get("kind").and_then(Value::as_str) {
        Some("request") => "request".to_string(),
        Some("unreliable") => "unreliable".to_string(),
        _ => "event".to_string(),
    };
    let outcome = match obj.get("outcome").and_then(Value::as_str) {
        Some("ok") => "ok".to_string(),
        Some("rejected") => "rejected".to_string(),
        Some("invalid") => "invalid".to_string(),
        Some("error") => "error".to_string(),
        Some("left") => "left".to_string(),
        _ => "ok".to_string(),
    };
    let player = obj
        .get("player")
        .and_then(|v| serde_json::from_value::<PlayerRef>(v.clone()).ok());
    let detail = obj
        .get("detail")
        .and_then(Value::as_str)
        .map(|s| truncate_utf8_str(s, 2048).to_string());
    let checks = obj
        .get("checks")
        .and_then(|v| serde_json::from_value::<Vec<CheckStepRecord>>(v.clone()).ok());
    let args = obj.get("args").cloned().unwrap_or_else(|| json!([]));
    let reply = obj.get("reply").cloned();

    let est_bytes = estimate_value_bytes(&args)
        + reply.as_ref().map(estimate_value_bytes).unwrap_or(0)
        + detail.as_ref().map(String::len).unwrap_or(0)
        + 256;

    Some(InspectorEvent {
        seq: 0,
        received_at: now,
        t: obj.get("t").and_then(Value::as_f64).unwrap_or(0.0),
        direction,
        module,
        name,
        endpoint,
        kind,
        player,
        outcome,
        detail,
        duration_ms: obj.get("durationMs").and_then(Value::as_f64).unwrap_or(0.0),
        approx_bytes: obj.get("approxBytes").and_then(Value::as_u64).unwrap_or(0),
        size_warn: obj
            .get("sizeWarn")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        aggregated: obj
            .get("aggregated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        count: obj.get("count").and_then(Value::as_u64).unwrap_or(1),
        window_ms: obj.get("windowMs").and_then(Value::as_u64),
        max_ms: obj.get("maxMs").and_then(Value::as_f64),
        sum_ms: obj.get("sumMs").and_then(Value::as_f64),
        args,
        reply,
        checks,
        est_bytes,
    })
}

fn parse_mutation_item(item: &Value, now: u64) -> Option<StateMutationRecord> {
    let obj = item.as_object()?;
    let key = obj.get("key").and_then(Value::as_str)?.to_string();
    let scope = match obj.get("scope").and_then(Value::as_str) {
        Some("player") => "player".to_string(),
        _ => "global".to_string(),
    };
    let diffs: Vec<StateDiffRecord> = obj
        .get("diffs")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    if diffs.is_empty() {
        return None;
    }
    let player = obj
        .get("player")
        .and_then(|v| serde_json::from_value::<PlayerRef>(v.clone()).ok());
    let source = obj
        .get("source")
        .and_then(Value::as_str)
        .map(|s| truncate_utf8_str(s, 512).to_string());
    let via = obj
        .get("via")
        .and_then(Value::as_str)
        .map(|s| truncate_utf8_str(s, 256).to_string());

    Some(StateMutationRecord {
        seq: 0,
        received_at: now,
        t: obj.get("t").and_then(Value::as_f64).unwrap_or(0.0),
        scope,
        key,
        player,
        diffs,
        source,
        via,
    })
}

fn estimate_value_bytes(val: &Value) -> usize {
    match val {
        Value::Null => 4,
        Value::Bool(_) => 5,
        Value::Number(_) => 8,
        Value::String(s) => s.len() + 2,
        Value::Array(arr) => 2 + arr.iter().map(estimate_value_bytes).sum::<usize>(),
        Value::Object(map) => {
            2 + map
                .iter()
                .map(|(k, v)| k.len() + estimate_value_bytes(v) + 4)
                .sum::<usize>()
        }
    }
}

fn truncate_utf8_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
