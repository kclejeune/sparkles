//! Retirement of trees with open descendants on Windows, and the Win32 file calls the
//! workspace shares.
use std::fs;
use std::io;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::Path;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

/// Move `from` to `to` on the same volume, and fail if `to` exists. Links are moved
/// themselves, and a relative path resolves against the current directory.
#[cfg(windows)]
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
        if name.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains an interior NUL",
            ));
        }
        name.push(0);
        Ok(name)
    };
    let from = wide(from)?;
    let to = wide(to)?;
    // SAFETY: both paths are NUL-terminated and live for the call. Zero flags rule out
    // both replacement and the copy and delete fallback.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The volume serial number and the 128-bit file ID of an open file or directory, which
/// together identify it on this machine.
#[cfg(windows)]
pub fn file_id(file: &fs::File) -> io::Result<(u64, [u8; 16])> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let mut info = FILE_ID_INFO::default();
    // SAFETY: `file` keeps the handle open, and the class `FileIdInfo` fills exactly the
    // writable FILE_ID_INFO of the size passed here.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

fn require_directory(meta: &fs::Metadata) -> io::Result<()> {
    if !meta.is_dir() || redirected(meta) {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(())
}

// Recheck the actual object without following its final component. Deny
// delete sharing until the last child operation, so the checked directory
// cannot be renamed out from under the path-based walk.
fn pin_directory(dir: &Path) -> io::Result<fs::File> {
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(windows))]
    require_directory(&dir.symlink_metadata()?)?;
    let handle = options.open(dir)?;
    require_directory(&handle.metadata()?)?;
    Ok(handle)
}

/// NTFS permits renaming individual delete-shared files but refuses a
/// directory rename while *any* descendant has an open handle. Only use
/// this for an already unpublished tree, never for publishing a new one.
fn drain(dir: &Path, pin: fs::File, doomed: &Path, last: Option<(&str, &str)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if last.is_some_and(|(last, _)| name == last) {
            continue;
        }
        let from = entry.path();
        let to = doomed.join(name);
        // Move links themselves. Never descend through a junction.
        let meta = entry.metadata()?;
        if meta.is_dir() && !redirected(&meta) {
            fs::create_dir(&to)?;
            drain(&from, pin_directory(&from)?, &to, None)?;
        } else {
            fs::rename(from, to)?;
        }
    }
    if let Some((last, name)) = last {
        fs::rename(dir.join(last), doomed.join(name))?;
    }
    drop(pin);
    fs::remove_dir(dir)
}

/// The branch table has already committed deletion. Leave branch.json
/// until last so open can recognize an interrupted, unlisted branch.
pub(crate) fn retire_branch(dir: &Path, doomed: &Path) -> io::Result<()> {
    require_directory(&dir.symlink_metadata()?)?;
    match fs::rename(dir, doomed) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let pin = pin_directory(dir)?;
            fs::create_dir(doomed)?;
            let member = crate::store::BRANCH_FILE_NAME;
            drain(dir, pin, doomed, Some((member, member)))
        }
        result => result,
    }
}

/// Move the files of a full-text index one at a time. `meta.json` goes first, so that an
/// interrupted move leaves a directory that the next open rebuilds from the RDF data
/// rather than an index that refers to missing files.
#[cfg(feature = "text")]
pub(crate) fn drain_index(dir: &Path, doomed: &Path) -> io::Result<()> {
    const META: &str = "meta.json";
    let pin = pin_directory(dir)?;
    fs::create_dir(doomed)?;
    match fs::rename(dir.join(META), doomed.join(META)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            let _ = fs::remove_dir(doomed);
            return Err(e);
        }
        _ => {}
    }
    drain(dir, pin, doomed, None)
}

// This is the unmodified, versioned generation commit. Its temporary
// name identifies the unpublished source until the final file moves.
const RETIRING: &str = "commit.json.deleting";

/// A set-aside name may already hold unrelated data. Unlike fs::rename,
/// never ask Windows to replace it, even if it is a regular file.
#[cfg(windows)]
pub(crate) fn set_aside_generation(root: &Path, name: &str, aside: &str) -> io::Result<()> {
    // Resolve only the parent, preserving long paths and moving the leaf itself.
    let root = root.canonicalize()?;
    rename_noreplace(&root.join(name), &root.join(aside))
}

/// Move the generation's publication record first. Once that succeeds
/// history must forget the generation even if cleanup later stalls. A
/// reader must never find a valid commit over a partially drained tree.
pub(crate) fn retire_generation(dir: &Path, doomed: &Path) -> io::Result<()> {
    require_directory(&dir.symlink_metadata()?)?;
    match fs::rename(dir, doomed) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let pin = pin_directory(dir)?;
            let marker = dir.join(RETIRING);
            require_unmarked(dir)?;
            fs::create_dir(doomed)?;
            if let Err(error) = fs::rename(dir.join("commit.json"), marker) {
                let _ = fs::remove_dir(doomed);
                return Err(error);
            }
            if let Err(error) = drain(dir, pin, doomed, Some((RETIRING, "commit.json"))) {
                tracing::warn!(target: "sparkles::store", "retired {} but could not move all files: {error}", dir.display());
            }
            Ok(())
        }
        result => result,
    }
}

// Never replace an earlier retirement record when unpublishing a generation.
fn require_unmarked(dir: &Path) -> io::Result<()> {
    match dir.join(RETIRING).symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "generation has a retirement record",
        )),
    }
}

pub(crate) fn retirement_record(dir: &Path) -> crate::Result<Option<Vec<u8>>> {
    require_directory(&dir.symlink_metadata()?)?;
    let marker = dir.join(RETIRING);
    match marker.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(meta) if !meta.is_file() || redirected(&meta) => {
            return Err(crate::Error::Corrupt(
                "invalid retirement record type".into(),
            ));
        }
        Ok(_) => {}
    }
    crate::store::read_real_file_opt(&marker, RETIRING)
}

#[cfg(test)]
thread_local! {
    pub(crate) static INTERRUPT_RETIREMENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// An older generation with no commit is otherwise indistinguishable
/// from unrelated data. Keep the record until all other names are gone.
fn remove_retired(dir: &Path, pin: fs::File) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == RETIRING {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
        #[cfg(test)]
        if INTERRUPT_RETIREMENT.replace(false) {
            return Err(io::Error::other("interrupted retirement"));
        }
    }
    fs::remove_file(dir.join(RETIRING))?;
    drop(pin);
    fs::remove_dir(dir)
}

/// Finish an interrupted split retirement. Never infer ownership from
/// a missing commit alone. Validate the existing commit format, dataset
/// and generation, and refuse to clean a published or redirected tree.
pub(crate) fn finish_retirements(
    root: &Path,
    dataset: uuid::Uuid,
    current: u32,
) -> crate::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name
            .to_str()
            .filter(|n| crate::store::valid_generation_name(n))
        else {
            continue;
        };
        let no = crate::commit::generation_number(name);
        if no == current || !entry.file_type()?.is_dir() || redirected(&entry.metadata()?) {
            continue;
        }
        let dir = entry.path();
        let marker = dir.join(RETIRING);
        if marker.symlink_metadata().is_err() {
            continue;
        }
        let pin = pin_directory(&dir)?;
        if !matches!(dir.join("commit.json").symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            continue;
        }
        let Ok(Some(bytes)) = retirement_record(&dir) else {
            continue;
        };
        // Interrupted builds can have blank or torn publication records.
        // Without a valid identity, leave them for normal settlement of
        // generations above CURRENT. Never guess about an older tree.
        if let Ok(record) = crate::commit::decode_gen_commit_bytes_with(
            &marker,
            &bytes,
            &mut crate::budgeted::Unlimited,
        ) && record.value.dataset_id == dataset
            // Compaction copies the original head commit into a newer
            // physical generation. Valid generations are 1-based (`0` is the
            // parse-failure sentinel from `generation_number()`), and a
            // future commit is impossible.
            && (1..=no).contains(&record.value.commit.generation)
        {
            remove_retired(&dir, pin)?;
        }
    }
    Ok(())
}

/// Release the name immediately even if an existing reader still has a
/// map. DeleteFileW can leave the name pending until the reader closes.
#[cfg(windows)]
pub(crate) fn unlink_mapped(path: &Path) -> io::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
        FILE_DISPOSITION_INFO_EX, FILE_FLAG_OPEN_REPARSE_POINT, FileDispositionInfoEx,
        SetFileInformationByHandle,
    };
    let file = fs::File::options()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    // SAFETY: the file and correctly sized disposition record remain
    // live until this synchronous call has consumed its input.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
