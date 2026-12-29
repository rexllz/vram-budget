//! The driver's non-local budget can exceed actual available RAM. Check the
//! system only on the spill path, and count concurrent requests within a sample.
use std::{
    fs,
    sync::Mutex,
    time::{Duration, Instant},
};

// A loading burst can consume GiB in a fraction of a second. Debit each request
// immediately, with at most four procfs reads a second and no background polling.
const REFRESH: Duration = Duration::from_millis(250);
static ROOM: Mutex<Room> = Mutex::new(Room {
    sampled: None,
    bytes: 0,
});

struct Room {
    sampled: Option<Instant>,
    bytes: u64,
}

fn allowance(info: &str) -> Option<u64> {
    let kib = |name: &str| -> Option<u64> {
        let value = info.lines().find_map(|line| line.strip_prefix(name))?;
        let mut words = value.split_ascii_whitespace();
        let n = words.next()?.parse::<u64>().ok()?;
        (words.next()? == "kB").then_some(n)
    };
    let total = kib("MemTotal:")?;
    let available = kib("MemAvailable:")?;
    // Do not trade a full GPU for pressure on the desktop and the page cache.
    available
        .min(total)
        .saturating_sub(total / 8)
        .checked_mul(1024)
}

impl Room {
    fn take(&mut self, now: Instant, size: u64, read: impl FnOnce() -> Option<u64>) -> bool {
        if self
            .sampled
            .is_none_or(|last| now.duration_since(last) >= REFRESH)
        {
            self.sampled = Some(now);
            self.bytes = read().unwrap_or(0);
        }
        let Some(left) = self.bytes.checked_sub(size) else {
            return false;
        };
        self.bytes = left;
        true
    }
}

pub fn allows(size: u64) -> bool {
    let mut room = ROOM.lock().unwrap_or_else(|e| e.into_inner());
    room.take(Instant::now(), size, || {
        allowance(&fs::read_to_string("/proc/meminfo").ok()?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_spill_on_missing_or_low_available_ram() {
        assert_eq!(allowance("MemTotal: 1024 kB\nMemFree: 800 kB"), None);
        assert_eq!(
            allowance("MemTotal: 1024 kB\nMemAvailable: 100 kB"),
            Some(0)
        );
        assert_eq!(
            allowance("MemAvailable: 640 kB\nMemTotal: 1024 kB"),
            Some(512 * 1024)
        );
        assert_eq!(allowance("MemTotal: 1024 MB\nMemAvailable: 1024 kB"), None);
    }
    #[test]
    fn concurrent_burst_cannot_reuse_the_same_free_bytes() {
        let now = Instant::now();
        let mut room = Room {
            sampled: None,
            bytes: 0,
        };
        assert!(room.take(now, 48, || Some(64)));
        assert!(!room.take(now, 48, || panic!()));
        assert!(room.take(now, 16, || panic!()));
        assert!(!room.take(now + REFRESH, 1, || None));
        assert!(room.take(now + 2 * REFRESH, 32, || Some(64)));
    }
}
