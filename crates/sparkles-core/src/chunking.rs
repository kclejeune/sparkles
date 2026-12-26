//! The FastCDC chunker that backup repositories and the catalog's source store share.
//!
//! The identifier [`FASTCDC_2016_1`] fixes the sizes, the masks, the gear expansion and
//! the rolling update. Changing any of them moves cut points, which orphans the chunks
//! that existing stores hold, so a change needs a new identifier.

use crate::{Error, Result};
pub use aws_lc_rs::hkdf::{Algorithm, HKDF_SHA256, HKDF_SHA384};
use aws_lc_rs::hkdf::{KeyType, Salt};
use zeroize::Zeroizing;

/// The version-fixed parameters below, as manifests name them.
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
#[derive(Default)]
pub struct Boundaries {
    hash: u64,
    len: usize,
}

impl Boundaries {
    /// Consume through the next cut, or through the end of `bytes`.
    pub fn take(&mut self, bytes: &[u8], gear: &[u64; 256]) -> (usize, bool) {
        for (index, &byte) in bytes.iter().enumerate() {
            self.len += 1;
            if self.len < MIN {
                continue;
            }
            self.hash = (self.hash << 1).wrapping_add(gear[byte as usize]);
            let mask = if self.len < AVG {
                MASK_SMALL
            } else {
                MASK_LARGE
            };
            if self.len == MAX || (self.hash & mask) == 0 {
                *self = Self::default();
                return (index + 1, true);
            }
        }
        (bytes.len(), false)
    }
}
