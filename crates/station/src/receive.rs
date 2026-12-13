//! A decode belongs to one receiver epoch, including an empty decode. A return to the same
//! dial never revives an old result. Audio continuity is checked separately, at capture.
use qso_common::FtxMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Receiver {
    pub mode: FtxMode,
    pub dial: u64,
    pub connected: bool,
    pub following: bool,
}

#[derive(Default)]
pub(crate) struct Reception {
    epoch: u64,
    receiver: Option<Receiver>,
    since: f64,
    last_tick: f64,
    delivered: Option<i64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Period {
    pub receiver: Receiver,
    pub slot: i64,
    pub epoch: u64,
    pub scout: Option<(u64, usize)>,
    pub excluded: Option<&'static str>,
}

impl Reception {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.receiver = None;
        self.delivered = None;
    }

    pub fn observe(&mut self, receiver: Receiver, now: f64, interrupted: bool) {
        if self.receiver != Some(receiver) || now < self.last_tick || now - self.last_tick > 5.0 {
            self.invalidate();
            self.receiver = Some(receiver);
            self.since = now;
        }
        self.last_tick = now;
        if interrupted {
            self.since = now;
        }
    }

    pub fn period(&self, receiver: Receiver, slot: i64, scout: Option<(u64, usize)>) -> Period {
        let excluded = if !receiver.connected || receiver.following || receiver.dial == 0 {
            Some("Unverified receive dial")
        } else if self.receiver != Some(receiver) || self.since > receiver.mode.start_of_slot(slot) {
            Some("Receiver changed during period")
        } else {
            None
        };
        Period { receiver, slot, epoch: self.epoch, scout, excluded }
    }

    /// A display preview must pass the same checks without consuming the slot.
    pub fn pending(&self, period: &Period, current: Receiver) -> bool {
        period.epoch == self.epoch && period.receiver == current && self.delivered.is_none_or(|slot| slot < period.slot)
    }

    /// Additional read-only rows may follow only the most recently accepted slot.
    pub fn delivered(&self, period: &Period, current: Receiver) -> bool {
        period.epoch == self.epoch && period.receiver == current && self.delivered == Some(period.slot)
    }

    /// Consume once. Do this even when there are zero decoded messages.
    pub fn accept(&mut self, period: &Period, current: Receiver) -> bool {
        if !self.pending(period, current) {
            return false;
        }
        self.delivered = Some(period.slot);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receiver() -> Receiver {
        Receiver { mode: FtxMode::Ft8, dial: 14_074_000, connected: true, following: false }
    }

    #[test]
    fn empty_results_cannot_cross_retunes_restarts_or_duplicate_slots() {
        let mut rx = Reception::default();
        let a = receiver();
        let b = Receiver { dial: 21_074_000, ..a };
        rx.observe(a, 15., false);
        let pending = rx.period(a, 1, None);
        rx.observe(b, 15.1, false);
        rx.observe(a, 15.2, false);
        assert!(!rx.accept(&pending, a));
        let current = rx.period(a, 1, None);
        assert!(current.excluded.is_some());
        assert!(rx.accept(&current, a));
        assert!(!rx.accept(&current, a));
        let next = rx.period(a, 2, Some((3, 0)));
        assert_eq!(next.excluded, None);
        rx.invalidate();
        assert!(!rx.accept(&next, a));
    }

    #[test]
    fn partial_capture_clock_jump_and_foreign_dial_never_count_as_quiet() {
        let mut rx = Reception::default();
        let a = Receiver { mode: FtxMode::Ft4, ..receiver() };
        rx.observe(a, 7.4, false);
        let first = rx.period(a, 1, None);
        assert_eq!(first.excluded, None);
        rx.observe(a, 8.0, true);
        assert!(rx.period(a, 1, None).excluded.is_some());
        rx.observe(a, 7.9, false);
        assert!(!rx.accept(&first, a));
        rx.observe(a, 17.9, false);
        assert!(rx.period(a, 2, None).excluded.is_some());
        assert!(rx.period(Receiver { following: true, ..a }, 3, None).excluded.is_some());
    }
}
