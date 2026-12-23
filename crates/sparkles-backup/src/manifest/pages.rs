//! A single conditional PUT still publishes the entire backup. SPKM v1
//! frames a sealed directory and ordered, independently sealed JSON pages.
//! The directory binds the page bytes, lengths and order. Domain prefixes
//! make neither component a standalone legacy manifest. Plain repositories
//! use the same framing with no encryption.
use super::*;
use crate::{Ctl, blob, security::Security};
use bytes::Bytes;
use object_store::PutPayload;
use std::io::{self, Read, Write};
use zeroize::Zeroizing;

pub(super) const MAGIC: &[u8; 4] = b"SPKM";
const VERSION: u8 = sparkles_core::formats::BACKUP_MANIFEST_PAGES.writes as u8;
const PAGE: usize = 4 << 20;
const MAX_PAGES: usize = 32;
pub(super) const MAX_STORED: u64 = 192 << 20;
const PREFIX: &[u8] = b"SPKM-page-1\0";
const DIRECTORY: &[u8] = b"SPKM-index-1\0";

fn invalid() -> BackupError {
    BackupError::invalid_backup("manifest", "invalid paged manifest")
}

struct Pages<'a> {
    ctl: &'a Ctl,
    chunks: Vec<Vec<u8>>,
}

impl Write for Pages<'_> {
    fn write(&mut self, mut input: &[u8]) -> io::Result<usize> {
        let n = input.len();
        while !input.is_empty() {
            if self.chunks.last().is_none_or(|c| c.len() == PAGE) {
                if self.chunks.len() >= MAX_PAGES || self.ctl.is_cancelled() {
                    return Err(io::Error::other("manifest page limit or cancellation"));
                }
                self.chunks.push(Vec::new());
            }
            let page = self.chunks.last_mut().unwrap();
            let take = input.len().min(PAGE - page.len());
            page.extend_from_slice(&input[..take]);
            input = &input[take..];
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn encode(
    m: &Manifest,
    security: &Security,
    ctl: &Ctl,
) -> Result<(PutPayload, Option<Bytes>)> {
    let mut pages = Pages {
        ctl,
        chunks: Vec::new(),
    };
    if serde_json::to_writer(&mut pages, m).is_err() {
        ctl.check()?;
        return Err(invalid());
    }
    if pages.chunks.len() * PAGE <= MAX_MANIFEST_BYTES as usize {
        let json = if pages.chunks.len() == 1 {
            pages.chunks.pop().unwrap()
        } else {
            pages.chunks.concat()
        };
        let body = Bytes::from(security.seal_manifest(&m.name, json)?);
        return Ok((body.clone().into(), Some(body)));
    }
    let mut frames = Vec::new();
    let mut hash = blob::Hasher::new();
    for page in pages.chunks {
        ctl.check()?;
        let data = security.seal_manifest(&m.name, [PREFIX, &page].concat())?;
        let len = (data.len() as u32).to_le_bytes();
        hash.update(&len);
        hash.update(&data);
        frames.push(Bytes::copy_from_slice(&len));
        frames.push(Bytes::from(data));
    }
    let index = security.seal_manifest(&m.name, [DIRECTORY, hash.finish().as_bytes()].concat())?;
    let mut header = MAGIC.to_vec();
    header.push(VERSION);
    header.extend_from_slice(&(index.len() as u32).to_le_bytes());
    header.extend_from_slice(&index);
    Ok((
        PutPayload::from_iter(std::iter::once(Bytes::from(header)).chain(frames)),
        None,
    ))
}

fn frame<'a>(data: &mut &'a [u8], limit: usize) -> Result<&'a [u8]> {
    let (header, rest) = data.split_at_checked(4).ok_or_else(invalid)?;
    let len = u32::from_le_bytes(header.try_into().unwrap()) as usize;
    if len == 0 || len > limit {
        return Err(invalid());
    }
    let (body, rest) = rest.split_at_checked(len).ok_or_else(invalid)?;
    *data = rest;
    Ok(body)
}

// Deserialize directly across page boundaries. The stored bytes are also
// needed for version-pinned recovery, but only one plaintext page stays live.
struct Reader<'a> {
    name: &'a str,
    security: &'a Security,
    epoch: Option<u32>,
    rest: &'a [u8],
    page: Zeroizing<Vec<u8>>,
    at: usize,
    pages: usize,
}

impl Reader<'_> {
    fn advance(&mut self) -> Result<()> {
        if self.pages >= MAX_PAGES {
            return Err(invalid());
        }
        let bytes = frame(&mut self.rest, 6 << 20)?;
        let (plain, epoch) = self.security.open_part(self.name, bytes)?;
        let data = plain.strip_prefix(PREFIX).ok_or_else(invalid)?;
        if epoch != self.epoch
            || data.is_empty()
            || data.len() > PAGE
            || (!self.rest.is_empty() && data.len() != PAGE)
        {
            return Err(invalid());
        }
        self.pages += 1;
        self.page = plain;
        self.at = PREFIX.len();
        Ok(())
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.page.len() && !self.rest.is_empty() {
            self.advance()
                .map_err(|_| io::Error::other("invalid manifest page"))?;
        }
        let n = (&self.page[self.at..]).read(buf)?;
        self.at += n;
        Ok(n)
    }
}

pub(super) fn check_version_byte(version: u8) -> Result<()> {
    if version != VERSION {
        return Err(BackupError::new(
            Code::IncompatibleFormat,
            format!("unsupported paged manifest version {version}"),
        ));
    }
    Ok(())
}

pub(super) fn decode(stored: &[u8], key: Option<&str>, security: &Security) -> Result<Manifest> {
    if stored.len() as u64 > MAX_STORED {
        return Err(invalid());
    }
    let name = key.unwrap_or_default();
    let (version, mut rest) = stored
        .strip_prefix(MAGIC)
        .and_then(|b| b.split_first())
        .ok_or_else(invalid)?;
    check_version_byte(*version)?;
    let (index, epoch) = security.open_part(name, frame(&mut rest, 4096)?)?;
    if index.strip_prefix(DIRECTORY) != Some(blob::blob_id(rest).as_bytes()) {
        return Err(invalid());
    }
    let reader = Reader {
        name,
        security,
        epoch,
        rest,
        page: Zeroizing::new(Vec::new()),
        at: 0,
        pages: 0,
    };
    let mut input = io::BufReader::new(reader);
    let m = serde_json::from_reader(&mut input).map_err(|_| invalid())?;
    if input.get_ref().pages * PAGE <= MAX_MANIFEST_BYTES as usize {
        return Err(invalid());
    }
    let m = check_version(m)?;
    if key.is_none() {
        return Ok(m);
    }
    security.check_manifest(name, m, epoch)
}
