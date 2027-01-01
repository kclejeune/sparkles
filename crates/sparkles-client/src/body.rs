//! Request bodies: RDF for the Graph Store Protocol, and the parts of an upload.

use crate::error::{Error, Result};
use crate::input::{self, Source};
use bytes::Bytes;
use oxrdf::{Quad, Triple};
use oxrdfio::RdfFormat;
use std::path::Path;
use tokio::io::AsyncRead;

/// An RDF document to send: its bytes or a file, its syntax, and a content coding when
/// the bytes are compressed.
#[derive(Clone, Debug)]
pub struct RdfBody {
    pub(crate) source: Source,
    pub(crate) media: &'static str,
    pub(crate) dataset: bool,
    pub(crate) encoding: Option<&'static str>,
}

/// The content coding of a compression extension.
fn coding_of(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "gz" | "gzip" => Some("gzip"),
        "zst" | "zstd" => Some("zstd"),
        "br" => Some("br"),
        _ => None,
    }
}

/// The syntax and content coding of a file name such as `data.ttl.gz`.
pub(crate) fn format_of_path(path: &Path) -> Option<(RdfFormat, Option<&'static str>)> {
    let name = path.file_name()?.to_str()?;
    let mut parts = name.rsplit('.');
    let last = parts.next()?;
    match coding_of(last) {
        Some(c) => Some((RdfFormat::from_extension(parts.next()?)?, Some(c))),
        None => Some((RdfFormat::from_extension(last)?, None)),
    }
}

impl RdfBody {
    /// A document in memory.
    pub fn bytes(data: impl Into<Bytes>, format: RdfFormat) -> RdfBody {
        RdfBody {
            source: Source::Bytes(data.into()),
            media: format.media_type(),
            dataset: format.supports_datasets(),
            encoding: None,
        }
    }

    /// A file, streamed. The syntax comes from the extension (`.ttl`, `.nt`, `.nq`,
    /// `.trig`, `.rdf`, `.jsonld`, …); a final `.gz`, `.zst` or `.br` sends the file as it
    /// is with the matching `Content-Encoding`, which Sparkles decodes.
    pub fn file(path: impl AsRef<Path>) -> Result<RdfBody> {
        let path = path.as_ref();
        let (format, encoding) = format_of_path(path).ok_or_else(|| {
            Error::config(format!(
                "{}: cannot tell the RDF syntax from the file name",
                path.display()
            ))
        })?;
        Ok(RdfBody {
            source: Source::File(path.to_path_buf()),
            media: format.media_type(),
            dataset: format.supports_datasets(),
            encoding,
        })
    }

    /// A file in a given syntax, uncompressed.
    pub fn file_with_format(path: impl AsRef<Path>, format: RdfFormat) -> RdfBody {
        RdfBody {
            source: Source::File(path.as_ref().to_path_buf()),
            media: format.media_type(),
            dataset: format.supports_datasets(),
            encoding: None,
        }
    }

    /// A file in an additional server-supported syntax such as TriX.
    pub fn file_with_media_type(
        path: impl AsRef<Path>,
        media: &'static str,
        dataset: bool,
    ) -> Self {
        Self {
            source: Source::File(path.as_ref().to_owned()),
            media,
            dataset,
            encoding: None,
        }
    }

    /// A one-shot byte stream. Clones share the same reader.
    pub fn reader(reader: impl AsyncRead + Send + 'static, format: RdfFormat) -> Self {
        Self::from_source(Source::reader(reader), format)
    }

    /// A one-shot stream in an additional server-supported syntax.
    pub fn reader_with_media_type(
        reader: impl AsyncRead + Send + 'static,
        media: &'static str,
        dataset: bool,
    ) -> Self {
        Self {
            source: Source::reader(reader),
            media,
            dataset,
            encoding: None,
        }
    }

    /// The HTTP content coding of an already compressed document.
    pub fn content_encoding(mut self, encoding: &'static str) -> Result<Self> {
        if !matches!(encoding, "gzip" | "zstd" | "br") {
            return Err(Error::config("expected gzip, zstd or br"));
        }
        self.encoding = Some(encoding);
        Ok(self)
    }

    fn from_source(source: Source, format: RdfFormat) -> Self {
        Self {
            source,
            media: format.media_type(),
            dataset: format.supports_datasets(),
            encoding: None,
        }
    }

    /// Borrowed triples encoded now, spilling past 64 KiB to a temporary file.
    /// Use a term stream for documents over 8 GiB.
    pub fn triples<'a>(triples: impl IntoIterator<Item = &'a Triple>) -> Self {
        Self::from_source(input::borrowed(triples), RdfFormat::NTriples)
    }

    /// Borrowed quads encoded now, spilling past 64 KiB to a temporary file.
    /// Use a term stream for documents over 8 GiB.
    pub fn quads<'a>(quads: impl IntoIterator<Item = &'a Quad>) -> Self {
        Self::from_source(input::borrowed(quads), RdfFormat::NQuads)
    }

    /// A one-shot stream of triples, encoded on demand as N-Triples.
    pub fn triple_stream(
        stream: impl futures_util::Stream<Item = std::io::Result<Triple>> + Send + 'static,
    ) -> Self {
        Self::from_source(input::terms(stream), RdfFormat::NTriples)
    }

    /// A one-shot stream of quads, encoded on demand as N-Quads.
    pub fn quad_stream(
        stream: impl futures_util::Stream<Item = std::io::Result<Quad>> + Send + 'static,
    ) -> Self {
        Self::from_source(input::terms(stream), RdfFormat::NQuads)
    }

    /// The media type the body is sent as.
    pub fn media_type(&self) -> &'static str {
        self.media
    }
}

/// The wire representation of one RDF Patch transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchFormat {
    Text,
    Binary,
}

/// One atomic patch. Each call produces one receipt.
#[derive(Clone, Debug)]
pub struct PatchBody {
    pub(crate) source: Source,
    pub(crate) format: PatchFormat,
}

impl PatchBody {
    pub fn file(path: impl AsRef<Path>, format: PatchFormat) -> Self {
        Self {
            source: Source::File(path.as_ref().to_owned()),
            format,
        }
    }
    pub fn bytes(data: impl Into<Bytes>, format: PatchFormat) -> Self {
        Self {
            source: Source::Bytes(data.into()),
            format,
        }
    }
    pub fn reader(reader: impl AsyncRead + Send + 'static, format: PatchFormat) -> Self {
        Self {
            source: Source::reader(reader),
            format,
        }
    }
}

/// One file of [`Dataset::upload`](crate::Dataset::upload): RDF, or a CSV or TSV table.
/// The server reads the syntax from the file name.
#[derive(Clone, Debug)]
pub struct UploadPart {
    media: Option<&'static str>,
    pub(crate) location: Option<reqwest::Url>,
    pub(crate) field: String,
    pub(crate) file_name: String,
    pub(crate) source: Source,
}

impl UploadPart {
    /// A local file, sent under its own name.
    pub fn file(path: impl AsRef<Path>) -> Result<UploadPart> {
        let path = path.as_ref();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::config(format!("{}: no file name", path.display())))?;
        Ok(UploadPart {
            media: None,
            location: None,
            field: "file".into(),
            file_name: name.to_string(),
            source: Source::File(path.to_path_buf()),
        })
    }

    /// Bytes under a file name, such as `people.csv` or `data.ttl`.
    pub fn bytes(file_name: impl Into<String>, data: impl Into<Bytes>) -> UploadPart {
        UploadPart {
            media: None,
            location: None,
            field: "file".into(),
            file_name: file_name.into(),
            source: Source::Bytes(data.into()),
        }
    }

    /// A CSVW metadata document that maps every table of the upload.
    pub fn csvw_mapping(json: impl Into<Bytes>) -> UploadPart {
        UploadPart {
            media: None,
            location: None,
            field: "mapping".into(),
            file_name: "mapping.json".into(),
            source: Source::Bytes(json.into()),
        }
    }

    /// A SPARQL CONSTRUCT template that maps every table of the upload.
    pub fn template(construct: impl Into<String>) -> UploadPart {
        UploadPart {
            media: None,
            location: None,
            field: "template".into(),
            file_name: "template.rq".into(),
            source: Source::Bytes(Bytes::from(construct.into())),
        }
    }

    /// An RDF document with a wire filename for decoding and a stable
    /// original basename for relative IRIs, including converted tables.
    pub fn document(file_name: impl Into<String>, original: &str, body: RdfBody) -> Result<Self> {
        let mut location = reqwest::Url::parse("file:///").expect("file URL");
        if original.is_empty() || matches!(original, "." | "..") || original.contains(['/', '\\']) {
            return Err(Error::config("expected an original basename"));
        }
        location
            .path_segments_mut()
            .expect("file URL")
            .push(original);
        Ok(Self {
            field: "file".into(),
            file_name: file_name.into(),
            source: body.source,
            media: Some(body.media),
            location: Some(location),
        })
    }

    pub(crate) async fn into_part(self) -> Result<reqwest::multipart::Part> {
        let (body, len) = self.source.into_body().await?;
        let mut part = match len {
            Some(n) => reqwest::multipart::Part::stream_with_length(body, n),
            None => reqwest::multipart::Part::stream(body),
        };
        if let Some(media) = self.media {
            part = part
                .mime_str(media)
                .map_err(|_| Error::config("invalid RDF media type"))?;
        }
        if let Some(location) = self.location {
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(
                reqwest::header::CONTENT_LOCATION,
                location
                    .as_str()
                    .parse()
                    .map_err(|_| Error::config("invalid document location"))?,
            );
            part = part.headers(headers);
        }
        Ok(part.file_name(self.file_name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_from_names() {
        assert_eq!(
            format_of_path(Path::new("a/data.ttl")),
            Some((RdfFormat::Turtle, None))
        );
        assert_eq!(
            format_of_path(Path::new("data.nq.gz")),
            Some((RdfFormat::NQuads, Some("gzip")))
        );
        assert_eq!(
            format_of_path(Path::new("x.nt.zst")),
            Some((RdfFormat::NTriples, Some("zstd")))
        );
        assert_eq!(format_of_path(Path::new("x.gz")), None);
        assert_eq!(format_of_path(Path::new("x.csv")), None);
    }

    #[test]
    fn terms_serialize_as_ntriples() {
        let t = Triple::new(
            oxrdf::NamedNode::new("http://e/s").unwrap(),
            oxrdf::NamedNode::new("http://e/p").unwrap(),
            oxrdf::Literal::new_language_tagged_literal("a \"b\"\n", "en").unwrap(),
        );
        let b = RdfBody::triples([&t]);
        let Source::Bytes(data) = b.source else {
            unreachable!()
        };
        assert_eq!(
            std::str::from_utf8(&data).unwrap(),
            "<http://e/s> <http://e/p> \"a \\\"b\\\"\\n\"@en .\n"
        );
    }
}
