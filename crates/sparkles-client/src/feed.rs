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
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio_util::sync::CancellationToken;

const EVENT_STREAM: &str = "text/event-stream";

/// The most bytes held for one event, over its fields and its unfinished line.
const MAX_EVENT: usize = 64 << 20;

/// The commits of a change feed as the server publishes them.
///
/// The server ends a stream after a few minutes, which is the end of the iteration and
/// not an error. To go on, open another stream after [`Self::position`]. The client does
/// not reconnect by itself. Dropping the stream closes the connection.
pub struct ChangeStream {
    body: Body,
    controls: Controls,
    events: EventParser,
    position: Option<u64>,
    done: bool,
}

/// What ends a stream from the caller's side. The body checks it only when it waits for
/// more bytes, and one chunk can hold several events.
struct Controls {
    cancel: Option<CancellationToken>,
    end: Option<Instant>,
    deadline: Option<Duration>,
}

impl Controls {
    fn check(&self) -> Result<()> {
        if self.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return Err(Error::Cancelled);
        }
        if self.end.is_some_and(|end| Instant::now() >= end) {
            return Err(Error::Deadline(self.deadline.unwrap_or_default()));
        }
        Ok(())
    }
}

impl ChangeStream {
    fn from_response(resp: Resp, after: Option<u64>) -> Result<Self> {
        let controls = Controls {
            cancel: resp.cancel.clone(),
            end: resp.end,
            deadline: resp.deadline,
        };
        let body = Body::new(resp);
        let media = body.meta.content_type.clone().unwrap_or_default();
        if media != EVENT_STREAM {
            return Err(Error::MediaType(media));
        }
        Ok(Self {
            body,
            controls,
            events: EventParser::new(MAX_EVENT),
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
            self.controls.check()?;
            let (used, event) = match self.events.feed(chunk) {
                Ok(fed) => fed,
                Err(e) => return Err(self.malformed(e)),
            };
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
                let commit = serde_json::from_str(&event.data).map_err(|e| self.malformed(e))?;
                Some(commit)
            }
            "error" => return Err(self.failure(&event.data)),
            // A later server may add events that this client does not know.
            _ => None,
        };
        self.position = id.or(self.position);
        Ok(commit)
    }

    fn malformed(&self, e: impl fmt::Display) -> Error {
        Error::Parse {
            format: "change feed event".into(),
            message: e.to_string(),
            request_id: self.body.meta.request_id.clone(),
        }
    }

    /// The error that an `error` event describes. The response had already started with
    /// `200`, so the status is the one that the same refusal has on a plain request.
    fn failure(&self, data: &str) -> Error {
        let body: Value = serde_json::from_str(data).unwrap_or(Value::Null);
        let status = match body.get("code").and_then(Value::as_str) {
            Some("access-changed") => StatusCode::CONFLICT,
            Some("history-gone") => StatusCode::GONE,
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
    ///
    /// An event larger than 64 MiB ends the stream with [`Error::Parse`], and
    /// [`ChangeStream::position`] stays at the commit before it. [`Self::changes`] and
    /// [`Self::changes_patch`] read such a commit without this limit.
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

impl Event {
    /// The bytes held by the fields.
    fn size(&self) -> usize {
        self.name.len() + self.id.as_ref().map_or(0, String::len) + self.data.len()
    }
}

/// The refusal of an event that needs more than this many bytes.
#[derive(Debug, PartialEq, thiserror::Error)]
#[error("an event exceeds {0} bytes")]
struct TooLarge(usize);

/// An incremental parser of `text/event-stream`, as the HTML standard defines it.
struct EventParser {
    /// The most bytes of `line` and `event` together.
    max: usize,
    line: Vec<u8>,
    event: Event,
    started: bool,
    /// The last line ended with a carriage return, so a line feed belongs to that ending.
    after_cr: bool,
}

impl EventParser {
    fn new(max: usize) -> Self {
        Self {
            max,
            line: Vec::new(),
            event: Event::default(),
            started: false,
            after_cr: false,
        }
    }

    /// Parse up to the end of the next event. Answers the bytes used and the event, if
    /// `chunk` completes one. An error releases the partial event, and the parser is not
    /// usable after it.
    fn feed(&mut self, chunk: &[u8]) -> Result<(usize, Option<Event>), TooLarge> {
        let fed = self.parse(chunk);
        if fed.is_err() {
            self.line = Vec::new();
            self.event = Event::default();
        }
        fed
    }

    fn parse(&mut self, chunk: &[u8]) -> Result<(usize, Option<Event>), TooLarge> {
        let mut at = 0;
        while at < chunk.len() {
            if std::mem::take(&mut self.after_cr) && chunk[at] == b'\n' {
                at += 1;
                continue;
            }
            let rest = &chunk[at..];
            let end = rest.iter().position(|b| matches!(b, b'\n' | b'\r'));
            let text = &rest[..end.unwrap_or(rest.len())];
            let held = self.line.len() + self.event.size();
            if text.len() > self.max.saturating_sub(held) {
                return Err(TooLarge(self.max));
            }
            self.line.extend_from_slice(text);
            let Some(end) = end else {
                return Ok((chunk.len(), None));
            };
            self.after_cr = rest[end] == b'\r';
            at += end + 1;
            if let Some(event) = self.end_line()? {
                return Ok((at, Some(event)));
            }
        }
        Ok((at, None))
    }

    /// Add the finished line to the event, or answer the event if the line is blank. The
    /// line is split before it is decoded, since decoding keeps every ASCII byte and the
    /// byte order mark in place.
    fn end_line(&mut self) -> Result<Option<Event>, TooLarge> {
        let bytes = std::mem::take(&mut self.line);
        let mut line = bytes.as_slice();
        if !std::mem::replace(&mut self.started, true) {
            line = line.strip_prefix("\u{feff}".as_bytes()).unwrap_or(line);
        }
        if line.is_empty() {
            let mut event = std::mem::take(&mut self.event);
            if event.data.ends_with('\n') {
                event.data.pop();
            }
            return Ok((event != Event::default()).then_some(event));
        }
        let (field, value) = match line.iter().position(|&b| b == b':') {
            Some(colon) => (&line[..colon], &line[colon + 1..]),
            None => (line, &[][..]),
        };
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match field {
            b"event" => self.event.name = self.decode(value, self.event.name.len(), 0)?,
            b"data" => {
                let value = self.decode(value, 0, 1)?;
                self.event.data.push_str(&value);
                self.event.data.push('\n');
            }
            b"id" if !value.contains(&0) => {
                let replaced = self.event.id.as_ref().map_or(0, String::len);
                self.event.id = Some(self.decode(value, replaced, 0)?);
            }
            _ => {}
        }
        Ok(None)
    }

    /// Decode a field's value if the event has room for it. The value takes the place of
    /// `replaced` bytes and brings `extra` bytes with it. The size is checked before
    /// anything is allocated, since each replacement character takes three bytes and can
    /// stand for a single invalid byte.
    fn decode(&self, value: &[u8], replaced: usize, extra: usize) -> Result<String, TooLarge> {
        let decoded: usize = value
            .utf8_chunks()
            .map(|chunk| {
                let mark = match chunk.invalid() {
                    [] => 0,
                    _ => char::REPLACEMENT_CHARACTER.len_utf8(),
                };
                chunk.valid().len() + mark
            })
            .sum();
        let held = self.event.size() - replaced;
        if decoded + extra > self.max.saturating_sub(held) {
            return Err(TooLarge(self.max));
        }
        Ok(String::from_utf8_lossy(value).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Parsed = Vec<(String, Option<String>, String)>;

    fn parse(chunks: &[&[u8]]) -> Parsed {
        parse_within(MAX_EVENT, chunks).unwrap()
    }

    fn parse_within(max: usize, chunks: &[&[u8]]) -> Result<Parsed, TooLarge> {
        let mut parser = EventParser::new(max);
        let mut out = Vec::new();
        for chunk in chunks {
            let mut rest = *chunk;
            while !rest.is_empty() {
                let fed = parser.feed(rest);
                let held = parser.line.len() + parser.event.size();
                assert!(held <= max, "{held} bytes held after {fed:?}");
                if fed.is_err() {
                    assert_eq!(held, 0, "a refused event is released");
                }
                let (used, event) = fed?;
                assert!(used > 0);
                rest = &rest[used..];
                out.extend(event.map(|e| (e.name, e.id, e.data)));
            }
        }
        Ok(out)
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

    #[test]
    fn the_size_of_an_event_is_limited_at_every_chunk_boundary() {
        // The first event fills the limit. The count starts again with the next event, and
        // finished comments are not held.
        let fits = "data: 0123456789\n\n: comment\n: comment\ndata: 1\ndata: 3\ndata: \n\n";
        let endless_line = "data: 0123456789A";
        let many_fields = "data: 1\ndata: 2\ndata: 3\ndata: 4\ndata: 5\ndata: 6\n";
        let bare_fields = "data\n".repeat(20);
        let mixed_fields = "event: 12345\nid: 12345\ndata: 1\n";
        // Each invalid byte is held as a replacement character of three bytes.
        let invalid_data = b"data: \xff\xff\xff\xff\xff\xff\n";
        let invalid_id = b"id: \xff\xff\xff\xff\xff\xff\n";
        let invalid_name = b"event: \xff\xff\xff\xff\xff\xff\n";
        let want = vec![
            (String::new(), None, "0123456789".into()),
            (String::new(), None, "1\n3\n".into()),
        ];
        let split = |text: &[u8], cut: usize| {
            let (a, b) = text.split_at(cut);
            parse_within(16, &[a, b])
        };
        for cut in 0..=fits.len() {
            assert_eq!(split(fits.as_bytes(), cut).as_ref(), Ok(&want), "{cut}");
        }
        for text in [
            endless_line.as_bytes(),
            many_fields.as_bytes(),
            bare_fields.as_bytes(),
            mixed_fields.as_bytes(),
            invalid_data,
            invalid_id,
            invalid_name,
        ] {
            for cut in 0..=text.len() {
                assert_eq!(split(text, cut), Err(TooLarge(16)), "{text:?} cut at {cut}");
            }
            let bytes: Vec<&[u8]> = text.chunks(1).collect();
            assert_eq!(parse_within(16, &bytes), Err(TooLarge(16)), "{text:?}");
        }
    }

    #[test]
    fn a_value_over_the_limit_is_refused_before_it_is_held() {
        for field in ["data", "id", "event"] {
            let mut parser = EventParser::new(16);
            parser.feed(b"data: 1\n").unwrap();
            parser.line = [field.as_bytes(), b": \xff\xff\xff\xff\xff"].concat();
            assert_eq!(parser.end_line(), Err(TooLarge(16)), "{field}");
            let want = Event {
                data: "1\n".into(),
                ..Event::default()
            };
            assert_eq!(parser.event, want, "{field}");
        }
    }

    #[test]
    fn invalid_utf8_counts_as_its_replacement_characters() {
        let marks = |n: usize| "\u{fffd}".repeat(n);
        for (text, want) in [
            // Five replacement characters and the line feed fill the limit.
            (
                &b"data: \xff\xff\xff\xff\xff\n\n"[..],
                (String::new(), None, marks(5)),
            ),
            // A repeated field replaces the value before it.
            (
                b"id: \xff\xff\xff\nid: \xff\xff\xff\n\n",
                (String::new(), Some(marks(3)), String::new()),
            ),
            (
                b"event: \xff\xff\nevent: \xff\xff\xff\n\n",
                (marks(3), None, String::new()),
            ),
            // Comments and unknown fields are not held.
            (
                b":\xff\xff\xff\xff\xff\xff\nx:\xff\xff\xff\xff\xff\xff\ndata: 1\n\n",
                (String::new(), None, "1".into()),
            ),
        ] {
            assert_eq!(parse_within(16, &[text]), Ok(vec![want]), "{text:?}");
        }
    }

    #[tokio::test]
    async fn an_event_over_the_limit_ends_the_stream() {
        for chunks in [
            [&b"id: 4\n\ndata: 01234"[..], b"5678901234", b"5678901234"],
            [
                b"id: 4\n\ndata: 0123\n",
                b"data: 0123\ndata: 0123\n",
                b"data: 0123\n\n",
            ],
            [b"id: 4\n\ndata: \xff\xff\xff", b"\xff\xff\xff\xff", b"\n\n"],
        ] {
            let chunks = chunks.map(|c| Ok::<_, std::io::Error>(Bytes::from_static(c)));
            let body = reqwest::Body::wrap_stream(futures_util::stream::iter(chunks));
            let response = axum::http::Response::builder()
                .header("content-type", EVENT_STREAM)
                .header("x-request-id", "r1")
                .body(body)
                .unwrap();
            let resp = Resp {
                response: response.into(),
                cancel: None,
                deadline: None,
                end: None,
                idle: None,
            };
            let mut stream = ChangeStream::from_response(resp, None).unwrap();
            stream.events = EventParser::new(20);
            let error = stream.next().await.unwrap().unwrap_err();
            assert!(
                matches!(&error, Error::Parse { message, .. } if message.contains("20 bytes")),
                "{error:?}"
            );
            assert_eq!(error.request_id(), Some("r1"));
            assert_eq!(stream.events.line.len() + stream.events.event.size(), 0);
            assert!(stream.next().await.is_none());
            assert_eq!(stream.position(), Some(4));
        }
    }
}
