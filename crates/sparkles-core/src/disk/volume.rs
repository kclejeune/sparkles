//! Unwritten bytes promised on a filesystem. Directory aliases, sibling
//! datasets and independent spill managers must see the same commitments.

use super::free_bytes;
use crate::{Error, Result};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock, Weak};

#[derive(Clone, Eq, PartialEq, Hash)]
enum Volume {
    Device(u64),
    #[cfg(test)]
    Fake(std::path::PathBuf),
}

fn volume(path: &Path) -> Result<Volume> {
    #[cfg(test)]
    if let Some(disk) = super::fake::disk(path) {
        return Ok(Volume::Fake(disk.root));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Volume::Device(path.metadata()?.dev()))
    }
    #[cfg(not(unix))]
    Err(Error::StorageFull("cannot determine disk capacity".into()))
}

#[derive(Debug, Default)]
struct Ledger {
    promised: u64,
    // A build owns a fresh output directory. Its temporary files can be
    // removed or rewritten, so cumulative writes do not measure occupancy.
    builds: HashMap<std::path::PathBuf, u64>,
    floors: BTreeMap<u64, usize>,
}

impl Ledger {
    fn check(&self, dir: &Path, floor: u64, others: u64, bytes: u64) -> Result<()> {
        let mut free = free_bytes(dir)?;
        let floor = self
            .floors
            .last_key_value()
            .map_or(floor, |(&active, _)| floor.max(active));
        // Usually even the full peak fits. On contention settle every
        // active build to peak minus output still on disk, then resample
        // free space. Removed scratch will count against the peak again.
        let mut others = others;
        if !self.builds.is_empty()
            && free
                .checked_sub(floor)
                .and_then(|n| n.checked_sub(others))
                .is_none_or(|n| n < bytes)
        {
            for (path, peak) in &self.builds {
                others = others.saturating_sub(crate::store::dir_size(path).min(*peak));
            }
            free = free.min(free_bytes(dir)?);
        }
        if free
            .checked_sub(floor)
            .and_then(|n| n.checked_sub(others))
            .is_none_or(|n| n < bytes)
        {
            return Err(Error::StorageFull(format!(
                "not enough free disk space: {free} bytes free, {floor} must stay free, {others} promised, {bytes} requested"
            )));
        }
        Ok(())
    }
}

type Ledgers = HashMap<Volume, Weak<Mutex<Ledger>>>;
static VOLUMES: LazyLock<Mutex<Ledgers>> = LazyLock::new(Default::default);

/// A promise to leave at least the largest active reserve free. The owner
/// releases it once the write is visible to the filesystem, or on failure.
#[derive(Debug)]
pub struct Reservation {
    ledger: Arc<Mutex<Ledger>>,
    floor: u64,
    bytes: u64,
    build: Option<std::path::PathBuf>,
}

impl Reservation {
    pub fn new(dir: &Path, floor: u64, bytes: u64) -> Result<Self> {
        let key = volume(dir)?;
        let ledger = {
            let mut volumes = VOLUMES.lock();
            if let Some(existing) = volumes.get(&key).and_then(Weak::upgrade) {
                existing
            } else {
                volumes.retain(|_, v| v.strong_count() != 0);
                let ledger = Arc::new(Mutex::new(Ledger::default()));
                volumes.insert(key, Arc::downgrade(&ledger));
                ledger
            }
        };
        let mut held = ledger.lock();
        held.check(dir, floor, held.promised, bytes)?;
        held.promised = held
            .promised
            .checked_add(bytes)
            .ok_or_else(|| Error::StorageFull("volume reservation overflow".into()))?;
        *held.floors.entry(floor).or_default() += 1;
        drop(held);
        Ok(Self {
            ledger,
            floor,
            bytes,
            build: None,
        })
    }

    /// Track the peak of a generation built in a private output directory.
    pub(crate) fn building(mut self, dir: &Path) -> Self {
        self.ledger.lock().builds.insert(dir.to_owned(), self.bytes);
        self.build = Some(dir.to_owned());
        self
    }

    /// Grow an estimate once a streaming load knows its actual input count.
    pub(crate) fn grow_build(&mut self, peak: u64) -> Result<()> {
        if peak <= self.bytes {
            return Ok(());
        }
        let dir = self.build.as_ref().expect("generation reservation");
        let mut held = self.ledger.lock();
        let proposed = (held.promised - self.bytes)
            .checked_add(peak)
            .ok_or_else(|| Error::StorageFull("generation size overflow".into()))?;
        // A stream may already have produced scratch against the new
        // estimate. Credit that output in the same check as the increase.
        held.builds.insert(dir.clone(), peak);
        if let Err(e) = held.check(dir, self.floor, proposed, 0) {
            held.builds.insert(dir.clone(), self.bytes);
            return Err(e);
        }
        held.promised = proposed;
        self.bytes = peak;
        Ok(())
    }

    /// Release the part of a reservation now visible on disk.
    pub fn written(&mut self, bytes: u64) {
        self.shrink(bytes.min(self.bytes));
    }

    /// Change the outstanding promise on the original volume.
    pub(crate) fn resize(&mut self, dir: &Path, bytes: u64) -> Result<()> {
        let mut held = self.ledger.lock();
        let others = held.promised - self.bytes;
        if bytes >= self.bytes {
            held.check(dir, self.floor, others, bytes)?;
        }
        held.promised = others
            .checked_add(bytes)
            .ok_or_else(|| Error::StorageFull("volume reservation overflow".into()))?;
        self.bytes = bytes;
        Ok(())
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(crate) fn shrink(&mut self, bytes: u64) {
        self.bytes -= bytes;
        self.ledger.lock().promised -= bytes;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut held = self.ledger.lock();
        held.promised -= self.bytes;
        if let Some(dir) = &self.build {
            held.builds.remove(dir);
        }
        let count = held.floors.get_mut(&self.floor).expect("registered floor");
        *count -= 1;
        if *count == 0 {
            held.floors.remove(&self.floor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_build_credits_output_when_the_row_count_becomes_known() {
        let dir = tempfile::tempdir().unwrap();
        let _disk = super::super::fake::install(dir.path(), 100);
        let mut build = Reservation::new(dir.path(), 10, 0)
            .unwrap()
            .building(dir.path());
        std::fs::write(dir.path().join("rows"), [0; 60]).unwrap();
        build.grow_build(90).unwrap();
        assert!(build.grow_build(91).is_err());
        assert!(Reservation::new(dir.path(), 0, 1).is_err());
    }

    #[test]
    fn mixed_zero_floor_writers_settle_only_the_bytes_on_disk() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let _disk = super::super::fake::install(dir, 100);
        let output = dir.join("gen");
        std::fs::create_dir(&output).unwrap();
        let mut build = Reservation::new(dir, 0, 40).unwrap().building(&output);
        let mut restore = Reservation::new(dir, 10, 30).unwrap();
        std::fs::write(output.join("scratch"), [0; 25]).unwrap();
        std::fs::write(dir.join("restored"), [0; 20]).unwrap();
        restore.written(20);
        assert!(Reservation::new(dir, 0, 21).is_err());
        let spill = Reservation::new(dir, 0, 20).unwrap();
        assert!(build.grow_build(41).is_err());
        drop(spill);
        std::fs::remove_file(output.join("scratch")).unwrap();
        build.grow_build(60).unwrap();
        assert!(Reservation::new(dir, 0, 1).is_err());
        drop((build, restore));
        assert!(Reservation::new(dir, 0, 80).is_ok());
    }

    #[test]
    fn sibling_writers_share_the_strictest_floor_and_failed_growth_rolls_back() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let _a = super::super::fake::install(root.path(), 100);
        let _b = super::super::fake::install(other.path(), 100);
        let mut first = Reservation::new(root.path(), 20, 60).unwrap();
        let dir = root.path();
        std::thread::scope(|scope| {
            let (send, recv) = std::sync::mpsc::channel();
            let (done, wait) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let second = Reservation::new(&dir.join("other"), 1, 20).unwrap();
                send.send(()).unwrap();
                wait.recv().unwrap();
                drop(second);
            });
            recv.recv().unwrap();
            assert!(first.resize(dir, 61).is_err());
            assert_eq!(first.bytes(), 60);
            let _separate = Reservation::new(other.path(), 0, 100).unwrap();
            done.send(()).unwrap();
        });
        first.resize(dir, 80).unwrap();
        drop(first);
        assert!(Reservation::new(dir, 0, 100).is_ok());
    }
}
