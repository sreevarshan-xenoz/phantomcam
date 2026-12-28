use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

struct State<T> {
    value: Option<T>,
    overwritten: u64,
    closed: bool,
}

/// Single-slot queue where a new value replaces an unread one, so a slow
/// consumer always gets the newest frame and memory stays bounded.
pub struct Mailbox<T> {
    state: Mutex<State<T>>,
    ready: Condvar,
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                value: None,
                overwritten: 0,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }
}

impl<T> Mailbox<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn put(&self, value: T) {
        let mut s = self.lock();
        if s.value.replace(value).is_some() {
            s.overwritten += 1;
        }
        self.ready.notify_one();
    }

    /// Waits for a value. Returns `None` on timeout or once closed and empty.
    pub fn take(&self, timeout: Duration) -> Option<T> {
        let (mut s, _) = self
            .ready
            .wait_timeout_while(self.lock(), timeout, |s| s.value.is_none() && !s.closed)
            .unwrap_or_else(|e| e.into_inner());
        s.value.take()
    }

    pub fn close(&self) {
        self.lock().closed = true;
        self.ready.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// Values replaced before anyone read them.
    pub fn overwritten(&self) -> u64 {
        self.lock().overwritten
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_value_wins() {
        let m = Mailbox::default();
        m.put(1);
        m.put(2);
        m.put(3);
        assert_eq!(m.take(Duration::ZERO), Some(3));
        assert_eq!(m.take(Duration::ZERO), None);
        assert_eq!(m.overwritten(), 2);
    }

    #[test]
    fn close_wakes_waiter() {
        let m = std::sync::Arc::new(Mailbox::<u8>::default());
        let waiter = m.clone();
        let t = std::thread::spawn(move || waiter.take(Duration::from_secs(30)));
        m.close();
        assert_eq!(t.join().unwrap(), None);
    }
}
