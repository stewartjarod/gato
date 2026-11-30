//! Rendering: palette, icon resolution, key/strip/info-bar images.
//!
//! Everything is drawn at the model's logical size as RGB; `elgato-streamdeck` handles
//! rotation, mirroring and JPEG/BMP encoding per model. Text and Nerd Font glyphs use
//! `ab_glyph`; the font is found through fontconfig at runtime, never by a hardcoded path.

use crate::config::{KeyCfg, StripCfg};
use crate::face::report_from;
use crate::paths::expand_tilde;
use crate::resolve::Resolved;
use ab_glyph::{point, Font, FontVec, PxScale, ScaleFont};
use image::imageops::{self, FilterType};
use image::{AnimationDecoder, Rgb as ImgRgb, RgbImage, RgbaImage};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::BufReader;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// Most frames decoded from one animated GIF.
pub const MAX_FRAMES: usize = 150;
/// Animated keys never update faster than this (15 fps).
pub const MIN_FRAME_DELAY: Duration = Duration::from_millis(66);

/// An 8-bit RGB colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub [u8; 3]);

impl Rgb {
    /// Parse `#rgb` or `#rrggbb`.
    pub fn parse(s: &str) -> Option<Rgb> {
        let hex = s.strip_prefix('#')?;
        let digits: Vec<u8> = hex
            .chars()
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect::<Option<Vec<u8>>>()?;
        match digits.as_slice() {
            [r, g, b] => Some(Rgb([r * 17, g * 17, b * 17])),
            [r1, r2, g1, g2, b1, b2] => Some(Rgb([r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2])),
            _ => None,
        }
    }

    /// Mix toward `other` by `t` (0 = self, 1 = other).
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let mut out = [0u8; 3];
        for (k, slot) in out.iter_mut().enumerate() {
            let (a, b) = (self.0[k] as f32, other.0[k] as f32);
            *slot = (a + (b - a) * t).round() as u8;
        }
        Rgb(out)
    }

    /// WCAG relative luminance (0..=1).
    pub fn luminance(self) -> f32 {
        let lin = |c: u8| {
            let c = c as f32 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.0[0]) + 0.7152 * lin(self.0[1]) + 0.0722 * lin(self.0[2])
    }

    /// Scale brightness by `factor` (0..=1).
    pub fn dim(self, factor: f32) -> Rgb {
        Rgb(self.0.map(|c| (c as f32 * factor).round() as u8))
    }

    fn img(self) -> ImgRgb<u8> {
        ImgRgb(self.0)
    }
}

/// The five theme colours pushed by the shell (`theme` op).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub background: Rgb,
    pub foreground: Rgb,
    pub accent: Rgb,
    pub muted: Rgb,
    pub urgent: Rgb,
}

impl Default for Palette {
    fn default() -> Self {
        Palette {
            background: Rgb([0x1e, 0x1e, 0x2e]),
            foreground: Rgb([0xcd, 0xd6, 0xf4]),
            accent: Rgb([0xcb, 0xa6, 0xf7]),
            muted: Rgb([0x6c, 0x70, 0x86]),
            urgent: Rgb([0xf3, 0x8b, 0xa8]),
        }
    }
}

impl Palette {
    /// The five colours as `#rrggbb`, keyed by name.
    pub fn to_hex_map(&self) -> std::collections::BTreeMap<String, String> {
        let hex = |c: Rgb| format!("#{:02x}{:02x}{:02x}", c.0[0], c.0[1], c.0[2]);
        [
            ("background", self.background),
            ("foreground", self.foreground),
            ("accent", self.accent),
            ("muted", self.muted),
            ("urgent", self.urgent),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), hex(v)))
        .collect()
    }

    /// Text colour on `bg`: the lighter of foreground/background on anything but a bright colour (the
    /// old status tiles drew white on every key colour), the darker on bright bands and the accent.
    pub fn ink_on(&self, bg: Rgb) -> Rgb {
        let (light, dark) = if self.foreground.luminance() >= self.background.luminance() {
            (self.foreground, self.background)
        } else {
            (self.background, self.foreground)
        };
        if bg.luminance() <= 0.28 {
            light
        } else {
            dark
        }
    }

    /// The palette keys draw with. Keys stay dark whatever the desktop theme, as the old status tiles
    /// were: the darker of background/foreground is the base (pushed toward black when it is a light
    /// theme's slate text colour) and the lighter is the text. Accent, muted and urgent are kept.
    pub fn for_keys(&self) -> Palette {
        let (light, dark) = if self.foreground.luminance() >= self.background.luminance() {
            (self.foreground, self.background)
        } else {
            (self.background, self.foreground)
        };
        let background = if dark.luminance() > 0.03 {
            dark.mix(Rgb([0, 0, 0]), 0.6)
        } else {
            dark
        };
        // Text leans to white: the old tiles drew pure white, and a pastel theme foreground reads dim.
        Palette {
            background,
            foreground: light.mix(Rgb([255, 255, 255]), 0.6),
            ..*self
        }
    }

    /// A colour as written in a config or report: `#rgb`/`#rrggbb`, or a theme word
    /// (`accent`, `muted`, `urgent`, `foreground`, `background`).
    pub fn colour(&self, s: &str) -> Option<Rgb> {
        match s.trim() {
            "accent" => Some(self.accent),
            "muted" => Some(self.muted),
            "urgent" => Some(self.urgent),
            "foreground" => Some(self.foreground),
            "background" => Some(self.background),
            other => Rgb::parse(other),
        }
    }

    /// Apply a partial palette on top of this one. Unknown names are ignored; a bad colour is an error.
    pub fn with_overrides(&self, map: &BTreeMap<String, String>) -> Result<Palette, String> {
        let mut out = *self;
        for (name, value) in map {
            let slot = match name.as_str() {
                "background" => &mut out.background,
                "foreground" => &mut out.foreground,
                "accent" => &mut out.accent,
                "muted" => &mut out.muted,
                "urgent" => &mut out.urgent,
                _ => continue,
            };
            *slot = Rgb::parse(value)
                .ok_or_else(|| format!("palette.{name}: '{value}' is not #rgb or #rrggbb"))?;
        }
        Ok(out)
    }
}

/// An icon candidate that resolved to something drawable.
#[derive(Debug, Clone, PartialEq)]
pub enum IconSrc {
    /// A Nerd Font glyph (first character of `glyph:`).
    Glyph(char),
    /// An image file (PNG, JPEG, BMP, WebP, SVG or GIF). `mtime` lets a changed file redraw.
    File {
        path: PathBuf,
        mtime: Option<SystemTime>,
    },
}

/// Everything needed to draw one key. Comparing two values tells whether a redraw is needed.
///
/// A key is a tile of four optional slots, top to bottom: a small title, the middle (large
/// value text or an icon), up to two caption lines, and a coloured band along the bottom edge.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyVisual {
    pub bg: Rgb,
    pub fg: Rgb,
    pub icon: Option<IconSrc>,
    /// Glyph colour when it differs from `fg` (the red record dot).
    pub icon_fg: Option<Rgb>,
    /// Small text along the top edge (a ticker or repo name).
    pub title: Option<String>,
    /// Large middle text: a value, or the alarm `!`. Drawn instead of the icon when both are set.
    pub center: Option<String>,
    /// Caption lines under the middle; at most two are drawn.
    pub lines: Vec<String>,
    /// Coloured strip along the bottom edge with its own text (a price change, a warning).
    pub band: Option<Band>,
    /// Whole key in the accent colour (identify flash).
    pub solid: bool,
    /// Progress bar along the bottom edge.
    pub progress: Option<Progress>,
}

/// A bar along the bottom edge: `pct` (0-100) of the width filled with `fill` over `track`.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub pct: f32,
    pub fill: Rgb,
    pub track: Rgb,
}

impl Default for KeyVisual {
    fn default() -> Self {
        KeyVisual {
            bg: Rgb([0, 0, 0]),
            fg: Rgb([255, 255, 255]),
            icon: None,
            icon_fg: None,
            title: None,
            center: None,
            lines: Vec::new(),
            band: None,
            solid: false,
            progress: None,
        }
    }
}

/// The bottom band of a key.
#[derive(Debug, Clone, PartialEq)]
pub struct Band {
    pub text: String,
    pub bg: Rgb,
    pub fg: Rgb,
}

/// One touch-strip segment (dial `i`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SegmentVisual {
    pub label: Option<String>,
    pub value: Option<String>,
    /// 0-100; draws a bar under the value, in place of any value bar.
    pub progress: Option<f32>,
}

/// Result of a live-source run, as the daemon keeps it.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveOutcome {
    Ok(LiveReport),
    /// The run failed (non-zero exit, timeout, bad JSON). Shows the "!" state.
    Failed(String),
}

/// The JSON a live source prints. Every field is optional.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LiveReport {
    /// Top line; defaults to the key's label when the report has a `value` or a band.
    pub title: Option<String>,
    /// Large middle text.
    pub value: Option<String>,
    /// Caption lines, separated by `\n`. One line follows the key's label when that is not the title;
    /// two lines replace it.
    pub text: Option<String>,
    pub icon: Option<String>,
    pub icon_color: Option<String>,
    /// Key background.
    pub color: Option<String>,
    /// Bottom band text and colour.
    pub band: Option<String>,
    pub band_color: Option<String>,
    /// A bool lights or dims the key; any other value is meaning for scripts, never drawn.
    pub state: Option<Value>,
    /// Percent done (0-100): a bar along the bottom edge, filled in `band_color` or the accent.
    pub progress: Option<f32>,
    /// The whole JSON object the source printed: a block control's `state`. Never drawn as is.
    pub data: Option<Value>,
}

/// Turn a state value into the text shown on a key or segment.
pub fn value_text(v: &Value) -> String {
    match v {
        Value::Bool(true) => "On".into(),
        Value::Bool(false) => "Off".into(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 => format!("{}", f as i64),
            Some(f) => format!("{f:.1}"),
            None => n.to_string(),
        },
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Resolve an icon spec (`glyph:X|file:~/a.png|...`) to the first candidate that exists. A
/// `file:` must be a regular file (symlinks are followed); `asset:` needs a block (see
/// [`block_icon`]).
pub fn resolve_icon(spec: &str) -> Option<IconSrc> {
    spec.split('|').map(str::trim).find_map(|candidate| {
        if let Some(rest) = candidate.strip_prefix("glyph:") {
            rest.chars().next().map(IconSrc::Glyph)
        } else if let Some(rest) = candidate.strip_prefix("file:") {
            icon_file(expand_tilde(rest.trim()))
        } else {
            None
        }
    })
}

/// A regular file as an icon source.
fn icon_file(path: PathBuf) -> Option<IconSrc> {
    let meta = std::fs::metadata(&path).ok()?;
    meta.is_file().then(|| IconSrc::File {
        path,
        mtime: meta.modified().ok(),
    })
}

/// Resolve a block control's icon spec. `asset:<file>` is a file inside the block folder
/// (relative, no `..`, and still inside after symlinks). A `file:` path a block provides (fixed
/// or templated from state) must be in the art cache or pass [`crate::scope::check_file_for`];
/// `deck_icon` marks the deck.json `icon` the user typed, which only needs to be a regular file.
/// `url:<https url>` is whatever `url_icon` has in the art cache for it (see
/// [`crate::sources::art::UrlIcons`]); not there yet, the next candidate is tried.
pub fn block_icon(
    spec: &str,
    dir: Option<&Path>,
    deck_icon: bool,
    url_icon: &dyn Fn(&str) -> Option<PathBuf>,
) -> Option<IconSrc> {
    spec.split('|').map(str::trim).find_map(|candidate| {
        if let Some(rest) = candidate.strip_prefix("url:") {
            icon_file(url_icon(rest.trim())?)
        } else if let Some(rest) = candidate.strip_prefix("asset:") {
            let rel = Path::new(rest.trim());
            let dir = std::fs::canonicalize(dir?).ok()?;
            let plain = rel
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
            if rest.trim().is_empty() || !plain {
                return None;
            }
            let path = std::fs::canonicalize(dir.join(rel)).ok()?;
            if !path.starts_with(&dir) {
                return None;
            }
            icon_file(path)
        } else if let Some(rest) = candidate.strip_prefix("file:") {
            let path = expand_tilde(rest.trim());
            if deck_icon {
                return icon_file(path);
            }
            let art = std::fs::canonicalize(crate::sources::art::default_dir()).ok();
            let resolved = std::fs::canonicalize(&path).ok()?;
            let in_art = art.is_some_and(|a| resolved.starts_with(a));
            if !in_art && crate::scope::check_file_for(&path, dir).is_err() {
                return None;
            }
            icon_file(resolved)
        } else {
            resolve_icon(candidate)
        }
    })
}

/// Build the visual for a configured key from its config, the pushed state, the live result and the palette.
///
/// The key's label survives a live report: it becomes the title when the report has a `value` or
/// a band (a ticker reads SPY over its price), otherwise the first caption line (a toggle reads Mic
/// over ON). A report's own `title`, or a two-line `text`, takes its place.
pub fn key_visual(
    cfg: Option<&KeyCfg>,
    states: &BTreeMap<String, Value>,
    live: Option<&LiveOutcome>,
    pal: &Palette,
    flash: bool,
) -> KeyVisual {
    key_visual_with(cfg, states, live, pal, flash, &resolve_icon)
}

/// [`key_visual`] with the icon spec resolved by `icon` (a block control scopes its files).
fn key_visual_with(
    cfg: Option<&KeyCfg>,
    states: &BTreeMap<String, Value>,
    live: Option<&LiveOutcome>,
    pal: &Palette,
    flash: bool,
    icon: &dyn Fn(&str) -> Option<IconSrc>,
) -> KeyVisual {
    if flash {
        return KeyVisual {
            bg: pal.accent,
            fg: pal.background,
            solid: true,
            ..KeyVisual::default()
        };
    }
    let label = cfg
        .and_then(|c| c.label.clone())
        .filter(|s| !s.trim().is_empty());
    if let Some(LiveOutcome::Failed(_)) = live {
        return KeyVisual {
            bg: pal.urgent,
            fg: pal.ink_on(pal.urgent),
            title: label,
            center: Some("!".into()),
            ..KeyVisual::default()
        };
    }
    let report = match live {
        Some(LiveOutcome::Ok(r)) => Some(r),
        _ => None,
    };
    let field = |f: fn(&LiveReport) -> &Option<String>| {
        report
            .and_then(|r| f(r).clone())
            .filter(|s| !s.trim().is_empty())
    };
    let icon_spec = field(|r| &r.icon).or_else(|| cfg.and_then(|c| c.icon.clone()));
    let color = field(|r| &r.color).or_else(|| cfg.and_then(|c| c.color.clone()));
    let explicit = color.as_deref().and_then(|c| pal.colour(c));

    // A live report's state only lights or dims the key; a pushed state may also be the value.
    let mut center = field(|r| &r.value);
    let mut lit = None;
    match report.and_then(|r| r.state.clone()) {
        Some(Value::Bool(b)) => lit = Some(b),
        Some(_) => {}
        None => match cfg
            .and_then(|c| c.state_from.as_deref())
            .and_then(|k| states.get(k))
        {
            None | Some(Value::Null) => {}
            Some(Value::Bool(b)) => lit = Some(*b),
            Some(v) => {
                if center.is_none() {
                    center = Some(value_text(v));
                }
            }
        },
    }

    let band_text = field(|r| &r.band);
    let text_lines: Vec<String> = field(|r| &r.text)
        .map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut title = field(|r| &r.title);
    let mut lines: Vec<String> = Vec::new();
    if title.is_none() && (center.is_some() || band_text.is_some()) && report.is_some() {
        title = label;
    } else if title.is_none() && text_lines.len() < 2 {
        lines.extend(label);
    }
    lines.extend(text_lines);

    let (bg, fg) = match lit {
        Some(true) => {
            let bg = explicit.unwrap_or(pal.accent);
            (bg, pal.ink_on(bg))
        }
        // Off keeps its colour; the text fades into it like the old grey "OFF" tiles.
        Some(false) => match explicit {
            Some(c) => (c, pal.ink_on(c).mix(c, 0.4)),
            None => (pal.background.mix(pal.muted, 0.25), pal.muted),
        },
        None => {
            let bg = explicit.unwrap_or(pal.background);
            (bg, pal.ink_on(bg))
        }
    };
    let band_color = field(|r| &r.band_color)
        .as_deref()
        .and_then(|c| pal.colour(c));
    let band = band_text.map(|text| {
        let bg = band_color.unwrap_or(pal.muted);
        Band {
            text,
            bg,
            fg: pal.ink_on(bg),
        }
    });
    KeyVisual {
        bg,
        fg,
        icon: icon_spec.as_deref().and_then(icon),
        icon_fg: field(|r| &r.icon_color)
            .as_deref()
            .and_then(|c| pal.colour(c)),
        title,
        center,
        lines,
        band,
        solid: false,
        progress: report.and_then(|r| r.progress).map(|pct| Progress {
            pct: pct.clamp(0.0, 100.0),
            fill: band_color.unwrap_or(pal.accent),
            track: pal.muted,
        }),
    }
}

/// The alarm face: urgent key, `!`, and `title` along the top.
pub fn alarm_visual(title: Option<String>, pal: &Palette, flash: bool) -> KeyVisual {
    let cfg = KeyCfg {
        label: title,
        ..KeyCfg::default()
    };
    key_visual(
        Some(&cfg),
        &BTreeMap::new(),
        Some(&LiveOutcome::Failed(String::new())),
        pal,
        flash,
    )
}

/// Visual of a resolved control.
///
/// An `Err` control and a failed source draw the alarm face. A v1 inline key goes through
/// [`key_visual`] untouched, with `live` as today. A block control draws its render slots
/// against `state`, the JSON its source produced (`{}` when it has none; for a program source,
/// the report object); `live` is only consulted there for `Failed`.
pub fn control_visual(
    rc: &Resolved,
    live: Option<&LiveOutcome>,
    state: Option<&Value>,
    states: &BTreeMap<String, Value>,
    pal: &Palette,
    flash: bool,
) -> KeyVisual {
    let art = crate::sources::art::default_dir();
    let cached = |url: &str| crate::sources::art::cached(url, &art);
    control_visual_with(rc, live, state, states, pal, flash, &cached)
}

/// [`control_visual`] with `url:` icons looked up by `url_icon` (the daemon's fetcher; the
/// plain one only reads the art cache).
pub fn control_visual_with(
    rc: &Resolved,
    live: Option<&LiveOutcome>,
    state: Option<&Value>,
    states: &BTreeMap<String, Value>,
    pal: &Palette,
    flash: bool,
    url_icon: &dyn Fn(&str) -> Option<PathBuf>,
) -> KeyVisual {
    let rc = match rc {
        Ok(rc) => rc,
        Err(_) => return alarm_visual(None, pal, flash),
    };
    if let Some(k) = &rc.inline {
        return key_visual(Some(k), states, live, pal, flash);
    }
    let empty = Value::Object(Default::default());
    let state = state.unwrap_or(&empty);
    let report = report_from(rc, state);
    if let Some(LiveOutcome::Failed(_)) = live {
        return alarm_visual(report.title, pal, flash);
    }
    // A block's `url:` icon may reach only the block's `hosts`, checked on the rendered URL
    // (state may fill in any part of it); the icon the user typed in deck.json may name any
    // host the art policy allows.
    let scoped = |url: &str| {
        if !rc.deck_icon {
            if crate::scope::check_url(url, &rc.hosts).is_err() {
                log::debug!("icon: a url: icon outside the block's hosts is not fetched");
                return None;
            }
        }
        url_icon(url)
    };
    let icon = |spec: &str| block_icon(spec, rc.dir.as_deref(), rc.deck_icon, &scoped);
    key_visual_with(
        None,
        states,
        Some(&LiveOutcome::Ok(report)),
        pal,
        flash,
        &icon,
    )
}

/// Visual of an unconfigured deck's key 0: the page name and the serial tail as a hint.
pub fn blank_home_visual(idx: u8, serial_tail: &str, pal: &Palette) -> KeyVisual {
    let mut v = KeyVisual {
        bg: pal.background,
        fg: pal.foreground,
        ..KeyVisual::default()
    };
    if idx == 0 {
        v.center = Some("Home".into());
        v.lines = vec![format!("...{serial_tail}")];
    }
    v
}

/// Segment visuals for a strip from its config and the pushed state.
pub fn segment_visual(
    strip: Option<&StripCfg>,
    dial_label: Option<&str>,
    dial_value: Option<&str>,
    states: &BTreeMap<String, Value>,
) -> SegmentVisual {
    let label = strip
        .and_then(|s| s.label.clone())
        .or_else(|| dial_label.map(str::to_string));
    let value_key = strip.and_then(|s| s.value_from.as_deref()).or(dial_value);
    let value = value_key
        .and_then(|k| states.get(k))
        .filter(|v| !v.is_null())
        .map(value_text);
    SegmentVisual {
        label,
        value,
        progress: None,
    }
}

/// Where each slot of a key goes. Units are the old status tiles' 72 px grid, scaled to the key.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Slot {
    cy: f32,
    size: f32,
}

#[derive(Debug, Clone, PartialEq)]
struct TileLayout {
    title: Option<Slot>,
    /// Middle box `(top, bottom)`; the value or the icon is centred in it.
    middle: (f32, f32),
    lines: Vec<Slot>,
    /// Band top edge and its text slot.
    band: Option<(f32, Slot)>,
}

fn tile_layout(px: u32, v: &KeyVisual) -> TileLayout {
    let u = px as f32 / 72.0;
    let p = px as f32;
    let n = v.lines.len().min(2);
    let has_middle = v.center.is_some() || v.icon.is_some();
    // Only captions: centre them in the key.
    if !has_middle && v.title.is_none() && v.band.is_none() {
        let lines = match n {
            0 => vec![],
            1 => vec![Slot {
                cy: p / 2.0,
                size: 15.0 * u,
            }],
            _ => vec![
                Slot {
                    cy: 29.0 * u,
                    size: 15.0 * u,
                },
                Slot {
                    cy: 47.0 * u,
                    size: 12.0 * u,
                },
            ],
        };
        return TileLayout {
            title: None,
            middle: (p / 2.0, p / 2.0),
            lines,
            band: None,
        };
    }
    let title = v.title.as_ref().map(|_| Slot {
        cy: 13.0 * u,
        size: 14.0 * u,
    });
    let top = if title.is_some() { 22.0 * u } else { 4.0 * u };
    let band = v.band.as_ref().map(|_| {
        let edge = if n == 0 { 52.0 * u } else { 59.0 * u };
        let size = if n == 0 { 14.0 * u } else { 10.0 * u };
        (
            edge,
            Slot {
                cy: (edge + p) / 2.0 + 0.5 * u,
                size,
            },
        )
    });
    let bottom = band.map(|(edge, _)| edge).unwrap_or(p);
    let lines = match (n, band.is_some()) {
        (0, _) => vec![],
        (1, true) => vec![Slot {
            cy: bottom - 5.0 * u,
            size: 11.0 * u,
        }],
        (1, false) => vec![Slot {
            cy: if title.is_some() { 61.0 * u } else { 59.0 * u },
            size: if title.is_some() { 12.0 * u } else { 13.0 * u },
        }],
        (_, _) => vec![
            Slot {
                cy: bottom - 16.0 * u,
                size: if title.is_some() { 11.0 * u } else { 13.0 * u },
            },
            Slot {
                cy: bottom - 5.5 * u,
                size: 10.0 * u,
            },
        ],
    };
    let mid_bottom = match lines.first() {
        Some(s) => s.cy - s.size / 2.0 - 1.5 * u,
        None => bottom - 2.0 * u,
    };
    TileLayout {
        title,
        middle: (top, mid_bottom.max(top + 8.0 * u)),
        lines,
        band,
    }
}

/// Icon box `(x, y, w, h)` for an image icon: a square centred in the middle slot.
fn icon_box(px: u32, v: &KeyVisual) -> (u32, u32, u32, u32) {
    let (top, bottom) = tile_layout(px, v).middle;
    let side = ((bottom - top) * 0.92).min(px as f32 * 0.84).max(1.0);
    let x = (px as f32 - side) / 2.0;
    let y = (top + bottom - side) / 2.0;
    (x as u32, y as u32, side as u32, side as u32)
}

/// Draws keys, strips and the Neo info bar. Holds the font, which may be absent.
pub struct Renderer {
    font: Option<FontVec>,
}

impl Renderer {
    /// Find a Nerd Font (or a monospace font for plain text) with fontconfig.
    pub fn new() -> Renderer {
        Renderer {
            font: discover_font(),
        }
    }

    /// Renderer with no font: text and glyphs are skipped, icons still draw. For tests.
    pub fn without_font() -> Renderer {
        Renderer { font: None }
    }

    /// Whether any font was found.
    pub fn has_font(&self) -> bool {
        self.font.is_some()
    }

    /// Frames for a key. A static key has one frame; an animated GIF has several with delays.
    pub fn key_frames(&self, px: u32, v: &KeyVisual) -> Vec<(RgbImage, Duration)> {
        if let (Some(IconSrc::File { path, .. }), false, None) = (&v.icon, v.solid, &v.center) {
            let (_, _, w, h) = icon_box(px, v);
            if let Ok(frames) = load_icon_frames(path, w, h) {
                if frames.len() > 1 {
                    return frames
                        .iter()
                        .map(|(f, d)| (self.compose(px, v, Some(f)), *d))
                        .collect();
                }
                if let Some((f, _)) = frames.first() {
                    return vec![(self.compose(px, v, Some(f)), Duration::ZERO)];
                }
            } else {
                log::warn!("icon {} could not be decoded", path.display());
            }
        }
        vec![(self.compose(px, v, None), Duration::ZERO)]
    }

    fn compose(&self, px: u32, v: &KeyVisual, icon: Option<&RgbaImage>) -> RgbImage {
        let mut canvas = RgbImage::from_pixel(px, px, v.bg.img());
        if v.solid || px == 0 {
            return canvas;
        }
        let p = px as f32;
        let u = p / 72.0;
        let max_w = p * 0.92;
        let layout = tile_layout(px, v);
        if let (Some(band), Some((edge, _))) = (&v.band, layout.band) {
            for y in (edge.round() as u32).min(px)..px {
                for x in 0..px {
                    canvas.put_pixel(x, y, band.bg.img());
                }
            }
        }
        if let Some(pr) = &v.progress {
            let h = ((6.0 * u).round() as u32).clamp(1, px);
            let filled = (pr.pct / 100.0 * p).round() as u32;
            for y in px - h..px {
                for x in 0..px {
                    let c = if x < filled { pr.fill } else { pr.track };
                    canvas.put_pixel(x, y, c.img());
                }
            }
        }
        let (top, bottom) = layout.middle;
        let mid_cy = (top + bottom) / 2.0;
        let mid_h = bottom - top;
        if v.center.is_none() {
            if let (Some(IconSrc::File { .. }), Some(img)) = (&v.icon, icon) {
                let (x, y, w, h) = icon_box(px, v);
                blit_center(&mut canvas, img, x, y, w, h);
            }
        }
        let Some(font) = &self.font else {
            return canvas;
        };
        // Slot sizes are em sizes (as the old PIL tiles used); ab_glyph scales by line height.
        let em = em_to_scale(font);
        let secondary = v.fg.mix(v.bg, 0.25);
        if let (Some(title), Some(slot)) = (&v.title, layout.title) {
            draw_text(
                &mut canvas,
                font,
                title,
                p / 2.0,
                slot.cy,
                slot.size * em,
                secondary,
                max_w,
            );
        }
        match (&v.center, &v.icon) {
            (Some(value), _) => {
                // A ticker (value over a band) keeps the old 19 px so a row of prices lines up.
                let cap = if v.band.is_some() && v.lines.is_empty() {
                    19.0
                } else {
                    28.0
                };
                let size = (mid_h * 0.9).min(cap * u);
                draw_text(
                    &mut canvas,
                    font,
                    value,
                    p / 2.0,
                    mid_cy,
                    size * em,
                    v.fg,
                    max_w,
                );
            }
            (None, Some(IconSrc::Glyph(c))) => {
                let size = (mid_h * 0.85).min(32.0 * u);
                draw_glyph(
                    &mut canvas,
                    font,
                    *c,
                    (p / 2.0, mid_cy),
                    size * em,
                    v.icon_fg.unwrap_or(v.fg),
                    (max_w, mid_h),
                );
            }
            _ => {}
        }
        for (i, (line, slot)) in v.lines.iter().zip(&layout.lines).enumerate() {
            let colour = if i == 0 { v.fg } else { v.fg.mix(v.bg, 0.15) };
            draw_text(
                &mut canvas,
                font,
                line,
                p / 2.0,
                slot.cy,
                slot.size * em,
                colour,
                max_w,
            );
        }
        if let (Some(band), Some((_, slot))) = (&v.band, layout.band) {
            draw_text(
                &mut canvas,
                font,
                &band.text,
                p / 2.0,
                slot.cy,
                slot.size * em,
                band.fg,
                max_w,
            );
        }
        canvas
    }

    /// Touch strip image (`w` x `h`): one segment per dial, label on top, value below.
    pub fn strip(&self, w: u32, h: u32, segments: &[SegmentVisual], pal: &Palette) -> RgbImage {
        let mut canvas = RgbImage::from_pixel(w, h, pal.background.img());
        let n = segments.len() as u32;
        if n == 0 {
            return canvas;
        }
        let hf = h as f32;
        for (i, seg) in segments.iter().enumerate() {
            let x0 = i as u32 * w / n;
            let x1 = (i as u32 + 1) * w / n;
            if i > 0 {
                for y in 0..h {
                    canvas.put_pixel(x0, y, pal.muted.img());
                }
            }
            if let Some(pct) = seg.progress {
                let (bx0, bx1) = (x0 + 6, x1.saturating_sub(6).max(x0 + 6));
                let filled = ((bx1 - bx0) as f32 * pct.clamp(0.0, 100.0) / 100.0).round() as u32;
                for y in h.saturating_sub((h / 10).max(2))..h {
                    for x in bx0..bx1.min(w) {
                        let c = if x - bx0 < filled {
                            pal.accent
                        } else {
                            pal.muted
                        };
                        canvas.put_pixel(x, y, c.img());
                    }
                }
            }
            if let Some(font) = &self.font {
                let cx = (x0 + x1) as f32 / 2.0;
                let seg_w = (x1 - x0) as f32;
                if let Some(label) = &seg.label {
                    draw_text(
                        &mut canvas,
                        font,
                        label,
                        cx,
                        hf * 0.28,
                        hf * 0.28,
                        pal.muted,
                        seg_w * 0.9,
                    );
                }
                if let Some(value) = &seg.value {
                    draw_text(
                        &mut canvas,
                        font,
                        value,
                        cx,
                        hf * 0.68,
                        hf * 0.4,
                        pal.foreground,
                        seg_w * 0.9,
                    );
                }
            }
        }
        canvas
    }

    /// Neo info bar: the page name, centred.
    pub fn info_bar(&self, w: u32, h: u32, text: &str, pal: &Palette) -> RgbImage {
        let mut canvas = RgbImage::from_pixel(w, h, pal.background.img());
        if let Some(font) = &self.font {
            draw_text(
                &mut canvas,
                font,
                text,
                w as f32 / 2.0,
                h as f32 / 2.0,
                h as f32 * 0.55,
                pal.foreground,
                w as f32 * 0.95,
            );
        }
        canvas
    }
}

impl Default for Renderer {
    fn default() -> Self {
        Renderer::new()
    }
}

/// `fc-match -f '%{family}\t%{file}' <family>` through `program`, within 2 s and 64 KiB of
/// output; `None` when it cannot run, hangs or prints more (then no further lookup is tried).
fn fc_match(program: &OsStr, family: &str) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(["-f", "%{family}\t%{file}", family]);
    match crate::actions::run_bounded_capped(&mut cmd, Duration::from_secs(2), 64 * 1024) {
        Ok(out) if !out.timed_out => Some(out.stdout),
        Ok(_) => {
            log::warn!("fc-match took over 2 s; giving up on fonts");
            None
        }
        Err(e) => {
            log::warn!("fc-match: {e}");
            None
        }
    }
}

/// The largest font file loaded (Nerd Fonts are a few MiB; CJK fallbacks can reach ~20 MiB).
const MAX_FONT_BYTES: u64 = 32 * 1024 * 1024;

/// Read the font file fontconfig named: a regular file only (a FIFO is never waited on), at most
/// `max` bytes, through [`crate::config::read_regular_capped_bytes`]. `None` on any refusal.
fn read_font_file(path: &Path, max: u64) -> Option<Vec<u8>> {
    match crate::config::read_regular_capped_bytes(path, max, "the font file", "32 MiB") {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            log::debug!("font {}: {e}", path.display());
            None
        }
    }
}

fn discover_font() -> Option<FontVec> {
    // Bold first: the keys are small and read from arm's length (the old status tiles used Bold too).
    let lookups = [
        ("JetBrainsMono Nerd Font:style=Bold", "Nerd"),
        ("JetBrainsMono Nerd Font", "Nerd"),
        ("Symbols Nerd Font Mono", "Nerd"),
        ("monospace", ""),
    ];
    for (family, must_contain) in lookups {
        let text = fc_match(OsStr::new("fc-match"), family)?;
        let mut parts = text.trim_end().splitn(2, '\t');
        let (fam, file) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if file.is_empty() || !fam.contains(must_contain) {
            continue;
        }
        if let Some(bytes) = read_font_file(Path::new(file), MAX_FONT_BYTES) {
            if let Ok(font) = FontVec::try_from_vec(bytes) {
                log::debug!("font: {fam} ({file})");
                return Some(font);
            }
        }
    }
    log::warn!(
        "no Nerd Font or monospace font found through fontconfig; text and glyphs are not drawn"
    );
    None
}

/// Shorten `text` with a trailing ellipsis until `width_of` fits `max_w`. Each step drops one
/// real character, so it always ends (the old loop re-added the ellipsis it had just removed and
/// spun forever on any label wider than the key).
fn fit_text(text: &str, max_w: f32, width_of: impl Fn(&str) -> f32) -> String {
    if width_of(text) <= max_w {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while chars.len() > 1 {
        chars.pop();
        let candidate: String = chars.iter().collect::<String>() + "\u{2026}";
        if width_of(&candidate) <= max_w {
            return candidate;
        }
    }
    chars.iter().collect::<String>() + "\u{2026}"
}

/// Factor from an em size to the `PxScale` ab_glyph wants (the font's line height in pixels).
fn em_to_scale(font: &FontVec) -> f32 {
    match font.units_per_em() {
        Some(upm) if upm > 0.0 => font.height_unscaled() / upm,
        _ => 1.0,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    canvas: &mut RgbImage,
    font: &FontVec,
    text: &str,
    cx: f32,
    cy: f32,
    size: f32,
    color: Rgb,
    max_w: f32,
) {
    // Shrink a too-wide text down to 60% of its size first; only then shorten it with an ellipsis.
    let natural = {
        let sf = font.as_scaled(PxScale::from(size.max(1.0)));
        text.chars()
            .map(|c| sf.h_advance(sf.glyph_id(c)))
            .sum::<f32>()
    };
    let size = if natural > max_w && natural > 0.0 {
        (size * max_w / natural * 0.99).max(size * 0.6)
    } else {
        size
    };
    let scale = PxScale::from(size.max(1.0));
    let sf = font.as_scaled(scale);
    let width_of = |s: &str| -> f32 { s.chars().map(|c| sf.h_advance(sf.glyph_id(c))).sum() };
    let shown = fit_text(text, max_w, width_of);
    let total = width_of(&shown);
    let height = sf.ascent() - sf.descent();
    let baseline = cy - height / 2.0 + sf.ascent();
    let mut x = cx - total / 2.0;
    for c in shown.chars() {
        let gid = sf.glyph_id(c);
        let glyph = gid.with_scale_and_position(scale, point(x, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            paint(canvas, &outlined, color);
        }
        x += sf.h_advance(gid);
    }
}

/// Draw one icon glyph centred on its ink, not its advance: Nerd Font icons are wider than the text
/// cell they advance by, so advance-centring pushed every icon right. Shrinks to fit `fit` (w, h).
fn draw_glyph(
    canvas: &mut RgbImage,
    font: &FontVec,
    c: char,
    (cx, cy): (f32, f32),
    size: f32,
    color: Rgb,
    (max_w, max_h): (f32, f32),
) {
    let gid = font.glyph_id(c);
    let ink = |scale: f32| {
        font.outline_glyph(gid.with_scale_and_position(PxScale::from(scale), point(0.0, 0.0)))
            .map(|o| o.px_bounds())
    };
    let Some(b) = ink(size.max(1.0)) else {
        return;
    };
    let (w, h) = (b.max.x - b.min.x, b.max.y - b.min.y);
    let fit = if w > 0.0 && h > 0.0 {
        (max_w / w).min(max_h / h).min(1.0)
    } else {
        1.0
    };
    let scale = (size * fit).max(1.0);
    let Some(b) = ink(scale) else {
        return;
    };
    let origin = point(
        cx - (b.min.x + b.max.x) / 2.0,
        cy - (b.min.y + b.max.y) / 2.0,
    );
    if let Some(outlined) =
        font.outline_glyph(gid.with_scale_and_position(PxScale::from(scale), origin))
    {
        paint(canvas, &outlined, color);
    }
}

/// Blend an outlined glyph onto the canvas in `color`.
fn paint(canvas: &mut RgbImage, outlined: &ab_glyph::OutlinedGlyph, color: Rgb) {
    let b = outlined.px_bounds();
    outlined.draw(|px, py, cov| {
        let gx = b.min.x as i64 + px as i64;
        let gy = b.min.y as i64 + py as i64;
        if gx >= 0 && gy >= 0 && (gx as u32) < canvas.width() && (gy as u32) < canvas.height() {
            let dst = canvas.get_pixel_mut(gx as u32, gy as u32);
            for k in 0..3 {
                let d = dst.0[k] as f32;
                dst.0[k] = (d + (color.0[k] as f32 - d) * cov.clamp(0.0, 1.0)).round() as u8;
            }
        }
    });
}

fn blit_center(canvas: &mut RgbImage, src: &RgbaImage, x: u32, y: u32, w: u32, h: u32) {
    let (sw, sh) = src.dimensions();
    let ox = x as i64 + (w as i64 - sw as i64) / 2;
    let oy = y as i64 + (h as i64 - sh as i64) / 2;
    for (sx, sy, px) in src.enumerate_pixels() {
        let (dx, dy) = (ox + sx as i64, oy + sy as i64);
        if dx < 0 || dy < 0 || dx >= canvas.width() as i64 || dy >= canvas.height() as i64 {
            continue;
        }
        let a = px.0[3] as f32 / 255.0;
        if a <= 0.0 {
            continue;
        }
        let dst = canvas.get_pixel_mut(dx as u32, dy as u32);
        for k in 0..3 {
            let d = dst.0[k] as f32;
            dst.0[k] = (d * (1.0 - a) + px.0[k] as f32 * a).round() as u8;
        }
    }
}

/// Largest icon side we decode, in pixels.
pub const ICON_MAX_SIDE: u32 = 2048;
/// Most memory one icon decode may allocate.
pub const ICON_MAX_ALLOC: u64 = 64 * 1024 * 1024;
/// Largest SVG file we parse.
const SVG_MAX_BYTES: u64 = 4 * 1024 * 1024;

fn icon_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(ICON_MAX_SIDE);
    limits.max_image_height = Some(ICON_MAX_SIDE);
    limits.max_alloc = Some(ICON_MAX_ALLOC);
    limits
}

/// Open an icon without blocking (a FIFO would hang the daemon loop): `O_NONBLOCK`, and `fstat`
/// must say it is a regular file. Symlinks are followed (scoping happens before, by path).
fn open_icon(path: &Path) -> Result<File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    Ok(file)
}

/// Decode an icon into frames sized to fit `w` x `h`, within [`ICON_MAX_SIDE`] and
/// [`ICON_MAX_ALLOC`].
pub fn load_icon_frames(path: &Path, w: u32, h: u32) -> Result<Vec<(RgbaImage, Duration)>, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let (w, h) = (w.max(1), h.max(1));
    let file = open_icon(path)?;
    if ext == "svg" {
        return Ok(vec![(render_svg(file, w, h)?, Duration::ZERO)]);
    }
    if ext == "gif" {
        use image::ImageDecoder;
        let mut decoder =
            image::codecs::gif::GifDecoder::new(BufReader::new(file)).map_err(|e| e.to_string())?;
        decoder
            .set_limits(icon_limits())
            .map_err(|e| e.to_string())?;
        let mut frames = Vec::new();
        for frame in decoder.into_frames().take(MAX_FRAMES) {
            let frame = frame.map_err(|e| e.to_string())?;
            let (n, d) = frame.delay().numer_denom_ms();
            let ms = if d == 0 { 100 } else { (n as u64) / (d as u64) };
            let delay = Duration::from_millis(ms).max(MIN_FRAME_DELAY);
            let buf = frame.into_buffer();
            frames.push((fit(&buf, w, h), delay));
        }
        return Ok(frames);
    }
    let mut reader = image::ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    if reader.format().is_none() {
        if let Ok(format) = image::ImageFormat::from_path(path) {
            reader.set_format(format);
        }
    }
    reader.limits(icon_limits());
    let img = reader.decode().map_err(|e| e.to_string())?;
    Ok(vec![(fit(&img.to_rgba8(), w, h), Duration::ZERO)])
}

fn fit(img: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    let (sw, sh) = img.dimensions();
    if sw == 0 || sh == 0 {
        return RgbaImage::new(1, 1);
    }
    let scale = (w as f32 / sw as f32).min(h as f32 / sh as f32);
    let nw = ((sw as f32 * scale).round() as u32).clamp(1, w);
    let nh = ((sh as f32 * scale).round() as u32).clamp(1, h);
    imageops::resize(img, nw, nh, FilterType::Triangle)
}

fn render_svg(file: File, w: u32, h: u32) -> Result<RgbaImage, String> {
    use resvg::{tiny_skia, usvg};
    use std::io::Read;
    let mut data = Vec::new();
    file.take(SVG_MAX_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > SVG_MAX_BYTES {
        return Err("svg larger than 4 MiB".into());
    }
    let tree =
        usvg::Tree::from_data(&data, &usvg::Options::default()).map_err(|e| e.to_string())?;
    let size = tree.size();
    let scale = (w as f32 / size.width()).min(h as f32 / size.height());
    let tx = (w as f32 - size.width() * scale) / 2.0;
    let ty = (h as f32 - size.height() * scale) / 2.0;
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("svg: bad size")?;
    let transform = tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    // tiny-skia stores premultiplied alpha; undo it for compositing.
    let mut out = RgbaImage::new(w, h);
    for (i, px) in pixmap.data().chunks(4).enumerate() {
        let a = px[3];
        let un = |c: u8| {
            if a == 0 {
                0
            } else {
                ((c as u32 * 255) / a as u32).min(255) as u8
            }
        };
        let (x, y) = ((i as u32) % w, (i as u32) / w);
        out.put_pixel(x, y, image::Rgba([un(px[0]), un(px[1]), un(px[2]), a]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_text_shortens_and_ends() {
        let w = |s: &str| s.chars().count() as f32;
        assert_eq!(fit_text("abc", 5.0, w), "abc");
        assert_eq!(fit_text("abcdefgh", 4.0, w), "abc\u{2026}");
        assert_eq!(fit_text("abcdefgh", 0.5, w), "a\u{2026}");
    }

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures")
    }

    fn canned_report() -> LiveReport {
        LiveReport {
            title: Some("T".into()),
            value: Some("42".into()),
            text: Some("a\nb".into()),
            color: Some("#336699".into()),
            band: Some("up".into()),
            state: Some(Value::Bool(true)),
            ..LiveReport::default()
        }
    }

    #[test]
    fn v1_keys_render_identically() {
        let text = std::fs::read_to_string(fixtures().join("deck-v1/user-like.json")).unwrap();
        let file = crate::config::parse(&text).unwrap();
        let store = crate::block::BlockStore::load(&fixtures().join("blocks"));
        let pal = Palette::default().for_keys();
        let mut states = BTreeMap::new();
        states.insert("lights.on".to_string(), Value::Bool(true));
        let canned = LiveOutcome::Ok(canned_report());
        let failed = LiveOutcome::Failed("x".into());
        let mut seen = 0;
        for deck in file.decks.values() {
            for page in &deck.pages {
                for key in page.keys.values() {
                    let rc = crate::resolve::resolve_key(key, &store);
                    for live in [None, Some(&canned), Some(&failed)] {
                        for flash in [false, true] {
                            let want = key_visual(Some(key), &states, live, &pal, flash);
                            let got = control_visual(&rc, live, None, &states, &pal, flash);
                            assert_eq!(got, want);
                            seen += 1;
                        }
                    }
                }
            }
        }
        assert!(seen > 0);
    }

    fn github_ci() -> Resolved {
        let store = crate::block::BlockStore::load(&fixtures().join("blocks"));
        let key: KeyCfg = serde_json::from_value(
            serde_json::json!({"use": "github-ci", "with": {"repo": "acme/widgets"}}),
        )
        .unwrap();
        crate::resolve::resolve_key(&key, &store)
    }

    #[test]
    fn block_render_fills_title_value_and_color_from_state() {
        let rc = github_ci();
        let pal = Palette::default();
        let state = serde_json::json!({"status": "failure", "text": "\u{2717} 3m"});
        let v = control_visual(&rc, None, Some(&state), &BTreeMap::new(), &pal, false);
        assert_eq!(v.bg, pal.urgent);
        assert_eq!(v.center.as_deref(), Some("\u{2717} 3m"));
        assert_eq!(v.title.as_deref(), Some("widgets"));
        // No state yet: still a tile, muted.
        let v = control_visual(&rc, None, None, &BTreeMap::new(), &pal, false);
        assert_eq!(v.bg, pal.muted);
    }

    #[test]
    fn failed_block_and_error_controls_draw_the_alarm() {
        let rc = github_ci();
        let pal = Palette::default();
        let failed = LiveOutcome::Failed("exit 1".into());
        let v = control_visual(&rc, Some(&failed), None, &BTreeMap::new(), &pal, false);
        assert_eq!(v.bg, pal.urgent);
        assert_eq!(v.center.as_deref(), Some("!"));
        assert_eq!(v.title.as_deref(), Some("widgets"));
        let err: Resolved = Err("block x: missing".into());
        let v = control_visual(&err, None, None, &BTreeMap::new(), &pal, false);
        assert_eq!((v.bg, v.center.as_deref()), (pal.urgent, Some("!")));
    }

    #[test]
    fn theme_words_resolve_against_the_palette() {
        let pal = Palette::default();
        for (word, want) in [
            ("accent", pal.accent),
            ("muted", pal.muted),
            ("urgent", pal.urgent),
            ("foreground", pal.foreground),
            ("background", pal.background),
        ] {
            assert_eq!(pal.colour(word), Some(want));
            let report = LiveReport {
                color: Some(word.into()),
                band: Some("b".into()),
                band_color: Some(word.into()),
                ..LiveReport::default()
            };
            let v = key_visual(
                None,
                &BTreeMap::new(),
                Some(&LiveOutcome::Ok(report)),
                &pal,
                false,
            );
            assert_eq!(v.bg, want);
            assert_eq!(v.band.unwrap().bg, want);
        }
        assert_eq!(pal.colour("#fff"), Some(Rgb([255, 255, 255])));
        assert_eq!(pal.colour("teal"), None);
    }

    #[test]
    fn slots_map_to_report_fields_and_progress_must_be_numeric() {
        let mut rc = crate::resolve::ResolvedControl {
            block: None,
            inputs: BTreeMap::new(),
            state: None,
            render: BTreeMap::new(),
            on: BTreeMap::new(),
            dir: None,
            hosts: vec![],
            act: None,
            inline: None,
            deck_icon: false,
        };
        let slot = |v: Value| crate::template::parse_slot(&v).unwrap();
        rc.render
            .insert("caption".into(), slot(serde_json::json!("{state.c}")));
        rc.render
            .insert("bandColor".into(), slot(serde_json::json!("urgent")));
        rc.render
            .insert("progress".into(), slot(serde_json::json!("{state.p}")));
        let r = report_from(&rc, &serde_json::json!({"c": "hi", "p": "37.5"}));
        assert_eq!(r.text.as_deref(), Some("hi"));
        assert_eq!(r.band_color.as_deref(), Some("urgent"));
        assert_eq!(r.progress, Some(37.5));
        assert_eq!(
            report_from(&rc, &serde_json::json!({"p": "soon"})).progress,
            None
        );
    }

    #[test]
    fn progress_band_width_matches_percent() {
        let pal = Palette::default();
        let renderer = Renderer::without_font();
        for (pct, want) in [(50.0f32, 36i32), (0.0, 0), (100.0, 72)] {
            let report = LiveReport {
                progress: Some(pct),
                ..LiveReport::default()
            };
            let v = key_visual(
                None,
                &BTreeMap::new(),
                Some(&LiveOutcome::Ok(report)),
                &pal,
                false,
            );
            let img = renderer.key_frames(72, &v).remove(0).0;
            let row = 72 - 3;
            let filled = (0..72)
                .filter(|&x| *img.get_pixel(x, row) == pal.accent.img())
                .count();
            assert!((filled as i32 - want).abs() <= 1, "{pct}% filled {filled}");
            let track = (0..72)
                .filter(|&x| *img.get_pixel(x, row) == pal.muted.img())
                .count();
            assert_eq!(filled + track, 72);
        }
    }

    #[test]
    fn colours_parse() {
        assert_eq!(Rgb::parse("#fff"), Some(Rgb([255, 255, 255])));
        assert_eq!(Rgb::parse("#1e1e2e"), Some(Rgb([0x1e, 0x1e, 0x2e])));
        assert_eq!(Rgb::parse("red"), None);
        assert_eq!(Rgb::parse("#12"), None);
    }

    #[test]
    fn bool_state_lights_the_key_with_the_accent() {
        let pal = Palette::default();
        let cfg = KeyCfg {
            label: Some("Lights".into()),
            state_from: Some("lights.on".into()),
            ..Default::default()
        };
        let mut states = BTreeMap::new();
        states.insert("lights.on".to_string(), Value::Bool(true));
        let lit = key_visual(Some(&cfg), &states, None, &pal, false);
        assert_eq!(lit.bg, pal.accent);
        states.insert("lights.on".to_string(), Value::Bool(false));
        let unlit = key_visual(Some(&cfg), &states, None, &pal, false);
        assert_ne!(unlit.bg, pal.accent);
        assert_eq!(unlit.fg, pal.muted);
        assert_eq!(unlit.lines, vec!["Lights".to_string()]);
    }

    #[test]
    fn numeric_state_becomes_text() {
        let pal = Palette::default();
        let cfg = KeyCfg {
            state_from: Some("v".into()),
            ..Default::default()
        };
        let mut states = BTreeMap::new();
        states.insert("v".to_string(), serde_json::json!(70));
        assert_eq!(
            key_visual(Some(&cfg), &states, None, &pal, false)
                .center
                .as_deref(),
            Some("70")
        );
    }

    #[test]
    fn failed_live_source_is_the_alarm_state() {
        let pal = Palette::default();
        let v = key_visual(
            None,
            &BTreeMap::new(),
            Some(&LiveOutcome::Failed("boom".into())),
            &pal,
            false,
        );
        assert_eq!(v.bg, pal.urgent);
        assert_eq!(v.center.as_deref(), Some("!"));
    }

    fn live(report: LiveReport) -> Option<LiveOutcome> {
        Some(LiveOutcome::Ok(report))
    }

    fn labelled(label: &str) -> KeyCfg {
        KeyCfg {
            label: Some(label.into()),
            ..Default::default()
        }
    }

    #[test]
    fn live_value_keeps_the_label_as_title() {
        // The ticker/repo name must survive a live report (it used to be replaced by `text`).
        let pal = Palette::default();
        let report = LiveReport {
            value: Some("759.88".into()),
            band: Some("-1.23%".into()),
            band_color: Some("#ff5c5c".into()),
            state: Some(Value::String("down".into())),
            ..Default::default()
        };
        let v = key_visual(
            Some(&labelled("SPY")),
            &BTreeMap::new(),
            live(report).as_ref(),
            &pal,
            false,
        );
        assert_eq!(v.title.as_deref(), Some("SPY"));
        assert_eq!(v.center.as_deref(), Some("759.88"));
        assert_eq!(
            v.bg, pal.background,
            "a band report leaves the key background alone"
        );
        let band = v.band.expect("band");
        assert_eq!(
            (band.text.as_str(), band.bg),
            ("-1.23%", Rgb([0xff, 0x5c, 0x5c]))
        );
    }

    #[test]
    fn live_text_lines_follow_the_label_and_states_are_not_drawn() {
        let pal = Palette::default();
        let report = LiveReport {
            text: Some("ON\n".into()),
            icon: Some("glyph:M".into()),
            color: Some("#2e7d4f".into()),
            state: Some(Value::Bool(true)),
            ..Default::default()
        };
        let v = key_visual(
            Some(&labelled("Mic")),
            &BTreeMap::new(),
            live(report).as_ref(),
            &pal,
            false,
        );
        assert_eq!(v.title, None);
        assert_eq!(v.lines, vec!["Mic".to_string(), "ON".to_string()]);
        assert_eq!(v.bg, Rgb([0x2e, 0x7d, 0x4f]));

        // A string state is meaning for scripts: never the big text.
        let report = LiveReport {
            text: Some("passing".into()),
            state: Some(Value::String("pass".into())),
            ..Default::default()
        };
        let v = key_visual(
            Some(&labelled("widgets")),
            &BTreeMap::new(),
            live(report).as_ref(),
            &pal,
            false,
        );
        assert_eq!(v.center, None);
        assert_eq!(v.lines, vec!["widgets".to_string(), "passing".to_string()]);
    }

    #[test]
    fn live_title_replaces_the_label_and_off_keeps_its_colour() {
        let pal = Palette::default();
        let report = LiveReport {
            title: Some("CLAUDE".into()),
            value: Some("2/12".into()),
            text: Some("WORKING".into()),
            color: Some("#a02c2c".into()),
            state: Some(Value::Bool(false)),
            ..Default::default()
        };
        let v = key_visual(
            Some(&labelled("Claude")),
            &BTreeMap::new(),
            live(report).as_ref(),
            &pal,
            false,
        );
        assert_eq!(v.title.as_deref(), Some("CLAUDE"));
        assert_eq!(v.lines, vec!["WORKING".to_string()]);
        assert_eq!(
            v.bg,
            Rgb([0xa0, 0x2c, 0x2c]),
            "an explicit colour is never dimmed"
        );
    }

    #[test]
    fn ink_stays_light_on_saturated_colours_and_dark_on_bright_bands() {
        let pal = Palette::default();
        for c in ["#2e7d4f", "#2b5fa8", "#b8780f", "#a02c2c", "#6e40c9"] {
            assert_eq!(pal.ink_on(Rgb::parse(c).unwrap()), pal.foreground, "{c}");
        }
        for c in ["#3ddc84", "#ff5c5c"] {
            assert_eq!(pal.ink_on(Rgb::parse(c).unwrap()), pal.background, "{c}");
        }
    }

    #[test]
    fn tile_layout_matches_the_old_ticker_grid() {
        let v = KeyVisual {
            title: Some("SPY".into()),
            center: Some("759.88".into()),
            band: Some(Band {
                text: "+0.2%".into(),
                bg: Rgb([0, 255, 0]),
                fg: Rgb([0, 0, 0]),
            }),
            ..KeyVisual::default()
        };
        let l = tile_layout(72, &v);
        assert_eq!(l.title.map(|s| s.cy), Some(13.0));
        assert_eq!(l.band.map(|(edge, _)| edge), Some(52.0));
        assert_eq!(l.middle, (22.0, 50.0));
        let img = Renderer::without_font().compose(72, &v, None);
        assert_eq!(
            img.get_pixel(36, 60).0,
            [0, 255, 0],
            "band fills the bottom"
        );
        assert_eq!(
            img.get_pixel(36, 40).0,
            [0, 0, 0],
            "body keeps the key colour"
        );
    }

    #[test]
    fn keys_stay_dark_under_a_light_theme() {
        let mut m = BTreeMap::new();
        m.insert("background".to_string(), "#f5f4f2".to_string());
        m.insert("foreground".to_string(), "#4c4f69".to_string());
        let keys = Palette::default().with_overrides(&m).unwrap().for_keys();
        assert!(keys.background.luminance() < 0.03, "{:?}", keys.background);
        assert!(keys.foreground.luminance() > 0.9, "{:?}", keys.foreground);
        // A dark theme keeps its background.
        let dark = Palette::default();
        assert_eq!(dark.for_keys().background, dark.background);
    }

    #[test]
    fn icon_glyphs_are_centred_on_their_ink() {
        // Nerd Font icons are wider than their advance; centring on the advance pushed them right.
        let r = Renderer::new();
        if !r.has_font() {
            return;
        }
        for glyph in ['\u{f0f4}', '\u{f108}', '\u{f023}', '\u{f130}'] {
            let v = KeyVisual {
                icon: Some(IconSrc::Glyph(glyph)),
                lines: vec!["x".into()],
                ..KeyVisual::default()
            };
            let img = r.compose(72, &v, None);
            let xs: Vec<u32> = (0..46)
                .flat_map(|y| (0..72).map(move |x| (x, y)))
                .filter(|&(x, y)| img.get_pixel(x, y).0[0] > 128)
                .map(|(x, _)| x)
                .collect();
            let (lo, hi) = (*xs.iter().min().unwrap(), *xs.iter().max().unwrap());
            let centre = (lo + hi) as f32 / 2.0;
            assert!(
                (centre - 35.5).abs() <= 1.0,
                "{glyph:?} ink {lo}..{hi} centred at {centre}"
            );
        }
    }

    #[test]
    fn palette_overrides_apply_and_validate() {
        let mut m = BTreeMap::new();
        m.insert("accent".to_string(), "#112233".to_string());
        let p = Palette::default().with_overrides(&m).unwrap();
        assert_eq!(p.accent, Rgb([0x11, 0x22, 0x33]));
        m.insert("accent".to_string(), "blue".to_string());
        assert!(Palette::default().with_overrides(&m).is_err());
    }

    fn unit_tmp(tag: &str) -> PathBuf {
        crate::testutil::unit_tmp(&format!("render-{tag}"))
    }

    fn mkfifo(path: &Path) {
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: plain libc call with a valid C string.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    fn write_png(path: &Path, w: u32, h: u32) {
        RgbaImage::from_pixel(w, h, image::Rgba([0, 200, 0, 255]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn icon_files_must_be_regular_and_decode_within_limits() {
        let d = unit_tmp("icon-limits");
        let fifo = d.join("fifo.png");
        mkfifo(&fifo);
        // A FIFO is skipped as a candidate, and never opened for decoding (that would hang).
        assert_eq!(
            resolve_icon(&format!("file:{}|glyph:A", fifo.display())),
            Some(IconSrc::Glyph('A'))
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let f = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(load_icon_frames(&f, 72, 72).is_err());
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(true),
            "decoding a FIFO must fail at once"
        );
        let small = d.join("small.png");
        write_png(&small, 16, 16);
        assert_eq!(load_icon_frames(&small, 72, 72).unwrap().len(), 1);
        let wide = d.join("wide.png");
        write_png(&wide, 2049, 2);
        assert!(load_icon_frames(&wide, 72, 72).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn block_icons_are_scoped_and_assets_stay_in_their_folder() {
        // Inside $HOME or $XDG_RUNTIME_DIR, so a file: icon may be read from it.
        let d = crate::testutil::scoped_tmp("render-icon-scope");
        let block = d.join("blk");
        std::fs::create_dir_all(block.join("img")).unwrap();
        write_png(&block.join("img/on.png"), 8, 8);
        write_png(&d.join("outside.png"), 8, 8);
        std::os::unix::fs::symlink(d.join("outside.png"), block.join("escape.png")).unwrap();
        mkfifo(&block.join("fifo.png"));
        let mut rc = crate::resolve::ResolvedControl {
            block: Some("blk".into()),
            inputs: BTreeMap::new(),
            state: None,
            render: BTreeMap::new(),
            on: BTreeMap::new(),
            dir: Some(block.clone()),
            hosts: vec![],
            act: None,
            inline: None,
            deck_icon: false,
        };
        rc.render.insert(
            "icon".into(),
            crate::template::parse_slot(&serde_json::json!("{state.i}|glyph:X")).unwrap(),
        );
        let icon = |rc: &crate::resolve::ResolvedControl, spec: String| {
            let state = serde_json::json!({ "i": spec });
            control_visual(
                &Ok(rc.clone()),
                None,
                Some(&state),
                &BTreeMap::new(),
                &Palette::default(),
                false,
            )
            .icon
        };
        let file = |p: PathBuf| match icon(&rc, format!("file:{}", p.display())) {
            Some(IconSrc::File { path, .. }) => Some(path),
            _ => None,
        };
        let asset = |a: &str| match icon(&rc, format!("asset:{a}")) {
            Some(IconSrc::File { path, .. }) => Some(path),
            _ => None,
        };
        let inside = std::fs::canonicalize(block.join("img/on.png")).unwrap();
        assert_eq!(asset("img/on.png"), Some(inside.clone()));
        assert_eq!(asset("./img/on.png"), Some(inside.clone()));
        for bad in [
            "../outside.png",
            "img/../../outside.png",
            "escape.png",
            "fifo.png",
            "nope.png",
            "",
        ] {
            assert_eq!(asset(bad), None, "asset:{bad}");
        }
        assert_eq!(
            asset(&d.join("outside.png").display().to_string()),
            None,
            "an absolute asset"
        );
        // file: from a block: inside $HOME (this test folder) yes, a system path or a FIFO no.
        assert!(file(d.join("outside.png")).is_some());
        assert_eq!(file(PathBuf::from("/etc/hostname")), None);
        assert_eq!(file(block.join("fifo.png")), None);
        // Falls through to the next candidate.
        assert_eq!(
            icon(&rc, "file:/etc/hostname".into()),
            Some(IconSrc::Glyph('X'))
        );
        // An icon the user typed in deck.json for a block key is not scoped (only the FIFO guard).
        rc.deck_icon = true;
        rc.render.insert(
            "icon".into(),
            crate::template::Slot::Fixed(serde_json::json!("file:/etc/hostname")),
        );
        assert!(matches!(
            icon(&rc, String::new()),
            Some(IconSrc::File { .. })
        ));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn url_icons_come_from_the_resolver_or_fall_back() {
        let d = crate::testutil::unit_tmp("render-url-icon");
        let cached = d.join("cached.png");
        write_png(&cached, 8, 8);
        let mut rc = crate::resolve::ResolvedControl {
            block: Some("blk".into()),
            inputs: [("id".to_string(), serde_json::json!("42"))].into(),
            state: None,
            render: BTreeMap::new(),
            on: BTreeMap::new(),
            dir: Some(d.clone()),
            hosts: vec![],
            act: None,
            inline: None,
            deck_icon: false,
        };
        rc.render.insert(
            "icon".into(),
            crate::template::parse_slot(&serde_json::json!(
                "url:https://img.example.org/{input.id}.png|glyph:X"
            ))
            .unwrap(),
        );
        let asked = std::cell::RefCell::new(Vec::new());
        let have = std::cell::Cell::new(false);
        let resolver = |u: &str| {
            asked.borrow_mut().push(u.to_string());
            have.get().then(|| cached.clone())
        };
        let draw = |rc: &crate::resolve::ResolvedControl| {
            control_visual_with(
                &Ok(rc.clone()),
                None,
                None,
                &BTreeMap::new(),
                &Palette::default(),
                false,
                &resolver,
            )
            .icon
        };
        // A block icon's host must be in the block's hosts, checked after templating.
        assert_eq!(draw(&rc), Some(IconSrc::Glyph('X')));
        assert!(asked.borrow().is_empty(), "no hosts: never fetched");
        rc.hosts = vec!["img.example.org".into()];
        // Not fetched yet: the fallback glyph, and the templated URL was asked for.
        assert_eq!(draw(&rc), Some(IconSrc::Glyph('X')));
        assert_eq!(
            asked.borrow().as_slice(),
            ["https://img.example.org/42.png"]
        );
        have.set(true);
        assert!(matches!(draw(&rc), Some(IconSrc::File { path, .. }) if path == cached));
        // State cannot move the request to another host.
        rc.render.insert(
            "icon".into(),
            crate::template::parse_slot(&serde_json::json!("{state.u}|glyph:X")).unwrap(),
        );
        let n = asked.borrow().len();
        let state = serde_json::json!({"u": "url:https://evil.example.com/leak?x=1"});
        let v = control_visual_with(
            &Ok(rc.clone()),
            None,
            Some(&state),
            &BTreeMap::new(),
            &Palette::default(),
            false,
            &resolver,
        );
        assert_eq!(v.icon, Some(IconSrc::Glyph('X')));
        assert_eq!(
            asked.borrow().len(),
            n,
            "a host outside hosts is never fetched"
        );
        // An icon the user typed in deck.json for a block key (a fixed string) may name any
        // public host: the user chose it.
        rc.deck_icon = true;
        rc.render.insert(
            "icon".into(),
            crate::template::Slot::Fixed(serde_json::json!(
                "url:https://other.example.net/typed.png|glyph:X"
            )),
        );
        assert!(matches!(draw(&rc), Some(IconSrc::File { .. })));
        assert_eq!(
            asked.borrow().last().unwrap(),
            "https://other.example.net/typed.png"
        );
        // The plain renderer never fetches: an uncached URL falls through.
        assert_eq!(
            block_icon(
                "url:https://img.example.org/never.png|glyph:Y",
                None,
                false,
                &|_| None
            ),
            Some(IconSrc::Glyph('Y'))
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn icon_resolution_takes_first_existing_candidate() {
        assert_eq!(
            resolve_icon("glyph:\u{f0e0}"),
            Some(IconSrc::Glyph('\u{f0e0}'))
        );
        assert!(resolve_icon("file:/definitely/not/here.png").is_none());
        assert_eq!(
            resolve_icon("file:/nope.png|glyph:A"),
            Some(IconSrc::Glyph('A'))
        );
    }

    /// A stub `fc-match`: a shell script with `body`.
    fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn the_font_file_read_is_bounded_regular_and_never_blocks() {
        assert_eq!(MAX_FONT_BYTES, 32 * 1024 * 1024);
        let d = unit_tmp("font-read");
        let f = d.join("f.ttf");
        std::fs::write(&f, [0u8, 1, 2, 3]).unwrap();
        assert_eq!(read_font_file(&f, 4).as_deref(), Some(&[0u8, 1, 2, 3][..]));
        assert_eq!(read_font_file(&f, 3), None, "over the cap");
        let fifo = d.join("fifo.ttf");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        assert_eq!(read_font_file(&fifo, MAX_FONT_BYTES), None);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(read_font_file(&d.join("missing.ttf"), MAX_FONT_BYTES), None);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn fc_match_is_bounded_in_time_and_output() {
        let d = unit_tmp("fc-match");
        let ok = stub(&d, "ok", r#"printf 'Mono\t/f.ttf'"#);
        assert_eq!(
            fc_match(ok.as_os_str(), "monospace").as_deref(),
            Some("Mono\t/f.ttf")
        );

        let hang = stub(&d, "hang", "exec sleep 30");
        let started = std::time::Instant::now();
        assert_eq!(fc_match(hang.as_os_str(), "monospace"), None);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );

        let flood = stub(&d, "flood", "head -c 200000 /dev/zero | tr '\\0' a");
        assert_eq!(fc_match(flood.as_os_str(), "monospace"), None);

        assert_eq!(fc_match(d.join("missing").as_os_str(), "monospace"), None);
        std::fs::remove_dir_all(&d).ok();
    }
}
