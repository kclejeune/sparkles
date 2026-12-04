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
