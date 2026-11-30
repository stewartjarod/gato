//! Scripts of the launch, open-url, audio-output and sound registry blocks, run against stub
//! programs on a temp PATH. Nothing real is launched, opened or played.

mod common;

use common::fresh_tmp;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn script(block: &str, file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../registry")
        .join(block)
        .join(file)
}

fn stub(dir: &Path, name: &str, body: &str) {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Run a block script with a clean environment, the stubs first on PATH and `GATO_INPUT_*` set.
fn run(
    script: &Path,
    bin: &Path,
    home: &Path,
    args: &[&str],
    inputs: &[(&str, &str)],
) -> (i32, String) {
    let mut c = Command::new("/bin/sh");
    c.arg(script)
        .args(args)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("XDG_CONFIG_HOME", home.join("config"));
    for (k, v) in inputs {
        c.env(format!("GATO_INPUT_{k}"), v);
    }
    let out = c.output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn open_url_opens_only_plain_web_links() {
    let t = fresh_tmp("oa");
    let rec = t.join("rec");
    stub(
        &t,
        "xdg-open",
        &format!("printf '%s\\n' \"$@\" >> {}", rec.display()),
    );
    let s = script("open-url", "open.sh");
    let go = |u: &str| run(&s, &t, &t, &["act", "press"], &[("URL", u)]).0;
    assert_eq!(go("https://example.com/a?b=1&c=2"), 0);
    assert_eq!(go("http://localhost:8080"), 0);
    assert_eq!(
        std::fs::read_to_string(&rec).unwrap(),
        "https://example.com/a?b=1&c=2\nhttp://localhost:8080\n"
    );
    std::fs::remove_file(&rec).unwrap();
    for bad in [
        "",
        "-n",
        "--exec=touch /x",
        "https://",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "ftp://x.y",
        " https://x.y",
        "https://a b",
        "https://a\nb",
        "https://a\tb",
        "HTTPS-ish://x",
    ] {
        assert_eq!(go(bad), 2, "{bad:?}");
    }
    assert_eq!(go(&format!("https://x.y/{}", "a".repeat(2100))), 2);
    assert!(!rec.exists(), "xdg-open must not run for a refused link");
    // Without `act` the script does nothing.
    assert_eq!(run(&s, &t, &t, &[], &[("URL", "https://x.y")]).0, 0);
    assert!(!rec.exists());
}

#[test]
fn launch_checks_every_value_before_the_eval_in_omarchy_launch_or_focus() {
    let t = fresh_tmp("ol");
    let rec = t.join("rec");
    stub(
        &t,
        "omarchy-launch-or-focus",
        &format!("printf '[%s]' \"$@\" >> {}", rec.display()),
    );
    let s = script("launch", "launch.sh");
    let go = |i: &[(&str, &str)]| run(&s, &t, &t, &["act", "press"], i).0;
    let seen = || std::fs::read_to_string(&rec).unwrap_or_default();
    assert_eq!(
        go(&[("COMMAND", "firefox"), ("ARGS", ""), ("CLASS", "")]),
        0
    );
    assert_eq!(seen(), "[firefox][uwsm-app -- firefox ]");
    std::fs::remove_file(&rec).unwrap();
    assert_eq!(
        go(&[
            ("COMMAND", "/usr/bin/ghostty"),
            ("ARGS", "--title=a,b -e htop"),
            ("CLASS", "com.mitchellh.ghostty")
        ]),
        0
    );
    assert_eq!(
        seen(),
        "[com.mitchellh.ghostty][uwsm-app -- /usr/bin/ghostty --title=a,b -e htop]"
    );
    std::fs::remove_file(&rec).unwrap();
    for (c, a, k) in [
        ("", "", ""),
        ("-x", "", ""),
        ("a b", "", ""),
        ("a;b", "", ""),
        ("$(id)", "", ""),
        ("a`id`", "", ""),
        ("a\nb", "", ""),
        ("~/x", "", ""),
        ("x*", "", ""),
        ("ok", "; rm -rf ~", ""),
        ("ok", "$(id)", ""),
        ("ok", "`id`", ""),
        ("ok", "a|b", ""),
        ("ok", "'a'", ""),
        ("ok", "\"a\"", ""),
        ("ok", "a&b", ""),
        ("ok", "a>b", ""),
        ("ok", "a\nb", ""),
        ("ok", "a*", ""),
        ("ok", "", "-x"),
        ("ok", "", "a b"),
        ("ok", "", "a;b"),
        ("ok", "", "a\"b"),
    ] {
        assert_eq!(
            go(&[("COMMAND", c), ("ARGS", a), ("CLASS", k)]),
            2,
            "{c:?} {a:?} {k:?}"
        );
    }
    assert_eq!(seen(), "", "nothing may run for a refused value");
}

const STATUS: &str = "PipeWire 'pipewire-0' [1.6.9]
 └─ Clients:
        33. pipewire                            [1.6.9]

Audio
 ├─ Devices:
 │      49. Navi [alsa]
 │
 ├─ Sinks:
 │      35. Built-in Audio Digital Stereo (IEC958) [vol: 0.40]
 │      46. Navi 21/23 HDMI/DP Audio Controller Digital Stereo (HDMI 4) [vol: 0.40]
 │  *   63. RZ04-0318 Gaming Headset [Kraken Ultimate] Analog Stereo [vol: 0.23]
 │
 ├─ Sink endpoints:
 │      99. Not a sink [vol: 1.0]
 │
 └─ Streams:

Video
 ├─ Sinks:
 │      77. Video sink
";

fn wpctl_stub(t: &Path, status: &str) {
    std::fs::write(t.join("status"), status).unwrap();
    stub(
        t,
        "wpctl",
        &format!(
            "case $1 in status) cat {s} ;; set-default) echo \"$@\" >> {r} ;; esac",
            s = t.join("status").display(),
            r = t.join("rec").display()
        ),
    );
}

#[test]
fn audio_output_state_and_cycling() {
    let t = fresh_tmp("oo");
    let s = script("audio-output", "sink.sh");
    wpctl_stub(&t, STATUS);
    assert_eq!(
        run(&s, &t, &t, &[], &[]),
        (0, "{\"name\":\"Headset\"}\n".into())
    );
    // Press moves to the next sink in the list and only calls set-default with a numeric id.
    assert_eq!(run(&s, &t, &t, &["act", "press"], &[]).0, 0);
    assert_eq!(
        std::fs::read_to_string(t.join("rec")).unwrap(),
        "set-default 35\n"
    );
    // From the middle: next; from the last: wraps to the first.
    std::fs::remove_file(t.join("rec")).unwrap();
    wpctl_stub(
        &t,
        &STATUS
            .replace("│  *   63.", "│      63.")
            .replace("│      46.", "│  *   46."),
    );
    run(&s, &t, &t, &["act", "press"], &[]);
    assert_eq!(
        std::fs::read_to_string(t.join("rec")).unwrap(),
        "set-default 63\n"
    );
    // Names are reduced to safe characters; kinds map to short words.
    let tricky = STATUS.replace(
        "RZ04-0318 Gaming Headset [Kraken Ultimate] Analog Stereo",
        "Ev\"il\\ \u{201c}x\u{201d}-Long-Name-Here",
    );
    wpctl_stub(&t, &tricky);
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"Evil\"}\n");
    wpctl_stub(
        &t,
        &STATUS.replace(
            "RZ04-0318 Gaming Headset [Kraken Ultimate] Analog Stereo",
            "Averyveryverylongname Stereo",
        ),
    );
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"Averyvery\"}\n");
    // No default marker, no sinks, or wpctl failing: a fixed word, and a press does nothing.
    std::fs::remove_file(t.join("rec")).unwrap();
    wpctl_stub(&t, &STATUS.replace("│  *   63.", "│      63."));
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"none\"}\n");
    wpctl_stub(&t, "Audio\n ├─ Sinks:\n");
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"none\"}\n");
    run(&s, &t, &t, &["act", "press"], &[]);
    assert!(!t.join("rec").exists());
    stub(&t, "wpctl", "exit 1");
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"none\"}\n");
}

#[test]
fn sound_plays_only_files_in_scope_and_hold_stops_it() {
    let t = fresh_tmp("os");
    let home = t.join("home");
    for d in ["run", ".ssh", "Music", ".config/omarchy/gato/blocks/x"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let outside = t.join("other");
    std::fs::create_dir_all(&outside).unwrap();
    for f in [
        "Music/a.wav",
        ".ssh/id.wav",
        ".config/omarchy/gato/blocks/x/b.wav",
    ] {
        std::fs::write(home.join(f), "x").unwrap();
    }
    std::fs::write(outside.join("o.wav"), "x").unwrap();
    std::os::unix::fs::symlink(outside.join("o.wav"), home.join("Music/link.wav")).unwrap();
    std::os::unix::fs::symlink(home.join(".ssh/id.wav"), home.join("Music/ssh.wav")).unwrap();
    let rec = t.join("rec");
    stub(
        &t,
        "pw-play",
        &format!(
            "printf '%s\\n' \"$@\" >> {}\nwhile :; do sleep 1; done",
            rec.display()
        ),
    );
    let s = script("sound", "play.sh");
    let play = |f: &str| run(&s, &t, &home, &["act", "play"], &[("FILE", f)]).0;
    let h = home.display().to_string();
    for bad in [
        "",
        "relative.wav",
        "-n",
        "--version",
        "~",
        "~/missing.wav",
        "~/Music",
        "/etc/passwd",
        &format!("{}/o.wav", outside.display()),
        "~/.ssh/id.wav",
        "~/Music/link.wav",
        "~/Music/ssh.wav",
        "~/.config/omarchy/gato/blocks/x/b.wav",
        &format!("{h}/Music/../.ssh/id.wav"),
    ] {
        assert_eq!(play(bad), 2, "{bad:?}");
    }
    assert!(!rec.exists(), "pw-play must not run for a refused file");
    assert_eq!(play("~/Music/a.wav"), 0);
    let pidfile = home.join("run/gato-sound-").display().to_string();
    let pf = std::fs::read_dir(home.join("run"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(pf.display().to_string().starts_with(&pidfile));
    let mut got = String::new();
    for _ in 0..50 {
        got = std::fs::read_to_string(&rec).unwrap_or_default();
        if !got.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(got, format!("--\n{h}/Music/a.wav\n"));
    let pid: u32 = std::fs::read_to_string(&pf)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(Path::new(&format!("/proc/{pid}")).exists());
    assert_eq!(run(&s, &t, &home, &["act", "stop"], &[]).0, 0);
    assert!(!pf.exists());
    for _ in 0..50 {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "stop kills the player"
    );
    // A stale pid file naming some other process is never signalled.
    std::fs::write(&pf, "1").unwrap();
    assert_eq!(run(&s, &t, &home, &["act", "stop"], &[]).0, 0);
}
