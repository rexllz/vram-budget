//! The driver's non-local budget can exceed actual available RAM. Check the
//! system only on the spill path and count requests across sample boundaries.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

// A loading burst can consume GiB in a fraction of a second. Debit each request
// immediately, with at most four samples a second and no background polling.
const REFRESH: Duration = Duration::from_millis(250);
static ROOM: Mutex<Room> = Mutex::new(Room {
    sampled: None,
    bytes: 0,
    pending: 0,
});

#[derive(Default)]
struct Room {
    sampled: Option<Instant>,
    bytes: u64,
    pending: u64,
}

impl Room {
    fn take(&mut self, now: Instant, size: u64, read: impl FnOnce() -> Option<u64>) -> bool {
        if self
            .sampled
            .is_none_or(|last| now.duration_since(last) >= REFRESH)
        {
            self.sampled = Some(now);
            // A slow driver call might still be absent from MemAvailable.
            self.bytes = read().unwrap_or(0).saturating_sub(self.pending);
        }
        let Some(left) = self.bytes.checked_sub(size) else {
            return false;
        };
        self.bytes = left;
        self.pending += size;
        true
    }
}

pub struct Reservation(u64);

impl Drop for Reservation {
    fn drop(&mut self) {
        // Do not refund the cached allowance. A successful allocation can
        // continue to consume RAM after this call finishes.
        ROOM.lock().unwrap_or_else(|e| e.into_inner()).pending -= self.0;
    }
}

pub fn reserve(size: u64) -> Option<Reservation> {
    let mut room = ROOM.lock().unwrap_or_else(|e| e.into_inner());
    if room.take(Instant::now(), size, crate::pressure::allowance) {
        Some(Reservation(size))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_burst_cannot_reuse_the_same_free_bytes() {
        let now = Instant::now();
        let mut room = Room::default();
        assert!(room.take(now, 48, || Some(64)));
        assert!(!room.take(now, 48, || panic!()));
        assert!(room.take(now, 16, || panic!()));
        room.pending = 0;
        assert!(!room.take(now + REFRESH, 1, || None));
        assert!(room.take(now + 2 * REFRESH, 32, || Some(64)));
    }

    #[test]
    fn pending_bytes_stay_charged_across_samples() {
        let now = Instant::now();
        let mut room = Room::default();
        assert!(room.take(now, 40, || Some(64)));
        assert!(!room.take(now + REFRESH, 25, || Some(64)));
        assert!(room.take(now + REFRESH, 24, || panic!()));
        assert!(!room.take(now + 2 * REFRESH, 1, || Some(32)));
        room.pending -= 40;
        assert!(!room.take(now + 2 * REFRESH, 1, || panic!()));
        assert!(room.take(now + 3 * REFRESH, 8, || Some(32)));
    }

    #[test]
    fn releasing_a_reservation_never_refunds_the_current_sample() {
        {
            let mut room = ROOM.lock().unwrap();
            assert!(room.take(Instant::now(), 42, || Some(42)));
        }
        drop(Reservation(42));
        let room = ROOM.lock().unwrap();
        assert_eq!(room.pending, 0);
        assert_eq!(room.bytes, 0);
    }
}
