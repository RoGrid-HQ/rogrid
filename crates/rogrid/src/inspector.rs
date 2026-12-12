use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::companion::{map_studio_log_message_with_init_set, truncate_utf8};
use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;
use crate::inspector_commands::type_ir_to_ui_schema;
use crate::ir::{MapKeyKind, ProjectIR, Realm, TypeIR};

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
const SESSION_STALE_TIMEOUT_MS: u64 = 20_000;
const LOG_DEDUP_WINDOW_MS: u64 = 2_000;
const MAX_LOG_DEDUP_ENTRIES: usize = 64;
const PENDING_CLIENT_LOG_WINDOW_MS: u64 = 3_000;

/// Generates a 256-bit cryptographic random hex token using OS entropy (`getrandom`).
pub fn generate_session_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("failed to generate random token: {e}"))?;
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    pub started_at: u64,
    pub version: String,
}

impl CompanionLockfile {
    pub fn path(project_root: &Path) -> PathBuf {
        project_root.join(".rogrid").join("companion.json")
    }

    pub fn path_for_place(project_root: &Path, place: Option<&str>) -> PathBuf {
        match place {
            Some(id) => project_root
                .join(".rogrid")
                .join("places")
                .join(id)
                .join("companion.json"),
            None => Self::path(project_root),
        }
    }

    pub fn write(&self, project_root: &Path) -> Result<PathBuf, Diagnostic> {
        let dest = Self::path_for_place(project_root, self.place.as_deref());
        self.write_to(project_root, &dest)
    }

    pub fn write_to(&self, project_root: &Path, dest: &Path) -> Result<PathBuf, Diagnostic> {
        let json = serde_json::to_string_pretty(self).map_err(|e| {
            Diagnostic::error(
                codes::BUILD_FAILED,
                format!("failed to serialize companion lockfile: {e}"),
            )
        })?;
        fs_util::safe_write_file(project_root, dest, format!("{json}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dest, fs::Permissions::from_mode(0o600));
        }
        Ok(dest.to_path_buf())
    }

    pub fn read(project_root: &Path) -> Option<Self> {
        Self::read_from(&Self::path(project_root))
    }

    pub fn read_from(dest: &Path) -> Option<Self> {
        let meta = fs::symlink_metadata(dest).ok()?;
        if fs_util::is_symlink_or_reparse(&meta) || !meta.is_file() {
            return None;
        }
        let raw = fs::read_to_string(dest).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// Scans `.rogrid/companion.json` and `.rogrid/places/*/companion.json` for lockfiles.
    pub fn list_active_place_lockfiles(
        project_root: &Path,
    ) -> Vec<(Option<String>, PathBuf, Self)> {
        let mut out = Vec::new();
        let single_path = Self::path(project_root);
        if let Some(lock) = Self::read_from(&single_path) {
            out.push((lock.place.clone(), single_path, lock));
        }
        let places_dir = project_root.join(".rogrid").join("places");
        if let Ok(entries) = fs::read_dir(&places_dir) {
            let mut place_entries: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    let p = e.path().join("companion.json");
                    Some((name, p))
                })
                .collect();
            place_entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, p) in place_entries {
                if let Some(lock) = Self::read_from(&p) {
                    out.push((Some(name), p, lock));
                }
            }
        }
        out
    }

    /// Removes `.rogrid/companion.json` ONLY if its stored token still matches `expected_token`.
    pub fn remove_if_owned(project_root: &Path, expected_token: &str) {
        Self::remove_at_if_owned(project_root, &Self::path(project_root), expected_token);
    }

    pub fn remove_at_if_owned(project_root: &Path, dest: &Path, expected_token: &str) {
        if let Some(current) = Self::read_from(dest)
            && constant_time_eq(current.token.as_bytes(), expected_token.as_bytes())
        {
            let _ = fs_util::safe_remove_file(project_root, dest);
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
    pub wire: String,
    pub src: String,
    pub params: Vec<DeclaredParamInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_type: Option<String>,
    #[serde(skip)]
    pub param_type_irs: Vec<TypeIR>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredStateInfo {
    pub key: String,
    pub module: String,
    pub name: String,
    pub scope: String,
    pub state_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_kind: Option<String>,
    pub src: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub schema: Value,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(skip)]
    pub value_type_ir: Option<TypeIR>,
    #[serde(skip)]
    pub map_key_kind: Option<MapKeyKind>,
}

/// Precomputed immutable index of declared endpoints, states, and init-modules rebuilt once per dev build.
#[derive(Debug, Clone)]
pub struct EndpointIndex {
    pub project_name: String,
    pub place_id: Option<String>,
    pub multi_place: bool,
    pub latest_build_id: u64,
    pub latest_revision: String,
    pub endpoints: BTreeMap<String, DeclaredEndpointInfo>,
    pub states: BTreeMap<String, DeclaredStateInfo>,
    pub has_ir: bool,
    pub init_modules: HashSet<(Realm, String)>,
}

impl EndpointIndex {
    pub fn from_ir(ir: &ProjectIR, config: &RoGridConfig, build_id: u64) -> Self {
        let mut endpoints = BTreeMap::new();
        let mut states = BTreeMap::new();
        let mut init_modules = HashSet::new();

        for m in &ir.modules {
            let mod_key = m.canonical_key();
            if m.is_init {
                init_modules.insert((m.realm, mod_key.clone()));
            }
            let rel_src = rel_source_path(
                &ir.project_root,
                &m.source_file,
                config,
                m.realm,
                &m.module_path,
                m.is_init,
            );

            for ep in &m.endpoints {
                let key = format!("{mod_key}::{}", ep.name);
                let direction = match m.realm {
                    Realm::Server | Realm::Shared => "c2s",
                    Realm::Client | Realm::First => "s2c",
                };
                let params = ep
                    .params
                    .iter()
                    .map(|p| DeclaredParamInfo {
                        name: p.name.clone(),
                        ty: p.display_type.clone(),
                    })
                    .collect();
                let param_type_irs: Vec<TypeIR> = ep.params.iter().map(|p| p.ty.clone()).collect();
                endpoints.insert(
                    key.clone(),
                    DeclaredEndpointInfo {
                        key,
                        module: mod_key.clone(),
                        name: ep.name.clone(),
                        kind: ep.kind.as_str().to_string(),
                        direction: direction.to_string(),
                        wire: ep.wire.as_str().to_string(),
                        src: format!("{rel_src}:{}", ep.line),
                        params,
                        return_type: ep.return_display_type.clone(),
                        param_type_irs,
                    },
                );
            }

            for st in &m.states {
                let key = format!("{mod_key}::{}", st.name);
                let scope = match st.kind {
                    crate::ir::StateKind::Global | crate::ir::StateKind::PublicMap => "global",
                    crate::ir::StateKind::Player
                    | crate::ir::StateKind::SavedPlayer
                    | crate::ir::StateKind::MirrorPlayer
                    | crate::ir::StateKind::PrivateMap => "player",
                };
                let schema = type_ir_to_ui_schema(&st.value_type);
                states.insert(
                    key.clone(),
                    DeclaredStateInfo {
                        key,
                        module: mod_key.clone(),
                        name: st.name.clone(),
                        scope: scope.to_string(),
                        state_kind: st.kind.as_str().to_string(),
                        key_kind: st.key_kind.map(|k| k.as_str().to_string()),
                        src: format!("{rel_src}:{}", st.line),
                        ty: st.display_type.clone(),
                        schema,
                        read_only: st.kind.is_managed(),
                        value_type_ir: Some(st.value_type.clone()),
                        map_key_kind: st.key_kind,
                    },
                );
            }
        }

        Self {
            project_name: ir.project_name.clone(),
            place_id: ir.place_id.clone(),
            multi_place: config.is_multi_place(),
            latest_build_id: build_id,
            latest_revision: ir.revision.clone(),
            endpoints,
            states,
            has_ir: true,
            init_modules,
        }
    }

    pub fn empty(project_name: String, build_id: u64) -> Self {
        Self {
            project_name,
            place_id: None,
            multi_place: false,
            latest_build_id: build_id,
            latest_revision: String::new(),
            endpoints: BTreeMap::new(),
            states: BTreeMap::new(),
            has_ir: false,
            init_modules: HashSet::new(),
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
        Realm::First => config.resolved_first_rel().trim_end_matches('/'),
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
    pub direction: &'static str,
    pub module: String,
    pub name: String,
    pub endpoint: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<PlayerRef>,
    pub outcome: &'static str,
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
    pub scope: &'static str,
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

/// Normalizes an incoming Studio log DataModel tag to the closed set (`"server"`, `"client"`, `"edit"`).
/// Prevents unbounded `dm` string amplification and `[dm]` bracket spoofing in CLI output.
fn normalize_log_dm(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.eq_ignore_ascii_case("server") {
        Some("server".to_string())
    } else if trimmed.eq_ignore_ascii_case("client") {
        Some("client".to_string())
    } else if trimmed.eq_ignore_ascii_case("edit") {
        Some("edit".to_string())
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectorLogEntry {
    pub seq: u64,
    pub received_at: u64,
    pub level: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dm: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<String>,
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
    dropped_failures: u64,
    next_seq: u64,
    oldest_seq: u64,
    events: VecDeque<Arc<InspectorEvent>>,
    events_bytes: usize,
    failure_events: VecDeque<Arc<InspectorEvent>>,
    failure_bytes: usize,
    mutations: VecDeque<StateMutationRecord>,
    logs: VecDeque<InspectorLogEntry>,
    global_states: BTreeMap<String, StateSnapshotEntry>,
    player_states: BTreeMap<String, BTreeMap<String, PlayerStateSnapshotEntry>>,
    private_map_rows: BTreeMap<String, Value>,
    hydrated_players: Vec<HydratedPlayerInfo>,
    live_players: Vec<PlayerRef>,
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
            dropped_failures: 0,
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
            private_map_rows: BTreeMap::new(),
            hydrated_players: Vec::new(),
            live_players: Vec::new(),
            endpoint_stats: BTreeMap::new(),
        }
    }

    fn is_stale(&self, index: &EndpointIndex) -> bool {
        self.build_id > 0 && index.latest_build_id > 0 && self.build_id < index.latest_build_id
    }

    fn is_live(&self, now_ms: u64) -> bool {
        self.ended_at.is_none() && now_ms.saturating_sub(self.last_seen) <= SESSION_STALE_TIMEOUT_MS
    }

    fn summary_meta(&self, now_ms: u64) -> SessionSummaryMeta<'_> {
        let live = self.is_live(now_ms);
        SessionSummaryMeta {
            session_id: &self.session_id,
            dm: &self.dm,
            build_id: self.build_id,
            revision: &self.revision,
            started_at: self.started_at,
            last_seen: self.last_seen,
            ended_at: self.ended_at.or_else(|| (!live).then_some(self.last_seen)),
            live,
            event_count: self.events.len(),
            failure_count: self.failure_events.len(),
        }
    }

    fn push_event(&mut self, mut ev: InspectorEvent) {
        self.next_seq += 1;
        ev.seq = self.next_seq;

        let stats = if let Some(s) = self.endpoint_stats.get_mut(&ev.endpoint) {
            s
        } else {
            self.endpoint_stats.entry(ev.endpoint.clone()).or_default()
        };
        let weight = ev.count.max(1);
        stats.calls = stats.calls.saturating_add(weight);
        match ev.outcome {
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
        let bytes = ev.est_bytes;
        let ev_arc = Arc::new(ev);

        if is_failure {
            while self.failure_events.len() >= MAX_FAILURE_EVENTS
                || (self.failure_bytes + bytes > MAX_FAILURE_BYTES
                    && !self.failure_events.is_empty())
            {
                if let Some(old) = self.failure_events.pop_front() {
                    self.failure_bytes = self.failure_bytes.saturating_sub(old.est_bytes);
                    self.dropped_failures += 1;
                }
            }
            self.failure_bytes += bytes;
            self.failure_events.push_back(Arc::clone(&ev_arc));
        }

        while self.events.len() >= MAX_GENERAL_EVENTS
            || (self.events_bytes + bytes > MAX_GENERAL_BYTES && !self.events.is_empty())
        {
            if let Some(old) = self.events.pop_front() {
                self.events_bytes = self.events_bytes.saturating_sub(old.est_bytes);
                self.dropped_in_store += 1;
            }
        }
        self.events_bytes += bytes;
        self.events.push_back(ev_arc);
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

    fn push_log(
        &mut self,
        level: String,
        message: String,
        dm: Option<String>,
        player: Option<String>,
        now: u64,
    ) {
        self.next_seq += 1;
        while self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(InspectorLogEntry {
            seq: self.next_seq,
            received_at: now,
            level,
            message,
            dm,
            player,
        });
    }
}

// ---------------------------------------------------------------------------
// Direct borrowed response serializers (zero intermediate serde_json::Value)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionSummaryMeta<'a> {
    session_id: &'a str,
    dm: &'a str,
    build_id: u64,
    revision: &'a str,
    started_at: u64,
    last_seen: u64,
    ended_at: Option<u64>,
    live: bool,
    event_count: usize,
    failure_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DirectEnrichedEvent<'a> {
    #[serde(flatten)]
    ev: &'a InspectorEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    src: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wire: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<&'a [DeclaredParamInfo]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    return_type: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EventsResponse<'a> {
    ok: bool,
    read_only: bool,
    epoch: u64,
    project_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    place: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    multi_place: bool,
    latest_build_id: u64,
    latest_revision: &'a str,
    session_id: Option<&'a str>,
    active_session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_build_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_revision: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<bool>,
    stale_build: bool,
    oldest_seq: u64,
    latest_seq: u64,
    total_in_ring: usize,
    pinned_failures: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    dropped_in_runtime: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dropped_in_store: Option<u64>,
    sessions: Vec<SessionSummaryMeta<'a>>,
    events: Vec<DirectEnrichedEvent<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GlobalStateEntryOut<'a> {
    key: &'a str,
    src: Option<&'a str>,
    #[serde(rename = "type")]
    ty: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state_kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema: Option<&'a Value>,
    value: &'a Value,
    updated_at: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlayerStateStoreOut<'a> {
    key: &'a str,
    src: Option<&'a str>,
    #[serde(rename = "type")]
    ty: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state_kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema: Option<&'a Value>,
    players: BTreeMap<&'a str, &'a PlayerStateSnapshotEntry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StateResponse<'a> {
    ok: bool,
    read_only: bool,
    epoch: u64,
    project_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    place: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    multi_place: bool,
    latest_build_id: u64,
    session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_build_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<bool>,
    stale_build: bool,
    sessions: Vec<SessionSummaryMeta<'a>>,
    declared_states: Vec<&'a DeclaredStateInfo>,
    global: BTreeMap<&'a str, GlobalStateEntryOut<'a>>,
    player: BTreeMap<&'a str, PlayerStateStoreOut<'a>>,
    private_maps: BTreeMap<&'a str, &'a Value>,
    hydrated: &'a [HydratedPlayerInfo],
    players: &'a [PlayerRef],
    mutations: Vec<&'a StateMutationRecord>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EndpointRowOut<'a> {
    key: &'a str,
    module: &'a str,
    name: &'a str,
    kind: &'a str,
    direction: &'a str,
    wire: &'a str,
    src: &'a str,
    params: &'a [DeclaredParamInfo],
    return_type: Option<&'a str>,
    calls: u64,
    rejections: u64,
    invalid: u64,
    errors: u64,
    size_warnings: u64,
    max_ms: f64,
    avg_ms: f64,
    last_seen: u64,
    unused: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EndpointsTotals {
    declared: usize,
    active: usize,
    unused: usize,
    calls: u64,
    rejections: u64,
    invalid: u64,
    errors: u64,
    size_warnings: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EndpointsResponse<'a> {
    ok: bool,
    read_only: bool,
    epoch: u64,
    project_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    place: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    multi_place: bool,
    latest_build_id: u64,
    session_id: Option<&'a str>,
    session_build_id: Option<u64>,
    live: bool,
    stale_build: bool,
    sessions: Vec<SessionSummaryMeta<'a>>,
    totals: EndpointsTotals,
    endpoints: Vec<EndpointRowOut<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TopFailureOut<'a> {
    endpoint: &'a str,
    failures: u64,
    calls: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SummaryTotals {
    calls: u64,
    rejections: u64,
    invalid: u64,
    errors: u64,
    size_warnings: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SummaryResponse<'a> {
    ok: bool,
    epoch: u64,
    project_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    place: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    multi_place: bool,
    latest_build_id: u64,
    latest_revision: &'a str,
    session_id: Option<&'a str>,
    session_build_id: Option<u64>,
    live: bool,
    stale_build: bool,
    sessions_count: usize,
    declared_endpoints: usize,
    declared_states: usize,
    unused_endpoints: Vec<&'a str>,
    totals: SummaryTotals,
    top_failures: Vec<TopFailureOut<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LogsResponse<'a> {
    ok: bool,
    epoch: u64,
    session_id: Option<&'a str>,
    logs: Vec<&'a InspectorLogEntry>,
}

// ---------------------------------------------------------------------------
// Queries & pre-normalized filters
// ---------------------------------------------------------------------------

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

struct PreparedNameFilter {
    raw: String,
    colon: Option<String>,
}

impl PreparedNameFilter {
    fn from_opt(input: Option<&str>) -> Option<Self> {
        let raw = input?.trim().to_ascii_lowercase();
        if raw.is_empty() {
            return None;
        }
        let colon = raw.contains('.').then(|| raw.replace('.', "::"));
        Some(Self { raw, colon })
    }

    fn matches(&self, target: &str) -> bool {
        contains_ascii_ci(target, &self.raw)
            || self
                .colon
                .as_deref()
                .is_some_and(|c| contains_ascii_ci(target, c))
    }
}

enum OutcomeFilter {
    Any,
    AllFailures,
    Exact(&'static str),
    Impossible,
}

enum KindFilter {
    Any,
    Exact(&'static str),
    Impossible,
}

struct PreparedEventQuery {
    endpoint: Option<PreparedNameFilter>,
    player: Option<String>,
    outcome: OutcomeFilter,
    kind: KindFilter,
}

impl PreparedEventQuery {
    fn new(q: &EventQuery) -> Self {
        let endpoint = PreparedNameFilter::from_opt(q.endpoint.as_deref());
        let player = q
            .player
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let outcome = match q.outcome.as_deref().map(|s| s.trim().to_ascii_lowercase()) {
            None => OutcomeFilter::Any,
            Some(ref s) if s.is_empty() => OutcomeFilter::Any,
            Some(ref s) if s == "errors" || s == "failures" => OutcomeFilter::AllFailures,
            Some(ref s) => match s.as_str() {
                "ok" => OutcomeFilter::Exact("ok"),
                "rejected" => OutcomeFilter::Exact("rejected"),
                "invalid" => OutcomeFilter::Exact("invalid"),
                "error" => OutcomeFilter::Exact("error"),
                "left" => OutcomeFilter::Exact("left"),
                _ => OutcomeFilter::Impossible,
            },
        };
        let kind = match q.kind.as_deref().map(|s| s.trim().to_ascii_lowercase()) {
            None => KindFilter::Any,
            Some(ref s) if s.is_empty() => KindFilter::Any,
            Some(ref s) => match s.as_str() {
                "event" => KindFilter::Exact("event"),
                "request" => KindFilter::Exact("request"),
                "unreliable" => KindFilter::Exact("unreliable"),
                _ => KindFilter::Impossible,
            },
        };
        Self {
            endpoint,
            player,
            outcome,
            kind,
        }
    }

    fn is_impossible(&self) -> bool {
        matches!(self.outcome, OutcomeFilter::Impossible)
            || matches!(self.kind, KindFilter::Impossible)
    }

    fn is_failure_only(&self) -> bool {
        matches!(
            self.outcome,
            OutcomeFilter::AllFailures
                | OutcomeFilter::Exact("rejected" | "invalid" | "error" | "left")
        )
    }

    fn matches(&self, ev: &InspectorEvent) -> bool {
        match self.outcome {
            OutcomeFilter::Any => {}
            OutcomeFilter::AllFailures => {
                if ev.outcome == "ok" && !ev.size_warn {
                    return false;
                }
            }
            OutcomeFilter::Exact(expected) => {
                if ev.outcome != expected {
                    return false;
                }
            }
            OutcomeFilter::Impossible => return false,
        }
        match self.kind {
            KindFilter::Any => {}
            KindFilter::Exact(expected) => {
                if ev.kind != expected {
                    return false;
                }
            }
            KindFilter::Impossible => return false,
        }
        if let Some(ref ep) = self.endpoint
            && !ep.matches(&ev.endpoint)
        {
            return false;
        }
        if let Some(ref p_needle) = self.player {
            let Some(ref p) = ev.player else {
                return false;
            };
            if !contains_ascii_ci(&p.name, p_needle) {
                return false;
            }
        }
        true
    }
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| {
        w.iter()
            .zip(n.iter())
            .all(|(&hb, &nb)| hb.to_ascii_lowercase() == nb)
    })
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
    read_only: bool,
    index: Arc<EndpointIndex>,
    sessions: Vec<InspectorSession>,
    standalone_logs: VecDeque<InspectorLogEntry>,
    standalone_log_seq: u64,
    pending_client_logs: VecDeque<InspectorLogEntry>,
    recent_log_dedup: VecDeque<(u64, String, String, String)>,
}

impl InspectorStore {
    pub fn new(index: Arc<EndpointIndex>) -> Self {
        Self {
            epoch: now_unix_ms(),
            read_only: false,
            index,
            sessions: Vec::new(),
            standalone_logs: VecDeque::new(),
            standalone_log_seq: 0,
            pending_client_logs: VecDeque::new(),
            recent_log_dedup: VecDeque::new(),
        }
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    pub fn update_index(&mut self, index: Arc<EndpointIndex>) {
        self.index = index;
    }

    pub fn index(&self) -> Arc<EndpointIndex> {
        Arc::clone(&self.index)
    }

    /// Suppresses cross-DataModel Studio broadcast duplicates (e.g. Edit + Server + Client all
    /// forwarding the same Studio warning/CommandBar echo within `LOG_DEDUP_WINDOW_MS`), while
    /// preserving intentional repeated prints from the same DataModel.
    fn accept_log_dedup(&mut self, dm: &str, level: &str, msg: &str, now: u64) -> bool {
        let cutoff = now.saturating_sub(LOG_DEDUP_WINDOW_MS);
        while self
            .recent_log_dedup
            .front()
            .is_some_and(|(ts, _, _, _)| *ts < cutoff)
        {
            self.recent_log_dedup.pop_front();
        }
        let is_cross_dm_dup =
            self.recent_log_dedup
                .iter()
                .any(|(_, prev_dm, prev_level, prev_msg)| {
                    prev_dm != dm && prev_level == level && prev_msg == msg
                });
        if is_cross_dm_dup {
            return false;
        }
        if self.recent_log_dedup.len() >= MAX_LOG_DEDUP_ENTRIES {
            self.recent_log_dedup.pop_front();
        }
        self.recent_log_dedup
            .push_back((now, dm.to_string(), level.to_string(), msg.to_string()));
        true
    }

    fn push_standalone_log(
        &mut self,
        level: String,
        message: String,
        dm: Option<String>,
        player: Option<String>,
        received_at: u64,
    ) {
        self.standalone_log_seq += 1;
        if self.standalone_logs.len() >= MAX_LOGS {
            self.standalone_logs.pop_front();
        }
        self.standalone_logs.push_back(InspectorLogEntry {
            seq: self.standalone_log_seq,
            received_at,
            level,
            message,
            dm,
            player,
        });
    }

    /// Appends standalone Studio logs tagged with their DataModel (`"edit"`, `"client"`, etc.)
    /// and returns the deduplicated `(level, message)` pairs to emit to the terminal.
    pub fn record_standalone_logs_with_dm(
        &mut self,
        mapped_logs: &[(String, String)],
        dm: Option<&str>,
    ) -> Vec<(String, String)> {
        if mapped_logs.is_empty() {
            return Vec::new();
        }
        let now = now_unix_ms();
        let dm_opt = normalize_log_dm(dm);
        let dm_tag = dm_opt.as_deref().unwrap_or("standalone");

        let mut accepted = Vec::with_capacity(mapped_logs.len());
        for (level, msg) in mapped_logs {
            if self.accept_log_dedup(dm_tag, level, msg, now) {
                accepted.push((level.clone(), msg.clone()));
            }
        }
        if accepted.is_empty() {
            return accepted;
        }

        let has_live_session = self.sessions.last().is_some_and(|s| s.is_live(now));
        if has_live_session {
            if let Some(sess) = self.sessions.last_mut() {
                for (level, msg) in &accepted {
                    sess.push_log(level.clone(), msg.clone(), dm_opt.clone(), None, now);
                }
            }
        } else {
            for (level, msg) in &accepted {
                self.push_standalone_log(level.clone(), msg.clone(), dm_opt.clone(), None, now);
                if dm_tag.eq_ignore_ascii_case("client") {
                    if self.pending_client_logs.len() >= MAX_LOGS {
                        self.pending_client_logs.pop_front();
                    }
                    self.pending_client_logs.push_back(InspectorLogEntry {
                        seq: 0,
                        received_at: now,
                        level: level.clone(),
                        message: msg.clone(),
                        dm: dm_opt.clone(),
                        player: None,
                    });
                }
            }
        }

        accepted
    }

    /// Test/diagnostics helper to adjust `last_seen` on a session (e.g., to verify stale-heartbeat timeout).
    pub fn set_session_last_seen_for_test(&mut self, session_id: &str, last_seen_ms: u64) {
        if let Some(sess) = self
            .sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
        {
            sess.last_seen = last_seen_ms;
        }
    }

    /// Validates and ingests an owned batched `/v1/telemetry` payload from the Studio plugin.
    /// Rejects payloads whose `projectName` does not match this `rogrid dev` workspace.
    /// Validates each event/mutation individually so one malformed entry never drops the batch.
    pub fn ingest_telemetry(
        &mut self,
        payload: Value,
        config: &RoGridConfig,
        project_root: Option<&Path>,
    ) -> Result<IngestOutcome, String> {
        let Value::Object(mut obj) = payload else {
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
        let dm = take_string(&mut obj, "dm").unwrap_or_else(|| "server".to_string());
        let build_id = obj
            .get("buildId")
            .and_then(Value::as_u64)
            .unwrap_or(self.index.latest_build_id);
        let revision = take_string(&mut obj, "revision").unwrap_or_default();
        let session_end = obj
            .get("sessionEnd")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let dropped = obj.get("dropped").and_then(Value::as_u64);

        let session_id = take_string(&mut obj, "sessionId")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                self.sessions
                    .last()
                    .filter(|s| s.ended_at.is_none())
                    .map(|s| s.session_id.clone())
                    .unwrap_or_else(|| format!("s-studio-{now}"))
            });

        let index_arc = Arc::clone(&self.index);
        let init_set = index_arc.has_ir.then_some(&index_arc.init_modules);

        let sess_idx = self.get_or_create_session(&session_id, &dm, build_id, &revision, now);
        let sess = &mut self.sessions[sess_idx];
        sess.last_seen = now;
        if build_id > 0 {
            sess.build_id = build_id;
        }
        if !revision.is_empty() {
            sess.revision = revision;
        }
        if let Some(d) = dropped {
            sess.dropped_in_runtime = d;
        }

        let mut accepted_events = 0usize;
        let mut rejected_events = 0usize;
        if let Some(Value::Array(arr)) = obj.remove("events") {
            for item in arr.into_iter().take(MAX_EVENTS_PER_BATCH) {
                match parse_event_item(item, now) {
                    Some(ev) => {
                        sess.push_event(ev);
                        accepted_events += 1;
                    }
                    None => rejected_events += 1,
                }
            }
        }

        let mut accepted_mutations = 0usize;
        if let Some(Value::Array(arr)) = obj.remove("mutations") {
            for item in arr.into_iter().take(MAX_MUTATIONS_PER_BATCH) {
                if let Some(mut rec) = parse_mutation_item(item, now) {
                    if let Some(raw_src) = rec.source.as_deref() {
                        rec.source = Some(map_studio_log_message_with_init_set(
                            raw_src,
                            config,
                            init_set,
                            project_root,
                        ));
                    }
                    sess.push_mutation(rec);
                    accepted_mutations += 1;
                }
            }
        }

        if let Some(Value::Object(mut states_obj)) = obj.remove("states") {
            let full = states_obj
                .get("full")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(Value::Object(global_map)) = states_obj.remove("global") {
                if full {
                    sess.global_states.clear();
                }
                for (key, val) in global_map {
                    sess.global_states.insert(
                        key,
                        StateSnapshotEntry {
                            value: val,
                            updated_at: now,
                        },
                    );
                }
            }
            if let Some(Value::Object(player_map)) = states_obj.remove("player") {
                if full {
                    sess.player_states.clear();
                }
                for (store_key, store_val) in player_map {
                    if let Value::Object(players_obj) = store_val {
                        let entry_map = sess.player_states.entry(store_key).or_default();
                        for (player_name, item) in players_obj {
                            if let Value::Object(mut item_obj) = item {
                                if item_obj.get("removed").and_then(Value::as_bool) == Some(true) {
                                    entry_map.remove(&player_name);
                                    continue;
                                }
                                let p_ref = item_obj
                                    .remove("player")
                                    .and_then(|v| serde_json::from_value::<PlayerRef>(v).ok());
                                let val = item_obj.remove("value").unwrap_or(Value::Null);
                                entry_map.insert(
                                    player_name,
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
            }
            if let Some(Value::Object(pm_map)) = states_obj.remove("privateMaps") {
                if full {
                    sess.private_map_rows.clear();
                }
                for (store_key, store_val) in pm_map {
                    sess.private_map_rows.insert(store_key, store_val);
                }
            }
            if let Some(Value::Array(hydrated_arr)) = states_obj.remove("hydrated") {
                let mut list = Vec::with_capacity(hydrated_arr.len());
                for item in hydrated_arr {
                    if let Ok(info) = serde_json::from_value::<HydratedPlayerInfo>(item) {
                        list.push(info);
                    }
                }
                sess.hydrated_players = list;
            }
            if let Some(Value::Array(players_arr)) = states_obj.remove("players") {
                let mut list = Vec::with_capacity(players_arr.len());
                for item in players_arr {
                    if let Ok(info) = serde_json::from_value::<PlayerRef>(item) {
                        list.push(info);
                    }
                }
                sess.live_players = list;
            }
        }

        let mut mapped_logs = Vec::new();
        if let Some(Value::Array(logs_arr)) = obj.remove("logs") {
            for item in logs_arr.into_iter().take(500) {
                let Value::Object(log_obj) = item else {
                    continue;
                };
                let Some(msg) = log_obj.get("message").and_then(Value::as_str) else {
                    continue;
                };
                let level = log_obj
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_ascii_lowercase();
                let capped = truncate_utf8(msg, 16 * 1024);
                let mapped =
                    map_studio_log_message_with_init_set(capped, config, init_set, project_root);
                mapped_logs.push((level, mapped));
            }
        }

        let mut mapped_client_logs: Vec<(String, String, Option<String>)> = Vec::new();
        if let Some(Value::Array(client_logs_arr)) = obj.remove("clientLogs") {
            for item in client_logs_arr.into_iter().take(500) {
                let Value::Object(log_obj) = item else {
                    continue;
                };
                let Some(msg) = log_obj.get("message").and_then(Value::as_str) else {
                    continue;
                };
                let level = log_obj
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_ascii_lowercase();
                let player = log_obj
                    .get("player")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| truncate_utf8(s, 64).to_string());
                let capped = truncate_utf8(msg, 16 * 1024);
                let mapped =
                    map_studio_log_message_with_init_set(capped, config, init_set, project_root);
                mapped_client_logs.push((level, mapped, player));
            }
        }

        if session_end {
            sess.ended_at = Some(now);
        }

        let mut deduped_logs: Vec<(String, String, Option<String>, Option<String>)> =
            Vec::with_capacity(mapped_logs.len() + mapped_client_logs.len());
        let dm_norm = normalize_log_dm(Some(&dm));
        let dm_dedup = dm_norm.as_deref().unwrap_or("server");
        for (level, mapped) in mapped_logs {
            if self.accept_log_dedup(dm_dedup, &level, &mapped, now) {
                deduped_logs.push((level, mapped, dm_norm.clone(), None));
            }
        }
        for (level, mapped, player) in mapped_client_logs {
            if self.accept_log_dedup("client", &level, &mapped, now) {
                deduped_logs.push((level, mapped, Some("client".to_string()), player));
            }
        }
        if !deduped_logs.is_empty() {
            let sess = &mut self.sessions[sess_idx];
            for (level, mapped, log_dm, log_player) in &deduped_logs {
                sess.push_log(
                    level.clone(),
                    mapped.clone(),
                    log_dm.clone(),
                    log_player.clone(),
                    now,
                );
            }
        }

        let accepted_logs = deduped_logs.len();
        let emitted_logs: Vec<(String, String)> = deduped_logs
            .into_iter()
            .map(|(level, msg, _, _)| (level, msg))
            .collect();
        Ok(IngestOutcome {
            accepted_events,
            rejected_events,
            accepted_mutations,
            accepted_logs,
            mapped_logs: emitted_logs,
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
        // Mark any previous live session on the same DM as ended when a fresh Play session starts.
        // If a real RoGridInspector session supersedes a recent synthetic `s-studio-*` pre-session
        // (created by logs arriving before the inspector bindable attached), carry its logs forward.
        let mut carried_pre_session_logs: Vec<InspectorLogEntry> = Vec::new();
        let mut migrated_synthetic_ids: Vec<String> = Vec::new();
        let pre_session_cutoff = now.saturating_sub(15_000);
        for prev in &mut self.sessions {
            if prev.ended_at.is_none() && prev.dm == dm {
                prev.ended_at = Some(now);
                if !session_id.starts_with("s-studio-")
                    && prev.session_id.starts_with("s-studio-")
                    && prev.started_at >= pre_session_cutoff
                    && prev.events.is_empty()
                {
                    carried_pre_session_logs.extend(prev.logs.iter().cloned());
                    migrated_synthetic_ids.push(prev.session_id.clone());
                }
            }
        }
        if !migrated_synthetic_ids.is_empty() {
            self.sessions
                .retain(|s| !migrated_synthetic_ids.iter().any(|id| id == &s.session_id));
        }
        while self.sessions.len() >= MAX_RETAINED_SESSIONS {
            self.sessions.remove(0);
        }
        let mut new_sess = InspectorSession::new(
            session_id.to_string(),
            dm.to_string(),
            build_id,
            revision.to_string(),
            now,
        );
        for entry in carried_pre_session_logs {
            new_sess.push_log(
                entry.level,
                entry.message,
                entry.dm,
                entry.player,
                entry.received_at,
            );
        }
        // Carry over any early Client startup logs that arrived just before the Server session handshake.
        let client_cutoff = now.saturating_sub(PENDING_CLIENT_LOG_WINDOW_MS);
        while let Some(entry) = self.pending_client_logs.pop_front() {
            if entry.received_at >= client_cutoff {
                new_sess.push_log(
                    entry.level,
                    entry.message,
                    entry.dm,
                    entry.player,
                    entry.received_at,
                );
            }
        }
        self.sessions.push(new_sess);
        self.sessions.len() - 1
    }

    fn resolve_session(&self, requested: Option<&str>) -> Option<&InspectorSession> {
        if let Some(id) = requested.filter(|s| !s.is_empty()) {
            return self.sessions.iter().find(|s| s.session_id == id);
        }
        self.sessions.last()
    }

    /// Returns the recorded schema revision of `session_id` (if known).
    pub fn session_revision(&self, session_id: &str) -> Option<String> {
        self.resolve_session(Some(session_id))
            .map(|s| s.revision.clone())
            .filter(|r| !r.is_empty())
    }

    fn session_metas(&self, now_ms: u64) -> Vec<SessionSummaryMeta<'_>> {
        self.sessions
            .iter()
            .rev()
            .map(|s| s.summary_meta(now_ms))
            .collect()
    }

    fn build_events_response(&self, q: &EventQuery) -> EventsResponse<'_> {
        let now = now_unix_ms();
        let limit = if q.limit == 0 {
            DEFAULT_QUERY_LIMIT
        } else {
            q.limit.min(MAX_QUERY_LIMIT)
        };
        let sessions = self.session_metas(now);
        let active_session_id = self
            .sessions
            .iter()
            .rev()
            .find(|s| s.is_live(now))
            .map(|s| s.session_id.as_str());

        let Some(sess) = self.resolve_session(q.session_id.as_deref()) else {
            return EventsResponse {
                ok: true,
                read_only: self.read_only,
                epoch: self.epoch,
                project_name: &self.index.project_name,
                place: self.index.place_id.as_deref(),
                multi_place: self.index.multi_place,
                latest_build_id: self.index.latest_build_id,
                latest_revision: &self.index.latest_revision,
                session_id: None,
                active_session_id,
                session_build_id: None,
                session_revision: None,
                live: None,
                stale_build: false,
                oldest_seq: 0,
                latest_seq: 0,
                total_in_ring: 0,
                pinned_failures: 0,
                dropped_in_runtime: None,
                dropped_in_store: None,
                sessions,
                events: Vec::new(),
            };
        };

        let pq = PreparedEventQuery::new(q);
        let mut matched: Vec<DirectEnrichedEvent<'_>> = Vec::new();
        if !pq.is_impossible() {
            let use_failure_ring = q.failures_only
                || (pq.is_failure_only()
                    && (sess.dropped_failures == 0
                        || sess
                            .failure_events
                            .front()
                            .is_some_and(|f| f.seq <= q.since)));
            let source_ring = if use_failure_ring {
                &sess.failure_events
            } else {
                &sess.events
            };

            for ev_arc in source_ring.iter().rev() {
                let ev = ev_arc.as_ref();
                if ev.seq <= q.since {
                    break;
                }
                if !pq.matches(ev) {
                    continue;
                }
                let decl = self.index.endpoints.get(&ev.endpoint);
                matched.push(DirectEnrichedEvent {
                    ev,
                    src: decl.map(|d| d.src.as_str()),
                    wire: decl.map(|d| d.wire.as_str()),
                    params: decl.map(|d| d.params.as_slice()),
                    return_type: decl.and_then(|d| d.return_type.as_deref()),
                });
                if matched.len() >= limit {
                    break;
                }
            }
            // Chronological order (oldest -> newest) so polling clients append cleanly
            matched.reverse();
        }

        EventsResponse {
            ok: true,
            read_only: self.read_only,
            epoch: self.epoch,
            project_name: &self.index.project_name,
            place: self.index.place_id.as_deref(),
            multi_place: self.index.multi_place,
            latest_build_id: self.index.latest_build_id,
            latest_revision: &self.index.latest_revision,
            session_id: Some(&sess.session_id),
            active_session_id,
            session_build_id: Some(sess.build_id),
            session_revision: Some(&sess.revision),
            live: Some(sess.is_live(now)),
            stale_build: sess.is_stale(&self.index),
            oldest_seq: sess.oldest_seq,
            latest_seq: sess.next_seq,
            total_in_ring: sess.events.len(),
            pinned_failures: sess.failure_events.len(),
            dropped_in_runtime: Some(sess.dropped_in_runtime),
            dropped_in_store: Some(sess.dropped_in_store),
            sessions,
            events: matched,
        }
    }

    fn build_state_response(&self, q: &StateQuery) -> StateResponse<'_> {
        let now = now_unix_ms();
        let sessions = self.session_metas(now);
        let declared_states: Vec<&DeclaredStateInfo> = self.index.states.values().collect();

        let Some(sess) = self.resolve_session(q.session_id.as_deref()) else {
            return StateResponse {
                ok: true,
                read_only: self.read_only,
                epoch: self.epoch,
                project_name: &self.index.project_name,
                place: self.index.place_id.as_deref(),
                multi_place: self.index.multi_place,
                latest_build_id: self.index.latest_build_id,
                session_id: None,
                session_build_id: None,
                live: None,
                stale_build: false,
                sessions,
                declared_states,
                global: BTreeMap::new(),
                player: BTreeMap::new(),
                private_maps: BTreeMap::new(),
                hydrated: &[],
                players: &[],
                mutations: Vec::new(),
            };
        };

        let store_filter = PreparedNameFilter::from_opt(q.store.as_deref());
        let player_filter = q.player.as_deref().map(str::trim).filter(|s| !s.is_empty());

        let mut global = BTreeMap::new();
        for (k, v) in &sess.global_states {
            if let Some(ref sf) = store_filter
                && !sf.matches(k)
            {
                continue;
            }
            let decl = self.index.states.get(k);
            global.insert(
                k.as_str(),
                GlobalStateEntryOut {
                    key: k.as_str(),
                    src: decl.map(|d| d.src.as_str()),
                    ty: decl.map(|d| d.ty.as_str()),
                    state_kind: decl.map(|d| d.state_kind.as_str()),
                    key_kind: decl.and_then(|d| d.key_kind.as_deref()),
                    schema: decl.map(|d| &d.schema),
                    value: &v.value,
                    updated_at: v.updated_at,
                },
            );
        }

        let mut player = BTreeMap::new();
        for (store_key, players_map) in &sess.player_states {
            if let Some(ref sf) = store_filter
                && !sf.matches(store_key)
            {
                continue;
            }
            let mut per_player = BTreeMap::new();
            for (p_name, entry) in players_map {
                if let Some(pf) = player_filter
                    && !p_name.eq_ignore_ascii_case(pf)
                {
                    continue;
                }
                per_player.insert(p_name.as_str(), entry);
            }
            let decl = self.index.states.get(store_key);
            player.insert(
                store_key.as_str(),
                PlayerStateStoreOut {
                    key: store_key.as_str(),
                    src: decl.map(|d| d.src.as_str()),
                    ty: decl.map(|d| d.ty.as_str()),
                    state_kind: decl.map(|d| d.state_kind.as_str()),
                    key_kind: decl.and_then(|d| d.key_kind.as_deref()),
                    schema: decl.map(|d| &d.schema),
                    players: per_player,
                },
            );
        }

        let mut private_maps = BTreeMap::new();
        for (store_key, rows_val) in &sess.private_map_rows {
            if let Some(ref sf) = store_filter
                && !sf.matches(store_key)
            {
                continue;
            }
            private_maps.insert(store_key.as_str(), rows_val);
        }

        let mutations: Vec<&StateMutationRecord> = sess
            .mutations
            .iter()
            .rev()
            .filter(|m| {
                if let Some(ref sf) = store_filter
                    && !sf.matches(&m.key)
                {
                    return false;
                }
                if let Some(pf) = player_filter {
                    let pname = m.player.as_ref().map(|p| p.name.as_str()).unwrap_or("");
                    if !pname.eq_ignore_ascii_case(pf) {
                        return false;
                    }
                }
                true
            })
            .take(100)
            .collect();

        StateResponse {
            ok: true,
            read_only: self.read_only,
            epoch: self.epoch,
            project_name: &self.index.project_name,
            place: self.index.place_id.as_deref(),
            multi_place: self.index.multi_place,
            latest_build_id: self.index.latest_build_id,
            session_id: Some(&sess.session_id),
            session_build_id: Some(sess.build_id),
            live: Some(sess.is_live(now)),
            stale_build: sess.is_stale(&self.index),
            sessions,
            declared_states,
            global,
            player,
            private_maps,
            hydrated: &sess.hydrated_players,
            players: &sess.live_players,
            mutations,
        }
    }

    fn build_endpoints_response(
        &self,
        session_id: Option<&str>,
        unused_only: bool,
    ) -> EndpointsResponse<'_> {
        let now = now_unix_ms();
        let sess = self.resolve_session(session_id);
        let default_stats = EndpointRuntimeStats::default();
        let mut rows = Vec::with_capacity(self.index.endpoints.len());
        let mut total_calls = 0u64;
        let mut total_rejections = 0u64;
        let mut total_invalid = 0u64;
        let mut total_errors = 0u64;
        let mut total_size_warnings = 0u64;
        let mut active_count = 0usize;

        for (key, decl) in &self.index.endpoints {
            let stats = sess
                .and_then(|s| s.endpoint_stats.get(key))
                .unwrap_or(&default_stats);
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
            rows.push(EndpointRowOut {
                key: &decl.key,
                module: &decl.module,
                name: &decl.name,
                kind: &decl.kind,
                direction: &decl.direction,
                wire: &decl.wire,
                src: &decl.src,
                params: &decl.params,
                return_type: decl.return_type.as_deref(),
                calls: stats.calls,
                rejections: stats.rejections,
                invalid: stats.invalid,
                errors: stats.errors,
                size_warnings: stats.size_warnings,
                max_ms: stats.max_duration_ms,
                avg_ms,
                last_seen: stats.last_seen_ms,
                unused,
            });
        }

        EndpointsResponse {
            ok: true,
            read_only: self.read_only,
            epoch: self.epoch,
            project_name: &self.index.project_name,
            place: self.index.place_id.as_deref(),
            multi_place: self.index.multi_place,
            latest_build_id: self.index.latest_build_id,
            session_id: sess.map(|s| s.session_id.as_str()),
            session_build_id: sess.map(|s| s.build_id),
            live: sess.is_some_and(|s| s.is_live(now)),
            stale_build: sess.is_some_and(|s| s.is_stale(&self.index)),
            sessions: self.session_metas(now),
            totals: EndpointsTotals {
                declared: self.index.endpoints.len(),
                active: active_count,
                unused: self.index.endpoints.len().saturating_sub(active_count),
                calls: total_calls,
                rejections: total_rejections,
                invalid: total_invalid,
                errors: total_errors,
                size_warnings: total_size_warnings,
            },
            endpoints: rows,
        }
    }

    /// Summary composed strictly from IR identifiers and numeric counters (prompt-injection safe).
    fn build_summary_response(&self, session_id: Option<&str>) -> SummaryResponse<'_> {
        let now = now_unix_ms();
        let sess = self.resolve_session(session_id);
        let default_stats = EndpointRuntimeStats::default();
        let mut total_calls = 0u64;
        let mut total_rejections = 0u64;
        let mut total_invalid = 0u64;
        let mut total_errors = 0u64;
        let mut total_size_warnings = 0u64;
        let mut unused_endpoints: Vec<&str> = Vec::new();
        let mut top_rejected: Vec<(&str, u64, u64)> = Vec::new();

        for (key, decl) in &self.index.endpoints {
            let stats = sess
                .and_then(|s| s.endpoint_stats.get(key))
                .unwrap_or(&default_stats);
            total_calls += stats.calls;
            total_rejections += stats.rejections;
            total_invalid += stats.invalid;
            total_errors += stats.errors;
            total_size_warnings += stats.size_warnings;
            if stats.calls == 0 {
                unused_endpoints.push(decl.key.as_str());
            }
            let failures = stats.rejections + stats.invalid + stats.errors;
            if failures > 0 {
                top_rejected.push((decl.key.as_str(), failures, stats.calls));
            }
        }
        top_rejected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

        let top_failures: Vec<TopFailureOut<'_>> = top_rejected
            .into_iter()
            .take(5)
            .map(|(endpoint, failures, calls)| TopFailureOut {
                endpoint,
                failures,
                calls,
            })
            .collect();

        SummaryResponse {
            ok: true,
            epoch: self.epoch,
            project_name: &self.index.project_name,
            place: self.index.place_id.as_deref(),
            multi_place: self.index.multi_place,
            latest_build_id: self.index.latest_build_id,
            latest_revision: &self.index.latest_revision,
            session_id: sess.map(|s| s.session_id.as_str()),
            session_build_id: sess.map(|s| s.build_id),
            live: sess.is_some_and(|s| s.is_live(now)),
            stale_build: sess.is_some_and(|s| s.is_stale(&self.index)),
            sessions_count: self.sessions.len(),
            declared_endpoints: self.index.endpoints.len(),
            declared_states: self.index.states.len(),
            unused_endpoints,
            totals: SummaryTotals {
                calls: total_calls,
                rejections: total_rejections,
                invalid: total_invalid,
                errors: total_errors,
                size_warnings: total_size_warnings,
            },
            top_failures,
        }
    }

    fn build_logs_response(
        &self,
        session_id: Option<&str>,
        level: Option<&str>,
        limit: usize,
    ) -> LogsResponse<'_> {
        let cap = if limit == 0 {
            100
        } else {
            limit.min(MAX_QUERY_LIMIT)
        };
        let level_filter = level.filter(|lv| !lv.is_empty());
        let Some(sess) = self.resolve_session(session_id) else {
            if session_id.is_some_and(|s| !s.is_empty()) {
                return LogsResponse {
                    ok: true,
                    epoch: self.epoch,
                    session_id: None,
                    logs: Vec::new(),
                };
            }
            let mut logs: Vec<&InspectorLogEntry> = self
                .standalone_logs
                .iter()
                .rev()
                .filter(|l| level_filter.is_none_or(|lv| l.level.eq_ignore_ascii_case(lv)))
                .take(cap)
                .collect();
            logs.reverse();
            return LogsResponse {
                ok: true,
                epoch: self.epoch,
                session_id: None,
                logs,
            };
        };

        let mut logs: Vec<&InspectorLogEntry> = sess
            .logs
            .iter()
            .rev()
            .filter(|l| level_filter.is_none_or(|lv| l.level.eq_ignore_ascii_case(lv)))
            .take(cap)
            .collect();
        logs.reverse();

        LogsResponse {
            ok: true,
            epoch: self.epoch,
            session_id: Some(&sess.session_id),
            logs,
        }
    }

    /// Directly serializes `/v1/inspect/events` into JSON bytes (zero intermediate `Value` tree).
    pub fn query_events_json(&self, q: &EventQuery) -> Vec<u8> {
        serde_json::to_vec(&self.build_events_response(q)).unwrap_or_else(|_| b"{}".to_vec())
    }

    /// Looks up a single event by `(session_id, seq)` across both the general and failure rings.
    pub fn query_event_by_seq_json(&self, session_id: Option<&str>, seq: u64) -> Option<Vec<u8>> {
        fn find_by_seq(
            ring: &VecDeque<Arc<InspectorEvent>>,
            seq: u64,
        ) -> Option<&Arc<InspectorEvent>> {
            let (front, back) = ring.as_slices();
            front
                .binary_search_by_key(&seq, |e| e.seq)
                .ok()
                .map(|i| &front[i])
                .or_else(|| {
                    back.binary_search_by_key(&seq, |e| e.seq)
                        .ok()
                        .map(|i| &back[i])
                })
        }
        let sess = self.resolve_session(session_id)?;
        let ev_arc =
            find_by_seq(&sess.events, seq).or_else(|| find_by_seq(&sess.failure_events, seq))?;
        let ev = ev_arc.as_ref();
        let decl = self.index.endpoints.get(&ev.endpoint);
        let enriched = DirectEnrichedEvent {
            ev,
            src: decl.map(|d| d.src.as_str()),
            wire: decl.map(|d| d.wire.as_str()),
            params: decl.map(|d| d.params.as_slice()),
            return_type: decl.and_then(|d| d.return_type.as_deref()),
        };
        let payload = serde_json::json!({
            "ok": true,
            "sessionId": sess.session_id,
            "event": enriched,
        });
        serde_json::to_vec(&payload).ok()
    }

    /// Directly serializes `/v1/inspect/state` into JSON bytes.
    pub fn query_state_json(&self, q: &StateQuery) -> Vec<u8> {
        serde_json::to_vec(&self.build_state_response(q)).unwrap_or_else(|_| b"{}".to_vec())
    }

    /// Directly serializes `/v1/inspect/endpoints` into JSON bytes.
    pub fn query_endpoints_json(&self, session_id: Option<&str>, unused_only: bool) -> Vec<u8> {
        serde_json::to_vec(&self.build_endpoints_response(session_id, unused_only))
            .unwrap_or_else(|_| b"{}".to_vec())
    }

    /// Directly serializes `/v1/inspect/summary` into JSON bytes.
    pub fn query_summary_json(&self, session_id: Option<&str>) -> Vec<u8> {
        serde_json::to_vec(&self.build_summary_response(session_id))
            .unwrap_or_else(|_| b"{}".to_vec())
    }

    /// Directly serializes `/v1/inspect/logs` into JSON bytes.
    pub fn query_logs_json(
        &self,
        session_id: Option<&str>,
        level: Option<&str>,
        limit: usize,
    ) -> Vec<u8> {
        serde_json::to_vec(&self.build_logs_response(session_id, level, limit))
            .unwrap_or_else(|_| b"{}".to_vec())
    }

    pub fn query_events(&self, q: &EventQuery) -> Value {
        serde_json::to_value(self.build_events_response(q)).unwrap_or(Value::Null)
    }

    pub fn query_state(&self, q: &StateQuery) -> Value {
        serde_json::to_value(self.build_state_response(q)).unwrap_or(Value::Null)
    }

    pub fn query_endpoints(&self, session_id: Option<&str>, unused_only: bool) -> Value {
        serde_json::to_value(self.build_endpoints_response(session_id, unused_only))
            .unwrap_or(Value::Null)
    }

    pub fn query_summary(&self, session_id: Option<&str>) -> Value {
        serde_json::to_value(self.build_summary_response(session_id)).unwrap_or(Value::Null)
    }

    pub fn query_logs(&self, session_id: Option<&str>, level: Option<&str>, limit: usize) -> Value {
        serde_json::to_value(self.build_logs_response(session_id, level, limit))
            .unwrap_or(Value::Null)
    }
}

fn take_string(obj: &mut serde_json::Map<String, Value>, key: &str) -> Option<String> {
    match obj.remove(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

fn parse_event_item(item: Value, now: u64) -> Option<InspectorEvent> {
    let Value::Object(mut obj) = item else {
        return None;
    };
    let endpoint = take_string(&mut obj, "endpoint")?;
    if endpoint.is_empty() || endpoint.len() > 256 {
        return None;
    }
    let (default_mod, default_name) = endpoint.split_once("::").unwrap_or(("", &endpoint));
    let module = take_string(&mut obj, "module").unwrap_or_else(|| default_mod.to_string());
    let name = take_string(&mut obj, "name").unwrap_or_else(|| default_name.to_string());
    let direction = match obj.get("direction").and_then(Value::as_str) {
        Some("s2c") => "s2c",
        _ => "c2s",
    };
    let kind = match obj.get("kind").and_then(Value::as_str) {
        Some("request") => "request",
        Some("unreliable") => "unreliable",
        _ => "event",
    };
    let outcome = match obj.get("outcome").and_then(Value::as_str) {
        Some("ok") => "ok",
        Some("rejected") => "rejected",
        Some("invalid") => "invalid",
        Some("error") => "error",
        Some("left") => "left",
        _ => "ok",
    };
    let player = obj
        .remove("player")
        .and_then(|v| serde_json::from_value::<PlayerRef>(v).ok());
    let detail = take_string(&mut obj, "detail").map(|mut s| {
        let len = truncate_utf8(&s, 2048).len();
        s.truncate(len);
        s
    });
    let checks = obj
        .remove("checks")
        .and_then(|v| serde_json::from_value::<Vec<CheckStepRecord>>(v).ok());
    let args = obj
        .remove("args")
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let reply = obj.remove("reply");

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

fn parse_mutation_item(item: Value, now: u64) -> Option<StateMutationRecord> {
    let Value::Object(mut obj) = item else {
        return None;
    };
    let key = take_string(&mut obj, "key")?;
    let scope = match obj.get("scope").and_then(Value::as_str) {
        Some("player") => "player",
        _ => "global",
    };
    let diffs: Vec<StateDiffRecord> = obj
        .remove("diffs")
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    if diffs.is_empty() {
        return None;
    }
    let player = obj
        .remove("player")
        .and_then(|v| serde_json::from_value::<PlayerRef>(v).ok());
    let source = take_string(&mut obj, "source").map(|mut s| {
        let len = truncate_utf8(&s, 512).len();
        s.truncate(len);
        s
    });
    let via = take_string(&mut obj, "via").map(|mut s| {
        let len = truncate_utf8(&s, 256).len();
        s.truncate(len);
        s
    });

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
