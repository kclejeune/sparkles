//! Retirement of trees with open descendants on Windows.
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

/// NTFS permits renaming individual delete-shared files but refuses a
/// directory rename while *any* descendant has an open handle. Only use
/// this for an already unpublished tree, never for publishing a new one.
fn drain(dir: &Path, doomed: &Path, last: Option<(&str, &str)>) -> io::Result<()> {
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
        if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            fs::create_dir(&to)?;
            drain(&from, &to, None)?;
        } else {
            fs::rename(from, to)?;
        }
    }
    if let Some((last, name)) = last {
        fs::rename(dir.join(last), doomed.join(name))?;
    }
    fs::remove_dir(dir)
}

/// The branch table has already committed deletion. Leave branch.json
/// until last so open can recognize an interrupted, unlisted branch.
pub(crate) fn retire_branch(dir: &Path, doomed: &Path) -> io::Result<()> {
    match fs::rename(dir, doomed) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            fs::create_dir(doomed)?;
            let member = crate::store::BRANCH_FILE_NAME;
            drain(dir, doomed, Some((member, member)))
        }
        result => result,
    }
}

// This is the unmodified, versioned generation commit. Its temporary
// name identifies the unpublished source until the final file moves.
const RETIRING: &str = "commit.json.deleting";

/// Move the generation's publication record first. Once that succeeds
/// history must forget the generation even if cleanup later stalls. A
/// reader must never find a valid commit over a partially drained tree.
pub(crate) fn retire_generation(dir: &Path, doomed: &Path) -> io::Result<()> {
    match fs::rename(dir, doomed) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let marker = dir.join(RETIRING);
            if marker.try_exists()? {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::create_dir(doomed)?;
            if let Err(error) = fs::rename(dir.join("commit.json"), marker) {
                let _ = fs::remove_dir(doomed);
                return Err(error);
            }
            if let Err(error) = drain(dir, doomed, Some((RETIRING, "commit.json"))) {
                tracing::warn!(target: "sparkles::store", "retired {} but could not move all files: {error}", dir.display());
            }
            Ok(())
        }
        result => result,
    }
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
        if no == current
            || !entry.file_type()?.is_dir()
            || entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            continue;
        }
        let dir = entry.path();
        let marker = dir.join(RETIRING);
        if !marker.try_exists()? || dir.join("commit.json").try_exists()? {
            continue;
        }
        let Some(bytes) = crate::store::read_real_file_opt(&marker, RETIRING)? else {
            continue;
        };
        let record = crate::commit::decode_gen_commit_bytes_with(
            &marker,
            &bytes,
            &mut crate::budgeted::Unlimited,
        )?
        .value;
        if record.dataset_id == dataset && record.commit.generation == no {
            fs::remove_dir_all(dir)?;
        }
    }
    Ok(())
}

/// Release the name immediately even if an existing reader still has a
/// map. DeleteFileW can leave the name pending until the reader closes.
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
