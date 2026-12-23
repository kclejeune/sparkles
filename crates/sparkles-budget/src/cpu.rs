//! Worker counts for CPU-bound work. Memory admission may reduce these further.

/// The default depends on whether the caller shares the host with live queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuProfile {
    BatchOffline,
    BackgroundOnline,
    Explicit(usize),
}

fn override_threads(value: Option<&str>) -> Option<usize> {
    value?.parse().ok().filter(|&n| n > 0)
}

fn rayon_threads() -> Option<usize> {
    override_threads(std::env::var("RAYON_NUM_THREADS").ok().as_deref())
}

/// Return the configured parallelism or the OS estimate, including affinity
/// and Linux cgroup quotas. Re-evaluate it when starting each job.
pub fn effective_cpus() -> usize {
    rayon_threads().unwrap_or_else(available)
}

fn available() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

impl CpuProfile {
    /// A positive caller setting wins over Rayon, which wins over automatic sizing.
    pub fn threads(self) -> usize {
        match self {
            Self::Explicit(n) => n.max(1),
            _ => rayon_threads().unwrap_or_else(|| self.automatic(available())),
        }
    }

    /// Interpret zero in an options struct as the caller's default profile.
    pub fn with_override(self, threads: usize) -> Self {
        if threads == 0 {
            self
        } else {
            Self::Explicit(threads)
        }
    }

    fn automatic(self, cpus: usize) -> usize {
        match self {
            Self::BatchOffline => cpus.saturating_sub(1),
            Self::BackgroundOnline => cpus / 2,
            Self::Explicit(n) => n,
        }
        .max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::{CpuProfile::*, *};

    #[test]
    fn automatic_leaves_room_for_foreground_work() {
        for (cpus, batch, background) in [(1, 1, 1), (2, 1, 1), (7, 6, 3), (16, 15, 8)] {
            assert_eq!(BatchOffline.automatic(cpus), batch);
            assert_eq!(BackgroundOnline.automatic(cpus), background);
        }
        assert!(effective_cpus() >= 1);
        assert_eq!(BatchOffline.with_override(0), BatchOffline);
        assert_eq!(BackgroundOnline.with_override(13).threads(), 13);
        assert_eq!(Explicit(0).threads(), 1);
        for value in [None, Some("0"), Some("-1"), Some("bad")] {
            assert_eq!(override_threads(value), None);
        }
        assert_eq!(override_threads(Some("9")), Some(9));
    }
}
