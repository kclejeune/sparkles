//! Shared task admission and path-redaction helpers used by runtime and HTTP handlers.

use super::*;
use std::fs::TryLockError;
use std::io;
use std::path::Path;

/// Native task acceptance points at the status and cancellation resource.
pub fn accepted(task: crate::state::Task) -> Response {
    let location = format!("/api/v1/server/tasks/{}", task.id);
    (
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(task),
    )
        .into_response()
}

/// Refuse to start a task: `503` when [`MAX_QUEUED_TASKS`](crate::state::MAX_QUEUED_TASKS)
/// tasks already wait for a slot, `409` when a task of `kind` is queued or running for
/// `dataset`.
pub fn task_start_check(st: &AppState, kind: Option<&str>, dataset: &str) -> ApiResult<()> {
    if let Some(kind) = kind
        && let Some(id) = st.active_task(kind, dataset)
    {
        return Err(err(
            StatusCode::CONFLICT,
            format!("a {kind} task of /{dataset} is already queued or running (task {id})"),
        ));
    }
    st.task_room()
        .map_err(|m| err(StatusCode::SERVICE_UNAVAILABLE, m))
}

/// [`redact_paths`] on every string of a JSON value.
pub fn redact_json_paths(v: &mut J) {
    match v {
        J::String(s) => *s = redact_paths(s),
        J::Array(a) => a.iter_mut().for_each(redact_json_paths),
        J::Object(o) => o.values_mut().for_each(redact_json_paths),
        _ => {}
    }
}

/// `msg` with every absolute path (a word starting with `/` and holding another `/`)
/// cut to `…/` and its last component.
pub fn redact_paths(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(i) = rest.find('/') {
        let at_word = i == 0 || rest[..i].ends_with([' ', '\'', '"', '(', '[', '=', '`']);
        let end = rest[i..]
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ')' | ']' | ',' | '`'))
            .map_or(rest.len(), |e| i + e);
        let word = &rest[i..end];
        // trailing punctuation of the sentence
        let core = word.trim_end_matches([':', ';', '.', ',']);
        // a path, not a dataset (`/ds`) or a URL (`http://…`)
        let path = at_word
            && core
                .trim_end_matches('/')
                .get(1..)
                .is_some_and(|w| w.contains('/'));
        out.push_str(&rest[..i]);
        if path {
            let last = core.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            out.push_str("…/");
            out.push_str(last);
            out.push_str(&word[core.len()..]);
        } else {
            out.push_str(word);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

const RANDOM_CHARS: usize = 12;

const OWNER_FILE: &str = "nq-backup-owner.json";

/// The owner lives in the locked catalog, outside the possibly shared backup
/// volume. Independent catalogs can have identical paths in different containers.
#[derive(serde::Serialize, serde::Deserialize)]
struct BackupOwner {
    format: u32,
    id: uuid::Uuid,
}

impl BackupOwner {
    fn read(data_dir: &Path) -> io::Result<Option<Self>> {
        let path = data_dir.join(OWNER_FILE);
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Ok(meta) if !meta.is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "N-Quads backup owner must be a regular file",
                ));
            }
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let owner: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        if owner.format != 1 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported {OWNER_FILE} format {}", owner.format),
            ));
        }
        if owner.id.is_nil() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "nil N-Quads backup owner",
            ));
        }
        Ok(Some(owner))
    }

    fn load_or_create(data_dir: &Path) -> io::Result<Self> {
        // The catalog lock excludes other processes, but the first backups of
        // different datasets can start together. Even readers must wait for
        // write_atomic to sync the directory after the rename.
        static CREATE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        let _guard = CREATE.lock();
        if let Some(owner) = Self::read(data_dir)? {
            // A previous attempt may have failed after the rename.
            sparkles::fsutil::sync_dir(data_dir)?;
            return Ok(owner);
        }
        let owner = Self {
            format: 1,
            id: uuid::Uuid::new_v4(),
        };
        sparkles::fsutil::write_atomic(&data_dir.join(OWNER_FILE), &serde_json::to_vec(&owner)?)?;
        Ok(owner)
    }

    fn prefix(&self) -> String {
        format!(".sparkles-nq-{}-", self.id)
    }
}

/// Stage a dump beside its destination so publication is a single rename.
pub fn stage_backup(data_dir: &Path) -> io::Result<tempfile::NamedTempFile> {
    let prefix = BackupOwner::load_or_create(data_dir)?.prefix();
    let dir = data_dir.join("backups");
    loop {
        let tmp = tempfile::Builder::new()
            .prefix(&prefix)
            .rand_bytes(RANDOM_CHARS)
            .tempfile_in(&dir)?;
        // A copied catalog can share both the owner UUID and the backup
        // volume. Keep the lock through publication or cancellation. If its
        // recovery won the race between creation and locking, start afresh.
        match tmp.as_file().try_lock() {
            Ok(()) if tmp.path().try_exists()? => return Ok(tmp),
            Ok(()) | Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

fn remove_abandoned(entry: &std::fs::DirEntry) -> io::Result<()> {
    if !entry.file_type()?.is_file() {
        return Ok(());
    }
    let path = entry.path();
    let mut options = std::fs::File::options();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(&path)?;
    match file.try_lock() {
        Ok(()) => std::fs::remove_file(path),
        Err(TryLockError::WouldBlock) => Ok(()),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Called once after catalog lock acquisition, before admitting any backup workers.
/// Other backup writers use the unscoped `.backup-` prefix, which we cannot reclaim.
pub(crate) fn recover_backups(data_dir: &Path) -> io::Result<()> {
    let Some(owner) = BackupOwner::read(data_dir)? else {
        return Ok(());
    };
    let entries = match std::fs::read_dir(data_dir.join("backups")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let prefix = owner.prefix();
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .is_some_and(|tail| {
                tail.len() == RANDOM_CHARS && tail.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            && let Err(e) = remove_abandoned(&entry)
            // Another recovery, publication or cancellation can win the race.
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    Ok(())
}
