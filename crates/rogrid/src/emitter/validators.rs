use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::Result;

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
    match ty {
        TypeIR::Boolean => "Validators.boolean".to_string(),
        TypeIR::Number => "Validators.number".to_string(),
        TypeIR::CompactNumber(k) => format!("Validators.{}", k.as_str()),
        TypeIR::String => "Validators.string".to_string(),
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
        TypeIR::Optional(inner) => format!("Validators.optional({})", render_validator_expr(inner)),
        TypeIR::Array(elem) => format!("Validators.array({})", render_validator_expr(elem)),
        TypeIR::Map { key, value } => format!(
            "Validators.map({}, {})",
            render_validator_expr(key),
            render_validator_expr(value)
        ),
        TypeIR::Record(fields) => {
            if fields.is_empty() {
                return "Validators.record({})".to_string();
            }
            let parts: Vec<String> = fields
                .iter()
                .map(|f| {
                    format!(
                        "[{}] = {}",
                        luau_string_literal(&f.name),
                        render_validator_expr(&f.ty)
                    )
                })
                .collect();
            format!("Validators.record({{ {} }})", parts.join(", "))
        }
        TypeIR::Union(variants) => {
            let parts: Vec<String> = variants.iter().map(render_validator_expr).collect();
            format!("Validators.union({{ {} }})", parts.join(", "))
        }
    }
}

fn render_endpoint_schema(buf: &mut String, ep: &EndpointDef) {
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
    writeln!(buf, "\t\t\t}},").unwrap();
}

fn render_endpoint_schema_buffer(buf: &mut String, ep: &EndpointDef, codecs: &mut CodecEmitter) {
    writeln!(buf, "\t\t\t[{}] = {{", luau_string_literal(&ep.name)).unwrap();
    writeln!(
        buf,
        "\t\t\t\tkind = {},",
        luau_string_literal(ep.kind.as_str())
    )
    .unwrap();
    writeln!(buf, "\t\t\t\twire = \"buffer\",").unwrap();
    codecs.render_endpoint_codecs(buf, ep);
    writeln!(buf, "\t\t\t}},").unwrap();
}

/// Emits `.rogrid/out/ReplicatedStorage/RoGrid/Schema.luau`.
pub fn emit_schema(ir: &ProjectIR, out_dir: &Path) -> Result<()> {
    let schema_path = out_dir
        .join("ReplicatedStorage")
        .join("RoGrid")
        .join("Schema.luau");

    let any_buffer = ir.has_any_buffer_endpoint();
    let mut codec_emitter = if any_buffer {
        Some(CodecEmitter::new(ir.max_packet_bytes))
    } else {
        None
    };

    let mut body = String::new();
    writeln!(body, "return table.freeze({{").unwrap();
    writeln!(body, "\trevision = {},", luau_string_literal(&ir.revision)).unwrap();

    writeln!(body, "\tserver = {{").unwrap();
    for m in ir.server_endpoint_modules() {
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for ep in &m.endpoints {
            if ep.wire == EndpointWire::Buffer {
                render_endpoint_schema_buffer(&mut body, ep, codec_emitter.as_mut().unwrap());
            } else {
                render_endpoint_schema(&mut body, ep);
            }
        }
        writeln!(body, "\t\t}},").unwrap();
    }
    writeln!(body, "\t}},").unwrap();

    writeln!(body, "\tclient = {{").unwrap();
    for m in ir.client_endpoint_modules() {
        writeln!(body, "\t\t[{}] = {{", luau_string_literal(&m.module_path)).unwrap();
        for ep in &m.endpoints {
            if ep.wire == EndpointWire::Buffer {
                render_endpoint_schema_buffer(&mut body, ep, codec_emitter.as_mut().unwrap());
            } else {
                render_endpoint_schema(&mut body, ep);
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
