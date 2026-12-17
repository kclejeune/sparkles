//! Streaming request inputs. A clone of a reader shares its one opportunity to read.
use crate::{Error, Result};
use bytes::Bytes;
use std::io::{self, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

type Reader = Pin<Box<dyn AsyncRead + Send>>;

#[derive(Clone)]
pub(crate) enum Source {
    Bytes(Bytes),
    File(PathBuf),
    Reader(Arc<Mutex<Option<Reader>>>),
    Staged(Arc<NamedTempFile>),
    Failed(Arc<io::Error>),
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(path) => path.fmt(f),
            Self::Bytes(b) => write!(f, "{} bytes", b.len()),
            Self::Reader(_) => f.write_str("reader"),
            Self::Staged(_) => f.write_str("staged input"),
            Self::Failed(e) => e.fmt(f),
        }
    }
}

fn input_error(source: io::Error) -> Error {
    Error::Io {
        path: "write input".into(),
        source,
    }
}

fn take(reader: &Mutex<Option<Reader>>) -> Result<Reader> {
    reader
        .lock()
        .expect("reader lock")
        .take()
        .ok_or_else(|| Error::config("write input already consumed"))
}

impl Source {
    pub(crate) fn reader(reader: impl AsyncRead + Send + 'static) -> Self {
        Self::Reader(Arc::new(Mutex::new(Some(Box::pin(reader)))))
    }

    // Return false for a single-use body, even if another part is replayable.
    pub(crate) async fn prepare(&mut self, budget: &mut Option<u64>) -> Result<bool> {
        let Self::Reader(reader) = self else {
            return Ok(true);
        };
        let Some(left) = budget else { return Ok(false) };
        let mut input = take(reader)?;
        let tmp = NamedTempFile::new().map_err(input_error)?;
        let mut output = tokio::fs::File::from_std(tmp.reopen().map_err(input_error)?);
        let mut buf = vec![0; 64 * 1024];
        loop {
            let limit = (*left).saturating_add(1).min(buf.len() as u64) as usize;
            let n = input.read(&mut buf[..limit]).await.map_err(input_error)?;
            if n == 0 {
                break;
            }
            *left = left
                .checked_sub(n as u64)
                .ok_or_else(|| Error::config("write input exceeds the replay staging limit"))?;
            output.write_all(&buf[..n]).await.map_err(input_error)?;
        }
        output.flush().await.map_err(input_error)?;
        *self = Self::Staged(Arc::new(tmp));
        Ok(true)
    }

    pub(crate) async fn into_body(self) -> Result<(reqwest::Body, Option<u64>)> {
        let file = match self {
            Self::Bytes(b) => {
                let len = b.len() as u64;
                return Ok((reqwest::Body::from(b), Some(len)));
            }
            Self::Reader(reader) => {
                return Ok((
                    reqwest::Body::wrap_stream(ReaderStream::new(take(&reader)?)),
                    None,
                ));
            }
            Self::Failed(error) => return Err(input_error(io::Error::other(error))),
            Self::Staged(tmp) => tokio::fs::File::from_std(tmp.reopen().map_err(input_error)?),
            Self::File(p) => {
                let io = |source| Error::Io {
                    path: p.display().to_string(),
                    source,
                };
                // Opening a FIFO for reading can block indefinitely.
                if !tokio::fs::metadata(&p).await.map_err(io)?.is_file() {
                    return Err(Error::config(format!(
                        "{}: expected a regular file",
                        p.display()
                    )));
                }
                tokio::fs::File::open(&p).await.map_err(io)?
            }
        };
        let meta = file.metadata().await.map_err(input_error)?;
        if !meta.is_file() {
            return Err(Error::config("expected a regular file"));
        }
        Ok((
            reqwest::Body::wrap_stream(ReaderStream::new(file)),
            Some(meta.len()),
        ))
    }
}

// Borrowed iterators must be encoded before the constructor returns. Keep
// even a single escaped literal bounded and preserve independent file offsets
// for clones. Async streams use the same buffer for just the current term.
#[derive(Default)]
struct Encoder {
    written: u64,
    bytes: Vec<u8>,
    file: Option<io::BufWriter<NamedTempFile>>,
}

impl Write for Encoder {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // A borrowed iterator can be infinite. Live streams reset this
        // limit at each statement and need no whole-document spool.
        if buf.len() as u64 > (8_u64 << 30) - self.written {
            return Err(io::Error::other(
                "encoded terms exceed 8 GiB, use a term stream",
            ));
        }
        if self.file.is_none() && buf.len() > 64 * 1024 - self.bytes.len() {
            let mut file = io::BufWriter::new(NamedTempFile::new()?);
            file.write_all(&self.bytes)?;
            self.bytes = Vec::new();
            self.file = Some(file);
        }
        let written = match &mut self.file {
            Some(file) => file.write(buf)?,
            None => Write::write(&mut self.bytes, buf)?,
        };
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }
}

impl Encoder {
    fn encode(terms: impl IntoIterator<Item = impl std::fmt::Display>) -> io::Result<Self> {
        let mut out = Self::default();
        for term in terms {
            writeln!(out, "{term} .")?;
        }
        out.flush()?;
        Ok(out)
    }
}

pub(crate) fn borrowed(terms: impl IntoIterator<Item = impl std::fmt::Display>) -> Source {
    match Encoder::encode(terms) {
        Ok(Encoder {
            file: Some(file), ..
        }) => Source::Staged(Arc::new(file.into_parts().0)),
        Ok(Encoder { bytes, .. }) => Source::Bytes(bytes.into()),
        Err(e) => Source::Failed(Arc::new(e)),
    }
}

// No producer task survives cancellation, and a failed producer cannot
// terminate the body as EOF.
pub(crate) fn terms<T: std::fmt::Display + Send + 'static>(
    stream: impl futures_util::Stream<Item = io::Result<T>> + Send + 'static,
) -> Source {
    use futures_util::{StreamExt, TryStreamExt, stream};
    let chunks = stream
        .map(|term| {
            let encoded = Encoder::encode([term?])?;
            Ok::<_, io::Error>(if let Some(file) = encoded.file {
                let f = file.get_ref().reopen()?;
                ReaderStream::new(tokio::fs::File::from_std(f)).left_stream()
            } else {
                stream::iter([Ok(Bytes::from(encoded.bytes))]).right_stream()
            })
        })
        .try_flatten();
    Source::reader(tokio_util::io::StreamReader::new(chunks))
}
