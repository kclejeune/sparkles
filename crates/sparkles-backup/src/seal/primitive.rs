//! Repository primitives. Every encrypted object gets fresh salt and its own derived
//! AES key; the zero nonce is used exactly once under that derived key. The SHA-256
//! functions serve sealed secrets and scheme 1 repositories, and the SHA-384 functions
//! serve scheme 2 repositories and public-key recipients.

use crate::{BackupError, Code, Result};
use aws_lc_rs::{aead, digest, hkdf, hmac};
use zeroize::Zeroizing;

pub const KEY_BYTES: usize = 32;
pub const TAG_BYTES: usize = 16;
pub const SHA384_BYTES: usize = 48;

fn crypto_error() -> BackupError {
    BackupError::new(Code::Internal, "repository cryptography failed")
}

struct KeyLength;
impl hkdf::KeyType for KeyLength {
    fn len(&self) -> usize {
        KEY_BYTES
    }
}

/// Random public values such as salts and nonces. Use [`random_key`] for secrets,
/// because this returns an ordinary array that is copied without zeroization.
pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(bytes.as_mut()).map_err(|_| crypto_error())?;
    Ok(bytes)
}

/// A random secret key, filled in place inside its zeroizing buffer.
pub fn random_key() -> Result<Zeroizing<[u8; KEY_BYTES]>> {
    let mut bytes = Zeroizing::new([0; KEY_BYTES]);
    getrandom::fill(bytes.as_mut()).map_err(|_| crypto_error())?;
    Ok(bytes)
}

/// A 256-bit key from HKDF-SHA256.
pub fn derive(secret: &[u8], salt: &[u8], info: &[u8]) -> Result<Zeroizing<[u8; KEY_BYTES]>> {
    derive_with(hkdf::HKDF_SHA256, secret, salt, info)
}

/// A 256-bit key from HKDF-SHA384.
pub fn derive384(secret: &[u8], salt: &[u8], info: &[u8]) -> Result<Zeroizing<[u8; KEY_BYTES]>> {
    derive_with(hkdf::HKDF_SHA384, secret, salt, info)
}

fn derive_with(
    algorithm: hkdf::Algorithm,
    secret: &[u8],
    salt: &[u8],
    info: &[u8],
) -> Result<Zeroizing<[u8; KEY_BYTES]>> {
    let prk = hkdf::Salt::new(algorithm, salt).extract(secret);
    let context = [info];
    let okm = prk
        .expand(&context, KeyLength)
        .map_err(|_| crypto_error())?;
    let mut out = Zeroizing::new([0; KEY_BYTES]);
    okm.fill(out.as_mut()).map_err(|_| crypto_error())?;
    Ok(out)
}

pub fn mac(key: &[u8], bytes: &[u8]) -> [u8; KEY_BYTES] {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), bytes);
    let mut out = [0; KEY_BYTES];
    out.copy_from_slice(tag.as_ref());
    out
}

/// Constant-time HMAC-SHA256 tag check.
pub fn mac_verify(key: &[u8], bytes: &[u8], tag: &[u8]) -> bool {
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, key), bytes, tag).is_ok()
}

/// HMAC-SHA384.
pub fn mac384(key: &[u8], bytes: &[u8]) -> [u8; SHA384_BYTES] {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA384, key), bytes);
    let mut out = [0; SHA384_BYTES];
    out.copy_from_slice(tag.as_ref());
    out
}

/// Constant-time HMAC-SHA384 tag check.
pub fn mac384_verify(key: &[u8], bytes: &[u8], tag: &[u8]) -> bool {
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA384, key), bytes, tag).is_ok()
}

pub fn sha384(bytes: &[u8]) -> [u8; SHA384_BYTES] {
    let mut out = [0; SHA384_BYTES];
    out.copy_from_slice(digest::digest(&digest::SHA384, bytes).as_ref());
    out
}

#[cfg(test)]
thread_local! {
    static TAG_EXTENSION: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((0, false)) };
}

/// Observes only the initialized owned byte vector passed to the actual AWS-LC call.
#[cfg(test)]
struct TagAppend<'a>(&'a mut Vec<u8>);

#[cfg(test)]
impl AsMut<[u8]> for TagAppend<'_> {
    fn as_mut(&mut self) -> &mut [u8] {
        self.0.as_mut_slice()
    }
}

#[cfg(test)]
impl<'a> Extend<&'a u8> for TagAppend<'_> {
    fn extend<T: IntoIterator<Item = &'a u8>>(&mut self, iter: T) {
        let tag: Vec<u8> = iter.into_iter().copied().collect();
        TAG_EXTENSION.with(|slot| {
            let (calls, grew) = slot.get();
            slot.set((
                calls + 1,
                grew || (!self.0.is_empty() && tag.len() > self.0.capacity() - self.0.len()),
            ));
        });
        self.0.extend(tag);
    }
}

pub fn seal(key: &[u8], nonce: [u8; 12], aad: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    let key = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| crypto_error())?,
    );
    let capacity = plain
        .len()
        .checked_add(TAG_BYTES)
        .ok_or_else(crypto_error)?;
    let mut out = Zeroizing::new(Vec::with_capacity(capacity));
    out.extend_from_slice(plain);
    #[cfg(test)]
    let in_out = &mut TagAppend(&mut out);
    #[cfg(not(test))]
    let in_out = &mut *out;
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(aad),
        in_out,
    )
    .map_err(|_| crypto_error())?;
    Ok(std::mem::take(&mut *out))
}

pub fn open(key: &[u8], nonce: [u8; 12], aad: &[u8], ct: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let key = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| crypto_error())?,
    );
    let mut out = Zeroizing::new(ct.to_vec());
    let len = key
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad),
            &mut out,
        )
        .map_err(|_| BackupError::invalid_backup("encryption", "authentication failed"))?
        .len();
    out.truncate(len);
    Ok(out)
}

/// Integer PADME, including empty inputs and checked overflow.
pub fn padme(len: u64) -> Result<u64> {
    if len <= 1 {
        return Ok(len);
    }
    let exponent = 63 - len.leading_zeros();
    let significant = 32 - exponent.leading_zeros();
    let bits = exponent.saturating_sub(significant);
    let mask = (1u64 << bits) - 1;
    len.checked_add(mask)
        .map(|n| n & !mask)
        .ok_or_else(|| BackupError::invalid_backup("padding", "length overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_tag_does_not_grow_a_plaintext_buffer() {
        for len in [0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 1024, 65536] {
            let plain = Zeroizing::new(vec![0x61; len]);
            TAG_EXTENSION.with(|slot| slot.set((0, false)));
            let sealed = seal(&[7; 32], [0; 12], b"aad", &plain).unwrap();
            let (calls, grew) = TAG_EXTENSION.with(|slot| slot.get());
            assert_eq!(calls, 1, "the actual append-tag call must be observed");
            assert!(
                !grew,
                "tag extension grew a buffer containing {len} plaintext bytes"
            );
            assert_eq!(&*open(&[7; 32], [0; 12], b"aad", &sealed).unwrap(), &*plain);
        }
    }

    #[test]
    fn aes256gcm_nist_empty_plaintext_fixture_and_authenticated_aad() {
        // NIST SP800-38D AES256GCM zero key/nonce, empty input.
        let sealed = seal(&[0; 32], [0; 12], &[], &[]).unwrap();
        assert_eq!(
            crate::blob::hex(&sealed),
            "530f8afbc74536b9a963b4f1c4cb738b"
        );
        assert!(open(&[0; 32], [0; 12], &[], &sealed).unwrap().is_empty());
        assert!(open(&[0; 32], [0; 12], b"changed", &sealed).is_err());
    }

    #[test]
    fn hkdf_rfc5869_and_hmac_rfc4231_fixtures() {
        let secret = [0x0b; 22];
        let salt: Vec<_> = (0..13).collect();
        let info: Vec<_> = (0xf0..=0xf9).collect();
        let key = derive(&secret, &salt, &info).unwrap();
        assert_eq!(
            crate::blob::hex(key.as_ref()),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf"
        );
        assert_eq!(
            crate::blob::hex(&mac(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn sha384_hmac_rfc4231_and_hkdf_vectors() {
        assert_eq!(
            crate::blob::hex(&sha384(b"abc")),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded163\
             1a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
        let tag = mac384(&[0x0b; 20], b"Hi There");
        assert_eq!(
            crate::blob::hex(&tag),
            "afd03944d84895626b0825f4ab46907f15f9dadbe4101ec6\
             82aa034c7cebc59cfaea9ea9076ede7f4af152e8b2fa9cb6"
        );
        assert!(mac384_verify(&[0x0b; 20], b"Hi There", &tag));
        assert!(!mac384_verify(&[0x0b; 20], b"Hi there", &tag));
        // The inputs of RFC 5869 test case 1 under SHA-384, computed with OpenSSL.
        let salt: Vec<_> = (0..13).collect();
        let info: Vec<_> = (0xf0..=0xf9).collect();
        assert_eq!(
            crate::blob::hex(derive384(&[0x0b; 22], &salt, &info).unwrap().as_ref()),
            "9b5097a86038b805309076a44b3a9f38063e25b516dcbf369f394cfab43685f7"
        );
    }

    #[test]
    fn padme_rounding_is_monotone_and_bounded() {
        for len in 0..65536 {
            let padded = padme(len).unwrap();
            assert!(padded >= len);
            assert!(padded <= len.saturating_add(len / 8 + 1));
            assert!(padme(padded).unwrap() == padded);
        }
        assert_eq!(padme(0).unwrap(), 0);
        assert_eq!(padme(1).unwrap(), 1);
        assert!(padme(u64::MAX).is_err());
    }
}
