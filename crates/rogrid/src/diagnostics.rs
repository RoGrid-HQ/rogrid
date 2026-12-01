use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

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

    pub fn render(&self) -> String {
        let mut out = String::new();
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        writeln!(out, "{sev}[{}]: {}", self.code, self.message).unwrap();

        if let Some(file) = &self.file {
            let display_path = file.display().to_string().replace('\\', "/");
            if let Some(span) = self.span {
                writeln!(out, "  --> {}:{}:{}", display_path, span.line, span.column).unwrap();
                if let Ok(content) = fs::read_to_string(file.as_ref())
                    && let Some(line_text) = content.lines().nth(span.line.saturating_sub(1))
                {
                    let line_num = span.line.to_string();
                    let pad = " ".repeat(line_num.len());
                    writeln!(out, " {pad} |").unwrap();
                    writeln!(out, " {line_num} | {line_text}").unwrap();
                    let col_pad = " ".repeat(span.column.saturating_sub(1));
                    let carets = "^".repeat(span.length.max(1));
                    writeln!(out, " {pad} | {col_pad}{carets}").unwrap();
                }
            } else {
                writeln!(out, "  --> {}", display_path).unwrap();
            }
        }

        if let Some(note) = &self.note {
            writeln!(out, "  = note: {note}").unwrap();
        }
        if let Some(help) = &self.help {
            writeln!(out, "  = help: {help}").unwrap();
        }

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
