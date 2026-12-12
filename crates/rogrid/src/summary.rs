use std::fmt::Write as _;

use crate::diagnostics::sanitize_terminal_text;
use crate::ir::{EndpointKind, ProjectIR, Realm};

fn clean_cell(raw: &str) -> String {
    sanitize_terminal_text(raw).replace(['\n', '\t'], " ")
}

fn write_table<const N: usize>(out: &mut String, headers: [&str; N], rows: &[[String; N]]) {
    let mut widths = [0usize; N];
    for i in 0..N {
        widths[i] = rows
            .iter()
            .map(|r| r[i].len())
            .max()
            .unwrap_or(0)
            .max(headers[i].len());
    }

    let write_row = |out: &mut String, cols: &[&str; N]| {
        out.push_str("  ");
        for (i, col) in cols.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            if i + 1 == N {
                out.push_str(col);
            } else {
                let w = widths[i];
                let _ = write!(out, "{col:<w$}");
            }
        }
        out.push('\n');
    };

    write_row(out, &headers);
    let dividers: [String; N] = std::array::from_fn(|i| {
        let len = if i + 1 == N {
            headers[i].len()
        } else {
            widths[i]
        };
        "-".repeat(len)
    });
    let divider_refs: [&str; N] = std::array::from_fn(|i| dividers[i].as_str());
    write_row(out, &divider_refs);

    for row in rows {
        let refs: [&str; N] = std::array::from_fn(|i| row[i].as_str());
        write_row(out, &refs);
    }
}

/// Formats the public endpoint table printed on every `rogrid check` / `rogrid build`.
pub fn format_endpoint_summary(ir: &ProjectIR) -> String {
    let mut rows: Vec<[String; 5]> = Vec::new();

    for m in &ir.modules {
        let direction = match m.realm {
            Realm::Server => "client -> server",
            Realm::Client => "server -> client",
            Realm::Shared | Realm::First => continue,
        };
        for ep in &m.endpoints {
            let params = ep
                .params
                .iter()
                .map(|p| format!("{}: {}", p.name, p.display_type))
                .collect::<Vec<_>>()
                .join(", ");
            let mut sig = format!("({params})");
            let mut tags: Vec<String> = Vec::new();
            if ep.kind == EndpointKind::Request {
                let ret = ep.return_display_type.as_deref().unwrap_or("()");
                sig.push_str(&format!(" -> {ret}"));
            }
            if m.realm == Realm::Server && (m.has_module_checks || ep.options.has_checks) {
                tags.push("checks".to_string());
            }
            if !tags.is_empty() {
                sig.push_str(&format!(" [{}]", tags.join(", ")));
            }
            rows.push([
                direction.to_string(),
                ep.kind.as_str().to_string(),
                ep.wire.as_str().to_string(),
                clean_cell(&format!("{}.{}", m.canonical_key(), ep.name)),
                clean_cell(&sig),
            ]);
        }
    }

    let mut out = String::new();
    let place_tag = match &ir.place_id {
        Some(id) => format!(" [place: {id}]"),
        None => String::new(),
    };
    writeln!(
        out,
        "Public Endpoints ({}){} — schema rev {}",
        rows.len(),
        place_tag,
        ir.revision
    )
    .unwrap();

    if rows.is_empty() {
        writeln!(out, "  (no public RoGrid endpoints declared)").unwrap();
        append_replicated_state_summary(ir, &mut out);
        append_world_tags_summary(ir, &mut out);
        return out;
    }

    write_table(
        &mut out,
        ["DIRECTION", "KIND", "WIRE", "ENDPOINT", "SIGNATURE"],
        &rows,
    );
    writeln!(
        out,
        "  wire: auto-selected per endpoint (standard = native args, buffer = packed binary; https://rogrid.dev/docs/reference/config/#network)"
    )
    .unwrap();

    append_replicated_state_summary(ir, &mut out);
    append_world_tags_summary(ir, &mut out);
    out
}

fn append_replicated_state_summary(ir: &ProjectIR, out: &mut String) {
    let mut state_rows: Vec<[String; 4]> = Vec::new();
    for m in ir.server_state_modules() {
        for st in &m.states {
            let scope = match st.kind {
                crate::ir::StateKind::Global => "global (all players)".to_string(),
                crate::ir::StateKind::Player => "private (per-player)".to_string(),
                crate::ir::StateKind::SavedPlayer => "saved (per-player)".to_string(),
                crate::ir::StateKind::MirrorPlayer => "mirror (per-player)".to_string(),
                crate::ir::StateKind::PublicMap => format!(
                    "public map ({})",
                    st.key_kind.map(|k| k.as_str()).unwrap_or("string")
                ),
                crate::ir::StateKind::PrivateMap => format!(
                    "private map ({})",
                    st.key_kind.map(|k| k.as_str()).unwrap_or("string")
                ),
            };
            state_rows.push([
                scope,
                st.kind.as_str().to_string(),
                clean_cell(&format!("{}.{}", m.canonical_key(), st.name)),
                clean_cell(&st.display_type),
            ]);
        }
    }

    if state_rows.is_empty() {
        return;
    }

    writeln!(out, "\nReplicated State ({})", state_rows.len()).unwrap();
    write_table(out, ["SCOPE", "KIND", "STATE", "TYPE"], &state_rows);
}

fn append_world_tags_summary(ir: &ProjectIR, out: &mut String) {
    let mut tag_rows: Vec<[String; 4]> = Vec::new();
    for m in &ir.modules {
        if matches!(m.realm, Realm::Shared | Realm::First) {
            continue;
        }
        for tb in &m.tags {
            tag_rows.push([
                m.realm.as_str().to_string(),
                clean_cell(&tb.tag),
                clean_cell(tb.expected_class.as_deref().unwrap_or("Instance")),
                clean_cell(&m.canonical_key()),
            ]);
        }
    }

    if tag_rows.is_empty() {
        return;
    }

    writeln!(out, "\nWorld Tags ({})", tag_rows.len()).unwrap();
    write_table(out, ["REALM", "TAG", "CLASS", "MODULE"], &tag_rows);
}
