//! Key gestures: turning one key's downs and ups into `press`, `release`, `hold` and `double`.
//!
//! - A key that defines neither `hold` nor `double` fires `press` on down, with no delay, and
//!   again on a second down with no up in between (a lost HID up; v1 fired on every down).
//! - With `hold`: `hold` fires once the key has been down [`HOLD`]; a key released earlier fires
//!   `press` on release instead. Exactly one of the two fires, whatever the tick timing: a
//!   release at or past the threshold that no tick has seen yet still counts as a hold.
//! - With `double`: a second down within [`DOUBLE`] of the first down fires `double` (and no
//!   `press`); otherwise `press` fires once the window ends, or on release if the key is still
//!   down then.
//! - `release` fires on up, once per gesture and after its `press`, `hold` or `double`.
//!
//! [`Gestures::cancel`] (sleep, lock, page change, reload) drops whatever is pending: nothing
//! fires for it, not even a later `release`.

use std::time::{Duration, Instant};

/// How long a key is down before `hold` fires.
pub const HOLD: Duration = Duration::from_millis(500);
/// The window, from the first down, in which a second down is a `double`.
pub const DOUBLE: Duration = Duration::from_millis(300);

/// An input a gesture produced: the `on` key to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fire {
    Press,
    Release,
    Hold,
    Double,
}

impl Fire {
    /// The `on` key this fires.
    pub fn input(self) -> &'static str {
        match self {
            Fire::Press => "press",
            Fire::Release => "release",
            Fire::Hold => "hold",
            Fire::Double => "double",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// A key with no gestures is down: its `press` has fired.
    Plain,
    /// Down, nothing fired yet. `first`: the first down, while a `double` may still come.
    Down {
        since: Instant,
        first: Option<Instant>,
    },
    /// `hold` fired; up only releases.
    Held,
    /// Released once; a second down before `first + DOUBLE` is a `double`.
    Waiting {
        first: Instant,
    },
    /// The second down of a `double`; up only releases.
    Doubled,
}

/// One key's gesture state.
#[derive(Debug)]
pub struct Gestures {
    hold: bool,
    double: bool,
    phase: Phase,
}

impl Gestures {
    pub fn new(defines_hold: bool, defines_double: bool) -> Gestures {
        Gestures {
            hold: defines_hold,
            double: defines_double,
            phase: Phase::Idle,
        }
    }

    /// Nothing is pending: the key is up and no window is open.
    pub fn is_idle(&self) -> bool {
        self.phase == Phase::Idle
    }

    pub fn down(&mut self, now: Instant) -> Vec<Fire> {
        let mut out = self.tick(now);
        match self.phase {
            Phase::Idle if !self.hold && !self.double => {
                self.phase = Phase::Plain;
                out.push(Fire::Press);
            }
            Phase::Idle => {
                self.phase = Phase::Down {
                    since: now,
                    first: self.double.then_some(now),
                };
            }
            Phase::Waiting { .. } => {
                self.phase = Phase::Doubled;
                out.push(Fire::Double);
            }
            // A second down without an up: the device lost one. A plain key fires again, as v1
            // fired on every down.
            Phase::Plain => out.push(Fire::Press),
            // A gesture in progress keeps going.
            Phase::Down { .. } | Phase::Held | Phase::Doubled => {}
        }
        out
    }

    pub fn up(&mut self, now: Instant) -> Vec<Fire> {
        let out = match self.phase {
            Phase::Idle | Phase::Waiting { .. } => return Vec::new(),
            Phase::Plain | Phase::Held | Phase::Doubled => vec![Fire::Release],
            Phase::Down { since, .. } if self.hold && now.duration_since(since) >= HOLD => {
                vec![Fire::Hold, Fire::Release]
            }
            Phase::Down {
                first: Some(first), ..
            } if now.duration_since(first) < DOUBLE => {
                self.phase = Phase::Waiting { first };
                return Vec::new();
            }
            Phase::Down { .. } => vec![Fire::Press, Fire::Release],
        };
        self.phase = Phase::Idle;
        out
    }

    /// Fire what is due at `now`: a `hold`, or the `press` of a `double` window that ended.
    pub fn tick(&mut self, now: Instant) -> Vec<Fire> {
        match self.phase {
            Phase::Down { since, .. } if self.hold && now.duration_since(since) >= HOLD => {
                self.phase = Phase::Held;
                vec![Fire::Hold]
            }
            Phase::Down {
                since,
                first: Some(first),
            } if now.duration_since(first) >= DOUBLE => {
                // Still down when the window ended: no double now; it is a press or a hold.
                self.phase = Phase::Down { since, first: None };
                Vec::new()
            }
            Phase::Waiting { first } if now.duration_since(first) >= DOUBLE => {
                self.phase = Phase::Idle;
                vec![Fire::Press, Fire::Release]
            }
            _ => Vec::new(),
        }
    }

    /// Drop whatever is pending without firing it.
    pub fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Fire::*;

    fn ms(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_millis(n)
    }

    #[test]
    fn press_fires_on_down_without_hold() {
        let t0 = Instant::now();
        let mut g = Gestures::new(false, false);
        assert_eq!(g.down(t0), vec![Press]);
        assert!(g.tick(ms(t0, 2000)).is_empty());
        assert_eq!(g.up(ms(t0, 2000)), vec![Release]);
        assert!(g.is_idle());
    }

    #[test]
    fn a_plain_key_fires_press_on_every_down_even_without_an_up() {
        let t0 = Instant::now();
        let mut g = Gestures::new(false, false);
        assert_eq!(g.down(t0), vec![Press]);
        assert_eq!(
            g.down(ms(t0, 100)),
            vec![Press],
            "the up was lost; v1 fired again"
        );
        assert_eq!(g.up(ms(t0, 200)), vec![Release]);
        assert!(g.is_idle());
    }

    #[test]
    fn hold_fires_once_at_500ms_and_suppresses_press() {
        let t0 = Instant::now();
        let mut g = Gestures::new(true, false);
        assert!(g.down(t0).is_empty());
        assert!(g.tick(ms(t0, 499)).is_empty());
        assert_eq!(g.tick(ms(t0, 500)), vec![Hold]);
        assert!(g.tick(ms(t0, 900)).is_empty(), "only once");
        assert_eq!(g.up(ms(t0, 1000)), vec![Release]);
        assert!(g.is_idle());
    }

    #[test]
    fn release_at_499ms_fires_press_not_hold() {
        let t0 = Instant::now();
        let mut g = Gestures::new(true, false);
        assert!(g.down(t0).is_empty());
        assert!(g.tick(ms(t0, 480)).is_empty());
        assert_eq!(g.up(ms(t0, 499)), vec![Press, Release]);
        assert!(g.tick(ms(t0, 600)).is_empty());
    }

    #[test]
    fn release_across_the_threshold_before_a_tick_fires_hold_once() {
        for at in [500, 520] {
            let t0 = Instant::now();
            let mut g = Gestures::new(true, false);
            assert!(g.down(t0).is_empty());
            assert!(g.tick(ms(t0, 480)).is_empty());
            assert_eq!(g.up(ms(t0, at)), vec![Hold, Release], "released at {at} ms");
            assert!(g.tick(ms(t0, 600)).is_empty());
        }
    }

    #[test]
    fn double_within_300ms_fires_double_only() {
        let t0 = Instant::now();
        let mut g = Gestures::new(false, true);
        assert!(g.down(t0).is_empty());
        assert!(g.up(ms(t0, 60)).is_empty());
        assert!(g.tick(ms(t0, 120)).is_empty());
        assert_eq!(g.down(ms(t0, 200)), vec![Double]);
        assert!(g.tick(ms(t0, 250)).is_empty(), "no press after a double");
        assert_eq!(g.up(ms(t0, 260)), vec![Release]);
        assert!(g.tick(ms(t0, 1000)).is_empty());
        assert!(g.is_idle());
    }

    #[test]
    fn single_press_waits_out_double_window() {
        let t0 = Instant::now();
        let mut g = Gestures::new(false, true);
        assert!(g.down(t0).is_empty());
        assert!(g.up(ms(t0, 60)).is_empty());
        assert!(g.tick(ms(t0, 299)).is_empty());
        assert_eq!(g.tick(ms(t0, 300)), vec![Press, Release]);
        assert!(g.is_idle());
        // A second down after the window is a new first press (the late tick fires the old one).
        let mut g = Gestures::new(false, true);
        assert!(g.down(t0).is_empty());
        assert!(g.up(ms(t0, 60)).is_empty());
        assert_eq!(g.down(ms(t0, 350)), vec![Press, Release]);
        assert!(!g.is_idle());
    }

    #[test]
    fn a_long_press_with_double_and_hold_is_a_hold() {
        let t0 = Instant::now();
        let mut g = Gestures::new(true, true);
        assert!(g.down(t0).is_empty());
        assert!(
            g.tick(ms(t0, 320)).is_empty(),
            "the window ending fires nothing"
        );
        assert_eq!(g.tick(ms(t0, 500)), vec![Hold]);
        assert_eq!(g.up(ms(t0, 700)), vec![Release]);
        // Double only, held past the window: press on release.
        let mut g = Gestures::new(false, true);
        assert!(g.down(t0).is_empty());
        assert!(g.tick(ms(t0, 320)).is_empty());
        assert_eq!(g.up(ms(t0, 900)), vec![Press, Release]);
    }

    #[test]
    fn lock_cancels_pending_gesture() {
        let t0 = Instant::now();
        let mut g = Gestures::new(true, false);
        assert!(g.down(t0).is_empty());
        g.cancel();
        assert!(g.is_idle());
        assert!(g.tick(ms(t0, 600)).is_empty(), "no hold after a cancel");
        assert!(g.up(ms(t0, 700)).is_empty(), "no press or release either");

        let mut g = Gestures::new(false, true);
        assert!(g.down(t0).is_empty());
        assert!(g.up(ms(t0, 50)).is_empty());
        g.cancel();
        assert!(
            g.tick(ms(t0, 400)).is_empty(),
            "the waiting press is dropped"
        );
    }
}
