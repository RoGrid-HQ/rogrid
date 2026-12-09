use std::fmt::Write as _;

use crate::diagnostics::sanitize_terminal_text;
use crate::ir::{EndpointKind, ProjectIR, Realm};

fn clean_cell(raw: &str) -> String {
    sanitize_terminal_text(raw).replace(['\n', '\t'], " ")
}

/// Formats the public endpoint table printed on every `rogrid check` / `rogrid build`.
pub fn format_endpoint_summary(ir: &ProjectIR) -> String {
    let mut rows: Vec<(String, String, String, String, String)> = Vec::new();

    for m in &ir.modules {
        let direction = match m.realm {
            Realm::Server => "client -> server",
            Realm::Client => "server -> client",
            Realm::Shared => continue,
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
            rows.push((
                direction.to_string(),
                ep.kind.as_str().to_string(),
                ep.wire.as_str().to_string(),
                clean_cell(&format!("{}.{}", m.module_path, ep.name)),
                clean_cell(&sig),
            ));
        }
    }

    let mut out = String::new();
    writeln!(
        out,
        "Public Endpoints ({}) — schema rev {}",
        rows.len(),
        ir.revision
    )
    .unwrap();

    if rows.is_empty() {
        writeln!(out, "  (no public RoGrid endpoints declared)").unwrap();
        append_replicated_state_summary(ir, &mut out);
        append_world_tags_summary(ir, &mut out);
        return out;
    }

    let w_dir = rows
        .iter()
        .map(|r| r.0.len())
        .max()
        .unwrap_or(9)
        .max("DIRECTION".len());
    let w_kind = rows
        .iter()
        .map(|r| r.1.len())
        .max()
        .unwrap_or(4)
        .max("KIND".len());
    let w_wire = rows
        .iter()
        .map(|r| r.2.len())
        .max()
        .unwrap_or(4)
        .max("WIRE".len());
    let w_ep = rows
        .iter()
        .map(|r| r.3.len())
        .max()
        .unwrap_or(8)
        .max("ENDPOINT".len());

    writeln!(
        out,
        "  {:<w_dir$}  {:<w_kind$}  {:<w_wire$}  {:<w_ep$}  SIGNATURE",
        "DIRECTION", "KIND", "WIRE", "ENDPOINT"
    )
    .unwrap();
    writeln!(
        out,
        "  {:-<w_dir$}  {:-<w_kind$}  {:-<w_wire$}  {:-<w_ep$}  ---------",
        "", "", "", ""
    )
    .unwrap();

    for (dir, kind, wire, ep, sig) in rows {
        writeln!(
            out,
            "  {:<w_dir$}  {:<w_kind$}  {:<w_wire$}  {:<w_ep$}  {}",
            dir, kind, wire, ep, sig
        )
        .unwrap();
    }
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
    let mut state_rows: Vec<(String, String, String, String)> = Vec::new();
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
            state_rows.push((
                scope,
                st.kind.as_str().to_string(),
                clean_cell(&format!("{}.{}", m.module_path, st.name)),
                clean_cell(&st.display_type),
            ));
        }
    }

    if state_rows.is_empty() {
        return;
    }

    writeln!(out, "\nReplicated State ({})", state_rows.len()).unwrap();
    let w_scope = state_rows
        .iter()
        .map(|r| r.0.len())
        .max()
        .unwrap_or(5)
        .max("SCOPE".len());
    let w_kind = state_rows
        .iter()
        .map(|r| r.1.len())
        .max()
        .unwrap_or(4)
        .max("KIND".len());
    let w_name = state_rows
        .iter()
        .map(|r| r.2.len())
        .max()
        .unwrap_or(5)
        .max("STATE".len());

    writeln!(
        out,
        "  {:<w_scope$}  {:<w_kind$}  {:<w_name$}  TYPE",
        "SCOPE", "KIND", "STATE"
    )
    .unwrap();
    writeln!(
        out,
        "  {:-<w_scope$}  {:-<w_kind$}  {:-<w_name$}  ----",
        "", "", ""
    )
    .unwrap();
    for (scope, kind, name, ty) in state_rows {
        writeln!(
            out,
            "  {:<w_scope$}  {:<w_kind$}  {:<w_name$}  {}",
            scope, kind, name, ty
        )
        .unwrap();
    }
}

fn append_world_tags_summary(ir: &ProjectIR, out: &mut String) {
    let mut tag_rows: Vec<(String, String, String, String)> = Vec::new();
    for m in &ir.modules {
        if m.realm == Realm::Shared {
            continue;
        }
        for tb in &m.tags {
            tag_rows.push((
                m.realm.as_str().to_string(),
                clean_cell(&tb.tag),
                clean_cell(tb.expected_class.as_deref().unwrap_or("Instance")),
                clean_cell(&m.module_path),
            ));
        }
    }

    if tag_rows.is_empty() {
        return;
    }

    writeln!(out, "\nWorld Tags ({})", tag_rows.len()).unwrap();
    let w_realm = tag_rows
        .iter()
        .map(|r| r.0.len())
        .max()
        .unwrap_or(5)
        .max("REALM".len());
    let w_tag = tag_rows
        .iter()
        .map(|r| r.1.len())
        .max()
        .unwrap_or(3)
        .max("TAG".len());
    let w_cls = tag_rows
        .iter()
        .map(|r| r.2.len())
        .max()
        .unwrap_or(5)
        .max("CLASS".len());

    writeln!(
        out,
        "  {:<w_realm$}  {:<w_tag$}  {:<w_cls$}  MODULE",
        "REALM", "TAG", "CLASS"
    )
    .unwrap();
    writeln!(
        out,
        "  {:-<w_realm$}  {:-<w_tag$}  {:-<w_cls$}  ------",
        "", "", ""
    )
    .unwrap();
    for (realm, tag, cls, module_path) in tag_rows {
        writeln!(
            out,
            "  {:<w_realm$}  {:<w_tag$}  {:<w_cls$}  {}",
            realm, tag, cls, module_path
        )
        .unwrap();
    }
}
