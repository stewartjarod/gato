//! Static description of each supported Stream Deck model: how many keys,
//! dials, pedals and LCD areas it has, and how big the key images are.

use elgato_streamdeck::info::Kind;

/// Touch strip (Plus / Plus XL): logical size in pixels and touch segments.
/// Segments map one-to-one onto dials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Strip {
    pub w: u32,
    pub h: u32,
    pub segments: u8,
}

/// Per-model layout used by the daemon for rendering and input mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub kind: Kind,
    /// Number of LCD keys (0 for the pedal, which has no display).
    pub keys: u8,
    pub cols: u8,
    pub rows: u8,
    /// Edge length of a square key image in pixels (0 without a display).
    pub key_px: u32,
    pub dials: u8,
    /// Number of foot pedals (only the Stream Deck Pedal).
    pub pedals: u8,
    /// Touch strip on Plus / Plus XL.
    pub strip: Option<Strip>,
    /// Info bar on the Neo (logical width, height); shows the page name.
    pub info_bar: Option<(u32, u32)>,
}

impl Layout {
    /// Layout of a model. The numbers come from `elgato-streamdeck` 0.14.
    pub fn of(kind: Kind) -> Layout {
        let pedal = kind == Kind::Pedal;
        // key_layout() returns (rows, columns).
        let (rows, cols) = if pedal { (0, 0) } else { kind.key_layout() };
        let strip = match kind {
            Kind::Plus | Kind::PlusXl => kind.lcd_strip_size().map(|(a, b)| Strip {
                w: a.max(b) as u32,
                h: a.min(b) as u32,
                segments: kind.encoder_count(),
            }),
            _ => None,
        };
        let info_bar = match kind {
            Kind::Neo => kind.lcd_strip_size().map(|(w, h)| (w as u32, h as u32)),
            _ => None,
        };
        Layout {
            kind,
            keys: if pedal { 0 } else { kind.key_count() },
            cols,
            rows,
            key_px: if pedal {
                0
            } else {
                kind.key_image_format().size.0 as u32
            },
            dials: kind.encoder_count(),
            pedals: if pedal { kind.key_count() } else { 0 },
            strip,
            info_bar,
        }
    }

    /// Name used on the wire (`kind` in the devices event): the Debug name of the crate's `Kind`.
    pub fn name(&self) -> String {
        kind_name(self.kind).to_string()
    }
}

/// Every model the crate knows, with its wire name.
pub const KINDS: &[(&str, Kind)] = &[
    ("Original", Kind::Original),
    ("OriginalV2", Kind::OriginalV2),
    ("Mini", Kind::Mini),
    ("Xl", Kind::Xl),
    ("XlV2", Kind::XlV2),
    ("Mk2", Kind::Mk2),
    ("Mk2Scissor", Kind::Mk2Scissor),
    ("MiniMk2", Kind::MiniMk2),
    ("MiniDiscord", Kind::MiniDiscord),
    ("Neo", Kind::Neo),
    ("Pedal", Kind::Pedal),
    ("Plus", Kind::Plus),
    ("PlusXl", Kind::PlusXl),
    ("MiniMk2Module", Kind::MiniMk2Module),
    ("Mk2Module", Kind::Mk2Module),
    ("Mk2ModuleScissor", Kind::Mk2ModuleScissor),
    ("XlV2Module", Kind::XlV2Module),
];

/// Wire name of a model (`Mk2`, `PlusXl`, ...).
pub fn kind_name(kind: Kind) -> &'static str {
    KINDS
        .iter()
        .find(|(_, k)| *k == kind)
        .map(|(n, _)| *n)
        .unwrap_or("Unknown")
}

/// Parse a model name for `--fake`. Case and punctuation are ignored, so `mk2`, `MK.2`
/// and `Mk2` all work.
pub fn kind_from_name(name: &str) -> Option<Kind> {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let wanted = norm(name);
    KINDS
        .iter()
        .find(|(n, _)| norm(n) == wanted)
        .map(|(_, k)| *k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for (name, kind) in KINDS {
            assert_eq!(kind_name(*kind), *name);
            assert_eq!(kind_from_name(name), Some(*kind));
        }
        assert_eq!(kind_from_name("MK.2"), Some(Kind::Mk2));
        assert_eq!(kind_from_name("nope"), None);
    }

    #[test]
    fn layouts_match_hardware() {
        let mk2 = Layout::of(Kind::Mk2);
        assert_eq!((mk2.keys, mk2.cols, mk2.rows, mk2.key_px), (15, 5, 3, 72));
        assert_eq!(Layout::of(Kind::Xl).key_px, 96);
        assert_eq!(Layout::of(Kind::Mini).key_px, 80);
        let plus = Layout::of(Kind::Plus);
        assert_eq!((plus.keys, plus.key_px, plus.dials), (8, 120, 4));
        assert_eq!(
            plus.strip,
            Some(Strip {
                w: 800,
                h: 100,
                segments: 4
            })
        );
        let pedal = Layout::of(Kind::Pedal);
        assert_eq!((pedal.keys, pedal.pedals, pedal.key_px), (0, 3, 0));
        assert_eq!(Layout::of(Kind::Neo).info_bar, Some((248, 58)));
        assert_eq!(
            Layout::of(Kind::PlusXl).strip.map(|s| (s.w, s.h)),
            Some((1200, 100))
        );
    }
}
