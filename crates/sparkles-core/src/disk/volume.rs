//! Unwritten bytes promised on a filesystem. Directory aliases, sibling
//! datasets and independent spill managers must see the same commitments.

use super::free_bytes;
use crate::{Error, Result};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};

#[derive(Clone, Eq, PartialEq, Hash)]
enum Volume {
    #[cfg(any(unix, windows))]
    Device(u64),
    #[cfg(not(any(unix, windows)))]
    Unmeasured,
    #[cfg(test)]
    Fake(std::path::PathBuf),
}

fn volume(_path: &Path) -> Result<Volume> {
    #[cfg(test)]
    if let Some(disk) = super::fake::disk(_path) {
        return Ok(Volume::Fake(disk.root));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Volume::Device(_path.metadata()?.dev()))
    }
    #[cfg(windows)]
    {
        windows_volume(_path)
    }
    #[cfg(not(any(unix, windows)))]
    // free_bytes reports no capacity limit here. Keep one shared ledger
    // so aliases still share promises and ordinary writes can proceed.
    Ok(Volume::Unmeasured)
}

// A drive letter alone would separate aliases and conflate mounted volumes.
// Use the volume serial of the directory that will receive the writes.
#[cfg(windows)]
fn windows_volume(path: &Path) -> Result<Volume> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};

    #[repr(C)]
    #[derive(Default)]
    struct FileIdInfo {
        volume: u64,
        file_id: [u8; 16],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut std::ffi::c_void,
            class: i32,
            info: *mut FileIdInfo,
            size: u32,
        ) -> i32;
    }
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ID_INFO: i32 = 18;
    let dir = std::fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(super::existing_directory(path)?)?;
    let mut info = FileIdInfo::default();
    // SAFETY: the directory handle stays open and class FileIdInfo requests
    // exactly the writable FILE_ID_INFO structure passed here.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            dir.as_raw_handle(),
            FILE_ID_INFO,
            &mut info,
            size_of::<FileIdInfo>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(Volume::Device(info.volume))
}

#[derive(Debug, Default)]
struct Build {
    peak: u64,
    // These files have no directory entry. Weak handles let a pressure
    // check see allocated blocks without keeping any spill alive.
    spills: Vec<Weak<std::fs::File>>,
}

// set_len creates a sparse bucket table. Only blocks already charged by
// statvfs can offset the promise. The fake disk counts named files only.
fn spill_occupied(_dir: &Path, file: &std::fs::File) -> u64 {
    #[cfg(test)]
    if super::fake::disk(_dir).is_some() {
        return 0;
    }
    let Ok(meta) = file.metadata() else {
        return 0;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.len().min(meta.blocks().saturating_mul(512))
    }
    #[cfg(not(unix))]
    meta.len()
}

impl Build {
    fn occupied(&self, path: &Path) -> u64 {
        self.spills
            .iter()
            .filter_map(Weak::upgrade)
            .fold(crate::store::dir_size(path), |used, file| {
                used.saturating_add(spill_occupied(path, &file))
            })
            .min(self.peak)
    }
}

#[derive(Debug, Default)]
struct Ledger {
    promised: u64,
    // A build owns a fresh output directory. Its temporary files can be
    // removed or rewritten, so cumulative writes do not measure occupancy.
    builds: HashMap<PathBuf, Build>,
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
            for (path, build) in &self.builds {
                others = others.saturating_sub(build.occupied(path));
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
    build: Option<PathBuf>,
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
        self.ledger.lock().builds.insert(
            dir.to_owned(),
            Build {
                peak: self.bytes,
                ..Default::default()
            },
        );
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
        held.builds.get_mut(dir).unwrap().peak = peak;
        if let Err(e) = held.check(dir, self.floor, proposed, 0) {
            held.builds.get_mut(dir).unwrap().peak = self.bytes;
            return Err(e);
        }
        held.promised = proposed;
        self.bytes = peak;
        Ok(())
    }

    /// A standalone encoder has no generation estimate to grow.
    pub(crate) fn resize_spill(
        &mut self,
        dir: &Path,
        file: &std::fs::File,
        end: u64,
    ) -> Result<()> {
        self.resize(dir, end.saturating_sub(spill_occupied(dir, file)))
    }

    pub(crate) fn track_spill(&self, file: &Arc<std::fs::File>) {
        let mut held = self.ledger.lock();
        let build = held.builds.get_mut(self.build.as_ref().unwrap()).unwrap();
        build.spills.retain(|f| f.strong_count() != 0);
        build.spills.push(Arc::downgrade(file));
    }

    pub(crate) fn shrink_build(&mut self, peak: u64) {
        let mut held = self.ledger.lock();
        held.builds
            .get_mut(self.build.as_ref().unwrap())
            .unwrap()
            .peak = peak;
        held.promised -= self.bytes - peak;
        self.bytes = peak;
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

/// Minimum reservation for a streamed write.
pub const DISK_CHECK_EVERY: u64 = 64 << 20;

/// A streamed writer's outstanding promise on its current volume. Even a
/// writer with no free-space floor must honor other writers' promises.
#[derive(Default)]
pub struct DiskWindow {
    held: Option<(PathBuf, u64, Reservation)>,
    remaining: u64,
}

impl DiskWindow {
    /// Cover the next unbuffered write or preflight a new stream.
    pub fn admit(&mut self, dir: &Path, floor: Option<u64>, bytes: usize) -> Result<()> {
        self.admit_buffered(dir, floor, bytes, &mut std::io::sink())
    }

    /// The previous window still owns any bytes in the writer's buffer.
    /// Flush before releasing its reservation or measuring available space.
    pub fn admit_buffered(
        &mut self,
        dir: &Path,
        floor: Option<u64>,
        bytes: usize,
        writer: &mut impl std::io::Write,
    ) -> Result<()> {
        let floor = floor.unwrap_or(0);
        let bytes = bytes as u64;
        if self.remaining < bytes
            || !self
                .held
                .as_ref()
                .is_some_and(|(path, reserve, _)| path == dir && *reserve == floor)
        {
            if self.held.is_some() {
                writer.flush()?;
                self.held = None;
            }
            let window = DISK_CHECK_EVERY.max(bytes);
            let lease = Reservation::new(dir, floor, window)?;
            self.held = Some((dir.to_owned(), floor, lease));
            self.remaining = window;
        }
        self.remaining -= bytes;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn missing_output_uses_its_parents_volume_and_real_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("données-資料");
        std::fs::create_dir(&parent).unwrap();
        let output = parent.join("new").join("generation");
        let existing = Reservation::new(dir.path(), 0, 0).unwrap();
        let planned = Reservation::new(&output, 0, 0).unwrap();
        assert!(Arc::ptr_eq(&existing.ledger, &planned.ledger));
        assert!(free_bytes(&output).unwrap() < u64::MAX / 2);
        assert!(matches!(
            Reservation::new(&output, u64::MAX / 2, 0),
            Err(Error::StorageFull(_))
        ));
        assert!(free_bytes(&parent.join("bad\0name")).is_err());
        assert!(!output.exists());
    }

    #[test]
    fn buffered_window_flushes_before_admitting_the_next_window() {
        use std::io::{BufWriter, Seek, Write};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let size = DISK_CHECK_EVERY;
        let _disk = super::super::fake::install(root, 2 * size + 4095);
        let sibling = Reservation::new(root, 0, 4096).unwrap();
        let mut window = DiskWindow::default();
        let mut file = std::fs::File::create(root.join("out")).unwrap();
        // Leave the last eight bytes of the first window in the buffer.
        window.admit(root, None, (size - 8) as usize).unwrap();
        file.set_len(size - 8).unwrap();
        file.seek(std::io::SeekFrom::End(0)).unwrap();
        let mut out = BufWriter::new(file);
        window.admit_buffered(root, None, 8, &mut out).unwrap();
        out.write_all(&[0; 8]).unwrap();
        assert_eq!(out.buffer().len(), 8);
        // Without the flush the new window appears to fit by seven bytes.
        assert!(matches!(
            window.admit_buffered(root, None, 1, &mut out),
            Err(Error::StorageFull(_))
        ));
        assert!(out.buffer().is_empty());
        assert_eq!(out.get_ref().metadata().unwrap().len(), size);
        drop(sibling);
        window.admit_buffered(root, None, 1, &mut out).unwrap();
    }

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
