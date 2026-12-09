use std::collections::{BTreeMap, VecDeque};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::inspector::{
    DeclaredEndpointInfo, DeclaredStateInfo, EndpointIndex, constant_time_eq, now_unix_ms,
};
use crate::ir::{CompactNumberKind, MapKeyKind, StateKind, TypeIR};

const MAX_PENDING_COMMANDS: usize = 32;
const MAX_STORED_RESULTS: usize = 64;
const COMMAND_TTL_MS: u64 = 10_000;
const POLLER_LIVE_WINDOW_MS: u64 = 10_000;
const MAX_LONG_POLL_MS: u64 = 2_500;
const MAX_OPS_PER_COMMAND: usize = 64;
const MAX_VIEWERS_PER_COMMAND: usize = 128;

/// Per-run cryptographic keys shared between the localhost companion server and the
/// dev-only `ServerScriptService/RoGridBoot.server.luau` / `RoGridInspector.luau` runtime.
/// Never emitted in `EmitMode::Release`.
#[derive(Debug, Clone)]
pub struct DevInspectorKeys {
    /// Stamped into every command dispatched by the companion server and verified by `Inspector.luau`.
    pub command_key: String,
    /// Presented by the Studio plugin on `POST /v1/commands` and `POST /v1/commands/result`
    /// and verified by the companion server.
    pub poll_key: String,
}

/// Converts a compiled `TypeIR` into a compact JSON schema descriptor for the Inspector UI.
pub fn type_ir_to_ui_schema(ty: &TypeIR) -> Value {
    match ty {
        TypeIR::Boolean => json!({ "kind": "boolean" }),
        TypeIR::Number => json!({ "kind": "number" }),
        TypeIR::CompactNumber(k) => {
            if let Some((min, max)) = k.int_bounds() {
                json!({ "kind": "number", "int": true, "compact": k.as_str(), "min": min, "max": max })
            } else {
                json!({ "kind": "number", "compact": k.as_str() })
            }
        }
        TypeIR::String => json!({ "kind": "string" }),
        TypeIR::Buffer => json!({ "kind": "readonly", "display": "buffer" }),
        TypeIR::Nil => json!({ "kind": "nil" }),
        TypeIR::LiteralBool(b) => json!({ "kind": "union", "options": [b] }),
        TypeIR::LiteralString(s) => json!({ "kind": "union", "options": [s] }),
        TypeIR::LiteralNumber(n) => json!({ "kind": "number", "literal": n }),
        TypeIR::RobloxDataType(name) => {
            if is_supported_json_datatype(name) {
                json!({ "kind": "datatype", "name": name })
            } else {
                json!({ "kind": "readonly", "display": name })
            }
        }
        TypeIR::RobloxInstance(cls) => {
            if cls == "Player" {
                json!({ "kind": "player" })
            } else {
                json!({ "kind": "readonly", "display": cls })
            }
        }
        TypeIR::RobloxEnum(name) => json!({ "kind": "enum", "enumName": name }),
        TypeIR::RobloxEnumItem {
            enum_name,
            item_name,
        } => json!({
            "kind": "union",
            "enumName": enum_name,
            "options": [format!("Enum.{enum_name}.{item_name}")]
        }),
        TypeIR::Optional(inner) => json!({
            "kind": "optional",
            "inner": type_ir_to_ui_schema(inner),
        }),
        TypeIR::Array(item) => json!({
            "kind": "array",
            "item": type_ir_to_ui_schema(item),
        }),
        TypeIR::Map { key, value } => json!({
            "kind": "map",
            "key": type_ir_to_ui_schema(key),
            "value": type_ir_to_ui_schema(value),
        }),
        TypeIR::Record(fields) => {
            let out_fields: Vec<Value> = fields
                .iter()
                .map(|f| {
                    let (optional, inner_ty) = match &f.ty {
                        TypeIR::Optional(inner) => (true, inner.as_ref()),
                        other => (false, other),
                    };
                    json!({
                        "name": f.name,
                        "type": f.ty.to_luau_type(),
                        "optional": optional,
                        "schema": type_ir_to_ui_schema(inner_ty),
                    })
                })
                .collect();
            json!({ "kind": "record", "fields": out_fields })
        }
        TypeIR::Union(members) => {
            let all_lit_strings = members
                .iter()
                .all(|m| matches!(m, TypeIR::LiteralString(_)));
            if all_lit_strings && !members.is_empty() {
                let opts: Vec<&str> = members
                    .iter()
                    .filter_map(|m| match m {
                        TypeIR::LiteralString(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                json!({ "kind": "union", "options": opts })
            } else {
                let variants: Vec<Value> = members.iter().map(type_ir_to_ui_schema).collect();
                json!({ "kind": "oneOf", "variants": variants, "display": ty.to_luau_type() })
            }
        }
    }
}

fn is_supported_json_datatype(name: &str) -> bool {
    matches!(
        name,
        "Vector3" | "Vector2" | "Color3" | "UDim" | "UDim2" | "CFrame"
    )
}

/// Compiles a user-provided JSON value against a compiled `TypeIR` into a collision-free
/// tagged value tree decoded by `Inspector.luau`.
pub fn compile_json_to_tagged_value(val: &Value, ty: &TypeIR) -> Result<Value, String> {
    match ty {
        TypeIR::Optional(inner) => {
            if val.is_null() {
                Ok(json!({ "k": "nil" }))
            } else {
                compile_json_to_tagged_value(val, inner)
            }
        }
        TypeIR::Nil => {
            if val.is_null() {
                Ok(json!({ "k": "nil" }))
            } else {
                Err("expected null/nil".to_string())
            }
        }
        TypeIR::Boolean => val
            .as_bool()
            .map(|b| json!({ "k": "bool", "v": b }))
            .ok_or_else(|| "expected boolean".to_string()),
        TypeIR::LiteralBool(expected) => match val.as_bool() {
            Some(b) if b == *expected => Ok(json!({ "k": "bool", "v": b })),
            _ => Err(format!("expected literal boolean `{expected}`")),
        },
        TypeIR::Number => {
            let n = val
                .as_f64()
                .ok_or_else(|| "expected finite number".to_string())?;
            if !n.is_finite() {
                return Err("expected finite number".to_string());
            }
            Ok(json!({ "k": "num", "v": n }))
        }
        TypeIR::CompactNumber(kind) => compile_compact_number(val, *kind),
        TypeIR::LiteralNumber(expected) => {
            let exp: f64 = expected
                .parse()
                .map_err(|_| format!("unsupported literal number `{expected}`"))?;
            let got = val
                .as_f64()
                .ok_or_else(|| format!("expected literal number `{expected}`"))?;
            if (got - exp).abs() <= f64::EPSILON {
                Ok(json!({ "k": "num", "v": got }))
            } else {
                Err(format!("expected literal number `{expected}`"))
            }
        }
        TypeIR::String => val
            .as_str()
            .map(|s| json!({ "k": "str", "v": s }))
            .ok_or_else(|| "expected string".to_string()),
        TypeIR::LiteralString(expected) => match val.as_str() {
            Some(s) if s == expected => Ok(json!({ "k": "str", "v": s })),
            _ => Err(format!("expected literal string \"{expected}\"")),
        },
        TypeIR::Buffer => Err("editing `buffer` fields via JSON is not supported".to_string()),
        TypeIR::RobloxInstance(cls) => {
            if cls == "Player" {
                compile_player_selector_tagged(val)
            } else {
                Err(format!(
                    "editing `{cls}` Instance references via JSON is not supported"
                ))
            }
        }
        TypeIR::RobloxEnum(enum_name) => {
            let raw = val
                .as_str()
                .ok_or_else(|| format!("expected Enum.{enum_name} string"))?;
            let item = raw
                .strip_prefix(&format!("Enum.{enum_name}."))
                .unwrap_or(raw)
                .trim();
            if item.is_empty() || item.contains('.') || item == "GetEnumItems" || item == "GetEnums"
            {
                return Err(format!(
                    "expected valid Enum.{enum_name} item name, got \"{raw}\""
                ));
            }
            Ok(json!({ "k": "enum", "e": enum_name, "v": item }))
        }
        TypeIR::RobloxEnumItem {
            enum_name,
            item_name,
        } => {
            let raw = val
                .as_str()
                .ok_or_else(|| format!("expected Enum.{enum_name}.{item_name}"))?;
            let item = raw
                .strip_prefix(&format!("Enum.{enum_name}."))
                .unwrap_or(raw)
                .trim();
            if item != item_name {
                return Err(format!("expected Enum.{enum_name}.{item_name}"));
            }
            Ok(json!({ "k": "enum", "e": enum_name, "v": item_name }))
        }
        TypeIR::RobloxDataType(name) => compile_datatype_tagged(val, name),
        TypeIR::Array(item_ty) => {
            let arr = val
                .as_array()
                .ok_or_else(|| "expected JSON array".to_string())?;
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let compiled = compile_json_to_tagged_value(item, item_ty)
                    .map_err(|e| format!("[{}]: {e}", idx + 1))?;
                out.push(compiled);
            }
            Ok(json!({ "k": "arr", "v": out }))
        }
        TypeIR::Map { key, value } => {
            if let Some(arr) = val.as_array()
                && arr.is_empty()
            {
                return Ok(json!({ "k": "map", "v": [] }));
            }
            let obj = val
                .as_object()
                .ok_or_else(|| "expected JSON object for map".to_string())?;
            if obj.get("__truncated").and_then(Value::as_bool) == Some(true) {
                return Err("cannot write truncated table preview".to_string());
            }
            let mut pairs = Vec::with_capacity(obj.len());
            for (raw_k, raw_v) in obj {
                let key_val = compile_map_key_string(raw_k, key)?;
                let compiled_v = compile_json_to_tagged_value(raw_v, value)
                    .map_err(|e| format!("[{raw_k}]: {e}"))?;
                pairs.push(json!([key_val, compiled_v]));
            }
            Ok(json!({ "k": "map", "v": pairs }))
        }
        TypeIR::Record(fields) => {
            if let Some(arr) = val.as_array()
                && arr.is_empty()
                && fields
                    .iter()
                    .all(|f| matches!(f.ty, TypeIR::Optional(_) | TypeIR::Nil))
            {
                let mut out = serde_json::Map::with_capacity(fields.len());
                for f in fields {
                    out.insert(f.name.clone(), json!({ "k": "nil" }));
                }
                return Ok(json!({ "k": "rec", "v": out }));
            }
            let obj = val
                .as_object()
                .ok_or_else(|| "expected JSON object for record".to_string())?;
            if obj.get("__truncated").and_then(Value::as_bool) == Some(true) {
                return Err("cannot write truncated table preview".to_string());
            }
            for k in obj.keys() {
                if !fields.iter().any(|f| &f.name == k) {
                    return Err(format!("unknown record field `{k}`"));
                }
            }
            let mut out = serde_json::Map::with_capacity(fields.len());
            for f in fields {
                match obj.get(&f.name) {
                    Some(v) => {
                        let compiled = compile_json_to_tagged_value(v, &f.ty)
                            .map_err(|e| format!("{}: {e}", f.name))?;
                        out.insert(f.name.clone(), compiled);
                    }
                    None => {
                        if matches!(f.ty, TypeIR::Optional(_) | TypeIR::Nil) {
                            out.insert(f.name.clone(), json!({ "k": "nil" }));
                        } else {
                            return Err(format!("missing required field `{}`", f.name));
                        }
                    }
                }
            }
            Ok(json!({ "k": "rec", "v": out }))
        }
        TypeIR::Union(members) => {
            let mut errs = Vec::new();
            for m in members {
                match compile_json_to_tagged_value(val, m) {
                    Ok(ok) => return Ok(ok),
                    Err(e) => errs.push(e),
                }
            }
            Err(format!(
                "value did not match any union variant of `{}` ({})",
                ty.to_luau_type(),
                errs.into_iter().take(3).collect::<Vec<_>>().join("; ")
            ))
        }
    }
}

fn compile_compact_number(val: &Value, kind: CompactNumberKind) -> Result<Value, String> {
    let n = val
        .as_f64()
        .ok_or_else(|| format!("expected {} number", kind.as_str()))?;
    if !n.is_finite() {
        return Err(format!("expected finite {} number", kind.as_str()));
    }
    if let Some((min, max)) = kind.int_bounds() {
        if n.fract() != 0.0 {
            return Err(format!("expected integer for {}", kind.as_str()));
        }
        let i = n as i64;
        if (i as f64) != n || i < min || i > max {
            return Err(format!(
                "value {n} out of range for {} ({min}..={max})",
                kind.as_str()
            ));
        }
    }
    Ok(json!({ "k": "num", "v": n }))
}

fn compile_player_selector_tagged(val: &Value) -> Result<Value, String> {
    if let Some(id) = val.as_i64() {
        return Ok(json!({ "k": "player", "v": id }));
    }
    if let Some(name) = val.as_str() {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("player selector cannot be empty".to_string());
        }
        if let Ok(id) = trimmed.parse::<i64>() {
            return Ok(json!({ "k": "player", "v": id }));
        }
        return Ok(json!({ "k": "player", "v": trimmed }));
    }
    Err("expected Player name (string) or UserId (integer)".to_string())
}

fn compile_map_key_string(raw_key: &str, key_ty: &TypeIR) -> Result<Value, String> {
    match key_ty {
        TypeIR::String => Ok(json!({ "k": "str", "v": raw_key })),
        TypeIR::LiteralString(s) if s == raw_key => Ok(json!({ "k": "str", "v": raw_key })),
        TypeIR::Number => {
            let n: f64 = raw_key
                .parse()
                .map_err(|_| format!("expected numeric map key, got \"{raw_key}\""))?;
            if !n.is_finite() {
                return Err(format!(
                    "expected finite numeric map key, got \"{raw_key}\""
                ));
            }
            Ok(json!({ "k": "num", "v": n }))
        }
        TypeIR::CompactNumber(kind) => {
            let n: f64 = raw_key
                .parse()
                .map_err(|_| format!("expected {} map key, got \"{raw_key}\"", kind.as_str()))?;
            compile_compact_number(&json!(n), *kind)
        }
        TypeIR::RobloxInstance(cls) if cls == "Player" => {
            compile_player_selector_tagged(&json!(raw_key))
        }
        TypeIR::Union(members) => {
            for m in members {
                if let Ok(v) = compile_map_key_string(raw_key, m) {
                    return Ok(v);
                }
            }
            Err(format!(
                "map key \"{raw_key}\" does not match `{}`",
                key_ty.to_luau_type()
            ))
        }
        _ => Err(format!(
            "unsupported map key type `{}` for JSON editing",
            key_ty.to_luau_type()
        )),
    }
}

fn extract_num_vec(
    val: &Value,
    keys: &[&str],
    expected_len: usize,
    dt_name: &str,
) -> Result<Vec<f64>, String> {
    if let Some(arr) = val.as_array() {
        if arr.len() != expected_len {
            return Err(format!("expected {expected_len} numbers for {dt_name}"));
        }
        let mut out = Vec::with_capacity(expected_len);
        for v in arr {
            let n = v
                .as_f64()
                .filter(|x| x.is_finite())
                .ok_or_else(|| format!("expected finite numbers for {dt_name}"))?;
            out.push(n);
        }
        return Ok(out);
    }
    if let Some(obj) = val.as_object() {
        let mut out = Vec::with_capacity(expected_len);
        for k in keys {
            let n = obj
                .get(*k)
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite())
                .ok_or_else(|| format!("expected numeric field `{k}` for {dt_name}"))?;
            out.push(n);
        }
        return Ok(out);
    }
    Err(format!(
        "expected array of {expected_len} numbers or object with {:?} for {dt_name}",
        keys
    ))
}

fn compile_datatype_tagged(val: &Value, name: &str) -> Result<Value, String> {
    let nums = match name {
        "Vector3" => extract_num_vec(val, &["x", "y", "z"], 3, "Vector3")?,
        "Vector2" => extract_num_vec(val, &["x", "y"], 2, "Vector2")?,
        "Color3" => extract_num_vec(val, &["r", "g", "b"], 3, "Color3")?,
        "UDim" => extract_num_vec(val, &["scale", "offset"], 2, "UDim")?,
        "UDim2" => extract_num_vec(val, &["xScale", "xOffset", "yScale", "yOffset"], 4, "UDim2")?,
        "CFrame" => {
            if let Some(arr) = val.as_array() {
                if arr.len() == 3 {
                    extract_num_vec(val, &[], 3, "CFrame")?
                } else if arr.len() == 12 {
                    extract_num_vec(val, &[], 12, "CFrame")?
                } else {
                    return Err(
                        "expected 3 numbers (position) or 12 components for CFrame".to_string()
                    );
                }
            } else {
                extract_num_vec(val, &["x", "y", "z"], 3, "CFrame")?
            }
        }
        other => {
            return Err(format!(
                "editing `{other}` datatype via JSON is not supported"
            ));
        }
    };
    Ok(json!({ "k": "dt", "t": name, "v": nums }))
}

/// Resolves a path of string segments inside a `TypeIR` (records and maps) and returns
/// the target field/value `TypeIR` plus whether removing (`unset`) it is legal.
fn resolve_path_type<'a>(
    root: &'a TypeIR,
    path: &[String],
) -> Result<(&'a TypeIR, bool, Vec<Value>), String> {
    if path.is_empty() {
        return Err("op path cannot be empty".to_string());
    }
    let mut cur = root;
    let mut tagged_path = Vec::with_capacity(path.len());
    let mut can_unset = false;

    for (idx, seg) in path.iter().enumerate() {
        let unwrapped = match cur {
            TypeIR::Optional(inner) => inner.as_ref(),
            other => other,
        };
        match unwrapped {
            TypeIR::Record(fields) => {
                let field = fields.iter().find(|f| &f.name == seg).ok_or_else(|| {
                    format!("unknown field `{seg}` in `{}`", unwrapped.to_luau_type())
                })?;
                tagged_path.push(json!({ "k": "str", "v": seg }));
                can_unset = matches!(field.ty, TypeIR::Optional(_) | TypeIR::Nil);
                cur = &field.ty;
            }
            TypeIR::Map { key, value } => {
                let k_tagged = compile_map_key_string(seg, key)?;
                tagged_path.push(k_tagged);
                can_unset = true;
                cur = value.as_ref();
            }
            _ => {
                return Err(format!(
                    "cannot index segment `{seg}` (step {}) into non-table type `{}`",
                    idx + 1,
                    unwrapped.to_luau_type()
                ));
            }
        }
    }

    Ok((cur, can_unset, tagged_path))
}

fn deserialize_explicit_value<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchOpInput {
    pub op: String,
    pub path: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_explicit_value")]
    pub value: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitCommandRequest {
    pub kind: String,
    #[serde(default)]
    pub session_id: Option<String>,
    // setState / setViewers
    #[serde(default)]
    pub store: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub player: Option<Value>,
    #[serde(default)]
    pub key: Option<Value>,
    #[serde(default)]
    pub ops: Option<Vec<PatchOpInput>>,
    #[serde(default)]
    pub value: Option<Value>,
    #[serde(default)]
    pub viewers: Option<Vec<Value>>,
    // callEndpoint
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<Value>>,
    #[serde(default)]
    pub raw: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandStatusOut {
    pub ok: bool,
    pub id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum CommandSubmitError {
    ReadOnly(String),
    NoLiveSession(String),
    StaleBuild(String),
    BadRequest(String),
    QueueFull(String),
}

#[derive(Debug, Clone)]
struct QueuedCommand {
    id: String,
    target_session_id: Option<String>,
    target_build_id: u64,
    enqueued_at_ms: u64,
    payload: Value,
}

#[derive(Debug, Clone)]
struct StoredCommandResult {
    id: String,
    status: String,
    created_at_ms: u64,
    result: Option<Value>,
    error: Option<String>,
}

struct CommandHubState {
    next_id: u64,
    shutting_down: bool,
    active_poller_session: Option<String>,
    active_poller_build_id: u64,
    active_poller_revision: Option<String>,
    last_poll_instant: Option<Instant>,
    active_waiters: usize,
    pending: VecDeque<QueuedCommand>,
    results: BTreeMap<String, StoredCommandResult>,
    result_order: VecDeque<String>,
}

/// Separate concurrency-isolated command queue for 2-way Studio Inspector execution.
pub struct CommandHub {
    read_only: bool,
    keys: Option<DevInspectorKeys>,
    state: Mutex<CommandHubState>,
    condvar: Condvar,
}

impl CommandHub {
    pub fn new(read_only: bool, keys: Option<DevInspectorKeys>) -> Self {
        Self {
            read_only,
            keys,
            state: Mutex::new(CommandHubState {
                next_id: 0,
                shutting_down: false,
                active_poller_session: None,
                active_poller_build_id: 0,
                active_poller_revision: None,
                last_poll_instant: None,
                active_waiters: 0,
                pending: VecDeque::new(),
                results: BTreeMap::new(),
                result_order: VecDeque::new(),
            }),
            condvar: Condvar::new(),
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn has_live_poller(&self) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        is_poller_live_locked(&st)
    }

    pub fn poller_session_id(&self) -> Option<String> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if is_poller_live_locked(&st) {
            st.active_poller_session.clone()
        } else {
            None
        }
    }

    pub fn verify_poll_key(&self, provided: Option<&str>) -> bool {
        let Some(ref keys) = self.keys else {
            return false;
        };
        let Some(p) = provided else {
            return false;
        };
        constant_time_eq(p.as_bytes(), keys.poll_key.as_bytes())
    }

    pub fn shutdown(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.shutting_down = true;
        self.condvar.notify_all();
    }

    /// Validates, compiles, and enqueues an interactive Inspector command.
    /// Returns `(command_id, audit_log_summary)`.
    pub fn submit_command(
        &self,
        req: SubmitCommandRequest,
        index: &EndpointIndex,
    ) -> Result<(String, String), CommandSubmitError> {
        if self.read_only {
            return Err(CommandSubmitError::ReadOnly(
                "companion server is running in --read-only mode".to_string(),
            ));
        }
        let Some(ref keys) = self.keys else {
            return Err(CommandSubmitError::NoLiveSession(
                "interactive command keys are not configured on this companion server".to_string(),
            ));
        };

        let (compiled_body, summary) = compile_command_payload(&req, index)?;

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut st, now_unix_ms());

        if !is_poller_live_locked(&st) {
            return Err(CommandSubmitError::NoLiveSession(
                "no live Roblox Studio Play Solo session is connected (start Play Solo with the RoGrid plugin connected)".to_string(),
            ));
        }

        if let Some(ref target_sess) = req.session_id
            && !target_sess.is_empty()
            && st.active_poller_session.as_deref() != Some(target_sess.as_str())
        {
            return Err(CommandSubmitError::NoLiveSession(format!(
                "session '{target_sess}' is not the active live Play Solo session"
            )));
        }

        let poller_rev = st
            .active_poller_revision
            .as_deref()
            .filter(|r| !r.is_empty());
        let latest_rev =
            (!index.latest_revision.is_empty()).then_some(index.latest_revision.as_str());
        if let (Some(running_rev), Some(disk_rev)) = (poller_rev, latest_rev) {
            if running_rev != disk_rev {
                return Err(CommandSubmitError::StaleBuild(format!(
                    "Studio is running schema rev `{running_rev}` (build #{}) while disk is on rev `{disk_rev}` (build #{}) - restart Play Solo before sending commands",
                    st.active_poller_build_id, index.latest_build_id
                )));
            }
        } else if st.active_poller_build_id > 0
            && index.latest_build_id > 0
            && st.active_poller_build_id < index.latest_build_id
        {
            return Err(CommandSubmitError::StaleBuild(format!(
                "Studio is running build #{} while disk is on build #{} - restart Play Solo before sending commands",
                st.active_poller_build_id, index.latest_build_id
            )));
        }

        if st.pending.len() >= MAX_PENDING_COMMANDS {
            return Err(CommandSubmitError::QueueFull(
                "command queue is full (Studio may be paused or unresponsive)".to_string(),
            ));
        }

        st.next_id += 1;
        let id = format!("cmd-{}", st.next_id);
        let now = now_unix_ms();
        let bound_session_id = req
            .session_id
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| st.active_poller_session.clone());
        let bound_build_id = if st.active_poller_build_id > 0 {
            st.active_poller_build_id
        } else {
            index.latest_build_id
        };

        let mut wire_cmd = compiled_body;
        if let Value::Object(ref mut map) = wire_cmd {
            map.insert("id".to_string(), json!(id));
            map.insert("commandKey".to_string(), json!(keys.command_key));
            if let Some(ref sid) = bound_session_id {
                map.insert("sessionId".to_string(), json!(sid));
            }
            if bound_build_id > 0 {
                map.insert("buildId".to_string(), json!(bound_build_id));
            }
        }

        st.pending.push_back(QueuedCommand {
            id: id.clone(),
            target_session_id: bound_session_id,
            target_build_id: bound_build_id,
            enqueued_at_ms: now,
            payload: wire_cmd,
        });
        store_result_locked(
            &mut st,
            StoredCommandResult {
                id: id.clone(),
                status: "pending".to_string(),
                created_at_ms: now,
                result: None,
                error: None,
            },
        );
        self.condvar.notify_all();
        Ok((id, summary))
    }

    /// Studio long-poll endpoint (`POST /v1/commands`).
    pub fn poll_commands(
        &self,
        poll_key: Option<&str>,
        session_id: &str,
        build_id: u64,
        revision: &str,
        wait_ms: u64,
    ) -> Result<Vec<Value>, &'static str> {
        if self.read_only {
            return Err("companion server is running in --read-only mode");
        }
        if !self.verify_poll_key(poll_key) {
            return Err("invalid or missing pollKey");
        }
        let capped_wait = Duration::from_millis(wait_ms.min(MAX_LONG_POLL_MS));
        let deadline = Instant::now() + capped_wait;

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let session_changed =
            st.active_poller_session.as_deref() != (!session_id.is_empty()).then_some(session_id);
        st.active_poller_session = if session_id.is_empty() {
            None
        } else {
            Some(session_id.to_string())
        };
        if build_id > 0 {
            st.active_poller_build_id = build_id;
        }
        if !revision.is_empty() {
            st.active_poller_revision = Some(revision.to_string());
        } else if session_changed {
            st.active_poller_revision = None;
        }
        st.last_poll_instant = Some(Instant::now());
        st.active_waiters += 1;

        let matches_poller = |cmd: &QueuedCommand| -> bool {
            let sess_ok = match cmd.target_session_id.as_deref() {
                Some(expected) if !expected.is_empty() && !session_id.is_empty() => {
                    expected == session_id
                }
                Some(expected) if !expected.is_empty() && session_id.is_empty() => false,
                _ => true,
            };
            let build_ok =
                cmd.target_build_id == 0 || build_id == 0 || cmd.target_build_id == build_id;
            sess_ok && build_ok
        };

        loop {
            prune_expired_locked(&mut st, now_unix_ms());
            if st.pending.iter().any(&matches_poller) || st.shutting_down {
                break;
            }
            let now_inst = Instant::now();
            if now_inst >= deadline {
                break;
            }
            let remaining = deadline - now_inst;
            let (guard, timeout_res) = self
                .condvar
                .wait_timeout(st, remaining)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            st.last_poll_instant = Some(Instant::now());
            if timeout_res.timed_out() {
                break;
            }
        }

        st.active_waiters = st.active_waiters.saturating_sub(1);
        st.last_poll_instant = Some(Instant::now());

        let mut out = Vec::new();
        let mut remaining_queue = VecDeque::with_capacity(st.pending.len());
        while let Some(item) = st.pending.pop_front() {
            if matches_poller(&item) {
                out.push(item.payload);
            } else {
                remaining_queue.push_back(item);
            }
        }
        st.pending = remaining_queue;
        Ok(out)
    }

    /// Studio result report endpoint (`POST /v1/commands/result`).
    pub fn complete_command(
        &self,
        poll_key: Option<&str>,
        id: &str,
        ok: bool,
        result: Option<Value>,
        error: Option<String>,
    ) -> Result<bool, &'static str> {
        if self.read_only {
            return Err("companion server is running in --read-only mode");
        }
        if !self.verify_poll_key(poll_key) {
            return Err("invalid or missing pollKey");
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_poll_instant = Some(Instant::now());
        if let Some(rec) = st.results.get_mut(id) {
            rec.status = if ok {
                "completed".to_string()
            } else {
                "failed".to_string()
            };
            rec.result = result;
            rec.error = error;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn get_command_status(&self, id: &str) -> Option<CommandStatusOut> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired_locked(&mut st, now_unix_ms());
        st.results.get(id).map(|rec| CommandStatusOut {
            ok: rec.status == "completed" || rec.status == "pending",
            id: rec.id.clone(),
            status: rec.status.clone(),
            result: rec.result.clone(),
            error: rec.error.clone(),
        })
    }
}

fn is_poller_live_locked(st: &CommandHubState) -> bool {
    if st.shutting_down {
        return false;
    }
    if st.active_waiters > 0 {
        return true;
    }
    st.last_poll_instant
        .is_some_and(|t| t.elapsed() <= Duration::from_millis(POLLER_LIVE_WINDOW_MS))
}

fn prune_expired_locked(st: &mut CommandHubState, now_ms: u64) {
    while let Some(front) = st.pending.front() {
        if now_ms.saturating_sub(front.enqueued_at_ms) > COMMAND_TTL_MS {
            let expired = st.pending.pop_front().unwrap();
            if let Some(rec) = st.results.get_mut(&expired.id)
                && rec.status == "pending"
            {
                rec.status = "timeout".to_string();
                rec.error = Some("command expired before Studio picked it up".to_string());
            }
        } else {
            break;
        }
    }
    for rec in st.results.values_mut() {
        if rec.status == "pending"
            && now_ms.saturating_sub(rec.created_at_ms) > COMMAND_TTL_MS + 5_000
        {
            rec.status = "timeout".to_string();
            rec.error = Some("timed out waiting for Studio command execution".to_string());
        }
    }
}

fn store_result_locked(st: &mut CommandHubState, rec: StoredCommandResult) {
    let id = rec.id.clone();
    st.results.insert(id.clone(), rec);
    st.result_order.push_back(id);
    while st.result_order.len() > MAX_STORED_RESULTS {
        if let Some(old_id) = st.result_order.pop_front() {
            st.results.remove(&old_id);
        }
    }
}

fn lookup_state<'a>(
    index: &'a EndpointIndex,
    raw: &str,
) -> Result<&'a DeclaredStateInfo, CommandSubmitError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CommandSubmitError::BadRequest(
            "missing `store` name".to_string(),
        ));
    }
    let normalized = trimmed.replace('.', "::");
    if let Some(st) = index
        .states
        .get(trimmed)
        .or_else(|| index.states.get(&normalized))
    {
        return Ok(st);
    }
    // Case-insensitive fallback if unambiguous
    let matches: Vec<&DeclaredStateInfo> = index
        .states
        .values()
        .filter(|s| s.key.eq_ignore_ascii_case(trimmed) || s.key.eq_ignore_ascii_case(&normalized))
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0]);
    }
    Err(CommandSubmitError::BadRequest(format!(
        "unknown state store `{trimmed}`"
    )))
}

fn lookup_endpoint<'a>(
    index: &'a EndpointIndex,
    raw: &str,
) -> Result<&'a DeclaredEndpointInfo, CommandSubmitError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CommandSubmitError::BadRequest(
            "missing `endpoint` name".to_string(),
        ));
    }
    let normalized = trimmed.replace('.', "::");
    if let Some(ep) = index
        .endpoints
        .get(trimmed)
        .or_else(|| index.endpoints.get(&normalized))
    {
        return Ok(ep);
    }
    let matches: Vec<&DeclaredEndpointInfo> = index
        .endpoints
        .values()
        .filter(|e| e.key.eq_ignore_ascii_case(trimmed) || e.key.eq_ignore_ascii_case(&normalized))
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0]);
    }
    Err(CommandSubmitError::BadRequest(format!(
        "unknown endpoint `{trimmed}`"
    )))
}

fn compile_map_key_for_kind(key_val: &Value, key_kind: MapKeyKind) -> Result<Value, String> {
    match key_kind {
        MapKeyKind::Player => compile_player_selector_tagged(key_val),
        MapKeyKind::String => key_val
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| json!({ "k": "str", "v": s }))
            .ok_or_else(|| "expected non-empty string key".to_string()),
        MapKeyKind::Number => {
            let n = if let Some(f) = key_val.as_f64() {
                f
            } else if let Some(s) = key_val.as_str() {
                s.trim()
                    .parse::<f64>()
                    .map_err(|_| format!("expected integer map key, got \"{s}\""))?
            } else {
                return Err("expected integer map key".to_string());
            };
            if !n.is_finite() || n.fract() != 0.0 {
                return Err(format!("number map key must be a finite integer, got {n}"));
            }
            Ok(json!({ "k": "num", "v": n }))
        }
    }
}

fn compile_command_payload(
    req: &SubmitCommandRequest,
    index: &EndpointIndex,
) -> Result<(Value, String), CommandSubmitError> {
    match req.kind.as_str() {
        "setState" => {
            let store_raw = req
                .store
                .as_deref()
                .ok_or_else(|| CommandSubmitError::BadRequest("missing `store`".to_string()))?;
            let decl = lookup_state(index, store_raw)?;
            let state_kind = match decl.state_kind.as_str() {
                "state" => StateKind::Global,
                "playerState" => StateKind::Player,
                "savedState" => StateKind::SavedPlayer,
                "mirrorState" => StateKind::MirrorPlayer,
                "publicMap" => StateKind::PublicMap,
                "privateMap" => StateKind::PrivateMap,
                _ => {
                    return Err(CommandSubmitError::BadRequest(format!(
                        "unsupported state kind `{}`",
                        decl.state_kind
                    )));
                }
            };
            if state_kind == StateKind::MirrorPlayer {
                return Err(CommandSubmitError::BadRequest(format!(
                    "`{}` is a `RoGrid.mirrorState` (read-only in Inspector; mutate through your DataStore library)",
                    decl.key.replace("::", ".")
                )));
            }
            if state_kind == StateKind::SavedPlayer {
                return Err(CommandSubmitError::BadRequest(format!(
                    "`{}` is a `RoGrid.savedState` (read-only in Inspector by default to protect DataStore saves)",
                    decl.key.replace("::", ".")
                )));
            }
            let action = req.action.as_deref().unwrap_or("patch");
            if !matches!(action, "patch" | "replace" | "add" | "remove") {
                return Err(CommandSubmitError::BadRequest(format!(
                    "invalid setState action `{action}` (expected patch, replace, add, or remove)"
                )));
            }

            let mut target_player: Option<Value> = None;
            let mut target_key: Option<Value> = None;
            let mut target_label = decl.key.replace("::", ".");

            match state_kind {
                StateKind::Global => {
                    if matches!(action, "add" | "remove") {
                        return Err(CommandSubmitError::BadRequest(
                            "`add`/`remove` only applies to string/number maps".to_string(),
                        ));
                    }
                }
                StateKind::Player | StateKind::SavedPlayer | StateKind::MirrorPlayer => {
                    if matches!(action, "add" | "remove") {
                        return Err(CommandSubmitError::BadRequest(
                            "`add`/`remove` does not apply to `RoGrid.playerState`".to_string(),
                        ));
                    }
                    let p_val = req.player.as_ref().ok_or_else(|| {
                        CommandSubmitError::BadRequest(
                            "`playerState` requires `player` (name or UserId)".to_string(),
                        )
                    })?;
                    let compiled_p = compile_player_selector_tagged(p_val)
                        .map_err(CommandSubmitError::BadRequest)?;
                    target_label.push_str(&format!("[{}]", p_val));
                    target_player = Some(compiled_p);
                }
                StateKind::PublicMap | StateKind::PrivateMap => {
                    let key_kind = decl.map_key_kind.ok_or_else(|| {
                        CommandSubmitError::BadRequest(
                            "missing keyKind metadata on map".to_string(),
                        )
                    })?;
                    if key_kind == MapKeyKind::Player && matches!(action, "add" | "remove") {
                        return Err(CommandSubmitError::BadRequest(
                            "Player-keyed maps manage rows automatically and do not support `add` or `remove`".to_string(),
                        ));
                    }
                    let raw_k = req.key.as_ref().or(req.player.as_ref()).ok_or_else(|| {
                        CommandSubmitError::BadRequest(format!(
                            "`{}` requires `key` ({})",
                            decl.state_kind,
                            key_kind.as_str()
                        ))
                    })?;
                    let compiled_k = compile_map_key_for_kind(raw_k, key_kind)
                        .map_err(CommandSubmitError::BadRequest)?;
                    target_label.push_str(&format!("[{}]", raw_k));
                    target_key = Some(compiled_k);
                }
            }

            let root_ty = decl.value_type_ir.as_ref().ok_or_else(|| {
                CommandSubmitError::BadRequest(format!(
                    "type schema unavailable for `{}`",
                    decl.key
                ))
            })?;

            let mut body = serde_json::Map::new();
            body.insert("kind".to_string(), json!("setState"));
            body.insert("store".to_string(), json!(decl.key));
            body.insert("stateKind".to_string(), json!(decl.state_kind));
            if let Some(kk) = decl.map_key_kind {
                body.insert("keyKind".to_string(), json!(kk.as_str()));
            }
            body.insert("action".to_string(), json!(action));
            if let Some(p) = target_player {
                body.insert("player".to_string(), p);
            }
            if let Some(k) = target_key {
                body.insert("key".to_string(), k);
            }

            match action {
                "patch" => {
                    let ops = req.ops.as_ref().ok_or_else(|| {
                        CommandSubmitError::BadRequest("`patch` action requires `ops`".to_string())
                    })?;
                    if ops.is_empty() || ops.len() > MAX_OPS_PER_COMMAND {
                        return Err(CommandSubmitError::BadRequest(format!(
                            "`ops` must contain between 1 and {MAX_OPS_PER_COMMAND} operations"
                        )));
                    }
                    let mut compiled_ops = Vec::with_capacity(ops.len());
                    for op in ops {
                        let (target_ty, can_unset, tagged_path) =
                            resolve_path_type(root_ty, &op.path)
                                .map_err(CommandSubmitError::BadRequest)?;
                        match op.op.as_str() {
                            "set" => {
                                let raw_v = op.value.as_ref().ok_or_else(|| {
                                    CommandSubmitError::BadRequest(format!(
                                        "op `set` on `{}` requires `value`",
                                        op.path.join(".")
                                    ))
                                })?;
                                let tagged_v = compile_json_to_tagged_value(raw_v, target_ty)
                                    .map_err(|e| {
                                        CommandSubmitError::BadRequest(format!(
                                            "{}: {e}",
                                            op.path.join(".")
                                        ))
                                    })?;
                                compiled_ops.push(json!({
                                    "op": "set",
                                    "path": tagged_path,
                                    "value": tagged_v,
                                }));
                            }
                            "unset" => {
                                if !can_unset {
                                    return Err(CommandSubmitError::BadRequest(format!(
                                        "cannot unset non-optional field `{}`",
                                        op.path.join(".")
                                    )));
                                }
                                compiled_ops.push(json!({
                                    "op": "unset",
                                    "path": tagged_path,
                                }));
                            }
                            other => {
                                return Err(CommandSubmitError::BadRequest(format!(
                                    "unknown patch op `{other}` (expected `set` or `unset`)"
                                )));
                            }
                        }
                    }
                    body.insert("ops".to_string(), Value::Array(compiled_ops));
                    let summary = format!("set-state {target_label} ({} op(s))", ops.len());
                    Ok((Value::Object(body), summary))
                }
                "replace" => {
                    let raw_v = req.value.as_ref().ok_or_else(|| {
                        CommandSubmitError::BadRequest(
                            "`replace` action requires `value`".to_string(),
                        )
                    })?;
                    let tagged_v = compile_json_to_tagged_value(raw_v, root_ty)
                        .map_err(CommandSubmitError::BadRequest)?;
                    body.insert("value".to_string(), tagged_v);
                    let summary = format!("set-state {target_label} (replace)");
                    Ok((Value::Object(body), summary))
                }
                "add" => {
                    if let Some(raw_v) = req.value.as_ref() {
                        let tagged_v = compile_json_to_tagged_value(raw_v, root_ty)
                            .map_err(CommandSubmitError::BadRequest)?;
                        body.insert("value".to_string(), tagged_v);
                    }
                    let summary = format!("set-state {target_label} (add row)");
                    Ok((Value::Object(body), summary))
                }
                "remove" => {
                    let summary = format!("set-state {target_label} (remove row)");
                    Ok((Value::Object(body), summary))
                }
                _ => unreachable!(),
            }
        }

        "setViewers" => {
            let store_raw = req
                .store
                .as_deref()
                .ok_or_else(|| CommandSubmitError::BadRequest("missing `store`".to_string()))?;
            let decl = lookup_state(index, store_raw)?;
            if decl.state_kind != "privateMap" {
                return Err(CommandSubmitError::BadRequest(format!(
                    "`{}` is a `{}`, not a `privateMap`",
                    decl.key, decl.state_kind
                )));
            }
            let key_kind = decl.map_key_kind.ok_or_else(|| {
                CommandSubmitError::BadRequest("missing keyKind metadata on privateMap".to_string())
            })?;
            let raw_k = req.key.as_ref().or(req.player.as_ref()).ok_or_else(|| {
                CommandSubmitError::BadRequest("`setViewers` requires `key`".to_string())
            })?;
            let compiled_k = compile_map_key_for_kind(raw_k, key_kind)
                .map_err(CommandSubmitError::BadRequest)?;
            let raw_viewers = req.viewers.as_ref().ok_or_else(|| {
                CommandSubmitError::BadRequest("`setViewers` requires `viewers` array".to_string())
            })?;
            if raw_viewers.len() > MAX_VIEWERS_PER_COMMAND {
                return Err(CommandSubmitError::BadRequest(format!(
                    "too many viewers (max {MAX_VIEWERS_PER_COMMAND})"
                )));
            }
            let mut compiled_viewers = Vec::with_capacity(raw_viewers.len());
            for v in raw_viewers {
                compiled_viewers.push(
                    compile_player_selector_tagged(v).map_err(CommandSubmitError::BadRequest)?,
                );
            }
            let summary = format!(
                "set-viewers {}[{}] ({} viewer(s))",
                decl.key.replace("::", "."),
                raw_k,
                compiled_viewers.len()
            );
            Ok((
                json!({
                    "kind": "setViewers",
                    "store": decl.key,
                    "keyKind": key_kind.as_str(),
                    "key": compiled_k,
                    "viewers": compiled_viewers,
                }),
                summary,
            ))
        }

        "callEndpoint" => {
            let ep_raw = req
                .endpoint
                .as_deref()
                .ok_or_else(|| CommandSubmitError::BadRequest("missing `endpoint`".to_string()))?;
            let decl = lookup_endpoint(index, ep_raw)?;
            if decl.direction != "c2s" {
                return Err(CommandSubmitError::BadRequest(format!(
                    "`{}` is a server-to-client endpoint; only client-to-server (`c2s`) endpoints can be invoked",
                    decl.key.replace("::", ".")
                )));
            }
            let p_val = req.player.as_ref().ok_or_else(|| {
                CommandSubmitError::BadRequest(
                    "`callEndpoint` requires `player` (name or UserId)".to_string(),
                )
            })?;
            let compiled_p =
                compile_player_selector_tagged(p_val).map_err(CommandSubmitError::BadRequest)?;
            let raw_args = req.args.as_deref().unwrap_or(&[]);

            let compiled_args: Vec<Value> = if req.raw {
                if decl.wire != "standard" {
                    return Err(CommandSubmitError::BadRequest(format!(
                        "`--raw` is only supported on `wire = \"standard\"` endpoints (`{}` uses `buffer` wire)",
                        decl.key.replace("::", ".")
                    )));
                }
                raw_args
                    .iter()
                    .map(|v| json!({ "k": "raw", "v": v }))
                    .collect()
            } else {
                if raw_args.len() > decl.param_type_irs.len() {
                    return Err(CommandSubmitError::BadRequest(format!(
                        "`{}` expects at most {} argument(s), got {}",
                        decl.key.replace("::", "."),
                        decl.param_type_irs.len(),
                        raw_args.len()
                    )));
                }
                let mut out = Vec::with_capacity(decl.param_type_irs.len());
                for (idx, param_ty) in decl.param_type_irs.iter().enumerate() {
                    let arg_val = raw_args.get(idx).unwrap_or(&Value::Null);
                    if raw_args.get(idx).is_none()
                        && !matches!(param_ty, TypeIR::Optional(_) | TypeIR::Nil)
                    {
                        let p_name = decl
                            .params
                            .get(idx)
                            .map(|p| p.name.as_str())
                            .unwrap_or("arg");
                        return Err(CommandSubmitError::BadRequest(format!(
                            "missing required argument #{} (`{p_name}: {}`)",
                            idx + 1,
                            param_ty.to_luau_type()
                        )));
                    }
                    let compiled =
                        compile_json_to_tagged_value(arg_val, param_ty).map_err(|e| {
                            let p_name = decl
                                .params
                                .get(idx)
                                .map(|p| p.name.as_str())
                                .unwrap_or("arg");
                            CommandSubmitError::BadRequest(format!(
                                "arg #{} (`{p_name}`): {e}",
                                idx + 1
                            ))
                        })?;
                    out.push(compiled);
                }
                out
            };

            let summary = format!(
                "call {} as {}{}",
                decl.key.replace("::", "."),
                p_val,
                if req.raw { " (--raw)" } else { "" }
            );
            Ok((
                json!({
                    "kind": "callEndpoint",
                    "endpoint": decl.key,
                    "endpointKind": decl.kind,
                    "player": compiled_p,
                    "args": compiled_args,
                    "argCount": compiled_args.len(),
                    "raw": req.raw,
                }),
                summary,
            ))
        }

        other => Err(CommandSubmitError::BadRequest(format!(
            "unknown command kind `{other}` (expected setState, setViewers, or callEndpoint)"
        ))),
    }
}
