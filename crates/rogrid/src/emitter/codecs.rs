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

#[derive(Clone, Debug)]
enum BitSlotKind {
    Bool,
    Optional,
    /// Small pure string-literal union (`2..=16` variants -> `1..=4` bits), stored 0-based.
    SmallStrUnion(Vec<String>),
}

#[derive(Clone, Debug)]
struct RecordBitSlot {
    field_idx: usize,
    kind: BitSlotKind,
    byte_idx: usize,
    bit_offset: u32,
    bit_width: u32,
}

struct RecordBitPlan {
    slots: Vec<RecordBitSlot>,
    byte_used_bits: Vec<u32>,
    mask_bytes: usize,
}

impl RecordBitPlan {
    fn find_slot(&self, field_idx: usize) -> Option<&RecordBitSlot> {
        self.slots.iter().find(|s| s.field_idx == field_idx)
    }

    fn has_slot(&self, field_idx: usize) -> bool {
        self.slots.iter().any(|s| s.field_idx == field_idx)
    }
}

fn is_folded_optional_string_union(inner: &TypeIR) -> bool {
    matches!(
        inner,
        TypeIR::Union(variants) if is_pure_string_literal_union(variants) && variants.len() <= 255
    )
}

fn analyze_record_bits(fields: &[RecordField]) -> RecordBitPlan {
    let mut candidates: Vec<(usize, BitSlotKind, u32)> = Vec::new();
    for (i, f) in fields.iter().enumerate() {
        match &f.ty {
            TypeIR::Boolean => candidates.push((i, BitSlotKind::Bool, 1)),
            TypeIR::Optional(inner) if !is_folded_optional_string_union(inner) => {
                candidates.push((i, BitSlotKind::Optional, 1));
            }
            TypeIR::Union(variants)
                if is_pure_string_literal_union(variants) && (2..=16).contains(&variants.len()) =>
            {
                let lits: Vec<String> = variants
                    .iter()
                    .filter_map(|v| match v {
                        TypeIR::LiteralString(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                let width = (lits.len() as u32 - 1).ilog2() + 1;
                candidates.push((i, BitSlotKind::SmallStrUnion(lits), width));
            }
            _ => {}
        }
    }

    let mut cur_byte = 0usize;
    let mut cur_bit = 0u32;
    let mut slots: Vec<RecordBitSlot> = Vec::with_capacity(candidates.len());
    let mut byte_used_bits: Vec<u32> = Vec::new();
    for (field_idx, kind, width) in candidates {
        if cur_bit + width > 8 {
            byte_used_bits.push(cur_bit);
            cur_byte += 1;
            cur_bit = 0;
        }
        slots.push(RecordBitSlot {
            field_idx,
            kind,
            byte_idx: cur_byte,
            bit_offset: cur_bit,
            bit_width: width,
        });
        cur_bit += width;
    }
    if cur_bit > 0 {
        byte_used_bits.push(cur_bit);
    }
    let mask_bytes = byte_used_bits.len();

    // Only bitpack when mask bytes strictly save wire bytes compared to 1 byte per candidate.
    if mask_bytes > 0 && mask_bytes < slots.len() {
        RecordBitPlan {
            slots,
            byte_used_bits,
            mask_bytes,
        }
    } else {
        RecordBitPlan {
            slots: Vec::new(),
            byte_used_bits: Vec::new(),
            mask_bytes: 0,
        }
    }
}

fn ast_node_count(ty: &TypeIR) -> usize {
    match ty {
        TypeIR::Optional(inner) | TypeIR::Array(inner) => 1 + ast_node_count(inner),
        TypeIR::Map { key, value } => 1 + ast_node_count(key) + ast_node_count(value),
        TypeIR::Record(fields) => 1 + fields.iter().map(|f| ast_node_count(&f.ty)).sum::<usize>(),
        TypeIR::Union(variants) => 1 + variants.iter().map(ast_node_count).sum::<usize>(),
        _ => 1,
    }
}

/// Returns true if `ty` can be compiled into a zero-`pcall`, inline-bounds-checked codec
/// without vararg refs or zero-size collection element budgets.
fn is_nothrow_eligible_inner(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::Boolean
        | TypeIR::Number
        | TypeIR::CompactNumber(_)
        | TypeIR::String
        | TypeIR::Buffer => true,
        TypeIR::RobloxDataType(dt) => dt == "Vector3",
        TypeIR::Union(variants) => is_pure_string_literal_union(variants),
        TypeIR::Optional(inner) => {
            !matches!(inner.as_ref(), TypeIR::Nil) && is_nothrow_eligible_inner(inner)
        }
        TypeIR::Array(elem) => min_wire_bytes(elem) > 0 && is_nothrow_eligible_inner(elem),
        TypeIR::Map { key, value } => {
            min_wire_bytes(key) + min_wire_bytes(value) > 0
                && is_nothrow_eligible_inner(key)
                && is_nothrow_eligible_inner(value)
        }
        TypeIR::Record(fields) => {
            !fields.is_empty() && fields.iter().all(|f| is_nothrow_eligible_inner(&f.ty))
        }
        _ => false,
    }
}

fn is_nothrow_eligible(ty: &TypeIR) -> bool {
    !has_refs(ty) && ast_node_count(ty) <= 40 && is_nothrow_eligible_inner(ty)
}

fn compact_check_expr(k: CompactNumberKind, val_expr: &str) -> (String, String) {
    match k {
        CompactNumberKind::U8 => (
            format!("_type({val_expr}) ~= \"number\" or _band({val_expr}, 255) ~= {val_expr}"),
            "expected u8 integer in [0, 255]".to_string(),
        ),
        CompactNumberKind::U16 => (
            format!("_type({val_expr}) ~= \"number\" or _band({val_expr}, 65535) ~= {val_expr}"),
            "expected u16 integer in [0, 65535]".to_string(),
        ),
        CompactNumberKind::U32 => (
            format!("_type({val_expr}) ~= \"number\" or _bor({val_expr}, 0) ~= {val_expr}"),
            "expected u32 integer in [0, 4294967295]".to_string(),
        ),
        CompactNumberKind::I8 => (
            format!(
                "_type({val_expr}) ~= \"number\" or _band({val_expr} + 128, 255) ~= {val_expr} + 128"
            ),
            "expected i8 integer in [-128, 127]".to_string(),
        ),
        CompactNumberKind::I16 => (
            format!(
                "_type({val_expr}) ~= \"number\" or _band({val_expr} + 32768, 65535) ~= {val_expr} + 32768"
            ),
            "expected i16 integer in [-32768, 32767]".to_string(),
        ),
        CompactNumberKind::I32 => (
            format!(
                "_type({val_expr}) ~= \"number\" or _bor({val_expr} + 2147483648, 0) ~= {val_expr} + 2147483648"
            ),
            "expected i32 integer in [-2147483648, 2147483647]".to_string(),
        ),
        CompactNumberKind::F32 => (
            format!(
                "_type({val_expr}) ~= \"number\" or not ({val_expr} <= 3.4028234663852886e38 and {val_expr} >= -3.4028234663852886e38)"
            ),
            "expected finite f32".to_string(),
        ),
    }
}

#[derive(Clone, Copy)]
struct OffsetPos<'a> {
    base: &'a str,
    delta: usize,
}

impl<'a> OffsetPos<'a> {
    fn new(base: &'a str, delta: usize) -> Self {
        Self { base, delta }
    }

    fn fmt(self, extra: usize) -> String {
        fmt_offset(self.base, self.delta + extra)
    }
}

#[derive(Clone, Copy)]
struct EmitStyle<'a> {
    fail: FailMode,
    ind: &'a str,
}

impl<'a> EmitStyle<'a> {
    fn new(fail: FailMode, ind: &'a str) -> Self {
        Self { fail, ind }
    }
}

fn is_recursive_delta_type(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::Record(fields) => !fields.is_empty(),
        TypeIR::Map { key, .. } => *key.as_ref() == TypeIR::String,
        TypeIR::Optional(inner) => match inner.as_ref() {
            TypeIR::Record(fields) => !fields.is_empty(),
            TypeIR::Map { key, .. } => *key.as_ref() == TypeIR::String,
            _ => false,
        },
        _ => false,
    }
}

fn may_need_deep_eq(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::Buffer | TypeIR::Array(_) | TypeIR::Map { .. } | TypeIR::Record(_) => true,
        TypeIR::Optional(inner) => may_need_deep_eq(inner),
        TypeIR::Union(variants) => variants.iter().any(may_need_deep_eq),
        _ => false,
    }
}

fn may_contain_table(ty: &TypeIR) -> bool {
    match ty {
        TypeIR::Array(_) | TypeIR::Map { .. } | TypeIR::Record(_) => true,
        TypeIR::Optional(inner) => may_contain_table(inner),
        TypeIR::Union(variants) => variants.iter().any(may_contain_table),
        _ => false,
    }
}

fn fmt_offset(base: &str, delta: usize) -> String {
    if base == "0" {
        delta.to_string()
    } else if delta == 0 {
        base.to_string()
    } else {
        format!("{base} + {delta}")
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
                if let Some(slot) = plan.find_slot(i) {
                    match slot.kind {
                        BitSlotKind::Bool | BitSlotKind::SmallStrUnion(_) => continue,
                        BitSlotKind::Optional => {
                            // Bitpacked optional: fixed only if inner is 0 bytes (e.g. Optional(Instance)).
                            if let TypeIR::Optional(inner) = &f.ty
                                && static_wire_size(inner) == Some(0)
                            {
                                continue;
                            }
                            return None;
                        }
                    }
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
                if plan.has_slot(i) {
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
    ReturnNoThrowWrite,
    ReturnNoThrowRead,
    ReturnStreamWriteFalse,
    ReturnStreamReadFalse,
}

impl FailMode {
    fn emit_fail(self, msg: &str) -> String {
        let lit = luau_string_literal(msg);
        match self {
            FailMode::Error => format!("error({lit}, 0)"),
            FailMode::ReturnEncodeFalse => format!("return false, {lit}, nil, 0"),
            FailMode::ReturnDecodeFalse => format!("return false, {lit}"),
            FailMode::ReturnNoThrowWrite => format!("return false, buf, off, cap, {lit}"),
            FailMode::ReturnNoThrowRead => format!("return false, {lit}, off"),
            FailMode::ReturnStreamWriteFalse => {
                format!("return false, {lit}, _startOff, _startRc")
            }
            FailMode::ReturnStreamReadFalse => format!("return false, {lit}, off, ri, budget"),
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
    nothrow_helpers: BTreeMap<String, (String, String)>,
    state_delta_helpers: BTreeMap<String, (String, String)>,
    validator_hoists: BTreeMap<String, String>,
    enum_hoists: BTreeMap<String, String>,
    str_union_hoists: BTreeMap<String, (String, String)>,
    str_union_i2s_hoists: BTreeMap<String, String>,
    next_id: usize,
    used_any_codec: bool,
    used_cframe_array: bool,
    used_state_delta: bool,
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
            nothrow_helpers: BTreeMap::new(),
            state_delta_helpers: BTreeMap::new(),
            validator_hoists: BTreeMap::new(),
            enum_hoists: BTreeMap::new(),
            str_union_hoists: BTreeMap::new(),
            str_union_i2s_hoists: BTreeMap::new(),
            next_id: 0,
            used_any_codec: false,
            used_cframe_array: false,
            used_state_delta: false,
        }
    }

    fn emit_inline_write_at(
        &mut self,
        ty: &TypeIR,
        val_expr: &str,
        pos: OffsetPos<'_>,
        style: EmitStyle<'_>,
        out: &mut String,
    ) {
        let ind = style.ind;
        let fail = style.fail;
        let off0 = pos.fmt(0);
        match ty {
            TypeIR::Boolean => {
                let err = fail.emit_fail("expected boolean");
                writeln!(
                    out,
                    "{ind}if _type({val_expr}) ~= \"boolean\" then {err} end"
                )
                .unwrap();
                writeln!(out, "{ind}_wU8(buf, {off0}, if {val_expr} then 1 else 0)").unwrap();
            }
            TypeIR::Number => {
                let err = fail.emit_fail("expected finite number");
                writeln!(
                    out,
                    "{ind}if _type({val_expr}) ~= \"number\" or {val_expr} * 0 ~= 0 then {err} end"
                )
                .unwrap();
                writeln!(out, "{ind}_wF64(buf, {off0}, {val_expr})").unwrap();
            }
            TypeIR::CompactNumber(k) => {
                let wop = k.write_op();
                let (cond, msg) = compact_check_expr(*k, val_expr);
                let err = fail.emit_fail(&msg);
                writeln!(out, "{ind}if {cond} then {err} end").unwrap();
                writeln!(out, "{ind}{wop}(buf, {off0}, {val_expr})").unwrap();
            }
            TypeIR::RobloxDataType(dt) if dt == "Vector3" => {
                let err_t = fail.emit_fail("expected Vector3");
                let err_f = fail.emit_fail("Vector3 contains non-finite component");
                let off4 = pos.fmt(4);
                let off8 = pos.fmt(8);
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
                writeln!(out, "{ind}if (_vx + _vy + _vz) * 0 ~= 0 then {err_f} end").unwrap();
                writeln!(out, "{ind}_wF32(buf, {off0}, _vx)").unwrap();
                writeln!(out, "{ind}_wF32(buf, {off4}, _vy)").unwrap();
                writeln!(out, "{ind}_wF32(buf, {off8}, _vz)").unwrap();
            }
            TypeIR::Union(variants) if is_pure_string_literal_union(variants) => {
                let use_u16 = variants.len() > 255;
                let wop = if use_u16 { "_wU16" } else { "_wU8" };
                let lits: Vec<&str> = variants
                    .iter()
                    .filter_map(|v| match v {
                        TypeIR::LiteralString(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                let err = fail.emit_fail("invalid union literal");
                if lits.len() <= 4 {
                    write!(out, "{ind}local _uidx: number; ").unwrap();
                    for (idx, lit) in lits.iter().enumerate() {
                        let kw = if idx == 0 { "if" } else { "elseif" };
                        write!(
                            out,
                            "{kw} {val_expr} == {} then _uidx = {} ",
                            luau_string_literal(lit),
                            idx + 1
                        )
                        .unwrap();
                    }
                    writeln!(out, "else {err} end").unwrap();
                } else {
                    let (s2i, _) = self.hoist_str_union(&lits);
                    writeln!(
                        out,
                        "{ind}local _uidx = {s2i}[{val_expr}]; if _uidx == nil then {err} end"
                    )
                    .unwrap();
                }
                writeln!(out, "{ind}{wop}(buf, {off0}, _uidx)").unwrap();
            }
            _ => unreachable!("emit_inline_write_at called on non-inlineable type"),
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
        let sz = static_wire_size(ty).expect("inlineable type must have static size");
        if !pre_ensured {
            writeln!(out, "{ind}buf = _ensure(buf, off, {sz}, maxB)").unwrap();
        }
        self.emit_inline_write_at(
            ty,
            val_expr,
            OffsetPos::new("off", 0),
            EmitStyle::new(fail, ind),
            out,
        );
        writeln!(out, "{ind}off += {sz}").unwrap();
    }

    fn emit_inline_read_at(
        &mut self,
        ty: &TypeIR,
        buf_expr: &str,
        dst_var: &str,
        pos: OffsetPos<'_>,
        style: EmitStyle<'_>,
        out: &mut String,
    ) {
        let ind = style.ind;
        let fail = style.fail;
        let off0 = pos.fmt(0);
        match ty {
            TypeIR::Boolean => {
                let err = fail.emit_fail("invalid boolean byte");
                writeln!(out, "{ind}local _bb = _rU8({buf_expr}, {off0})").unwrap();
                writeln!(out, "{ind}if _bb > 1 then {err} end").unwrap();
                writeln!(out, "{ind}local {dst_var} = (_bb == 1)").unwrap();
            }
            TypeIR::Number => {
                let err = fail.emit_fail("non-finite f64");
                writeln!(out, "{ind}local {dst_var} = _rF64({buf_expr}, {off0})").unwrap();
                writeln!(out, "{ind}if {dst_var} * 0 ~= 0 then {err} end").unwrap();
            }
            TypeIR::CompactNumber(k) => {
                let rop = k.read_op();
                writeln!(out, "{ind}local {dst_var} = {rop}({buf_expr}, {off0})").unwrap();
                if k == &CompactNumberKind::F32 {
                    let err = fail.emit_fail("non-finite f32");
                    writeln!(out, "{ind}if {dst_var} * 0 ~= 0 then {err} end").unwrap();
                }
            }
            TypeIR::RobloxDataType(dt) if dt == "Vector3" => {
                let err = fail.emit_fail("non-finite Vector3");
                let off4 = pos.fmt(4);
                let off8 = pos.fmt(8);
                writeln!(out, "{ind}local _vx = _rF32({buf_expr}, {off0})").unwrap();
                writeln!(out, "{ind}local _vy = _rF32({buf_expr}, {off4})").unwrap();
                writeln!(out, "{ind}local _vz = _rF32({buf_expr}, {off8})").unwrap();
                writeln!(out, "{ind}if (_vx + _vy + _vz) * 0 ~= 0 then {err} end").unwrap();
                writeln!(out, "{ind}local {dst_var} = _vec3New(_vx, _vy, _vz)").unwrap();
            }
            TypeIR::Union(variants) if is_pure_string_literal_union(variants) => {
                let use_u16 = variants.len() > 255;
                let rop = if use_u16 { "_rU16" } else { "_rU8" };
                let lits: Vec<&str> = variants
                    .iter()
                    .filter_map(|v| match v {
                        TypeIR::LiteralString(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                let i2s = self.hoist_str_union_i2s(&lits);
                let err = fail.emit_fail("invalid union tag");
                writeln!(
                    out,
                    "{ind}local {dst_var} = {i2s}[{rop}({buf_expr}, {off0})]; if {dst_var} == nil then {err} end"
                )
                .unwrap();
            }
            _ => unreachable!("emit_inline_read_at called on non-inlineable type"),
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
        let sz = static_wire_size(ty).expect("inlineable type must have static size");
        self.emit_inline_read_at(
            ty,
            buf_expr,
            dst_var,
            OffsetPos::new("off", 0),
            EmitStyle::new(fail, ind),
            out,
        );
        writeln!(out, "{ind}off += {sz}").unwrap();
    }

    fn emit_small_union_bit_pack(
        &mut self,
        val_expr: &str,
        lits: &[String],
        bm_var: &str,
        bit_offset: u32,
        style: EmitStyle<'_>,
        out: &mut String,
    ) {
        let ind = style.ind;
        let err = style.fail.emit_fail("invalid union literal");
        if lits.len() <= 4 {
            write!(out, "{ind}").unwrap();
            for (idx, lit) in lits.iter().enumerate() {
                let kw = if idx == 0 { "if" } else { "elseif" };
                let add = (idx as u32) << bit_offset;
                if add == 0 {
                    write!(out, "{kw} {val_expr} == {} then ", luau_string_literal(lit)).unwrap();
                } else {
                    write!(
                        out,
                        "{kw} {val_expr} == {} then {bm_var} += {add} ",
                        luau_string_literal(lit)
                    )
                    .unwrap();
                }
            }
            writeln!(out, "else {err} end").unwrap();
        } else {
            let lit_refs: Vec<&str> = lits.iter().map(String::as_str).collect();
            let (s2i, _) = self.hoist_str_union(&lit_refs);
            let scale = 1u32 << bit_offset;
            writeln!(
                out,
                "{ind}local _ui = {s2i}[{val_expr}]; if _ui == nil then {err} end"
            )
            .unwrap();
            if scale == 1 {
                writeln!(out, "{ind}{bm_var} += (_ui - 1)").unwrap();
            } else {
                writeln!(out, "{ind}{bm_var} += (_ui - 1) * {scale}").unwrap();
            }
        }
    }

    fn emit_small_union_bit_unpack(
        &mut self,
        dst_var: &str,
        lits: &[String],
        bm_var: &str,
        slot: &RecordBitSlot,
        style: EmitStyle<'_>,
        out: &mut String,
    ) {
        let ind = style.ind;
        let lit_refs: Vec<&str> = lits.iter().map(String::as_str).collect();
        let i2s = self.hoist_str_union_i2s(&lit_refs);
        let mask = (1u32 << slot.bit_width) - 1;
        let idx_expr = if slot.bit_offset == 0 {
            format!("_band({bm_var}, {mask}) + 1")
        } else {
            format!("_band(_rshift({bm_var}, {}), {mask}) + 1", slot.bit_offset)
        };
        let err = style.fail.emit_fail("invalid union tag");
        writeln!(
            out,
            "{ind}local {dst_var} = {i2s}[{idx_expr}]; if {dst_var} == nil then {err} end"
        )
        .unwrap();
    }

    fn emit_fast_record_write_inline(
        &mut self,
        fields: &[RecordField],
        val_expr: &str,
        pre_ensured: bool,
        fail: FailMode,
        ind: &str,
        out: &mut String,
    ) {
        let rec_ty = TypeIR::Record(fields.to_vec());
        let total_sz = static_wire_size(&rec_ty).expect("fast record must be fixed size");
        let plan = analyze_record_bits(fields);
        let style = EmitStyle::new(fail, ind);

        let err_tbl = fail.emit_fail("expected record table");
        let err_extra = fail.emit_fail("unexpected extra key in record");
        writeln!(
            out,
            "{ind}if _type({val_expr}) ~= \"table\" then {err_tbl} end"
        )
        .unwrap();
        writeln!(out, "{ind}local _seen = 0").unwrap();
        writeln!(out, "{ind}for _ in {val_expr} do _seen += 1 end").unwrap();
        writeln!(
            out,
            "{ind}if _seen ~= {} then {err_extra} end",
            fields.len()
        )
        .unwrap();
        if !pre_ensured {
            writeln!(out, "{ind}buf = _ensure(buf, off, {total_sz}, maxB)").unwrap();
        }
        let mut delta = 0usize;
        if plan.mask_bytes > 0 {
            for byte_idx in 0..plan.mask_bytes {
                writeln!(out, "{ind}local _bm{byte_idx} = 0").unwrap();
            }
            for (slot_idx, slot) in plan.slots.iter().enumerate() {
                let fkey = luau_string_literal(&fields[slot.field_idx].name);
                let bm = format!("_bm{}", slot.byte_idx);
                let bf = format!("_bf{slot_idx}");
                writeln!(out, "{ind}local {bf} = {val_expr}[{fkey}]").unwrap();
                match &slot.kind {
                    BitSlotKind::Bool => {
                        let err_b = fail.emit_fail("expected boolean");
                        let bit_val = 1u32 << slot.bit_offset;
                        writeln!(out, "{ind}if _type({bf}) ~= \"boolean\" then {err_b} end")
                            .unwrap();
                        writeln!(out, "{ind}if {bf} then {bm} += {bit_val} end").unwrap();
                    }
                    BitSlotKind::SmallStrUnion(lits) => {
                        self.emit_small_union_bit_pack(&bf, lits, &bm, slot.bit_offset, style, out);
                    }
                    BitSlotKind::Optional => {
                        unreachable!("fast fixed record cannot contain Optional bit slots")
                    }
                }
            }
            for byte_idx in 0..plan.mask_bytes {
                let off_s = fmt_offset("off", delta);
                writeln!(out, "{ind}_wU8(buf, {off_s}, _bm{byte_idx})").unwrap();
                delta += 1;
            }
        }
        for (i, f) in fields.iter().enumerate() {
            if plan.has_slot(i) {
                continue;
            }
            let fkey = luau_string_literal(&f.name);
            let var_name = format!("_fv{i}");
            writeln!(out, "{ind}local {var_name} = {val_expr}[{fkey}]").unwrap();
            self.emit_inline_write_at(&f.ty, &var_name, OffsetPos::new("off", delta), style, out);
            delta += static_wire_size(&f.ty).unwrap();
        }
        writeln!(out, "{ind}off += {total_sz}").unwrap();
    }

    fn emit_fast_record_read_inline(
        &mut self,
        fields: &[RecordField],
        buf_expr: &str,
        dst_expr: &str,
        fail: FailMode,
        ind: &str,
        out: &mut String,
    ) {
        let rec_ty = TypeIR::Record(fields.to_vec());
        let total_sz = static_wire_size(&rec_ty).expect("fast record must be fixed size");
        let plan = analyze_record_bits(fields);
        let style = EmitStyle::new(fail, ind);
        let mut delta = 0usize;
        if plan.mask_bytes > 0 {
            let err_bm = fail.emit_fail("invalid bitmask");
            for (byte_idx, &used) in plan.byte_used_bits.iter().enumerate() {
                let off_s = fmt_offset("off", delta);
                writeln!(out, "{ind}local _bm{byte_idx} = _rU8({buf_expr}, {off_s})").unwrap();
                delta += 1;
                if used < 8 {
                    let unused_mask = 255u32 ^ ((1u32 << used) - 1);
                    writeln!(
                        out,
                        "{ind}if _band(_bm{byte_idx}, {unused_mask}) ~= 0 then {err_bm} end"
                    )
                    .unwrap();
                }
            }
            for slot in &plan.slots {
                let bm = format!("_bm{}", slot.byte_idx);
                let dst = format!("_rf{}", slot.field_idx);
                match &slot.kind {
                    BitSlotKind::Bool => {
                        let bit_val = 1u32 << slot.bit_offset;
                        writeln!(out, "{ind}local {dst} = (_band({bm}, {bit_val}) ~= 0)").unwrap();
                    }
                    BitSlotKind::SmallStrUnion(lits) => {
                        self.emit_small_union_bit_unpack(&dst, lits, &bm, slot, style, out);
                    }
                    BitSlotKind::Optional => {
                        unreachable!("fast fixed record cannot contain Optional bit slots")
                    }
                }
            }
        }
        for (i, f) in fields.iter().enumerate() {
            if plan.has_slot(i) {
                continue;
            }
            let dst_var = format!("_rf{i}");
            self.emit_inline_read_at(
                &f.ty,
                buf_expr,
                &dst_var,
                OffsetPos::new("off", delta),
                style,
                out,
            );
            delta += static_wire_size(&f.ty).unwrap();
        }
        writeln!(out, "{ind}off += {total_sz}").unwrap();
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

    fn hoist_str_union_i2s(&mut self, literals: &[&str]) -> String {
        let key = literals.join("\0");
        if let Some(i2s) = self.str_union_i2s_hoists.get(&key) {
            return i2s.clone();
        }
        let id = self.fresh_id();
        let i2s = format!("_i2s_{id}");
        write!(self.prelude, "local {i2s} = table.freeze({{ ").unwrap();
        for lit in literals {
            write!(self.prelude, "{}, ", luau_string_literal(lit)).unwrap();
        }
        writeln!(self.prelude, "}})").unwrap();
        self.str_union_i2s_hoists.insert(key, i2s.clone());
        i2s
    }

    fn hoist_str_union(&mut self, literals: &[&str]) -> (String, String) {
        let key = literals.join("\0");
        if let Some(pair) = self.str_union_hoists.get(&key) {
            return pair.clone();
        }
        let i2s = self.hoist_str_union_i2s(literals);
        let id = self.fresh_id();
        let s2i = format!("_s2i_{id}");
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

        self.str_union_hoists
            .insert(key, (s2i.clone(), i2s.clone()));
        (s2i, i2s)
    }

    fn emit_nothrow_grow(need_expr: &str, ind: &str, out: &mut String) {
        writeln!(
            out,
            "{ind}if off + {need_expr} > cap then buf, cap = _grow(buf, off, {need_expr}, maxB); if cap == 0 then return false, buf, off, 0, \"packet exceeds maximum wire size\" end end"
        )
        .unwrap();
    }

    fn emit_nothrow_write(&mut self, ty: &TypeIR, val_expr: &str, ind: &str, out: &mut String) {
        self.used_any_codec = true;
        match ty {
            TypeIR::Boolean
            | TypeIR::Number
            | TypeIR::CompactNumber(_)
            | TypeIR::RobloxDataType(_)
            | TypeIR::Union(_) => {
                let sz = static_wire_size(ty).expect("nothrow primitive must have static size");
                Self::emit_nothrow_grow(&sz.to_string(), ind, out);
                self.emit_inline_write_at(
                    ty,
                    val_expr,
                    OffsetPos::new("off", 0),
                    EmitStyle::new(FailMode::ReturnNoThrowWrite, ind),
                    out,
                );
                writeln!(out, "{ind}off += {sz}").unwrap();
            }
            TypeIR::String => {
                let u = self.fresh_id();
                writeln!(
                    out,
                    "{ind}if _type({val_expr}) ~= \"string\" then return false, buf, off, cap, \"expected string\" end"
                )
                .unwrap();
                writeln!(out, "{ind}local _sl{u} = #{val_expr}").unwrap();
                writeln!(out, "{ind}if _sl{u} < 254 then").unwrap();
                Self::emit_nothrow_grow(&format!("(1 + _sl{u})"), &format!("{ind}\t"), out);
                writeln!(out, "{ind}\t_wU8(buf, off, _sl{u}); off += 1").unwrap();
                writeln!(out, "{ind}elseif _sl{u} < 65536 then").unwrap();
                Self::emit_nothrow_grow(&format!("(3 + _sl{u})"), &format!("{ind}\t"), out);
                writeln!(
                    out,
                    "{ind}\t_wU8(buf, off, 254); _wU16(buf, off + 1, _sl{u}); off += 3"
                )
                .unwrap();
                writeln!(out, "{ind}else").unwrap();
                Self::emit_nothrow_grow(&format!("(5 + _sl{u})"), &format!("{ind}\t"), out);
                writeln!(
                    out,
                    "{ind}\t_wU8(buf, off, 255); _wU32(buf, off + 1, _sl{u}); off += 5"
                )
                .unwrap();
                writeln!(out, "{ind}end").unwrap();
                writeln!(
                    out,
                    "{ind}if _sl{u} > 0 then _wStr(buf, off, {val_expr}, _sl{u}); off += _sl{u} end"
                )
                .unwrap();
            }
            TypeIR::Buffer => {
                let u = self.fresh_id();
                writeln!(
                    out,
                    "{ind}if _type({val_expr}) ~= \"buffer\" then return false, buf, off, cap, \"expected buffer\" end"
                )
                .unwrap();
                writeln!(out, "{ind}local _bl{u} = _bufLen({val_expr})").unwrap();
                writeln!(out, "{ind}if _bl{u} < 254 then").unwrap();
                Self::emit_nothrow_grow(&format!("(1 + _bl{u})"), &format!("{ind}\t"), out);
                writeln!(out, "{ind}\t_wU8(buf, off, _bl{u}); off += 1").unwrap();
                writeln!(out, "{ind}elseif _bl{u} < 65536 then").unwrap();
                Self::emit_nothrow_grow(&format!("(3 + _bl{u})"), &format!("{ind}\t"), out);
                writeln!(
                    out,
                    "{ind}\t_wU8(buf, off, 254); _wU16(buf, off + 1, _bl{u}); off += 3"
                )
                .unwrap();
                writeln!(out, "{ind}else").unwrap();
                Self::emit_nothrow_grow(&format!("(5 + _bl{u})"), &format!("{ind}\t"), out);
                writeln!(
                    out,
                    "{ind}\t_wU8(buf, off, 255); _wU32(buf, off + 1, _bl{u}); off += 5"
                )
                .unwrap();
                writeln!(out, "{ind}end").unwrap();
                writeln!(
                    out,
                    "{ind}if _bl{u} > 0 then _bufCopy(buf, off, {val_expr}, 0, _bl{u}); off += _bl{u} end"
                )
                .unwrap();
            }
            TypeIR::Optional(inner) => {
                if let TypeIR::Union(variants) = inner.as_ref()
                    && is_pure_string_literal_union(variants)
                    && variants.len() <= 255
                {
                    let lits: Vec<&str> = variants
                        .iter()
                        .filter_map(|v| match v {
                            TypeIR::LiteralString(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .collect();
                    Self::emit_nothrow_grow("1", ind, out);
                    writeln!(out, "{ind}if {val_expr} == nil then").unwrap();
                    writeln!(out, "{ind}\t_wU8(buf, off, 0); off += 1").unwrap();
                    writeln!(out, "{ind}else").unwrap();
                    let err = FailMode::ReturnNoThrowWrite.emit_fail("invalid union literal");
                    if lits.len() <= 4 {
                        write!(out, "{ind}\tlocal _ou: number; ").unwrap();
                        for (idx, lit) in lits.iter().enumerate() {
                            let kw = if idx == 0 { "if" } else { "elseif" };
                            write!(
                                out,
                                "{kw} {val_expr} == {} then _ou = {} ",
                                luau_string_literal(lit),
                                idx + 1
                            )
                            .unwrap();
                        }
                        writeln!(out, "else {err} end").unwrap();
                    } else {
                        let (s2i, _) = self.hoist_str_union(&lits);
                        writeln!(
                            out,
                            "{ind}\tlocal _ou = {s2i}[{val_expr}]; if _ou == nil then {err} end"
                        )
                        .unwrap();
                    }
                    writeln!(out, "{ind}\t_wU8(buf, off, _ou); off += 1").unwrap();
                    writeln!(out, "{ind}end").unwrap();
                    return;
                }
                Self::emit_nothrow_grow("1", ind, out);
                writeln!(out, "{ind}if {val_expr} == nil then").unwrap();
                writeln!(out, "{ind}\t_wU8(buf, off, 0); off += 1").unwrap();
                writeln!(out, "{ind}else").unwrap();
                writeln!(out, "{ind}\t_wU8(buf, off, 1); off += 1").unwrap();
                let inner_ind = format!("{ind}\t");
                self.emit_nothrow_write(inner, val_expr, &inner_ind, out);
                writeln!(out, "{ind}end").unwrap();
            }
            TypeIR::Array(elem) => {
                let u = self.fresh_id();
                writeln!(
                    out,
                    "{ind}if _type({val_expr}) ~= \"table\" then return false, buf, off, cap, \"expected array table\" end"
                )
                .unwrap();
                writeln!(out, "{ind}local _ac{u} = #{val_expr}").unwrap();
                writeln!(
                    out,
                    "{ind}local _as{u} = 0; for _ in {val_expr} do _as{u} += 1 end"
                )
                .unwrap();
                writeln!(
                    out,
                    "{ind}if _as{u} ~= _ac{u} then return false, buf, off, cap, \"expected contiguous array\" end"
                )
                .unwrap();
                writeln!(out, "{ind}if _ac{u} < 254 then").unwrap();
                Self::emit_nothrow_grow("1", &format!("{ind}\t"), out);
                writeln!(out, "{ind}\t_wU8(buf, off, _ac{u}); off += 1").unwrap();
                writeln!(out, "{ind}elseif _ac{u} < 65536 then").unwrap();
                Self::emit_nothrow_grow("3", &format!("{ind}\t"), out);
                writeln!(
                    out,
                    "{ind}\t_wU8(buf, off, 254); _wU16(buf, off + 1, _ac{u}); off += 3"
                )
                .unwrap();
                writeln!(out, "{ind}else").unwrap();
                Self::emit_nothrow_grow("5", &format!("{ind}\t"), out);
                writeln!(
                    out,
                    "{ind}\t_wU8(buf, off, 255); _wU32(buf, off + 1, _ac{u}); off += 5"
                )
                .unwrap();
                writeln!(out, "{ind}end").unwrap();
                let inner_ind = format!("{ind}\t");
                if let Some(elem_sz) = static_wire_size(elem)
                    && elem_sz > 0
                {
                    Self::emit_nothrow_grow(&format!("(_ac{u} * {elem_sz})"), ind, out);
                }
                writeln!(out, "{ind}for _ai{u} = 1, _ac{u} do").unwrap();
                writeln!(out, "{inner_ind}local _ae{u} = {val_expr}[_ai{u}]").unwrap();
                self.emit_nothrow_write(elem, &format!("_ae{u}"), &inner_ind, out);
                writeln!(out, "{ind}end").unwrap();
            }
            TypeIR::Map { key, value } => {
                let u = self.fresh_id();
                writeln!(
                    out,
                    "{ind}if _type({val_expr}) ~= \"table\" then return false, buf, off, cap, \"expected map table\" end"
                )
                .unwrap();
                Self::emit_nothrow_grow("1", ind, out);
                writeln!(
                    out,
                    "{ind}local _mcOff{u} = off; off += 1; local _mc{u} = 0"
                )
                .unwrap();
                let inner_ind = format!("{ind}\t");
                writeln!(out, "{ind}for _mk{u}, _mv{u} in {val_expr} do").unwrap();
                writeln!(out, "{inner_ind}_mc{u} += 1").unwrap();
                self.emit_nothrow_write(key, &format!("_mk{u}"), &inner_ind, out);
                self.emit_nothrow_write(value, &format!("_mv{u}"), &inner_ind, out);
                writeln!(out, "{ind}end").unwrap();
                writeln!(out, "{ind}if _mc{u} < 254 then").unwrap();
                writeln!(out, "{ind}\t_wU8(buf, _mcOff{u}, _mc{u})").unwrap();
                writeln!(out, "{ind}elseif _mc{u} < 65536 then").unwrap();
                writeln!(out, "{ind}\tlocal _mp{u} = off - _mcOff{u} - 1").unwrap();
                Self::emit_nothrow_grow("2", &format!("{ind}\t"), out);
                writeln!(
                    out,
                    "{ind}\tif _mp{u} > 0 then _bufCopy(buf, _mcOff{u} + 3, buf, _mcOff{u} + 1, _mp{u}) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "{ind}\t_wU8(buf, _mcOff{u}, 254); _wU16(buf, _mcOff{u} + 1, _mc{u}); off += 2"
                )
                .unwrap();
                writeln!(out, "{ind}else").unwrap();
                writeln!(out, "{ind}\tlocal _mp{u} = off - _mcOff{u} - 1").unwrap();
                Self::emit_nothrow_grow("4", &format!("{ind}\t"), out);
                writeln!(
                    out,
                    "{ind}\tif _mp{u} > 0 then _bufCopy(buf, _mcOff{u} + 5, buf, _mcOff{u} + 1, _mp{u}) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "{ind}\t_wU8(buf, _mcOff{u}, 255); _wU32(buf, _mcOff{u} + 1, _mc{u}); off += 4"
                )
                .unwrap();
                writeln!(out, "{ind}end").unwrap();
            }
            TypeIR::Record(fields) => {
                let u = self.fresh_id();
                writeln!(
                    out,
                    "{ind}if _type({val_expr}) ~= \"table\" then return false, buf, off, cap, \"expected record table\" end"
                )
                .unwrap();
                let plan = analyze_record_bits(fields);
                let has_any_optional = fields
                    .iter()
                    .any(|f| matches!(f.ty, TypeIR::Optional(_) | TypeIR::Nil));
                if has_any_optional {
                    writeln!(out, "{ind}local _exp{u} = 0").unwrap();
                }
                if plan.mask_bytes > 0 {
                    for byte_idx in 0..plan.mask_bytes {
                        writeln!(out, "{ind}local _bm{u}_{byte_idx} = 0").unwrap();
                    }
                    for slot in &plan.slots {
                        let fkey = luau_string_literal(&fields[slot.field_idx].name);
                        let sf = format!("_sf{u}_{}", slot.field_idx);
                        let bm = format!("_bm{u}_{}", slot.byte_idx);
                        writeln!(out, "{ind}local {sf} = {val_expr}[{fkey}]").unwrap();
                        match &slot.kind {
                            BitSlotKind::Bool => {
                                let bit_val = 1u32 << slot.bit_offset;
                                writeln!(
                                    out,
                                    "{ind}if _type({sf}) ~= \"boolean\" then return false, buf, off, cap, \"expected boolean\" end"
                                )
                                .unwrap();
                                if has_any_optional {
                                    writeln!(out, "{ind}_exp{u} += 1").unwrap();
                                }
                                writeln!(out, "{ind}if {sf} then {bm} += {bit_val} end").unwrap();
                            }
                            BitSlotKind::Optional => {
                                let bit_val = 1u32 << slot.bit_offset;
                                writeln!(
                                    out,
                                    "{ind}if {sf} ~= nil then _exp{u} += 1; {bm} += {bit_val} end"
                                )
                                .unwrap();
                            }
                            BitSlotKind::SmallStrUnion(lits) => {
                                self.emit_small_union_bit_pack(
                                    &sf,
                                    lits,
                                    &bm,
                                    slot.bit_offset,
                                    EmitStyle::new(FailMode::ReturnNoThrowWrite, ind),
                                    out,
                                );
                                if has_any_optional {
                                    writeln!(out, "{ind}_exp{u} += 1").unwrap();
                                }
                            }
                        }
                    }
                    Self::emit_nothrow_grow(&plan.mask_bytes.to_string(), ind, out);
                    for byte_idx in 0..plan.mask_bytes {
                        let off_s = fmt_offset("off", byte_idx);
                        writeln!(out, "{ind}_wU8(buf, {off_s}, _bm{u}_{byte_idx})").unwrap();
                    }
                    writeln!(out, "{ind}off += {}", plan.mask_bytes).unwrap();
                    for slot in &plan.slots {
                        if matches!(slot.kind, BitSlotKind::Optional)
                            && let TypeIR::Optional(inner) = &fields[slot.field_idx].ty
                        {
                            let sf = format!("_sf{u}_{}", slot.field_idx);
                            writeln!(out, "{ind}if {sf} ~= nil then").unwrap();
                            let inner_ind = format!("{ind}\t");
                            self.emit_nothrow_write(inner, &sf, &inner_ind, out);
                            writeln!(out, "{ind}end").unwrap();
                        }
                    }
                }
                for (i, f) in fields.iter().enumerate() {
                    if plan.has_slot(i) {
                        continue;
                    }
                    let fkey = luau_string_literal(&f.name);
                    let fv = format!("_fv{u}_{i}");
                    writeln!(out, "{ind}local {fv} = {val_expr}[{fkey}]").unwrap();
                    if has_any_optional {
                        writeln!(out, "{ind}if {fv} ~= nil then _exp{u} += 1 end").unwrap();
                    }
                    self.emit_nothrow_write(&f.ty, &fv, ind, out);
                }
                writeln!(
                    out,
                    "{ind}local _rs{u} = 0; for _ in {val_expr} do _rs{u} += 1 end"
                )
                .unwrap();
                if has_any_optional {
                    writeln!(
                        out,
                        "{ind}if _rs{u} ~= _exp{u} then return false, buf, off, cap, \"unexpected extra key in record\" end"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        out,
                        "{ind}if _rs{u} ~= {} then return false, buf, off, cap, \"unexpected extra key in record\" end",
                        fields.len()
                    )
                    .unwrap();
                }
            }
            _ => unreachable!("emit_nothrow_write called on ineligible type"),
        }
    }

    fn emit_nothrow_read_len(cnt_var: &str, u: usize, ind: &str, out: &mut String) {
        writeln!(
            out,
            "{ind}if off >= len then return false, \"truncated\", off end"
        )
        .unwrap();
        writeln!(out, "{ind}local _lb{u} = _rU8(buf, off)").unwrap();
        writeln!(out, "{ind}local {cnt_var}: number").unwrap();
        writeln!(out, "{ind}if _lb{u} < 254 then").unwrap();
        writeln!(out, "{ind}\t{cnt_var} = _lb{u}; off += 1").unwrap();
        writeln!(out, "{ind}elseif _lb{u} == 254 then").unwrap();
        writeln!(
            out,
            "{ind}\tif off + 3 > len then return false, \"truncated\", off end"
        )
        .unwrap();
        writeln!(out, "{ind}\t{cnt_var} = _rU16(buf, off + 1); off += 3").unwrap();
        writeln!(out, "{ind}else").unwrap();
        writeln!(
            out,
            "{ind}\tif off + 5 > len then return false, \"truncated\", off end"
        )
        .unwrap();
        writeln!(out, "{ind}\t{cnt_var} = _rU32(buf, off + 1); off += 5").unwrap();
        writeln!(out, "{ind}end").unwrap();
    }

    fn emit_nothrow_read(&mut self, ty: &TypeIR, dst_var: &str, ind: &str, out: &mut String) {
        self.used_any_codec = true;
        match ty {
            TypeIR::Boolean
            | TypeIR::Number
            | TypeIR::CompactNumber(_)
            | TypeIR::RobloxDataType(_)
            | TypeIR::Union(_) => {
                let sz = static_wire_size(ty).expect("nothrow primitive must have static size");
                writeln!(
                    out,
                    "{ind}if off + {sz} > len then return false, \"truncated\", off end"
                )
                .unwrap();
                self.emit_inline_read_at(
                    ty,
                    "buf",
                    dst_var,
                    OffsetPos::new("off", 0),
                    EmitStyle::new(FailMode::ReturnNoThrowRead, ind),
                    out,
                );
                writeln!(out, "{ind}off += {sz}").unwrap();
            }
            TypeIR::String => {
                let u = self.fresh_id();
                let sl = format!("_sl{u}");
                Self::emit_nothrow_read_len(&sl, u, ind, out);
                writeln!(
                    out,
                    "{ind}if off + {sl} > len then return false, \"truncated string\", off end"
                )
                .unwrap();
                writeln!(
                    out,
                    "{ind}local {dst_var} = if {sl} > 0 then _rStr(buf, off, {sl}) else \"\"; off += {sl}"
                )
                .unwrap();
            }
            TypeIR::Buffer => {
                let u = self.fresh_id();
                let bl = format!("_bl{u}");
                Self::emit_nothrow_read_len(&bl, u, ind, out);
                writeln!(
                    out,
                    "{ind}if off + {bl} > len then return false, \"truncated buffer\", off end"
                )
                .unwrap();
                writeln!(out, "{ind}local {dst_var} = _bufCreate({bl})").unwrap();
                writeln!(
                    out,
                    "{ind}if {bl} > 0 then _bufCopy({dst_var}, 0, buf, off, {bl}); off += {bl} end"
                )
                .unwrap();
            }
            TypeIR::Optional(inner) => {
                if let TypeIR::Union(variants) = inner.as_ref()
                    && is_pure_string_literal_union(variants)
                    && variants.len() <= 255
                {
                    let lits: Vec<&str> = variants
                        .iter()
                        .filter_map(|v| match v {
                            TypeIR::LiteralString(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .collect();
                    let i2s = self.hoist_str_union_i2s(&lits);
                    let u = self.fresh_id();
                    writeln!(
                        out,
                        "{ind}if off + 1 > len then return false, \"truncated\", off end"
                    )
                    .unwrap();
                    writeln!(out, "{ind}local _ot{u} = _rU8(buf, off); off += 1").unwrap();
                    writeln!(out, "{ind}local {dst_var}: any = nil").unwrap();
                    writeln!(out, "{ind}if _ot{u} ~= 0 then").unwrap();
                    writeln!(
                        out,
                        "{ind}\t{dst_var} = {i2s}[_ot{u}]; if {dst_var} == nil then return false, \"invalid union tag\", off end"
                    )
                    .unwrap();
                    writeln!(out, "{ind}end").unwrap();
                    return;
                }
                let u = self.fresh_id();
                writeln!(
                    out,
                    "{ind}if off + 1 > len then return false, \"truncated\", off end"
                )
                .unwrap();
                writeln!(out, "{ind}local _of{u} = _rU8(buf, off); off += 1").unwrap();
                writeln!(out, "{ind}local {dst_var}: any = nil").unwrap();
                writeln!(out, "{ind}if _of{u} == 1 then").unwrap();
                let inner_ind = format!("{ind}\t");
                let iv = format!("_ov{u}");
                self.emit_nothrow_read(inner, &iv, &inner_ind, out);
                writeln!(out, "{inner_ind}{dst_var} = {iv}").unwrap();
                writeln!(
                    out,
                    "{ind}elseif _of{u} ~= 0 then return false, \"invalid optional flag\", off end"
                )
                .unwrap();
            }
            TypeIR::Array(elem) => {
                let u = self.fresh_id();
                let cnt = format!("_ac{u}");
                let min_b = min_wire_bytes(elem);
                Self::emit_nothrow_read_len(&cnt, u, ind, out);
                writeln!(
                    out,
                    "{ind}if {cnt} * {min_b} > (len - off) then return false, \"array exceeds remaining bytes\", off end"
                )
                .unwrap();
                writeln!(out, "{ind}local {dst_var} = _tblCreate({cnt})").unwrap();
                let inner_ind = format!("{ind}\t");
                let ev = format!("_ae{u}");
                writeln!(out, "{ind}for _ai{u} = 1, {cnt} do").unwrap();
                self.emit_nothrow_read(elem, &ev, &inner_ind, out);
                writeln!(out, "{inner_ind}{dst_var}[_ai{u}] = {ev}").unwrap();
                writeln!(out, "{ind}end").unwrap();
            }
            TypeIR::Map { key, value } => {
                let u = self.fresh_id();
                let cnt = format!("_mc{u}");
                let min_b = min_wire_bytes(key) + min_wire_bytes(value);
                Self::emit_nothrow_read_len(&cnt, u, ind, out);
                writeln!(
                    out,
                    "{ind}if {cnt} * {min_b} > (len - off) then return false, \"map exceeds remaining bytes\", off end"
                )
                .unwrap();
                writeln!(out, "{ind}local {dst_var}: {{ [any]: any }} = {{}}").unwrap();
                let inner_ind = format!("{ind}\t");
                let mk = format!("_mk{u}");
                let mv = format!("_mv{u}");
                writeln!(out, "{ind}for _ = 1, {cnt} do").unwrap();
                self.emit_nothrow_read(key, &mk, &inner_ind, out);
                self.emit_nothrow_read(value, &mv, &inner_ind, out);
                writeln!(out, "{inner_ind}{dst_var}[{mk}] = {mv}").unwrap();
                writeln!(out, "{ind}end").unwrap();
            }
            TypeIR::Record(fields) => {
                let u = self.fresh_id();
                let plan = analyze_record_bits(fields);
                if plan.mask_bytes > 0 {
                    writeln!(
                        out,
                        "{ind}if off + {} > len then return false, \"truncated\", off end",
                        plan.mask_bytes
                    )
                    .unwrap();
                    for (byte_idx, &used) in plan.byte_used_bits.iter().enumerate() {
                        let off_s = fmt_offset("off", byte_idx);
                        writeln!(out, "{ind}local _bm{u}_{byte_idx} = _rU8(buf, {off_s})").unwrap();
                        if used < 8 {
                            let unused_mask = 255u32 ^ ((1u32 << used) - 1);
                            writeln!(
                                out,
                                "{ind}if _band(_bm{u}_{byte_idx}, {unused_mask}) ~= 0 then return false, \"invalid bitmask\", off end"
                            )
                            .unwrap();
                        }
                    }
                    writeln!(out, "{ind}off += {}", plan.mask_bytes).unwrap();
                    for slot in &plan.slots {
                        let bm = format!("_bm{u}_{}", slot.byte_idx);
                        let rf = format!("_rf{u}_{}", slot.field_idx);
                        match &slot.kind {
                            BitSlotKind::Bool => {
                                let bit_val = 1u32 << slot.bit_offset;
                                writeln!(out, "{ind}local {rf} = (_band({bm}, {bit_val}) ~= 0)")
                                    .unwrap();
                            }
                            BitSlotKind::SmallStrUnion(lits) => {
                                self.emit_small_union_bit_unpack(
                                    &rf,
                                    lits,
                                    &bm,
                                    slot,
                                    EmitStyle::new(FailMode::ReturnNoThrowRead, ind),
                                    out,
                                );
                            }
                            BitSlotKind::Optional => {
                                let bit_val = 1u32 << slot.bit_offset;
                                writeln!(out, "{ind}local {rf}: any = nil").unwrap();
                                writeln!(out, "{ind}if _band({bm}, {bit_val}) ~= 0 then").unwrap();
                                if let TypeIR::Optional(inner) = &fields[slot.field_idx].ty {
                                    let inner_ind = format!("{ind}\t");
                                    let ov = format!("_ov{u}_{}", slot.field_idx);
                                    self.emit_nothrow_read(inner, &ov, &inner_ind, out);
                                    writeln!(out, "{inner_ind}{rf} = {ov}").unwrap();
                                }
                                writeln!(out, "{ind}end").unwrap();
                            }
                        }
                    }
                }
                for (i, f) in fields.iter().enumerate() {
                    if plan.has_slot(i) {
                        continue;
                    }
                    let rf = format!("_rf{u}_{i}");
                    self.emit_nothrow_read(&f.ty, &rf, ind, out);
                }
                let entries: Vec<String> = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| format!("{} = _rf{u}_{i}", luau_table_field_key(&f.name)))
                    .collect();
                writeln!(out, "{ind}local {dst_var} = {{ {} }}", entries.join(", ")).unwrap();
            }
            _ => unreachable!("emit_nothrow_read called on ineligible type"),
        }
    }

    /// Ensures a deduplicated zero-`pcall` `(writeFn, readFn)` helper pair for normalized `ty`.
    fn ensure_nothrow_codec(&mut self, ty: &TypeIR) -> (String, String) {
        let norm = normalize_type(ty);
        let key = serde_json::to_string(&norm).expect("TypeIR serialization cannot fail");
        if let Some(pair) = self.nothrow_helpers.get(&key) {
            return pair.clone();
        }
        let id = self.fresh_id();
        let w_name = format!("_wnt_{id}");
        let r_name = format!("_rnt_{id}");
        self.nothrow_helpers
            .insert(key, (w_name.clone(), r_name.clone()));

        let mut w_body = String::new();
        self.emit_nothrow_write(&norm, "v", "\t", &mut w_body);
        writeln!(w_body, "\treturn true, buf, off, cap, nil").unwrap();

        let mut r_body = String::new();
        self.emit_nothrow_read(&norm, "res", "\t", &mut r_body);
        writeln!(r_body, "\treturn true, res, off").unwrap();

        writeln!(
            self.helpers,
            "local function {w_name}(buf: buffer, off: number, cap: number, v: any, maxB: number): (boolean, buffer, number, number, string?)"
        )
        .unwrap();
        self.helpers.push_str(&w_body);
        writeln!(self.helpers, "end\n").unwrap();

        writeln!(
            self.helpers,
            "local function {r_name}(buf: buffer, off: number, len: number): (boolean, any, number)"
        )
        .unwrap();
        self.helpers.push_str(&r_body);
        writeln!(self.helpers, "end\n").unwrap();

        (w_name, r_name)
    }

    /// Ensures a deduplicated `(writeDeltaFn, applyDeltaFn)` pair for binary replicated state.
    pub fn ensure_state_delta_codec(&mut self, ty: &TypeIR) -> (String, String) {
        let norm = normalize_type(ty);
        let key = serde_json::to_string(&norm).expect("TypeIR serialization cannot fail");
        if let Some(pair) = self.state_delta_helpers.get(&key) {
            return pair.clone();
        }
        self.used_any_codec = true;
        self.used_state_delta = true;

        let id = self.fresh_id();
        let dw_name = format!("_sdw_{id}");
        let da_name = format!("_sda_{id}");
        self.state_delta_helpers
            .insert(key, (dw_name.clone(), da_name.clone()));

        let mut dw_body = String::new();
        let mut da_body = String::new();
        self.emit_state_delta_write_body(&norm, &mut dw_body);
        self.emit_state_delta_apply_body(&norm, &mut da_body);

        writeln!(
            self.helpers,
            "local function {dw_name}(buf: buffer, off: number, refs: {{ any }}?, rc: number, prev: any, cur: any, maxB: number): (boolean, buffer, number, number)"
        )
        .unwrap();
        self.helpers.push_str(&dw_body);
        writeln!(self.helpers, "end\n").unwrap();

        writeln!(
            self.helpers,
            "local function {da_name}(buf: buffer, off: number, len: number, refs: {{ any }}?, ri: number, rc: number, budget: number, cur: any): (any, number, number, number)"
        )
        .unwrap();
        self.helpers.push_str(&da_body);
        writeln!(self.helpers, "end\n").unwrap();

        (dw_name, da_name)
    }

    fn emit_state_delta_write_body(&mut self, ty: &TypeIR, out: &mut String) {
        match ty {
            TypeIR::Record(fields) => {
                if fields.is_empty() {
                    writeln!(out, "\treturn false, buf, off, rc").unwrap();
                    return;
                }
                let mask_bytes = fields.len().div_ceil(8);
                writeln!(out, "\tif prev == cur then return false, buf, off, rc end").unwrap();
                writeln!(out, "\tlocal _hasPrev = (_type(prev) == \"table\")").unwrap();
                writeln!(out, "\tlocal maskOff = off").unwrap();
                writeln!(out, "\tbuf = _ensure(buf, off, {mask_bytes}, maxB)").unwrap();
                writeln!(out, "\toff += {mask_bytes}").unwrap();
                for b in 0..mask_bytes {
                    writeln!(out, "\tlocal _dm{b} = 0").unwrap();
                }
                for (i, f) in fields.iter().enumerate() {
                    let fkey = luau_string_literal(&f.name);
                    let byte_idx = i / 8;
                    let bit_val = 1u32 << (i % 8);
                    writeln!(out, "\tdo").unwrap();
                    writeln!(
                        out,
                        "\t\tlocal _pf = if _hasPrev then prev[{fkey}] else nil"
                    )
                    .unwrap();
                    writeln!(out, "\t\tlocal _cf = cur[{fkey}]").unwrap();
                    writeln!(out, "\t\tif _pf ~= _cf then").unwrap();
                    if is_recursive_delta_type(&f.ty) {
                        let (child_dw, _) = self.ensure_state_delta_codec(&f.ty);
                        writeln!(
                            out,
                            "\t\t\tlocal _ch; _ch, buf, off, rc = {child_dw}(buf, off, refs, rc, _pf, _cf, maxB)"
                        )
                        .unwrap();
                        writeln!(out, "\t\t\tif _ch then _dm{byte_idx} += {bit_val} end").unwrap();
                    } else if matches!(f.ty, TypeIR::Buffer) {
                        writeln!(out, "\t\t\tif not _bufEq(_pf, _cf) then").unwrap();
                        writeln!(out, "\t\t\t\t_dm{byte_idx} += {bit_val}").unwrap();
                        writeln!(
                            out,
                            "\t\t\t\tbuf, off = Codec.writeBuffer(buf, off, _cf, maxB)"
                        )
                        .unwrap();
                        writeln!(out, "\t\t\tend").unwrap();
                    } else if is_fast_inlineable(&f.ty) {
                        writeln!(out, "\t\t\t_dm{byte_idx} += {bit_val}").unwrap();
                        self.emit_inline_write(&f.ty, "_cf", false, FailMode::Error, "\t\t\t", out);
                    } else if may_need_deep_eq(&f.ty) {
                        let (fw, _) = self.ensure_type_codec(&f.ty);
                        writeln!(
                            out,
                            "\t\t\tif _pf == nil or _cf == nil or not _deepEq(_pf, _cf) then"
                        )
                        .unwrap();
                        writeln!(out, "\t\t\t\t_dm{byte_idx} += {bit_val}").unwrap();
                        writeln!(
                            out,
                            "\t\t\t\tbuf, off, rc = {fw}(buf, off, refs, rc, _cf, maxB)"
                        )
                        .unwrap();
                        writeln!(out, "\t\t\tend").unwrap();
                    } else {
                        let (fw, _) = self.ensure_type_codec(&f.ty);
                        writeln!(out, "\t\t\t_dm{byte_idx} += {bit_val}").unwrap();
                        writeln!(
                            out,
                            "\t\t\tbuf, off, rc = {fw}(buf, off, refs, rc, _cf, maxB)"
                        )
                        .unwrap();
                    }
                    writeln!(out, "\t\tend").unwrap();
                    writeln!(out, "\tend").unwrap();
                }
                let zero_cond: String = (0..mask_bytes)
                    .map(|b| format!("_dm{b} == 0"))
                    .collect::<Vec<_>>()
                    .join(" and ");
                writeln!(
                    out,
                    "\tif {zero_cond} then return false, buf, maskOff, rc end"
                )
                .unwrap();
                for b in 0..mask_bytes {
                    let pos = fmt_offset("maskOff", b);
                    writeln!(out, "\t_wU8(buf, {pos}, _dm{b})").unwrap();
                }
                writeln!(out, "\treturn true, buf, off, rc").unwrap();
            }
            TypeIR::Optional(inner)
                if matches!(inner.as_ref(), TypeIR::Record(f) if !f.is_empty())
                    || matches!(inner.as_ref(), TypeIR::Map { key, .. } if *key.as_ref() == TypeIR::String) =>
            {
                let (iw, _) = self.ensure_type_codec(inner);
                let (idw, _) = self.ensure_state_delta_codec(inner);
                writeln!(out, "\tif prev == cur then return false, buf, off, rc end").unwrap();
                writeln!(out, "\tif cur == nil then").unwrap();
                writeln!(out, "\t\tbuf = _ensure(buf, off, 1, maxB)").unwrap();
                writeln!(out, "\t\t_wU8(buf, off, 0)").unwrap();
                writeln!(out, "\t\treturn true, buf, off + 1, rc").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\tif prev == nil then").unwrap();
                writeln!(out, "\t\tbuf = _ensure(buf, off, 1, maxB)").unwrap();
                writeln!(out, "\t\t_wU8(buf, off, 1)").unwrap();
                writeln!(
                    out,
                    "\t\tbuf, off, rc = {iw}(buf, off + 1, refs, rc, cur, maxB)"
                )
                .unwrap();
                writeln!(out, "\t\treturn true, buf, off, rc").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\tlocal savedOff = off").unwrap();
                writeln!(out, "\tbuf = _ensure(buf, off, 1, maxB)").unwrap();
                writeln!(out, "\t_wU8(buf, off, 2)").unwrap();
                writeln!(
                    out,
                    "\tlocal ch; ch, buf, off, rc = {idw}(buf, off + 1, refs, rc, prev, cur, maxB)"
                )
                .unwrap();
                writeln!(out, "\tif not ch then return false, buf, savedOff, rc end").unwrap();
                writeln!(out, "\treturn true, buf, off, rc").unwrap();
            }
            TypeIR::Map { key, value } if *key.as_ref() == TypeIR::String => {
                let (mw, _) = self.ensure_type_codec(ty);
                let (vw, _) = self.ensure_type_codec(value);
                let rec_val = is_recursive_delta_type(value);
                let val_dw = if rec_val {
                    Some(self.ensure_state_delta_codec(value).0)
                } else {
                    None
                };
                writeln!(out, "\tif prev == cur then return false, buf, off, rc end").unwrap();
                writeln!(out, "\tif _type(prev) ~= \"table\" then").unwrap();
                writeln!(out, "\t\tbuf = _ensure(buf, off, 1, maxB)").unwrap();
                writeln!(out, "\t\t_wU8(buf, off, 0)").unwrap();
                writeln!(
                    out,
                    "\t\tbuf, off, rc = {mw}(buf, off + 1, refs, rc, cur, maxB)"
                )
                .unwrap();
                writeln!(out, "\t\treturn true, buf, off, rc").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\tlocal startOff = off").unwrap();
                writeln!(out, "\tbuf = _ensure(buf, off, 2, maxB)").unwrap();
                writeln!(out, "\t_wU8(buf, off, 1)").unwrap();
                writeln!(out, "\tlocal cntOff = off + 1; off += 2; local ops = 0").unwrap();
                writeln!(out, "\tfor mk, cv in cur do").unwrap();
                writeln!(out, "\t\tlocal pv = prev[mk]").unwrap();
                writeln!(out, "\t\tif pv == cv then continue end").unwrap();
                writeln!(out, "\t\tif pv == nil then").unwrap();
                writeln!(out, "\t\t\tops += 1").unwrap();
                writeln!(
                    out,
                    "\t\t\tbuf = _ensure(buf, off, 1, maxB); _wU8(buf, off, 1); off += 1"
                )
                .unwrap();
                writeln!(
                    out,
                    "\t\t\tbuf, off = Codec.writeString(buf, off, mk, maxB)"
                )
                .unwrap();
                writeln!(
                    out,
                    "\t\t\tbuf, off, rc = {vw}(buf, off, refs, rc, cv, maxB)"
                )
                .unwrap();
                if let Some(vdw) = val_dw {
                    writeln!(out, "\t\telse").unwrap();
                    writeln!(out, "\t\t\tlocal entryOff = off").unwrap();
                    writeln!(
                        out,
                        "\t\t\tbuf = _ensure(buf, off, 1, maxB); _wU8(buf, off, 2); off += 1"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\t\t\tbuf, off = Codec.writeString(buf, off, mk, maxB)"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\t\t\tlocal ch; ch, buf, off, rc = {vdw}(buf, off, refs, rc, pv, cv, maxB)"
                    )
                    .unwrap();
                    writeln!(out, "\t\t\tif ch then ops += 1 else off = entryOff end").unwrap();
                } else if may_need_deep_eq(value) {
                    writeln!(out, "\t\telseif not _deepEq(pv, cv) then").unwrap();
                    writeln!(out, "\t\t\tops += 1").unwrap();
                    writeln!(
                        out,
                        "\t\t\tbuf = _ensure(buf, off, 1, maxB); _wU8(buf, off, 1); off += 1"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\t\t\tbuf, off = Codec.writeString(buf, off, mk, maxB)"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\t\t\tbuf, off, rc = {vw}(buf, off, refs, rc, cv, maxB)"
                    )
                    .unwrap();
                } else {
                    writeln!(out, "\t\telse").unwrap();
                    writeln!(out, "\t\t\tops += 1").unwrap();
                    writeln!(
                        out,
                        "\t\t\tbuf = _ensure(buf, off, 1, maxB); _wU8(buf, off, 1); off += 1"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\t\t\tbuf, off = Codec.writeString(buf, off, mk, maxB)"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\t\t\tbuf, off, rc = {vw}(buf, off, refs, rc, cv, maxB)"
                    )
                    .unwrap();
                }
                writeln!(out, "\t\tend").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\tfor mk in prev do").unwrap();
                writeln!(out, "\t\tif cur[mk] == nil then").unwrap();
                writeln!(out, "\t\t\tops += 1").unwrap();
                writeln!(
                    out,
                    "\t\t\tbuf = _ensure(buf, off, 1, maxB); _wU8(buf, off, 0); off += 1"
                )
                .unwrap();
                writeln!(
                    out,
                    "\t\t\tbuf, off = Codec.writeString(buf, off, mk, maxB)"
                )
                .unwrap();
                writeln!(out, "\t\tend").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(
                    out,
                    "\tif ops == 0 then return false, buf, startOff, rc end"
                )
                .unwrap();
                writeln!(out, "\tif ops < 254 then").unwrap();
                writeln!(out, "\t\t_wU8(buf, cntOff, ops)").unwrap();
                writeln!(out, "\telseif ops < 65536 then").unwrap();
                writeln!(out, "\t\tlocal payLen = off - cntOff - 1").unwrap();
                writeln!(out, "\t\tbuf = _ensure(buf, off, 2, maxB)").unwrap();
                writeln!(
                    out,
                    "\t\tif payLen > 0 then _bufCopy(buf, cntOff + 3, buf, cntOff + 1, payLen) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "\t\t_wU8(buf, cntOff, 254); _wU16(buf, cntOff + 1, ops); off += 2"
                )
                .unwrap();
                writeln!(out, "\telse").unwrap();
                writeln!(out, "\t\tlocal payLen = off - cntOff - 1").unwrap();
                writeln!(out, "\t\tbuf = _ensure(buf, off, 4, maxB)").unwrap();
                writeln!(
                    out,
                    "\t\tif payLen > 0 then _bufCopy(buf, cntOff + 5, buf, cntOff + 1, payLen) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "\t\t_wU8(buf, cntOff, 255); _wU32(buf, cntOff + 1, ops); off += 4"
                )
                .unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\treturn true, buf, off, rc").unwrap();
            }
            _ => {
                let (vw, _) = self.ensure_type_codec(ty);
                writeln!(out, "\tif prev == cur then return false, buf, off, rc end").unwrap();
                if may_need_deep_eq(ty) {
                    writeln!(
                        out,
                        "\tif prev ~= nil and cur ~= nil and _deepEq(prev, cur) then return false, buf, off, rc end"
                    )
                    .unwrap();
                }
                writeln!(out, "\tbuf, off, rc = {vw}(buf, off, refs, rc, cur, maxB)").unwrap();
                writeln!(out, "\treturn true, buf, off, rc").unwrap();
            }
        }
    }

    fn emit_state_delta_apply_body(&mut self, ty: &TypeIR, out: &mut String) {
        match ty {
            TypeIR::Record(fields) => {
                if fields.is_empty() {
                    writeln!(out, "\treturn cur, off, ri, budget").unwrap();
                    return;
                }
                let mask_bytes = fields.len().div_ceil(8);
                writeln!(
                    out,
                    "\tif off + {mask_bytes} > len then error(\"truncated state delta\", 0) end"
                )
                .unwrap();
                for b in 0..mask_bytes {
                    let pos = fmt_offset("off", b);
                    writeln!(out, "\tlocal _dm{b} = _rU8(buf, {pos})").unwrap();
                }
                let rem = fields.len() % 8;
                if rem != 0 {
                    let last = mask_bytes - 1;
                    let unused_mask = 255u32 ^ ((1u32 << rem) - 1);
                    writeln!(
                        out,
                        "\tif _band(_dm{last}, {unused_mask}) ~= 0 then error(\"invalid state delta bitmask\", 0) end"
                    )
                    .unwrap();
                }
                writeln!(out, "\toff += {mask_bytes}").unwrap();
                writeln!(
                    out,
                    "\tlocal res: {{ [any]: any }} = if _type(cur) == \"table\" then table.clone(cur) else {{}}"
                )
                .unwrap();
                for (i, f) in fields.iter().enumerate() {
                    let fkey = luau_string_literal(&f.name);
                    let byte_idx = i / 8;
                    let bit_val = 1u32 << (i % 8);
                    writeln!(out, "\tif _band(_dm{byte_idx}, {bit_val}) ~= 0 then").unwrap();
                    if is_recursive_delta_type(&f.ty) {
                        let (_, child_da) = self.ensure_state_delta_codec(&f.ty);
                        writeln!(
                            out,
                            "\t\tres[{fkey}], off, ri, budget = {child_da}(buf, off, len, refs, ri, rc, budget, res[{fkey}])"
                        )
                        .unwrap();
                    } else if is_fast_inlineable(&f.ty) {
                        let sz = static_wire_size(&f.ty).unwrap();
                        writeln!(
                            out,
                            "\t\tif off + {sz} > len then error(\"truncated state delta\", 0) end"
                        )
                        .unwrap();
                        self.emit_inline_read(&f.ty, "buf", "_fv", FailMode::Error, "\t\t", out);
                        writeln!(out, "\t\tres[{fkey}] = _fv").unwrap();
                    } else {
                        let (_, fr) = self.ensure_type_codec(&f.ty);
                        writeln!(
                            out,
                            "\t\tlocal _fv; _fv, off, ri, budget = {fr}(buf, off, len, refs, ri, rc, budget)"
                        )
                        .unwrap();
                        if may_contain_table(&f.ty) {
                            writeln!(out, "\t\tres[{fkey}] = _deepFreeze(_fv)").unwrap();
                        } else {
                            writeln!(out, "\t\tres[{fkey}] = _fv").unwrap();
                        }
                    }
                    writeln!(out, "\tend").unwrap();
                }
                writeln!(out, "\ttable.freeze(res)").unwrap();
                writeln!(out, "\treturn res, off, ri, budget").unwrap();
            }
            TypeIR::Optional(inner)
                if matches!(inner.as_ref(), TypeIR::Record(f) if !f.is_empty())
                    || matches!(inner.as_ref(), TypeIR::Map { key, .. } if *key.as_ref() == TypeIR::String) =>
            {
                let (_, ir) = self.ensure_type_codec(inner);
                let (_, ida) = self.ensure_state_delta_codec(inner);
                writeln!(
                    out,
                    "\tif off >= len then error(\"truncated optional state delta\", 0) end"
                )
                .unwrap();
                writeln!(out, "\tlocal tag = _rU8(buf, off); off += 1").unwrap();
                writeln!(out, "\tif tag == 0 then return nil, off, ri, budget end").unwrap();
                writeln!(out, "\tif tag == 1 then").unwrap();
                writeln!(
                    out,
                    "\t\tlocal nv; nv, off, ri, budget = {ir}(buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                writeln!(out, "\t\treturn _deepFreeze(nv), off, ri, budget").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\tif tag == 2 then").unwrap();
                writeln!(
                    out,
                    "\t\treturn {ida}(buf, off, len, refs, ri, rc, budget, cur)"
                )
                .unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\terror(\"invalid optional state delta tag\", 0)").unwrap();
            }
            TypeIR::Map { key, value } if *key.as_ref() == TypeIR::String => {
                let (_, mr) = self.ensure_type_codec(ty);
                let (_, vr) = self.ensure_type_codec(value);
                let rec_val = is_recursive_delta_type(value);
                let val_da = if rec_val {
                    Some(self.ensure_state_delta_codec(value).1)
                } else {
                    None
                };
                writeln!(
                    out,
                    "\tif off >= len then error(\"truncated map state delta\", 0) end"
                )
                .unwrap();
                writeln!(out, "\tlocal mode = _rU8(buf, off); off += 1").unwrap();
                writeln!(out, "\tif mode == 0 then").unwrap();
                writeln!(
                    out,
                    "\t\tlocal nv; nv, off, ri, budget = {mr}(buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                writeln!(out, "\t\treturn _deepFreeze(nv), off, ri, budget").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(
                    out,
                    "\tif mode ~= 1 then error(\"invalid map state delta mode\", 0) end"
                )
                .unwrap();
                writeln!(out, "\tlocal ops; ops, off = Codec.readLen(buf, off)").unwrap();
                writeln!(
                    out,
                    "\tif ops * 2 > (len - off) then error(\"map delta exceeds remaining bytes\", 0) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "\tlocal res: {{ [any]: any }} = if _type(cur) == \"table\" then table.clone(cur) else {{}}"
                )
                .unwrap();
                writeln!(out, "\tfor _ = 1, ops do").unwrap();
                writeln!(
                    out,
                    "\t\tif off >= len then error(\"truncated map delta op\", 0) end"
                )
                .unwrap();
                writeln!(out, "\t\tlocal op = _rU8(buf, off); off += 1").unwrap();
                writeln!(out, "\t\tlocal mk; mk, off = Codec.readString(buf, off)").unwrap();
                writeln!(out, "\t\tif op == 0 then").unwrap();
                writeln!(out, "\t\t\tres[mk] = nil").unwrap();
                writeln!(out, "\t\telseif op == 1 then").unwrap();
                writeln!(
                    out,
                    "\t\t\tlocal mv; mv, off, ri, budget = {vr}(buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                if may_contain_table(value) {
                    writeln!(out, "\t\t\tres[mk] = _deepFreeze(mv)").unwrap();
                } else {
                    writeln!(out, "\t\t\tres[mk] = mv").unwrap();
                }
                if let Some(vda) = val_da {
                    writeln!(out, "\t\telseif op == 2 then").unwrap();
                    writeln!(
                        out,
                        "\t\t\tres[mk], off, ri, budget = {vda}(buf, off, len, refs, ri, rc, budget, res[mk])"
                    )
                    .unwrap();
                }
                writeln!(out, "\t\telse").unwrap();
                writeln!(out, "\t\t\terror(\"invalid map state delta op\", 0)").unwrap();
                writeln!(out, "\t\tend").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\ttable.freeze(res)").unwrap();
                writeln!(out, "\treturn res, off, ri, budget").unwrap();
            }
            _ => {
                let (_, vr) = self.ensure_type_codec(ty);
                writeln!(
                    out,
                    "\tlocal nv; nv, off, ri, budget = {vr}(buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                if may_contain_table(ty) {
                    writeln!(out, "\treturn _deepFreeze(nv), off, ri, budget").unwrap();
                } else {
                    writeln!(out, "\treturn nv, off, ri, budget").unwrap();
                }
            }
        }
    }

    /// Emits binary snapshot & delta codec fields for one `StateSchema` entry.
    pub fn render_state_codecs(
        &mut self,
        st_buf: &mut String,
        state_id: usize,
        state_key: &str,
        ty: &TypeIR,
    ) {
        let norm = normalize_type(ty);
        let state_has_refs = has_refs(&norm);
        let (w_fn, r_fn) = self.ensure_type_codec(&norm);
        let (dw_fn, da_fn) = self.ensure_state_delta_codec(&norm);
        writeln!(st_buf, "\t\t\t\tid = {state_id},").unwrap();
        writeln!(st_buf, "\t\t\t\tkey = {},", luau_string_literal(state_key)).unwrap();
        writeln!(st_buf, "\t\t\t\thasRefs = {state_has_refs},").unwrap();
        writeln!(st_buf, "\t\t\t\twriteValue = {w_fn},").unwrap();
        writeln!(st_buf, "\t\t\t\treadValue = {r_fn},").unwrap();
        writeln!(st_buf, "\t\t\t\twriteDelta = {dw_fn},").unwrap();
        writeln!(st_buf, "\t\t\t\tapplyDelta = {da_fn},").unwrap();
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
                        "\tif _type(v) ~= \"table\" then error(\"expected record table\", 0) end"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "\tfor _ in v do error(\"unexpected extra key in record\", 0) end"
                    )
                    .unwrap();
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                    return;
                }
                if is_fast_inlineable_record(fields) {
                    self.emit_fast_record_write_inline(
                        fields,
                        "v",
                        false,
                        FailMode::Error,
                        "\t",
                        out,
                    );
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                    return;
                }
                writeln!(
                    out,
                    "\tif _type(v) ~= \"table\" then error(\"expected record table\", 0) end"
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
                    for slot in &plan.slots {
                        let fkey = luau_string_literal(&fields[slot.field_idx].name);
                        let sf = format!("_sf{}", slot.field_idx);
                        let bm = format!("_bm{}", slot.byte_idx);
                        writeln!(out, "\tlocal {sf} = v[{fkey}]").unwrap();
                        match &slot.kind {
                            BitSlotKind::Bool => {
                                let bit_val = 1u32 << slot.bit_offset;
                                writeln!(
                                    out,
                                    "\tif _type({sf}) ~= \"boolean\" then error(\"expected boolean\", 0) end"
                                )
                                .unwrap();
                                if has_any_optional {
                                    writeln!(out, "\texpected += 1").unwrap();
                                }
                                writeln!(out, "\tif {sf} then {bm} += {bit_val} end").unwrap();
                            }
                            BitSlotKind::Optional => {
                                let bit_val = 1u32 << slot.bit_offset;
                                writeln!(
                                    out,
                                    "\tif {sf} ~= nil then expected += 1; {bm} += {bit_val} end"
                                )
                                .unwrap();
                            }
                            BitSlotKind::SmallStrUnion(lits) => {
                                self.emit_small_union_bit_pack(
                                    &sf,
                                    lits,
                                    &bm,
                                    slot.bit_offset,
                                    EmitStyle::new(FailMode::Error, "\t"),
                                    out,
                                );
                                if has_any_optional {
                                    writeln!(out, "\texpected += 1").unwrap();
                                }
                            }
                        }
                    }
                    writeln!(out, "\tbuf = _ensure(buf, off, {}, maxB)", plan.mask_bytes).unwrap();
                    for byte_idx in 0..plan.mask_bytes {
                        let off_s = fmt_offset("off", byte_idx);
                        writeln!(out, "\t_wU8(buf, {off_s}, _bm{byte_idx})").unwrap();
                    }
                    writeln!(out, "\toff += {}", plan.mask_bytes).unwrap();
                    // Write present optional fields (in field order)
                    for slot in &plan.slots {
                        if matches!(slot.kind, BitSlotKind::Optional)
                            && let TypeIR::Optional(inner) = &fields[slot.field_idx].ty
                        {
                            let field_idx = slot.field_idx;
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
                    if plan.has_slot(i) {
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
                writeln!(out, "\tfor _ in v do seen += 1 end").unwrap();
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
                if matches!(elem.as_ref(), TypeIR::RobloxDataType(dt) if dt == "CFrame") {
                    self.used_cframe_array = true;
                    writeln!(out, "\tbuf, off = _writeCFArr(buf, off, v, maxB)").unwrap();
                    writeln!(out, "\treturn buf, off, rc").unwrap();
                    return;
                }
                writeln!(
                    out,
                    "\tif _type(v) ~= \"table\" then error(\"expected array table\", 0) end"
                )
                .unwrap();
                writeln!(out, "\tlocal count = #v").unwrap();
                writeln!(out, "\tlocal seen = 0").unwrap();
                writeln!(out, "\tfor _ in v do seen += 1 end").unwrap();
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
                    self.emit_fast_record_write_inline(
                        fields,
                        "_el",
                        true,
                        FailMode::Error,
                        "\t\t",
                        out,
                    );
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
                    "\tif _type(v) ~= \"table\" then error(\"expected map table\", 0) end"
                )
                .unwrap();
                writeln!(out, "\tbuf = _ensure(buf, off, 1, maxB)").unwrap();
                writeln!(out, "\tlocal cntOff = off; off += 1; local count = 0").unwrap();
                writeln!(out, "\tfor mk, mv in v do").unwrap();
                writeln!(out, "\t\tcount += 1").unwrap();
                writeln!(out, "\t\tbuf, off, rc = {kw}(buf, off, refs, rc, mk, maxB)").unwrap();
                writeln!(out, "\t\tbuf, off, rc = {vw}(buf, off, refs, rc, mv, maxB)").unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\tif count < 254 then").unwrap();
                writeln!(out, "\t\t_wU8(buf, cntOff, count)").unwrap();
                writeln!(out, "\telseif count < 65536 then").unwrap();
                writeln!(out, "\t\tlocal payLen = off - cntOff - 1").unwrap();
                writeln!(out, "\t\tbuf = _ensure(buf, off, 2, maxB)").unwrap();
                writeln!(
                    out,
                    "\t\tif payLen > 0 then _bufCopy(buf, cntOff + 3, buf, cntOff + 1, payLen) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "\t\t_wU8(buf, cntOff, 254); _wU16(buf, cntOff + 1, count); off += 2"
                )
                .unwrap();
                writeln!(out, "\telse").unwrap();
                writeln!(out, "\t\tlocal payLen = off - cntOff - 1").unwrap();
                writeln!(out, "\t\tbuf = _ensure(buf, off, 4, maxB)").unwrap();
                writeln!(
                    out,
                    "\t\tif payLen > 0 then _bufCopy(buf, cntOff + 5, buf, cntOff + 1, payLen) end"
                )
                .unwrap();
                writeln!(
                    out,
                    "\t\t_wU8(buf, cntOff, 255); _wU32(buf, cntOff + 1, count); off += 4"
                )
                .unwrap();
                writeln!(out, "\tend").unwrap();
                writeln!(out, "\treturn buf, off, rc").unwrap();
            }
            TypeIR::Union(variants) => {
                let use_u16 = variants.len() > 255;
                if is_pure_string_literal_union(variants) {
                    self.emit_inline_write(ty, "v", false, FailMode::Error, "\t", out);
                    writeln!(out, "\treturn buf, off, rc").unwrap();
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
                    self.emit_fast_record_read_inline(
                        fields,
                        "buf",
                        "local res",
                        FailMode::Error,
                        "\t",
                        out,
                    );
                    writeln!(out, "\treturn res, off, ri, budget").unwrap();
                    return;
                }
                let plan = analyze_record_bits(fields);
                if plan.mask_bytes > 0 {
                    for (byte_idx, &used) in plan.byte_used_bits.iter().enumerate() {
                        let off_s = fmt_offset("off", byte_idx);
                        writeln!(out, "\tlocal _bm{byte_idx} = _rU8(buf, {off_s})").unwrap();
                        if used < 8 {
                            let unused_mask = 255u32 ^ ((1u32 << used) - 1);
                            writeln!(
                                out,
                                "\tif _band(_bm{byte_idx}, {unused_mask}) ~= 0 then error(\"invalid bitmask\", 0) end"
                            )
                            .unwrap();
                        }
                    }
                    writeln!(out, "\toff += {}", plan.mask_bytes).unwrap();
                    for slot in &plan.slots {
                        let field_idx = slot.field_idx;
                        let bm = format!("_bm{}", slot.byte_idx);
                        match &slot.kind {
                            BitSlotKind::Bool => {
                                let bit_val = 1u32 << slot.bit_offset;
                                writeln!(
                                    out,
                                    "\tlocal _rf{field_idx} = (_band({bm}, {bit_val}) ~= 0)"
                                )
                                .unwrap();
                            }
                            BitSlotKind::SmallStrUnion(lits) => {
                                self.emit_small_union_bit_unpack(
                                    &format!("_rf{field_idx}"),
                                    lits,
                                    &bm,
                                    slot,
                                    EmitStyle::new(FailMode::Error, "\t"),
                                    out,
                                );
                            }
                            BitSlotKind::Optional => {
                                let bit_val = 1u32 << slot.bit_offset;
                                writeln!(out, "\tlocal _rf{field_idx}: any = nil").unwrap();
                                writeln!(out, "\tif _band({bm}, {bit_val}) ~= 0 then").unwrap();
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
                }
                for (i, f) in fields.iter().enumerate() {
                    if plan.has_slot(i) {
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
                if matches!(elem.as_ref(), TypeIR::RobloxDataType(dt) if dt == "CFrame") {
                    self.used_cframe_array = true;
                    writeln!(out, "\tlocal arr; arr, off = _readCFArr(buf, off, len)").unwrap();
                    writeln!(out, "\treturn arr, off, ri, budget").unwrap();
                    return;
                }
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
                writeln!(out, "\tlocal arr = _tblCreate(count)").unwrap();
                if let TypeIR::Record(fields) = elem.as_ref()
                    && is_fast_inlineable_record(fields)
                {
                    writeln!(out, "\tfor i = 1, count do").unwrap();
                    self.emit_fast_record_read_inline(
                        fields,
                        "buf",
                        "arr[i]",
                        FailMode::Error,
                        "\t\t",
                        out,
                    );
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
        let valid_static_params_size = static_params_size.filter(|&s| s <= max_bytes);
        if let Some(fixed_n) = valid_static_params_size {
            writeln!(ep_buf, "\t\t\t\tstaticSize = {fixed_n},").unwrap();
        }

        let n = norm_params.len();
        if n == 0 {
            writeln!(ep_buf, "\t\t\t\tencodeArgs = function(...: any)").unwrap();
            writeln!(
                ep_buf,
                "\t\t\t\t\tlocal _an = _select(\"#\", ...); if _an > 0 then for i = 1, _an do if _select(i, ...) ~= nil then return false, \"expected 0 arguments\", nil, 0 end end end"
            )
            .unwrap();
            writeln!(ep_buf, "\t\t\t\t\treturn true, nil, nil, 0").unwrap();
            writeln!(ep_buf, "\t\t\t\tend,").unwrap();

            if is_request {
                writeln!(
                    ep_buf,
                    "\t\t\t\tencodeRequest = function(reqId: number, ...: any)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _an = _select(\"#\", ...); if _an > 0 then for i = 1, _an do if _select(i, ...) ~= nil then return false, \"expected 0 arguments\", nil, 0 end end end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal buf: buffer").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tif reqId < 254 then").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tbuf = _bufCreate(1); _wU8(buf, 0, reqId)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\telseif reqId < 65536 then").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tbuf = _bufCreate(3); _wU8(buf, 0, 254); _wU16(buf, 1, reqId)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\telse").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tbuf = _bufCreate(5); _wU8(buf, 0, 255); _wU32(buf, 1, reqId)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, buf, nil, 0").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                writeln!(
                    ep_buf,
                    "\t\t\t\tdecodeArgs = function(rawBuf: any, startOff: number, ...: any)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif _select(\"#\", ...) > 0 then return false, \"extra trailing argument\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif _type(rawBuf) ~= \"buffer\" or _bufLen(rawBuf) ~= startOff then return false, \"invalid payload length\" end"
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
                    "\t\t\t\t\tif _select(\"#\", ...) > 0 then return false, \"extra trailing argument\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif rawBuf == nil or (_type(rawBuf) == \"buffer\" and _bufLen(rawBuf) == 0) then return true, nil end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn false, \"expected empty payload\"").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            }
        } else {
            let static_params_size = valid_static_params_size;
            let all_fast_inlineable = !params_have_refs
                && static_params_size.is_some()
                && norm_params.iter().all(is_fast_inlineable);
            let is_single_cframe_array = n == 1
                && matches!(
                    &norm_params[0],
                    TypeIR::Array(elem) if matches!(elem.as_ref(), TypeIR::RobloxDataType(dt) if dt == "CFrame")
                );
            let single_fast_array: Option<(&TypeIR, usize, bool)> = if n == 1 && !params_have_refs {
                if let TypeIR::Array(elem) = &norm_params[0] {
                    if let TypeIR::Record(fields) = elem.as_ref()
                        && is_fast_inlineable_record(fields)
                        && let Some(sz) = static_wire_size(elem)
                    {
                        Some((elem.as_ref(), sz, true))
                    } else if is_fast_inlineable(elem)
                        && let Some(sz) = static_wire_size(elem)
                    {
                        Some((elem.as_ref(), sz, false))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let arg_names: Vec<String> = (1..=n).map(|i| format!("a{i}")).collect();
            let arg_list = arg_names.join(", ");
            let typed_arg_list = arg_names
                .iter()
                .map(|a| format!("{a}: any"))
                .collect::<Vec<_>>()
                .join(", ");

            if all_fast_inlineable {
                // Ultra-fast direct fixed-size encodeArgs & decodeArgs (zero pcall, zero closures, constant offsets!)
                let fixed_n = static_params_size.unwrap();

                let emit_fixed_body = |this: &mut Self,
                                       base_off: &str,
                                       ind: &str,
                                       buf_out: &mut String| {
                    let mut delta = 0usize;
                    if pack_bools {
                        for byte_idx in 0..bool_mask_bytes {
                            writeln!(buf_out, "{ind}local _bm{byte_idx} = 0").unwrap();
                        }
                        for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                            let a_var = &arg_names[p_idx];
                            let byte_idx = slot_idx / 8;
                            let bit_val = 1u32 << (slot_idx % 8);
                            writeln!(
                                    buf_out,
                                    "{ind}if _type({a_var}) ~= \"boolean\" then return false, \"expected boolean\", nil, 0 end"
                                )
                                .unwrap();
                            writeln!(
                                buf_out,
                                "{ind}if {a_var} then _bm{byte_idx} += {bit_val} end"
                            )
                            .unwrap();
                        }
                        for byte_idx in 0..bool_mask_bytes {
                            let off_s = fmt_offset(base_off, delta);
                            writeln!(buf_out, "{ind}_wU8(buf, {off_s}, _bm{byte_idx})").unwrap();
                            delta += 1;
                        }
                    }
                    for (i, t) in norm_params.iter().enumerate() {
                        if pack_bools && bool_indices.contains(&i) {
                            continue;
                        }
                        this.emit_inline_write_at(
                            t,
                            &arg_names[i],
                            OffsetPos::new(base_off, delta),
                            EmitStyle::new(FailMode::ReturnEncodeFalse, ind),
                            buf_out,
                        );
                        delta += static_wire_size(t).unwrap();
                    }
                };

                writeln!(
                    ep_buf,
                    "\t\t\t\tencodeArgs = function({typed_arg_list}, ...: any)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _ex = _select(\"#\", ...); if _ex > 0 then for i = 1, _ex do if _select(i, ...) ~= nil then return false, \"too many arguments\", nil, 0 end end end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal buf = _bufCreate({fixed_n})").unwrap();
                emit_fixed_body(self, "0", "\t\t\t\t\t", ep_buf);
                writeln!(ep_buf, "\t\t\t\t\treturn true, buf, nil, 0").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                if is_request {
                    writeln!(
                        ep_buf,
                        "\t\t\t\tencodeRequest = function(reqId: number, {typed_arg_list}, ...: any)"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal _ex = _select(\"#\", ...); if _ex > 0 then for i = 1, _ex do if _select(i, ...) ~= nil then return false, \"too many arguments\", nil, 0 end end end"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal idLen = if reqId < 254 then 1 elseif reqId < 65536 then 3 else 5"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif idLen + {fixed_n} > {max_bytes} then return false, \"request exceeds maximum wire size\", nil, 0 end"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal buf = _bufCreate(idLen + {fixed_n})"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tif idLen == 1 then").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\t\t_wU8(buf, 0, reqId)").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\telseif idLen == 3 then").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\t\t_wU8(buf, 0, 254); _wU16(buf, 1, reqId)"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\telse").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\t\t_wU8(buf, 0, 255); _wU32(buf, 1, reqId)"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                    emit_fixed_body(self, "idLen", "\t\t\t\t\t", ep_buf);
                    writeln!(ep_buf, "\t\t\t\t\treturn true, buf, nil, 0").unwrap();
                    writeln!(ep_buf, "\t\t\t\tend,").unwrap();
                }

                // Direct fixed-size decodeArgs (zero pcall, zero closures, constant offsets!)
                let read_base = if is_request { "startOff" } else { "0" };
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
                }
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif _type(rawBuf) ~= \"buffer\" then return false, \"expected buffer payload\" end"
                )
                .unwrap();
                if is_request {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif (_bufLen(rawBuf) - startOff) ~= {fixed_n} then return false, \"invalid payload length\" end"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif _bufLen(rawBuf) ~= {fixed_n} then return false, \"invalid payload length\" end"
                    )
                    .unwrap();
                }
                writeln!(ep_buf, "\t\t\t\t\tlocal rc = _select(\"#\", ...)").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif rc > 0 then for i = 1, rc do if _select(i, ...) ~= nil then return false, \"unexpected trailing argument\" end end end"
                )
                .unwrap();
                let mut r_delta = 0usize;
                if pack_bools {
                    for byte_idx in 0..bool_mask_bytes {
                        let off_s = fmt_offset(read_base, r_delta);
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tlocal _bm{byte_idx} = _rU8(rawBuf, {off_s})"
                        )
                        .unwrap();
                        r_delta += 1;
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
                    self.emit_inline_read_at(
                        t,
                        "rawBuf",
                        &format!("r{}", i + 1),
                        OffsetPos::new(read_base, r_delta),
                        EmitStyle::new(FailMode::ReturnDecodeFalse, "\t\t\t\t\t"),
                        ep_buf,
                    );
                    r_delta += static_wire_size(t).unwrap();
                }
                let ret_vars: Vec<String> = (1..=n).map(|i| format!("r{i}")).collect();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn true, nil, {}",
                    ret_vars.join(", ")
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            } else if is_single_cframe_array {
                // Ultra-fast dedicated Array<CFrame> packet codec (zero pcall, zero scratch copy, uniform mode!)
                self.used_cframe_array = true;
                writeln!(ep_buf, "\t\t\t\tencodeArgs = function(a1: any, ...: any)").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _ex = _select(\"#\", ...); if _ex > 0 then for i = 1, _ex do if _select(i, ...) ~= nil then return false, \"too many arguments\", nil, 0 end end end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn _encCFArrPkt(a1, {max_bytes})").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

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
                }
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal rc = _select(\"#\", ...); if rc > 0 then for i = 1, rc do if _select(i, ...) ~= nil then return false, \"unexpected trailing argument\" end end end"
                )
                .unwrap();
                let start_expr = if is_request { "startOff" } else { "0" };
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn _decCFArrPkt(rawBuf, {start_expr}, {max_bytes})"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            } else if let Some((elem_ty, elem_sz, is_rec)) = single_fast_array {
                // Ultra-fast dedicated Array<FastElem | FastRecord> codec (exact pre-alloc, zero pcall, constant offsets!)
                writeln!(ep_buf, "\t\t\t\tencodeArgs = function(a1: any, ...: any)").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _ex = _select(\"#\", ...); if _ex > 0 then for i = 1, _ex do if _select(i, ...) ~= nil then return false, \"too many arguments\", nil, 0 end end end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif _type(a1) ~= \"table\" then return false, \"expected array table\", nil, 0 end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal count = #a1").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _aseen = 0; for _ in a1 do _aseen += 1 end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif _aseen ~= count then return false, \"expected contiguous array\", nil, 0 end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _hdrLen = if count < 254 then 1 elseif count < 65536 then 3 else 5"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _total = _hdrLen + count * {elem_sz}"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif _total > {max_bytes} then return false, \"packet exceeds maximum wire size\", nil, 0 end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal buf = _bufCreate(_total)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tif count < 254 then").unwrap();
                writeln!(ep_buf, "\t\t\t\t\t\t_wU8(buf, 0, count)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\telseif count < 65536 then").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\t_wU8(buf, 0, 254); _wU16(buf, 1, count)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\telse").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\t_wU8(buf, 0, 255); _wU32(buf, 1, count)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal off = _hdrLen").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tfor i = 1, count do").unwrap();
                writeln!(ep_buf, "\t\t\t\t\t\tlocal _el = a1[i]").unwrap();
                if is_rec {
                    if let TypeIR::Record(fields) = elem_ty {
                        self.emit_fast_record_write_inline(
                            fields,
                            "_el",
                            true,
                            FailMode::ReturnEncodeFalse,
                            "\t\t\t\t\t\t",
                            ep_buf,
                        );
                    }
                } else {
                    self.emit_inline_write(
                        elem_ty,
                        "_el",
                        true,
                        FailMode::ReturnEncodeFalse,
                        "\t\t\t\t\t\t",
                        ep_buf,
                    );
                }
                writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, buf, nil, 0").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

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
                    "\t\t\t\t\tif _type(rawBuf) ~= \"buffer\" then return false, \"expected buffer payload\" end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal len = _bufLen(rawBuf)").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif len > {max_bytes} or startOff >= len then return false, \"invalid payload length\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal rc = _select(\"#\", ...); if rc > 0 then for i = 1, rc do if _select(i, ...) ~= nil then return false, \"unexpected trailing argument\" end end end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal _b0 = _rU8(rawBuf, startOff)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal count: number").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal off: number").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tif _b0 < 254 then").unwrap();
                writeln!(ep_buf, "\t\t\t\t\t\tcount = _b0; off = startOff + 1").unwrap();
                writeln!(ep_buf, "\t\t\t\t\telseif _b0 == 254 then").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tif startOff + 3 > len then return false, \"truncated array length\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tcount = _rU16(rawBuf, startOff + 1); off = startOff + 3"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\telse").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tif startOff + 5 > len then return false, \"truncated array length\" end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tcount = _rU32(rawBuf, startOff + 1); off = startOff + 5"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif (len - off) ~= count * {elem_sz} then return false, \"invalid payload length\" end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal arr = _tblCreate(count)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tfor i = 1, count do").unwrap();
                if is_rec {
                    if let TypeIR::Record(fields) = elem_ty {
                        self.emit_fast_record_read_inline(
                            fields,
                            "rawBuf",
                            "arr[i]",
                            FailMode::ReturnDecodeFalse,
                            "\t\t\t\t\t\t",
                            ep_buf,
                        );
                    }
                } else {
                    self.emit_inline_read(
                        elem_ty,
                        "rawBuf",
                        "_ev",
                        FailMode::ReturnDecodeFalse,
                        "\t\t\t\t\t\t",
                        ep_buf,
                    );
                    writeln!(ep_buf, "\t\t\t\t\t\tarr[i] = _ev").unwrap();
                }
                writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, nil, arr").unwrap();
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
                                "\tif _type({a_var}) ~= \"boolean\" then error(\"expected boolean\", 0) end"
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
                                "\tif _type({a_var}) ~= \"boolean\" then error(\"expected boolean\", 0) end"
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
                writeln!(
                    ep_buf,
                    "\t\t\t\tencodeArgs = function({typed_arg_list}, ...: any)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _ex = _select(\"#\", ...); if _ex > 0 then for i = 1, _ex do if _select(i, ...) ~= nil then return false, \"too many arguments\", nil, 0 end end end"
                )
                .unwrap();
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
                    "\t\t\t\t\tif _type(rawBuf) ~= \"buffer\" then return false, \"expected buffer payload\" end"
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
                writeln!(ep_buf, "\t\t\t\t\tlocal rc = _select(\"#\", ...)").unwrap();
                if !params_have_refs {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif rc > 0 then for i = 1, rc do if _select(i, ...) ~= nil then return false, \"unexpected trailing argument\" end end end"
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

        // Request return codec (fused encodeReplyOk + zero-pcall no-throw codecs where eligible!)
        if is_request {
            if let Some(ret_ty) = &ep.return_type {
                let norm_ret = normalize_type(ret_ty);
                let ret_has_refs = has_refs(&norm_ret);
                let ret_static = static_wire_size(&norm_ret);

                writeln!(ep_buf, "\t\t\t\treturnHasRefs = {ret_has_refs},").unwrap();

                if !ret_has_refs
                    && is_fast_inlineable(&norm_ret)
                    && let Some(fixed_n) = ret_static
                    && fixed_n <= max_reliable
                {
                    // Ultra-fast direct fixed-size return codec (zero pcall, zero scratch!)
                    writeln!(ep_buf, "\t\t\t\tencodeReturn = function(val: any)").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal buf = _bufCreate({fixed_n})").unwrap();
                    self.emit_inline_write_at(
                        &norm_ret,
                        "val",
                        OffsetPos::new("0", 0),
                        EmitStyle::new(FailMode::ReturnEncodeFalse, "\t\t\t\t\t"),
                        ep_buf,
                    );
                    writeln!(ep_buf, "\t\t\t\t\treturn true, buf, nil, 0").unwrap();
                    writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                    writeln!(
                        ep_buf,
                        "\t\t\t\tencodeReplyOk = function(reqId: number, val: any)"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal hdrLen = if reqId >= 1 and reqId <= 125 then 1 elseif reqId < 65536 then 4 else 6"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif hdrLen + {fixed_n} > {max_reliable} then return false, \"reply exceeds maximum wire size\", nil, 0 end"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal buf = _bufCreate(hdrLen + {fixed_n})"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tif hdrLen == 1 then").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\t\t_wU8(buf, 0, 128 + reqId)").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\telseif hdrLen == 4 then").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\t\t_wU8(buf, 0, 254); _wU16(buf, 1, reqId); _wU8(buf, 3, 1)"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\telse").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\t\t_wU8(buf, 0, 255); _wU32(buf, 1, reqId); _wU8(buf, 5, 1)"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                    self.emit_inline_write_at(
                        &norm_ret,
                        "val",
                        OffsetPos::new("hdrLen", 0),
                        EmitStyle::new(FailMode::ReturnEncodeFalse, "\t\t\t\t\t"),
                        ep_buf,
                    );
                    writeln!(ep_buf, "\t\t\t\t\treturn true, buf, nil, 0").unwrap();
                    writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                    writeln!(
                        ep_buf,
                        "\t\t\t\tdecodeReturn = function(rawBuf: any, startOff: number, ...: any)"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif _type(rawBuf) ~= \"buffer\" then return false, \"expected buffer reply\" end"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif (_bufLen(rawBuf) - startOff) ~= {fixed_n} then return false, \"invalid reply length\" end"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal rc = _select(\"#\", ...); if rc > 0 then for i = 1, rc do if _select(i, ...) ~= nil then return false, \"unexpected trailing reply ref\" end end end"
                    )
                    .unwrap();
                    self.emit_inline_read_at(
                        &norm_ret,
                        "rawBuf",
                        "val",
                        OffsetPos::new("startOff", 0),
                        EmitStyle::new(FailMode::ReturnDecodeFalse, "\t\t\t\t\t"),
                        ep_buf,
                    );
                    writeln!(ep_buf, "\t\t\t\t\treturn true, nil, val").unwrap();
                    writeln!(ep_buf, "\t\t\t\tend,").unwrap();
                } else if is_nothrow_eligible(&norm_ret) {
                    // Zero-pcall fused return codec with scratch take/return & folded 1B reply header!
                    let (wnt, rnt) = self.ensure_nothrow_codec(&norm_ret);

                    writeln!(ep_buf, "\t\t\t\tencodeReturn = function(val: any)").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal buf, cap = _acqScratch()").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal ok, b2, endOff, _c, err = {wnt}(buf, 0, cap, val, {max_reliable})"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif not ok then _relScratch(b2); return false, err, nil, 0 end"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal out = _bufCreate(endOff)").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif endOff > 0 then _bufCopy(out, 0, b2, 0, endOff) end"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\t_relScratch(b2)").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\treturn true, out, nil, 0").unwrap();
                    writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                    writeln!(
                        ep_buf,
                        "\t\t\t\tencodeReplyOk = function(reqId: number, val: any)"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal buf, cap = _acqScratch()").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal off: number").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tif reqId >= 1 and reqId <= 125 then").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\t\t_wU8(buf, 0, 128 + reqId); off = 1").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\telseif reqId < 65536 then").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\t\t_wU8(buf, 0, 254); _wU16(buf, 1, reqId); _wU8(buf, 3, 1); off = 4"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\telse").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\t\t_wU8(buf, 0, 255); _wU32(buf, 1, reqId); _wU8(buf, 5, 1); off = 6"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal ok, b2, endOff, _c, err = {wnt}(buf, off, cap, val, {max_reliable})"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif not ok then _relScratch(b2); return false, err, nil, 0 end"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal out = _bufCreate(endOff)").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\t_bufCopy(out, 0, b2, 0, endOff)").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\t_relScratch(b2)").unwrap();
                    writeln!(ep_buf, "\t\t\t\t\treturn true, out, nil, 0").unwrap();
                    writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                    writeln!(
                        ep_buf,
                        "\t\t\t\tdecodeReturn = function(rawBuf: any, startOff: number, ...: any)"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif _type(rawBuf) ~= \"buffer\" then return false, \"expected buffer reply\" end"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tlocal len = _bufLen(rawBuf)").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif len > {max_reliable} or startOff > len then return false, \"reply exceeds size limit\" end"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal rc = _select(\"#\", ...); if rc > 0 then for i = 1, rc do if _select(i, ...) ~= nil then return false, \"unexpected trailing reply ref\" end end end"
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal ok, val, endOff = {rnt}(rawBuf, startOff, len)"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\tif not ok then return false, val end").unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif endOff ~= len then return false, \"trailing bytes in reply\" end"
                    )
                    .unwrap();
                    writeln!(ep_buf, "\t\t\t\t\treturn true, nil, val").unwrap();
                    writeln!(ep_buf, "\t\t\t\tend,").unwrap();
                } else {
                    let (rw, rr) = self.ensure_type_codec(&norm_ret);

                    let ret_id = self.fresh_id();
                    let rew_name = format!("_rew_{ret_id}");
                    let rdr_name = format!("_rdr_{ret_id}");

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
                        "\t\t\t\t\tif _type(rawBuf) ~= \"buffer\" then return false, \"expected buffer reply\" end"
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
                    writeln!(ep_buf, "\t\t\t\t\tlocal rc = _select(\"#\", ...)").unwrap();
                    if !ret_has_refs {
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tif rc > 0 then for i = 1, rc do if _select(i, ...) ~= nil then return false, \"unexpected trailing reply ref\" end end end"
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
            } else {
                // Void-return request: 1-byte folded OK reply with zero pcall!
                writeln!(ep_buf, "\t\t\t\tencodeReplyOk = function(reqId: number)").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal buf: buffer").unwrap();
                writeln!(ep_buf, "\t\t\t\t\tif reqId >= 1 and reqId <= 125 then").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tbuf = _bufCreate(1); _wU8(buf, 0, 128 + reqId)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\telseif reqId < 65536 then").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tbuf = _bufCreate(4); _wU8(buf, 0, 254); _wU16(buf, 1, reqId); _wU8(buf, 3, 1)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\telse").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\t\tbuf = _bufCreate(6); _wU8(buf, 0, 255); _wU32(buf, 1, reqId); _wU8(buf, 5, 1)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tend").unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, buf, nil, 0").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            }
        }
    }

    /// Emits in-place stream codecs (`batchId`, optional `replyBatchId`, `writeArgs`, `readArgs`,
    /// and for requests `writeReturn`, `readReturn`) used by the Adaptive Reliable Frame Batcher.
    pub fn render_batch_codecs(
        &mut self,
        ep_buf: &mut String,
        ep: &EndpointDef,
        batch_id: usize,
        reply_batch_id: Option<usize>,
        already_emitted_buffer_meta: bool,
    ) {
        self.used_any_codec = true;
        let max_reliable = self.max_reliable_bytes;
        let is_request = ep.kind == EndpointKind::Request;

        let norm_params: Vec<TypeIR> = ep.params.iter().map(|p| normalize_type(&p.ty)).collect();
        let params_have_refs = norm_params.iter().any(has_refs);

        writeln!(ep_buf, "\t\t\t\tbatchId = {batch_id},").unwrap();
        if let Some(rid) = reply_batch_id {
            writeln!(ep_buf, "\t\t\t\treplyBatchId = {rid},").unwrap();
        }
        if !already_emitted_buffer_meta {
            writeln!(ep_buf, "\t\t\t\thasRefs = {params_have_refs},").unwrap();
            if is_request && max_reliable != DEFAULT_MAX_PACKET_BYTES {
                writeln!(ep_buf, "\t\t\t\tmaxBytes = {max_reliable},").unwrap();
            }
        }

        let n = norm_params.len();
        if n == 0 {
            writeln!(
                ep_buf,
                "\t\t\t\twriteArgs = function(buf: buffer, off: number, _refs: {{ any }}?, rc: number, _maxB: number, ...: any)"
            )
            .unwrap();
            writeln!(
                ep_buf,
                "\t\t\t\t\tlocal _an = _select(\"#\", ...); if _an > 0 then for i = 1, _an do if _select(i, ...) ~= nil then return false, \"expected 0 arguments\", off, rc end end end"
            )
            .unwrap();
            writeln!(ep_buf, "\t\t\t\t\treturn true, buf, off, rc").unwrap();
            writeln!(ep_buf, "\t\t\t\tend,").unwrap();

            writeln!(
                ep_buf,
                "\t\t\t\treadArgs = function(_buf: buffer, off: number, _len: number, _refs: {{ any }}?, ri: number, _rc: number, budget: number)"
            )
            .unwrap();
            writeln!(ep_buf, "\t\t\t\t\treturn true, nil, off, ri, budget").unwrap();
            writeln!(ep_buf, "\t\t\t\tend,").unwrap();
        } else {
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
                if ok && acc <= max_reliable {
                    Some(acc)
                } else {
                    None
                }
            };

            let all_fast_inlineable = !params_have_refs
                && static_params_size.is_some()
                && norm_params.iter().all(is_fast_inlineable);
            let all_nothrow =
                !params_have_refs && !pack_bools && norm_params.iter().all(is_nothrow_eligible);

            let arg_names: Vec<String> = (1..=n).map(|i| format!("a{i}")).collect();
            let arg_list = arg_names.join(", ");
            let typed_arg_list = arg_names
                .iter()
                .map(|a| format!("{a}: any"))
                .collect::<Vec<_>>()
                .join(", ");
            let res_names: Vec<String> = (1..=n).map(|i| format!("r{i}")).collect();
            let res_list = res_names.join(", ");

            if all_fast_inlineable {
                let fixed_n = static_params_size.unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\twriteArgs = function(buf: buffer, off: number, _refs: {{ any }}?, rc: number, maxB: number, {typed_arg_list}, ...: any)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal _startOff, _startRc = off, rc").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _ex = _select(\"#\", ...); if _ex > 0 then for i = 1, _ex do if _select(i, ...) ~= nil then return false, \"too many arguments\", _startOff, _startRc end end end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif off + {fixed_n} > maxB then return false, \"payload exceeds max packet size\", _startOff, _startRc end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif off + {fixed_n} > _bufLen(buf) then buf = _grow(buf, off + {fixed_n}, maxB) end"
                )
                .unwrap();
                let mut delta = 0usize;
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
                            "\t\t\t\t\tif _type({a_var}) ~= \"boolean\" then return false, \"expected boolean\", _startOff, _startRc end"
                        )
                        .unwrap();
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tif {a_var} then _bm{byte_idx} += {bit_val} end"
                        )
                        .unwrap();
                    }
                    for byte_idx in 0..bool_mask_bytes {
                        let off_s = fmt_offset("off", delta);
                        writeln!(ep_buf, "\t\t\t\t\t_wU8(buf, {off_s}, _bm{byte_idx})").unwrap();
                        delta += 1;
                    }
                }
                for (i, t) in norm_params.iter().enumerate() {
                    if pack_bools && bool_indices.contains(&i) {
                        continue;
                    }
                    self.emit_inline_write_at(
                        t,
                        &arg_names[i],
                        OffsetPos::new("off", delta),
                        EmitStyle::new(FailMode::ReturnStreamWriteFalse, "\t\t\t\t\t"),
                        ep_buf,
                    );
                    delta += static_wire_size(t).unwrap();
                }
                writeln!(ep_buf, "\t\t\t\t\treturn true, buf, off + {fixed_n}, rc").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                writeln!(
                    ep_buf,
                    "\t\t\t\treadArgs = function(buf: buffer, off: number, len: number, _refs: {{ any }}?, ri: number, _rc: number, budget: number)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif off + {fixed_n} > len then return false, \"truncated\", off, ri, budget end"
                )
                .unwrap();
                let mut r_delta = 0usize;
                if pack_bools {
                    for byte_idx in 0..bool_mask_bytes {
                        let off_s = fmt_offset("off", r_delta);
                        writeln!(ep_buf, "\t\t\t\t\tlocal _bm{byte_idx} = _rU8(buf, {off_s})")
                            .unwrap();
                        r_delta += 1;
                    }
                    let rem = bool_indices.len() % 8;
                    if rem != 0 {
                        let last = bool_mask_bytes - 1;
                        let unused_mask = 255u32 ^ ((1u32 << rem) - 1);
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tif _band(_bm{last}, {unused_mask}) ~= 0 then return false, \"invalid boolean bitmask\", off, ri, budget end"
                        )
                        .unwrap();
                    }
                    for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                        let byte_idx = slot_idx / 8;
                        let bit_val = 1u32 << (slot_idx % 8);
                        writeln!(
                            ep_buf,
                            "\t\t\t\t\tlocal {} = (_band(_bm{byte_idx}, {bit_val}) ~= 0)",
                            res_names[p_idx]
                        )
                        .unwrap();
                    }
                }
                for (i, t) in norm_params.iter().enumerate() {
                    if pack_bools && bool_indices.contains(&i) {
                        continue;
                    }
                    self.emit_inline_read_at(
                        t,
                        "buf",
                        &res_names[i],
                        OffsetPos::new("off", r_delta),
                        EmitStyle::new(FailMode::ReturnStreamReadFalse, "\t\t\t\t\t"),
                        ep_buf,
                    );
                    r_delta += static_wire_size(t).unwrap();
                }
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn true, nil, off + {fixed_n}, ri, budget, {res_list}"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            } else if all_nothrow {
                let pairs: Vec<(String, String)> = norm_params
                    .iter()
                    .map(|t| self.ensure_nothrow_codec(t))
                    .collect();
                writeln!(
                    ep_buf,
                    "\t\t\t\twriteArgs = function(buf: buffer, off: number, _refs: {{ any }}?, rc: number, maxB: number, {typed_arg_list}, ...: any)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal _startOff = off").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _ex = _select(\"#\", ...); if _ex > 0 then for i = 1, _ex do if _select(i, ...) ~= nil then return false, \"too many arguments\", _startOff, rc end end end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal cap = _bufLen(buf)").unwrap();
                for (i, (wnt, _)) in pairs.iter().enumerate() {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal _ok{i}, _err{i}; _ok{i}, buf, off, cap, _err{i} = {wnt}(buf, off, cap, {}, maxB)",
                        arg_names[i]
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif not _ok{i} then return false, _err{i}, _startOff, rc end"
                    )
                    .unwrap();
                }
                writeln!(ep_buf, "\t\t\t\t\treturn true, buf, off, rc").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                writeln!(
                    ep_buf,
                    "\t\t\t\treadArgs = function(buf: buffer, off: number, len: number, _refs: {{ any }}?, ri: number, _rc: number, budget: number)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal _startOff = off").unwrap();
                for (i, (_, rnt)) in pairs.iter().enumerate() {
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tlocal _ok{i}, {}; _ok{i}, {}, off = {rnt}(buf, off, len)",
                        res_names[i], res_names[i]
                    )
                    .unwrap();
                    writeln!(
                        ep_buf,
                        "\t\t\t\t\tif not _ok{i} then return false, {}, _startOff, ri, budget end",
                        res_names[i]
                    )
                    .unwrap();
                }
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn true, nil, off, ri, budget, {res_list}"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            } else {
                let param_codecs: Vec<(String, String)> = norm_params
                    .iter()
                    .map(|t| self.ensure_type_codec(t))
                    .collect();
                let fn_id = self.fresh_id();
                let bwa_name = format!("_bwa_{fn_id}");
                let bra_name = format!("_bra_{fn_id}");

                let mut w_body = String::new();
                if pack_bools {
                    writeln!(w_body, "\tbuf = _ensure(buf, off, {bool_mask_bytes}, maxB)").unwrap();
                    for byte_idx in 0..bool_mask_bytes {
                        writeln!(w_body, "\tlocal _bm{byte_idx} = 0").unwrap();
                    }
                    for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                        let a_var = &arg_names[p_idx];
                        let byte_idx = slot_idx / 8;
                        let bit_val = 1u32 << (slot_idx % 8);
                        writeln!(
                            w_body,
                            "\tif _type({a_var}) ~= \"boolean\" then error(\"expected boolean\", 0) end"
                        )
                        .unwrap();
                        writeln!(w_body, "\tif {a_var} then _bm{byte_idx} += {bit_val} end")
                            .unwrap();
                    }
                    for byte_idx in 0..bool_mask_bytes {
                        writeln!(w_body, "\t_wU8(buf, off, _bm{byte_idx}); off += 1").unwrap();
                    }
                }
                for (i, (w_fn, _)) in param_codecs.iter().enumerate() {
                    if pack_bools && bool_indices.contains(&i) {
                        continue;
                    }
                    writeln!(
                        w_body,
                        "\tbuf, off, rc = {w_fn}(buf, off, refs, rc, {}, maxB)",
                        arg_names[i]
                    )
                    .unwrap();
                }
                writeln!(w_body, "\treturn buf, off, rc").unwrap();
                writeln!(
                    self.helpers,
                    "local function {bwa_name}(buf: buffer, off: number, refs: {{ any }}?, rc: number, maxB: number, {typed_arg_list}): (buffer, number, number)"
                )
                .unwrap();
                self.helpers.push_str(&w_body);
                writeln!(self.helpers, "end\n").unwrap();

                let mut r_body = String::new();
                if pack_bools {
                    writeln!(
                        r_body,
                        "\tif off + {bool_mask_bytes} > len then error(\"truncated\", 0) end"
                    )
                    .unwrap();
                    for byte_idx in 0..bool_mask_bytes {
                        writeln!(r_body, "\tlocal _bm{byte_idx} = _rU8(buf, off); off += 1")
                            .unwrap();
                    }
                    let rem = bool_indices.len() % 8;
                    if rem != 0 {
                        let last = bool_mask_bytes - 1;
                        let unused_mask = 255u32 ^ ((1u32 << rem) - 1);
                        writeln!(
                            r_body,
                            "\tif _band(_bm{last}, {unused_mask}) ~= 0 then error(\"invalid boolean bitmask\", 0) end"
                        )
                        .unwrap();
                    }
                    for (slot_idx, &p_idx) in bool_indices.iter().enumerate() {
                        let byte_idx = slot_idx / 8;
                        let bit_val = 1u32 << (slot_idx % 8);
                        writeln!(
                            r_body,
                            "\tlocal {} = (_band(_bm{byte_idx}, {bit_val}) ~= 0)",
                            res_names[p_idx]
                        )
                        .unwrap();
                    }
                }
                for (i, (_, r_fn)) in param_codecs.iter().enumerate() {
                    if pack_bools && bool_indices.contains(&i) {
                        continue;
                    }
                    writeln!(
                        r_body,
                        "\tlocal {}; {}, off, ri, budget = {r_fn}(buf, off, len, refs, ri, rc, budget)",
                        res_names[i], res_names[i]
                    )
                    .unwrap();
                }
                writeln!(r_body, "\treturn off, ri, budget, {res_list}").unwrap();
                writeln!(
                    self.helpers,
                    "local function {bra_name}(buf: buffer, off: number, len: number, refs: {{ any }}?, ri: number, rc: number, budget: number)"
                )
                .unwrap();
                self.helpers.push_str(&r_body);
                writeln!(self.helpers, "end\n").unwrap();

                writeln!(
                    ep_buf,
                    "\t\t\t\twriteArgs = function(buf: buffer, off: number, refs: {{ any }}?, rc: number, maxB: number, {typed_arg_list}, ...: any)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal _ex = _select(\"#\", ...); if _ex > 0 then for i = 1, _ex do if _select(i, ...) ~= nil then return false, \"too many arguments\", off, rc end end end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal ok, bOrErr, noff, nrc = pcall({bwa_name}, buf, off, refs, rc, maxB, {arg_list})"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif not ok then return false, tostring(bOrErr), off, rc end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, bOrErr, noff, nrc").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                writeln!(
                    ep_buf,
                    "\t\t\t\treadArgs = function(buf: buffer, off: number, len: number, refs: {{ any }}?, ri: number, rc: number, budget: number)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal ok, noffOrErr, nri, nbud, {res_list} = pcall({bra_name}, buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif not ok then return false, tostring(noffOrErr), off, ri, budget end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn true, nil, noffOrErr, nri, nbud, {res_list}"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            }
        }

        if is_request && let Some(ret_ty) = &ep.return_type {
            let norm_ret = normalize_type(ret_ty);
            let ret_has_refs = has_refs(&norm_ret);
            if !already_emitted_buffer_meta {
                writeln!(ep_buf, "\t\t\t\treturnHasRefs = {ret_has_refs},").unwrap();
            }
            if !ret_has_refs
                && is_fast_inlineable(&norm_ret)
                && let Some(fixed_n) = static_wire_size(&norm_ret).filter(|&s| s <= max_reliable)
            {
                writeln!(
                    ep_buf,
                    "\t\t\t\twriteReturn = function(buf: buffer, off: number, _refs: {{ any }}?, rc: number, maxB: number, val: any)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal _startOff, _startRc = off, rc").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif off + {fixed_n} > maxB then return false, \"reply exceeds max packet size\", _startOff, _startRc end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif off + {fixed_n} > _bufLen(buf) then buf = _grow(buf, off + {fixed_n}, maxB) end"
                )
                .unwrap();
                self.emit_inline_write_at(
                    &norm_ret,
                    "val",
                    OffsetPos::new("off", 0),
                    EmitStyle::new(FailMode::ReturnStreamWriteFalse, "\t\t\t\t\t"),
                    ep_buf,
                );
                writeln!(ep_buf, "\t\t\t\t\treturn true, buf, off + {fixed_n}, rc").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                writeln!(
                    ep_buf,
                    "\t\t\t\treadReturn = function(buf: buffer, off: number, len: number, _refs: {{ any }}?, ri: number, _rc: number, budget: number)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif off + {fixed_n} > len then return false, \"truncated reply\", off, ri, budget end"
                )
                .unwrap();
                self.emit_inline_read_at(
                    &norm_ret,
                    "buf",
                    "val",
                    OffsetPos::new("off", 0),
                    EmitStyle::new(FailMode::ReturnStreamReadFalse, "\t\t\t\t\t"),
                    ep_buf,
                );
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn true, nil, off + {fixed_n}, ri, budget, val"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            } else if !ret_has_refs && is_nothrow_eligible(&norm_ret) {
                let (wnt, rnt) = self.ensure_nothrow_codec(&norm_ret);
                writeln!(
                    ep_buf,
                    "\t\t\t\twriteReturn = function(buf: buffer, off: number, _refs: {{ any }}?, rc: number, maxB: number, val: any)"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\tlocal cap = _bufLen(buf)").unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal ok, nb, noff, _ncap, err = {wnt}(buf, off, cap, val, maxB)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif not ok then return false, err, off, rc end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, nb, noff, rc").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                writeln!(
                    ep_buf,
                    "\t\t\t\treadReturn = function(buf: buffer, off: number, len: number, _refs: {{ any }}?, ri: number, _rc: number, budget: number)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal ok, val, noff = {rnt}(buf, off, len)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif not ok then return false, val, off, ri, budget end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, nil, noff, ri, budget, val").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            } else {
                let (rw, rr) = self.ensure_type_codec(&norm_ret);
                writeln!(
                    ep_buf,
                    "\t\t\t\twriteReturn = function(buf: buffer, off: number, refs: {{ any }}?, rc: number, maxB: number, val: any)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal ok, bOrErr, noff, nrc = pcall({rw}, buf, off, refs, rc, val, maxB)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif not ok then return false, tostring(bOrErr), off, rc end"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\t\treturn true, bOrErr, noff, nrc").unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();

                writeln!(
                    ep_buf,
                    "\t\t\t\treadReturn = function(buf: buffer, off: number, len: number, refs: {{ any }}?, ri: number, rc: number, budget: number)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tlocal ok, valOrErr, noff, nri, nbud = pcall({rr}, buf, off, len, refs, ri, rc, budget)"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\tif not ok then return false, tostring(valOrErr), off, ri, budget end"
                )
                .unwrap();
                writeln!(
                    ep_buf,
                    "\t\t\t\t\treturn true, nil, noff, nri, nbud, valOrErr"
                )
                .unwrap();
                writeln!(ep_buf, "\t\t\t\tend,").unwrap();
            }
        }
    }
    pub fn finish_definitions(self) -> String {
        let mut out = String::new();
        if self.used_any_codec || !self.prelude.is_empty() || !self.helpers.is_empty() {
            out.push_str(
                "local _bufCreate = buffer.create\n\
local _bufLen = buffer.len\n\
local _bufCopy = buffer.copy\n\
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
local _wStr = buffer.writestring\n\
local _rStr = buffer.readstring\n\
local _ensure = Codec.ensure\n\
local _grow = Codec.grow\n\
local _acqScratch = Codec.acquireScratch\n\
local _relScratch = Codec.releaseScratch\n\
local _band = bit32.band\n\
local _bor = bit32.bor\n\
local _rshift = bit32.rshift\n\
local _type = type\n\
local _select = select\n\
local _tblCreate = table.create\n\
local _typeof: any = Codec.typeof\n\
local _vec3New: any = Codec.newVector3\n\
Codec._onEnvChange(function(t, v)\n\
\t_typeof = t\n\
\t_vec3New = v or Codec.newVector3\n\
end)\n",
            );
            if self.used_cframe_array {
                out.push_str(
                    "local _writeCFArr = Codec.writeCFrameArray\n\
local _readCFArr = Codec.readCFrameArray\n\
local _encCFArrPkt = Codec.encodeCFrameArrayPacket\n\
local _decCFArrPkt = Codec.decodeCFrameArrayPacket\n",
                );
            }
            if self.used_state_delta {
                out.push_str(
                    "local _deepFreeze = Codec.deepFreeze\n\
local _deepEq = Codec.deepEqual\n\
local _bufEq = Codec.buffersEqual\n",
                );
            }
            out.push('\n');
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
