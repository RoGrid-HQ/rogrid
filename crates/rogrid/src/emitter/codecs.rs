use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::config::{DEFAULT_MAX_PACKET_BYTES, WireEncoding};
use crate::emitter::validators::{luau_string_literal, render_validator_expr};
use crate::ir::{
    CompactNumberKind, EndpointDef, EndpointKind, EndpointWire, PropertyAccess, RecordField, TypeIR,
};

pub const MAX_UNRELIABLE_BYTES: usize = 1_024;
pub const MAX_ZERO_SIZE_BUDGET: usize = 4_096;
pub const MAX_REFS: usize = 2_048;

/// Returns true if `ty` contains a table-valued `Map` key (`Record`/`Array`/`Map`),
/// which buffer wire mode does not support.
pub fn has_unsupported_buffer_key(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::Optional(inner) | TypeIR::Array(inner) => has_unsupported_buffer_key(inner),
        TypeIR::Map { key, value } => {
            matches!(
                key.as_ref(),
                TypeIR::Record(_) | TypeIR::Array(_) | TypeIR::Map { .. }
            ) || has_unsupported_buffer_key(key)
                || has_unsupported_buffer_key(value)
        }
        TypeIR::Record(fields) => fields.iter().any(|f| has_unsupported_buffer_key(&f.ty)),
        TypeIR::Union(variants) => variants.iter().any(has_unsupported_buffer_key),
        _ => false,
    }
}

/// Returns true if `ty` (already normalized) meaningfully benefits from compact binary buffer
/// packing compared to Roblox's native RemoteEvent serializer.
fn contains_buffer_beneficial_type(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::CompactNumber(_)
        | TypeIR::Record(_)
        | TypeIR::Array(_)
        | TypeIR::Map { .. }
        | TypeIR::Union(_)
        | TypeIR::RobloxEnum(_)
        | TypeIR::RobloxEnumItem { .. }
        | TypeIR::LiteralBool(_)
        | TypeIR::LiteralString(_)
        | TypeIR::LiteralNumber(_)
        | TypeIR::Nil => true,
        TypeIR::RobloxDataType(dt) => matches!(
            dt.as_str(),
            "CFrame"
                | "CoordinateFrame"
                | "Faces"
                | "Axes"
                | "BrickColor"
                | "Vector2int16"
                | "Vector3int16"
                | "Region3int16"
        ),
        TypeIR::Optional(inner) => contains_buffer_beneficial_type(inner),
        _ => false,
    }
}

fn is_ref_only_type(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::RobloxInstance(_) => true,
        TypeIR::RobloxDataType(dt) => !is_native_datatype(dt),
        TypeIR::Optional(inner) => is_ref_only_type(inner),
        _ => false,
    }
}

/// Compile-time heuristic for `[network] wire = "auto"`:
/// - Falls back to `standard` if any type contains an unsupported table-valued map key.
/// - Picks `buffer` for all compatible `request` endpoints (compact requestId + reply envelope).
/// - Picks `standard` for 0-arg events/unreliables.
/// - Picks `buffer` if any parameter uses a compound or compactable type (`Record`, `Array`,
///   `Map`, `Union`, `Enum`, `CFrame`, `Faces`, `Axes`, `BrickColor`, `Vector*int16`,
///   `Region3int16`, literals) OR if there are 3+ non-ref parameters (beating per-arg type tags).
/// - Otherwise picks `standard` (zero buffer allocation/copy overhead on 1-2 plain args).
pub fn should_auto_use_buffer(ep: &EndpointDef) -> bool {
    if ep.params.iter().any(|p| has_unsupported_buffer_key(&p.ty)) {
        return false;
    }
    if ep
        .return_type
        .as_ref()
        .is_some_and(has_unsupported_buffer_key)
    {
        return false;
    }
    if ep.kind == EndpointKind::Request {
        return true;
    }
    if ep.params.is_empty() {
        return false;
    }

    let mut non_ref_count = 0usize;
    for p in &ep.params {
        let norm = normalize_type(&p.ty);
        if contains_buffer_beneficial_type(&norm) {
            return true;
        }
        if !is_ref_only_type(&norm) {
            non_ref_count += 1;
        }
    }
    non_ref_count >= 3
}

/// Resolves the concrete compile-time `EndpointWire` for `ep`.
/// Precedence:
/// 1. Explicit CLI force override (`rogrid eject --wire standard|buffer`)
/// 2. Per-endpoint `{ wire = "standard" | "buffer" }` option
/// 3. Project `[network] wire = "auto" | "standard" | "buffer"`
pub fn resolve_endpoint_wire(
    ep: &EndpointDef,
    project_wire: WireEncoding,
    cli_force_wire: Option<WireEncoding>,
) -> EndpointWire {
    if let Some(forced) = cli_force_wire {
        match forced {
            WireEncoding::Standard => return EndpointWire::Standard,
            WireEncoding::Buffer => return EndpointWire::Buffer,
            WireEncoding::Auto => {}
        }
    }
    if let Some(ep_override) = ep.options.wire {
        return ep_override;
    }
    match cli_force_wire.unwrap_or(project_wire) {
        WireEncoding::Standard => EndpointWire::Standard,
        WireEncoding::Buffer => EndpointWire::Buffer,
        WireEncoding::Auto => {
            if should_auto_use_buffer(ep) {
                EndpointWire::Buffer
            } else {
                EndpointWire::Standard
            }
        }
    }
}

/// Returns true if this Roblox datatype has a native binary encoder in `Codec.luau`.
pub fn is_native_datatype(dt: &str) -> bool {
    matches!(
        dt,
        "Vector3"
            | "Vector2"
            | "Vector3int16"
            | "Vector2int16"
            | "Color3"
            | "BrickColor"
            | "UDim"
            | "UDim2"
            | "CFrame"
            | "DateTime"
            | "Faces"
            | "Axes"
            | "Region3int16"
    )
}

/// Normalizes a `TypeIR` before codec codegen:
/// - `CoordinateFrame` -> `CFrame`
/// - Flattens nested `Union`s, lifts `Nil` / `Optional` inside `Union` to an outer `Optional`, deduplicates variants preserving first-declaration order
/// - Folds `Optional(Nil)` -> `Nil` and `Optional(Optional(T))` -> `Optional(T)`
/// - Simplifies `Array(Optional(T))` -> `Array(T)` and `Map{K, Optional(V)}` -> `Map{K, V}`
/// - Sorts `Record` fields canonically by field name for deterministic binary layouts
pub fn normalize_type(ty: &TypeIR) -> TypeIR {
    match ty {
        TypeIR::RobloxDataType(dt) if dt == "CoordinateFrame" => {
            TypeIR::RobloxDataType("CFrame".to_string())
        }
        TypeIR::Optional(inner) => match normalize_type(inner) {
            TypeIR::Nil => TypeIR::Nil,
            TypeIR::Optional(inner2) => TypeIR::Optional(inner2),
            other => TypeIR::Optional(Box::new(other)),
        },
        TypeIR::Array(elem) => match normalize_type(elem) {
            TypeIR::Optional(inner) => TypeIR::Array(inner),
            other => TypeIR::Array(Box::new(other)),
        },
        TypeIR::Map { key, value } => {
            let nk = normalize_type(key);
            let nv = match normalize_type(value) {
                TypeIR::Optional(inner) => *inner,
                other => other,
            };
            TypeIR::Map {
                key: Box::new(nk),
                value: Box::new(nv),
            }
        }
        TypeIR::Record(fields) => {
            let mut norm_fields: Vec<RecordField> = fields
                .iter()
                .map(|f| RecordField {
                    name: f.name.clone(),
                    ty: normalize_type(&f.ty),
                    access: PropertyAccess::ReadWrite,
                })
                .collect();
            norm_fields.sort_by(|a, b| a.name.cmp(&b.name));
            TypeIR::Record(norm_fields)
        }
        TypeIR::Union(variants) => {
            let mut flat: Vec<TypeIR> = Vec::new();
            let mut has_nil = false;
            let mut seen_keys: BTreeSet<String> = BTreeSet::new();

            fn push_variant(
                v: TypeIR,
                flat: &mut Vec<TypeIR>,
                has_nil: &mut bool,
                seen_keys: &mut BTreeSet<String>,
            ) {
                match v {
                    TypeIR::Nil => *has_nil = true,
                    TypeIR::Optional(inner) => {
                        *has_nil = true;
                        push_variant(*inner, flat, has_nil, seen_keys);
                    }
                    TypeIR::Union(sub) => {
                        for sv in sub {
                            push_variant(sv, flat, has_nil, seen_keys);
                        }
                    }
                    other => {
                        let key = serde_json::to_string(&other).unwrap_or_default();
                        if seen_keys.insert(key) {
                            flat.push(other);
                        }
                    }
                }
            }

            for v in variants {
                push_variant(normalize_type(v), &mut flat, &mut has_nil, &mut seen_keys);
            }

            let base = match flat.len() {
                0 => return TypeIR::Nil,
                1 => flat.pop().unwrap(),
                _ => TypeIR::Union(flat),
            };
            if has_nil {
                TypeIR::Optional(Box::new(base))
            } else {
                base
            }
        }
        other => other.clone(),
    }
}

struct RecordBitPlan {
    /// `(field_idx, is_bool)`. When `is_bool == false`, the field is `TypeIR::Optional(inner)`.
    bit_slots: Vec<(usize, bool)>,
    mask_bytes: usize,
}

fn is_folded_optional_string_union(inner: &TypeIR) -> bool {
    matches!(
        inner,
        TypeIR::Union(variants) if is_pure_string_literal_union(variants) && variants.len() <= 255
    )
}

fn analyze_record_bits(fields: &[RecordField]) -> RecordBitPlan {
    let mut eligible: Vec<(usize, bool)> = Vec::new();
    for (i, f) in fields.iter().enumerate() {
        match &f.ty {
            TypeIR::Boolean => eligible.push((i, true)),
            TypeIR::Optional(inner) if !is_folded_optional_string_union(inner) => {
                eligible.push((i, false));
            }
            _ => {}
        }
    }
    if eligible.len() >= 2 {
        let mask_bytes = eligible.len().div_ceil(8);
        RecordBitPlan {
            bit_slots: eligible,
            mask_bytes,
        }
    } else {
        RecordBitPlan {
            bit_slots: Vec::new(),
            mask_bytes: 0,
        }
    }
}

fn is_fast_inlineable(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::Boolean | TypeIR::Number | TypeIR::CompactNumber(_) => true,
        TypeIR::RobloxDataType(dt) => dt == "Vector3",
        TypeIR::Union(variants) => is_pure_string_literal_union(variants),
        _ => false,
    }
}

fn is_fast_inlineable_record(fields: &[RecordField]) -> bool {
    if fields.is_empty() {
        return false;
    }
    if fields.iter().any(|f| has_refs(&f.ty)) {
        return false;
    }
    let rec_ty = TypeIR::Record(fields.to_vec());
    if static_wire_size(&rec_ty).is_none() {
        return false;
    }
    fields.iter().all(|f| is_fast_inlineable(&f.ty))
}

fn is_luau_safe_ident(name: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in",
        "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
    ];
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !KEYWORDS.contains(&name)
}

fn luau_table_field_key(name: &str) -> String {
    if is_luau_safe_ident(name) {
        name.to_string()
    } else {
        format!("[{}]", luau_string_literal(name))
    }
}

/// Returns `Some(N)` if values of `ty` always occupy an exact fixed byte size `N` in the buffer.
pub fn static_wire_size(ty: &TypeIR) -> Option<usize> {
    match ty {
        TypeIR::Boolean => Some(1),
        TypeIR::Number => Some(8),
        TypeIR::CompactNumber(k) => Some(k.byte_size()),
        TypeIR::Nil
        | TypeIR::LiteralBool(_)
        | TypeIR::LiteralString(_)
        | TypeIR::LiteralNumber(_)
        | TypeIR::RobloxEnumItem { .. }
        | TypeIR::RobloxInstance(_) => Some(0),
        TypeIR::RobloxDataType(dt) => match dt.as_str() {
            "Vector3" | "Color3" | "Region3int16" => Some(12),
            "Vector2" | "UDim" | "DateTime" => Some(8),
            "UDim2" => Some(16),
            "Vector3int16" => Some(6),
            "Vector2int16" => Some(4),
            "BrickColor" => Some(2),
            "Faces" | "Axes" => Some(1),
            "CFrame" => None, // 13..49 bytes depending on rotation mode
            _ => Some(0),     // ref-carried datatype
        },
        TypeIR::Record(fields) => {
            let plan = analyze_record_bits(fields);
            let mut sum = plan.mask_bytes;
            for (i, f) in fields.iter().enumerate() {
                if let Some((_, is_bool)) = plan.bit_slots.iter().find(|(idx, _)| *idx == i) {
                    if *is_bool {
                        continue;
                    }
                    // Bitpacked optional: fixed only if inner is 0 bytes (e.g. Optional(Instance)).
                    if let TypeIR::Optional(inner) = &f.ty
                        && static_wire_size(inner) == Some(0)
                    {
                        continue;
                    }
                    return None;
                }
                sum = sum.checked_add(static_wire_size(&f.ty)?)?;
            }
            Some(sum)
        }
        TypeIR::Union(variants) => {
            if is_pure_string_literal_union(variants) {
                Some(if variants.len() <= 255 { 1 } else { 2 })
            } else {
                None
            }
        }
        TypeIR::Optional(inner) => match inner.as_ref() {
            TypeIR::Union(variants)
                if is_pure_string_literal_union(variants) && variants.len() <= 255 =>
            {
                Some(1)
            }
            _ => None,
        },
        TypeIR::String
        | TypeIR::Buffer
        | TypeIR::RobloxEnum(_)
        | TypeIR::Array(_)
        | TypeIR::Map { .. } => None,
    }
}

/// Minimum number of buffer bytes a valid encoded value of `ty` must consume.
pub fn min_wire_bytes(ty: &TypeIR) -> usize {
    match ty {
        TypeIR::Boolean => 1,
        TypeIR::Number => 8,
        TypeIR::CompactNumber(k) => k.byte_size(),
        TypeIR::String | TypeIR::Buffer | TypeIR::RobloxEnum(_) => 1,
        TypeIR::Array(_) | TypeIR::Map { .. } => 1,
        TypeIR::Optional(_) => 1,
        TypeIR::Union(variants) => {
            let tag = if variants.len() <= 255 { 1 } else { 2 };
            let min_var = variants.iter().map(min_wire_bytes).min().unwrap_or(0);
            tag + min_var
        }
        TypeIR::Record(fields) => {
            let plan = analyze_record_bits(fields);
            let mut sum = plan.mask_bytes;
            for (i, f) in fields.iter().enumerate() {
                if plan.bit_slots.iter().any(|(idx, _)| *idx == i) {
                    continue;
                }
                sum += min_wire_bytes(&f.ty);
            }
            sum
        }
        TypeIR::RobloxDataType(dt) => match dt.as_str() {
            "CFrame" => 13,
            "Vector3" | "Color3" | "Region3int16" => 12,
            "Vector2" | "UDim" | "DateTime" => 8,
            "UDim2" => 16,
            "Vector3int16" => 6,
            "Vector2int16" => 4,
            "BrickColor" => 2,
            "Faces" | "Axes" => 1,
            _ => 0,
        },
        TypeIR::Nil
        | TypeIR::LiteralBool(_)
        | TypeIR::LiteralString(_)
        | TypeIR::LiteralNumber(_)
        | TypeIR::RobloxEnumItem { .. }
        | TypeIR::RobloxInstance(_) => 0,
    }
}

/// Returns true if any subtree of `ty` carries a trailing vararg ref (`Instance` or non-native datatype).
pub fn has_refs(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::RobloxInstance(_) => true,
        TypeIR::RobloxDataType(dt) => !is_native_datatype(dt),
        TypeIR::Optional(inner) | TypeIR::Array(inner) => has_refs(inner),
        TypeIR::Map { key, value } => has_refs(key) || has_refs(value),
        TypeIR::Record(fields) => fields.iter().any(|f| has_refs(&f.ty)),
        TypeIR::Union(variants) => variants.iter().any(has_refs),
        _ => false,
    }
}

/// Minimum number of trailing vararg refs consumed by one value of `ty`.
pub fn min_refs(ty: &TypeIR) -> usize {
    match ty {
        TypeIR::RobloxInstance(_) => 1,
        TypeIR::RobloxDataType(dt) => usize::from(!is_native_datatype(dt)),
        TypeIR::Record(fields) => fields.iter().map(|f| min_refs(&f.ty)).sum(),
        TypeIR::Union(variants) => variants.iter().map(min_refs).min().unwrap_or(0),
        _ => 0,
    }
}

fn is_pure_string_literal_union(variants: &[TypeIR]) -> bool {
    !variants.is_empty()
        && variants
            .iter()
            .all(|v| matches!(v, TypeIR::LiteralString(_)))
}

#[derive(Clone, Copy)]
enum FailMode {
    Error,
    ReturnEncodeFalse,
    ReturnDecodeFalse,
}

impl FailMode {
    fn emit_fail(self, msg: &str) -> String {
        let lit = luau_string_literal(msg);
        match self {
            FailMode::Error => format!("error({lit}, 0)"),
            FailMode::ReturnEncodeFalse => format!("return false, {lit}, nil, 0"),
            FailMode::ReturnDecodeFalse => format!("return false, {lit}"),
        }
    }
}

/// Accumulates deduplicated codec helper functions, hoisted validators, enum caches,
/// and string-literal lookup tables for emission at the top of `Schema.luau`.
pub struct CodecEmitter {
    max_reliable_bytes: usize,
    prelude: String,
    helpers: String,
    type_helpers: BTreeMap<String, (String, String)>,
    validator_hoists: BTreeMap<String, String>,
    enum_hoists: BTreeMap<String, String>,
    str_union_hoists: BTreeMap<String, (String, String)>,
    next_id: usize,
    used_any_codec: bool,
}

impl Default for CodecEmitter {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_PACKET_BYTES)
    }
}

impl CodecEmitter {
    pub fn new(max_reliable_bytes: usize) -> Self {
        Self {
            max_reliable_bytes,
            prelude: String::new(),
            helpers: String::new(),
            type_helpers: BTreeMap::new(),
            validator_hoists: BTreeMap::new(),
            enum_hoists: BTreeMap::new(),
            str_union_hoists: BTreeMap::new(),
            next_id: 0,
            used_any_codec: false,
        }
    }

    fn emit_inline_write(
        &mut self,
        ty: &TypeIR,
        val_expr: &str,
        pre_ensured: bool,
        fail: FailMode,
        ind: &str,
        out: &mut String,
    ) {
        match ty {
            TypeIR::Boolean => {
                let err = fail.emit_fail("expected boolean");
                writeln!(
                    out,
                    "{ind}if type({val_expr}) ~= \"boolean\" then {err} end"
                )
                .unwrap();
                if !pre_ensured {
                    writeln!(out, "{ind}buf = _ensure(buf, off, 1, maxB)").unwrap();
                }
                writeln!(out, "{ind}_wU8(buf, off, if {val_expr} then 1 else 0)").unwrap();
                writeln!(out, "{ind}off += 1").unwrap();
            }
            TypeIR::Number => {
                let err = fail.emit_fail("expected finite number");
                writeln!(
                    out,
                    "{ind}if type({val_expr}) ~= \"number\" or {val_expr} * 0 ~= 0 then {err} end"
                )
                .unwrap();
                if !pre_ensured {
                    writeln!(out, "{ind}buf = _ensure(buf, off, 8, maxB)").unwrap();
                }
                writeln!(out, "{ind}_wF64(buf, off, {val_expr})").unwrap();
                writeln!(out, "{ind}off += 8").unwrap();
            }
            TypeIR::CompactNumber(k) => {
                let sz = k.byte_size();
                let wop = k.write_op();
                if let Some((min_v, max_v)) = k.int_bounds() {
                    let msg = format!("expected {} integer in [{min_v}, {max_v}]", k.as_str());
                    let err = fail.emit_fail(&msg);
                    writeln!(
                        out,
                        "{ind}if type({val_expr}) ~= \"number\" or {val_expr} < {min_v} or {val_expr} > {max_v} or {val_expr} % 1 ~= 0 then {err} end"
                    )
                    .unwrap();
                } else {
                    let err = fail.emit_fail("expected finite f32");
                    writeln!(
                        out,
                        "{ind}if type({val_expr}) ~= \"number\" or {val_expr} * 0 ~= 0 or {val_expr} > 3.4028234663852886e38 or {val_expr} < -3.4028234663852886e38 then {err} end"
                    )
                    .unwrap();
                }
                if !pre_ensured {
                    writeln!(out, "{ind}buf = _ensure(buf, off, {sz}, maxB)").unwrap();
                }
                writeln!(out, "{ind}{wop}(buf, off, {val_expr})").unwrap();
                writeln!(out, "{ind}off += {sz}").unwrap();
            }
            TypeIR::RobloxDataType(dt) if dt == "Vector3" => {
                let err_t = fail.emit_fail("expected Vector3");
                let err_f = fail.emit_fail("Vector3 contains non-finite component");
                writeln!(
                    out,
                    "{ind}if _typeof({val_expr}) ~= \"Vector3\" then {err_t} end"
                )
                .unwrap();
                writeln!(
                    out,
                    "{ind}local _vx, _vy, _vz = {val_expr}.X, {val_expr}.Y, {val_expr}.Z"
                )
                .unwrap();
                writeln!(
                    out,
                    "{ind}if (_vx * 0 + _vy * 0 + _vz * 0) ~= 0 then {err_f} end"
                )
                .unwrap();
                if !pre_ensured {
                    writeln!(out, "{ind}buf = _ensure(buf, off, 12, maxB)").unwrap();
                }
                writeln!(out, "{ind}_wF32(buf, off, _vx)").unwrap();
                writeln!(out, "{ind}_wF32(buf, off + 4, _vy)").unwrap();
                writeln!(out, "{ind}_wF32(buf, off + 8, _vz)").unwrap();
                writeln!(out, "{ind}off += 12").unwrap();
            }
            TypeIR::Union(variants) if is_pure_string_literal_union(variants) => {
                let use_u16 = variants.len() > 255;
                let w = if use_u16 { 2 } else { 1 };
                let wop = if use_u16 { "_wU16" } else { "_wU8" };
                let lits: Vec<&str> = variants
                    .iter()
                    .filter_map(|v| match v {
                        TypeIR::LiteralString(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                let (s2i, _) = self.hoist_str_union(&lits);
                let err = fail.emit_fail("invalid union literal");
                writeln!(
                    out,
                    "{ind}local _uidx = {s2i}[{val_expr}]; if _uidx == nil then {err} end"
                )
                .unwrap();
                if !pre_ensured {
                    writeln!(out, "{ind}buf = _ensure(buf, off, {w}, maxB)").unwrap();
                }
                writeln!(out, "{ind}{wop}(buf, off, _uidx)").unwrap();
                writeln!(out, "{ind}off += {w}").unwrap();
            }
            _ => unreachable!("emit_inline_write called on non-inlineable type"),
        }
    }

    fn emit_inline_read(
        &mut self,
        ty: &TypeIR,
        buf_expr: &str,
        dst_var: &str,
        fail: FailMode,
        ind: &str,
        out: &mut String,
    ) {
        match ty {
            TypeIR::Boolean => {
                let err = fail.emit_fail("invalid boolean byte");
                writeln!(out, "{ind}local _bb = _rU8({buf_expr}, off)").unwrap();
                writeln!(out, "{ind}if _bb > 1 then {err} end").unwrap();
                writeln!(out, "{ind}local {dst_var} = (_bb == 1)").unwrap();
                writeln!(out, "{ind}off += 1").unwrap();
            }
            TypeIR::Number => {
                let err = fail.emit_fail("non-finite f64");
                writeln!(out, "{ind}local {dst_var} = _rF64({buf_expr}, off)").unwrap();
                writeln!(out, "{ind}if {dst_var} * 0 ~= 0 then {err} end").unwrap();
                writeln!(out, "{ind}off += 8").unwrap();
            }
            TypeIR::CompactNumber(k) => {
                let sz = k.byte_size();
                let rop = k.read_op();
                writeln!(out, "{ind}local {dst_var} = {rop}({buf_expr}, off)").unwrap();
                if k == &CompactNumberKind::F32 {
                    let err = fail.emit_fail("non-finite f32");
                    writeln!(out, "{ind}if {dst_var} * 0 ~= 0 then {err} end").unwrap();
                }
                writeln!(out, "{ind}off += {sz}").unwrap();
            }
            TypeIR::RobloxDataType(dt) if dt == "Vector3" => {
                let err = fail.emit_fail("non-finite Vector3");
                writeln!(out, "{ind}local _vx = _rF32({buf_expr}, off)").unwrap();
                writeln!(out, "{ind}local _vy = _rF32({buf_expr}, off + 4)").unwrap();
                writeln!(out, "{ind}local _vz = _rF32({buf_expr}, off + 8)").unwrap();
                writeln!(
                    out,
                    "{ind}if (_vx * 0 + _vy * 0 + _vz * 0) ~= 0 then {err} end"
                )
                .unwrap();
                writeln!(out, "{ind}local {dst_var} = _vec3New(_vx, _vy, _vz)").unwrap();
                writeln!(out, "{ind}off += 12").unwrap();
            }
            TypeIR::Union(variants) if is_pure_string_literal_union(variants) => {
                let use_u16 = variants.len() > 255;
                let w = if use_u16 { 2 } else { 1 };
                let rop = if use_u16 { "_rU16" } else { "_rU8" };
                let lits: Vec<&str> = variants
                    .iter()
                    .filter_map(|v| match v {
                        TypeIR::LiteralString(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                let (_, i2s) = self.hoist_str_union(&lits);
                let err = fail.emit_fail("invalid union tag");
                writeln!(
                    out,
                    "{ind}local {dst_var} = {i2s}[{rop}({buf_expr}, off)]; if {dst_var} == nil then {err} end"
                )
                .unwrap();
                writeln!(out, "{ind}off += {w}").unwrap();
            }
            _ => unreachable!("emit_inline_read called on non-inlineable type"),
        }
    }

    fn emit_fast_record_write_inline(
        &mut self,
        fields: &[RecordField],
        val_expr: &str,
        pre_ensured: bool,
        ind: &str,
        out: &mut String,
    ) {
        let rec_ty = TypeIR::Record(fields.to_vec());
        let total_sz = static_wire_size(&rec_ty).expect("fast record must be fixed size");
        let plan = analyze_record_bits(fields);

        writeln!(
            out,
            "{ind}if type({val_expr}) ~= \"table\" then error(\"expected record table\", 0) end"
        )
        .unwrap();
        writeln!(out, "{ind}local _seen = 0").unwrap();
        writeln!(out, "{ind}for _ in pairs({val_expr}) do _seen += 1 end").unwrap();
        writeln!(
            out,
            "{ind}if _seen ~= {} then error(\"unexpected extra key in record\", 0) end",
            fields.len()
        )
        .unwrap();
        if !pre_ensured {
            writeln!(out, "{ind}buf = _ensure(buf, off, {total_sz}, maxB)").unwrap();
        }
        if plan.mask_bytes > 0 {
            for byte_idx in 0..plan.mask_bytes {
                writeln!(out, "{ind}local _bm{byte_idx} = 0").unwrap();
            }
            for (slot_idx, &(field_idx, is_bool)) in plan.bit_slots.iter().enumerate() {
                assert!(is_bool, "fast fixed record bit slots are booleans");
                let fkey = luau_string_literal(&fields[field_idx].name);
                let byte_idx = slot_idx / 8;
                let bit_val = 1u32 << (slot_idx % 8);
                writeln!(
                    out,
                    "{ind}local _bf{slot_idx} = {val_expr}[{fkey}]; if type(_bf{slot_idx}) ~= \"boolean\" then error(\"expected boolean\", 0) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "{ind}if _bf{slot_idx} then _bm{byte_idx} += {bit_val} end"
                )
                .unwrap();
            }
            for byte_idx in 0..plan.mask_bytes {
                writeln!(out, "{ind}_wU8(buf, off, _bm{byte_idx}); off += 1").unwrap();
            }
        }
        for (i, f) in fields.iter().enumerate() {
            if plan.bit_slots.iter().any(|(idx, _)| *idx == i) {
                continue;
            }
            let fkey = luau_string_literal(&f.name);
            let var_name = format!("_fv{i}");
            writeln!(out, "{ind}local {var_name} = {val_expr}[{fkey}]").unwrap();
            self.emit_inline_write(&f.ty, &var_name, true, FailMode::Error, ind, out);
        }
    }

    fn emit_fast_record_read_inline(
        &mut self,
        fields: &[RecordField],
        buf_expr: &str,
        dst_expr: &str,
        ind: &str,
        out: &mut String,
    ) {
        let plan = analyze_record_bits(fields);
        if plan.mask_bytes > 0 {
            for byte_idx in 0..plan.mask_bytes {
                writeln!(
                    out,
                    "{ind}local _bm{byte_idx} = _rU8({buf_expr}, off); off += 1"
                )
                .unwrap();
            }
            let rem = plan.bit_slots.len() % 8;
            if rem != 0 {
                let last = plan.mask_bytes - 1;
                let unused_mask = 255u32 ^ ((1u32 << rem) - 1);
                writeln!(
                    out,
                    "{ind}if _band(_bm{last}, {unused_mask}) ~= 0 then error(\"invalid bitmask\", 0) end"
                )
                .unwrap();
            }
            for (slot_idx, &(field_idx, is_bool)) in plan.bit_slots.iter().enumerate() {
                assert!(is_bool);
                let byte_idx = slot_idx / 8;
                let bit_val = 1u32 << (slot_idx % 8);
                writeln!(
                    out,
                    "{ind}local _rf{field_idx} = (_band(_bm{byte_idx}, {bit_val}) ~= 0)"
                )
                .unwrap();
            }
        }
        for (i, f) in fields.iter().enumerate() {
            if plan.bit_slots.iter().any(|(idx, _)| *idx == i) {
                continue;
            }
            let dst_var = format!("_rf{i}");
            self.emit_inline_read(&f.ty, buf_expr, &dst_var, FailMode::Error, ind, out);
        }
        let entries: Vec<String> = fields
            .iter()
            .enumerate()
            .map(|(i, f)| format!("{} = _rf{i}", luau_table_field_key(&f.name)))
            .collect();
        writeln!(out, "{ind}{dst_expr} = {{ {} }}", entries.join(", ")).unwrap();
    }

    fn fresh_id(&mut self) -> usize {
        self.next_id += 1;
        self.next_id
    }

    fn hoist_validator(&mut self, expr: &str) -> String {
        if let Some(name) = self.validator_hoists.get(expr) {
            return name.clone();
        }
        let id = self.fresh_id();
        let name = format!("_v_{id}");
        writeln!(self.prelude, "local {name} = {expr}").unwrap();
        self.validator_hoists.insert(expr.to_string(), name.clone());
        name
    }

    fn hoist_enum(&mut self, enum_name: &str) -> String {
        if let Some(name) = self.enum_hoists.get(enum_name) {
            return name.clone();
        }
        let id = self.fresh_id();
        let name = format!("_e_{id}");
        writeln!(
            self.prelude,
            "local {name} = Codec.getEnum({})",
            luau_string_literal(enum_name)
        )
        .unwrap();
        self.enum_hoists.insert(enum_name.to_string(), name.clone());
        name
    }

    fn hoist_str_union(&mut self, literals: &[&str]) -> (String, String) {
        let key = literals.join("\0");
        if let Some(pair) = self.str_union_hoists.get(&key) {
            return pair.clone();
        }
        let id = self.fresh_id();
        let s2i = format!("_s2i_{id}");
        let i2s = format!("_i2s_{id}");
        write!(self.prelude, "local {s2i} = table.freeze({{ ").unwrap();
        for (idx, lit) in literals.iter().enumerate() {
            write!(
                self.prelude,
                "[{}] = {}, ",
                luau_string_literal(lit),
                idx + 1
            )
            .unwrap();
        }
        writeln!(self.prelude, "}})").unwrap();

        write!(self.prelude, "local {i2s} = table.freeze({{ ").unwrap();
        for lit in literals {
            write!(self.prelude, "{}, ", luau_string_literal(lit)).unwrap();
        }
        writeln!(self.prelude, "}})").unwrap();

        self.str_union_hoists
            .insert(key, (s2i.clone(), i2s.clone()));
        (s2i, i2s)
    }

    /// Ensures a `(writeFn, readFn)` helper pair exists for normalized `ty` and returns their names.
    pub fn ensure_type_codec(&mut self, ty: &TypeIR) -> (String, String) {
        let norm = normalize_type(ty);
        let key = serde_json::to_string(&norm).expect("TypeIR serialization cannot fail");
        if let Some(pair) = self.type_helpers.get(&key) {
            return pair.clone();
        }

        let id = self.fresh_id();
        let w_name = format!("_w_{id}");
        let r_name = format!("_r_{id}");
        // Register eagerly before recursing on children
        self.type_helpers
            .insert(key, (w_name.clone(), r_name.clone()));

        let mut w_body = String::new();
        let mut r_body = String::new();
        self.emit_write_body(&norm, &mut w_body);
        self.emit_read_body(&norm, &mut r_body);

        writeln!(
            self.helpers,
            "local function {w_name}(buf: buffer, off: number, refs: {{ any }}?, rc: number, v: any, maxB: number): (buffer, number, number)"
        )
        .unwrap();
        self.helpers.push_str(&w_body);
        writeln!(self.helpers, "end\n").unwrap();

        writeln!(
            self.helpers,
            "local function {r_name}(buf: buffer, off: number, len: number, refs: {{ any }}?, ri: number, rc: number, budget: number): (any, number, number, number)"
        )
        .unwrap();
        self.helpers.push_str(&r_body);
        writeln!(self.helpers, "end\n").unwrap();

        (w_name, r_name)
    }

    fn emit_write_body(&mut self, ty: &TypeIR, out: &mut String) {
        self.used_any_codec = true;
        match ty {
            TypeIR::Boolean | TypeIR::Number | TypeIR::CompactNumber(_) => {
                self.emit_inline_write(ty, "v", false, FailMode::Error, "\t", out);
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::String => {
                writeln!(out, "\tbuf, off = Codec.writeString(buf, off, v, maxB)").unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::Buffer => {
                writeln!(out, "\tbuf, off = Codec.writeBuffer(buf, off, v, maxB)").unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::Nil => {
                writeln!(out, "\tif v ~= nil then error(\"expected nil\", 0) end").unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::LiteralBool(b) => {
                writeln!(
                    out,
                    "\tif v ~= {b} then error(\"expected literal {b}\", 0) end"
                )
                .unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::LiteralString(s) => {
                let lit = luau_string_literal(s);
                writeln!(
                    out,
                    "\tif v ~= {lit} then error(\"expected literal string\", 0) end"
                )
                .unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::LiteralNumber(n) => {
                writeln!(
                    out,
                    "\tif v ~= {n} then error(\"expected literal number\", 0) end"
                )
                .unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::RobloxEnum(enum_name) => {
                let e_var = self.hoist_enum(enum_name);
                writeln!(
                    out,
                    "\tbuf, off = Codec.writeEnum(buf, off, v, {e_var}, {}, maxB)",
                    luau_string_literal(enum_name)
                )
                .unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::RobloxEnumItem {
                enum_name,
                item_name,
            } => {
                let v_var = self.hoist_validator(&render_validator_expr(ty));
                writeln!(
                    out,
                    "\tlocal ok = {v_var}(v); if not ok then error(\"expected Enum.{enum_name}.{item_name}\", 0) end"
                )
                .unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::RobloxInstance(cls) => {
                let v_var = self.hoist_validator(&format!(
                    "Validators.instance({})",
                    luau_string_literal(cls)
                ));
                writeln!(
                    out,
                    "\tlocal ok, err = {v_var}(v); if not ok then error(err or \"expected Instance\", 0) end"
                )
                .unwrap();
                writeln!(out, "\trc += 1").unwrap();
                writeln!(out, "\t(refs :: {{ any }})[rc] = v").unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::RobloxDataType(dt) => {
                if dt == "Vector3" {
                    self.emit_inline_write(ty, "v", false, FailMode::Error, "\t", out);
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                } else if let Some(fn_name) = native_write_fn(dt) {
                    writeln!(out, "\tbuf, off = Codec.{fn_name}(buf, off, v, maxB)").unwrap();
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                } else {
                    let v_var = self.hoist_validator(&format!(
                        "Validators.datatype({})",
                        luau_string_literal(dt)
                    ));
                    writeln!(
                        out,
                        "\tlocal ok, err = {v_var}(v); if not ok then error(err or \"invalid datatype\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\trc += 1").unwrap();
                    writeln!(out, "\t(refs :: {{ any }})[rc] = v").unwrap();
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                }
            }
            TypeIR::Optional(inner) => {
                // Fold Optional(Union) into tag 0 = nil when <= 255 variants!
                if let TypeIR::Union(variants) = inner.as_ref()
                    && variants.len() <= 255
                {
                    if is_pure_string_literal_union(variants) {
                        let lits: Vec<&str> = variants
                            .iter()
                            .filter_map(|v| match v {
                                TypeIR::LiteralString(s) => Some(s.as_str()),
                                _ => None,
                            })
                            .collect();
                        let (s2i, _) = self.hoist_str_union(&lits);
                        writeln!(out, "\tbuf = Codec.ensure(buf, off, 1, maxB)").unwrap();
                        writeln!(out, "\tif v == nil then").unwrap();
                        writeln!(out, "\t\tbuffer.writeu8(buf, off, 0)").unwrap();
                        writeln!(out, "\t\treturn buf, off + 1, rc").unwrap();
                        writeln!(out, "\tend").unwrap();
                        writeln!(
                            out,
                            "\tlocal idx = {s2i}[v]; if idx == nil then error(\"invalid union literal\", 0) end"
                        )
                        .unwrap();
                        writeln!(out, "\tbuffer.writeu8(buf, off, idx)").unwrap();
                        writeln!(out, "\treturn buf, off + 1, rc").unwrap();
                        return;
                    }
                    // General Optional(Union): 0 = nil, 1..N = variants
                    writeln!(out, "\tif v == nil then").unwrap();
                    writeln!(out, "\t\tbuf = Codec.ensure(buf, off, 1, maxB)").unwrap();
                    writeln!(out, "\t\tbuffer.writeu8(buf, off, 0)").unwrap();
                    writeln!(out, "\t\treturn buf, off + 1, rc").unwrap();
                    writeln!(out, "\tend").unwrap();
                    self.emit_union_write_branches(variants, 1, false, out);
                    return;
                }

                let (iw, _) = self.ensure_type_codec(inner);
                writeln!(out, "\tbuf = Codec.ensure(buf, off, 1, maxB)").unwrap();
                writeln!(out, "\tif v == nil then").unwrap();
                writeln!(out, "\t\tbuffer.writeu8(buf, off, 0)").unwrap();
                writeln!(out, "\t\treturn buf, off + 1, rc").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\tbuffer.writeu8(buf, off, 1)").unwrap();
                writeln!(out, "\treturn {iw}(buf, off + 1, refs, rc, v, maxB)").unwrap();
            }
            TypeIR::Record(fields) => {
                if fields.is_empty() {
                    writeln!(
                        out,
                        "\tif type(v) ~= \"table\" then error(\"expected record table\", 0) end"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\tfor _ in pairs(v) do error(\"unexpected extra key in record\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                    return;
                }
                if is_fast_inlineable_record(fields) {
                    self.emit_fast_record_write_inline(fields, "v", false, "\t", out);
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                    return;
                }
                writeln!(
                    out,
                    "\tif type(v) ~= \"table\" then error(\"expected record table\", 0) end"
                )
                .unwrap();
                let plan = analyze_record_bits(fields);
                let has_any_optional = fields
                    .iter()
                    .any(|f| matches!(f.ty, TypeIR::Optional(_) | TypeIR::Nil));
                if has_any_optional {
                    writeln!(out, "\tlocal expected = 0").unwrap();
                }
                if plan.mask_bytes > 0 {
                    for byte_idx in 0..plan.mask_bytes {
                        writeln!(out, "\tlocal _bm{byte_idx} = 0").unwrap();
                    }
                    for (slot_idx, &(field_idx, is_bool)) in plan.bit_slots.iter().enumerate() {
                        let fkey = luau_string_literal(&fields[field_idx].name);
                        let byte_idx = slot_idx / 8;
                        let bit_val = 1u32 << (slot_idx % 8);
                        writeln!(out, "\tlocal _sf{field_idx} = v[{fkey}]").unwrap();
                        if is_bool {
                            writeln!(
                                out,
                                "\tif type(_sf{field_idx}) ~= \"boolean\" then error(\"expected boolean\", 0) end"
                            )
                            .unwrap();
                            if has_any_optional {
                                writeln!(out, "\texpected += 1").unwrap();
                            }
                            writeln!(
                                out,
                                "\tif _sf{field_idx} then _bm{byte_idx} += {bit_val} end"
                            )
                            .unwrap();
                        } else {
                            writeln!(
                                out,
                                "\tif _sf{field_idx} ~= nil then expected += 1; _bm{byte_idx} += {bit_val} end"
                            )
                            .unwrap();
                        }
                    }
                    writeln!(out, "\tbuf = _ensure(buf, off, {}, maxB)", plan.mask_bytes).unwrap();
                    for byte_idx in 0..plan.mask_bytes {
                        writeln!(out, "\t_wU8(buf, off, _bm{byte_idx}); off += 1").unwrap();
                    }
                    // Write present optional fields (in field order)
                    for &(field_idx, is_bool) in &plan.bit_slots {
                        if is_bool {
                            continue;
                        }
                        if let TypeIR::Optional(inner) = &fields[field_idx].ty {
                            writeln!(out, "\tif _sf{field_idx} ~= nil then").unwrap();
                            if is_fast_inlineable(inner) {
                                self.emit_inline_write(
                                    inner,
                                    &format!("_sf{field_idx}"),
                                    false,
                                    FailMode::Error,
                                    "\t\t",
                                    out,
                                );
                            } else {
                                let (iw, _) = self.ensure_type_codec(inner);
                                writeln!(
                                    out,
                                    "\t\tbuf, off, rc = {iw}(buf, off, refs, rc, _sf{field_idx}, maxB)"
                                )
                                .unwrap();
                            }
                            writeln!(out, "\tend").unwrap();
                        }
                    }
                }
                for (i, f) in fields.iter().enumerate() {
                    if plan.bit_slots.iter().any(|(idx, _)| *idx == i) {
                        continue;
                    }
                    let fkey = luau_string_literal(&f.name);
                    writeln!(out, "\tdo").unwrap();
                    writeln!(out, "\t\tlocal fv = v[{fkey}]").unwrap();
                    if has_any_optional {
                        writeln!(out, "\t\tif fv ~= nil then expected += 1 end").unwrap();
                    }
                    if is_fast_inlineable(&f.ty) {
                        self.emit_inline_write(&f.ty, "fv", false, FailMode::Error, "\t\t", out);
                    } else {
                        let (fw, _) = self.ensure_type_codec(&f.ty);
                        writeln!(out, "\t\tbuf, off, rc = {fw}(buf, off, refs, rc, fv, maxB)")
                            .unwrap();
                    }
                    writeln!(out, "\tend").unwrap();
                }
                writeln!(out, "\tlocal seen = 0").unwrap();
                writeln!(out, "\tfor _ in pairs(v) do seen += 1 end").unwrap();
                if has_any_optional {
                    writeln!(
                        out,
                        "\tif seen ~= expected then error(\"unexpected extra key in record\", 0) end"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        out,
                        "\tif seen ~= {} then error(\"unexpected extra key in record\", 0) end",
                        fields.len()
                    )
                    .unwrap();
                }
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::Array(elem) => {
                writeln!(
                    out,
                    "\tif type(v) ~= \"table\" then error(\"expected array table\", 0) end"
                )
                .unwrap();
                writeln!(out, "\tlocal count = #v").unwrap();
                writeln!(out, "\tlocal seen = 0").unwrap();
                writeln!(out, "\tfor _ in pairs(v) do seen += 1 end").unwrap();
                writeln!(
                    out,
                    "\tif seen ~= count then error(\"expected contiguous array\", 0) end"
                )
                .unwrap();
                writeln!(out, "\tbuf, off = Codec.writeLen(buf, off, count, maxB)").unwrap();
                if let TypeIR::Record(fields) = elem.as_ref()
                    && is_fast_inlineable_record(fields)
                {
                    let elem_sz = static_wire_size(elem).unwrap();
                    writeln!(out, "\tbuf = _ensure(buf, off, count * {elem_sz}, maxB)").unwrap();
                    writeln!(out, "\tfor i = 1, count do").unwrap();
                    writeln!(out, "\t\tlocal _el = v[i]").unwrap();
                    self.emit_fast_record_write_inline(fields, "_el", true, "\t\t", out);
                    writeln!(out, "\tend").unwrap();
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                    return;
                }
                if is_fast_inlineable(elem)
                    && let Some(elem_sz) = static_wire_size(elem)
                {
                    writeln!(out, "\tbuf = _ensure(buf, off, count * {elem_sz}, maxB)").unwrap();
                    writeln!(out, "\tfor i = 1, count do").unwrap();
                    writeln!(out, "\t\tlocal _el = v[i]").unwrap();
                    self.emit_inline_write(elem, "_el", true, FailMode::Error, "\t\t", out);
                    writeln!(out, "\tend").unwrap();
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                    return;
                }
                let (ew, _) = self.ensure_type_codec(elem);
                writeln!(out, "\tfor i = 1, count do").unwrap();
                writeln!(
                    out,
                    "\t\tbuf, off, rc = {ew}(buf, off, refs, rc, v[i], maxB)"
                )
                .unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::Map { key, value } => {
                let (kw, _) = self.ensure_type_codec(key);
                let (vw, _) = self.ensure_type_codec(value);
                writeln!(
                    out,
                    "\tif type(v) ~= \"table\" then error(\"expected map table\", 0) end"
                )
                .unwrap();
                writeln!(out, "\tlocal count = 0").unwrap();
                writeln!(out, "\tfor _ in pairs(v) do count += 1 end").unwrap();
                writeln!(out, "\tbuf, off = Codec.writeLen(buf, off, count, maxB)").unwrap();
                writeln!(out, "\tfor mk, mv in pairs(v) do").unwrap();
                writeln!(out, "\t\tbuf, off, rc = {kw}(buf, off, refs, rc, mk, maxB)").unwrap();
                writeln!(out, "\t\tbuf, off, rc = {vw}(buf, off, refs, rc, mv, maxB)").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::Union(variants) => {
                let use_u16 = variants.len() > 255;
                if is_pure_string_literal_union(variants) {
                    let lits: Vec<&str> = variants
                        .iter()
                        .filter_map(|v| match v {
                            TypeIR::LiteralString(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .collect();
                    let (s2i, _) = self.hoist_str_union(&lits);
                    let w = if use_u16 { 2 } else { 1 };
                    let write_op = if use_u16 { "writeu16" } else { "writeu8" };
                    writeln!(
                        out,
                        "\tlocal idx = {s2i}[v]; if idx == nil then error(\"invalid union literal\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\tbuf = Codec.ensure(buf, off, {w}, maxB)").unwrap();
                    writeln!(out, "\tbuffer.{write_op}(buf, off, idx)").unwrap();
                    writeln!(out, "\treturn buf, off + {w}, rc").unwrap();
                    return;
                }
                self.emit_union_write_branches(variants, 1, use_u16, out);
            }
        }
    }

    fn emit_union_write_branches(
        &mut self,
        variants: &[TypeIR],
        tag_base: usize,
        use_u16: bool,
        out: &mut String,
    ) {
        let w = if use_u16 { 2 } else { 1 };
        let write_op = if use_u16 { "writeu16" } else { "writeu8" };
        for (i, variant) in variants.iter().enumerate() {
            let tag = tag_base + i;
            let (vw, _) = self.ensure_type_codec(variant);
            let pred = self.variant_match_predicate(variant);
            let kw = if i == 0 { "if" } else { "elseif" };
            writeln!(out, "\t{kw} {pred} then").unwrap();
            writeln!(out, "\t\tbuf = Codec.ensure(buf, off, {w}, maxB)").unwrap();
            writeln!(out, "\t\tbuffer.{write_op}(buf, off, {tag})").unwrap();
            writeln!(out, "\t\treturn {vw}(buf, off + {w}, refs, rc, v, maxB)").unwrap();
        }
        writeln!(out, "\tend").unwrap();
        writeln!(out, "\terror(\"value did not match any union variant\", 0)").unwrap();
    }

    /// Generates an exact match predicate for union dispatch in declaration order,
    /// matching `Validators.union` semantics identically.
    fn variant_match_predicate(&mut self, variant: &TypeIR) -> String {
        match variant {
            TypeIR::Boolean => "type(v) == \"boolean\"".to_string(),
            TypeIR::Number => "(type(v) == \"number\" and v * 0 == 0)".to_string(),
            TypeIR::CompactNumber(k) => {
                if let Some((min_v, max_v)) = k.int_bounds() {
                    format!(
                        "(type(v) == \"number\" and v >= {min_v} and v <= {max_v} and v % 1 == 0)"
                    )
                } else {
                    "(type(v) == \"number\" and v * 0 == 0 and v <= 3.4028234663852886e38 and v >= -3.4028234663852886e38)"
                        .to_string()
                }
            }
            TypeIR::String => "type(v) == \"string\"".to_string(),
            TypeIR::Buffer => "type(v) == \"buffer\"".to_string(),
            TypeIR::Nil => "v == nil".to_string(),
            TypeIR::LiteralBool(b) => format!("v == {b}"),
            TypeIR::LiteralString(s) => format!("v == {}", luau_string_literal(s)),
            TypeIR::LiteralNumber(n) => format!("v == {n}"),
            TypeIR::RobloxDataType(dt) => {
                format!("Codec.typeof(v) == {}", luau_string_literal(dt))
            }
            _ => {
                // For Record / Array / Map / Instance / Enum, hoist exact Validators.* predicate
                // so `{}` and `BasePart | Part` match in exact declaration order.
                let v_var = self.hoist_validator(&render_validator_expr(variant));
                format!("({v_var}(v))")
            }
        }
    }

    fn emit_read_body(&mut self, ty: &TypeIR, out: &mut String) {
        self.used_any_codec = true;
        match ty {
            TypeIR::Boolean | TypeIR::Number | TypeIR::CompactNumber(_) => {
                self.emit_inline_read(ty, "buf", "val", FailMode::Error, "\t", out);
                writeln!(out, "\treturn val, off, ri, budget").unwrap();
            }
            TypeIR::String => {
                writeln!(out, "\tlocal val, noff = Codec.readString(buf, off)").unwrap();
                writeln!(out, "\treturn val, noff, ri, budget").unwrap();
            }
            TypeIR::Buffer => {
                writeln!(out, "\tlocal val, noff = Codec.readBuffer(buf, off)").unwrap();
                writeln!(out, "\treturn val, noff, ri, budget").unwrap();
            }
            TypeIR::Nil => {
                writeln!(out, "\treturn nil, off, ri, budget").unwrap();
            }
            TypeIR::LiteralBool(b) => {
                writeln!(out, "\treturn {b}, off, ri, budget").unwrap();
            }
            TypeIR::LiteralString(s) => {
                writeln!(out, "\treturn {}, off, ri, budget", luau_string_literal(s)).unwrap();
            }
            TypeIR::LiteralNumber(n) => {
                writeln!(out, "\treturn {n}, off, ri, budget").unwrap();
            }
            TypeIR::RobloxEnum(enum_name) => {
                let e_var = self.hoist_enum(enum_name);
                writeln!(
                    out,
                    "\tlocal val, noff = Codec.readEnum(buf, off, {e_var}, {})",
                    luau_string_literal(enum_name)
                )
                .unwrap();
                writeln!(out, "\treturn val, noff, ri, budget").unwrap();
            }
            TypeIR::RobloxEnumItem {
                enum_name,
                item_name,
            } => {
                let e_var = self.hoist_enum(enum_name);
                writeln!(
                    out,
                    "\tlocal e = {e_var} or Codec.getEnum({})",
                    luau_string_literal(enum_name)
                )
                .unwrap();
                writeln!(out, "\tif e == nil then error(\"unknown enum\", 0) end").unwrap();
                writeln!(
                    out,
                    "\treturn e[{}], off, ri, budget",
                    luau_string_literal(item_name)
                )
                .unwrap();
            }
            TypeIR::RobloxInstance(cls) => {
                let v_var = self.hoist_validator(&format!(
                    "Validators.instance({})",
                    luau_string_literal(cls)
                ));
                writeln!(out, "\tri += 1").unwrap();
                writeln!(
                    out,
                    "\tlocal val = if refs ~= nil and ri <= rc then refs[ri] else nil"
                )
                .unwrap();
                writeln!(
                    out,
                    "\tlocal ok = {v_var}(val); if not ok then error(\"invalid Instance ref\", 0) end"
                )
                .unwrap();
                writeln!(out, "\treturn val, off, ri, budget").unwrap();
            }
            TypeIR::RobloxDataType(dt) => {
                if dt == "Vector3" {
                    self.emit_inline_read(ty, "buf", "val", FailMode::Error, "\t", out);
                    writeln!(out, "\treturn val, off, ri, budget").unwrap();
                } else if let Some(fn_name) = native_read_fn(dt) {
                    writeln!(out, "\tlocal val, noff = Codec.{fn_name}(buf, off)").unwrap();
                    writeln!(out, "\treturn val, noff, ri, budget").unwrap();
                } else {
                    let v_var = self.hoist_validator(&format!(
                        "Validators.datatype({})",
                        luau_string_literal(dt)
                    ));
                    writeln!(out, "\tri += 1").unwrap();
                    writeln!(
                        out,
                        "\tlocal val = if refs ~= nil and ri <= rc then refs[ri] else nil"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\tlocal ok = {v_var}(val); if not ok then error(\"invalid datatype ref\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\treturn val, off, ri, budget").unwrap();
                }
            }
            TypeIR::Optional(inner) => {
                // StreamingEnabled parity: Optional(Instance) with flag 1 whose ref streamed out as nil
                // decodes cleanly as nil instead of dropping the packet!
                if let TypeIR::RobloxInstance(cls) = inner.as_ref() {
                    let v_var = self.hoist_validator(&format!(
                        "Validators.instance({})",
                        luau_string_literal(cls)
                    ));
                    writeln!(out, "\tlocal flag = buffer.readu8(buf, off)").unwrap();
                    writeln!(
                        out,
                        "\tif flag == 0 then return nil, off + 1, ri, budget end"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\tif flag ~= 1 then error(\"invalid optional flag\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\tri += 1").unwrap();
                    writeln!(
                        out,
                        "\tlocal val = if refs ~= nil and ri <= rc then refs[ri] else nil"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\tif val == nil then return nil, off + 1, ri, budget end"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\tlocal ok = {v_var}(val); if not ok then error(\"invalid Instance ref\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\treturn val, off + 1, ri, budget").unwrap();
                    return;
                }

                // Folded Optional(Union): 0 = nil, 1..N = variants
                if let TypeIR::Union(variants) = inner.as_ref()
                    && variants.len() <= 255
                {
                    if is_pure_string_literal_union(variants) {
                        let lits: Vec<&str> = variants
                            .iter()
                            .filter_map(|v| match v {
                                TypeIR::LiteralString(s) => Some(s.as_str()),
                                _ => None,
                            })
                            .collect();
                        let (_, i2s) = self.hoist_str_union(&lits);
                        writeln!(out, "\tlocal tag = buffer.readu8(buf, off)").unwrap();
                        writeln!(
                            out,
                            "\tif tag == 0 then return nil, off + 1, ri, budget end"
                        )
                        .unwrap();
                        writeln!(
                            out,
                            "\tlocal val = {i2s}[tag]; if val == nil then error(\"invalid union tag\", 0) end"
                        )
                        .unwrap();
                        writeln!(out, "\treturn val, off + 1, ri, budget").unwrap();
                        return;
                    }
                    writeln!(out, "\tlocal tag = buffer.readu8(buf, off)").unwrap();
                    writeln!(
                        out,
                        "\tif tag == 0 then return nil, off + 1, ri, budget end"
                    )
                    .unwrap();
                    self.emit_union_read_branches(variants, 1, 1, out);
                    return;
                }

                let (_, ir) = self.ensure_type_codec(inner);
                writeln!(out, "\tlocal flag = buffer.readu8(buf, off)").unwrap();
                writeln!(
                    out,
                    "\tif flag == 0 then return nil, off + 1, ri, budget end"
                )
                .unwrap();
                writeln!(
                    out,
                    "\tif flag ~= 1 then error(\"invalid optional flag\", 0) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "\treturn {ir}(buf, off + 1, len, refs, ri, rc, budget)"
                )
                .unwrap();
            }
            TypeIR::Record(fields) => {
                if fields.is_empty() {
                    writeln!(out, "\treturn {{}}, off, ri, budget").unwrap();
                    return;
                }
                if is_fast_inlineable_record(fields) {
                    self.emit_fast_record_read_inline(fields, "buf", "local res", "\t", out);
                    writeln!(out, "\treturn res, off, ri, budget").unwrap();
                    return;
                }
                let plan = analyze_record_bits(fields);
                if plan.mask_bytes > 0 {
                    for byte_idx in 0..plan.mask_bytes {
                        writeln!(out, "\tlocal _bm{byte_idx} = _rU8(buf, off); off += 1").unwrap();
                    }
                    let rem = plan.bit_slots.len() % 8;
                    if rem != 0 {
                        let last = plan.mask_bytes - 1;
                        let unused_mask = 255u32 ^ ((1u32 << rem) - 1);
                        writeln!(
                            out,
                            "\tif _band(_bm{last}, {unused_mask}) ~= 0 then error(\"invalid bitmask\", 0) end"
                        )
                        .unwrap();
                    }
                    for (slot_idx, &(field_idx, is_bool)) in plan.bit_slots.iter().enumerate() {
                        let byte_idx = slot_idx / 8;
                        let bit_val = 1u32 << (slot_idx % 8);
                        if is_bool {
                            writeln!(
                                out,
                                "\tlocal _rf{field_idx} = (_band(_bm{byte_idx}, {bit_val}) ~= 0)"
                            )
                            .unwrap();
                        } else {
                            writeln!(out, "\tlocal _rf{field_idx}: any = nil").unwrap();
                            writeln!(out, "\tif _band(_bm{byte_idx}, {bit_val}) ~= 0 then")
                                .unwrap();
                            if let TypeIR::Optional(inner) = &fields[field_idx].ty {
                                if let TypeIR::RobloxInstance(cls) = inner.as_ref() {
                                    // StreamingEnabled parity: nil ref decodes cleanly as nil.
                                    let v_var = self.hoist_validator(&format!(
                                        "Validators.instance({})",
                                        luau_string_literal(cls)
                                    ));
                                    writeln!(out, "\t\tri += 1").unwrap();
                                    writeln!(
                                        out,
                                        "\t\tlocal _inst = if refs ~= nil and ri <= rc then refs[ri] else nil"
                                    )
                                    .unwrap();
                                    writeln!(out, "\t\tif _inst ~= nil then").unwrap();
                                    writeln!(
                                        out,
                                        "\t\t\tlocal ok = {v_var}(_inst); if not ok then error(\"invalid Instance ref\", 0) end"
                                    )
                                    .unwrap();
                                    writeln!(out, "\t\t\t_rf{field_idx} = _inst").unwrap();
                                    writeln!(out, "\t\tend").unwrap();
                                } else if is_fast_inlineable(inner) {
                                    self.emit_inline_read(
                                        inner,
                                        "buf",
                                        "_ov",
                                        FailMode::Error,
                                        "\t\t",
                                        out,
                                    );
                                    writeln!(out, "\t\t_rf{field_idx} = _ov").unwrap();
                                } else {
                                    let (_, ir) = self.ensure_type_codec(inner);
                                    writeln!(
                                        out,
                                        "\t\t_rf{field_idx}, off, ri, budget = {ir}(buf, off, len, refs, ri, rc, budget)"
                                    )
                                    .unwrap();
                                }
                            }
                            writeln!(out, "\tend").unwrap();
                        }
                    }
                }
                for (i, f) in fields.iter().enumerate() {
                    if plan.bit_slots.iter().any(|(idx, _)| *idx == i) {
                        continue;
                    }
                    if is_fast_inlineable(&f.ty) {
                        self.emit_inline_read(
                            &f.ty,
                            "buf",
                            &format!("_rf{i}"),
                            FailMode::Error,
                            "\t",
                            out,
                        );
                    } else {
                        let (_, fr) = self.ensure_type_codec(&f.ty);
                        writeln!(
                            out,
                            "\tlocal _rf{i}; _rf{i}, off, ri, budget = {fr}(buf, off, len, refs, ri, rc, budget)"
                        )
                        .unwrap();
                    }
                }
                let entries: Vec<String> = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| format!("{} = _rf{i}", luau_table_field_key(&f.name)))
                    .collect();
                writeln!(
                    out,
                    "\treturn {{ {} }}, off, ri, budget",
                    entries.join(", ")
                )
                .unwrap();
            }
            TypeIR::Array(elem) => {
                let min_b = min_wire_bytes(elem);
                let min_r = min_refs(elem);
                writeln!(out, "\tlocal count; count, off = Codec.readLen(buf, off)").unwrap();
                if min_b > 0 {
                    writeln!(
                        out,
                        "\tif count * {min_b} > (len - off) then error(\"array exceeds remaining bytes\", 0) end"
                    )
                    .unwrap();
                } else if min_r > 0 {
                    writeln!(
                        out,
                        "\tif count * {min_r} > (rc - ri) then error(\"array exceeds remaining refs\", 0) end"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        out,
                        "\tif count > budget then error(\"collection element budget exceeded\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\tbudget -= count").unwrap();
                }
                writeln!(out, "\tlocal arr = table.create(count)").unwrap();
                if let TypeIR::Record(fields) = elem.as_ref()
                    && is_fast_inlineable_record(fields)
                {
                    writeln!(out, "\tfor i = 1, count do").unwrap();
                    self.emit_fast_record_read_inline(fields, "buf", "arr[i]", "\t\t", out);
                    writeln!(out, "\tend").unwrap();
                    writeln!(out, "\treturn arr, off, ri, budget").unwrap();
                    return;
                }
                if is_fast_inlineable(elem) && static_wire_size(elem).is_some() {
                    writeln!(out, "\tfor i = 1, count do").unwrap();
                    self.emit_inline_read(elem, "buf", "_ev", FailMode::Error, "\t\t", out);
                    writeln!(out, "\t\tarr[i] = _ev").unwrap();
                    writeln!(out, "\tend").unwrap();
                    writeln!(out, "\treturn arr, off, ri, budget").unwrap();
                    return;
                }
                let (_, er) = self.ensure_type_codec(elem);
                writeln!(out, "\tfor i = 1, count do").unwrap();
                writeln!(
                    out,
                    "\t\tlocal ev; ev, off, ri, budget = {er}(buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                writeln!(out, "\t\tarr[i] = ev").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\treturn arr, off, ri, budget").unwrap();
            }
            TypeIR::Map { key, value } => {
                let (_, kr) = self.ensure_type_codec(key);
                let (_, vr) = self.ensure_type_codec(value);
                let min_b = min_wire_bytes(key) + min_wire_bytes(value);
                let min_r = min_refs(key) + min_refs(value);
                writeln!(out, "\tlocal count; count, off = Codec.readLen(buf, off)").unwrap();
                if min_b > 0 {
                    writeln!(
                        out,
                        "\tif count * {min_b} > (len - off) then error(\"map exceeds remaining bytes\", 0) end"
                    )
                    .unwrap();
                } else if min_r > 0 {
                    writeln!(
                        out,
                        "\tif count * {min_r} > (rc - ri) then error(\"map exceeds remaining refs\", 0) end"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        out,
                        "\tif count > budget then error(\"collection element budget exceeded\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\tbudget -= count").unwrap();
                }
                writeln!(out, "\tlocal map: {{ [any]: any }} = {{}}").unwrap();
                writeln!(out, "\tfor _ = 1, count do").unwrap();
                writeln!(
                    out,
                    "\t\tlocal mk; mk, off, ri, budget = {kr}(buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                writeln!(
                    out,
                    "\t\tlocal mv; mv, off, ri, budget = {vr}(buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                writeln!(out, "\t\tmap[mk] = mv").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\treturn map, off, ri, budget").unwrap();
            }
            TypeIR::Union(variants) => {
                let use_u16 = variants.len() > 255;
                let w = if use_u16 { 2 } else { 1 };
                let read_op = if use_u16 { "readu16" } else { "readu8" };
                if is_pure_string_literal_union(variants) {
                    let lits: Vec<&str> = variants
                        .iter()
                        .filter_map(|v| match v {
                            TypeIR::LiteralString(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .collect();
                    let (_, i2s) = self.hoist_str_union(&lits);
                    writeln!(out, "\tlocal tag = buffer.{read_op}(buf, off)").unwrap();
                    writeln!(
                        out,
                        "\tlocal val = {i2s}[tag]; if val == nil then error(\"invalid union tag\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\treturn val, off + {w}, ri, budget").unwrap();
                    return;
                }
                writeln!(out, "\tlocal tag = buffer.{read_op}(buf, off)").unwrap();
                self.emit_union_read_branches(variants, 1, w, out);
            }
        }
    }

    fn emit_union_read_branches(
        &mut self,
        variants: &[TypeIR],
        tag_base: usize,
        tag_width: usize,
        out: &mut String,
    ) {
        for (i, variant) in variants.iter().enumerate() {
            let tag = tag_base + i;
            let (_, vr) = self.ensure_type_codec(variant);
            let kw = if i == 0 { "if" } else { "elseif" };
            writeln!(out, "\t{kw} tag == {tag} then").unwrap();
            writeln!(
                out,
                "\t\treturn {vr}(buf, off + {tag_width}, len, refs, ri, rc, budget)"
            )
            .unwrap();
        }
        writeln!(out, "\tend").unwrap();
        writeln!(out, "\terror(\"invalid union tag\", 0)").unwrap();
    }

    /// Emits endpoint-level `encodeArgs`, `decodeArgs`, (and `encodeReturn` / `decodeReturn` for requests)
    /// into `ep_buf`. Returns `(has_refs, return_has_refs)`.
    pub fn render_endpoint_codecs(&mut self, ep_buf: &mut String, ep: &EndpointDef) {
        self.used_any_codec = true;
        let max_reliable = self.max_reliable_bytes;
        let max_bytes = match ep.kind {
            EndpointKind::Unreliable => MAX_UNRELIABLE_BYTES,
            EndpointKind::Event | EndpointKind::Request => max_reliable,
        };
        let is_request = ep.kind == EndpointKind::Request;

        let norm_params: Vec<TypeIR> = ep.params.iter().map(|p| normalize_type(&p.ty)).collect();
        let params_have_refs = norm_params.iter().any(has_refs);

        // Bitpack 2+ top-level boolean parameters into ceil(k / 8) mask bytes.
        let bool_indices: Vec<usize> = norm_params
            .iter()
            .enumerate()
            .filter_map(|(i, t)| matches!(t, TypeIR::Boolean).then_some(i))
            .collect();
        let pack_bools = bool_indices.len() >= 2;
        let bool_mask_bytes = if pack_bools {
            bool_indices.len().div_ceil(8)
        } else {
            0
        };

        let static_params_size: Option<usize> = {
            let mut acc = bool_mask_bytes;
            let mut ok = true;
            for (i, t) in norm_params.iter().enumerate() {
                if pack_bools && bool_indices.contains(&i) {
                    continue;
                }
                match static_wire_size(t).and_then(|s| acc.checked_add(s)) {
                    Some(next) => acc = next,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok { Some(acc) } else { None }
        };

        writeln!(ep_buf, "\t\t\t\thasRefs = {params_have_refs},").unwrap();
        if is_request && max_reliable != DEFAULT_MAX_PACKET_BYTES {
            writeln!(ep_buf, "\t\t\t\tmaxBytes = {max_reliable},").unwrap();
        }

        let n = norm_params.len();
        if n == 0 {
            writeln!(ep_buf, "\t\t\t\tencodeArgs = function(...: any)").unwrap();
            writeln!(
                ep_buf,
                "\t\t\t\t\tfor i = 1, select(\"#\", ...) do if select(i, ...) ~= nil then return false, \"expected 0 arguments\", nil, 0 end end"
            )
            .unwrap();
            writeln!(ep_buf, "\t\t\t\t\treturn true, nil, nil, 0").unwrap();
            writeln!(ep_buf, "\t\t\t\tend,").unwrap();

            if is_request {
                writeln!(
                    ep_buf,
                    "\t\t\t\tdecodeArgs = function(rawBuf: any, startOff: number, ...: any)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif select(\"#\", ...) > 0 then return false, \"extra trailing argument\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif type(rawBuf) ~= \"buffer\" or _bufLen(rawBuf) ~= startOff then return false, \"invalid payload length\" end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, nil").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            } else {
                writeln!(
                    ep_buf,
                    "\t\t\t\tdecodeArgs = function(rawBuf: any, ...: any)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif select(\"#\", ...) > 0 then return false, \"extra trailing argument\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif rawBuf == nil or (type(rawBuf) == \"buffer\" and _bufLen(rawBuf) == 0) then return true, nil end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn false, \"expected empty payload\"").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            }
        } else {
            let static_params_size = static_params_size.filter(|&s| s <= max_bytes);
            let all_fast_inlineable = !params_have_refs
                && static_params_size.is_some()
                && norm_params.iter().all(is_fast_inlineable);

            let arg_names: Vec<String> = (1..=n).map(|i| format!("a{i}")).collect();
            let arg_list = arg_names.join(", ");
            let typed_arg_list = arg_names
                .iter()
                .map(|a| format!("{a}: any"))
                .collect::<Vec<_>>()
                .join(", ");

            if all_fast_inlineable {
                // Ultra-fast direct fixed-size encodeArgs & decodeArgs (zero pcall, zero closures!)
                let fixed_n = static_params_size.unwrap();
                writeln!(ep_buf, "\t\t\t\tencodeArgs = function(...: any)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal argN = select(\"#\", ...)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tif argN > {n} then").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tfor i = {}, argN do if select(i, ...) ~= nil then return false, \"too many arguments\", nil, 0 end end",
                    n + 1
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal {arg_list} = ...").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal buf = _bufCreate({fixed_n})").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal off = 0").unwrap();
                if pack_bools {
                    for byte_idx in 0..bool_mask_bytes {
                        writeln!(ep_buf, "\t\t\t\t\tlocal _bm{byte_idx} = 0").unwrap();
                    }
                    for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                        let a_var = &arg_names[p_idx];
                        let byte_idx = slot_idx / 8;
                        let bit_val = 1u32 << (slot_idx % 8);
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tif type({a_var}) ~= \"boolean\" then return false, \"expected boolean\", nil, 0 end"
                        )
                        .unwrap();
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tif {a_var} then _bm{byte_idx} += {bit_val} end"
                        )
                        .unwrap();
                    }
                    for byte_idx in 0..bool_mask_bytes {
                        writeln!(ep_buf, "\t\t\t\t\t_wU8(buf, off, _bm{byte_idx}); off += 1")
                            .unwrap();
                    }
                }
                for (i, t) in norm_params.iter().enumerate() {
                    if pack_bools && bool_indices.contains(&i) {
                        continue;
                    }
                    self.emit_inline_write(
                        t,
                        &arg_names[i],
                        true,
                        FailMode::ReturnEncodeFalse,
                        "\t\t\t\t\t",
                        ep_buf,
                    );
                }
                writeln!(ep_buf, "\t\t\t\t\treturn true, buf, nil, 0").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                // Direct fixed-size decodeArgs (zero pcall, zero closures!)
                if is_request {
                    writeln!(
                        ep_buf,
                        "\t\t\t\tdecodeArgs = function(rawBuf: any, startOff: number, ...: any)"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        ep_buf,
                        "\t\t\t\tdecodeArgs = function(rawBuf: any, ...: any)"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal startOff = 0").unwrap();
                }
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif type(rawBuf) ~= \"buffer\" then return false, \"expected buffer payload\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif (_bufLen(rawBuf) - startOff) ~= {fixed_n} then return false, \"invalid payload length\" end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal rc = select(\"#\", ...)").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif rc > 0 then for i = 1, rc do if select(i, ...) ~= nil then return false, \"unexpected trailing argument\" end end end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal off = startOff").unwrap();
                if pack_bools {
                    for byte_idx in 0..bool_mask_bytes {
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tlocal _bm{byte_idx} = _rU8(rawBuf, off); off += 1"
                        )
                        .unwrap();
                    }
                    let rem = bool_indices.len() % 8;
                    if rem != 0 {
                        let last = bool_mask_bytes - 1;
                        let unused_mask = 255u32 ^ ((1u32 << rem) - 1);
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tif _band(_bm{last}, {unused_mask}) ~= 0 then return false, \"invalid boolean bitmask\" end"
                        )
                        .unwrap();
                    }
                    for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                        let byte_idx = slot_idx / 8;
                        let bit_val = 1u32 << (slot_idx % 8);
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tlocal r{} = (_band(_bm{byte_idx}, {bit_val}) ~= 0)",
                            p_idx + 1
                        )
                        .unwrap();
                    }
                }
                for (i, t) in norm_params.iter().enumerate() {
                    if pack_bools && bool_indices.contains(&i) {
                        continue;
                    }
                    self.emit_inline_read(
                        t,
                        "rawBuf",
                        &format!("r{}", i + 1),
                        FailMode::ReturnDecodeFalse,
                        "\t\t\t\t\t",
                        ep_buf,
                    );
                }
                let ret_vars: Vec<String> = (1..=n).map(|i| format!("r{i}")).collect();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn true, nil, {}",
                    ret_vars.join(", ")
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            } else {
                // Hoist module-level encoder & decoder functions so calls allocate ZERO closures!
                let enc_id = self.fresh_id();
                let ew_name = format!("_ew_{enc_id}");
                let dr_name = format!("_dr_{enc_id}");

                let mut param_codecs: Vec<Option<(String, String)>> = Vec::with_capacity(n);
                for (i, t) in norm_params.iter().enumerate() {
                    if (pack_bools && bool_indices.contains(&i)) || is_fast_inlineable(t) {
                        param_codecs.push(None);
                    } else {
                        param_codecs.push(Some(self.ensure_type_codec(t)));
                    }
                }

                // Emit hoisted encoder helper
                let mut ew_body = String::new();
                if let Some(fixed_n) = static_params_size {
                    writeln!(ew_body, "\tlocal off, rc = 0, 0").unwrap();
                    if pack_bools {
                        for byte_idx in 0..bool_mask_bytes {
                            writeln!(ew_body, "\tlocal _bm{byte_idx} = 0").unwrap();
                        }
                        for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                            let a_var = &arg_names[p_idx];
                            let byte_idx = slot_idx / 8;
                            let bit_val = 1u32 << (slot_idx % 8);
                            writeln!(
                                ew_body,
                                "\tif type({a_var}) ~= \"boolean\" then error(\"expected boolean\", 0) end"
                            )
                            .unwrap();
                            writeln!(ew_body, "\tif {a_var} then _bm{byte_idx} += {bit_val} end")
                                .unwrap();
                        }
                        for byte_idx in 0..bool_mask_bytes {
                            writeln!(ew_body, "\t_wU8(buf, off, _bm{byte_idx}); off += 1").unwrap();
                        }
                    }
                    for (i, t) in norm_params.iter().enumerate() {
                        if pack_bools && bool_indices.contains(&i) {
                            continue;
                        }
                        if is_fast_inlineable(t) {
                            self.emit_inline_write(
                                t,
                                &arg_names[i],
                                true,
                                FailMode::Error,
                                "\t",
                                &mut ew_body,
                            );
                        } else {
                            let (w_fn, _) = param_codecs[i].as_ref().unwrap();
                            writeln!(
                                ew_body,
                                "\tbuf, off, rc = {w_fn}(buf, off, refs, rc, {}, {fixed_n})",
                                arg_names[i]
                            )
                            .unwrap();
                        }
                    }
                    writeln!(ew_body, "\treturn rc").unwrap();
                    writeln!(
                        self.helpers,
                        "local function {ew_name}(buf: buffer, refs: {{ any }}?, {typed_arg_list}): number"
                    )
                    .unwrap();
                    self.helpers.push_str(&ew_body);
                    writeln!(self.helpers, "end\n").unwrap();
                } else {
                    writeln!(ew_body, "\tlocal rc = 0").unwrap();
                    writeln!(ew_body, "\tlocal maxB = {max_bytes}").unwrap();
                    if pack_bools {
                        for byte_idx in 0..bool_mask_bytes {
                            writeln!(ew_body, "\tlocal _bm{byte_idx} = 0").unwrap();
                        }
                        for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                            let a_var = &arg_names[p_idx];
                            let byte_idx = slot_idx / 8;
                            let bit_val = 1u32 << (slot_idx % 8);
                            writeln!(
                                ew_body,
                                "\tif type({a_var}) ~= \"boolean\" then error(\"expected boolean\", 0) end"
                            )
                            .unwrap();
                            writeln!(ew_body, "\tif {a_var} then _bm{byte_idx} += {bit_val} end")
                                .unwrap();
                        }
                        writeln!(
                            ew_body,
                            "\tbuf = _ensure(buf, off, {bool_mask_bytes}, maxB)"
                        )
                        .unwrap();
                        for byte_idx in 0..bool_mask_bytes {
                            writeln!(ew_body, "\t_wU8(buf, off, _bm{byte_idx}); off += 1").unwrap();
                        }
                    }
                    for (i, t) in norm_params.iter().enumerate() {
                        if pack_bools && bool_indices.contains(&i) {
                            continue;
                        }
                        if is_fast_inlineable(t) {
                            self.emit_inline_write(
                                t,
                                &arg_names[i],
                                false,
                                FailMode::Error,
                                "\t",
                                &mut ew_body,
                            );
                        } else {
                            let (w_fn, _) = param_codecs[i].as_ref().unwrap();
                            writeln!(
                                ew_body,
                                "\tbuf, off, rc = {w_fn}(buf, off, refs, rc, {}, maxB)",
                                arg_names[i]
                            )
                            .unwrap();
                        }
                    }
                    writeln!(ew_body, "\treturn buf, off, rc").unwrap();
                    writeln!(
                        self.helpers,
                        "local function {ew_name}(buf: buffer, off: number, refs: {{ any }}?, {typed_arg_list}): (buffer, number, number)"
                    )
                    .unwrap();
                    self.helpers.push_str(&ew_body);
                    writeln!(self.helpers, "end\n").unwrap();
                }

                // Emit hoisted decoder helper
                let mut dr_body = String::new();
                writeln!(
                    dr_body,
                    "\tlocal off, ri, budget = startOff, 0, {MAX_ZERO_SIZE_BUDGET}"
                )
                .unwrap();
                if pack_bools {
                    for byte_idx in 0..bool_mask_bytes {
                        writeln!(
                            dr_body,
                            "\tlocal _bm{byte_idx} = _rU8(rawBuf, off); off += 1"
                        )
                        .unwrap();
                    }
                    let rem = bool_indices.len() % 8;
                    if rem != 0 {
                        let last = bool_mask_bytes - 1;
                        let unused_mask = 255u32 ^ ((1u32 << rem) - 1);
                        writeln!(
                            dr_body,
                            "\tif _band(_bm{last}, {unused_mask}) ~= 0 then error(\"invalid boolean bitmask\", 0) end"
                        )
                        .unwrap();
                    }
                    for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                        let byte_idx = slot_idx / 8;
                        let bit_val = 1u32 << (slot_idx % 8);
                        writeln!(
                            dr_body,
                            "\tlocal r{} = (_band(_bm{byte_idx}, {bit_val}) ~= 0)",
                            p_idx + 1
                        )
                        .unwrap();
                    }
                }
                for (i, t) in norm_params.iter().enumerate() {
                    if pack_bools && bool_indices.contains(&i) {
                        continue;
                    }
                    if is_fast_inlineable(t) {
                        self.emit_inline_read(
                            t,
                            "rawBuf",
                            &format!("r{}", i + 1),
                            FailMode::Error,
                            "\t",
                            &mut dr_body,
                        );
                    } else {
                        let (_, r_fn) = param_codecs[i].as_ref().unwrap();
                        writeln!(
                            dr_body,
                            "\tlocal r{}; r{}, off, ri, budget = {r_fn}(rawBuf, off, len, refs, ri, rc, budget)",
                            i + 1,
                            i + 1
                        )
                        .unwrap();
                    }
                }
                writeln!(
                    dr_body,
                    "\tif off ~= len then error(\"trailing bytes in payload\", 0) end"
                )
                .unwrap();
                if params_have_refs {
                    writeln!(
                        dr_body,
                        "\tif refs ~= nil and ri < rc then for j = ri + 1, rc do if refs[j] ~= nil then error(\"extra trailing ref\", 0) end end end"
                    )
                    .unwrap();
                }
                let ret_vars: Vec<String> = (1..=n).map(|i| format!("r{i}")).collect();
                writeln!(dr_body, "\treturn {}", ret_vars.join(", ")).unwrap();
                writeln!(
                    self.helpers,
                    "local function {dr_name}(rawBuf: buffer, startOff: number, len: number, refs: {{ any }}?, rc: number)"
                )
                .unwrap();
                self.helpers.push_str(&dr_body);
                writeln!(self.helpers, "end\n").unwrap();

                // Emit compact endpoint encodeArgs delegating to hoisted helper (0 closure allocs)
                writeln!(ep_buf, "\t\t\t\tencodeArgs = function(...: any)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal argN = select(\"#\", ...)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tif argN > {n} then").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tfor i = {}, argN do if select(i, ...) ~= nil then return false, \"too many arguments\", nil, 0 end end",
                    n + 1
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal {arg_list} = ...").unwrap();
                if let Some(fixed_n) = static_params_size {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\treturn Codec.encodeFixed({fixed_n}, {params_have_refs}, {ew_name}, {arg_list})"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\treturn Codec.encodeDynamic({max_bytes}, {params_have_refs}, {ew_name}, {arg_list})"
                    )
                    .unwrap();
                }
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                // Emit compact endpoint decodeArgs delegating to hoisted helper (0 closure allocs)
                if is_request {
                    writeln!(
                        ep_buf,
                        "\t\t\t\tdecodeArgs = function(rawBuf: any, startOff: number, ...: any)"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        ep_buf,
                        "\t\t\t\tdecodeArgs = function(rawBuf: any, ...: any)"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal startOff = 0").unwrap();
                }
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif type(rawBuf) ~= \"buffer\" then return false, \"expected buffer payload\" end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal len = _bufLen(rawBuf)").unwrap();
                if let Some(fixed_n) = static_params_size {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif (len - startOff) ~= {fixed_n} then return false, \"invalid payload length\" end"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif len > {max_bytes} or startOff > len then return false, \"payload exceeds size limit\" end"
                    )
                    .unwrap();
                }
                writeln!(ep_buf, "\t\t\t\t\tlocal rc = select(\"#\", ...)").unwrap();
                if !params_have_refs {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif rc > 0 then for i = 1, rc do if select(i, ...) ~= nil then return false, \"unexpected trailing argument\" end end end"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal refs: {{ any }}? = nil").unwrap();
                } else {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif rc > {MAX_REFS} then return false, \"too many trailing refs\" end"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal refs: {{ any }}? = if rc > 0 then table.pack(...) else nil"
                    )
                    .unwrap();
                }
                let out_vars: Vec<String> = (1..=n).map(|i| format!("v{i}")).collect();
                let out_list = out_vars.join(", ");
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal ok, {out_list} = pcall({dr_name}, rawBuf, startOff, len, refs, rc)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif not ok then return false, tostring(v1) end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, nil, {out_list}").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            }
        }

        // Request return codec (also hoisted for 0 closure allocs!)
        if is_request && let Some(ret_ty) = &ep.return_type {
            let norm_ret = normalize_type(ret_ty);
            let ret_has_refs = has_refs(&norm_ret);
            let ret_static = static_wire_size(&norm_ret);
            let (rw, rr) = self.ensure_type_codec(&norm_ret);

            let ret_id = self.fresh_id();
            let rew_name = format!("_rew_{ret_id}");
            let rdr_name = format!("_rdr_{ret_id}");

            writeln!(ep_buf, "\t\t\t\treturnHasRefs = {ret_has_refs},").unwrap();
            writeln!(ep_buf, "\t\t\t\tencodeReturn = function(val: any)").unwrap();
            if let Some(fixed_n) = ret_static {
                if fixed_n == 0 && !ret_has_refs {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal ok, err = pcall({rw}, _bufCreate(0), 0, nil, 0, val, 0)"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif not ok then return false, tostring(err), nil, 0 end"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\treturn true, nil, nil, 0").unwrap();
                } else {
                    writeln!(
                        self.helpers,
                        "local function {rew_name}(buf: buffer, refs: {{ any }}?, val: any): number\n\tlocal _, _, rc = {rw}(buf, 0, refs, 0, val, {fixed_n})\n\treturn rc\nend\n"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\treturn Codec.encodeFixed({fixed_n}, {ret_has_refs}, {rew_name}, val)"
                    )
                    .unwrap();
                }
            } else {
                writeln!(
                    self.helpers,
                    "local function {rew_name}(buf: buffer, off: number, refs: {{ any }}?, val: any): (buffer, number, number)\n\treturn {rw}(buf, off, refs, 0, val, {max_reliable})\nend\n"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn Codec.encodeDynamic({max_reliable}, {ret_has_refs}, {rew_name}, val)"
                )
                .unwrap();
            }
            writeln!(ep_buf, "\t\t\t\tend,").unwrap();

            // Hoist reply decoder
            let mut rdr_body = String::new();
            writeln!(
                rdr_body,
                "\tlocal r, off, ri, _ = {rr}(rawBuf, startOff, len, refs, 0, rc, {MAX_ZERO_SIZE_BUDGET})"
            )
            .unwrap();
            writeln!(
                rdr_body,
                "\tif off ~= len then error(\"trailing bytes in reply\", 0) end"
            )
            .unwrap();
            if ret_has_refs {
                writeln!(
                    rdr_body,
                    "\tif refs ~= nil and ri < rc then for j = ri + 1, rc do if refs[j] ~= nil then error(\"extra trailing reply ref\", 0) end end end"
                )
                .unwrap();
            }
            writeln!(rdr_body, "\treturn r").unwrap();
            writeln!(
                self.helpers,
                "local function {rdr_name}(rawBuf: buffer, startOff: number, len: number, refs: {{ any }}?, rc: number)"
            )
            .unwrap();
            self.helpers.push_str(&rdr_body);
            writeln!(self.helpers, "end\n").unwrap();

            writeln!(
                ep_buf,
                "\t\t\t\tdecodeReturn = function(rawBuf: any, startOff: number, ...: any)"
            )
            .unwrap();
            writeln!(
                ep_buf,
                "\t\t\t\t\tif type(rawBuf) ~= \"buffer\" then return false, \"expected buffer reply\" end"
            )
            .unwrap();
            writeln!(ep_buf, "\t\t\t\t\tlocal len = _bufLen(rawBuf)").unwrap();
            if let Some(fixed_n) = ret_static {
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif (len - startOff) ~= {fixed_n} then return false, \"invalid reply length\" end"
                )
                .unwrap();
            } else {
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif len > {max_reliable} or startOff > len then return false, \"reply exceeds size limit\" end"
                )
                .unwrap();
            }
            writeln!(ep_buf, "\t\t\t\t\tlocal rc = select(\"#\", ...)").unwrap();
            if !ret_has_refs {
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif rc > 0 then for i = 1, rc do if select(i, ...) ~= nil then return false, \"unexpected trailing reply ref\" end end end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal refs: {{ any }}? = nil").unwrap();
            } else {
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif rc > {MAX_REFS} then return false, \"too many reply refs\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal refs: {{ any }}? = if rc > 0 then table.pack(...) else nil"
                )
                .unwrap();
            }
            writeln!(
                ep_buf,
                "\t\t\t\t\tlocal ok, val = pcall({rdr_name}, rawBuf, startOff, len, refs, rc)"
            )
            .unwrap();
            writeln!(
                ep_buf,
                "\t\t\t\t\tif not ok then return false, tostring(val) end"
            )
            .unwrap();
            writeln!(ep_buf, "\t\t\t\t\treturn true, nil, val").unwrap();
            writeln!(ep_buf, "\t\t\t\tend,").unwrap();
        }
    }

    /// Returns the combined hoisted prelude + deduplicated codec helper functions for the top of `Schema.luau`.
    pub fn finish_definitions(self) -> String {
        let mut out = String::new();
        if self.used_any_codec || !self.prelude.is_empty() || !self.helpers.is_empty() {
            out.push_str(
                "local _bufCreate = buffer.create\n\
local _bufLen = buffer.len\n\
local _wU8 = buffer.writeu8\n\
local _rU8 = buffer.readu8\n\
local _wU16 = buffer.writeu16\n\
local _rU16 = buffer.readu16\n\
local _wU32 = buffer.writeu32\n\
local _rU32 = buffer.readu32\n\
local _wI8 = buffer.writei8\n\
local _rI8 = buffer.readi8\n\
local _wI16 = buffer.writei16\n\
local _rI16 = buffer.readi16\n\
local _wI32 = buffer.writei32\n\
local _rI32 = buffer.readi32\n\
local _wF32 = buffer.writef32\n\
local _rF32 = buffer.readf32\n\
local _wF64 = buffer.writef64\n\
local _rF64 = buffer.readf64\n\
local _ensure = Codec.ensure\n\
local _typeof = Codec.typeof\n\
local _vec3New = Codec.newVector3\n\
local _band = bit32.band\n\n",
            );
        }
        if !self.prelude.is_empty() {
            out.push_str(&self.prelude);
            out.push('\n');
        }
        if !self.helpers.is_empty() {
            out.push_str(&self.helpers);
        }
        out
    }
}

fn native_write_fn(dt: &str) -> Option<&'static str> {
    Some(match dt {
        "Vector3" => "writeVector3",
        "Vector2" => "writeVector2",
        "Vector3int16" => "writeVector3int16",
        "Vector2int16" => "writeVector2int16",
        "Color3" => "writeColor3",
        "BrickColor" => "writeBrickColor",
        "UDim" => "writeUDim",
        "UDim2" => "writeUDim2",
        "CFrame" => "writeCFrame",
        "DateTime" => "writeDateTime",
        "Faces" => "writeFaces",
        "Axes" => "writeAxes",
        "Region3int16" => "writeRegion3int16",
        _ => return None,
    })
}

fn native_read_fn(dt: &str) -> Option<&'static str> {
    Some(match dt {
        "Vector3" => "readVector3",
        "Vector2" => "readVector2",
        "Vector3int16" => "readVector3int16",
        "Vector2int16" => "readVector2int16",
        "Color3" => "readColor3",
        "BrickColor" => "readBrickColor",
        "UDim" => "readUDim",
        "UDim2" => "readUDim2",
        "CFrame" => "readCFrame",
        "DateTime" => "readDateTime",
        "Faces" => "readFaces",
        "Axes" => "readAxes",
        "Region3int16" => "readRegion3int16",
        _ => return None,
    })
}
