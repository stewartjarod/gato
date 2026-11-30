//! Output and errors shared by every `gato` command.

use serde_json::{json, Value};

/// A failed command: a stable `code`, a message, optionally the file or field it is about, and
/// the process exit status (1 invalid, 2 usage, 3 refused, 4 not found).
#[derive(Debug, Clone, PartialEq)]
pub struct CliError {
    pub code: &'static str,
    pub message: String,
    pub path: Option<String>,
    pub exit: i32,
    /// More top-level keys for the `--json` error document (beside `error`).
    pub extra: Option<Box<serde_json::Map<String, Value>>>,
    /// The message is deliberately several lines (built with [`CliError::invalid_lines`]), so
    /// its real newlines are kept when printed. Every other message is one line: a newline in
    /// a value it quotes is escaped, never shown as a line of its own.
    pub multiline: bool,
}

impl CliError {
    fn new(code: &'static str, exit: i32, message: impl Into<String>) -> CliError {
        CliError {
            code,
            message: message.into(),
            path: None,
            exit,
            extra: None,
            multiline: false,
        }
    }

    /// The thing checked is not valid (exit 1), with a message that is several lines on purpose.
    /// Quoted values in each line must already be cleaned (see [`clean`]).
    pub fn invalid_lines(message: impl Into<String>) -> CliError {
        CliError {
            multiline: true,
            ..CliError::new("invalid", 1, message)
        }
    }

    /// Bad command line (exit 2).
    pub fn usage(message: impl Into<String>) -> CliError {
        CliError::new("usage", 2, message)
    }

    /// The thing checked or edited is not valid (exit 1).
    pub fn invalid(message: impl Into<String>) -> CliError {
        CliError::new("invalid", 1, message)
    }

    /// Refused for safety or because of a conflict (exit 3).
    pub fn refused(message: impl Into<String>) -> CliError {
        CliError::new("refused", 3, message)
    }

    /// Something asked for does not exist (exit 4).
    pub fn not_found(message: impl Into<String>) -> CliError {
        CliError::new("not-found", 4, message)
    }

    /// Name the file or field the error is about.
    pub fn at(mut self, path: impl Into<String>) -> CliError {
        self.path = Some(path.into());
        self
    }

    /// Add a top-level key to the `--json` error document (`{"error": ..., key: value}`).
    pub fn with(mut self, key: &str, value: Value) -> CliError {
        self.extra
            .get_or_insert_with(Default::default)
            .insert(key.into(), value);
        self
    }

    /// `{"error": {"code", "message", "path"?}}`, plus any keys added with [`CliError::with`].
    pub fn to_json(&self) -> Value {
        let mut e = serde_json::Map::new();
        e.insert("code".into(), json!(self.code));
        e.insert("message".into(), json!(self.message));
        if let Some(p) = &self.path {
            e.insert("path".into(), json!(p));
        }
        let mut doc = serde_json::Map::new();
        doc.insert("error".into(), Value::Object(e));
        if let Some(extra) = &self.extra {
            doc.extend(extra.as_ref().clone());
        }
        Value::Object(doc)
    }
}

/// Characters that can steer or disguise what a terminal shows, besides the C0/C1 controls and
/// DEL: bidirectional marks and overrides, zero-width and invisible separators, the BOM.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// A character [`clean`] escapes: a control character or an invisible/reordering one.
pub fn unsafe_char(c: char) -> bool {
    c.is_control() || invisible(c)
}

/// Show untrusted text safely on a terminal: control characters (other than tab) and the
/// invisible or reordering characters become visible `\u{..}` escapes, so nothing can move the
/// cursor, erase a line, set the title or clipboard, or reorder what is shown.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if (c.is_control() && c != '\t') || invisible(c) {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// [`clean`] for a message that spans lines: each line is cleaned and the real newlines stay.
pub fn clean_lines(s: &str) -> String {
    s.split('\n').map(clean).collect::<Vec<_>>().join("\n")
}

/// Serialised JSON with DEL, the C1 controls and the invisible characters written as `\uXXXX`
/// escapes (serde_json escapes only C0). They can only occur inside strings, so the document
/// decodes to the same value.
pub fn json_text(v: &Value) -> String {
    let text = v.to_string();
    if !text.chars().any(|c| c.is_control() || invisible(c)) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() || invisible(c) {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// One JSON document on stdout.
pub fn print_json(v: &Value) {
    println!("{}", json_text(v));
}

/// Report an error: a JSON object on stdout in `--json` mode, `gato: message` on stderr otherwise.
pub fn report_error(json: bool, e: &CliError) {
    if json {
        print_json(&e.to_json());
    } else {
        // Messages quote names, paths and parser errors from files gato did not write.
        let message = if e.multiline {
            clean_lines(&e.message)
        } else {
            clean(&e.message)
        };
        match &e.path {
            Some(p) => eprintln!("gato: {}: {message}", clean(p)),
            None => eprintln!("gato: {message}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_makes_control_and_invisible_characters_visible() {
        assert_eq!(clean("a\tb"), "a\tb");
        assert_eq!(clean("x\x1b[2Ky\r"), "x\\u{1b}[2Ky\\u{d}");
        assert_eq!(clean("\u{9b}\u{7f}"), "\\u{9b}\\u{7f}");
        for c in [
            '\u{202e}', '\u{61c}', '\u{200b}', '\u{200d}', '\u{2028}', '\u{2029}', '\u{feff}',
        ] {
            assert_eq!(clean(&c.to_string()), format!("\\u{{{:x}}}", c as u32));
        }
        assert_eq!(clean("caf\u{e9}"), "caf\u{e9}");
    }

    #[test]
    fn clean_lines_keeps_newlines_and_cleans_each_line() {
        assert_eq!(
            clean_lines("a\nb\x1b[2K\n\u{202e}c"),
            "a\nb\\u{1b}[2K\n\\u{202e}c"
        );
        assert_eq!(clean("a\nb"), "a\\u{a}b", "clean stays one line");
    }

    #[test]
    fn json_text_escapes_what_serde_leaves_raw_and_still_decodes_the_same() {
        let v = json!({"m": "a\u{7f}b\u{9b}c\u{202e}d\u{1b}e\u{e9}"});
        let text = json_text(&v);
        assert!(text.is_ascii() || !text.chars().any(|c| c.is_control() || invisible(c)));
        assert!(text.contains("\\u007f") && text.contains("\\u009b") && text.contains("\\u202e"));
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), v);
    }
}
