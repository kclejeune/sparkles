//! Shared task admission and path-redaction helpers used by runtime and HTTP handlers.

use super::*;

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

/// Two catalogs may write to the same backup mount. Only the holder of the
/// originating catalog lock may discard a server's interrupted dumps.
fn staging_prefix(data_dir: &std::path::Path) -> std::io::Result<String> {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let root = data_dir.canonicalize()?;
    let key = Sha256::digest(root.as_os_str().as_encoded_bytes());
    let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key);
    Ok(format!(".sparkles-nq-{key}-"))
}

/// Stage a dump beside its destination so publication is a single rename.
pub fn stage_backup(data_dir: &std::path::Path) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(&staging_prefix(data_dir)?)
        .rand_bytes(RANDOM_CHARS)
        .tempfile_in(data_dir.join("backups"))
}

/// Called once after catalog lock acquisition, before admitting any backup workers.
/// Other backup writers use the unscoped `.backup-` prefix, which we cannot reclaim.
pub(crate) fn recover_backups(data_dir: &std::path::Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(data_dir.join("backups")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let prefix = staging_prefix(data_dir)?;
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .is_some_and(|tail| {
                tail.len() == RANDOM_CHARS && tail.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            && entry.file_type()?.is_file()
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
