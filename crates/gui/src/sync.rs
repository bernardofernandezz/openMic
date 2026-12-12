//! Keeps the window responsive while the daemon stays the source of truth.
//!
//! Every value the user can drag goes through a [`Sync`]: edits show up at
//! once, leave at a bounded rate with a guaranteed last one, and `State`
//! events older than the latest edit do not move the control back.

use std::time::{Duration, Instant};

/// About thirty requests per second.
pub const MIN_INTERVAL: Duration = Duration::from_millis(33);

#[derive(Debug)]
pub struct Sync<T> {
    pending: Option<T>,
    /// Latest request without a reply yet.
    in_flight: Option<(u64, T)>,
    last_send: Option<Instant>,
    settled_at: Option<Instant>,
    /// How long after the reply the daemon may still report the old value.
    settle: Duration,
}

impl<T: Clone> Sync<T> {
    pub fn new(settle: Duration) -> Self {
        Self {
            pending: None,
            in_flight: None,
            last_send: None,
            settled_at: None,
            settle,
        }
    }

    /// Returns how long to wait (maybe zero) before sending what
    /// [`Sync::take_due`] returns, or `None` when that is already planned.
    pub fn edit(&mut self, value: T, now: Instant) -> Option<Duration> {
        if self.pending.replace(value).is_some() {
            return None;
        }
        Some(self.last_send.map_or(Duration::ZERO, |t| {
            (t + MIN_INTERVAL).saturating_duration_since(now)
        }))
    }

    /// The latest edit, if it was not sent meanwhile.
    pub fn take_due(&mut self) -> Option<T> {
        self.pending.take()
    }

    /// A request carrying `value` was written to the socket.
    pub fn sent(&mut self, id: u64, value: T, now: Instant) {
        self.pending = None;
        self.in_flight = Some((id, value));
        self.last_send = Some(now);
    }

    /// The daemon answered request `id`. Returns the value it now holds when
    /// that was the latest request, or `None` when there is nothing to commit.
    pub fn replied(&mut self, id: u64, ok: bool, now: Instant) -> Option<T> {
        let (_, value) = self.in_flight.take_if(|(i, _)| *i == id)?;
        self.settled_at = ok.then_some(now + self.settle);
        ok.then_some(value)
    }

    /// The user's value is newer than what the daemon reports.
    pub fn ahead(&self, now: Instant) -> bool {
        self.pending.is_some()
            || self.in_flight.is_some()
            || self.settled_at.is_some_and(|t| now < t)
    }

    pub fn reset(&mut self) {
        self.pending = None;
        self.in_flight = None;
        self.settled_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Drag for a second at 120 events per second and play the event loop.
    #[test]
    fn a_drag_is_coalesced_and_the_last_value_always_leaves() {
        let mut s = Sync::new(Duration::ZERO);
        let t0 = Instant::now();
        let mut sent = Vec::new();
        let mut timer: Option<Instant> = None;
        let mut id = 0;
        for i in 0..1000u64 {
            let now = t0 + ms(i);
            if i % 8 == 0 && i <= 800 {
                match s.edit(i, now) {
                    Some(wait) => timer = Some(now + wait),
                    None => assert!(timer.is_some()),
                }
            }
            if timer.take_if(|t| now >= *t).is_some()
                && let Some(v) = s.take_due()
            {
                id += 1;
                s.sent(id, v, now);
                sent.push(v);
            }
        }
        assert_eq!(sent.last(), Some(&800));
        assert!(sent.len() <= 26, "{} requests in 800 ms", sent.len());
        assert!(sent.len() >= 20);
    }

    #[test]
    fn stays_ahead_until_the_latest_request_is_answered() {
        let mut s = Sync::new(Duration::ZERO);
        let now = Instant::now();
        assert!(!s.ahead(now));
        s.sent(1, 'a', now);
        s.sent(2, 'b', now);
        assert_eq!(s.replied(1, true, now), None);
        assert!(s.ahead(now));
        assert_eq!(s.replied(2, true, now), Some('b'));
        assert!(!s.ahead(now));
    }

    #[test]
    fn a_refused_edit_falls_back_to_the_daemon_at_once() {
        let mut s = Sync::new(ms(500));
        let now = Instant::now();
        s.sent(1, 5, now);
        assert_eq!(s.replied(1, false, now), None);
        assert!(!s.ahead(now));
    }

    #[test]
    fn slow_hardware_gets_time_to_settle() {
        let mut s = Sync::new(ms(500));
        let now = Instant::now();
        s.sent(1, 5, now);
        s.replied(1, true, now);
        assert!(s.ahead(now + ms(499)));
        assert!(!s.ahead(now + ms(500)));
    }
}
