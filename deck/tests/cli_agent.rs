//! The agent-facing docs match the binary: every command in `gato --help` is taught in SKILL.md,
//! every command line SKILL.md shows parses, and the remote-add flow is told the same way in
//! SKILL.md, llms.txt and AGENTS.md. Runs the binary in a sandbox; reads files only.

mod common;

use common::{fresh_tmp, gato_command, run_gato};
use std::path::{Path, PathBuf};

fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel)
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn gato(home: &Path, args: &[&str]) -> (i32, String, String) {
    run_gato(gato_command(home, "").args(args))
}

/// The command names under `COMMANDS:` in `gato --help`.
fn help_commands(help: &str) -> Vec<String> {
    help.lines()
        .skip_while(|l| *l != "COMMANDS:")
        .skip(1)
        .take_while(|l| !l.is_empty())
        .map(|l| l.split_whitespace().next().unwrap().to_string())
        .collect()
}

/// Lines of fenced code blocks that start with `gato `.
fn example_lines(doc: &str) -> Vec<String> {
    let mut inside = false;
    let mut out = vec![];
    for l in doc.lines() {
        if l.trim_start().starts_with("```") {
            inside = !inside;
        } else if inside {
            let t = l.trim();
            if t.starts_with("gato ") {
                out.push(t.to_string());
            }
        }
    }
    out
}

#[test]
fn skill_teaches_every_command_in_help() {
    let home = fresh_tmp("a");
    let (code, help, _) = gato(&home, &["--help"]);
    assert_eq!(code, 0);
    let cmds = help_commands(&help);
    assert!(cmds.len() >= 13, "{cmds:?}");
    let skill = read("skills/gato/SKILL.md");
    for c in &cmds {
        assert!(
            skill.contains(&format!("gato {c}")),
            "SKILL.md never shows `gato {c}`"
        );
    }
    let llms = read("llms.txt");
    for c in &cmds {
        assert!(
            llms.contains(&format!("gato {c}")),
            "llms.txt lacks `gato {c}`"
        );
    }
}

#[test]
fn every_help_command_has_a_runnable_example() {
    let home = fresh_tmp("a");
    let (_, help, _) = gato(&home, &["--help"]);
    let examples = help
        .lines()
        .skip_while(|l| *l != "EXAMPLES:")
        .skip(1)
        .take_while(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    for c in help_commands(&help) {
        assert!(
            examples.contains(&format!("gato {c}")),
            "no example for {c} under EXAMPLES:"
        );
    }
}

#[test]
fn skill_examples_parse() {
    let home = fresh_tmp("a");
    let (_, help, _) = gato(&home, &["--help"]);
    let cmds = help_commands(&help);
    let skill = read("skills/gato/SKILL.md");
    let lines = example_lines(&skill);
    assert!(lines.len() >= 10, "too few examples: {lines:?}");
    for line in lines {
        let cmd = line.split_whitespace().nth(1).unwrap();
        assert!(cmds.iter().any(|c| c == cmd), "unknown command in `{line}`");
        let (code, _, err) = gato(&home, &[cmd, "--help"]);
        assert_eq!(code, 0, "`gato {cmd} --help` for `{line}`: {err}");
        for tok in line.split_whitespace().filter(|t| t.starts_with("--")) {
            let flag = tok.split('=').next().unwrap();
            assert!(
                help.contains(flag),
                "`{line}` uses {flag}, which --help does not list"
            );
        }
    }
}

#[test]
fn skill_frontmatter_and_safety_rules() {
    let skill = read("skills/gato/SKILL.md");
    let mut lines = skill.lines();
    assert_eq!(lines.next(), Some("---"));
    let front: Vec<&str> = lines.by_ref().take_while(|l| *l != "---").collect();
    assert!(front.contains(&"name: gato"), "{front:?}");
    let desc = front
        .iter()
        .find(|l| l.starts_with("description:"))
        .expect("description");
    for w in ["Stream Deck", "Omarchy"] {
        assert!(desc.contains(w), "description lacks {w}");
    }
    for needle in [
        "ctl press",
        "never hand-edit",
        "option position",
        "exit 3",
        "--yes",
        "confirm",
        "REPLACES",
        "secret list",
    ] {
        assert!(
            skill.to_lowercase().contains(&needle.to_lowercase()),
            "SKILL.md lacks {needle:?}"
        );
    }
}

#[test]
fn remote_add_flow_is_told_everywhere() {
    for f in ["skills/gato/SKILL.md", "llms.txt", "AGENTS.md"] {
        let t = read(f);
        assert!(
            t.contains("gato add owner/repo#item --json"),
            "{f}: first command"
        );
        assert!(t.contains("confirm"), "{f}: confirm object");
        assert!(t.contains("--yes"), "{f}: --yes");
        assert!(t.contains("exit 3") || t.contains("exits 3"), "{f}: exit 3");
    }
}
