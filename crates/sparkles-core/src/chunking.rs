//! The FastCDC chunker that backup repositories and the catalog's source store share.
//!
//! Each [`Profile`] has an identifier that fixes the sizes, the masks, the gear expansion
//! and the rolling update. Changing any of them moves cut points, which orphans the chunks
//! that existing stores hold, so a change needs a new identifier.

use crate::{Error, Result};
pub use aws_lc_rs::hkdf::{Algorithm, HKDF_SHA256, HKDF_SHA384};
use aws_lc_rs::hkdf::{KeyType, Salt};
use std::marker::PhantomData;
use zeroize::Zeroizing;

/// The version-fixed parameters of [`Backup`], as manifests name them.
pub const FASTCDC_2016_1: &str = "fastcdc-2016/1";
/// The shortest chunk except for the last one of a stream.
pub const MIN: usize = 1 << 20;
pub const AVG: usize = 4 << 20;
/// The longest chunk.
pub const MAX: usize = 16 << 20;
// The masks spread their 24 and 20 bits across 48 positions so older bytes
// contribute to a cut. The relaxed mask is a subset of the tight mask.
pub const MASK_SMALL: u64 = 0x0000_a5a5_a5a5_a5a5;
pub const MASK_LARGE: u64 = 0x0000_2525_a525_a525;

/// The parameters of a chunker, fixed at compile time for its inner loop.
pub trait Profile {
    /// The identifier that manifests record.
    const NAME: &'static str;
    const MIN: usize;
    const AVG: usize;
    const MAX: usize;
    /// Applies to chunks shorter than `AVG`.
    const MASK_SMALL: u64;
    const MASK_LARGE: u64;
}

/// Large chunks for the vocabulary files of backups.
pub enum Backup {}

impl Profile for Backup {
    const NAME: &'static str = FASTCDC_2016_1;
    const MIN: usize = MIN;
    const AVG: usize = AVG;
    const MAX: usize = MAX;
    const MASK_SMALL: u64 = MASK_SMALL;
    const MASK_LARGE: u64 = MASK_LARGE;
}

/// Small chunks for published RDF files, whose releases differ in scattered places. The
/// sizes are a 64th of [`Backup`]'s, and each mask lacks its six lowest bits.
pub enum Source {}

impl Profile for Source {
    const NAME: &'static str = "fastcdc-2016-64k/1";
    const MIN: usize = 16 << 10;
    const AVG: usize = 64 << 10;
    const MAX: usize = 256 << 10;
    const MASK_SMALL: u64 = 0x0000_a5a5_a5a5_a000;
    const MASK_LARGE: u64 = 0x0000_2525_a525_8000;
}

struct GearLength;

impl KeyType for GearLength {
    fn len(&self) -> usize {
        256 * 8
    }
}

/// Expand the 256 little-endian gear words of one store. A distinct salt and seed per
/// store keep its cut points from being predicted from another store's.
pub fn gear_table(
    algorithm: Algorithm,
    salt: &[u8],
    seed: &[u8],
    info: &[u8],
) -> Result<Zeroizing<[u64; 256]>> {
    let mut bytes = Zeroizing::new([0u8; 256 * 8]);
    Salt::new(algorithm, salt)
        .extract(seed)
        .expand(&[info], GearLength)
        .and_then(|okm| okm.fill(bytes.as_mut()))
        .map_err(|_| Error::invalid("cannot derive the chunking table"))?;
    let mut table = Zeroizing::new([0u64; 256]);
    let (words, _) = bytes.as_chunks::<8>();
    for (word, bytes) in table.iter_mut().zip(words) {
        *word = u64::from_le_bytes(*bytes);
    }
    Ok(table)
}

/// The rolling state of one stream. How the caller splits its reads has no effect on
/// the cuts.
pub struct Boundaries<P> {
    hash: u64,
    len: usize,
    profile: PhantomData<P>,
}

impl<P> Default for Boundaries<P> {
    fn default() -> Self {
        Self {
            hash: 0,
            len: 0,
            profile: PhantomData,
        }
    }
}

impl<P: Profile> Boundaries<P> {
    /// Consume through the next cut, or through the end of `bytes`.
    pub fn take(&mut self, bytes: &[u8], gear: &[u64; 256]) -> (usize, bool) {
        for (index, &byte) in bytes.iter().enumerate() {
            self.len += 1;
            if self.len < P::MIN {
                continue;
            }
            self.hash = (self.hash << 1).wrapping_add(gear[byte as usize]);
            let mask = if self.len < P::AVG {
                P::MASK_SMALL
            } else {
                P::MASK_LARGE
            };
            if self.len == P::MAX || (self.hash & mask) == 0 {
                *self = Self::default();
                return (index + 1, true);
            }
        }
        (bytes.len(), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// The expected values come from an independent implementation of HKDF and of the
    /// chunker. They must never change, since stores hold chunks with these cuts.
    #[test]
    fn the_source_profile_keeps_its_gear_table_and_cut_points() {
        let id = 1755u128.to_be_bytes();
        let info = b"sparkles/c30/fastcdc-2016-64k/1/gear";
        let gear = gear_table(HKDF_SHA256, &id, &id, info).unwrap();
        let mut state = 1755u64;
        let mut input = Vec::with_capacity(4 << 20);
        while input.len() < 4 << 20 {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            input.extend((z ^ (z >> 31)).to_le_bytes());
        }
        for split in [input.len(), 65_521] {
            let mut boundaries = Boundaries::<Source>::default();
            let (mut cuts, mut at) = (Vec::new(), 0u64);
            for mut piece in input.chunks(split) {
                while !piece.is_empty() {
                    let (taken, cut) = boundaries.take(piece, &gear);
                    at += taken as u64;
                    piece = &piece[taken..];
                    if cut {
                        cuts.push(at);
                    }
                }
            }
            if cuts.last() != Some(&at) {
                cuts.push(at);
            }
            assert_eq!(cuts.len(), 52);
            assert_eq!(cuts[..4], [39_846, 158_342, 228_374, 314_510]);
            let mut digest = Sha256::new();
            for cut in cuts {
                digest.update(cut.to_le_bytes());
            }
            let hex: String = digest
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(
                hex,
                "81bd36cae7f4c458e4ee937dea7024d07efd3fe340384d54a0e579020ea2f482"
            );
        }
    }
}
