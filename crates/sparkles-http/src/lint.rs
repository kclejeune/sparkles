//! `POST /api/v1/tools/lint`: lint a SPARQL query or update, or a Turtle, TriG, N-Triples, N-Quads,
//! JSON-LD or SHACLC document (spec X04). RDF/XML is `415`. The JSON body is
//! `{text, language?, rules?, fix?}`; the answer is `{language, diagnostics}`, and with
//! `fix` also the fixed `text` and the number of fixes `applied`. Each diagnostic has
//! its range as lines and columns and, for the editor, as UTF-16 offsets (`from`, `to`).
//! The endpoint follows `--format-endpoint`, `--format-max-mb` and `--format-timeout`,
//! and shares the formatter's slots. The UI's WebAssembly module answers the same.

use super::format::api_error;
use super::{ApiError, ApiResult, St, blocking, content_type, err, read_body};
use axum::extract::Extension;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use serde_json::Value as J;
use sparkles_fmt::lint::{self, LintError};
use sparkles_fmt::protocol;
use sparkles_runtime::auth::Principal;
use sparkles_runtime::state::FormatEndpoint;

pub(super) async fn lint_handler(
    axum::extract::State(st): St,
    Extension(p): Extension<Principal>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> ApiResult {
    match st.format.endpoint {
        FormatEndpoint::Off => {
            return Err(err(
                StatusCode::NOT_FOUND,
                "linting is turned off on this server (--format-endpoint off)",
            ));
        }
        FormatEndpoint::Authenticated if p.is_anonymous() => {
            return Err(err(
                StatusCode::UNAUTHORIZED,
                "linting needs a signed-in caller on this server (--format-endpoint authenticated)",
            ));
        }
        _ => {}
    }
    if content_type(&headers) != "application/json" {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "send the document as application/json: {\"text\": …}",
        ));
    }
    let bytes = read_body(body, st.format.max_bytes, "--format-max-mb").await?;
    let memory = super::format::workspace(&st, bytes.len())?;
    let req: J = serde_json::from_slice(&bytes)
        .map_err(|e| api_error(protocol::bad_request(format!("invalid JSON: {e}"))))?;
    let protocol::LintRequest {
        text,
        language,
        mut opts,
        fix,
    } = protocol::lint_request(&req, || {
        protocol::lint_error(&LintError::UnsupportedLanguage("RDF/XML"))
    })
    .map_err(api_error)?;
    let text = text.to_owned();
    let deadline = std::time::Instant::now() + st.format.timeout;
    let permit = tokio::time::timeout_at(
        tokio::time::Instant::from_std(deadline),
        st.format.permits.clone().acquire_owned(),
    )
    .await
    .map_err(|_| timed_out())?
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    opts.deadline = Some(deadline);
    blocking(move || {
        let _permit = permit;
        let answer = protocol::lint_response(&text, language, &opts, fix, |text, found| {
            diagnostics(text, found, Some(deadline))
        })
        .map_err(|e| match e {
            LintError::Timeout => timed_out(),
            _ => api_error(protocol::lint_error(&e)),
        })?;
        Ok((
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            super::buffered::json(&answer, memory, None)?,
        )
            .into_response())
    })
    .await
}

fn timed_out() -> ApiError {
    err(
        StatusCode::REQUEST_TIMEOUT,
        "linting did not finish within --format-timeout",
    )
}

/// The findings as JSON, their UTF-16 offsets counted in one pass over the text within
/// the deadline.
fn diagnostics(
    text: &str,
    found: &[lint::Diagnostic],
    deadline: Option<std::time::Instant>,
) -> Result<Vec<J>, LintError> {
    let u16 = Utf16::new(text, found, deadline)?;
    Ok(found.iter().map(|d| diagnostic(&u16, d)).collect())
}

/// How many bytes [`Utf16::new`] reads between two looks at the clock.
const UTF16_CHUNK: usize = 1 << 16;

/// The UTF-16 offsets of the byte offsets of some findings and their fixes, counted in
/// one pass over the text rather than from its start for each offset, with the deadline
/// checked as it goes.
pub struct Utf16 {
    at: std::collections::HashMap<usize, usize>,
}

impl Utf16 {
    pub fn new(
        text: &str,
        found: &[lint::Diagnostic],
        deadline: Option<std::time::Instant>,
    ) -> Result<Utf16, LintError> {
        let late = || deadline.is_some_and(|d| std::time::Instant::now() > d);
        if late() {
            return Err(LintError::Timeout);
        }
        let mut offsets: Vec<usize> = Vec::with_capacity(found.len() * 2);
        for d in found {
            offsets.extend([d.start, d.end]);
            if let Some(f) = &d.fix {
                offsets.extend(f.edits.iter().flat_map(|e| [e.start, e.end]));
            }
        }
        offsets.sort_unstable();
        offsets.dedup();
        let mut at = std::collections::HashMap::with_capacity(offsets.len());
        let (mut byte, mut units) = (0, 0);
        for o in offsets {
            let mut b = o.min(text.len());
            while !text.is_char_boundary(b) {
                b -= 1;
            }
            while byte < b {
                let mut end = b.min(byte + UTF16_CHUNK);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                if end <= byte {
                    end = b;
                }
                units += text[byte..end].encode_utf16().count();
                byte = end;
                if late() {
                    return Err(LintError::Timeout);
                }
            }
            at.insert(o, units);
        }
        Ok(Utf16 { at })
    }

    fn get(&self, text_offset: usize) -> usize {
        self.at[&text_offset]
    }
}

/// A finding as JSON: lines and columns, `from` and `to` in UTF-16 code units, and the
/// fix of a rule whose fixes are safe. `utf16` holds the finding's offsets.
pub fn diagnostic(utf16: &Utf16, d: &lint::Diagnostic) -> J {
    protocol::diagnostic(d, |b| utf16.get(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(start: usize, end: usize) -> lint::Diagnostic {
        lint::Diagnostic {
            rule: "language-tag-case",
            severity: lint::Severity::Warning,
            message: String::new(),
            start,
            end,
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 1,
            fix: None,
        }
    }

    #[test]
    fn utf16_offsets_keep_to_the_deadline() {
        // a long text with a finding at its end, as POST /api/v1/tools/lint and the MCP tool convert
        let text = format!("{}\u{1F600}x", "é".repeat(8 << 20));
        let found = [finding(text.len() - 1, text.len())];
        let past = Some(std::time::Instant::now() - std::time::Duration::from_millis(1));
        assert!(matches!(
            Utf16::new(&text, &found, past),
            Err(LintError::Timeout)
        ));
        assert!(matches!(
            diagnostics(&text, &found, past),
            Err(LintError::Timeout)
        ));
        let u = Utf16::new(&text, &found, None).unwrap();
        assert_eq!(
            u.get(text.len() - 1),
            text[..text.len() - 1].encode_utf16().count()
        );
        assert_eq!(u.get(text.len()), text.encode_utf16().count());
    }
}
