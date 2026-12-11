//! The compression of the loader's temporary files.
//!
//! Builds with the `zstd` feature use zstd at level 1, and other builds use LZ4. The
//! files are written and read by the same build, so they do not record the codec.
//!
//! The partial vocabularies hold sorted and front-coded keys, which still repeat a lot
//! within a block, such as the paths of IRIs, language tags and datatypes. On DBpedia,
//! zstd makes their blocks about a quarter smaller than LZ4 does. The columns of the
//! batch quads, the sorted runs and the regrouping spills are delta-coded varints, and
//! zstd makes them smaller as well. zstd takes about twice as long as LZ4 to compress
//! and four times as long to decompress. The loader writes these files while it waits
//! for the device, and reads them back in threads that decode ahead of the merges.

use crate::error::{Error, Result};

/// A compressor that keeps its context from one block to the next.
pub(super) struct BlockCodec {
    #[cfg(feature = "zstd")]
    z: zstd::bulk::Compressor<'static>,
}

impl BlockCodec {
    pub(super) fn new() -> Result<BlockCodec> {
        Ok(BlockCodec {
            #[cfg(feature = "zstd")]
            z: zstd::bulk::Compressor::new(1)?,
        })
    }

    pub(super) fn compress(&mut self, raw: &[u8]) -> Result<Vec<u8>> {
        #[cfg(feature = "zstd")]
        return Ok(self.z.compress(raw)?);
        #[cfg(not(feature = "zstd"))]
        return Ok(lz4_flex::block::compress(raw));
    }
}

/// Compress `raw` with the codec of the calling thread.
pub(super) fn compress(raw: &[u8]) -> Result<Vec<u8>> {
    thread_local! {
        static CODEC: std::cell::RefCell<Option<BlockCodec>> =
            const { std::cell::RefCell::new(None) };
    }
    match CODEC.try_with(|cell| {
        let mut guard = cell.borrow_mut();
        match guard.as_mut() {
            Some(c) => c.compress(raw),
            None => guard.insert(BlockCodec::new()?).compress(raw),
        }
    }) {
        Ok(res) => res,
        Err(_) => BlockCodec::new()?.compress(raw),
    }
}

/// Strict upper bound on the byte length produced by [`compress`] for an input of at most
/// `raw_len` bytes.
pub(super) fn max_compressed_size(raw_len: usize) -> usize {
    #[cfg(feature = "zstd")]
    {
        zstd::zstd_safe::compress_bound(raw_len)
    }
    #[cfg(not(feature = "zstd"))]
    {
        lz4_flex::block::get_maximum_output_size(raw_len)
    }
}

/// Decompress a block of `len` bytes into `out`. Each thread keeps one zstd context.
/// `what` names the file in an error.
pub(super) fn decompress(comp: &[u8], len: usize, out: &mut Vec<u8>, what: &str) -> Result<()> {
    let bad = |e: &dyn std::fmt::Display| Error::Corrupt(format!("{what} block: {e}"));
    out.clear();
    #[cfg(feature = "zstd")]
    {
        thread_local! {
            static DECODER: std::cell::RefCell<Option<zstd::bulk::Decompressor<'static>>> =
                const { std::cell::RefCell::new(None) };
        }
        out.reserve(len);
        let mut run = |d: &mut zstd::bulk::Decompressor<'static>| -> Result<()> {
            d.decompress_to_buffer(comp, out).map_err(|e| bad(&e))?;
            Ok(())
        };
        match DECODER.try_with(|cell| {
            let mut guard = cell.borrow_mut();
            let d = match guard.as_mut() {
                Some(d) => d,
                None => guard.insert(zstd::bulk::Decompressor::new()?),
            };
            run(d)
        }) {
            Ok(res) => res?,
            Err(_) => {
                let mut d = zstd::bulk::Decompressor::new()?;
                run(&mut d)?;
            }
        }
    }
    #[cfg(not(feature = "zstd"))]
    {
        out.resize(len, 0);
        let n = lz4_flex::block::decompress_into(comp, out).map_err(|e| bad(&e))?;
        out.truncate(n);
    }
    if out.len() != len {
        return Err(bad(&format!("{} bytes instead of {len}", out.len())));
    }
    Ok(())
}
