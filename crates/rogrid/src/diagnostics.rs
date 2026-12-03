use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

pub const DOCS_ERROR_CODES_BASE_URL: &str = "https://rogrid.dev/docs/reference/error-codes/#";

/// Canonical RoGrid diagnostic codes (`category/name`).
pub mod codes {
    // Config, syntax, and filesystem
    pub const CONFIG_INVALID: &str = "config/invalid";
    pub const SOURCE_SYNTAX_ERROR: &str = "source/syntax-error";
    pub const FS_UNSAFE_PATH: &str = "fs/unsafe-path";

    // Imports and module boundaries
    pub const IMPORT_UNKNOWN_ALIAS: &str = "import/unknown-alias";
    pub const IMPORT_NOT_FOUND: &str = "import/not-found";
    pub const IMPORT_CROSS_REALM: &str = "import/cross-realm";
    pub const IMPORT_CASE_MISMATCH: &str = "import/case-mismatch";
    pub const IMPORT_INVALID_NET_TARGET: &str = "import/invalid-net-target";

    // RoGrid.* declarations
    pub const API_DISALLOWED_REALM: &str = "api/disallowed-realm";
    pub const API_MALFORMED_CALL: &str = "api/malformed-call";
    pub const API_DUPLICATE_NAME: &str = "api/duplicate-name";
    pub const API_UNRETURNED_TABLE: &str = "api/unreturned-table";
    pub const API_INVALID_OPTIONS: &str = "api/invalid-options";
    pub const API_MISSING_PLAYER: &str = "api/missing-player";

    // Types and replicated state
    pub const TYPE_UNSUPPORTED: &str = "type/unsupported";
    pub const TYPE_UNRESOLVED: &str = "type/unresolved";
    pub const STATE_INVALID_TYPE: &str = "state/invalid-type";

    // Build, world place, and Studio plugin
    pub const BUILD_FAILED: &str = "build/failed";
    pub const WORLD_INVALID_PLACE: &str = "world/invalid-place";
    pub const PLUGIN_ERROR: &str = "plugin/error";

    pub const ALL: &[&str] = &[
        CONFIG_INVALID,
        SOURCE_SYNTAX_ERROR,
        FS_UNSAFE_PATH,
        IMPORT_UNKNOWN_ALIAS,
        IMPORT_NOT_FOUND,
        IMPORT_CROSS_REALM,
        IMPORT_CASE_MISMATCH,
        IMPORT_INVALID_NET_TARGET,
        API_DISALLOWED_REALM,
        API_MALFORMED_CALL,
        API_DUPLICATE_NAME,
        API_UNRETURNED_TABLE,
        API_INVALID_OPTIONS,
        API_MISSING_PLAYER,
        TYPE_UNSUPPORTED,
        TYPE_UNRESOLVED,
        STATE_INVALID_TYPE,
        BUILD_FAILED,
        WORLD_INVALID_PLACE,
        PLUGIN_ERROR,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSpan {
    /// 1-based line number
    pub line: usize,
    /// 1-based column number (in chars/bytes)
    pub column: usize,
    /// Highlight length (at least 1)
    pub length: usize,
}

impl SourceSpan {
    pub fn new(line: usize, column: usize, length: usize) -> Self {
        Self {
            line: line.max(1),
            column: column.max(1),
            length: length.max(1),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub file: Option<Box<PathBuf>>,
    pub span: Option<SourceSpan>,
    pub help: Option<Box<str>>,
    pub note: Option<Box<str>>,
}

/// Strips ANSI CSI/OSC escape sequences and ASCII control characters (preserving `\n` and `\t`)
/// to prevent terminal escape injection or log forging.
pub fn sanitize_diagnostic_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1B' {
            match chars.peek() {
                // Skip ANSI CSI sequence: ESC '[' ... final byte in 0x40..=0x7E
                Some(&'[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // Skip ANSI OSC sequence: ESC ']' ... BEL (\x07) or ST (ESC '\')
                Some(&']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1B' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        let is_bidi_override = matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        );
        if !is_bidi_override && (ch == '\n' || ch == '\t' || !ch.is_control()) {
            out.push(ch);
        }
    }
    out
}

fn redact_project_root_paths(input: &str, project_root: &Path) -> String {
    let mut text = input.to_string();
    let mut prefixes = Vec::new();
    let raw_str = project_root.display().to_string();
    prefixes.push(raw_str.clone());
    prefixes.push(raw_str.replace('\\', "/"));
    if let Ok(canon) = fs::canonicalize(project_root) {
        let canon_str = canon.display().to_string();
        let clean_canon = canon_str
            .strip_prefix(r"\\?\")
            .unwrap_or(&canon_str)
            .to_string();
        prefixes.push(canon_str);
        prefixes.push(clean_canon.clone());
        prefixes.push(clean_canon.replace('\\', "/"));
    }
    prefixes.sort_by_key(|p| std::cmp::Reverse(p.len()));
    prefixes.dedup();

    for prefix in prefixes {
        if prefix.len() < 2 {
            continue;
        }
        let with_slash = format!("{}/", prefix.trim_end_matches(['/', '\\']));
        let with_backslash = format!("{}\\", prefix.trim_end_matches(['/', '\\']));
        text = text.replace(&with_slash, "");
        text = text.replace(&with_backslash, "");
        text = text.replace(&prefix, "<project>");
    }
    text
}

/// Sanitizes untrusted text (such as live Roblox Studio log output) before printing to the terminal.
pub fn sanitize_terminal_text(input: &str) -> String {
    sanitize_diagnostic_text(input)
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: Severity::Error,
            message: message.into(),
            file: None,
            span: None,
            help: None,
            note: None,
        }
    }

    pub fn warning(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: Severity::Warning,
            message: message.into(),
            file: None,
            span: None,
            help: None,
            note: None,
        }
    }

    pub fn with_file(mut self, file: PathBuf) -> Self {
        self.file = Some(Box::new(file));
        self
    }

    pub fn with_span(mut self, span: SourceSpan) -> Self {
        self.span = Some(span);
        self
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into().into_boxed_str());
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into().into_boxed_str());
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    pub fn docs_url(&self) -> String {
        let anchor = self.code.replace('/', "-");
        format!("{DOCS_ERROR_CODES_BASE_URL}{anchor}")
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let safe_msg = sanitize_diagnostic_text(&self.message);
        writeln!(out, "{sev}[{}]: {safe_msg}", self.code).unwrap();

        if let Some(file) = &self.file {
            let display_path =
                sanitize_diagnostic_text(&file.display().to_string().replace('\\', "/"));
            if let Some(span) = self.span {
                writeln!(out, "  --> {}:{}:{}", display_path, span.line, span.column).unwrap();
                if let Ok(content) = fs::read_to_string(file.as_ref())
                    && let Some(line_text) = content.lines().nth(span.line.saturating_sub(1))
                {
                    let safe_line = sanitize_diagnostic_text(line_text);
                    let line_num = span.line.to_string();
                    let pad = " ".repeat(line_num.len());
                    writeln!(out, " {pad} |").unwrap();
                    writeln!(out, " {line_num} | {safe_line}").unwrap();
                    let col_pad = " ".repeat(span.column.saturating_sub(1));
                    let carets = "^".repeat(span.length.max(1));
                    writeln!(out, " {pad} | {col_pad}{carets}").unwrap();
                }
            } else {
                writeln!(out, "  --> {}", display_path).unwrap();
            }
        }

        if let Some(note) = &self.note {
            writeln!(out, "  = note: {}", sanitize_diagnostic_text(note)).unwrap();
        }
        if let Some(help) = &self.help {
            writeln!(out, "  = help: {}", sanitize_diagnostic_text(help)).unwrap();
        }
        writeln!(out, "  = docs: {}", self.docs_url()).unwrap();

        out
    }

    /// Renders a redacted diagnostic safe for client-side dev overlays: uses project-relative paths
    /// (never absolute local machine paths) and omits server source code snippets.
    pub fn render_client_safe(&self, project_root: &Path) -> String {
        let mut out = String::new();
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let safe_msg =
            sanitize_diagnostic_text(&redact_project_root_paths(&self.message, project_root));
        writeln!(out, "{sev}[{}]: {safe_msg}", self.code).unwrap();

        if let Some(file) = &self.file {
            let rel_display = file
                .strip_prefix(project_root)
                .map(|p| p.display().to_string().replace('\\', "/"))
                .unwrap_or_else(|_| {
                    file.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "<source>".to_string())
                });
            let safe_path = sanitize_diagnostic_text(&rel_display);
            if let Some(span) = self.span {
                writeln!(out, "  --> {}:{}:{}", safe_path, span.line, span.column).unwrap();
            } else {
                writeln!(out, "  --> {}", safe_path).unwrap();
            }
        }

        if let Some(help) = &self.help {
            let safe_help =
                sanitize_diagnostic_text(&redact_project_root_paths(help, project_root));
            writeln!(out, "  = help: {safe_help}").unwrap();
        }
        writeln!(out, "  = docs: {}", self.docs_url()).unwrap();

        out
    }
}

pub fn render_diagnostics(diags: &[Diagnostic]) -> String {
    let mut out = String::new();
    for (idx, d) in diags.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&d.render());
    }
    out
}

pub fn render_diagnostics_client_safe(diags: &[Diagnostic], project_root: &Path) -> String {
    let mut out = String::new();
    for (idx, d) in diags.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&d.render_client_safe(project_root));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;

    use super::{Diagnostic, codes};

    #[test]
    fn all_codes_are_unique_and_well_formed() {
        let mut seen = HashSet::new();
        for &code in codes::ALL {
            assert!(seen.insert(code), "duplicate diagnostic code: {code}");
            let (cat, name) = code
                .split_once('/')
                .unwrap_or_else(|| panic!("code must be category/name: {code}"));
            assert!(!cat.is_empty() && !name.is_empty(), "empty part in {code}");
            assert!(
                cat.bytes().all(|b| b.is_ascii_lowercase()),
                "invalid category in {code}"
            );
            assert!(
                name.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "invalid name in {code}"
            );
        }
    }

    #[test]
    fn render_and_client_safe_include_docs_url() {
        let diag = Diagnostic::error(
            codes::IMPORT_CROSS_REALM,
            "cannot import server from client",
        );
        assert_eq!(
            diag.docs_url(),
            "https://rogrid.dev/docs/reference/error-codes/#import-cross-realm"
        );
        assert!(diag.render().contains(
            "  = docs: https://rogrid.dev/docs/reference/error-codes/#import-cross-realm"
        ));
        assert!(diag.render_client_safe(Path::new("/proj")).contains(
            "  = docs: https://rogrid.dev/docs/reference/error-codes/#import-cross-realm"
        ));
    }
}
