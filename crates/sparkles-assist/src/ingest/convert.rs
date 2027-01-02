//! Conversion of an ingested document to the text of its rendition (spec C18 §7.1):
//! plain text and Markdown as they are, HTML to Markdown, PDF to Markdown through
//! pdf-inspector (§7.1.1), Word, PowerPoint and OpenDocument files to Markdown through
//! sparkles-office, and the refusals of each.
//!
//! The text that comes out is already normalized as `register_source` normalizes it
//! (NFC, `\n` line ends), so that the page offsets recorded here are offsets in the
//! rendition itself.

use crate::mcp::memory::ingest::normalize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// The default ceiling of an input document, in bytes (§7.1).
pub const MAX_INPUT_BYTES: usize = 10 << 20;
/// The default ceiling of the text of one source, in bytes (§7.1).
pub const MAX_TEXT_BYTES: usize = crate::mcp::memory::ingest::MAX_TEXT_BYTES;

/// The Office formats: short name, media type, format.
const OFFICE: [(&str, &str, Format); 6] = [
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Format::Docx,
    ),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Format::Pptx,
    ),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Format::Xlsx,
    ),
    (
        "odt",
        "application/vnd.oasis.opendocument.text",
        Format::Odt,
    ),
    (
        "odp",
        "application/vnd.oasis.opendocument.presentation",
        Format::Odp,
    ),
    (
        "ods",
        "application/vnd.oasis.opendocument.spreadsheet",
        Format::Ods,
    ),
];

/// What a document is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Markdown,
    Html,
    Pdf,
    Csv,
    Tsv,
    Docx,
    Pptx,
    Xlsx,
    Odt,
    Odp,
    Ods,
}

/// The first bytes of an OLE compound file.
const OLE_SIGNATURE: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

impl Format {
    pub fn media_type(self) -> &'static str {
        match self {
            Format::Text => "text/plain",
            Format::Markdown => "text/markdown",
            Format::Html => "text/html",
            Format::Pdf => "application/pdf",
            Format::Csv => "text/csv",
            Format::Tsv => "text/tab-separated-values",
            Format::Docx => OFFICE[0].1,
            Format::Pptx => OFFICE[1].1,
            Format::Xlsx => OFFICE[2].1,
            Format::Odt => OFFICE[3].1,
            Format::Odp => OFFICE[4].1,
            Format::Ods => OFFICE[5].1,
        }
    }

    /// Whether the format is a spreadsheet, which is mapped sheet by sheet (§7.8).
    pub fn is_spreadsheet(self) -> bool {
        matches!(self, Format::Xlsx | Format::Ods)
    }

    /// The short name of the format, as results report it.
    pub fn name(self) -> &'static str {
        match self {
            Format::Text => "text",
            Format::Markdown => "markdown",
            Format::Html => "html",
            Format::Pdf => "pdf",
            Format::Csv => "csv",
            Format::Tsv => "tsv",
            Format::Docx => "docx",
            Format::Pptx => "pptx",
            Format::Xlsx => "xlsx",
            Format::Odt => "odt",
            Format::Odp => "odp",
            Format::Ods => "ods",
        }
    }

    /// A media type or a short name, such as `text/html` or `pdf`.
    pub fn parse(s: &str) -> Option<Format> {
        let base = s.split(';').next()?.trim().to_ascii_lowercase();
        Some(match base.as_str() {
            "text/plain" | "text" | "txt" => Format::Text,
            "text/markdown" | "text/x-markdown" | "markdown" | "md" => Format::Markdown,
            "text/html" | "application/xhtml+xml" | "html" | "htm" => Format::Html,
            "application/pdf" | "pdf" => Format::Pdf,
            "text/csv" | "application/csv" | "csv" => Format::Csv,
            "text/tab-separated-values" | "tsv" | "tab" => Format::Tsv,
            other => {
                return OFFICE
                    .iter()
                    .find(|(n, m, _)| *n == other || *m == other)
                    .map(|(_, _, f)| *f);
            }
        })
    }

    /// The format a file name's extension names.
    pub fn from_name(name: &str) -> Option<Format> {
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        Some(match ext.as_str() {
            "txt" | "text" => Format::Text,
            "md" | "markdown" | "mdown" => Format::Markdown,
            "html" | "htm" | "xhtml" => Format::Html,
            "pdf" => Format::Pdf,
            "csv" => Format::Csv,
            "tsv" | "tab" => Format::Tsv,
            other => {
                return OFFICE
                    .iter()
                    .find(|(n, _, _)| *n == other)
                    .map(|(_, _, f)| *f);
            }
        })
    }

    /// The format of `bytes` from their first bytes, when they say: a PDF header or an
    /// HTML start.
    pub fn sniff(bytes: &[u8]) -> Option<Format> {
        let head = &bytes[..bytes.len().min(1024)];
        if head.starts_with(b"%PDF-") {
            return Some(Format::Pdf);
        }
        #[cfg(feature = "office")]
        if head.starts_with(b"PK\x03\x04") {
            return sparkles_office::sniff(bytes).and_then(|f| Format::parse(f.name()));
        }
        let s = String::from_utf8_lossy(head)
            .trim_start()
            .to_ascii_lowercase();
        if s.starts_with("<!doctype html") || s.starts_with("<html") {
            return Some(Format::Html);
        }
        None
    }

    /// The format of a document: the declared one when it is known, else the file
    /// name's, else what the bytes show, else plain text. A declared type that is not
    /// one of the inputs is `unsupported-format`.
    pub fn detect(
        declared: Option<&str>,
        name: Option<&str>,
        bytes: &[u8],
    ) -> Result<Format, Refusal> {
        if let Some(d) = declared.filter(|d| !d.trim().is_empty()) {
            let base = d
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            // a generic type says nothing: look further
            if base != "application/octet-stream" {
                return Format::parse(d)
                    .ok_or_else(|| Refusal::unsupported("the declared media type"));
            }
        }
        if let Some(f) = Format::sniff(bytes) {
            return Ok(f);
        }
        // an OLE compound file is a legacy binary Office document or a password-protected
        // one, whatever its name says, and it is not text
        if bytes.starts_with(OLE_SIGNATURE) {
            return Err(Refusal::new(
                "unsupported-format",
                415,
                "the file is a legacy binary Office document or a password-protected one: save it as docx, pptx or xlsx without a password",
            ));
        }
        if let Some(f) = name.and_then(Format::from_name) {
            return Ok(f);
        }
        Ok(Format::Text)
    }
}

/// A page that conversion could not read, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct PageReason {
    /// 1-based
    pub page: u32,
    pub reasons: Vec<String>,
}

/// Why a document was not converted.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    /// `unsupported-format`, `too-large`, `not-utf8`, `empty`, `needs-ocr`,
    /// `conversion-failed`, `conversion-timeout`, `ocr-failed` or `cancelled`
    pub code: &'static str,
    pub status: u16,
    pub message: String,
    /// the pages that need OCR, with pdf-inspector's reasons
    pub pages: Vec<PageReason>,
    /// fonts whose codes could not be mapped to text
    pub fonts: Vec<String>,
}

impl Refusal {
    pub fn new(code: &'static str, status: u16, message: impl Into<String>) -> Refusal {
        Refusal {
            code,
            status,
            message: message.into(),
            pages: Vec::new(),
            fonts: Vec::new(),
        }
    }

    pub fn unsupported(what: &str) -> Refusal {
        Refusal::new(
            "unsupported-format",
            415,
            format!(
                "{what} cannot be ingested: send plain text, Markdown, HTML, PDF, Word, PowerPoint, Excel, OpenDocument, CSV or TSV (RDF goes through the upload)"
            ),
        )
    }

    pub fn json(&self) -> Value {
        let mut j = json!({ "code": self.code, "message": self.message });
        if !self.pages.is_empty() {
            j["pages"] = self
                .pages
                .iter()
                .map(|p| json!({ "page": p.page, "reasons": p.reasons }))
                .collect::<Vec<_>>()
                .into();
        }
        if !self.fonts.is_empty() {
            j["fonts"] = self.fonts.clone().into();
        }
        j
    }
}

/// A picture inside a document that a `describe` model may read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedImage {
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
    pub alt: Option<String>,
}

/// A converted document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Converted {
    /// the rendition's text, normalized
    pub text: String,
    /// the media type of the original document
    pub media_type: String,
    /// the document's own title (HTML `<title>`, PDF `/Title`)
    pub title: Option<String>,
    /// the code point offset at which each page starts (PDF)
    pub page_starts: Vec<usize>,
    /// the pictures of an Office document, by the index of the `<!-- image:K -->` line
    /// that stands for each
    pub images: Vec<EmbeddedImage>,
    /// pages read by OCR
    pub ocr_pages: Vec<u32>,
    /// pages left out under `allowPartial`
    pub omitted_pages: Vec<u32>,
    /// what the conversion noticed, such as broken font encodings kept under
    /// `allowPartial`
    pub notes: Vec<String>,
}

impl Converted {
    /// Replace the rendition text and retain converter-owned page markers. An edit can
    /// consume part or all of a marker, including markers of multiple pages.
    pub fn replace_text(
        &mut self,
        redacted: String,
        edits: &[sparkles_memory_import::redact::Edit],
    ) {
        if self.page_starts.is_empty() || edits.is_empty() {
            self.text = redacted;
            return;
        }
        let offsets = sparkles_memory_import::redact::remap_char_offsets(
            &self.text,
            &redacted,
            edits,
            &self.page_starts,
        );
        let pages = PageMap::new(&self.text, &self.page_starts).pages;
        let mut chars = redacted.char_indices();
        let mut at = 0;
        let mut copied = 0;
        let mut added = 0;
        let mut text = String::new();
        for ((start, offset), page) in self.page_starts.iter_mut().zip(offsets).zip(pages) {
            while at < offset && chars.next().is_some() {
                at += 1;
            }
            *start = offset + added;
            let byte = chars
                .clone()
                .next()
                .map_or(redacted.len(), |(byte, _)| byte);
            if let Some(page) = page
                && marker_at(&redacted[byte..]) != Some(page)
            {
                text.push_str(&redacted[copied..byte]);
                let marker = format!("\n<!-- Page {page} -->\n");
                text.push_str(&marker);
                copied = byte;
                *start += 1; // The marker starts after the inserted newline.
                added += marker.len();
            }
        }
        text.push_str(&redacted[copied..]);
        self.text = text;
    }
}

/// The page of each page start of a rendition, read once. Reading a start's marker with
/// `chars().skip(start)` scans the text from its beginning, so a lookup for every fact or
/// page of a long PDF took time quadratic in the text.
pub struct PageMap<'a> {
    starts: &'a [usize],
    pages: Vec<Option<u32>>,
}

impl<'a> PageMap<'a> {
    /// The pages that start at `starts`, which are ascending code point offsets in `text`.
    pub fn new(text: &str, starts: &'a [usize]) -> PageMap<'a> {
        debug_assert!(starts.windows(2).all(|w| w[0] <= w[1]));
        let mut chars = text.char_indices();
        let mut at = 0;
        let pages = starts
            .iter()
            .map(|&start| {
                while at < start && chars.next().is_some() {
                    at += 1;
                }
                // a start past the end has no marker
                let (byte, _) = chars.clone().next()?;
                marker_at(&text[byte..])
            })
            .collect();
        PageMap { starts, pages }
    }

    pub fn entries(&self) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.starts
            .iter()
            .zip(&self.pages)
            .filter_map(|(&start, &page)| page.map(|page| (start, page)))
    }

    /// The page whose marker starts the last page start at or before `offset`.
    pub fn page_of(&self, offset: usize) -> Option<u32> {
        let i = self.starts.partition_point(|s| *s <= offset);
        *self.pages.get(i.checked_sub(1)?)?
    }
}

fn marker_at(text: &str) -> Option<u32> {
    let end = text
        .char_indices()
        .nth(24)
        .map_or(text.len(), |(byte, _)| byte);
    marker_page(&text[..end])
}

/// The page number of a `<!-- Page N -->` marker at the start of `s`.
pub use crate::mcp::memory::ingest::marker_page;

/// The offsets of the page markers of a PDF rendition: each `<!-- Page N -->` that
/// starts a line.
pub fn page_starts(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        if marker_page(line.trim_end()).is_some() && line.trim_end().ends_with("-->") {
            out.push(offset);
        }
        offset += line.chars().count();
    }
    out
}

/// How to convert.
#[derive(Clone)]
// the workers and the picture limit serve PDF and Office conversion only
#[cfg_attr(not(any(feature = "pdf", feature = "office")), allow(dead_code))]
pub struct Options {
    /// convert what can be read of a PDF that needs OCR, and record the rest
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub allow_partial: bool,
    pub max_input: usize,
    pub max_text: usize,
    /// when the conversion must end
    pub deadline: Instant,
    /// set to stop the conversion
    pub cancel: Arc<AtomicBool>,
    /// the PDF workers and the OCR configuration of the server
    pub pdf: Arc<super::PdfRuntime>,
    /// how many pictures of an Office document to return for a `describe` model; 0 leaves
    /// their alt text in the text
    #[cfg_attr(not(feature = "office"), allow(dead_code))]
    pub max_images: usize,
}

/// Convert `bytes` of format `format`. CSV and TSV are not converted to text (§7.8)
/// and are refused here.
pub fn convert(bytes: &[u8], format: Format, o: &Options) -> Result<Converted, Refusal> {
    if bytes.len() > o.max_input {
        return Err(Refusal::new(
            "too-large",
            413,
            format!(
                "the document has {} bytes; ingestion takes at most {}",
                bytes.len(),
                o.max_input
            ),
        ));
    }
    let mut out = match format {
        Format::Text | Format::Markdown => {
            let text = utf8(bytes)?;
            Converted {
                text: normalize(text.strip_prefix('\u{feff}').unwrap_or(text)),
                media_type: format.media_type().into(),
                ..Default::default()
            }
        }
        Format::Html => {
            let page = html(utf8(bytes)?, o)?;
            Converted {
                text: page.markdown,
                media_type: format.media_type().into(),
                title: page.title,
                ..Default::default()
            }
        }
        Format::Pdf => pdf(bytes, o)?,
        Format::Csv | Format::Tsv | Format::Xlsx | Format::Ods => {
            return Err(Refusal::new(
                "unsupported-format",
                415,
                "a table is mapped to triples, not converted to text",
            ));
        }
        Format::Docx | Format::Pptx | Format::Odt | Format::Odp => office(bytes, format, o)?,
    };
    if out.text.trim().is_empty() {
        return Err(Refusal::new("empty", 422, "the document holds no text"));
    }
    if out.text.len() > o.max_text {
        return Err(Refusal::new(
            "too-large",
            413,
            format!(
                "the document's text has {} bytes; a source holds at most {}: split the document",
                out.text.len(),
                o.max_text
            ),
        ));
    }
    if matches!(format, Format::Pdf | Format::Pptx | Format::Odp) {
        out.page_starts = page_starts(&out.text);
    }
    Ok(out)
}

/// A bound on how many times shorter normalization can make a text, in bytes. The most
/// that NFC saves is a factor of 3.5, for the seven bytes of U+1FBE U+0308 U+0301, which
/// become the two of U+0390.
const NORMALIZED_SHRINK: usize = 4;

/// The least text that [`normalize_by`] normalizes between two checks, in bytes.
const NORMALIZED_PART: usize = 1 << 16;

/// [`normalize`] in parts, with `check` before each part, after every [`NORMALIZED_PART`]
/// bytes of the search for its end, and at the end. A part ends before a starter that does
/// not compose with the end of the part, in any script, and not inside a `\r\n`. Only a
/// run of combining marks has no such place, and it stays in one part.
fn normalize_by<E>(text: &str, check: impl Fn() -> Result<(), E>) -> Result<String, E> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut from = NORMALIZED_PART;
    while !rest.is_empty() {
        check()?;
        from = from.min(rest.len());
        while !rest.is_char_boundary(from) {
            from += 1;
        }
        let mut next = None;
        let mut checked = from;
        for (n, c) in rest[from..].char_indices() {
            let at = from + n;
            let in_break = c == '\n' && rest.as_bytes()[at - 1] == b'\r';
            if !in_break && sparkles::sparql::nfc_starter(c) {
                next = Some((at, c));
                break;
            }
            if at - checked >= NORMALIZED_PART {
                check()?;
                checked = at;
            }
        }
        let end = next.map_or(rest.len(), |(at, _)| at);
        let part = normalize(&rest[..end]);
        if let Some((_, c)) = next
            && composes(&part, c)
        {
            // the part has to hold `c` too; only a few starters in a row compose, such as
            // the three letters of a Hangul syllable, so this repeats a few times at most
            from = end + c.len_utf8();
            continue;
        }
        out.push_str(&part);
        rest = &rest[end..];
        from = NORMALIZED_PART;
    }
    check()?;
    Ok(out)
}

/// Whether the starter `next` composes with the last character of the normalized `part`.
fn composes(part: &str, next: char) -> bool {
    use sparkles::sparql::nfc;
    let Some(last) = part.chars().next_back() else {
        return false;
    };
    let next = next.to_string();
    nfc(&format!("{last}{next}")) != format!("{last}{}", nfc(&next))
}

/// How often a wait for a conversion looks at its cancel flag.
#[cfg(any(feature = "pdf", feature = "office"))]
pub(super) const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// Why a conversion gave no result.
#[cfg(any(feature = "pdf", feature = "office"))]
pub(super) enum NoResult {
    Timeout,
    Cancelled,
    /// the converter ended without one
    Gone,
}

/// The result of a conversion on `rx`, waiting until `until` or `cancel`.
#[cfg(any(feature = "pdf", feature = "office"))]
pub(super) fn receive<T>(
    rx: &std::sync::mpsc::Receiver<T>,
    until: Instant,
    cancel: &AtomicBool,
) -> Result<T, NoResult> {
    use std::sync::mpsc::RecvTimeoutError;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(CANCEL_POLL)) {
            Ok(v) => return Ok(v),
            Err(RecvTimeoutError::Disconnected) => return Err(NoResult::Gone),
            Err(RecvTimeoutError::Timeout) if cancel.load(Ordering::Relaxed) => {
                return Err(NoResult::Cancelled);
            }
            Err(RecvTimeoutError::Timeout) if left.is_zero() => return Err(NoResult::Timeout),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

pub(super) fn cancelled() -> Refusal {
    Refusal::new("cancelled", 503, "the ingestion was cancelled")
}

/// A page as normalized Markdown, within the deadline, until the cancel and up to a size
/// that normalization could still bring under the limit.
fn html(text: &str, o: &Options) -> Result<super::html::Page, Refusal> {
    use super::html::Stop;
    let check = || {
        if o.cancel.load(Ordering::Relaxed) {
            return Err(Stop::Cancelled);
        }
        if Instant::now() >= o.deadline {
            return Err(Stop::Timeout);
        }
        Ok(())
    };
    let max = o.max_text.saturating_mul(NORMALIZED_SHRINK);
    let page = super::html::to_markdown(text, max, &check).and_then(|page| {
        Ok(super::html::Page {
            markdown: normalize_by(&page.markdown, check)?,
            ..page
        })
    });
    page.map_err(|stop| match stop {
        Stop::Cancelled => cancelled(),
        Stop::Timeout => Refusal::new(
            "conversion-timeout",
            504,
            "the document's conversion did not end before the deadline",
        ),
        Stop::TooLarge => Refusal::new(
            "too-large",
            413,
            format!(
                "the document's text is larger than the {} bytes a source holds at most: split the document",
                o.max_text
            ),
        ),
    })
}

fn utf8(bytes: &[u8]) -> Result<&str, Refusal> {
    std::str::from_utf8(bytes).map_err(|e| {
        Refusal::new(
            "not-utf8",
            415,
            format!("the document is not UTF-8 text (byte {})", e.valid_up_to()),
        )
    })
}

#[cfg(not(feature = "pdf"))]
fn pdf(_bytes: &[u8], _o: &Options) -> Result<Converted, Refusal> {
    Err(Refusal::new(
        "unsupported-format",
        415,
        "this server was built without PDF conversion (the pdf feature)",
    ))
}

#[cfg(not(feature = "office"))]
fn office(_bytes: &[u8], _format: Format, _o: &Options) -> Result<Converted, Refusal> {
    Err(Refusal::new(
        "unsupported-format",
        415,
        "this server was built without Office conversion (the office feature)",
    ))
}

#[cfg(feature = "office")]
fn office(bytes: &[u8], format: Format, o: &Options) -> Result<Converted, Refusal> {
    super::office::convert(bytes, format, o)
}

#[cfg(feature = "pdf")]
fn pdf(bytes: &[u8], o: &Options) -> Result<Converted, Refusal> {
    super::pdf::convert(bytes, o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_restores_a_consumed_page_marker() {
        use sparkles_memory_import::redact::{Pattern, Policy};
        let text = "<!-- Page 1 -->\nCafé hidden-start\n<!-- Page 2 -->\nhidden-end A fact.\n<!-- Page 3 -->\nOutra.";
        let mut doc = Converted {
            text: text.to_string(),
            page_starts: page_starts(text),
            ..Default::default()
        };
        let policy = Policy::from_patterns(vec![
            Pattern::new("multiline", r"(?s)hidden-start.*?hidden-end").unwrap(),
        ]);
        let (redacted, edits) = policy.redact_with_edits(text);
        assert!(!redacted.text.contains("<!-- Page 2 -->"));
        doc.replace_text(redacted.text, &edits);
        assert!(!doc.text.contains("hidden-"));
        let pages = PageMap::new(&doc.text, &doc.page_starts);
        for (quote, page) in [("A fact.", 2), ("Outra.", 3)] {
            let offset = doc.text[..doc.text.find(quote).unwrap()].chars().count();
            assert_eq!(pages.page_of(offset), Some(page));
        }
        assert_eq!(
            pages.entries().map(|(_, p)| p).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn formats() {
        assert_eq!(
            Format::detect(Some("text/html; charset=utf-8"), None, b""),
            Ok(Format::Html)
        );
        assert_eq!(
            Format::detect(None, Some("a.MD"), b"# x"),
            Ok(Format::Markdown)
        );
        assert_eq!(
            Format::detect(None, Some("x.bin"), b"%PDF-1.7\n"),
            Ok(Format::Pdf)
        );
        assert_eq!(
            Format::detect(
                Some("application/octet-stream"),
                None,
                b"<!DOCTYPE html><p>x"
            ),
            Ok(Format::Html)
        );
        assert_eq!(Format::detect(None, None, b"plain"), Ok(Format::Text));
        assert_eq!(
            Format::detect(Some("text/turtle"), None, b"")
                .unwrap_err()
                .code,
            "unsupported-format"
        );
    }

    /// The conversion of a page meets the deadline, the cancel and the size of a source.
    #[test]
    fn html_keeps_to_the_limits_of_the_run() {
        let page = "<p>a</p>".repeat(20_000);
        let options = |deadline: Instant, max_text| Options {
            allow_partial: false,
            max_input: MAX_INPUT_BYTES,
            max_text,
            deadline,
            cancel: Arc::default(),
            pdf: Arc::default(),
            max_images: 0,
        };
        let later = Instant::now() + std::time::Duration::from_secs(3600);
        let code = |html: &str, o: &Options| {
            convert(html.as_bytes(), Format::Html, o).map_err(|r| (r.code, r.status))
        };
        assert!(code(&page, &options(later, MAX_TEXT_BYTES)).is_ok());
        assert_eq!(
            code(&page, &options(Instant::now(), MAX_TEXT_BYTES)),
            Err(("conversion-timeout", 504))
        );
        assert_eq!(code(&page, &options(later, 1000)), Err(("too-large", 413)));
        let o = options(later, MAX_TEXT_BYTES);
        o.cancel.store(true, Ordering::Relaxed);
        assert_eq!(code(&page, &o), Err(("cancelled", 503)));
        // three characters that normalize to one: only the normalized size counts
        let text = "\u{1fbe}\u{308}\u{301}".repeat(100);
        let page = format!("<p>{text}</p>");
        let c = convert(page.as_bytes(), Format::Html, &options(later, 201)).unwrap();
        assert_eq!(c.text.len(), 201);
        assert_eq!(code(&page, &options(later, 200)), Err(("too-large", 413)));
    }

    /// Normalizing in parts gives what normalizing at once does, wherever a part would
    /// end, and stops at each of its checks.
    #[test]
    fn normalizing_in_parts_checks_between_them() {
        use std::cell::Cell;
        for tail in [
            "e\u{301}\r\n\u{301}x",
            "\r\n\r\r\n",
            "\n\n\r\n",
            "\u{1100}\u{1161}\u{11a8}中",
            // the letters of a syllable, which are starters and compose
            "\u{1100}\u{1161}\u{11a8}",
            "\u{ac00}\u{11a8}",
            "\u{cc6}\u{cc2}\u{cd5}",
            "\u{9c7}\u{9be}",
            // a mark that decomposes to two, of which the first moves before the vowel
            "\u{f40}\u{f72}\u{f73}",
            "\u{e9}\u{323}",
        ] {
            for pad in NORMALIZED_PART - 12..=NORMALIZED_PART {
                let text = format!("{}{}", "a".repeat(pad), tail.repeat(8));
                let parts = normalize_by(&text, || Ok::<(), ()>(()));
                assert_eq!(parts, Ok(normalize(&text)), "{pad} {tail:?}");
            }
        }
        // no script needs an ASCII character or an ideograph for its checks
        let marks = "\u{301}\u{323}".repeat(NORMALIZED_PART);
        let unit_texts = [
            "e\u{301} ",
            "\u{44f}",
            "\u{628}",
            "\u{627}\u{654}",
            "\u{d55c}",
            "\u{1112}\u{1161}\u{11ab}",
            "\u{e9}",
            "\u{1f600}",
            "\n",
            "\r\n",
        ]
        .map(|unit| (unit, unit.repeat(4 * NORMALIZED_PART / unit.len()), 5));
        // a run of marks is one part, reordered as a whole, with checks in the search for
        // its end: one before it, two or more in it, and one at the end
        let mark_texts = [
            ("marks", marks.clone(), 4),
            ("marks between letters", format!("xe{marks}e\u{301}"), 5),
        ];
        for (unit, text, least) in unit_texts.into_iter().chain(mark_texts) {
            let run = |stop_at| {
                let calls = Cell::new(0);
                let done = normalize_by(&text, || {
                    calls.set(calls.get() + 1);
                    if calls.get() == stop_at {
                        Err(())
                    } else {
                        Ok(())
                    }
                });
                (done, calls.get())
            };
            let (done, all) = run(0);
            assert!(done == Ok(normalize(&text)), "{unit:?}");
            assert!(all >= least, "{unit:?}: {all} checks");
            for stop_at in 1..=all {
                assert_eq!(run(stop_at), (Err(()), stop_at), "{unit:?}");
            }
        }
    }

    #[test]
    fn page_markers() {
        let t = "<!-- Page 1 -->\n\nOne.\n\n<!-- Page 3 -->\n\nThree é.\n";
        let s = page_starts(t);
        assert_eq!(s, vec![0, 23]);
        let map = PageMap::new(t, &s);
        assert_eq!(map.page_of(18), Some(1));
        assert_eq!(map.page_of(40), Some(3));
        assert_eq!(PageMap::new("x", &[]).page_of(0), None);
    }

    /// The function that `PageMap` replaced, as the oracle of its answers.
    fn page_of_by_scanning(text: &str, starts: &[usize], offset: usize) -> Option<u32> {
        let i = starts.partition_point(|s| *s <= offset);
        let start = *starts.get(i.checked_sub(1)?)?;
        let marker: String = text.chars().skip(start).take(24).collect();
        marker_page(&marker)
    }

    #[test]
    fn page_map_answers_like_a_scan_for_every_offset() {
        let mut t = String::new();
        for n in [1, 2, 10, 123456] {
            t.push_str(&format!(
                "<!-- Page {n} -->\n\nCaf\u{e9} \u{4e2d}\u{6587} \u{1f600} text.\n\n"
            ));
        }
        // a start whose marker is cut short by the end of the text, and one past it
        t.push_str("<!-- Page 9 -->");
        let mut starts = page_starts(&t);
        starts.push(t.chars().count() + 5);
        let map = PageMap::new(&t, &starts);
        for offset in 0..t.chars().count() + 9 {
            assert_eq!(
                map.page_of(offset),
                page_of_by_scanning(&t, &starts, offset),
                "{offset}"
            );
        }
        // starts that are not at a marker read none
        let odd = [0, 3, 3, 40];
        let map = PageMap::new(&t, &odd);
        for offset in 0..60 {
            assert_eq!(map.page_of(offset), page_of_by_scanning(&t, &odd, offset));
        }
    }

    /// Reading the pages of a long rendition takes time in proportion to its length. With
    /// one scan from the start of the text for each page, this text of 40,000 pages took
    /// about ten minutes (15 s for a fortieth of its pages).
    #[test]
    fn page_map_scales_with_the_length_of_the_text() {
        let mut t = String::new();
        for n in 1..=40_000 {
            t.push_str(&format!(
                "<!-- Page {n} -->\n\n{}\n\n",
                "lorem ipsum ".repeat(4)
            ));
        }
        let starts = page_starts(&t);
        assert_eq!(starts.len(), 40_000);
        let began = std::time::Instant::now();
        let map = PageMap::new(&t, &starts);
        let mut sum = 0u64;
        for &s in &starts {
            sum += u64::from(map.page_of(s).unwrap());
        }
        assert_eq!(sum, 40_000 * 40_001 / 2);
        assert!(
            began.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );
    }
}
