//! Maps raw hardware inputs to protocol `input` events, per model.

use crate::device::RawInput;
use crate::model::Layout;

/// One protocol-level input. `control` is `key`, `dial`, `strip`, or `pedal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEvent {
    pub control: &'static str,
    pub index: u8,
    pub action: &'static str,
    /// Dial rotation count (always at least 1).
    pub ticks: Option<u8>,
}

fn ev(control: &'static str, index: u8, action: &'static str) -> InputEvent {
    InputEvent {
        control,
        index,
        action,
        ticks: None,
    }
}

/// Translate one raw input for `layout`. Inputs the model does not have are dropped
/// (for example the Neo's touch points).
pub fn map(layout: &Layout, raw: &RawInput) -> Vec<InputEvent> {
    match *raw {
        RawInput::Button { index, down } => {
            let action = if down { "down" } else { "up" };
            if layout.pedals > 0 {
                if index < layout.pedals {
                    vec![ev("pedal", index, if down { "press" } else { "release" })]
                } else {
                    vec![]
                }
            } else if index < layout.keys {
                vec![ev("key", index, action)]
            } else {
                vec![]
            }
        }
        RawInput::Dial { index, down } => {
            if index < layout.dials {
                vec![ev("dial", index, if down { "press" } else { "release" })]
            } else {
                vec![]
            }
        }
        RawInput::Twist { index, delta } => {
            if index >= layout.dials || delta == 0 {
                return vec![];
            }
            let (action, n) = if delta > 0 {
                ("cw", delta as u16)
            } else {
                ("ccw", delta.unsigned_abs() as u16)
            };
            vec![InputEvent {
                control: "dial",
                index,
                action,
                ticks: Some(n.min(u8::MAX as u16) as u8),
            }]
        }
        RawInput::StripTap { x } => match layout.strip {
            Some(strip) => vec![ev("strip", segment_of(x, strip.w, strip.segments), "tap")],
            None => vec![],
        },
        RawInput::StripSwipe { from, to } => match layout.strip {
            Some(strip) if from != to => {
                let action = if to < from {
                    "swipe-left"
                } else {
                    "swipe-right"
                };
                vec![ev(
                    "strip",
                    segment_of(from, strip.w, strip.segments),
                    action,
                )]
            }
            Some(strip) => vec![ev(
                "strip",
                segment_of(from, strip.w, strip.segments),
                "tap",
            )],
            None => vec![],
        },
    }
}

/// Which of `segments` equal parts of a `width`-pixel strip contains `x`.
pub fn segment_of(x: u16, width: u32, segments: u8) -> u8 {
    if segments == 0 || width == 0 {
        return 0;
    }
    let x = u32::from(x).min(width - 1);
    ((x * u32::from(segments)) / width).min(u32::from(segments) - 1) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use elgato_streamdeck::info::Kind;

    #[test]
    fn keys_and_pedals_map_to_their_controls() {
        let mk2 = Layout::of(Kind::Mk2);
        assert_eq!(
            map(
                &mk2,
                &RawInput::Button {
                    index: 4,
                    down: true
                }
            ),
            vec![ev("key", 4, "down")]
        );
        assert_eq!(
            map(
                &mk2,
                &RawInput::Button {
                    index: 4,
                    down: false
                }
            ),
            vec![ev("key", 4, "up")]
        );
        let pedal = Layout::of(Kind::Pedal);
        assert_eq!(
            map(
                &pedal,
                &RawInput::Button {
                    index: 1,
                    down: true
                }
            ),
            vec![ev("pedal", 1, "press")]
        );
        assert_eq!(
            map(
                &pedal,
                &RawInput::Button {
                    index: 1,
                    down: false
                }
            ),
            vec![ev("pedal", 1, "release")]
        );
    }

    #[test]
    fn dials_report_rotation_with_ticks_and_press() {
        let plus = Layout::of(Kind::Plus);
        let cw = map(&plus, &RawInput::Twist { index: 2, delta: 3 });
        assert_eq!(
            cw,
            vec![InputEvent {
                control: "dial",
                index: 2,
                action: "cw",
                ticks: Some(3)
            }]
        );
        let ccw = map(
            &plus,
            &RawInput::Twist {
                index: 0,
                delta: -2,
            },
        );
        assert_eq!(
            ccw,
            vec![InputEvent {
                control: "dial",
                index: 0,
                action: "ccw",
                ticks: Some(2)
            }]
        );
        assert_eq!(
            map(
                &plus,
                &RawInput::Dial {
                    index: 3,
                    down: true
                }
            ),
            vec![ev("dial", 3, "press")]
        );
        assert_eq!(
            map(
                &plus,
                &RawInput::Dial {
                    index: 3,
                    down: false
                }
            ),
            vec![ev("dial", 3, "release")]
        );
        assert!(map(
            &Layout::of(Kind::Mk2),
            &RawInput::Twist { index: 0, delta: 1 }
        )
        .is_empty());
    }

    #[test]
    fn strip_taps_and_swipes_map_to_segments() {
        let plus = Layout::of(Kind::Plus);
        // 800 px, 4 segments of 200 px.
        assert_eq!(
            map(&plus, &RawInput::StripTap { x: 0 }),
            vec![ev("strip", 0, "tap")]
        );
        assert_eq!(
            map(&plus, &RawInput::StripTap { x: 450 }),
            vec![ev("strip", 2, "tap")]
        );
        assert_eq!(
            map(&plus, &RawInput::StripTap { x: 799 }),
            vec![ev("strip", 3, "tap")]
        );
        assert_eq!(
            map(&plus, &RawInput::StripTap { x: 5000 }),
            vec![ev("strip", 3, "tap")]
        );
        assert_eq!(
            map(&plus, &RawInput::StripSwipe { from: 600, to: 100 }),
            vec![ev("strip", 3, "swipe-left")]
        );
        assert_eq!(
            map(&plus, &RawInput::StripSwipe { from: 100, to: 600 }),
            vec![ev("strip", 0, "swipe-right")]
        );
        assert!(map(&Layout::of(Kind::Mk2), &RawInput::StripTap { x: 1 }).is_empty());
    }

    #[test]
    fn segments_cover_the_strip_evenly() {
        assert_eq!(segment_of(0, 1200, 6), 0);
        assert_eq!(segment_of(199, 800, 4), 0);
        assert_eq!(segment_of(200, 800, 4), 1);
        assert_eq!(segment_of(10, 0, 4), 0);
    }
}
