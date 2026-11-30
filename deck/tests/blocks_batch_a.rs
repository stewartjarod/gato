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
    // Like the real script: the pattern is $1 and $2 is eval'd, so a value that slipped through
    // would run. uwsm-app stands in for the launcher and records its words.
    stub(
        &t,
        "omarchy-launch-or-focus",
        &format!("printf '[%s]' \"$1\" >> {}\neval exec $2", rec.display()),
    );
    stub(
        &t,
        "uwsm-app",
        &format!("shift; printf '<%s>' \"$@\" >> {}", rec.display()),
    );
    let s = script("launch", "launch.sh");
    let go = |i: &[(&str, &str)]| run(&s, &t, &t, &["act", "press"], i).0;
    let seen = || std::fs::read_to_string(&rec).unwrap_or_default();
    assert_eq!(
        go(&[("COMMAND", "firefox"), ("ARGS", ""), ("CLASS", "")]),
        0
    );
    assert_eq!(seen(), "[firefox]<firefox>");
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
        "[com\\.mitchellh\\.ghostty]</usr/bin/ghostty><--title=a,b><-e><htop>"
    );
    std::fs::remove_file(&rec).unwrap();
    let mut hostile: Vec<(String, String, String)> = vec![];
    let junk = [
        "; rm -rf ~",
        "$(id)",
        "`id`",
        "a|b",
        "'a'",
        "\"a\"",
        "a&b",
        "a>b",
        "a\nb",
        "a*",
        "a{b}",
        "a~",
        "a\\b",
        "a#b",
        "a(b)",
        "a[b]",
        "a!b",
        "\u{e9}x",
        "a?b",
        "a<b",
        "a^b",
    ];
    for j in junk {
        hostile.push((j.into(), "".into(), "x".into()));
        hostile.push(("ok".into(), j.into(), "".into()));
        hostile.push(("ok".into(), "".into(), j.into()));
    }
    for (c, a, k) in [
        ("", "", ""),
        ("-x", "", ""),
        ("a b", "", ""),
        ("/x/-y", "", ""),
        ("g++", "", ""),
        ("a..b", "", ""),
        ("/x/.y", "", ""),
        ("ok", "", "-x"),
        ("ok", "", "a..b"),
        ("ok", "", ".x"),
        ("ok", "", "a..b"),
        ("ok", "", ".x"),
        ("ok", "", "a..b"),
        ("ok", "", ".x"),
        ("ok", "", "a*"),
        ("ok", "", "a..b"),
        ("ok", "", ".x"),
    ] {
        hostile.push((c.into(), a.into(), k.into()));
    }
    for (c, a, k) in &hostile {
        assert_eq!(
            go(&[("COMMAND", c), ("ARGS", a), ("CLASS", k)]),
            2,
            "{c:?} {a:?} {k:?}"
        );
    }
    // Invalid UTF-8 bytes in any value.
    use std::os::unix::ffi::OsStrExt;
    for var in ["COMMAND", "ARGS", "CLASS"] {
        let st = Command::new("/bin/sh")
            .arg(&s)
            .args(["act", "press"])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", t.display()))
            .env("GATO_INPUT_COMMAND", "ok")
            .env("GATO_INPUT_CLASS", "ok")
            .env(
                format!("GATO_INPUT_{var}"),
                std::ffi::OsStr::from_bytes(b"a\xff\xfeb"),
            )
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(2), "{var}");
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
    // A busy desktop: hundreds of client lines before the Audio section, and a huge tail.
    let busy = format!(
        "PipeWire 'p'\n \u{2514}\u{2500} Clients:\n{}\n{}",
        "        33. client [1.6.9]\n".repeat(400),
        &STATUS[STATUS.find("Audio").unwrap()..]
    );
    wpctl_stub(
        &t,
        &format!(
            "{busy}{}",
            "Settings\n".to_string() + &"x\n".repeat(100_000)
        ),
    );
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"Headset\"}\n");
    wpctl_stub(
        &t,
        &STATUS.replace(
            "RZ04-0318 Gaming Headset [Kraken Ultimate] Analog Stereo",
            "\u{201c}\u{201d}-",
        ),
    );
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"Output\"}\n");
    // No default marker, no sinks, or wpctl failing: a fixed word, and a press does nothing.
    std::fs::remove_file(t.join("rec")).unwrap();
    wpctl_stub(&t, &STATUS.replace("│  *   63.", "│      63."));
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"None\"}\n");
    wpctl_stub(&t, "Audio\n ├─ Sinks:\n");
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"None\"}\n");
    run(&s, &t, &t, &["act", "press"], &[]);
    assert!(!t.join("rec").exists());
    stub(&t, "wpctl", "exit 1");
    assert_eq!(run(&s, &t, &t, &[], &[]).1, "{\"name\":\"None\"}\n");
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
    for bad in ["-x", "--help", "a b", "a;b", "a/b", "a$b", "\u{e9}"] {
        let c = run(
            &s,
            &t,
            &home,
            &["act", "play"],
            &[("FILE", "~/Music/a.wav"), ("TARGET", bad)],
        )
        .0;
        assert_eq!(c, 2, "{bad:?}");
    }
    let pidfile = home.join("run/gato-sound-").display().to_string();
    let pf = std::fs::read_dir(home.join("run"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(pf.display().to_string().starts_with(&pidfile));
    // A second key plays its own file and stopping one never stops the other.
    std::fs::write(home.join("Music/b.wav"), "x").unwrap();
    assert_eq!(
        run(
            &s,
            &t,
            &home,
            &["act", "play"],
            &[("FILE", "~/Music/b.wav")]
        )
        .0,
        0
    );
    assert_eq!(std::fs::read_dir(home.join("run")).unwrap().count(), 2);
    let pidfiles: Vec<_> = std::fs::read_dir(home.join("run"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let pids: Vec<u32> = pidfiles
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap().trim().parse().unwrap())
        .collect();
    assert_eq!(
        run(
            &s,
            &t,
            &home,
            &["act", "stop"],
            &[("FILE", "~/Music/b.wav")]
        )
        .0,
        0
    );
    assert_eq!(std::fs::read_dir(home.join("run")).unwrap().count(), 1);
    let left = std::fs::read_dir(home.join("run"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let left_pid: u32 = std::fs::read_to_string(&left)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pids.contains(&left_pid) && Path::new(&format!("/proc/{left_pid}")).exists());
    let mut got = String::new();
    for _ in 0..50 {
        got = std::fs::read_to_string(&rec).unwrap_or_default();
        if !got.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(got.starts_with(&format!("--\n{h}/Music/a.wav\n")), "{got}");
    let pid: u32 = std::fs::read_to_string(&pf)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(Path::new(&format!("/proc/{pid}")).exists());
    assert_eq!(
        run(
            &s,
            &t,
            &home,
            &["act", "stop"],
            &[("FILE", "~/Music/a.wav")]
        )
        .0,
        0
    );
    assert!(!pf.exists());
    for _ in 0..50 {
        if !running(pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!running(pid), "stop kills the player");
    // A stale pid file naming some other process is never signalled.
    let mut other = Command::new("sleep").arg("30").spawn().unwrap();
    std::fs::write(&pf, other.id().to_string()).unwrap();
    assert_eq!(
        run(
            &s,
            &t,
            &home,
            &["act", "stop"],
            &[("FILE", "~/Music/a.wav")]
        )
        .0,
        0
    );
    assert!(
        other.try_wait().unwrap().is_none(),
        "a pid that is not pw-play is never signalled"
    );
    other.kill().unwrap();
    other.wait().unwrap();
    // A valid target goes after a fixed option, before the `--`.
    std::fs::remove_file(&rec).unwrap();
    let c = run(
        &s,
        &t,
        &home,
        &["act", "play"],
        &[
            ("FILE", "~/Music/a.wav"),
            ("TARGET", "alsa_output.pci-0000_0c:1"),
        ],
    )
    .0;
    assert_eq!(c, 0);
    let mut got = String::new();
    for _ in 0..50 {
        got = std::fs::read_to_string(&rec).unwrap_or_default();
        if got.contains("a.wav") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(
        got,
        format!("--target=alsa_output.pci-0000_0c:1\n--\n{h}/Music/a.wav\n")
    );
    run(
        &s,
        &t,
        &home,
        &["act", "stop"],
        &[("FILE", "~/Music/a.wav")],
    );
}

#[test]
fn media_control_maps_inputs_to_playerctl_and_checks_the_player() {
    let t = fresh_tmp("om");
    let rec = t.join("rec");
    stub(
        &t,
        "playerctl",
        &format!("printf '<%s>' \"$@\" >> {}", rec.display()),
    );
    let s = script("media-control", "media.sh");
    let seen = || std::fs::read_to_string(&rec).unwrap_or_default();
    let go = |input: &str, action: &str, player: &str| {
        run(
            &s,
            &t,
            &t,
            &["act", input],
            &[("ACTION", action), ("PLAYER", player)],
        )
        .0
    };
    for (action, want) in [
        ("play-pause", "<play-pause>"),
        ("next", "<next>"),
        ("previous", "<previous>"),
        ("stop", "<stop>"),
    ] {
        assert_eq!(go("press", action, "active"), 0);
        assert_eq!(seen(), want);
        std::fs::remove_file(&rec).unwrap();
    }
    assert_eq!(go("cw", "stop", ""), 0);
    assert_eq!(go("ccw", "stop", "spotify"), 0);
    assert_eq!(seen(), "<next><--player=spotify><previous>");
    std::fs::remove_file(&rec).unwrap();
    for bad in [
        "-x",
        "--all-players",
        "a b",
        "a;b",
        "a$b",
        "a/b",
        "a\nb",
        "\u{e9}",
    ] {
        assert_eq!(go("press", "play-pause", bad), 2, "{bad:?}");
    }
    for bad in ["--list-all", "shell", "play-pause; id"] {
        assert_eq!(go("press", bad, "active"), 2, "{bad:?}");
    }
    assert_eq!(seen(), "");
}

#[test]
fn sound_needs_a_runtime_dir_and_never_follows_a_pid_file_symlink() {
    let t = fresh_tmp("ov");
    let home = t.join("home");
    std::fs::create_dir_all(home.join("run")).unwrap();
    std::fs::create_dir_all(home.join("Music")).unwrap();
    std::fs::write(home.join("Music/a.wav"), "x").unwrap();
    let rec = t.join("rec");
    stub(
        &t,
        "pw-play",
        &format!(
            "printf 'x\\n' >> {}\nwhile :; do sleep 1; done",
            rec.display()
        ),
    );
    let s = script("sound", "play.sh");
    let go = |act: &str, env_run: Option<&Path>| {
        let mut c = Command::new("/bin/sh");
        c.arg(&s)
            .args(["act", act])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", t.display()))
            .env("HOME", &home)
            .env("GATO_INPUT_FILE", "~/Music/a.wav");
        if let Some(d) = env_run {
            c.env("XDG_RUNTIME_DIR", d);
        }
        c.status().unwrap().code().unwrap()
    };
    // No runtime dir, or one that is not a directory: exit 2, nothing played, no /tmp fallback.
    std::fs::write(t.join("file"), "x").unwrap();
    for bad in [None, Some(t.join("missing")), Some(t.join("file"))] {
        assert_eq!(go("play", bad.as_deref()), 2);
        assert_eq!(go("stop", bad.as_deref()), 2);
    }
    assert!(!rec.exists(), "pw-play must not run without a runtime dir");
    // A normal play leaves one private pid file.
    let run_dir = home.join("run");
    assert_eq!(go("play", Some(&run_dir)), 0);
    let pf = std::fs::read_dir(&run_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::metadata(&pf).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let first: u32 = std::fs::read_to_string(&pf)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // A symlink planted at the pid file is replaced, never written through or read.
    let victim = t.join("victim");
    std::fs::write(&victim, "keep me\n").unwrap();
    std::fs::remove_file(&pf).unwrap();
    std::os::unix::fs::symlink(&victim, &pf).unwrap();
    assert_eq!(go("play", Some(&run_dir)), 0);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me\n");
    assert!(!std::fs::symlink_metadata(&pf)
        .unwrap()
        .file_type()
        .is_symlink());
    let second: u32 = std::fs::read_to_string(&pf)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_ne!(first, second);
    // A pid file with junk (not a short line of digits) is ignored and replaced.
    for junk in ["12 34", "1x", "99999999999999999999", &"7".repeat(500)] {
        std::fs::write(&pf, junk).unwrap();
        assert_eq!(go("stop", Some(&run_dir)), 0);
        assert!(!pf.exists(), "{junk:?}");
    }
    assert_eq!(std::fs::read_dir(&run_dir).unwrap().count(), 0);
    // Clean up the two players that are still running.
    for pid in [first, second] {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
}

/// Whether `pid` is a live process. A killed child that nobody reaps stays in /proc as a zombie
/// (state `Z`), which is what happens in a CI container whose PID 1 does not reap orphans.
fn running(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(") ")
            .map(|(_, rest)| !rest.starts_with('Z'))
            .unwrap_or(true),
        Err(_) => false,
    }
}
