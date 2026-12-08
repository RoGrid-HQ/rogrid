use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::Result;

use crate::config::{DEFAULT_MAX_BATCH_MESSAGES, DEFAULT_MAX_PACKET_BYTES};
use crate::emitter::codecs::CodecEmitter;
use crate::ir::{EndpointDef, EndpointKind, EndpointWire, ProjectIR, StateKind, TypeIR};

/// Renders a Luau string literal safely escaped for generated `.luau` files.
/// Escapes all ASCII control characters (`0x00..=0x1F`, `0x7F`) unambiguously using `\xHH`.
pub fn luau_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) <= 0x1F || (c as u32) == 0x7F => {
                write!(out, "\\x{:02X}", c as u32).unwrap();
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Generates a Luau validator expression referencing `Validators.*` from a `TypeIR`.
pub fn render_validator_expr(ty: &TypeIR) -> String {
    render_validator_expr_inner(ty, false)
}

/// Generates a DataStore-safe Luau validator expression:
/// - Validates UTF-8 on every string value and map key (`Validators.utf8String`)
/// - Rejects metatable-bearing tables and circular structures (`Validators.plain*`)
pub fn render_datastore_validator_expr(ty: &TypeIR) -> String {
    render_validator_expr_inner(ty, true)
}

fn render_validator_expr_inner(ty: &TypeIR, datastore_safe: bool) -> String {
    match ty {
        TypeIR::Boolean => "Validators.boolean".to_string(),
        TypeIR::Number => "Validators.number".to_string(),
        TypeIR::CompactNumber(k) => format!("Validators.{}", k.as_str()),
        TypeIR::String => {
            if datastore_safe {
                "Validators.utf8String".to_string()
            } else {
                "Validators.string".to_string()
            }
        }
        TypeIR::Buffer => "Validators.buffer".to_string(),
        TypeIR::Nil => "Validators.nilType".to_string(),
        TypeIR::LiteralBool(b) => format!("Validators.literal({b})"),
        TypeIR::LiteralString(s) => format!("Validators.literal({})", luau_string_literal(s)),
        TypeIR::LiteralNumber(n) => format!("Validators.literal({n})"),
        TypeIR::RobloxDataType(dt) => {
            format!("Validators.datatype({})", luau_string_literal(dt))
        }
        TypeIR::RobloxInstance(cls) => {
            format!("Validators.instance({})", luau_string_literal(cls))
        }
        TypeIR::RobloxEnum(e) => format!("Validators.enum({})", luau_string_literal(e)),
        TypeIR::RobloxEnumItem {
            enum_name,
            item_name,
        } => format!(
            "Validators.enumItem({}, {})",
            luau_string_literal(enum_name),
            luau_string_literal(item_name)
        ),
        TypeIR::Optional(inner) => format!(
            "Validators.optional({})",
            render_validator_expr_inner(inner, datastore_safe)
        ),
        TypeIR::Array(elem) => format!(
            "Validators.{}({})",
            if datastore_safe {
                "plainArray"
            } else {
                "array"
            },
            render_validator_expr_inner(elem, datastore_safe)
        ),
        TypeIR::Map { key, value } => format!(
            "Validators.{}({}, {})",
            if datastore_safe { "plainMap" } else { "map" },
            render_validator_expr_inner(key, datastore_safe),
            render_validator_expr_inner(value, datastore_safe)
        ),
        TypeIR::Record(fields) => {
            let fn_name = if datastore_safe {
                "plainRecord"
            } else {
                "record"
            };
            if fields.is_empty() {
                return format!("Validators.{fn_name}({{}})");
            }
            let parts: Vec<String> = fields
                .iter()
                .map(|f| {
                    format!(
                        "[{}] = {}",
                        luau_string_literal(&f.name),
                        render_validator_expr_inner(&f.ty, datastore_safe)
                    )
                })
                .collect();
            format!("Validators.{fn_name}({{ {} }})", parts.join(", "))
        }
        TypeIR::Union(variants) => {
            let parts: Vec<String> = variants
                .iter()
                .map(|v| render_validator_expr_inner(v, datastore_safe))
                .collect();
            format!("Validators.union({{ {} }})", parts.join(", "))
        }
    }
}

/// Generates a compact type-directed reconcile descriptor for `RoGrid.savedState`.
/// Only fills missing required `Record` fields (never `Optional`, `Map`, `Array`, or `Union`).
fn render_reconcile_shape_expr(ty: &TypeIR) -> Option<String> {
    let TypeIR::Record(fields) = ty else {
        return None;
    };
    let mut parts = Vec::new();
    for f in fields {
        if matches!(f.ty, TypeIR::Optional(_) | TypeIR::Nil) {
            continue;
        }
        let val_expr = match &f.ty {
            TypeIR::Record(_) => {
                render_reconcile_shape_expr(&f.ty).unwrap_or_else(|| "true".to_string())
            }
            _ => "true".to_string(),
        };
        parts.push(format!("[{}] = {}", luau_string_literal(&f.name), val_expr));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!("{{ {} }}", parts.join(", ")))
}

fn render_endpoint_schema(
    buf: &mut String,
    ep: &EndpointDef,
    codecs: Option<&mut CodecEmitter>,
    batch_id: Option<usize>,
    reply_batch_id: Option<usize>,
) {
    let param_validators: Vec<String> = ep
        .params
        .iter()
        .map(|p| render_validator_expr(&p.ty))
        .collect();

    writeln!(buf, "\t\t\t[{}] = {{", luau_string_literal(&ep.name)).unwrap();
    writeln!(
        buf,
        "\t\t\t\tkind = {},",
        luau_string_literal(ep.kind.as_str())
    )
    .unwrap();
    if ep.options.batch == Some(false) {
        writeln!(buf, "\t\t\t\tbatch = false,").unwrap();
    }
    writeln!(
        buf,
        "\t\t\t\tvalidateArgs = Validators.tuple({{ {} }}),",
        param_validators.join(", ")
    )
    .unwrap();
    if ep.kind == EndpointKind::Request
        && let Some(ret_ty) = &ep.return_type
    {
        writeln!(
            buf,
            "\t\t\t\tvalidateReturn = {},",
            render_validator_expr(ret_ty)
        )
        .unwrap();
    }
    if let (Some(ce), Some(bid)) = (codecs, batch_id) {
        ce.render_batch_codecs(buf, ep, bid, reply_batch_id, false);
    }
    writeln!(buf, "\t\t\t}},").unwrap();
}

fn render_endpoint_schema_buffer(
    buf: &mut String,
    ep: &EndpointDef,
    codecs: &mut CodecEmitter,
    batch_id: Option<usize>,
    reply_batch_id: Option<usize>,
) {
    writeln!(buf, "\t\t\t[{}] = {{", luau_string_literal(&ep.name)).unwrap();
    writeln!(
        buf,
        "\t\t\t\tkind = {},",
        luau_string_literal(ep.kind.as_str())
    )
    .unwrap();
    writeln!(buf, "\t\t\t\twire = \"buffer\",").unwrap();
    if ep.options.batch == Some(false) {
        writeln!(buf, "\t\t\t\tbatch = false,").unwrap();
    }
    codecs.render_endpoint_codecs(buf, ep);
    if let Some(bid) = batch_id {
        codecs.render_batch_codecs(buf, ep, bid, reply_batch_id, true);
    }
    writeln!(buf, "\t\t\t}},").unwrap();
}

/// Emits `.rogrid/out/ReplicatedStorage/RoGrid/Schema.luau`.
pub fn emit_schema(ir: &ProjectIR, out_dir: &Path) -> Result<()> {
    let schema_path = out_dir
        .join("ReplicatedStorage")
        .join("RoGrid")
        .join("Schema.luau");

    let any_buffer = ir.has_any_buffer_codec();
    let binary_state = ir.uses_binary_state_wire();
    let reliable_batch = ir.uses_reliable_batch();
    let mut codec_emitter = if any_buffer {
        Some(CodecEmitter::new(ir.max_packet_bytes))
    } else {
        None
    };

    // Assign deterministic 1-based batch IDs for adaptive reliable frame-batching:
    // - C->S: all batched server endpoints sorted by (module_path, ep.name): 1..=N_c2s
    // - S->C: all batched client events 1..=C, followed by batched server request replies C+1..=C+R
    //         (ID 0 is reserved for inline embedded binary state deltas).
    let mut c2s_batch_ids: std::collections::BTreeMap<(String, String), usize> =
        std::collections::BTreeMap::new();
    let mut s2c_client_batch_ids: std::collections::BTreeMap<(String, String), usize> =
        std::collections::BTreeMap::new();
    let mut s2c_reply_batch_ids: std::collections::BTreeMap<(String, String), usize> =
        std::collections::BTreeMap::new();
    if reliable_batch {
        for m in ir.server_endpoint_modules() {
            for ep in &m.endpoints {
                if ep.batched {
                    c2s_batch_ids.insert((m.module_path.clone(), ep.name.clone()), 0);
                    if ep.kind == EndpointKind::Request {
                        s2c_reply_batch_ids.insert((m.module_path.clone(), ep.name.clone()), 0);
                    }
                }
            }
        }
        for m in ir.client_endpoint_modules() {
            for ep in &m.endpoints {
                if ep.batched {
                    s2c_client_batch_ids.insert((m.module_path.clone(), ep.name.clone()), 0);
                }
            }
        }
        for (idx, id) in c2s_batch_ids.values_mut().enumerate() {
            *id = idx + 1;
        }
        let mut next_s2c = 1usize;
        for id in s2c_client_batch_ids.values_mut() {
            *id = next_s2c;
            next_s2c += 1;
        }
        for id in s2c_reply_batch_ids.values_mut() {
            *id = next_s2c;
            next_s2c += 1;
        }
    }

    // Assign deterministic 1-based binary state IDs:
    // global/publicMap states 1..=G, playerState/privateMap states G+1..=G+P.
    let mut global_state_ids: std::collections::BTreeMap<(String, String), usize> =
        std::collections::BTreeMap::new();
    let mut player_state_ids: std::collections::BTreeMap<(String, String), usize> =
        std::collections::BTreeMap::new();
    if binary_state {
        for m in ir.server_state_modules() {
            for st in &m.states {
                match st.kind {
                    StateKind::Global | StateKind::PublicMap => {
                        global_state_ids.insert((m.module_path.clone(), st.name.clone()), 0);
                    }
                    StateKind::Player
                    | StateKind::SavedPlayer
                    | StateKind::MirrorPlayer
                    | StateKind::PrivateMap => {
                        player_state_ids.insert((m.module_path.clone(), st.name.clone()), 0);
                    }
                }
            }
        }
        let mut next_state_id = 1usize;
        for id in global_state_ids.values_mut() {
            *id = next_state_id;
            next_state_id += 1;
        }
        for id in player_state_ids.values_mut() {
            *id = next_state_id;
            next_state_id += 1;
        }
    }

    let mut body = String::new();
    writeln!(body, "return table.freeze({{").unwrap();
    writeln!(body, "\trevision = {},", luau_string_literal(&ir.revision)).unwrap();
    if reliable_batch {
        writeln!(body, "\treliableBatch = true,").unwrap();
        if ir.max_packet_bytes != DEFAULT_MAX_PACKET_BYTES {
            writeln!(body, "\tmaxPacketBytes = {},", ir.max_packet_bytes).unwrap();
        }
        if ir.max_batch_messages != DEFAULT_MAX_BATCH_MESSAGES {
            writeln!(body, "\tmaxBatchMessages = {},", ir.max_batch_messages).unwrap();
        }
    }
    if binary_state {
        writeln!(body, "\tstateWire = \"buffer\",").unwrap();
        writeln!(body, "\tglobalStateCount = {},", global_state_ids.len()).unwrap();
    }

    writeln!(body, "\tserver = {{").unwrap();
    for m in ir.server_endpoint_modules() {
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for ep in &m.endpoints {
            let key = (m.module_path.clone(), ep.name.clone());
            let bid = c2s_batch_ids.get(&key).copied();
            let rid = s2c_reply_batch_ids.get(&key).copied();
            if ep.wire == EndpointWire::Buffer {
                render_endpoint_schema_buffer(
                    &mut body,
                    ep,
                    codec_emitter.as_mut().unwrap(),
                    bid,
                    rid,
                );
            } else {
                render_endpoint_schema(&mut body, ep, codec_emitter.as_mut(), bid, rid);
            }
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    writeln!(body, "\tclient = {{").unwrap();
    for m in ir.client_endpoint_modules() {
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for ep in &m.endpoints {
            let key = (m.module_path.clone(), ep.name.clone());
            let bid = s2c_client_batch_ids.get(&key).copied();
            if ep.wire == EndpointWire::Buffer {
                render_endpoint_schema_buffer(
                    &mut body,
                    ep,
                    codec_emitter.as_mut().unwrap(),
                    bid,
                    None,
                );
            } else {
                render_endpoint_schema(&mut body, ep, codec_emitter.as_mut(), bid, None);
            }
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    // Emit global replicated state schemas
    writeln!(body, "\tstate = {{").unwrap();
    for m in ir.server_state_modules() {
        let globals: Vec<_> = m
            .states
            .iter()
            .filter(|s| s.kind == StateKind::Global)
            .collect();
        if globals.is_empty() {
            continue;
        }
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for st in globals {
            writeln!(body, "\t\t\t[{}] = {{", luau_string_literal(&st.name)).unwrap();
            writeln!(body, "\t\t\t\tkind = \"state\",").unwrap();
            writeln!(
                body,
                "\t\t\t\tvalidateValue = {},",
                render_validator_expr(&st.value_type)
            )
            .unwrap();
            if binary_state {
                let state_id = global_state_ids[&(m.module_path.clone(), st.name.clone())];
                let state_key = format!("{}::{}", m.module_path, st.name);
                codec_emitter.as_mut().unwrap().render_state_codecs(
                    &mut body,
                    state_id,
                    &state_key,
                    &st.value_type,
                );
            }
            writeln!(body, "\t\t\t}},").unwrap();
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    // Emit private per-player replicated state schemas
    writeln!(body, "\tplayerState = {{").unwrap();
    for m in ir.server_state_modules() {
        let player_states: Vec<_> = m
            .states
            .iter()
            .filter(|s| s.kind == StateKind::Player)
            .collect();
        if player_states.is_empty() {
            continue;
        }
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for st in player_states {
            writeln!(body, "\t\t\t[{}] = {{", luau_string_literal(&st.name)).unwrap();
            writeln!(body, "\t\t\t\tkind = \"playerState\",").unwrap();
            writeln!(
                body,
                "\t\t\t\tvalidateValue = {},",
                render_validator_expr(&st.value_type)
            )
            .unwrap();
            if binary_state {
                let state_id = player_state_ids[&(m.module_path.clone(), st.name.clone())];
                let state_key = format!("{}::{}", m.module_path, st.name);
                codec_emitter.as_mut().unwrap().render_state_codecs(
                    &mut body,
                    state_id,
                    &state_key,
                    &st.value_type,
                );
            }
            writeln!(body, "\t\t\t}},").unwrap();
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    // Emit saved per-player replicated state schemas (`RoGrid.savedState`)
    writeln!(body, "\tsavedState = {{").unwrap();
    for m in ir.server_state_modules() {
        let saved_states: Vec<_> = m
            .states
            .iter()
            .filter(|s| s.kind == StateKind::SavedPlayer)
            .collect();
        if saved_states.is_empty() {
            continue;
        }
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for st in saved_states {
            writeln!(body, "\t\t\t[{}] = {{", luau_string_literal(&st.name)).unwrap();
            writeln!(body, "\t\t\t\tkind = \"savedState\",").unwrap();
            writeln!(body, "\t\t\t\tmanaged = true,").unwrap();
            writeln!(
                body,
                "\t\t\t\tvalidateValue = {},",
                render_datastore_validator_expr(&st.value_type)
            )
            .unwrap();
            if let Some(shape_expr) = render_reconcile_shape_expr(&st.value_type) {
                writeln!(body, "\t\t\t\treconcileShape = {shape_expr},").unwrap();
            }
            if binary_state {
                let state_id = player_state_ids[&(m.module_path.clone(), st.name.clone())];
                let state_key = format!("{}::{}", m.module_path, st.name);
                codec_emitter.as_mut().unwrap().render_state_codecs(
                    &mut body,
                    state_id,
                    &state_key,
                    &st.value_type,
                );
            }
            writeln!(body, "\t\t\t}},").unwrap();
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    // Emit mirrored per-player replicated state schemas (`RoGrid.mirrorState`)
    writeln!(body, "\tmirrorState = {{").unwrap();
    for m in ir.server_state_modules() {
        let mirror_states: Vec<_> = m
            .states
            .iter()
            .filter(|s| s.kind == StateKind::MirrorPlayer)
            .collect();
        if mirror_states.is_empty() {
            continue;
        }
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for st in mirror_states {
            writeln!(body, "\t\t\t[{}] = {{", luau_string_literal(&st.name)).unwrap();
            writeln!(body, "\t\t\t\tkind = \"mirrorState\",").unwrap();
            writeln!(body, "\t\t\t\tmanaged = true,").unwrap();
            writeln!(
                body,
                "\t\t\t\tvalidateValue = {},",
                render_datastore_validator_expr(&st.value_type)
            )
            .unwrap();
            if binary_state {
                let state_id = player_state_ids[&(m.module_path.clone(), st.name.clone())];
                let state_key = format!("{}::{}", m.module_path, st.name);
                codec_emitter.as_mut().unwrap().render_state_codecs(
                    &mut body,
                    state_id,
                    &state_key,
                    &st.value_type,
                );
            }
            writeln!(body, "\t\t\t}},").unwrap();
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    // Emit public keyed map state schemas (wire representation is `{ [string]: Row }`)
    writeln!(body, "\tpublicMap = {{").unwrap();
    for m in ir.server_state_modules() {
        let public_maps: Vec<_> = m
            .states
            .iter()
            .filter(|s| s.kind == StateKind::PublicMap)
            .collect();
        if public_maps.is_empty() {
            continue;
        }
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for st in public_maps {
            let key_kind_str = st.key_kind.map(|k| k.as_str()).unwrap_or("string");
            writeln!(body, "\t\t\t[{}] = {{", luau_string_literal(&st.name)).unwrap();
            writeln!(body, "\t\t\t\tkind = \"publicMap\",").unwrap();
            writeln!(
                body,
                "\t\t\t\tkeyKind = {},",
                luau_string_literal(key_kind_str)
            )
            .unwrap();
            writeln!(
                body,
                "\t\t\t\tvalidateValue = {},",
                render_validator_expr(&st.value_type)
            )
            .unwrap();
            if binary_state {
                let state_id = global_state_ids[&(m.module_path.clone(), st.name.clone())];
                let state_key = format!("{}::{}", m.module_path, st.name);
                let wire_ty = TypeIR::Map {
                    key: Box::new(TypeIR::String),
                    value: Box::new(st.value_type.clone()),
                };
                codec_emitter
                    .as_mut()
                    .unwrap()
                    .render_state_codecs(&mut body, state_id, &state_key, &wire_ty);
            }
            writeln!(body, "\t\t\t}},").unwrap();
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    // Emit private keyed map state schemas (per-player filtered `{ [string]: Row }`)
    writeln!(body, "\tprivateMap = {{").unwrap();
    for m in ir.server_state_modules() {
        let private_maps: Vec<_> = m
            .states
            .iter()
            .filter(|s| s.kind == StateKind::PrivateMap)
            .collect();
        if private_maps.is_empty() {
            continue;
        }
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for st in private_maps {
            let key_kind_str = st.key_kind.map(|k| k.as_str()).unwrap_or("string");
            writeln!(body, "\t\t\t[{}] = {{", luau_string_literal(&st.name)).unwrap();
            writeln!(body, "\t\t\t\tkind = \"privateMap\",").unwrap();
            writeln!(
                body,
                "\t\t\t\tkeyKind = {},",
                luau_string_literal(key_kind_str)
            )
            .unwrap();
            writeln!(
                body,
                "\t\t\t\tvalidateValue = {},",
                render_validator_expr(&st.value_type)
            )
            .unwrap();
            if binary_state {
                let state_id = player_state_ids[&(m.module_path.clone(), st.name.clone())];
                let state_key = format!("{}::{}", m.module_path, st.name);
                let wire_ty = TypeIR::Map {
                    key: Box::new(TypeIR::String),
                    value: Box::new(st.value_type.clone()),
                };
                codec_emitter
                    .as_mut()
                    .unwrap()
                    .render_state_codecs(&mut body, state_id, &state_key, &wire_ty);
            }
            writeln!(body, "\t\t\t}},").unwrap();
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    // Emit client tag -> expectedClassName guards (serverTags stay server-only in RoGridBoot.server.luau)
    let client_tags = collect_unique_tag_classes(&ir.client_tag_modules());
    writeln!(body, "\tclientTags = {{").unwrap();
    for (tag, cls) in client_tags {
        writeln!(
            body,
            "\t\t[{}] = {},",
            luau_string_literal(&tag),
            luau_string_literal(&cls)
        )
        .unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    writeln!(body, "}})").unwrap();

    let mut buf = String::new();
    writeln!(buf, "--!strict").unwrap();
    writeln!(buf, "--!optimize 2").unwrap();
    if any_buffer {
        writeln!(buf, "--!native").unwrap();
    }
    writeln!(buf, "-- @generated by RoGrid. Do not edit by hand.").unwrap();
    writeln!(buf, "local Validators = require(\"./Validators\")").unwrap();
    if let Some(codecs) = codec_emitter {
        writeln!(buf, "local Codec = require(\"./Codec\")\n").unwrap();
        let defs = codecs.finish_definitions();
        if !defs.is_empty() {
            buf.push_str(&defs);
        }
    } else {
        writeln!(buf).unwrap();
    }
    buf.push_str(&body);

    if let Some(parent) = schema_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(schema_path, buf)?;
    Ok(())
}

/// Collects `(tag, expected_class)` pairs for runtime `IsA` checks.
/// If multiple handlers on the same realm bind the same tag with different classes
/// (or if any handler leaves the parameter unannotated), falls back to `"Instance"`
/// so no handler is falsely blocked.
pub fn collect_unique_tag_classes(
    modules: &[&crate::ir::ModuleIR],
) -> std::collections::BTreeMap<String, String> {
    let mut raw: std::collections::BTreeMap<String, Option<String>> =
        std::collections::BTreeMap::new();
    for m in modules {
        for tb in &m.tags {
            match raw.get(&tb.tag) {
                None => {
                    raw.insert(tb.tag.clone(), tb.expected_class.clone());
                }
                Some(Some(existing)) => {
                    if tb.expected_class.as_deref() != Some(existing.as_str()) {
                        raw.insert(tb.tag.clone(), Some("Instance".to_string()));
                    }
                }
                Some(None) => {
                    if tb.expected_class.is_some() {
                        raw.insert(tb.tag.clone(), Some("Instance".to_string()));
                    }
                }
            }
        }
    }
    raw.into_iter()
        .filter_map(|(tag, cls)| cls.map(|c| (tag, c)))
        .collect()
}
