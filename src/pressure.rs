//! Limits on voluntary system-memory allocations. No polling or process lists.
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

// A full memory stall stops every runnable task in the measured group.
// Pause voluntary growth at one percent on the kernel's short moving average.
const FULL_STALL_PERCENT: f32 = 1.0;

// Retain the same fraction of host RAM and of any smaller cgroup budget.
fn remaining(total: u64, available: u64) -> u64 {
    available.min(total).saturating_sub(total / 8)
}

pub(crate) fn physical(info: &str) -> Option<u64> {
    let kib = |name: &str| -> Option<u64> {
        let value = info.lines().find_map(|line| line.strip_prefix(name))?;
        let mut words = value.split_ascii_whitespace();
        let n = words.next()?.parse::<u64>().ok()?;
        (words.next()? == "kB").then_some(n)
    };
    remaining(kib("MemTotal:")?, kib("MemAvailable:")?).checked_mul(1024)
}

fn quiet(stats: &str) -> bool {
    stats
        .lines()
        .find_map(|line| {
            line.strip_prefix("full ")?
                .split_ascii_whitespace()
                .find_map(|field| field.strip_prefix("avg10="))?
                .parse::<f32>()
                .ok()
        })
        .is_some_and(|avg| (0.0..FULL_STALL_PERCENT).contains(&avg))
}

// Some kernels omit PSI or the memory controller. A present file that we
// cannot read is different from an optional signal the kernel never exported.
fn optional(file: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn stalled(file: &Path) -> Option<bool> {
    Some(optional(file).ok()?.is_some_and(|text| !quiet(&text)))
}

struct Mount {
    root: PathBuf,
    point: PathBuf,
}

impl Mount {
    fn discover(info: &str) -> io::Result<Option<Self>> {
        let Some((left, _)) = info.lines().find_map(|line| line.split_once(" - cgroup2 ")) else {
            return Ok(None);
        };
        let mut fields = left.split_ascii_whitespace().skip(3);
        let mut path = || {
            fields
                .next()
                .filter(|s| s.starts_with('/') && !s.contains('\\'))
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
        };
        Ok(Some(Self {
            root: path()?,
            point: path()?,
        }))
    }

    // Re-read membership on every sample. A launcher can move the process
    // after startup, and an ancestor can be tighter than the leaf scope.
    fn restrict(&self, member: &Path, mut room: u64) -> Option<u64> {
        let relative = member.strip_prefix(&self.root).ok()?;
        if !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return None;
        }
        for part in relative.ancestors() {
            let dir = self.point.join(part);
            if stalled(&dir.join("memory.pressure"))? {
                return Some(0);
            }
            let mut cap = None;
            for key in ["memory.high", "memory.max"] {
                if let Some(value) = optional(&dir.join(key)).ok()?
                    && value.trim() != "max"
                {
                    let limit = value.trim().parse::<u64>().ok()?;
                    cap = Some(cap.unwrap_or(u64::MAX).min(limit));
                }
            }
            if let Some(limit) = cap {
                let used = fs::read_to_string(dir.join("memory.current"))
                    .ok()?
                    .trim()
                    .parse::<u64>()
                    .ok()?;
                room = room.min(remaining(limit, limit.saturating_sub(used)));
                if room == 0 {
                    break;
                }
            }
        }
        Some(room)
    }
}

pub(crate) fn allowance() -> Option<u64> {
    let room = physical(&fs::read_to_string("/proc/meminfo").ok()?)?;
    if room == 0 || stalled(Path::new("/proc/pressure/memory"))? {
        return Some(0);
    }
    static MOUNT: OnceLock<Option<Mount>> = OnceLock::new();
    // Only cache a successful lookup. An unreadable or unparseable mount
    // table must not silently bypass an existing memory limit.
    let mount = if let Some(cached) = MOUNT.get() {
        cached
    } else {
        let found = Mount::discover(&fs::read_to_string("/proc/self/mountinfo").ok()?).ok()?;
        MOUNT.get_or_init(|| found)
    };
    let Some(mount) = mount else {
        return Some(room);
    };
    let groups = fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = groups.lines().find_map(|line| line.strip_prefix("0::"))?;
    mount.restrict(Path::new(path), room)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_physical_ram_without_counting_swap() {
        assert_eq!(physical("MemTotal: 1024 kB\nMemFree: 800 kB"), None);
        assert_eq!(
            physical("MemTotal: 1024 kB\nMemAvailable: 100 kB\nSwapFree: 1024 kB"),
            Some(0)
        );
        assert_eq!(
            physical("MemAvailable: 640 kB\nMemTotal: 1024 kB"),
            Some(512 * 1024)
        );
        assert_eq!(physical("MemTotal: 1024 MB\nMemAvailable: 1024 kB"), None);
    }

    #[test]
    fn pause_only_on_full_memory_stalls_and_recover() {
        assert!(quiet(
            "some avg10=9.00\nfull avg10=0.99 avg60=12.00 total=42"
        ));
        assert!(!quiet("some avg10=1.00\nfull avg10=1.00 avg60=0.00"));
        assert!(quiet("full avg10=0.00"));
        assert!(!quiet("full avg10=NaN"));
        assert!(!quiet("bad data"));
    }

    #[test]
    fn honor_limits_and_pressure_at_every_visible_level() {
        let point = std::env::temp_dir().join(format!("vram-cgroup-{}", std::process::id()));
        fs::create_dir(&point).unwrap();
        let mount = Mount {
            root: "/tenant".into(),
            point: point.clone(),
        };
        let group = point.join("workers");
        let leaf = group.join("example.scope");
        fs::create_dir_all(&leaf).unwrap();
        let room = || mount.restrict(Path::new("/tenant/workers/example.scope"), 8192);
        assert_eq!(room(), Some(8192));
        fs::write(group.join("memory.high"), "max").unwrap();
        fs::write(group.join("memory.max"), "4096").unwrap();
        assert_eq!(room(), None);
        fs::write(group.join("memory.current"), "1024").unwrap();
        assert_eq!(room(), Some(2560));
        fs::write(leaf.join("memory.high"), "2048").unwrap();
        fs::write(leaf.join("memory.max"), "8192").unwrap();
        fs::write(leaf.join("memory.current"), "1536").unwrap();
        assert_eq!(room(), Some(256));
        fs::write(group.join("memory.current"), "4100").unwrap();
        assert_eq!(room(), Some(0));
        fs::write(group.join("memory.current"), "0").unwrap();
        fs::write(group.join("memory.pressure"), "full avg10=1.01").unwrap();
        assert_eq!(room(), Some(0));
        fs::write(group.join("memory.pressure"), "full avg10=0.00").unwrap();
        assert_eq!(room(), Some(256));
        assert_eq!(mount.restrict(Path::new("/tenant/../escape"), 8192), None);
        assert_eq!(mount.restrict(Path::new("/other"), 8192), None);
        fs::remove_dir_all(point).unwrap();
    }

    #[test]
    fn locate_the_unified_hierarchy_in_a_private_mount_namespace() {
        let m = Mount::discover("51 21 0:32 / /foo rw - tmpfs tmpfs rw\n52 21 0:42 /tenant /run/limits rw - cgroup2 cgroup2 rw").unwrap().unwrap();
        assert_eq!(m.root, Path::new("/tenant"));
        assert_eq!(m.point, Path::new("/run/limits"));
        assert!(
            Mount::discover("51 21 0:32 / /foo rw - tmpfs tmpfs rw")
                .unwrap()
                .is_none()
        );
        assert!(Mount::discover(r"51 21 0:32 / /foo\040bar rw - cgroup2 cgroup2 rw").is_err());
    }
}
