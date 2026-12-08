//! Remove build files through the same directory in which the stage marker was read.

use super::{STAGE_MARKER, marker_dataset};
use std::fs::File;
use std::io;
use std::path::Path;
use uuid::Uuid;

fn check_marker(file: File, dataset: Uuid) -> io::Result<()> {
    let id = marker_dataset(file).map_err(io::Error::other)?;
    if id != dataset {
        return Err(io::Error::other(format!("stage belongs to dataset {id}")));
    }
    Ok(())
}

#[cfg(unix)]
mod unix {
    use super::*;
    use rustix::fd::OwnedFd;
    use rustix::fs::{self, AtFlags, Mode, OFlags};
    use std::ffi::CStr;

    const DIR: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);

    fn marker(dir: &OwnedFd) -> io::Result<File> {
        let stat = fs::statat(dir, STAGE_MARKER, AtFlags::SYMLINK_NOFOLLOW)?;
        if fs::FileType::from_raw_mode(stat.st_mode) != fs::FileType::RegularFile {
            return Err(io::Error::other("stage marker is not a regular file"));
        }
        Ok(fs::openat(
            dir,
            STAGE_MARKER,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )?
        .into())
    }

    #[cfg(test)]
    pub(super) fn open_marker(path: &Path) -> io::Result<File> {
        marker(&fs::open(path, DIR, Mode::empty())?)
    }

    fn clear(dir: &OwnedFd, keep_marker: bool) -> io::Result<()> {
        for entry in fs::Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..")
                || (keep_marker && name.to_bytes() == STAGE_MARKER.as_bytes())
            {
                continue;
            }
            #[cfg(test)]
            if keep_marker {
                super::BEFORE_CHILD
                    .try_with(|hook| hook.take().map_or(Ok(()), |f| f()))
                    .unwrap_or(Ok(()))?;
            }
            remove_child(dir, name)?;
        }
        Ok(())
    }

    fn remove_child(dir: &OwnedFd, name: &CStr) -> io::Result<()> {
        match fs::openat(dir, name, DIR, Mode::empty()) {
            Ok(child) => {
                clear(&child, false)?;
                fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?;
            }
            Err(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => {
                fs::unlinkat(dir, name, AtFlags::empty())?;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    pub(super) fn remove(path: &Path, dataset: Option<Uuid>) -> io::Result<()> {
        let parent_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let parent = fs::open(
            path.parent().ok_or(io::ErrorKind::InvalidInput)?,
            parent_flags,
            Mode::empty(),
        )?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let dir = match fs::openat(&parent, name, DIR, Mode::empty()) {
            Ok(dir) => dir,
            Err(rustix::io::Errno::NOENT) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if let Some(dataset) = dataset {
            check_marker(marker(&dir)?, dataset)?;
            clear(&dir, true)?;
            std::fs::File::from(dir.try_clone()?).sync_all()?;
        }
        // An incomplete marker is all that can exist before the builder starts.
        let opened = fs::fstat(&dir)?;
        let named = fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if (opened.st_dev, opened.st_ino) != (named.st_dev, named.st_ino) {
            return Err(io::Error::other("stage directory changed during cleanup"));
        }
        match fs::unlinkat(&dir, STAGE_MARKER, AtFlags::empty()) {
            Err(rustix::io::Errno::NOENT) if dataset.is_none() => {}
            result => result?,
        }
        fs::unlinkat(&parent, name, AtFlags::REMOVEDIR)?;
        Ok(())
    }
}

#[cfg(all(test, unix))]
type ChildHook = Box<dyn FnOnce() -> io::Result<()>>;
#[cfg(all(test, unix))]
thread_local! {
    pub(super) static BEFORE_CHILD: std::cell::Cell<Option<ChildHook>> = const { std::cell::Cell::new(None) };
}

#[cfg(all(test, unix))]
pub(super) fn open_marker(path: &Path) -> io::Result<File> {
    unix::open_marker(path)
}

pub(super) fn remove_stage_dir(path: &Path, dataset: Option<Uuid>) -> io::Result<()> {
    #[cfg(unix)]
    {
        unix::remove(path, dataset)
    }
    #[cfg(not(unix))]
    {
        use std::fs;
        if !fs::symlink_metadata(path)?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        #[cfg(windows)]
        let _pinned = {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            // Pin the stage and its parent against rename and refuse reparse points.
            let pin = |dir: &Path| -> io::Result<File> {
                let handle = fs::OpenOptions::new()
                    .read(true)
                    .share_mode(3)
                    .custom_flags(0x02000000 | 0x00200000)
                    .open(dir)?;
                let meta = handle.metadata()?;
                if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
                    return Err(io::ErrorKind::NotADirectory.into());
                }
                Ok(handle)
            };
            (
                pin(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?,
                pin(path)?,
            )
        };
        let marker = path.join(STAGE_MARKER);
        if let Some(dataset) = dataset {
            if !fs::symlink_metadata(&marker)?.is_file() {
                return Err(io::Error::other("stage marker is not a regular file"));
            }
            let mut open = fs::OpenOptions::new();
            open.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                open.custom_flags(0x00200000);
            }
            check_marker(open.open(&marker)?, dataset)?;
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                if entry.file_name() != STAGE_MARKER {
                    if entry.file_type()?.is_dir() {
                        fs::remove_dir_all(entry.path())?;
                    } else {
                        fs::remove_file(entry.path())?;
                    }
                }
            }
            crate::fsutil::sync_dir(path)?;
        }
        match fs::remove_file(marker) {
            Err(e) if dataset.is_none() && e.kind() == io::ErrorKind::NotFound => {}
            result => result?,
        }
        #[cfg(windows)]
        drop(_pinned.1);
        fs::remove_dir(path)
    }
}
