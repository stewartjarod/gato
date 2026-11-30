//! Bookkeeping for subscriptions many sources share (one `pw-dump`, one `busctl` monitor, one
//! file watcher): who is subscribed, with what, and what each was last sent.

use crate::render::{LiveOutcome, LiveReport};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Sends one source's results to the daemon and the hub.
pub type Emit = Arc<dyn Fn(LiveOutcome) + Send + Sync>;

/// A block state as a source result: the object goes in `data`, nothing else is set.
pub fn state(v: Value) -> LiveOutcome {
    LiveOutcome::Ok(LiveReport {
        data: Some(v),
        ..LiveReport::default()
    })
}

/// One subscriber: its parameters and what it was last sent.
pub struct Sub<P> {
    pub param: P,
    emit: Emit,
    last: Option<LiveOutcome>,
}

impl<P> Sub<P> {
    /// Send a result, unless it is the one this subscriber already has (unrelated churn on a
    /// shared monitor must not redraw every key).
    pub fn send(&mut self, outcome: LiveOutcome) {
        if self.last.as_ref() != Some(&outcome) {
            (self.emit)(outcome.clone());
            self.last = Some(outcome);
        }
    }
}

pub struct Subscribers<P> {
    inner: Mutex<(u64, BTreeMap<u64, Sub<P>>)>,
}

impl<P> Default for Subscribers<P> {
    fn default() -> Self {
        Subscribers {
            inner: Mutex::new((0, BTreeMap::new())),
        }
    }
}

impl<P> Subscribers<P> {
    /// Add a subscriber; returns its id and whether it is the only one.
    pub fn add(&self, param: P, emit: Emit) -> (u64, bool) {
        let mut g = self.inner.lock().unwrap();
        g.0 += 1;
        let id = g.0;
        g.1.insert(
            id,
            Sub {
                param,
                emit,
                last: None,
            },
        );
        (id, g.1.len() == 1)
    }

    /// Remove a subscriber; returns it and whether none are left.
    pub fn remove(&self, id: u64) -> (Option<Sub<P>>, bool) {
        let mut g = self.inner.lock().unwrap();
        let sub = g.1.remove(&id);
        (sub, g.1.is_empty())
    }

    /// Work on the subscribers under the lock (keep it short: the hub thread takes it too).
    pub fn with<R>(&self, f: impl FnOnce(&mut BTreeMap<u64, Sub<P>>) -> R) -> R {
        f(&mut self.inner.lock().unwrap().1)
    }
}

/// Runs its closure when dropped: what a native source's handle in the hub holds, so dropping
/// the source unsubscribes it (and stops the shared child when it was the last).
pub struct OnDrop(Option<Box<dyn FnOnce() + Send>>);

impl OnDrop {
    pub fn new(f: impl FnOnce() + Send + 'static) -> OnDrop {
        OnDrop(Some(Box::new(f)))
    }
}

impl Drop for OnDrop {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}
