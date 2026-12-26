//! Long-lived keys occupy dedicated pages. A failed lock/dump-exclusion request
//! fails key construction rather than silently claiming protected memory. macOS
//! requires an explicitly established process-wide hard core-dump limit of zero.
use crate::{BackupError, Code, Result};
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
use memmap2::MmapMut;
use zeroize::{Zeroize, Zeroizing};

/// A key in its own locked page, which is not written after construction. Dropping it
/// zeroizes the whole page before the page is unlocked and unmapped.
pub(crate) struct LockedKey {
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    page: MmapMut,
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
    used: usize,
}
impl LockedKey {
    pub fn new(mut bytes: Zeroizing<[u8; 32]>) -> Result<Self> {
        Self::allocate(bytes.as_mut())
    }
    pub fn from_bytes(mut bytes: Zeroizing<Vec<u8>>) -> Result<Self> {
        Self::allocate(bytes.as_mut())
    }
    fn allocate(bytes: &mut [u8]) -> Result<Self> {
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
        {
            #[cfg(target_os = "macos")]
            if !core_dumps_disabled() {
                return Err(BackupError::new(
                    Code::InvalidConfig,
                    "macOS protected repository keys require zero soft and hard core-dump limits",
                ));
            }
            let length = rustix::param::page_size();
            if bytes.is_empty() || bytes.len() > length {
                return Err(unavailable());
            }
            let mut page = MmapMut::map_anon(length).map_err(|_| unavailable())?;
            page.lock().map_err(|_| unavailable())?;
            if advise_key_page(&page).is_err() {
                let _ = page.unlock();
                return Err(unavailable());
            }
            let used = bytes.len();
            page[..used].copy_from_slice(bytes);
            bytes.zeroize();
            Ok(Self { page, used })
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
        {
            bytes.zeroize();
            Err(unavailable())
        }
    }
}
impl AsRef<[u8]> for LockedKey {
    fn as_ref(&self) -> &[u8] {
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
        {
            &self.page[..self.used]
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
        {
            unreachable!("protected keys cannot be constructed on this platform")
        }
    }
}
impl Drop for LockedKey {
    fn drop(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
        {
            // Zeroize uses volatile writes. The page is dedicated, so unlocking it here
            // and unmapping it when the field drops cannot affect another live key.
            self.page[..].zeroize();
            let _ = self.page.unlock();
        }
    }
}
/// Excludes a key page from core dumps.
#[cfg(target_os = "linux")]
fn advise_key_page(page: &MmapMut) -> std::io::Result<()> {
    page.advise(memmap2::Advice::DontDump)
}
/// Excludes a key page from core dumps. `memmap2` offers this advice on Linux only.
#[cfg(target_os = "android")]
fn advise_key_page(page: &MmapMut) -> std::io::Result<()> {
    // SAFETY: the range is a live page-aligned anonymous mapping borrowed for the call, and
    // this advice changes neither its contents nor its protection.
    let rc = unsafe {
        libc::madvise(
            page.as_ptr().cast_mut().cast(),
            page.len(),
            libc::MADV_DONTDUMP,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
/// Darwin's advice zeroes still-wired pages when the mapping is deleted. Core exclusion
/// comes from the verified process limits, not this advice.
#[cfg(target_os = "macos")]
fn advise_key_page(page: &MmapMut) -> std::io::Result<()> {
    page.advise(memmap2::Advice::ZeroWiredPages)
}

/// Whether both core-dump limits are zero. A nonzero hard ceiling could allow cores to be
/// re-enabled.
#[cfg(target_os = "macos")]
pub(crate) fn core_dumps_disabled() -> bool {
    let limits = rustix::process::getrlimit(rustix::process::Resource::Core);
    limits.current == Some(0) && limits.maximum == Some(0)
}

pub(crate) fn unavailable() -> BackupError {
    BackupError::new(
        Code::InvalidConfig,
        "protected repository key memory is unavailable",
    )
}

#[cfg(all(test, target_os = "macos", feature = "encryption"))]
mod macos_tests {
    use super::*;
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    fn limits() -> Rlimit {
        getrlimit(Resource::Core)
    }

    // Process policy cannot be restored after lowering its hard limit. Each case
    // runs in a separate child, never in the shared test process.
    #[test]
    fn keys_require_explicit_process_preparation() {
        const MODE: &str = "SPARKLES_MACOS_KEY_MEMORY_TEST_MODE";
        if let Ok(mode) = std::env::var(MODE) {
            if mode == "unprepared" {
                let mut before = limits();
                before.current = Some(0);
                assert_ne!(before.maximum, Some(0));
                // only this child changes its own soft limit
                setrlimit(Resource::Core, before).unwrap();
                assert!(!core_dumps_disabled());
                assert!(LockedKey::new(Zeroizing::new([3; 32])).is_err());
                assert_eq!(limits().maximum, before.maximum);
                return;
            }
            crate::crypto::prepare_key_memory_for_process().unwrap();
            let prepared = limits();
            assert_eq!(prepared.current, Some(0));
            assert_eq!(prepared.maximum, Some(0));
            assert!(core_dumps_disabled());
            // Preparation is idempotent.
            crate::crypto::prepare_key_memory_for_process().unwrap();
            let first = LockedKey::new(Zeroizing::new([4; 32])).unwrap();
            let second = LockedKey::new(Zeroizing::new([5; 32])).unwrap();
            assert_ne!(first.as_ref().as_ptr(), second.as_ref().as_ptr());
            drop(first);
            assert_eq!(second.as_ref(), &[5; 32]);
            let raised = Rlimit {
                current: Some(1),
                maximum: Some(0),
            };
            // this invalid request must fail, since it cannot raise the hard ceiling
            assert!(setrlimit(Resource::Core, raised).is_err());
            assert!(core_dumps_disabled());
            return;
        }
        let before = limits();
        let mut modes = vec!["prepared"];
        if before.maximum != Some(0) {
            modes.push("unprepared");
        }
        for mode in modes {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "seal::memory::macos_tests::keys_require_explicit_process_preparation",
                    "--nocapture",
                ])
                .env(MODE, mode)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{mode}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert_eq!(before, limits());
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod tests {
    use super::*;
    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn keys_use_independent_pages_and_one_drop_does_not_unlock_another() {
        let a = LockedKey::new(Zeroizing::new([1; 32])).unwrap();
        let b = LockedKey::new(Zeroizing::new([2; 32])).unwrap();
        assert_ne!(a.page.as_ptr(), b.page.as_ptr());
        drop(a);
        assert_eq!(b.as_ref(), &[2; 32]);
        let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let address = b.page.as_ptr() as usize;
        // Linux may merge adjacent locked anonymous mappings from parallel tests.
        // Find the range containing this page rather than requiring its start address.
        let lines = maps.lines().collect::<Vec<_>>();
        let header = |line: &str| -> Option<(usize, usize)> {
            let (start, end) = line.split_whitespace().next()?.split_once('-')?;
            Some((
                usize::from_str_radix(start, 16).ok()?,
                usize::from_str_radix(end, 16).ok()?,
            ))
        };
        let start = lines
            .iter()
            .position(|line| {
                header(line).is_some_and(|(start, end)| start <= address && address < end)
            })
            .unwrap();
        let entry = lines[start + 1..]
            .iter()
            .take_while(|line| header(line).is_none())
            .copied()
            .collect::<Vec<_>>();
        let locked = entry
            .iter()
            .find_map(|line| line.strip_prefix("Locked:"))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert!(locked > 0);
        let flags = entry
            .iter()
            .find_map(|line| line.strip_prefix("VmFlags:"))
            .unwrap();
        assert!(flags.split_whitespace().any(|flag| flag == "lo"));
        assert!(flags.split_whitespace().any(|flag| flag == "dd"));
    }

    #[test]
    fn keys_that_do_not_fit_one_page_are_refused() {
        let page = rustix::param::page_size();
        assert!(LockedKey::from_bytes(Zeroizing::new(Vec::new())).is_err());
        assert!(LockedKey::from_bytes(Zeroizing::new(vec![1; page + 1])).is_err());
        let full = LockedKey::from_bytes(Zeroizing::new(vec![1; page])).unwrap();
        assert_eq!(full.as_ref(), vec![1u8; page]);
    }

    // The lock limit belongs to the process, so a child lowers its own.
    #[test]
    fn a_low_lock_limit_refuses_locked_keys_and_seals_from_the_heap() {
        use crate::seal::{KeyMemory, SecretSealer};
        use rustix::process::{Resource, getrlimit, setrlimit};
        const CHILD: &str = "SPARKLES_KEY_LOCK_LIMIT_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let mut limits = getrlimit(Resource::Memlock);
            limits.current = Some(0);
            setrlimit(Resource::Memlock, limits).unwrap();
            // a process with CAP_IPC_LOCK, such as root's, is not bound by the limit
            if MmapMut::map_anon(1).unwrap().lock().is_ok() {
                eprintln!("skipped: this process may lock memory past its limit");
                return;
            }
            assert!(LockedKey::new(Zeroizing::new([3; 32])).is_err());
            let sealer = SecretSealer::from_key(Zeroizing::new([3; 32]));
            assert_eq!(sealer.key_memory(), KeyMemory::Heap);
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "seal::memory::tests::a_low_lock_limit_refuses_locked_keys_and_seals_from_the_heap",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
