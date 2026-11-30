//! Command-line parsing helpers: global flags and control references.

use super::out::CliError;
use crate::block::ControlKind;
use crate::model::Layout;

/// Options that take a value. The token after one of these is that value, whatever it looks like
/// (`--label -h` labels a key `-h`), so global flag stripping and `finish` never touch it.
const VALUE_OPTIONS: &[&str] = &[
    "--config",
    "--blocks",
    "--socket",
    "--deck",
    "--page",
    "--label",
    "--run",
    "--with",
    "--on",
    "--out",
    "--state",
    "--model",
    "--registry",
    "--block",
    "--control",
    "--as",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An ordinary token: may be a flag, an option or a positional.
    Plain,
    /// The value of an option: taken verbatim, never a flag or positional.
    Value,
    /// After `--`: always a positional.
    Literal,
}

/// The arguments left to a command; each command takes what it understands and
/// [`Args::finish`] rejects the rest. Everything after `--` is positional and never stripped.
pub struct Args {
    items: Vec<Option<(String, Kind)>>,
}

impl Args {
    pub fn new(items: Vec<String>) -> Args {
        let mut out = Vec::with_capacity(items.len());
        let mut literal = false;
        let mut value_next = false;
        for s in items {
            let kind = if literal {
                Kind::Literal
            } else if value_next {
                value_next = false;
                Kind::Value
            } else if s == "--" {
                literal = true;
                continue;
            } else {
                value_next = VALUE_OPTIONS.contains(&s.as_str());
                Kind::Plain
            };
            out.push(Some((s, kind)));
        }
        Args { items: out }
    }

    /// Take a boolean flag (`--json`) wherever it appears (before any `--`).
    pub fn flag(&mut self, name: &str) -> bool {
        let mut found = false;
        for slot in &mut self.items {
            if matches!(slot, Some((s, Kind::Plain)) if s == name) {
                *slot = None;
                found = true;
            }
        }
        found
    }

    /// Take every `--name value` / `--name=value`, in order (for repeatable options such as
    /// `--with k=v --with k2=v2`). The value is the next token verbatim, even one starting with `-`.
    pub fn values(&mut self, name: &str) -> Result<Vec<String>, CliError> {
        let prefix = format!("{name}=");
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.items.len() {
            match self.items[i].clone() {
                Some((s, Kind::Plain)) if s == name => {
                    self.items[i] = None;
                    match self.items.get_mut(i + 1).and_then(|n| n.take()) {
                        Some((v, _)) => out.push(v),
                        None => return Err(CliError::usage(format!("{name} needs a value"))),
                    }
                    i += 2;
                }
                Some((s, Kind::Plain)) if s.starts_with(&prefix) => {
                    out.push(s[prefix.len()..].to_string());
                    self.items[i] = None;
                    i += 1;
                }
                _ => i += 1,
            }
        }
        Ok(out)
    }

    /// Take `--name value` or `--name=value`. The last occurrence wins.
    pub fn value(&mut self, name: &str) -> Result<Option<String>, CliError> {
        Ok(self.values(name)?.pop())
    }

    /// Take the first remaining positional (the command word).
    pub fn next_positional(&mut self) -> Option<String> {
        let slot = self
            .items
            .iter_mut()
            .find(|s| matches!(s, Some((_, Kind::Plain | Kind::Literal))))?;
        slot.take().map(|(s, _)| s)
    }

    /// Everything left, in order; an unknown `--flag` is a usage error.
    pub fn finish(self) -> Result<Vec<String>, CliError> {
        let mut rest = Vec::new();
        for (s, kind) in self.items.into_iter().flatten() {
            if kind == Kind::Plain && s.len() > 1 && s.starts_with('-') {
                return Err(CliError::usage(format!(
                    "unknown option '{s}' (see gato --help)"
                )));
            }
            rest.push(s);
        }
        Ok(rest)
    }
}

/// A control on one deck page: its kind and index (the key number, dial, strip segment or pedal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlRef {
    pub kind: ControlKind,
    pub index: u8,
}

impl ControlRef {
    /// `key:5`, `dial:1`: the form `gato show` prints and `parse_control_ref` accepts.
    pub fn label(&self) -> String {
        format!("{}:{}", self.kind.word(), self.index)
    }
}

/// Parse `5`, `key:5`, `key:1,0` (row,col), `dial:1`, `strip:0` or `pedal:2` for a deck of this
/// model, refusing indexes the model does not have.
pub fn parse_control_ref(s: &str, layout: &Layout) -> Result<ControlRef, CliError> {
    let bad = |why: String| CliError::usage(format!("bad control '{s}': {why}"));
    let (kind, rest) = match s.split_once(':') {
        Some((k, rest)) => {
            let kind = match k {
                "key" => ControlKind::Key,
                "dial" => ControlKind::Dial,
                "strip" => ControlKind::Strip,
                "pedal" => ControlKind::Pedal,
                other => {
                    return Err(bad(format!(
                        "unknown kind '{other}' (use key, dial, strip or pedal)"
                    )))
                }
            };
            (kind, rest)
        }
        None => (ControlKind::Key, s),
    };
    let count = match kind {
        ControlKind::Key => layout.keys as u32,
        ControlKind::Dial => layout.dials as u32,
        ControlKind::Strip => layout.strip.map_or(0, |st| st.segments as u32),
        ControlKind::Pedal => layout.pedals as u32,
    };
    let num = |t: &str| {
        t.trim()
            .parse::<u32>()
            .map_err(|_| bad(format!("'{t}' is not a number")))
    };
    let index = match rest.split_once(',') {
        Some((r, c)) if kind == ControlKind::Key => {
            let (r, c) = (num(r)?, num(c)?);
            if r >= layout.rows as u32 || c >= layout.cols as u32 {
                return Err(bad(format!(
                    "row {r}, column {c} is outside the {} rows x {} columns of this deck",
                    layout.rows, layout.cols
                )));
            }
            r * layout.cols as u32 + c
        }
        Some(_) => return Err(bad("row,column only works for keys".into())),
        None => num(rest)?,
    };
    if index >= count {
        let what = match count {
            0 => format!("this deck has no {}s", kind.word()),
            n => format!("this deck has {n} {}s (0 to {})", kind.word(), n - 1),
        };
        return Err(bad(what));
    }
    Ok(ControlRef {
        kind,
        index: index as u8,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::kind_from_name;

    fn layout(name: &str) -> Layout {
        Layout::of(kind_from_name(name).unwrap())
    }

    #[test]
    fn refs_parse_for_each_kind() {
        let mk2 = layout("Mk2");
        let r = |s| parse_control_ref(s, &mk2).map(|c| (c.kind, c.index));
        assert_eq!(r("5"), Ok((ControlKind::Key, 5)));
        assert_eq!(r("key:5"), Ok((ControlKind::Key, 5)));
        assert_eq!(r("key:1,0"), Ok((ControlKind::Key, 5)));
        assert_eq!(r("key:2,4"), Ok((ControlKind::Key, 14)));
        let plus = layout("Plus");
        let p = |s| parse_control_ref(s, &plus).map(|c| (c.kind, c.index));
        assert_eq!(p("dial:3"), Ok((ControlKind::Dial, 3)));
        assert_eq!(p("strip:0"), Ok((ControlKind::Strip, 0)));
        let pedal = layout("Pedal");
        assert_eq!(parse_control_ref("pedal:2", &pedal).map(|c| c.index), Ok(2));
    }

    #[test]
    fn out_of_range_and_malformed_refs_are_usage_errors() {
        let mk2 = layout("Mk2");
        for s in [
            "15", "key:3,0", "key:0,5", "dial:0", "strip:0", "pedal:0", "knob:1", "key:x",
            "dial:0,1", "", "key:",
        ] {
            let e = parse_control_ref(s, &mk2).expect_err(s);
            assert_eq!((e.code, e.exit), ("usage", 2), "{s}");
        }
        let plus = layout("Plus");
        assert!(parse_control_ref("dial:4", &plus).is_err());
    }

    #[test]
    fn args_take_flags_and_values_anywhere() {
        let mut a = Args::new(
            ["show", "--json", "--config", "a.json", "--blocks=b", "x"]
                .map(String::from)
                .to_vec(),
        );
        assert!(a.flag("--json"));
        assert_eq!(a.value("--config").unwrap().as_deref(), Some("a.json"));
        assert_eq!(a.value("--blocks").unwrap().as_deref(), Some("b"));
        assert_eq!(a.next_positional().as_deref(), Some("show"));
        assert_eq!(a.finish().unwrap(), vec!["x".to_string()]);
        let mut b = Args::new(vec!["--config".into()]);
        assert_eq!(b.value("--config").unwrap_err().exit, 2);
        let c = Args::new(vec!["--nope".into()]);
        assert_eq!(c.finish().unwrap_err().exit, 2);
    }

    fn args(v: &[&str]) -> Args {
        Args::new(v.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn repeatable_options_collect_every_occurrence_in_order() {
        let mut a = args(&[
            "set",
            "--with",
            "a=1",
            "--on=press={}",
            "--with",
            "b=2",
            "--with=c=3",
        ]);
        assert_eq!(a.values("--with").unwrap(), ["a=1", "b=2", "c=3"]);
        assert_eq!(a.values("--on").unwrap(), ["press={}"]);
        assert_eq!(a.values("--with").unwrap(), Vec::<String>::new());
        assert_eq!(a.finish().unwrap(), ["set"]);
        assert_eq!(args(&["--with"]).values("--with").unwrap_err().exit, 2);
    }

    #[test]
    fn option_values_are_taken_verbatim_even_when_they_look_like_flags() {
        let mut a = args(&["set", "5", "--label", "-h", "--run", "--json", "--json"]);
        assert!(a.flag("--json"), "the real --json is still found");
        assert!(!a.flag("-h"), "the label '-h' is not the help flag");
        assert_eq!(a.value("--label").unwrap().as_deref(), Some("-h"));
        assert_eq!(a.value("--run").unwrap().as_deref(), Some("--json"));
        assert_eq!(a.next_positional().as_deref(), Some("set"));
        assert_eq!(a.finish().unwrap(), ["5"]);
        // A value-looking token after --config is the path, not a command.
        let mut b = args(&["--config", "show", "check"]);
        assert_eq!(b.value("--config").unwrap().as_deref(), Some("show"));
        assert_eq!(b.next_positional().as_deref(), Some("check"));
    }

    #[test]
    fn double_dash_makes_the_rest_positional_and_unstripped() {
        let mut a = args(&["set", "--json", "--", "--json", "-h", "--run", "--x"]);
        assert!(a.flag("--json"));
        assert!(!a.flag("--json"), "the one after -- stays");
        assert_eq!(a.next_positional().as_deref(), Some("set"));
        assert_eq!(a.finish().unwrap(), ["--json", "-h", "--run", "--x"]);
        let mut b = args(&["--", "--label", "x"]);
        assert_eq!(b.value("--label").unwrap(), None);
        assert_eq!(b.finish().unwrap(), ["--label", "x"]);
    }
}
