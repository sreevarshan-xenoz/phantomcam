use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What the output should show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub hidden: bool,
    /// A plain slate. Overrides everything else.
    pub blank: bool,
    /// While hidden, blend in live pixels that look like the room. Livelier, but
    /// not private: someone dressed like the wall could be faintly visible.
    pub live_background: bool,
    pub has_room: bool,
    /// Finger snaps hide and show.
    pub armed: bool,
    /// Learning the user's snap. Snaps switch nothing meanwhile.
    pub learning_snaps: bool,
}

impl View {
    pub fn uses_snaps(&self) -> bool {
        self.armed || self.learning_snaps
    }
}

#[derive(Default)]
struct State {
    view: View,
    generation: u64,
    delivering: Option<Instant>,
    changed: Option<Instant>,
}

/// Makes sure no picture made for an old view is delivered after the view changes.
#[derive(Default)]
pub struct Gate {
    state: Mutex<State>,
    delivered: Condvar,
}

/// How long a change waits for a write in progress. Only a blocked output takes this long.
const WRITE_WAIT: Duration = Duration::from_millis(50);
/// A snap this soon after another change is ignored, so it cannot undo a button just pressed.
const SETTLE: Duration = Duration::from_millis(500);
const STUCK: Duration = Duration::from_secs(1);

impl Gate {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The view, and the generation to tag pictures made for it with.
    pub fn current(&self) -> (View, u64) {
        let state = self.lock();
        (state.view, state.generation)
    }

    /// Changes the view. When this returns, no picture made earlier will start to
    /// be delivered, and none is still being delivered unless the output is blocked.
    pub fn change(&self, change: impl FnOnce(&mut View)) {
        self.apply(self.lock(), change);
    }

    /// Hides or shows because of a finger snap at `at`. False if snaps do not count now.
    pub fn snap(&self, at: Instant) -> bool {
        let state = self.lock();
        let View {
            armed,
            learning_snaps,
            blank,
            has_room,
            ..
        } = state.view;
        let settled = state.changed.is_none_or(|changed| at >= changed + SETTLE);
        let counts = armed && !learning_snaps && !blank && has_room && settled;
        if counts {
            self.apply(state, |v| v.hidden = !v.hidden);
        }
        counts
    }

    fn apply(&self, mut state: MutexGuard<'_, State>, change: impl FnOnce(&mut View)) {
        let before = state.view;
        change(&mut state.view);
        if state.view != before {
            state.generation += 1;
            state.changed = Some(Instant::now());
            let writing = |s: &mut State| s.delivering.is_some();
            drop(self.delivered.wait_timeout_while(state, WRITE_WAIT, writing));
        }
    }

    /// Runs `write` only if `generation` is still current.
    pub fn deliver(&self, generation: u64, write: impl FnOnce()) -> bool {
        let mut state = self.lock();
        if state.generation != generation {
            return false;
        }
        state.delivering = Some(Instant::now());
        drop(state);
        write();
        self.lock().delivering = None;
        self.delivered.notify_all();
        true
    }

    /// Whether the output has been stuck on one picture for a while.
    pub fn is_stuck(&self) -> bool {
        self.lock().delivering.is_some_and(|since| since.elapsed() > STUCK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn old_pictures_are_refused_after_a_change() {
        let gate = Gate::default();
        let (_, old) = gate.current();
        gate.change(|v| v.hidden = true);
        assert!(!gate.deliver(old, || panic!("delivered an old picture")));
        let (view, new) = gate.current();
        assert!(view.hidden && gate.deliver(new, || ()));
        gate.change(|v| v.hidden = true);
        assert!(gate.deliver(new, || ()), "nothing changed, so nothing is old");
    }

    #[test]
    fn snaps_count_only_when_armed_and_settled() {
        let ready = View {
            armed: true,
            has_room: true,
            ..Default::default()
        };
        let later = Instant::now() + Duration::from_secs(5);
        let snapped = |view: View, at| {
            let gate = Gate::default();
            gate.change(|v| *v = view);
            let counted = gate.snap(at);
            assert_eq!(gate.current().0.hidden, view.hidden ^ counted);
            counted
        };
        assert!(snapped(ready, later));
        assert!(snapped(View { hidden: true, ..ready }, later));
        assert!(!snapped(ready, Instant::now()), "too soon after a button");
        assert!(!snapped(View { armed: false, ..ready }, later));
        assert!(!snapped(
            View {
                has_room: false,
                ..ready
            },
            later
        ));
        assert!(!snapped(
            View {
                learning_snaps: true,
                ..ready
            },
            later
        ));
        assert!(!snapped(
            View {
                blank: true,
                hidden: true,
                ..ready
            },
            later
        ));
    }

    #[test]
    fn a_change_waits_for_a_write_but_not_for_a_blocked_one() {
        for (write_ms, finishes) in [(20, true), (400, false)] {
            let (gate, done) = (Arc::new(Gate::default()), Arc::new(AtomicBool::new(false)));
            let (writer, flag) = (gate.clone(), done.clone());
            let thread = std::thread::spawn(move || {
                writer.deliver(0, || {
                    std::thread::sleep(Duration::from_millis(write_ms));
                    flag.store(true, Ordering::SeqCst);
                })
            });
            while gate.lock().delivering.is_none() {
                std::thread::yield_now();
            }
            let start = Instant::now();
            gate.change(|v| v.hidden = true);
            assert_eq!(done.load(Ordering::SeqCst), finishes);
            assert!(start.elapsed() < Duration::from_millis(200));
            thread.join().unwrap();
        }
    }
}
