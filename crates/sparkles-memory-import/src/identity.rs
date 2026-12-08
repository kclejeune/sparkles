//! A file's change-sensitive identity, which lets a sync take a file as unchanged
//! without reading it (spec C18 §8.10.6).
//!
//! On Unix the identity is the device, the inode, the length and the modification and
//! status-change times in nanoseconds. A write, a truncation, a rename over the path or
//! any change of the modification time moves the status-change time, which no
//! unprivileged program can set back, so an identity that matches the one recorded with
//! a digest proves the file still holds the bytes of that digest.
//!
//! A read records an identity only when the file's metadata was the same before and
//! after the bytes were read, and when neither time is within [`RACY_WINDOW`] of the
//! clock as it stood before the read began. A file written in the same clock tick as
//! the read could otherwise keep the recorded times with other bytes, and the clock is
//! taken first so that a slow or descheduled read cannot make such a file look settled. Such a file has no identity, and the next sync
//! reads and hashes it again. Other platforms record no identity, so every sync hashes
//! every file there.

use std::cell::Cell;
use std::fs::Metadata;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// How close to the clock a file's times may be before its identity is not trusted.
/// It covers coarse file system timestamps, such as FAT's two seconds.
pub const RACY_WINDOW: Duration = Duration::from_secs(3);

thread_local! {
    static WINDOW: Cell<Duration> = const { Cell::new(RACY_WINDOW) };
}

/// Run `f` with another racy window on this thread. Tests use it to record the identity
/// of a file they just wrote.
#[doc(hidden)]
pub fn with_racy_window<T>(window: Duration, f: impl FnOnce() -> T) -> T {
    let before = WINDOW.with(|w| w.replace(window));
    let out = f();
    WINDOW.with(|w| w.set(before));
    out
}

/// A file's change-sensitive identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    /// modification time, in nanoseconds since the epoch
    pub mtime_ns: i128,
    /// status-change time, in nanoseconds since the epoch
    pub ctime_ns: i128,
}

impl FileIdentity {
    /// The identity of a file's metadata, or `None` where the platform has none.
    #[cfg(unix)]
    pub fn of(meta: &Metadata) -> Option<FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
        meta.is_file().then(|| FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime_ns: ns(meta.mtime(), meta.mtime_nsec()),
            ctime_ns: ns(meta.ctime(), meta.ctime_nsec()),
        })
    }

    /// The identity of a file's metadata, or `None` where the platform has none.
    #[cfg(not(unix))]
    pub fn of(_meta: &Metadata) -> Option<FileIdentity> {
        None
    }

    /// The identity of the file at `path` now, following symbolic links as a read does.
    pub fn of_path(path: &Path) -> Option<FileIdentity> {
        FileIdentity::of(&std::fs::metadata(path).ok()?)
    }

    /// Whether a time of the identity is within the racy window of `now`, or later.
    fn racy(&self, now: SystemTime) -> bool {
        let Ok(now) = now.duration_since(SystemTime::UNIX_EPOCH) else {
            return true;
        };
        let now = now.as_nanos() as i128;
        let window = WINDOW.with(Cell::get).as_nanos() as i128;
        self.mtime_ns.max(self.ctime_ns) > now - window
    }
}

/// The outcome of [`read_stable`].
pub enum Stable {
    /// The file's metadata could not be read, or its bytes could not.
    Unreadable,
    /// The file is longer than the limit, and was not read.
    TooLarge,
    /// The file's modification time before the read, its bytes, and its identity when
    /// the read was stable.
    Read(Option<SystemTime>, Vec<u8>, Option<FileIdentity>),
}

/// Read a file of at most `limit` bytes, with the identity that proves the bytes on a
/// later sync: the identity of the open file before the read, when it matches the one
/// after the read and neither time is racy.
pub fn read_stable(path: &Path, limit: u64) -> Stable {
    read_stable_at(path, limit, SystemTime::now)
}

/// [`read_stable`] with the clock `now`, which it asks once, before the file's first
/// metadata sample.
fn read_stable_at(path: &Path, limit: u64, now: impl FnOnce() -> SystemTime) -> Stable {
    let started = now();
    let Ok(mut file) = std::fs::File::open(path) else {
        return Stable::Unreadable;
    };
    let Ok(before) = file.metadata() else {
        return Stable::Unreadable;
    };
    if before.len() > limit {
        return Stable::TooLarge;
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    // One byte more than the limit tells a file that grew past it during the read.
    if (&mut file).take(limit + 1).read_to_end(&mut bytes).is_err() {
        return Stable::Unreadable;
    }
    if bytes.len() as u64 > limit {
        return Stable::TooLarge;
    }
    let identity = FileIdentity::of(&before).filter(|id| {
        file.metadata()
            .ok()
            .and_then(|m| FileIdentity::of(&m))
            .is_some_and(|after| after == *id && after.len == bytes.len() as u64)
            && !id.racy(started)
    });
    Stable::Read(before.modified().ok(), bytes, identity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_file_has_no_identity_until_it_settles() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.md");
        std::fs::write(&p, "alpha").unwrap();
        let Stable::Read(_, bytes, id) = read_stable(&p, 100) else {
            panic!("read");
        };
        assert_eq!(bytes, b"alpha");
        assert!(id.is_none(), "a file written now is racy");
        let Stable::Read(_, _, id) = with_racy_window(Duration::ZERO, || read_stable(&p, 100))
        else {
            panic!("read");
        };
        if cfg!(unix) {
            assert_eq!(id, FileIdentity::of_path(&p));
        } else {
            assert!(id.is_none());
        }
        assert!(matches!(read_stable(&p, 3), Stable::TooLarge));
        assert!(matches!(
            read_stable(&d.path().join("missing"), 3),
            Stable::Unreadable
        ));
    }

    /// The settle window counts from the clock before the read, so a read that took
    /// long, or was descheduled, does not make a file written just before it look
    /// settled.
    #[test]
    fn the_window_counts_from_before_the_read() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.md");
        std::fs::write(&p, "alpha").unwrap();
        let start = SystemTime::now();
        // A clock that has moved far past the window by the time the read ends. A
        // check against the clock after the read would take the file as settled.
        let calls = Cell::new(0);
        let slow = || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                start
            } else {
                start + Duration::from_secs(3600)
            }
        };
        let Stable::Read(_, bytes, id) = read_stable_at(&p, 100, slow) else {
            panic!("read");
        };
        assert_eq!(bytes, b"alpha");
        assert!(
            id.is_none(),
            "the file changed within the window before the read"
        );
        assert_eq!(calls.get(), 1, "the clock is asked once, before the read");
        // a clock that already stood past the window when the read began
        let Stable::Read(_, _, id) = read_stable_at(&p, 100, || start + Duration::from_secs(3600))
        else {
            panic!("read");
        };
        assert_eq!(id, FileIdentity::of_path(&p));
    }

    /// The clock is asked before the file's first metadata sample: a clock that
    /// rewrites the file when asked shows the new bytes and the new metadata in both
    /// samples. A read that asked the clock after sampling the metadata or the bytes
    /// would see the old length or bytes, and record no identity or the wrong bytes.
    #[test]
    fn the_clock_is_asked_before_the_first_sample() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.md");
        std::fs::write(&p, "alpha").unwrap();
        let start = SystemTime::now();
        let calls = Cell::new(0);
        let rewrite = |when: SystemTime| {
            let calls = &calls;
            let p = &p;
            move || {
                calls.set(calls.get() + 1);
                std::fs::write(p, "bravo, longer").unwrap();
                when
            }
        };
        // a clock past the window: the rewritten file is settled and its identity kept
        let Stable::Read(_, bytes, id) =
            read_stable_at(&p, 100, rewrite(start + Duration::from_secs(3600)))
        else {
            panic!("read");
        };
        assert_eq!(calls.get(), 1);
        assert_eq!(
            bytes, b"bravo, longer",
            "the bytes are read after the clock"
        );
        if cfg!(unix) {
            let now = FileIdentity::of_path(&p).unwrap();
            assert_eq!(now.len, 13);
            assert_eq!(id, Some(now), "the metadata is sampled after the clock");
        } else {
            assert!(id.is_none());
        }
        // a clock from before the rewrite: the rewrite falls within the window
        std::fs::write(&p, "alpha").unwrap();
        let Stable::Read(_, bytes, id) = read_stable_at(&p, 100, rewrite(start)) else {
            panic!("read");
        };
        assert_eq!(calls.get(), 2);
        assert_eq!(bytes, b"bravo, longer");
        assert!(id.is_none(), "the rewrite is within the window");
    }
}
