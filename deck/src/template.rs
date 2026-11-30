//! Templates, `when` expressions and shell-safe substitution for blocks.
//!
//! A template is a string with `{state.a.b}` / `{input.x}` placeholders and
//! optional filters (`{input.repo|basename}`). `{{` is a literal `{`. Missing
//! fields render as the empty string (or the `default:'…'` filter value).
//!
//! A templated command never reaches a shell. A `command.run` with a placeholder is an argv
//! command ([`render_argv`]): it is split into words like a shell would (quotes, backslash) and
//! each value is put inside its word as raw text, so it is exactly one argument whatever it
//! contains. A string that is run by `sh -c` (a command without placeholders, a shell source)
//! may only use `{{` ([`shell_line`]).
//!
//! Expressions are a tiny fixed grammar (field, comparison against a literal,
//! `and`/`or`/`not`, parentheses, truthiness): no functions, no loops.

use std::collections::BTreeMap;

use serde_json::Value;

/// The values a template or expression can read.
pub struct Scope<'a> {
    /// The block's current state (`state.*`).
    pub state: &'a Value,
    /// The control's `with` inputs (`input.*`).
    pub input: &'a BTreeMap<String, Value>,
}

impl Scope<'_> {
    /// Resolve a dotted path like `state.a.b` or `input.repo`; `None` if absent or null.
    fn lookup(&self, path: &str) -> Option<Value> {
        let mut parts = path.split('.');
        let root = parts.next()?;
        let mut cur: &Value = match root {
            "state" => self.state,
            "input" => self.input.get(parts.next()?)?,
            _ => return None,
        };
        for p in parts {
            cur = match cur {
                Value::Object(m) => m.get(p)?,
                Value::Array(a) => a.get(p.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        if cur.is_null() {
            None
        } else {
            Some(cur.clone())
        }
    }
}

// ---------------------------------------------------------------- templates

/// A parsed piece of a template.
enum Part {
    Lit(String),
    Field { path: String, filters: Vec<String> },
}

/// Split a template into literals and `{…}` placeholders. `{{` is a literal `{`.
/// An unterminated `{` is an error when `strict`, otherwise kept as literal text.
fn parse_template(tpl: &str, strict: bool) -> Result<Vec<Part>, String> {
    let chars: Vec<char> = tpl.chars().collect();
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '{' {
            if chars.get(i + 1) == Some(&'{') {
                lit.push('{');
                i += 2;
                continue;
            }
            let Some(j) = span_end(&chars, i) else {
                if strict {
                    return Err(format!("unterminated '{{' at position {i}"));
                }
                lit.extend(&chars[i..]);
                break;
            };
            let inner: String = chars[i + 1..j].iter().collect();
            if !lit.is_empty() {
                parts.push(Part::Lit(std::mem::take(&mut lit)));
            }
            let mut segs = split_unquoted(&inner, '|').into_iter();
            let path = segs.next().unwrap_or_default().trim().to_string();
            let filters: Vec<String> = segs.map(|s| s.trim().to_string()).collect();
            if strict {
                check_field(&inner, &path, &filters, i)?;
            }
            parts.push(Part::Field { path, filters });
            i = j + 1;
        } else {
            lit.push(c);
            i += 1;
        }
    }
    if !lit.is_empty() {
        parts.push(Part::Lit(lit));
    }
    Ok(parts)
}

/// The index of the `}` closing the placeholder that opens at `i`, ignoring braces inside single
/// quotes (filter arguments); `None` when it is unterminated.
fn span_end(chars: &[char], i: usize) -> Option<usize> {
    let mut j = i + 1;
    let mut quoted = false;
    while j < chars.len() && (quoted || chars[j] != '}') {
        if chars[j] == '\'' {
            quoted = !quoted;
        }
        j += 1;
    }
    (j < chars.len()).then_some(j)
}

/// Filters a placeholder may use (see [`render_str`]).
const FILTERS: &[&str] = &["basename", "upper", "lower", "round", "pct", "default"];

/// A placeholder must read `state` (`state.a.b`) or an input (`input.x…`) and use only known
/// filters; anything else (`${HOME}`, `{ cmd; }`, `{}`) is almost always a brace meant literally.
fn check_field(inner: &str, path: &str, filters: &[String], at: usize) -> Result<(), String> {
    let segs: Vec<&str> = path.split('.').collect();
    let known = match segs[0] {
        "state" => segs[1..].iter().all(|s| !s.is_empty()),
        "input" => segs.len() > 1 && segs[1..].iter().all(|s| !s.is_empty()),
        _ => false,
    };
    if !known {
        return Err(format!(
            "unknown placeholder '{{{inner}}}' at position {at}: placeholders read state.… or input.…; use {{{{ for a literal brace"
        ));
    }
    for f in filters {
        let name = f.split_once(':').map_or(f.as_str(), |(n, _)| n).trim();
        if !FILTERS.contains(&name) {
            return Err(format!(
                "unknown filter '{name}' at position {at} (use {}); use {{{{ for a literal brace",
                FILTERS.join(", ")
            ));
        }
    }
    Ok(())
}

/// Split on `sep` outside single quotes.
fn split_unquoted(s: &str, sep: char) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    for c in s.chars() {
        if c == '\'' {
            quoted = !quoted;
        }
        if c == sep && !quoted {
            out.push(String::new());
        } else {
            out.last_mut().unwrap().push(c);
        }
    }
    out
}

fn number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.as_f64().map(number_text).unwrap_or_else(|| n.to_string()),
        other => other.to_string(),
    }
}

/// Strip optional surrounding single quotes from a filter argument.
fn unquote(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix('\'')
        .and_then(|r| r.strip_suffix('\''))
        .unwrap_or(s)
}

/// Resolve a placeholder and run its filters. Unknown filters are ignored.
fn render_field(path: &str, filters: &[String], scope: &Scope) -> String {
    let mut text = scope.lookup(path).map(|v| value_text(&v));
    for f in filters {
        let (name, arg) = match f.split_once(':') {
            Some((n, a)) => (n.trim(), Some(a)),
            None => (f.trim(), None),
        };
        text = match (name, text) {
            ("default", t) => match t {
                Some(s) if !s.is_empty() => Some(s),
                _ => Some(unquote(arg.unwrap_or("")).to_string()),
            },
            (_, None) => None,
            ("basename", Some(s)) => Some(
                s.trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_string(),
            ),
            ("upper", Some(s)) => Some(s.to_uppercase()),
            ("lower", Some(s)) => Some(s.to_lowercase()),
            // Numeric filters leave non-numbers untouched.
            ("round", Some(s)) => Some(match s.trim().parse::<f64>() {
                Ok(n) => number_text(n.round()),
                Err(_) => s,
            }),
            // Percentage on a 0-100 scale: rounded and clamped, without the `%` sign.
            ("pct", Some(s)) => Some(match s.trim().parse::<f64>() {
                Ok(n) => number_text(n.round().clamp(0.0, 100.0)),
                Err(_) => s,
            }),
            (_, t) => t,
        };
    }
    text.unwrap_or_default()
}

/// Render a template to plain text.
///
/// Filters: `basename`, `upper`, `lower`, `round`, `default:'x'`, and `pct`
/// (rounds a 0-100 value and clamps it to 0..=100, without a `%` sign).
pub fn render_str(tpl: &str, scope: &Scope) -> String {
    let mut out = String::new();
    for p in parse_template(tpl, false).unwrap_or_default() {
        match p {
            Part::Lit(s) => out.push_str(&s),
            Part::Field { path, filters } => out.push_str(&render_field(&path, &filters, scope)),
        }
    }
    out
}

/// The field path of every placeholder (`input.name`, `state.a.b`), in order. Fails like
/// [`check_template`].
pub fn placeholder_paths(tpl: &str) -> Result<Vec<String>, String> {
    Ok(parse_template(tpl, true)?
        .into_iter()
        .filter_map(|p| match p {
            Part::Field { path, .. } => Some(path),
            Part::Lit(_) => None,
        })
        .collect())
}

/// A template rendered part by part: `(None, text)` for literal text, `(Some(path), text)` for
/// a placeholder and what it rendered to. Fails like [`check_template`].
pub fn render_parts(tpl: &str, scope: &Scope) -> Result<Vec<(Option<String>, String)>, String> {
    Ok(parse_template(tpl, true)?
        .into_iter()
        .map(|p| match p {
            Part::Lit(s) => (None, s),
            Part::Field { path, filters } => {
                let text = render_field(&path, &filters, scope);
                (Some(path), text)
            }
        })
        .collect())
}

/// Whether a template has a `{…}` placeholder (`{{` does not count). Fails like
/// [`check_template`].
pub fn has_placeholder(tpl: &str) -> Result<bool, String> {
    Ok(parse_template(tpl, true)?
        .iter()
        .any(|p| matches!(p, Part::Field { .. })))
}

/// Why a string run by a shell cannot have a placeholder.
pub const SHELL_LINE: &str = "a line run by a shell cannot use {…} values: run a script and pass the values as arguments (write {{ for a literal brace)";

pub const NUL_BYTE: &str = "a command cannot contain a NUL byte";
pub const VALUE_NUL: &str = "a {…} value contains a NUL byte, which a command cannot take";
pub const BLANK_PROGRAM: &str = "the program name can't be blank";

fn no_nul(tpl: &str) -> Result<(), String> {
    if tpl.contains('\0') {
        return Err(NUL_BYTE.into());
    }
    Ok(())
}

/// Blank program name: only whitespace. An explicit set, so the editor (`DeckModel.js`) agrees
/// on every character: ASCII blanks, line breaks, U+00A0 and the Unicode space separators.
fn is_blank(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// Check a string that is run by `sh -c`: placeholders well formed, and none used.
pub fn check_shell_line(tpl: &str) -> Result<(), String> {
    no_nul(tpl)?;
    if has_placeholder(tpl)? {
        return Err(SHELL_LINE.into());
    }
    Ok(())
}

/// The text of a string run by `sh -c`, with `{{` as `{`. Fails if it has a placeholder.
pub fn shell_line(tpl: &str) -> Result<String, String> {
    let mut out = String::new();
    for p in parse_template(tpl, true)? {
        match p {
            Part::Lit(s) => out.push_str(&s),
            Part::Field { .. } => return Err(SHELL_LINE.into()),
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ argv commands

/// The rule every argv-command metacharacter error ends with.
pub const NO_SHELL: &str = "commands that use {…} values run without a shell: move pipes, redirects and variables into a script and pass values as arguments";

/// Why argv[0] cannot be templated.
pub const VALUE_PROGRAM: &str = "a {…} value cannot choose the program";

/// Characters a shell would treat specially; unquoted in an argv command they are an error so
/// that nobody expects a pipe, a redirect or a variable to work.
const METACHARS: &[char] = &[
    '|', '&', ';', '<', '>', '(', ')', '$', '`', '*', '?', '[', ']', '{', '}', '~', '#',
];

/// A template character (`brace`: it came from `{{`) or a placeholder, at its position.
enum Atom {
    Char(char, bool),
    Field(Part),
}

/// Split a template into characters and placeholders (strict, like [`check_template`]).
fn atoms(tpl: &str) -> Result<Vec<(usize, Atom)>, String> {
    let chars: Vec<char> = tpl.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '{' {
            out.push((i, Atom::Char(chars[i], false)));
            i += 1;
        } else if chars.get(i + 1) == Some(&'{') {
            out.push((i, Atom::Char('{', true)));
            i += 2;
        } else {
            let j =
                span_end(&chars, i).ok_or_else(|| format!("unterminated '{{' at position {i}"))?;
            let inner: String = chars[i + 1..j].iter().collect();
            let mut segs = split_unquoted(&inner, '|').into_iter();
            let path = segs.next().unwrap_or_default().trim().to_string();
            let filters: Vec<String> = segs.map(|s| s.trim().to_string()).collect();
            check_field(&inner, &path, &filters, i)?;
            out.push((i, Atom::Field(Part::Field { path, filters })));
            i = j + 1;
        }
    }
    Ok(out)
}

/// A word of an argv command: literal text and placeholders.
type Word = Vec<Part>;

fn push_char(word: &mut Option<Word>, c: char) {
    let w = word.get_or_insert_with(Vec::new);
    match w.last_mut() {
        Some(Part::Lit(s)) => s.push(c),
        _ => w.push(Part::Lit(c.to_string())),
    }
}

fn push_field(word: &mut Option<Word>, p: &Part) {
    let p = match p {
        Part::Field { path, filters } => Part::Field {
            path: path.clone(),
            filters: filters.clone(),
        },
        Part::Lit(s) => Part::Lit(s.clone()),
    };
    word.get_or_insert_with(Vec::new).push(p);
}

fn line_break(at: usize, c: char) -> Result<(), String> {
    if c == '\n' || c == '\r' {
        return Err(format!("line break at position {at}: {NO_SHELL}"));
    }
    Ok(())
}

/// Split an argv command into words with shell-words rules: blanks split words; single quotes
/// are literal; double quotes allow only `\"` and `\\` (a `$` or backtick in them is an error,
/// since nothing expands); a backslash outside quotes takes the next character literally.
/// Placeholders sit inside words wherever they appear. Errors: an unquoted metacharacter or any
/// line break, an unterminated quote, a trailing backslash, a placeholder in argv[0], an empty
/// argv[0]. Positions count characters, like the editor.
fn parse_argv(tpl: &str) -> Result<Vec<Word>, String> {
    no_nul(tpl)?;
    #[derive(Clone, Copy)]
    enum Quote {
        Single(usize),
        Double(usize),
    }
    let atoms = atoms(tpl)?;
    let mut words: Vec<Word> = Vec::new();
    let mut word: Option<Word> = None;
    let mut quote: Option<Quote> = None;
    let mut k = 0;
    while k < atoms.len() {
        let (at, atom) = &atoms[k];
        let at = *at;
        k += 1;
        let (c, brace) = match atom {
            Atom::Field(p) => {
                push_field(&mut word, p);
                continue;
            }
            Atom::Char(c, brace) => (*c, *brace),
        };
        line_break(at, c)?;
        if brace {
            push_char(&mut word, '{');
            continue;
        }
        match quote {
            Some(Quote::Single(_)) => match c {
                '\'' => quote = None,
                _ => push_char(&mut word, c),
            },
            Some(Quote::Double(_)) => match c {
                '"' => quote = None,
                '\\' => match atoms.get(k) {
                    Some((_, Atom::Char(n @ ('"' | '\\'), false))) => {
                        push_char(&mut word, *n);
                        k += 1;
                    }
                    _ => push_char(&mut word, '\\'),
                },
                '$' | '`' => {
                    return Err(format!(
                        "'{c}' inside double quotes at position {at}: nothing expands without a shell; use single quotes for a literal '{c}'"
                    ))
                }
                _ => push_char(&mut word, c),
            },
            None => match c {
                ' ' | '\t' => words.extend(word.take()),
                '\'' => {
                    quote = Some(Quote::Single(at));
                    word.get_or_insert_with(Vec::new);
                }
                '"' => {
                    quote = Some(Quote::Double(at));
                    word.get_or_insert_with(Vec::new);
                }
                '\\' => {
                    match atoms.get(k) {
                        None => return Err(format!("trailing backslash at position {at}")),
                        Some((_, Atom::Field(p))) => push_field(&mut word, p),
                        Some((n_at, Atom::Char(n, _))) => {
                            line_break(*n_at, *n)?;
                            push_char(&mut word, *n);
                        }
                    }
                    k += 1;
                }
                c if METACHARS.contains(&c) => {
                    return Err(format!("'{c}' at position {at}: {NO_SHELL}"))
                }
                _ => push_char(&mut word, c),
            },
        }
    }
    match quote {
        Some(Quote::Single(at)) => {
            return Err(format!("unterminated single quote at position {at}"))
        }
        Some(Quote::Double(at)) => {
            return Err(format!("unterminated double quote at position {at}"))
        }
        None => {}
    }
    words.extend(word);
    let program = words.first().map(Vec::as_slice).unwrap_or_default();
    if program.iter().any(|p| matches!(p, Part::Field { .. })) {
        return Err(VALUE_PROGRAM.into());
    }
    let name: String = program
        .iter()
        .filter_map(|p| match p {
            Part::Lit(s) => Some(s.as_str()),
            Part::Field { .. } => None,
        })
        .collect();
    if name.chars().all(is_blank) {
        return Err(BLANK_PROGRAM.into());
    }
    Ok(words)
}

/// Check a v2 `command.run`: with a placeholder it must be a valid argv command (see
/// [`render_argv`]); without one it is a shell line and only needs well-formed braces.
pub fn check_command(run: &str) -> Result<(), String> {
    no_nul(run)?;
    if has_placeholder(run)? {
        parse_argv(run)?;
    }
    Ok(())
}

/// Render an argv command: each word becomes one argument, with every value inside it as raw
/// text (no quoting, no splitting, no expansion).
pub fn render_argv(run: &str, scope: &Scope) -> Result<Vec<String>, String> {
    parse_argv(run)?
        .into_iter()
        .map(|word| {
            let text: String = word
                .iter()
                .map(|p| match p {
                    Part::Lit(s) => s.clone(),
                    Part::Field { path, filters } => render_field(path, filters, scope),
                })
                .collect();
            if text.contains('\0') {
                return Err(VALUE_NUL.to_string());
            }
            Ok(text)
        })
        .collect()
}

// -------------------------------------------------------------- expressions

/// Comparison operators.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// A parsed `when` expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// A field (`state.v`), true when truthy.
    Field(String),
    /// A literal, true when truthy.
    Lit(Value),
    /// `field OP literal`.
    Cmp {
        field: String,
        op: Op,
        lit: Value,
    },
    /// `field OP field`: numbers (or numeric strings) on both sides compare as numbers, other
    /// values as text; null or missing ones only by `==`/`!=`.
    CmpFields {
        lhs: String,
        op: Op,
        rhs: String,
    },
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Num(f64),
    Str(String),
    Op(Op),
    LParen,
    RParen,
}

fn tokenize(s: &str) -> Result<Vec<(usize, Tok)>, String> {
    let chars: Vec<char> = s.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let start = i;
        let next = chars.get(i + 1).copied();
        match c {
            c if c.is_whitespace() => i += 1,
            '(' => {
                toks.push((start, Tok::LParen));
                i += 1;
            }
            ')' => {
                toks.push((start, Tok::RParen));
                i += 1;
            }
            '=' if next == Some('=') => {
                toks.push((start, Tok::Op(Op::Eq)));
                i += 2;
            }
            '!' if next == Some('=') => {
                toks.push((start, Tok::Op(Op::Ne)));
                i += 2;
            }
            '<' | '>' => {
                let eq = next == Some('=');
                let op = match (c, eq) {
                    ('<', false) => Op::Lt,
                    ('<', true) => Op::Le,
                    (_, false) => Op::Gt,
                    (_, true) => Op::Ge,
                };
                toks.push((start, Tok::Op(op)));
                i += if eq { 2 } else { 1 };
            }
            '\'' => {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != '\'' {
                    j += 1;
                }
                if j >= chars.len() {
                    return Err(format!("unterminated string at position {start}"));
                }
                toks.push((start, Tok::Str(chars[i + 1..j].iter().collect())));
                i = j + 1;
            }
            c if c.is_ascii_digit() || (c == '-' && next.is_some_and(|n| n.is_ascii_digit())) => {
                let mut j = i + 1;
                while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '.') {
                    j += 1;
                }
                let text: String = chars[i..j].iter().collect();
                let n = text
                    .parse::<f64>()
                    .map_err(|_| format!("bad number '{text}' at position {start}"))?;
                toks.push((start, Tok::Num(n)));
                i = j;
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let mut j = i + 1;
                while j < chars.len()
                    && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '.' | '-'))
                {
                    j += 1;
                }
                toks.push((start, Tok::Ident(chars[i..j].iter().collect())));
                i = j;
            }
            other => return Err(format!("unexpected '{other}' at position {start}")),
        }
    }
    Ok(toks)
}

/// Longest accepted expression, in bytes.
const MAX_EXPR_LEN: usize = 1024;
/// Deepest accepted nesting of parentheses and `not`.
const MAX_EXPR_DEPTH: usize = 32;

struct Parser {
    depth: usize,
    toks: Vec<(usize, Tok)>,
    pos: usize,
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|(_, t)| t)
    }

    fn here(&self) -> usize {
        self.toks.get(self.pos).map(|(p, _)| *p).unwrap_or(self.end)
    }

    fn keyword(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(w)) if w == kw)
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut e = self.and()?;
        while self.keyword("or") {
            self.pos += 1;
            e = Expr::Or(Box::new(e), Box::new(self.and()?));
        }
        Ok(e)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut e = self.not()?;
        while self.keyword("and") {
            self.pos += 1;
            e = Expr::And(Box::new(e), Box::new(self.not()?));
        }
        Ok(e)
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_EXPR_DEPTH {
            return Err(format!("nested too deeply at position {}", self.here()));
        }
        Ok(())
    }

    fn not(&mut self) -> Result<Expr, String> {
        if self.keyword("not") {
            self.pos += 1;
            self.enter()?;
            let inner = self.not()?;
            self.depth -= 1;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.cmp()
    }

    fn literal(&mut self) -> Result<Value, String> {
        let at = self.here();
        let v = match self.peek() {
            Some(Tok::Num(n)) => serde_json::Number::from_f64(*n).map(Value::Number),
            Some(Tok::Str(s)) => Some(Value::String(s.clone())),
            Some(Tok::Ident(w)) if w == "true" => Some(Value::Bool(true)),
            Some(Tok::Ident(w)) if w == "false" => Some(Value::Bool(false)),
            Some(Tok::Ident(w)) if w == "null" => Some(Value::Null),
            _ => None,
        };
        match v {
            Some(v) => {
                self.pos += 1;
                Ok(v)
            }
            None => Err(format!("expected a literal or field at position {at}")),
        }
    }

    fn cmp(&mut self) -> Result<Expr, String> {
        let at = self.here();
        match self.peek().cloned() {
            Some(Tok::LParen) => {
                self.pos += 1;
                self.enter()?;
                let e = self.or()?;
                self.depth -= 1;
                if self.peek() != Some(&Tok::RParen) {
                    return Err(format!("expected ')' at position {}", self.here()));
                }
                self.pos += 1;
                Ok(e)
            }
            Some(Tok::Ident(w)) if matches!(w.as_str(), "true" | "false" | "null") => {
                Ok(Expr::Lit(self.literal()?))
            }
            Some(Tok::Ident(w)) if !matches!(w.as_str(), "and" | "or" | "not") => {
                self.pos += 1;
                if let Some(Tok::Op(op)) = self.peek().cloned() {
                    self.pos += 1;
                    match self.peek().cloned() {
                        // Only `state.*` / `input.*` on the right: a bare word there is an
                        // unquoted string (a typo), refused as before.
                        Some(Tok::Ident(rhs))
                            if rhs.starts_with("state.") || rhs.starts_with("input.") =>
                        {
                            self.pos += 1;
                            Ok(Expr::CmpFields { lhs: w, op, rhs })
                        }
                        _ => {
                            let lit = self.literal()?;
                            Ok(Expr::Cmp { field: w, op, lit })
                        }
                    }
                } else {
                    Ok(Expr::Field(w))
                }
            }
            Some(Tok::Num(_)) | Some(Tok::Str(_)) => Ok(Expr::Lit(self.literal()?)),
            _ => Err(format!("expected a field or value at position {at}")),
        }
    }
}

/// Parse a `when` expression. Errors name the character position.
pub fn parse_expr(s: &str) -> Result<Expr, String> {
    if s.len() > MAX_EXPR_LEN {
        return Err(format!("expression longer than {MAX_EXPR_LEN} bytes"));
    }
    let toks = tokenize(s)?;
    let mut p = Parser {
        depth: 0,
        toks,
        pos: 0,
        end: s.chars().count(),
    };
    let e = p.or()?;
    if p.pos < p.toks.len() {
        return Err(format!("unexpected input at position {}", p.here()));
    }
    Ok(e)
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn compare(lhs: Option<Value>, op: Op, rhs: &Value) -> bool {
    let lhs = lhs.unwrap_or(Value::Null);
    let ord = match (&lhs, rhs) {
        (Value::Number(a), Value::Number(b)) => a.as_f64().partial_cmp(&b.as_f64()),
        (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
        _ => None,
    };
    match op {
        Op::Eq => lhs == *rhs || ord == Some(std::cmp::Ordering::Equal),
        Op::Ne => !(lhs == *rhs || ord == Some(std::cmp::Ordering::Equal)),
        Op::Lt => ord == Some(std::cmp::Ordering::Less),
        Op::Le => matches!(
            ord,
            Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
        ),
        Op::Gt => ord == Some(std::cmp::Ordering::Greater),
        Op::Ge => matches!(
            ord,
            Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
        ),
    }
}

/// A number, or a string that reads as a finite number.
fn numeric(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

/// A scalar as text for comparing (`null`, lists and objects have none).
fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `field OP field`. Both numeric: as numbers; both scalars: as text; anything else (null,
/// missing, lists, objects) is only equal to an identical value and has no order.
fn compare_fields(lhs: Option<Value>, op: Op, rhs: Option<Value>) -> bool {
    use std::cmp::Ordering;
    let (lhs, rhs) = (lhs.unwrap_or(Value::Null), rhs.unwrap_or(Value::Null));
    let ord = match (numeric(&lhs), numeric(&rhs)) {
        (Some(a), Some(b)) => a.partial_cmp(&b),
        _ => match (scalar_text(&lhs), scalar_text(&rhs)) {
            (Some(a), Some(b)) => Some(a.cmp(&b)),
            _ => None,
        },
    };
    let eq = ord == Some(Ordering::Equal) || (ord.is_none() && lhs == rhs);
    match op {
        Op::Eq => eq,
        Op::Ne => !eq,
        Op::Lt => ord == Some(Ordering::Less),
        Op::Le => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
        Op::Gt => ord == Some(Ordering::Greater),
        Op::Ge => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
    }
}

/// Evaluate an expression. Missing fields are falsy and fail every ordering
/// comparison (`==` against `null` is true for a missing field).
pub fn eval(e: &Expr, scope: &Scope) -> bool {
    match e {
        Expr::Field(p) => truthy(scope.lookup(p).as_ref()),
        Expr::Lit(v) => truthy(Some(v)),
        Expr::Cmp { field, op, lit } => compare(scope.lookup(field), *op, lit),
        Expr::CmpFields { lhs, op, rhs } => {
            compare_fields(scope.lookup(lhs), *op, scope.lookup(rhs))
        }
        Expr::Not(x) => !eval(x, scope),
        Expr::And(a, b) => eval(a, scope) && eval(b, scope),
        Expr::Or(a, b) => eval(a, scope) || eval(b, scope),
    }
}

// -------------------------------------------------------------------- slots

/// One render slot: a fixed value, a template string, or a `when` list.
#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    Fixed(Value),
    Template(String),
    When {
        arms: Vec<(Expr, Value)>,
        otherwise: Option<Value>,
    },
}

/// Parse a slot: a string containing `{` is a template, an object with a
/// `when` list (`{"when":[{"if":…,"then":…}],"else":…}`) is a `When`, anything
/// else is fixed.
pub fn parse_slot(v: &Value) -> Result<Slot, String> {
    match v {
        Value::String(s) if s.contains('{') => {
            parse_template(s, true)?;
            Ok(Slot::Template(s.clone()))
        }
        Value::Object(m) if m.contains_key("when") => {
            let list = m["when"]
                .as_array()
                .ok_or("`when` must be a list of {if, then} arms")?;
            let mut arms = Vec::new();
            for (i, arm) in list.iter().enumerate() {
                let cond = arm
                    .get("if")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("when[{i}] needs a string `if`"))?;
                let then = arm
                    .get("then")
                    .ok_or_else(|| format!("when[{i}] needs a `then`"))?;
                check_value_template(then).map_err(|e| format!("when[{i}].then: {e}"))?;
                let expr = parse_expr(cond).map_err(|e| format!("when[{i}].if: {e}"))?;
                arms.push((expr, then.clone()));
            }
            if let Some(otherwise) = m.get("else") {
                check_value_template(otherwise).map_err(|e| format!("else: {e}"))?;
            }
            Ok(Slot::When {
                arms,
                otherwise: m.get("else").cloned(),
            })
        }
        other => Ok(Slot::Fixed(other.clone())),
    }
}

/// Check a value that is rendered as a template when it is a string with a `{` (see [`resolve`]).
fn check_value_template(v: &Value) -> Result<(), String> {
    match v {
        Value::String(s) if s.contains('{') => check_template(s),
        _ => Ok(()),
    }
}

/// Check a plain-text template: placeholders terminated, known roots and filters.
pub fn check_template(tpl: &str) -> Result<(), String> {
    parse_template(tpl, true).map(|_| ())
}

/// Resolve a value that may itself be a template string.
fn resolve(v: &Value, scope: &Scope) -> Value {
    match v {
        Value::String(s) if s.contains('{') => Value::String(render_str(s, scope)),
        other => other.clone(),
    }
}

/// Evaluate a slot; `None` when a `When` has no matching arm and no `else`.
pub fn eval_slot(s: &Slot, scope: &Scope) -> Option<Value> {
    match s {
        Slot::Fixed(v) => Some(v.clone()),
        Slot::Template(t) => Some(Value::String(render_str(t, scope))),
        Slot::When { arms, otherwise } => arms
            .iter()
            .find(|(e, _)| eval(e, scope))
            .map(|(_, v)| v)
            .or(otherwise.as_ref())
            .map(|v| resolve(v, scope)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{run_bounded, ACTION_TIMEOUT};
    use serde_json::json;
    use std::process::Command;

    fn inputs(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn templates_fill_state_and_input() {
        let state = json!({"v": 41.6});
        let input = inputs(&[("repo", json!("acme/widgets"))]);
        let s = Scope {
            state: &state,
            input: &input,
        };
        assert_eq!(render_str("{input.repo|basename}", &s), "widgets");
        assert_eq!(render_str("{state.v|round}%", &s), "42%");
        assert_eq!(render_str("a{state.nope}b", &s), "ab");
        assert_eq!(render_str("{state.x|default:'—'}", &s), "—");
        assert_eq!(render_str("{input.repo|basename|upper}", &s), "WIDGETS");
        assert_eq!(render_str("{state.v|pct}", &s), "42");
    }

    #[test]
    fn double_brace_is_a_literal_brace() {
        let state = json!({"v": 1});
        let input = BTreeMap::new();
        let s = Scope {
            state: &state,
            input: &input,
        };
        assert_eq!(render_str("{{state.v}", &s), "{state.v}");
        assert_eq!(
            render_str("awk '{{print $1}' {state.v}", &s),
            "awk '{print $1}' 1"
        );
        assert_eq!(shell_line("echo {{x}").unwrap(), "echo {x}");
        assert_eq!(shell_line("awk '{{print $1}'").unwrap(), "awk '{print $1}'");
        assert_eq!(
            render_argv("printf '{{%s}' {state.v}", &s).unwrap(),
            ["printf", "{%s}", "1"]
        );
    }

    #[test]
    fn shell_lines_refuse_placeholders() {
        for tpl in [
            "echo {input.x}",
            "printf '%s' {state.v} | wc -c",
            "'{input.x}'",
        ] {
            assert_eq!(check_shell_line(tpl).unwrap_err(), SHELL_LINE, "{tpl}");
            assert_eq!(shell_line(tpl).unwrap_err(), SHELL_LINE, "{tpl}");
        }
        assert!(check_shell_line("echo {{x} | wc -c; date").is_ok());
        // A malformed brace says how to write a literal one.
        assert!(check_shell_line("awk '{print $1}'")
            .unwrap_err()
            .contains("use {{ for a literal brace"));
    }

    #[test]
    fn argv_values_are_one_argument_and_never_run() {
        let state = json!({});
        for value in [
            "'; rm -rf ~; '",
            "$(id)",
            "`id`",
            "a b\nc",
            "",
            "-n",
            "x[$(id)]",
        ] {
            let input = inputs(&[("x", json!(value))]);
            let s = Scope {
                state: &state,
                input: &input,
            };
            let argv = render_argv("printf '%s|' {input.x} 'v={input.x}'", &s).unwrap();
            assert_eq!(argv, ["printf", "%s|", value, &format!("v={value}")]);
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..]);
            let out = run_bounded(&mut cmd, ACTION_TIMEOUT, true).unwrap();
            assert_eq!(out.stdout, format!("{value}|v={value}|"), "{value:?}");
        }
    }

    #[test]
    fn nul_bytes_are_refused_in_templates_and_values() {
        assert_eq!(check_command("echo a\0b {input.x}").unwrap_err(), NUL_BYTE);
        assert_eq!(check_command("echo a\0b").unwrap_err(), NUL_BYTE);
        assert_eq!(check_shell_line("echo a\0b").unwrap_err(), NUL_BYTE);
        let state = serde_json::json!({"x": "a\0b"});
        let input = BTreeMap::new();
        let s = Scope {
            state: &state,
            input: &input,
        };
        let err = render_argv("echo {state.x}", &s).unwrap_err();
        assert_eq!(err, VALUE_NUL);
        let err = render_argv("echo x{state.x|upper}y", &s).unwrap_err();
        assert_eq!(err, VALUE_NUL);
    }

    #[test]
    fn argv_words_follow_shell_words_rules() {
        let state = json!({"n": 3});
        let input = inputs(&[("x", json!("a b")), ("e", json!(""))]);
        let s = Scope {
            state: &state,
            input: &input,
        };
        let argv = |run: &str| render_argv(run, &s).unwrap();
        assert_eq!(argv("echo {input.x}"), ["echo", "a b"]);
        assert_eq!(argv("echo\t {input.e}  x"), ["echo", "", "x"]);
        assert_eq!(argv("echo '' {state.n}"), ["echo", "", "3"]);
        assert_eq!(
            argv("echo 'N: {state.n} $HOME *'"),
            ["echo", "N: 3 $HOME *"]
        );
        assert_eq!(
            argv(r#"echo "say \"{input.x}\" \\ \n""#),
            ["echo", r#"say "a b" \ \n"#]
        );
        assert_eq!(argv(r"echo a\ b\|c {state.n}"), ["echo", "a b|c", "3"]);
        assert_eq!(argv(r"echo \{input.x}"), ["echo", "a b"]);
        assert_eq!(argv("echo x{state.n}y=z"), ["echo", "x3y=z"]);
        assert_eq!(
            argv("echo {input.a|default:'x y'} {input.e|default:'-'}"),
            ["echo", "x y", "-"]
        );
        // The errors, in the order they appear.
        let err = |run: &str| check_command(run).unwrap_err();
        assert_eq!(
            err("echo {input.x} | wc"),
            format!("'|' at position 15: {NO_SHELL}")
        );
        assert_eq!(err("{input.x} --flag"), VALUE_PROGRAM);
        assert_eq!(err("./bin/{input.x}"), VALUE_PROGRAM);
        assert_eq!(err("'' {input.x}"), BLANK_PROGRAM);
        assert_eq!(err("\" \" {input.x}"), BLANK_PROGRAM);
        assert_eq!(
            err("echo 'a {input.x}"),
            "unterminated single quote at position 5"
        );
        assert_eq!(
            err("echo \"a {input.x}"),
            "unterminated double quote at position 5"
        );
        assert!(
            err("echo \"$HOME\" {input.x}").starts_with("'$' inside double quotes at position 6")
        );
        assert_eq!(
            err("echo {input.x} \\"),
            "trailing backslash at position 15"
        );
        assert!(err("echo {input.x}\\\nid").starts_with("line break at position 15"));
        assert!(err("echo {input.a|default:'} {input.b}").starts_with("unterminated '{'"));
        // No placeholder: a shell line, checked only for braces.
        assert!(check_command("echo $HOME | wc -c > /dev/null").is_ok());
        assert!(check_command("echo ${HOME}").is_err());
    }

    #[test]
    fn unknown_placeholder_roots_and_filters_are_rejected() {
        for tpl in [
            "echo ${HOME}",
            "{ sleep 1; x; } &",
            "find . -exec rm {} \\;",
            "echo {input}",
            "echo {env.PATH}",
            "echo {state..x}",
        ] {
            let err = check_command(tpl).expect_err(tpl);
            assert!(err.contains("use {{ for a literal brace"), "{tpl}: {err}");
        }
        let err = check_command("echo {input.x|bogus}").unwrap_err();
        assert!(err.contains("unknown filter 'bogus'"), "{err}");
        assert!(err.contains("use {{ for a literal brace"), "{err}");
        for tpl in [
            "echo {state}",
            "echo {state.a.b} {input.x|basename|upper}",
            "echo {input.x|default:'-'|lower|round|pct}",
            "echo $${{HOME}",
        ] {
            assert!(check_command(tpl).is_ok(), "{tpl}");
        }
        // Render slots, including `when` results, get the same check.
        assert!(parse_slot(&json!("{nope.x}")).is_err());
        assert!(parse_slot(&json!("{state.v|shout}")).is_err());
        let err = parse_slot(&json!({"when": [{"if": "state.a", "then": "{HOME}"}]})).unwrap_err();
        assert!(
            err.contains("when[0].then") && err.contains("literal brace"),
            "{err}"
        );
        assert!(parse_slot(&json!({"when": [], "else": "x {state.a|nope}"})).is_err());
        assert!(parse_slot(
            &json!({"when": [{"if": "state.a", "then": "{state.a}"}], "else": "{{x}"})
        )
        .is_ok());
    }

    #[test]
    fn unterminated_brace_is_an_error_for_commands_and_slots() {
        assert!(check_command("echo {input.x").is_err());
        assert!(check_shell_line("echo {input.x").is_err());
        assert!(parse_slot(&json!("a {state.x")).is_err());
    }

    #[test]
    fn huge_or_deep_expressions_are_errors_not_crashes() {
        let state = json!({"a": 1});
        let input = BTreeMap::new();
        let s = Scope {
            state: &state,
            input: &input,
        };
        // A chain at the length cap parses, evaluates and drops fine.
        let mut chain = String::from("state.a");
        while chain.len() + 12 <= 1024 {
            chain.push_str(" and state.a");
        }
        let e = parse_expr(&chain).unwrap();
        assert!(eval(&e, &s));
        drop(e);
        assert!(parse_expr(&format!("{chain} and state.a and state.a")).is_err());
        let deep = format!("{}state.a{}", "(".repeat(40), ")".repeat(40));
        assert!(parse_expr(&deep).unwrap_err().contains("deeply"));
        let nots = format!("{}state.a", "not ".repeat(40));
        assert!(parse_expr(&nots).unwrap_err().contains("deeply"));
        let ok = format!("{}state.a{}", "(".repeat(30), ")".repeat(30));
        assert!(eval(&parse_expr(&ok).unwrap(), &s));
        assert!(parse_expr(&"(".repeat(5000)).is_err());
    }

    #[test]
    fn when_expressions() {
        let state = json!({"status": "failure", "v": 90, "muted": false});
        let input = BTreeMap::new();
        let s = Scope {
            state: &state,
            input: &input,
        };
        let t = |src: &str| eval(&parse_expr(src).unwrap(), &s);
        assert!(t("state.status == 'failure'"));
        assert!(!t("state.status != 'failure'"));
        assert!(t("state.v > 80 and not state.muted"));
        assert!(!t("state.v > 95 or state.muted"));
        assert!(t("(state.v >= 90 or state.muted) and state.status"));
        assert!(!t("state.missing"));
        assert!(!t("state.missing > 1"));
        assert!(t("state.missing == null"));
        assert!(!t("state.muted"));
        let err = parse_expr("state.v >").unwrap_err();
        assert!(err.contains("position 9"), "{err}");
        assert!(parse_expr("state.v == 1 )").is_err());
        assert!(parse_expr("state.v == 'x").is_err());
    }

    /// Field-vs-literal verdicts as they were before field-vs-field comparisons existed.
    #[test]
    fn field_vs_literal_results_are_pinned() {
        let state = json!({"n": 3, "s": "10", "t": "abc", "b": true, "z": null, "f": 2.5});
        let input: BTreeMap<String, Value> = [("n".to_string(), json!("3"))].into();
        let s = Scope {
            state: &state,
            input: &input,
        };
        let t = |src: &str| eval(&parse_expr(src).unwrap(), &s);
        let cases = [
            ("state.n == 3", true),
            ("state.n == 3.0", true),
            ("state.n != 3", false),
            ("state.n < 4", true),
            ("state.n >= 3", true),
            ("state.n > 3", false),
            ("state.n == '3'", false),
            ("state.n < '4'", false),
            ("state.s == 10", false),
            ("state.s > 9", false),
            ("state.s == '10'", true),
            ("state.s < '9'", true),
            ("state.t > 'abb'", true),
            ("state.t <= 'abc'", true),
            ("state.b == true", true),
            ("state.b != false", true),
            ("state.b > 0", false),
            ("state.z == null", true),
            ("state.z != null", false),
            ("state.z < 1", false),
            ("state.missing == null", true),
            ("state.missing != 0", true),
            ("state.f > 2", true),
            ("state.f == -2.5", false),
            ("input.n == '3'", true),
            ("input.n == 3", false),
            ("input.n", true),
        ];
        for (src, want) in cases {
            assert_eq!(t(src), want, "{src}");
        }
    }

    /// The shared parse verdicts (tests/fixtures/deck-v2/expr-cases.json, also run by
    /// tests/deck.test.js against DeckModel.js).
    #[test]
    fn expression_parse_verdicts_match_the_shared_table() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/deck-v2/expr-cases.json");
        let table: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        for c in table["cases"].as_array().unwrap() {
            let src = c["expr"].as_str().unwrap();
            let got = parse_expr(src).err();
            assert_eq!(got.as_deref(), c["expect"].as_str(), "{src}");
        }
    }

    /// Expressions the grammar refused before field-vs-field comparisons still fail to parse
    /// (an unquoted string on the right is a typo, not a field).
    #[test]
    fn previously_invalid_expressions_stay_invalid() {
        for src in [
            "state.status == success",
            "state.a == ",
            "state.a == (state.b)",
            "state.a == and",
            "state.a == muted or state.b",
            "3 == state.a",
            "state.a == 'x",
            "state.a state.b",
        ] {
            assert!(parse_expr(src).is_err(), "{src}");
        }
    }

    #[test]
    fn a_comparison_may_have_a_field_on_both_sides() {
        let state = json!({
            "a": 3, "b": 3, "c": 10, "s9": "9", "s10": "10", "x": "abc", "y": "abd",
            "t": true, "u": "true", "z": null, "num": "3"
        });
        let input: BTreeMap<String, Value> = [
            ("n".to_string(), json!("3")),
            ("w".to_string(), json!("abc")),
        ]
        .into();
        let s = Scope {
            state: &state,
            input: &input,
        };
        let t = |src: &str| eval(&parse_expr(src).unwrap(), &s);
        let cases = [
            // numbers and numeric strings compare as numbers
            ("state.a == state.b", true),
            ("state.a < state.c", true),
            ("state.c > state.a", true),
            ("state.s9 < state.s10", true),
            ("state.a == input.n", true),
            ("state.num == input.n", true),
            ("state.c >= input.n", true),
            ("state.a != input.n", false),
            // otherwise as strings
            ("state.x < state.y", true),
            ("state.x == input.w", true),
            ("state.x != input.w", false),
            ("state.s10 < state.x", true),
            ("state.t == state.u", true),
            // null or missing: only == / != (equal when both are absent), no ordering
            ("state.z == state.missing", true),
            ("state.z != state.a", true),
            ("state.z < state.a", false),
            ("state.missing >= state.missing", false),
            ("state.a == state.missing", false),
            // combined with the rest of the grammar
            ("state.a == input.n and not state.x == state.y", true),
            ("(state.c < state.a) or state.x < state.y", true),
        ];
        for (src, want) in cases {
            assert_eq!(t(src), want, "{src}");
        }
        assert!(parse_expr("state.a == and").is_err());
        assert!(parse_expr("state.a == not").is_err());
        let err = parse_expr("state.a == (").unwrap_err();
        assert_eq!(err, "expected a literal or field at position 11");
    }

    #[test]
    fn slots_parse_all_three_forms() {
        let state = json!({"status": "success", "n": 3});
        let input = BTreeMap::new();
        let s = Scope {
            state: &state,
            input: &input,
        };
        let fixed = parse_slot(&json!("hello")).unwrap();
        assert_eq!(fixed, Slot::Fixed(json!("hello")));
        assert_eq!(eval_slot(&fixed, &s), Some(json!("hello")));

        let tpl = parse_slot(&json!("n={state.n}")).unwrap();
        assert!(matches!(tpl, Slot::Template(_)));
        assert_eq!(eval_slot(&tpl, &s), Some(json!("n=3")));

        let when = parse_slot(&json!({"when": [
            {"if": "state.status == 'failure'", "then": "urgent"},
            {"if": "state.status == 'success'", "then": "ok {state.n}"}
        ], "else": "muted"}))
        .unwrap();
        assert_eq!(eval_slot(&when, &s), Some(json!("ok 3")));
        let other = json!({"status": "idle"});
        let s2 = Scope {
            state: &other,
            input: &input,
        };
        assert_eq!(eval_slot(&when, &s2), Some(json!("muted")));

        let no_else = parse_slot(&json!({"when": [{"if": "state.x", "then": 1}]})).unwrap();
        assert_eq!(eval_slot(&no_else, &s), None);
        assert!(parse_slot(&json!({"when": [{"if": "state.x >", "then": 1}]})).is_err());
    }
}
