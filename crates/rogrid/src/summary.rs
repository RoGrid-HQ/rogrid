use std::fmt::Write as _;

use crate::ir::{EndpointKind, ProjectIR, Realm};

/// Formats the public endpoint audit table printed on every `rogrid check` / `rogrid build`.
pub fn format_endpoint_summary(ir: &ProjectIR) -> String {
    let mut rows: Vec<(String, String, String, String)> = Vec::new();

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
            if ep.kind == EndpointKind::Request {
                let ret = ep.return_display_type.as_deref().unwrap_or("()");
                let timeout = ep.options.timeout.unwrap_or(ir.default_timeout);
                sig.push_str(&format!(" -> {ret} [timeout={timeout}s]"));
            }
            rows.push((
                direction.to_string(),
                ep.kind.as_str().to_string(),
                format!("{}.{}", m.module_path, ep.name),
                sig,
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
    let w_ep = rows
        .iter()
        .map(|r| r.2.len())
        .max()
        .unwrap_or(8)
        .max("ENDPOINT".len());

    writeln!(
        out,
        "  {:<w_dir$}  {:<w_kind$}  {:<w_ep$}  SIGNATURE",
        "DIRECTION", "KIND", "ENDPOINT"
    )
    .unwrap();
    writeln!(
        out,
        "  {:-<w_dir$}  {:-<w_kind$}  {:-<w_ep$}  ---------",
        "", "", ""
    )
    .unwrap();

    for (dir, kind, ep, sig) in rows {
        writeln!(
            out,
            "  {:<w_dir$}  {:<w_kind$}  {:<w_ep$}  {}",
            dir, kind, ep, sig
        )
        .unwrap();
    }

    out
}
