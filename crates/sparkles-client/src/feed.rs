//! Change feeds that arrive as a stream: server-sent events with one commit each, and a
//! page of RDF Patches.

use crate::admin_types::ChangeFeedCommitsItem;
use crate::client::{Resp, diagnostic};
use crate::error::{Error, Result};
use crate::merge::ChangesOptions;
use crate::results::{Body, BodyStream, io_or_parse};
use crate::{At, Dataset, PatchFormat, ResponseMeta, routes};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use reqwest::StatusCode;
use serde_json::Value;
use std::fmt;
use std::time::Duration;
use tokio::io::AsyncBufReadExt;

const EVENT_STREAM: &str = "text/event-stream";

/// The commits of a change feed as the server publishes them.
///
/// The server ends a stream after a few minutes, which is the end of the iteration and
/// not an error. To go on, open another stream after [`Self::position`]. The client does
/// not reconnect by itself. Dropping the stream closes the connection.
pub struct ChangeStream {
    body: Body,
    events: EventParser,
    position: Option<u64>,
    done: bool,
}

impl ChangeStream {
    fn from_response(resp: Resp, after: Option<u64>) -> Result<Self> {
        let body = Body::new(resp);
        let media = body.meta.content_type.clone().unwrap_or_default();
        if media != EVENT_STREAM {
            return Err(Error::MediaType(media));
        }
        Ok(Self {
            body,
            events: EventParser::default(),
            position: after,
            done: false,
        })
    }

    /// The next commit, or `None` when the server ends the stream. An error ends the
    /// stream too. A call that is dropped before it finishes loses no event.
    pub async fn next(&mut self) -> Option<Result<ChangeFeedCommitsItem>> {
        if self.done {
            return None;
        }
        let item = self.read().await.transpose();
        self.done = !matches!(item, Some(Ok(_)));
        item
    }

    async fn read(&mut self) -> Result<Option<ChangeFeedCommitsItem>> {
        loop {
            let chunk = match self.body.reader.fill_buf().await {
                Ok(chunk) => chunk,
                Err(e) => {
                    let Body {
                        url,
                        deadline,
                        meta,
                        ..
                    } = &self.body;
                    return Err(io_or_parse(e, "change feed", url, *deadline, meta));
                }
            };
            // An event without its blank line is incomplete and is not used.
            if chunk.is_empty() {
                return Ok(None);
            }
            let (used, event) = self.events.feed(chunk);
            self.body.reader.consume(used);
            if let Some(event) = event
                && let Some(commit) = self.dispatch(event)?
            {
                return Ok(Some(commit));
            }
        }
    }

    fn dispatch(&mut self, event: Event) -> Result<Option<ChangeFeedCommitsItem>> {
        let id = event.id.as_deref().and_then(|id| id.parse().ok());
        let commit = match event.name.as_str() {
            _ if event.data.is_empty() => None,
            "commit" => {
                let commit = serde_json::from_str(&event.data).map_err(|e| Error::Parse {
                    format: "change feed event".into(),
                    message: e.to_string(),
                    request_id: self.body.meta.request_id.clone(),
                })?;
                Some(commit)
            }
            "error" => return Err(self.failure(&event.data)),
            // A later server may add events that this client does not know.
            _ => None,
        };
        self.position = id.or(self.position);
        Ok(commit)
    }

    /// The error that an `error` event describes. The response had already started with
    /// `200`, so the status is the one that the same refusal has on a plain request.
    fn failure(&self, data: &str) -> Error {
        let body: Value = serde_json::from_str(data).unwrap_or(Value::Null);
        let status = match body.get("code").and_then(Value::as_str) {
            Some("access-changed") => StatusCode::CONFLICT,
            Some("changes-too-large") => StatusCode::INSUFFICIENT_STORAGE,
            Some("over-budget") => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let mut error = diagnostic(status, "GET".into(), self.body.url.clone(), body, || {
            data.to_string()
        });
        error.request_id = error
            .request_id
            .or_else(|| self.body.meta.request_id.clone());
        Error::Status(error)
    }

    /// The commit to continue after with [`ChangesOptions::after`]. It is the last commit
    /// returned, or a later one when the server has passed commits that do not touch the
    /// selected graph. It is `None` until the server names a commit, unless the stream
    /// started after a commit number.
    pub fn position(&self) -> Option<u64> {
        self.position
    }

    /// The response's metadata.
    pub fn meta(&self) -> &ResponseMeta {
        &self.body.meta
    }

    /// The commits as a `futures::Stream`.
    pub fn into_stream(self) -> impl Stream<Item = Result<ChangeFeedCommitsItem>> + Send {
        futures_util::stream::unfold(self, |mut s| async move { s.next().await.map(|r| (r, s)) })
    }
}

impl fmt::Debug for ChangeStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChangeStream")
            .field("position", &self.position)
            .field("meta", &self.body.meta)
            .finish_non_exhaustive()
    }
}

/// A page of a change feed as RDF Patches, one after another in commit order. Each leads
/// from its parent's state to the commit's.
pub struct ChangePatches {
    body: BodyStream,
    meta: ResponseMeta,
    url: String,
    deadline: Option<Duration>,
    format: PatchFormat,
    position: Option<u64>,
}

impl ChangePatches {
    fn from_response(resp: Resp, format: PatchFormat) -> Result<Self> {
        let position = resp
            .response
            .headers()
            .get("sparkles-changes-next")
            .and_then(|v| v.to_str().ok()?.trim().parse().ok());
        let Body {
            reader,
            meta,
            url,
            deadline,
        } = Body::new(resp);
        let media = meta.content_type.clone().unwrap_or_default();
        if media != patch_media(format) {
            return Err(Error::MediaType(media));
        }
        Ok(Self {
            body: reader.into_inner(),
            meta,
            url,
            deadline,
            format,
            position,
        })
    }

    /// The commit to continue after with [`ChangesOptions::after`], once the whole page
    /// has been read and applied.
    pub fn position(&self) -> Option<u64> {
        self.position
    }

    pub fn format(&self) -> PatchFormat {
        self.format
    }

    /// The response's metadata.
    pub fn meta(&self) -> &ResponseMeta {
        &self.meta
    }

    /// The next bytes of the page, or `None` at its end. A chunk may end inside a row.
    pub async fn next(&mut self) -> Option<Result<Bytes>> {
        let chunk = self.body.next().await?;
        Some(chunk.map_err(|e| {
            io_or_parse(
                e,
                patch_media(self.format),
                &self.url,
                self.deadline,
                &self.meta,
            )
        }))
    }

    /// The remaining bytes of the page.
    pub async fn collect(mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(chunk) = self.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    /// The bytes as a `futures::Stream`.
    pub fn into_stream(self) -> impl Stream<Item = Result<Bytes>> + Send {
        futures_util::stream::unfold(self, |mut s| async move { s.next().await.map(|r| (r, s)) })
    }
}

impl fmt::Debug for ChangePatches {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChangePatches")
            .field("format", &self.format)
            .field("position", &self.position)
            .field("meta", &self.meta)
            .finish_non_exhaustive()
    }
}

fn patch_media(format: PatchFormat) -> &'static str {
    match format {
        PatchFormat::Text => "application/rdf-patch",
        PatchFormat::Binary => "application/rdf-patch+thrift",
    }
}

impl Dataset {
    /// Follow the change feed as server-sent events: the commits after a given one, and
    /// then each new commit when it is published. [`ChangesOptions::limit`] is the most
    /// commits that the server reads at once, and [`ChangesOptions::wait`] is refused,
    /// since a stream always waits.
    ///
    /// Without [`ChangesOptions::after`] the stream starts after the head of the moment.
    /// Name a commit to be sure that none is missed when the first connection fails.
    /// A deadline covers the whole stream. An idle timeout has to be longer than the 15
    /// seconds between the server's keep-alive comments.
    pub async fn changes_stream(&self, options: &ChangesOptions) -> Result<ChangeStream> {
        if options.wait.is_some() {
            return Err(Error::config(
                "wait applies to a page of the change feed. A stream always waits for commits",
            ));
        }
        let mut request = self.admin(&routes::CHANGES, &[], &options.call)?;
        options.apply(&mut request)?;
        request.accept = Some(EVENT_STREAM);
        let after = match options.after {
            Some(At::Commit(n)) => Some(n),
            _ => None,
        };
        ChangeStream::from_response(self.client.send(request).await?, after)
    }

    /// One page of the change feed as RDF Patches. The page ends before a commit that
    /// changes more quads than the server lists, and a page that would start with one is
    /// refused with the code `changes-too-large`.
    pub async fn changes_patch(
        &self,
        options: &ChangesOptions,
        format: PatchFormat,
    ) -> Result<ChangePatches> {
        let mut request = self.admin(&routes::CHANGES, &[], &options.call)?;
        options.apply(&mut request)?;
        request.accept = Some(patch_media(format));
        ChangePatches::from_response(self.client.send(request).await?, format)
    }
}

/// One event of an event stream.
#[derive(Debug, Default, PartialEq)]
struct Event {
    name: String,
    id: Option<String>,
    data: String,
}

/// An incremental parser of `text/event-stream`, as the HTML standard defines it.
#[derive(Default)]
struct EventParser {
    line: Vec<u8>,
    event: Event,
    started: bool,
    /// The last line ended with a carriage return, so a line feed belongs to that ending.
    after_cr: bool,
}

impl EventParser {
    /// Parse up to the end of the next event. Answers the bytes used and the event, if
    /// `chunk` completes one.
    fn feed(&mut self, chunk: &[u8]) -> (usize, Option<Event>) {
        let mut at = 0;
        while at < chunk.len() {
            if std::mem::take(&mut self.after_cr) && chunk[at] == b'\n' {
                at += 1;
                continue;
            }
            let rest = &chunk[at..];
            let Some(end) = rest.iter().position(|b| matches!(b, b'\n' | b'\r')) else {
                self.line.extend_from_slice(rest);
                return (chunk.len(), None);
            };
            self.line.extend_from_slice(&rest[..end]);
            self.after_cr = rest[end] == b'\r';
            at += end + 1;
            if let Some(event) = self.end_line() {
                return (at, Some(event));
            }
        }
        (at, None)
    }

    fn end_line(&mut self) -> Option<Event> {
        let bytes = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&bytes);
        let mut line = line.as_ref();
        if !std::mem::replace(&mut self.started, true) {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if line.is_empty() {
            let mut event = std::mem::take(&mut self.event);
            if event.data.ends_with('\n') {
                event.data.pop();
            }
            return (event != Event::default()).then_some(event);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event.name = value.into(),
            "data" => {
                self.event.data.push_str(value);
                self.event.data.push('\n');
            }
            "id" if !value.contains('\0') => self.event.id = Some(value.into()),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(chunks: &[&[u8]]) -> Vec<(String, Option<String>, String)> {
        let mut parser = EventParser::default();
        let mut out = Vec::new();
        for chunk in chunks {
            let mut rest = *chunk;
            while !rest.is_empty() {
                let (used, event) = parser.feed(rest);
                assert!(used > 0);
                rest = &rest[used..];
                out.extend(event.map(|e| (e.name, e.id, e.data)));
            }
        }
        out
    }

    #[test]
    fn events_parse_at_every_chunk_boundary_and_line_ending() {
        let text = "\u{feff}:\n\nevent: commit\nid: 4\ndata: {\"a\":\ndata: \"é\"}\n\nid: 9\n\nevent:x\ndata\n\n";
        let want = vec![
            ("commit".into(), Some("4".into()), "{\"a\":\n\"é\"}".into()),
            (String::new(), Some("9".into()), String::new()),
            ("x".into(), None, String::new()),
        ];
        for ending in ["\n", "\r\n", "\r"] {
            let text = text.replace('\n', ending);
            assert_eq!(parse(&[text.as_bytes()]), want, "{ending:?}");
            for cut in 1..text.len() {
                let (a, b) = text.as_bytes().split_at(cut);
                assert_eq!(parse(&[a, b]), want, "{ending:?} cut at {cut}");
            }
            let bytes: Vec<&[u8]> = text.as_bytes().chunks(1).collect();
            assert_eq!(parse(&bytes), want, "{ending:?} in single bytes");
        }
    }

    #[test]
    fn an_event_without_its_blank_line_is_not_reported() {
        assert!(parse(&[b"event: commit\nid: 4\ndata: {}\n"]).is_empty());
    }
}
