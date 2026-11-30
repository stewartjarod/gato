//! The `mpris` state behavior: `{title, artist, album, status, art, position, length, player}`.
//!
//! `player` is `active` (default: the most recently changed player that is `Playing`, else the
//! most recently changed one) or a bus-name suffix (`spotify` matches
//! `org.mpris.MediaPlayer2.spotify` and `org.mpris.MediaPlayer2.spotify.instance_1`). With no
//! player the state is `{"status": "Stopped"}`. `position` and `length` are whole seconds;
//! players do not signal position, so it is as of the last change. `art` is a file in the art
//! cache: a `file://` image copied in by [`art::copy_local`] or an `https://` one from a public host
//! downloaded by [`art::fetch`] (failures are retried after 5 minutes).
//!
//! All mpris sources share one `busctl --user --json=short monitor` child, matching
//! `PropertiesChanged` on `/org/mpris/MediaPlayer2` and mpris `NameOwnerChanged`. Signals come
//! from unique names, so any signal (and each start of the child) triggers one coalesced rescan
//! of every player with `busctl get-property` (2 s deadline each), at most every 200 ms.

use super::art;
use super::shared::{self, Emit, OnDrop, Subscribers};
use super::stream::{self, Fold, Framing, StreamEvent, StreamHandle};
use super::SourceSpec;
use crate::actions::run_bounded_capped;
use crate::paths;
use crate::render::LiveOutcome;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const OBJECT: &str = "/org/mpris/MediaPlayer2";
const BUSCTL_TIMEOUT: Duration = Duration::from_secs(2);
const BUSCTL_CAP: usize = 256 * 1024;
/// Largest monitor line (a signal with big metadata).
const LINE_CAP: usize = 1024 * 1024;
const MIN_SCAN_GAP: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Player {
    /// The bus name after `org.mpris.MediaPlayer2.`.
    pub name: String,
    pub status: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_url: Option<String>,
    pub position_us: Option<i64>,
    pub length_us: Option<i64>,
}

impl Player {
    /// Everything but the position (which moves on its own).
    fn same_as(&self, o: &Player) -> bool {
        Player {
            position_us: None,
            ..self.clone()
        } == Player {
            position_us: None,
            ..o.clone()
        }
    }
}

/// Parse `busctl --json=short get-property <name> … PlaybackStatus Metadata Position` output
/// (one JSON value per line, in that order). `None` without a status.
pub fn parse_player(name: &str, text: &str) -> Option<Player> {
    let mut lines = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let status = lines.next()?.get("data")?.as_str()?.to_string();
    let meta = lines.next().unwrap_or(Value::Null);
    let position = lines.next();
    let field = |k: &str| {
        meta.get("data")
            .and_then(|d| d.get(k))
            .and_then(|f| f.get("data"))
    };
    let text = |k: &str| field(k).and_then(Value::as_str).unwrap_or("").to_string();
    let artist = match field("xesam:artist") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    Some(Player {
        name: name.strip_prefix(PREFIX).unwrap_or(name).to_string(),
        status,
        title: text("xesam:title"),
        artist,
        album: text("xesam:album"),
        art_url: field("mpris:artUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        position_us: position.and_then(|p| p.get("data")?.as_i64()),
        length_us: field("mpris:length").and_then(Value::as_i64),
    })
}

/// The player a source shows. `recent` lists player names, most recently changed first.
pub fn pick<'a>(players: &'a [Player], param: &str, recent: &[String]) -> Option<&'a Player> {
    if param.is_empty() || param == "active" {
        let rank = |p: &Player| {
            recent
                .iter()
                .position(|n| n == &p.name)
                .unwrap_or(usize::MAX)
        };
        let mut ordered: Vec<&Player> = players.iter().collect();
        ordered.sort_by_key(|p| (rank(p), p.name.clone()));
        return ordered
            .iter()
            .find(|p| p.status == "Playing")
            .or(ordered.first())
            .copied();
    }
    players
        .iter()
        .find(|p| p.name == param || p.name.starts_with(&format!("{param}.")))
}

#[derive(Default)]
struct Snapshot {
    players: Vec<Player>,
    recent: Vec<String>,
}

impl Snapshot {
    /// Take a new scan: players that are new or changed move to the front of `recent`.
    fn update(&mut self, players: Vec<Player>) {
        for p in &players {
            let changed = !self
                .players
                .iter()
                .any(|o| o.name == p.name && o.same_as(p));
            if changed {
                self.recent.retain(|n| n != &p.name);
                self.recent.insert(0, p.name.clone());
            }
        }
        self.recent.retain(|n| players.iter().any(|p| &p.name == n));
        self.players = players;
    }
}

/// What a subscriber asked for: `active` or a bus-name suffix.
#[derive(Debug, Clone)]
pub struct MprisParam {
    player: String,
}

struct Inner {
    base_path: OsString,
    art_dir: PathBuf,
    snapshot: Mutex<Snapshot>,
    /// Set once the first scan finished (a late subscriber then gets a state at once).
    scanned: Mutex<Option<Instant>>,
    subs: Subscribers<MprisParam>,
    /// Art URLs that failed recently.
    failed_art: Mutex<art::FailCache>,
}

/// The shared monitor.
pub struct Monitor {
    inner: Arc<Inner>,
    child: Mutex<Option<StreamHandle>>,
}

impl Monitor {
    pub fn new(base_path: OsString, art_dir: PathBuf) -> Monitor {
        Monitor {
            inner: Arc::new(Inner {
                base_path,
                art_dir,
                snapshot: Mutex::default(),
                scanned: Mutex::new(None),
                subs: Subscribers::default(),
                failed_art: Mutex::default(),
            }),
            child: Mutex::new(None),
        }
    }

    fn start_child(&self) -> StreamHandle {
        let base_path = self.inner.base_path.clone();
        let make = move || {
            let exe = paths::find_in(&base_path, "busctl").ok_or("busctl is not installed")?;
            let mut cmd = Command::new(exe);
            cmd.args(["--user", "--json=short", "monitor", "--match"])
                .arg(format!(
                    "type='signal',interface='org.freedesktop.DBus.Properties',\
                     member='PropertiesChanged',path='{OBJECT}',\
                     arg0='org.mpris.MediaPlayer2.Player'"
                ))
                .arg("--match")
                .arg(
                    "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',\
                     member='NameOwnerChanged',arg0namespace='org.mpris.MediaPlayer2'",
                );
            Ok(cmd)
        };
        let inner = self.inner.clone();
        stream::start(make, Framing::Lines(LINE_CAP), Rescan, move |ev| match ev {
            StreamEvent::Data(_) => {
                inner.rescan();
                inner.distribute(None);
            }
            StreamEvent::Failed(msg) => inner.subs.with(|m| {
                for sub in m.values_mut() {
                    sub.send(LiveOutcome::Failed(format!("busctl monitor: {msg}")));
                }
            }),
        })
    }
}

/// Every signal, and every (re)start of the monitor, asks for a rescan.
struct Rescan;

impl Fold for Rescan {
    fn restart(&mut self) -> Option<String> {
        Some(String::new())
    }

    fn item(&mut self, _: String) -> Option<String> {
        Some(String::new())
    }
}

impl Inner {
    fn busctl(&self, args: &[&str]) -> Option<String> {
        let exe = paths::find_in(&self.base_path, "busctl")?;
        let mut cmd = Command::new(exe);
        cmd.args(["--user", "--json=short"]).args(args);
        let out = run_bounded_capped(&mut cmd, BUSCTL_TIMEOUT, BUSCTL_CAP).ok()?;
        // A player without Position fails after printing the rest: keep what it printed.
        (!out.timed_out).then_some(out.stdout)
    }

    /// Read every player (on the forwarder thread; at most every [`MIN_SCAN_GAP`]).
    fn rescan(&self) {
        if let Some(at) = *self.scanned.lock().unwrap() {
            if let Some(wait) = MIN_SCAN_GAP.checked_sub(at.elapsed()) {
                thread::sleep(wait);
            }
        }
        let names = self
            .busctl(&[
                "call",
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ListNames",
            ])
            .and_then(|t| serde_json::from_str::<Value>(t.trim()).ok())
            .and_then(|v| v.pointer("/data/0").cloned())
            .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
            .unwrap_or_default();
        let mut players: Vec<Player> = names
            .iter()
            .filter(|n| n.starts_with(PREFIX))
            .filter_map(|n| {
                let props = [
                    "get-property",
                    n,
                    OBJECT,
                    "org.mpris.MediaPlayer2.Player",
                    "PlaybackStatus",
                    "Metadata",
                    "Position",
                ];
                parse_player(n, &self.busctl(&props)?)
            })
            .collect();
        players.sort_by(|a, b| a.name.cmp(&b.name));
        self.snapshot.lock().unwrap().update(players);
        *self.scanned.lock().unwrap() = Some(Instant::now());
    }

    /// Send each subscriber (or just `only`) its state. States (and art downloads) are worked
    /// out without holding the subscriber lock, which the hub thread also takes.
    fn distribute(&self, only: Option<u64>) {
        let wanted: Vec<(u64, MprisParam)> = self.subs.with(|m| {
            m.iter()
                .filter(|(id, _)| only.is_none_or(|o| o == **id))
                .map(|(id, s)| (*id, s.param.clone()))
                .collect()
        });
        let states: Vec<(u64, Value)> = wanted
            .into_iter()
            .map(|(id, p)| (id, self.state_for(&p)))
            .collect();
        self.subs.with(|m| {
            for (id, v) in states {
                if let Some(sub) = m.get_mut(&id) {
                    sub.send(shared::state(v));
                }
            }
        });
    }

    fn state_for(&self, param: &MprisParam) -> Value {
        let player = {
            let snap = self.snapshot.lock().unwrap();
            pick(&snap.players, &param.player, &snap.recent).cloned()
        };
        let Some(p) = player else {
            return json!({"status": "Stopped"});
        };
        let mut v = json!({
            "player": p.name,
            "status": p.status,
            "title": p.title,
            "artist": p.artist,
            "album": p.album,
        });
        if let Some(us) = p.position_us {
            v["position"] = json!(us.max(0) / 1_000_000);
        }
        if let Some(us) = p.length_us {
            v["length"] = json!(us.max(0) / 1_000_000);
        }
        if let Some(art) = p.art_url.as_deref().and_then(|u| self.art(u)) {
            v["art"] = json!(art);
        }
        v
    }

    fn art(&self, url: &str) -> Option<String> {
        let found = if let Some(path) = url.strip_prefix("file://") {
            art::copy_local(Path::new(&percent_decode(path)?), &self.art_dir)
        } else {
            let now = Instant::now();
            if !self.failed_art.lock().unwrap().should_try(url, now) {
                return None;
            }
            let got = art::fetch(url, &self.base_path, &self.art_dir);
            if got.is_none() {
                self.failed_art.lock().unwrap().failed(url, now);
            }
            got
        };
        found.map(|p| p.to_string_lossy().into_owned())
    }
}

/// Decode `%XX` escapes in a file URL path; `None` for a bad escape or a NUL.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    if out.contains(&0) {
        return None;
    }
    String::from_utf8(out).ok()
}

/// Start an mpris source: subscribe to the shared monitor (starting it if this is the first).
/// A late subscriber gets its state from the last scan at once (on a thread: art may download).
pub fn subscribe(monitor: &Arc<Monitor>, spec: &SourceSpec, emit: Emit) -> Result<OnDrop, String> {
    let param = MprisParam {
        player: spec
            .param_text("player")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "active".into()),
    };
    let (id, first) = monitor.inner.subs.add(param, emit);
    if first {
        *monitor.child.lock().unwrap() = Some(monitor.start_child());
    } else if monitor.inner.scanned.lock().unwrap().is_some() {
        let inner = monitor.inner.clone();
        thread::spawn(move || inner.distribute(Some(id)));
    }
    let monitor = monitor.clone();
    Ok(OnDrop::new(move || {
        if let (_, true) = monitor.inner.subs.remove(id) {
            monitor.child.lock().unwrap().take();
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/mpris")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn mpris_picks_playing_player() {
        let quiet = parse_player(&format!("{PREFIX}quiet"), &fixture("paused.jsonl")).unwrap();
        let loud = parse_player(
            &format!("{PREFIX}loud.instance_1"),
            &fixture("playing.jsonl"),
        )
        .unwrap();
        assert_eq!(quiet.name, "quiet");
        assert_eq!(quiet.status, "Paused");
        assert_eq!(quiet.length_us, Some(193_215_986));
        assert_eq!(loud.artist, "Band One, Band Two");
        assert_eq!(
            loud.art_url.as_deref(),
            Some("https://art.example.test/cover.jpg")
        );
        let players = vec![loud.clone(), quiet.clone()];
        // Quiet changed last, but loud is playing.
        let recent = vec!["quiet".to_string(), "loud.instance_1".to_string()];
        assert_eq!(pick(&players, "active", &recent).unwrap().name, loud.name);
        // Nothing playing: the most recent one.
        let paused_loud = Player {
            status: "Paused".into(),
            ..loud.clone()
        };
        let both = vec![paused_loud, quiet.clone()];
        assert_eq!(pick(&both, "active", &recent).unwrap().name, "quiet");
        // By suffix, with or without an instance part.
        assert_eq!(pick(&players, "loud", &recent).unwrap().name, loud.name);
        assert_eq!(pick(&players, "quiet", &recent).unwrap().name, "quiet");
        assert!(pick(&players, "qui", &recent).is_none());
        assert!(pick(&[], "active", &recent).is_none());
    }

    #[test]
    fn changed_players_become_recent() {
        let a = Player {
            name: "a".into(),
            status: "Paused".into(),
            ..Player::default()
        };
        let b = Player {
            name: "b".into(),
            ..a.clone()
        };
        let mut snap = Snapshot::default();
        snap.update(vec![a.clone(), b.clone()]);
        assert_eq!(snap.recent, vec!["b", "a"]);
        // A position change alone is not a change.
        let a_moved = Player {
            position_us: Some(5),
            ..a.clone()
        };
        snap.update(vec![a_moved.clone(), b.clone()]);
        assert_eq!(snap.recent, vec!["b", "a"]);
        let a_playing = Player {
            status: "Playing".into(),
            ..a_moved
        };
        snap.update(vec![a_playing, b]);
        assert_eq!(snap.recent, vec!["a", "b"]);
        snap.update(vec![]);
        assert!(snap.recent.is_empty());
    }

    #[test]
    fn file_urls_decode() {
        assert_eq!(percent_decode("/a%20b.png").unwrap(), "/a b.png");
        assert!(percent_decode("/a%2").is_none());
        assert!(percent_decode("/a%00").is_none());
    }
}
