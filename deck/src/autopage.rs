//! Auto page switching: a deck follows the focused app to the page that lists it in `apps`.
//!
//! - Classes match case-insensitively; when two pages list the same app, the first wins.
//! - Focus moving to an unlinked app (or to no window, an empty class) returns the deck to the
//!   page last picked by hand. That page starts as the page shown at daemon start and is not
//!   saved across restarts.
//! - A page picked by hand wins until the focus moves to another class. Hyprland re-sends
//!   `activewindow` on every title change of the same window; those are not focus changes.
//! - While a deck sleeps or the session is locked nothing switches; on wake the focus that came
//!   in meanwhile, if any, is applied once.
//! - Focus bursts (alt-tab) settle first: [`FocusDebounce`] lets through only the latest class
//!   after [`FOCUS_QUIET`] without a new one.

use std::time::{Duration, Instant};

/// How long focus must stay put before pages follow it.
pub const FOCUS_QUIET: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Manual,
    App,
}

/// One deck's auto page state.
#[derive(Debug)]
pub struct AutoPage {
    /// The page last picked by hand.
    manual: usize,
    source: Source,
    /// The class last acted on, lower case; `None` before the first focus.
    class: Option<String>,
    paused: bool,
    /// The latest focus that came in while paused.
    pending: Option<String>,
    /// A page was picked by hand after the last focus change acted on.
    hand_pick: bool,
    /// The config changed while paused: apply the focus again on wake.
    reapply_on_wake: bool,
}

impl AutoPage {
    /// State for a deck showing `page`, which counts as picked by hand.
    pub fn new(page: usize) -> AutoPage {
        AutoPage {
            manual: page,
            source: Source::Manual,
            class: None,
            paused: false,
            pending: None,
            hand_pick: false,
            reapply_on_wake: false,
        }
    }

    /// The focused window's class changed. `pages` holds each page's `apps`. Returns the page
    /// to show, or `None` to stay (also while paused, or for the class already acted on).
    pub fn on_focus(&mut self, class: &str, pages: &[Vec<String>]) -> Option<usize> {
        if self.paused {
            self.pending = Some(class.to_string());
            return None;
        }
        let class = class.to_lowercase();
        if self.class.as_deref() == Some(class.as_str()) {
            return None;
        }
        self.class = Some(class.clone());
        self.hand_pick = false;
        self.target(&class, pages)
    }

    /// The page for `class` (lower case), setting the source.
    fn target(&mut self, class: &str, pages: &[Vec<String>]) -> Option<usize> {
        if pages.is_empty() {
            return None;
        }
        let linked = (!class.is_empty())
            .then(|| {
                pages
                    .iter()
                    .position(|apps| apps.iter().any(|a| a.to_lowercase() == class))
            })
            .flatten();
        match linked {
            Some(page) => {
                self.source = Source::App;
                Some(page)
            }
            None => {
                self.source = Source::Manual;
                Some(if self.manual < pages.len() {
                    self.manual
                } else {
                    0
                })
            }
        }
    }

    /// The user picked `page` (page op, page key, swipe, `back`). A focus change that came in
    /// before, while the deck was dark, is overruled by the pick.
    pub fn on_manual(&mut self, page: usize) {
        self.manual = page;
        self.source = Source::Manual;
        self.hand_pick = true;
        if let Some(class) = self.pending.take() {
            self.note_focus(&class);
        }
    }

    /// Count `class` as acted on without switching: it is a focus change older than a page
    /// picked by hand (still settling in the debounce, or missed while dark).
    pub fn note_focus(&mut self, class: &str) {
        self.class = Some(class.to_lowercase());
        self.pending = None;
    }

    /// The config now has `count` pages: a page picked by hand past the end becomes page 0, as
    /// the deck itself does.
    pub fn clamp(&mut self, count: usize) {
        if self.manual >= count {
            self.manual = 0;
        }
    }

    /// The deck went dark (sleep or lock): focus changes wait.
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// The deck woke: apply the focus that came in while it slept, once.
    pub fn resume(&mut self, pages: &[Vec<String>]) -> Option<usize> {
        self.paused = false;
        let reapply = std::mem::take(&mut self.reapply_on_wake);
        if let Some(class) = self.pending.take() {
            if let Some(page) = self.on_focus(&class, pages) {
                return Some(page);
            }
        }
        if reapply {
            return self.reapply(pages);
        }
        None
    }

    /// The config changed (`pages` holds the new `apps`): the focus acted on last is applied
    /// again, unless a page was picked by hand since. While paused, this waits for the wake.
    pub fn reapply(&mut self, pages: &[Vec<String>]) -> Option<usize> {
        if self.paused {
            self.reapply_on_wake = true;
            return None;
        }
        if self.hand_pick {
            return None;
        }
        let class = self.class.clone()?;
        self.target(&class, pages)
    }

    /// What put the deck on its page, for `pageSource` in `devices`.
    pub fn source(&self) -> &'static str {
        match self.source {
            Source::Manual => "manual",
            Source::App => "app",
        }
    }
}

/// Holds focus changes back until they stop for [`FOCUS_QUIET`], then lets the latest through.
#[derive(Debug, Default)]
pub struct FocusDebounce {
    pending: Option<(String, Instant)>,
}

impl FocusDebounce {
    pub fn push(&mut self, class: String, now: Instant) {
        self.pending = Some((class, now + FOCUS_QUIET));
    }

    /// The class still settling, if any.
    pub fn pending(&self) -> Option<&str> {
        self.pending.as_ref().map(|(c, _)| c.as_str())
    }

    /// The settled class, once its quiet time has passed.
    pub fn due(&mut self, now: Instant) -> Option<String> {
        match &self.pending {
            Some((_, at)) if now >= *at => self.pending.take().map(|(c, _)| c),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages() -> Vec<Vec<String>> {
        vec![
            vec![],
            vec!["Firefox".into()],
            vec!["com.mitchellh.ghostty".into(), "firefox".into()],
        ]
    }

    #[test]
    fn linked_app_switches_and_unlinked_returns_to_manual() {
        let mut a = AutoPage::new(0);
        a.on_manual(2);
        assert_eq!(a.on_focus("firefox", &pages()), Some(1));
        assert_eq!(a.source(), "app");
        assert_eq!(
            a.on_focus("Slack", &pages()),
            Some(2),
            "back to the hand pick"
        );
        assert_eq!(a.source(), "manual");
        assert_eq!(a.on_focus("FIREFOX", &pages()), Some(1), "case-insensitive");
    }

    #[test]
    fn manual_change_wins_until_next_focus() {
        let mut a = AutoPage::new(0);
        assert_eq!(a.on_focus("firefox", &pages()), Some(1));
        a.on_manual(0);
        assert_eq!(a.source(), "manual");
        // A title change re-sends the same class: not a focus change.
        assert_eq!(a.on_focus("firefox", &pages()), None);
        assert_eq!(a.on_focus("Firefox", &pages()), None);
        assert_eq!(a.on_focus("slack", &pages()), Some(0));
        assert_eq!(a.on_focus("firefox", &pages()), Some(1));
    }

    #[test]
    fn empty_class_counts_as_unlinked() {
        let pages = vec![vec![], vec!["firefox".into()], vec!["".into()]];
        let mut a = AutoPage::new(0);
        assert_eq!(a.on_focus("firefox", &pages), Some(1));
        assert_eq!(a.on_focus("", &pages), Some(0), "an empty workspace");
        assert_eq!(a.source(), "manual");
    }

    #[test]
    fn duplicate_links_first_page_wins() {
        let mut a = AutoPage::new(0);
        assert_eq!(a.on_focus("firefox", &pages()), Some(1));
        assert_eq!(a.on_focus("com.mitchellh.ghostty", &pages()), Some(2));
    }

    #[test]
    fn no_switch_while_asleep_then_apply_on_wake() {
        let mut a = AutoPage::new(0);
        a.pause();
        assert_eq!(a.on_focus("firefox", &pages()), None);
        assert_eq!(a.on_focus("com.mitchellh.ghostty", &pages()), None);
        assert_eq!(a.resume(&pages()), Some(2), "the latest focus, once");
        assert_eq!(a.resume(&pages()), None);
        // Asleep with no focus change: a hand pick made before sleeping stays.
        a.on_manual(0);
        a.pause();
        assert_eq!(a.resume(&pages()), None);
        // Focus left and came back while asleep: nothing changed.
        a.pause();
        assert_eq!(a.on_focus("slack", &pages()), None);
        assert_eq!(a.on_focus("com.mitchellh.ghostty", &pages()), None);
        assert_eq!(a.resume(&pages()), None);
    }

    #[test]
    fn a_hand_pick_overrules_older_focus_changes() {
        // Focus still settling when the user picked a page: the pick wins.
        let mut a = AutoPage::new(0);
        a.on_manual(2);
        a.note_focus("firefox");
        assert_eq!(a.on_focus("Firefox", &pages()), None);
        assert_eq!(a.on_focus("slack", &pages()), Some(2));
        // Focus that came in while dark, then a pick while still dark: the pick wins on wake.
        let mut a = AutoPage::new(0);
        a.pause();
        assert_eq!(a.on_focus("firefox", &pages()), None);
        a.on_manual(2);
        assert_eq!(a.resume(&pages()), None);
        assert_eq!(a.on_focus("firefox", &pages()), None, "already acted on");
        assert_eq!(a.on_focus("slack", &pages()), Some(2));
        let mut d = FocusDebounce::default();
        assert_eq!(d.pending(), None);
        d.push("firefox".into(), Instant::now());
        assert_eq!(d.pending(), Some("firefox"));
    }

    #[test]
    fn a_config_change_applies_the_focus_again_unless_picked_by_hand() {
        let mut a = AutoPage::new(0);
        assert_eq!(a.reapply(&pages()), None, "no focus yet");
        assert_eq!(a.on_focus("slack", &pages()), Some(0));
        let mut linked = pages();
        linked[2].push("Slack".into());
        assert_eq!(a.reapply(&linked), Some(2), "slack is linked now");
        assert_eq!(a.source(), "app");
        assert_eq!(a.reapply(&pages()), Some(0), "and unlinked again");
        assert_eq!(a.source(), "manual");
        // A hand pick for the focused app stays in force.
        a.on_focus("firefox", &pages());
        a.on_manual(0);
        assert_eq!(a.reapply(&pages()), None);
        // While dark: applied on wake.
        let mut a = AutoPage::new(0);
        a.on_focus("slack", &pages());
        a.pause();
        assert_eq!(a.reapply(&linked), None);
        assert_eq!(a.resume(&linked), Some(2));
    }

    #[test]
    fn a_hand_pick_past_the_end_falls_back_to_page_0() {
        let mut a = AutoPage::new(0);
        a.on_manual(5);
        assert_eq!(a.on_focus("slack", &pages()), Some(0));
        a.on_manual(2);
        a.clamp(2);
        assert_eq!(a.on_focus("firefox", &pages()), Some(1));
        assert_eq!(a.on_focus("slack", &pages()), Some(0));
        assert_eq!(AutoPage::new(0).on_focus("firefox", &[]), None, "no pages");
    }

    #[test]
    fn focus_burst_applies_only_the_last() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut d = FocusDebounce::default();
        d.push("firefox".into(), t0);
        assert_eq!(d.due(ms(100)), None);
        d.push("slack".into(), ms(100));
        d.push("com.mitchellh.ghostty".into(), ms(200));
        assert_eq!(d.due(ms(340)), None, "quiet time restarts on every change");
        assert_eq!(d.due(ms(350)).as_deref(), Some("com.mitchellh.ghostty"));
        assert_eq!(d.due(ms(1000)), None, "once");
    }
}
