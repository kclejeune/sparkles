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

#[cfg(all(test, feature = "zstd"))]
thread_local! {
    static LIVE_ENCODERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LIVE_DECODERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PEAK_ENCODERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PEAK_DECODERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "zstd")]
#[derive(Default)]
struct CachedCodecs {
    #[cfg(test)]
    encoder: std::cell::RefCell<Option<BlockCodec>>,
    decoder: std::cell::RefCell<Option<BlockDecoder>>,
}

#[cfg(feature = "zstd")]
thread_local! {
    // Keep one pointer in the native addon's bounded TLS segment. Each side retains
    // its own borrow and initializes its C context only when first used.
    static CACHED_CODECS: Box<CachedCodecs> = Box::default();
}

/// A compressor that keeps its context from one block to the next and frees it on drop.
pub(super) struct BlockCodec {
    #[cfg(feature = "zstd")]
    z: zstd::bulk::Compressor<'static>,
}

impl BlockCodec {
    pub(super) fn new() -> Result<BlockCodec> {
        let codec = BlockCodec {
            #[cfg(feature = "zstd")]
            z: zstd::bulk::Compressor::new(1)?,
        };
        #[cfg(all(test, feature = "zstd"))]
        let _ = LIVE_ENCODERS.try_with(|live| {
            let now = live.get() + 1;
            live.set(now);
            let _ = PEAK_ENCODERS.try_with(|peak| {
                if now > peak.get() {
                    peak.set(now);
                }
            });
        });
        Ok(codec)
    }

    pub(super) fn compress(&mut self, raw: &[u8]) -> Result<Vec<u8>> {
        #[cfg(feature = "zstd")]
        return Ok(self.z.compress(raw)?);
        #[cfg(not(feature = "zstd"))]
        return Ok(lz4_flex::block::compress(raw));
    }
}

#[cfg(all(test, feature = "zstd"))]
impl Drop for BlockCodec {
    fn drop(&mut self) {
        let _ = LIVE_ENCODERS.try_with(|live| live.set(live.get().saturating_sub(1)));
    }
}

/// A decompressor that keeps its context from one block to the next and frees it on drop.
pub(super) struct BlockDecoder {
    #[cfg(feature = "zstd")]
    z: zstd::bulk::Decompressor<'static>,
}

impl BlockDecoder {
    pub(super) fn new() -> Result<BlockDecoder> {
        let decoder = BlockDecoder {
            #[cfg(feature = "zstd")]
            z: zstd::bulk::Decompressor::new()?,
        };
        #[cfg(all(test, feature = "zstd"))]
        let _ = LIVE_DECODERS.try_with(|live| {
            let now = live.get() + 1;
            live.set(now);
            let _ = PEAK_DECODERS.try_with(|peak| {
                if now > peak.get() {
                    peak.set(now);
                }
            });
        });
        Ok(decoder)
    }

    pub(super) fn decompress(
        &mut self,
        comp: &[u8],
        len: usize,
        out: &mut Vec<u8>,
        what: &str,
    ) -> Result<()> {
        let bad = |e: &dyn std::fmt::Display| Error::Corrupt(format!("{what} block: {e}"));
        out.clear();
        #[cfg(feature = "zstd")]
        {
            out.reserve(len);
            self.z
                .decompress_to_buffer(comp, out)
                .map_err(|e| bad(&e))?;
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
}

#[cfg(all(test, feature = "zstd"))]
impl Drop for BlockDecoder {
    fn drop(&mut self) {
        let _ = LIVE_DECODERS.try_with(|live| live.set(live.get().saturating_sub(1)));
    }
}

/// Compress `raw` with the cached codec of the calling thread.
///
/// Bounded spill and compaction paths use scoped [`BlockCodec`] instances directly so C
/// compression contexts are freed before budget charges are reduced or released.
#[cfg(test)]
pub(super) fn compress(raw: &[u8]) -> Result<Vec<u8>> {
    #[cfg(feature = "zstd")]
    match CACHED_CODECS.try_with(|cache| {
        let mut guard = cache.encoder.borrow_mut();
        match guard.as_mut() {
            Some(c) => c.compress(raw),
            None => guard.insert(BlockCodec::new()?).compress(raw),
        }
    }) {
        Ok(res) => res,
        Err(_) => BlockCodec::new()?.compress(raw),
    }
    #[cfg(not(feature = "zstd"))]
    BlockCodec::new()?.compress(raw)
}

/// Fast LZ4 block compression for ephemeral bulk-build scratch files
/// (`b*.voc`, `b*.q`, `b*.h`, `run-*`, `*-spill-*`), avoiding zstd's 3–5× higher
/// CPU cost and per-context memory overhead on short-lived temp files.
pub(super) fn compress_fast(raw: &[u8]) -> Vec<u8> {
    lz4_flex::block::compress(raw)
}

/// Strict upper bound on the byte length produced by [`compress_fast`].
pub(super) fn max_compressed_size_fast(raw_len: usize) -> usize {
    lz4_flex::block::get_maximum_output_size(raw_len)
}

/// Decompress a block compressed with [`compress_fast`] into `out`.
pub(super) fn decompress_fast(
    comp: &[u8],
    len: usize,
    out: &mut Vec<u8>,
    what: &str,
) -> Result<()> {
    let bad = |e: &dyn std::fmt::Display| Error::Corrupt(format!("{what} block: {e}"));
    out.clear();
    out.resize(len, 0);
    let n = lz4_flex::block::decompress_into(comp, out).map_err(|e| bad(&e))?;
    if n != len {
        return Err(bad(&format!("{n} bytes instead of {len}")));
    }
    Ok(())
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

/// Conservative upper bound on the heap working set allocated internally by one active
/// block encoder (excluding caller-owned input and output buffers).
///
/// - Without `zstd`, `lz4_flex::block::compress` allocates a heap hash search table of
///   8 KiB (`HashTable4KU16`) for inputs under 64 KiB or 16 KiB (`HashTable4K`) for larger
///   inputs.
/// - With `zstd`, each [`BlockCodec`] retains one level-1 `zstd::bulk::Compressor`
///   (`ZSTD_CCtx`) sized for single-shot blocks up to `RUN_BLOCK * 10` bytes and frees it
///   on drop.
pub(super) const fn encoder_working_set_bytes() -> usize {
    #[cfg(feature = "zstd")]
    {
        // Level-1 single-shot ZSTD_CCtx workspace for inputs up to 320 KiB (`windowLog=19`,
        // `hashLog=14`, `ZSTD_fast`, 128 KiB max block) stays under ~700 KiB; 1 MiB gives a
        // conservative upper bound across libzstd 1.5.x builds.
        1024 * 1024
    }
    #[cfg(not(feature = "zstd"))]
    {
        16 * 1024
    }
}

/// Conservative upper bound on the heap working set allocated internally by one active
/// block decoder (excluding caller-owned input and output buffers).
///
/// - Without `zstd`, `lz4_flex::block::decompress_into` decodes directly into the caller's
///   output buffer with zero heap allocation.
/// - With `zstd`, each [`BlockDecoder`] retains one `zstd::bulk::Decompressor` (`ZSTD_DCtx`)
///   and frees it on drop.
pub(super) const fn decoder_working_set_bytes() -> usize {
    #[cfg(feature = "zstd")]
    {
        // `sizeof(ZSTD_DCtx)` in libzstd 1.5.x is ~132–160 KiB; 192 KiB is a conservative
        // upper bound.
        192 * 1024
    }
    #[cfg(not(feature = "zstd"))]
    {
        0
    }
}

/// Decompress a block of `len` bytes into `out` using the cached decoder of the calling
/// thread. `what` names the file in an error.
///
/// Bounded merge and replay paths use a scoped [`BlockDecoder`] shared across their cursors
/// so C decompression contexts are freed before budget charges are released.
pub(super) fn decompress(comp: &[u8], len: usize, out: &mut Vec<u8>, what: &str) -> Result<()> {
    #[cfg(feature = "zstd")]
    {
        match CACHED_CODECS.try_with(|cache| {
            let mut guard = cache.decoder.borrow_mut();
            let d = match guard.as_mut() {
                Some(d) => d,
                None => guard.insert(BlockDecoder::new()?),
            };
            d.decompress(comp, len, out, what)
        }) {
            Ok(res) => res,
            Err(_) => {
                let mut d = BlockDecoder::new()?;
                d.decompress(comp, len, out, what)
            }
        }
    }
    #[cfg(not(feature = "zstd"))]
    {
        let mut d = BlockDecoder::new()?;
        d.decompress(comp, len, out, what)
    }
}

#[cfg(all(test, feature = "zstd"))]
pub(super) fn live_thread_encoders() -> usize {
    LIVE_ENCODERS.with(std::cell::Cell::get)
}

#[cfg(all(test, feature = "zstd"))]
pub(super) fn live_thread_decoders() -> usize {
    LIVE_DECODERS.with(std::cell::Cell::get)
}

#[cfg(all(test, feature = "zstd"))]
pub(super) fn reset_thread_peak_codecs() {
    PEAK_ENCODERS.with(|p| p.set(LIVE_ENCODERS.with(std::cell::Cell::get)));
    PEAK_DECODERS.with(|p| p.set(LIVE_DECODERS.with(std::cell::Cell::get)));
}

#[cfg(all(test, feature = "zstd"))]
pub(super) fn peak_thread_encoders() -> usize {
    PEAK_ENCODERS.with(std::cell::Cell::get)
}

#[cfg(all(test, feature = "zstd"))]
pub(super) fn peak_thread_decoders() -> usize {
    PEAK_DECODERS.with(std::cell::Cell::get)
}

#[cfg(all(test, feature = "zstd"))]
pub(super) fn thread_local_encoder_live() -> bool {
    CACHED_CODECS.with(|cache| cache.encoder.borrow().is_some())
}

#[cfg(all(test, feature = "zstd"))]
pub(super) fn thread_local_decoder_live() -> bool {
    CACHED_CODECS.with(|cache| cache.decoder.borrow().is_some())
}

#[cfg(all(test, feature = "zstd"))]
mod tests {
    use super::*;

    #[test]
    fn codec_working_set_bounds_cover_active_backend() {
        // Verify the conservative constants strictly cover a real level-1 CCtx after
        // compressing a full 320 KiB column (`RUN_BLOCK * 10`) and a real DCtx after
        // decompressing it.
        let raw: Vec<u8> = (0..(32 * 1024 * 10))
            .map(|i| ((i * 31 + 17) & 0xff) as u8)
            .collect();
        let mut cctx = zstd::zstd_safe::CCtx::create();
        cctx.set_parameter(zstd::zstd_safe::CParameter::CompressionLevel(1))
            .unwrap();
        let mut comp = Vec::with_capacity(max_compressed_size(raw.len()));
        cctx.compress2(&mut comp, &raw).unwrap();
        let actual_enc = cctx.sizeof();
        assert!(
            actual_enc <= encoder_working_set_bytes(),
            "zstd level-1 CCtx ({actual_enc} B) exceeded encoder_working_set_bytes() ({} B)",
            encoder_working_set_bytes()
        );

        let mut dctx = zstd::zstd_safe::DCtx::create();
        let mut out = Vec::with_capacity(raw.len());
        let n = dctx.decompress(&mut out, &comp).unwrap();
        assert_eq!(n, raw.len());
        let actual_dec = dctx.sizeof();
        assert!(
            actual_dec <= decoder_working_set_bytes(),
            "zstd DCtx ({actual_dec} B) exceeded decoder_working_set_bytes() ({} B)",
            decoder_working_set_bytes()
        );
    }

    #[test]
    fn scoped_zstd_codec_and_decoder_release_contexts_on_drop_without_populating_tls() {
        // Run on a fresh thread so no prior test in this binary has populated TLS.
        std::thread::spawn(|| {
            assert_eq!(live_thread_encoders(), 0);
            assert_eq!(live_thread_decoders(), 0);
            assert!(!thread_local_encoder_live());
            assert!(!thread_local_decoder_live());

            let raw: Vec<u8> = (0..64 * 1024)
                .map(|i| ((i * 19 + 7) & 0xff) as u8)
                .collect();
            let comp = {
                let mut enc = BlockCodec::new().unwrap();
                assert_eq!(live_thread_encoders(), 1);
                assert!(!thread_local_encoder_live());
                enc.compress(&raw).unwrap()
            };
            assert_eq!(
                live_thread_encoders(),
                0,
                "scoped BlockCodec must drop its ZSTD_CCtx immediately"
            );
            assert!(
                !thread_local_encoder_live(),
                "scoped BlockCodec must not populate the encoder cache"
            );

            let mut out = Vec::new();
            {
                let mut dec = BlockDecoder::new().unwrap();
                assert_eq!(live_thread_decoders(), 1);
                assert!(!thread_local_decoder_live());
                dec.decompress(&comp, raw.len(), &mut out, "test").unwrap();
            }
            assert_eq!(out, raw);
            assert_eq!(
                live_thread_decoders(),
                0,
                "scoped BlockDecoder must drop its ZSTD_DCtx immediately"
            );
            assert!(
                !thread_local_decoder_live(),
                "scoped BlockDecoder must not populate the decoder cache"
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn cached_zstd_contexts_reuse_independent_slots() {
        std::thread::spawn(|| {
            let raw = b"temporary builder block";
            let comp = compress(raw).unwrap();
            assert_eq!(live_thread_encoders(), 1);
            assert_eq!(live_thread_decoders(), 0);

            let mut out = Vec::new();
            CACHED_CODECS.with(|cache| {
                let _encoder = cache.encoder.borrow_mut();
                decompress(&comp, raw.len(), &mut out, "test").unwrap();
            });
            assert_eq!(out, raw);
            assert_eq!(live_thread_decoders(), 1);

            CACHED_CODECS.with(|cache| {
                let _decoder = cache.decoder.borrow_mut();
                assert_eq!(compress(raw).unwrap(), comp);
            });
            out.clear();
            decompress(&comp, raw.len(), &mut out, "test").unwrap();
            assert_eq!(out, raw);
            assert_eq!(peak_thread_encoders(), 1);
            assert_eq!(peak_thread_decoders(), 1);
        })
        .join()
        .unwrap();
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn cached_zstd_contexts_drop_before_tls_teardown_fallback() {
        const RAW: &[u8] = b"builder block during TLS teardown";
        struct CheckAfterCache(std::sync::mpsc::Sender<(bool, bool)>);

        impl Drop for CheckAfterCache {
            fn drop(&mut self) {
                let released = CACHED_CODECS.try_with(|_| ()).is_err()
                    && live_thread_encoders() == 0
                    && live_thread_decoders() == 0;
                let mut out = Vec::new();
                let decoded = compress(RAW)
                    .and_then(|comp| decompress(&comp, RAW.len(), &mut out, "test"))
                    .is_ok();
                let fell_back = decoded
                    && out == RAW
                    && live_thread_encoders() == 0
                    && live_thread_decoders() == 0;
                let _ = self.0.send((released, fell_back));
            }
        }

        thread_local! {
            static CHECK_AFTER_CACHE: std::cell::RefCell<Option<CheckAfterCache>> =
                const { std::cell::RefCell::new(None) };
        }

        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // GNU/Linux runs these TLS destructors in reverse registration order.
            CHECK_AFTER_CACHE.with(|check| *check.borrow_mut() = Some(CheckAfterCache(send)));
            let comp = compress(RAW).unwrap();
            decompress(&comp, RAW.len(), &mut Vec::new(), "test").unwrap();
        })
        .join()
        .unwrap();
        assert_eq!(recv.try_recv().unwrap(), (true, true));
    }
}
