//! `partitioned` column codec v1. Each segment starts with a frame tag outside
//! the range of valid LZ4 size prefixes. Each group consumes 128 rows except
//! the tail, whose length the block directory supplies. Packed groups store
//! two independent lanes of 64 values in little-endian 128-bit words.
use super::{Error, Result};

pub(super) const VERSION: [u8; 4] = *b"BP01";
/// Opt-in experimental writer switch (`SPARKLES_FORMAT6_BP128=1`), read at process
/// startup. Enabling it permanently raises the written generation's on-disk
/// `minimumReader` to 18 (`format6::BP128_READER`). Reading is always selected by the
/// range and segment descriptors.
pub(super) static WRITE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    std::env::var_os("SPARKLES_FORMAT6_BP128").as_deref() == Some(std::ffi::OsStr::new("1"))
});

const FRAME: &[u8; 4] = b"BP1\xff";
const CONSTANT: u8 = 0;
const RUNS: u8 = 1;
const FOR: u8 = 2;
const DELTA: u8 = 3;
const RAW: u8 = 4;

pub(super) fn tagged(bytes: &[u8]) -> bool {
    bytes.starts_with(FRAME)
}

pub(super) fn encode(col: &[u64], shift: u8, out: &mut Vec<u8>) {
    out.extend_from_slice(FRAME);
    let mut values = [0; 128];
    for chunk in col.chunks(128) {
        let group = &mut values[..chunk.len()];
        for (dst, &value) in group.iter_mut().zip(chunk) {
            *dst = super::ranges::rotate(value, shift);
        }
        encode_group(group, out);
    }
}

fn encode_group(group: &[u64], out: &mut Vec<u8>) {
    let mut min = group[0];
    let mut max = min;
    let mut previous = min;
    let mut runs = 1;
    let mut delta = 0;
    for &v in &group[1..] {
        min = min.min(v);
        max = max.max(v);
        delta = delta.max(v.checked_sub(previous).unwrap_or(u64::MAX));
        runs += usize::from(v != previous);
        previous = v;
    }
    if runs == 1 {
        out.push(CONSTANT);
        out.extend_from_slice(&min.to_le_bytes());
        return;
    }
    let differences = delta < max - min;
    let width = (64 - delta.min(max - min).leading_zeros()) as usize;
    let raw_len = group.len() * 8;
    let packed_len = if group.len() == 128 {
        9 + 16 * width
    } else {
        usize::MAX
    };
    if 1 + 9 * runs < raw_len.min(packed_len) {
        out.extend_from_slice(&[RUNS, runs as u8]);
        for run in group.chunk_by(|a, b| a == b) {
            out.push(run.len() as u8);
            out.extend_from_slice(&run[0].to_le_bytes());
        }
    } else if raw_len <= packed_len {
        out.push(RAW);
        for v in group {
            out.extend_from_slice(&v.to_le_bytes());
        }
    } else {
        let base = if differences { group[0] } else { min };
        out.extend_from_slice(&[if differences { DELTA } else { FOR }, width as u8]);
        out.extend_from_slice(&base.to_le_bytes());
        let mut lanes = [0u64; 2];
        let mut used = 0;
        let mut prior = base;
        for pair in group.as_chunks::<2>().0 {
            let offsets = [
                pair[0] - prior,
                pair[1] - if differences { pair[0] } else { base },
            ];
            if differences {
                prior = pair[1];
            }
            for lane in 0..2 {
                lanes[lane] |= offsets[lane] << used;
            }
            used += width;
            if used >= 64 {
                used -= 64;
                for lane in 0..2 {
                    out.extend_from_slice(&lanes[lane].to_le_bytes());
                    lanes[lane] = if used == 0 {
                        0
                    } else {
                        offsets[lane] >> (width - used)
                    };
                }
            }
        }
        debug_assert_eq!(used, 0);
    }
}

fn bad(message: &str) -> Error {
    Error::Corrupt(format!("BP128 column: {message}"))
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (part, rest) = input
        .split_at_checked(n)
        .ok_or_else(|| bad("short frame"))?;
    *input = rest;
    Ok(part)
}

fn word(input: &mut &[u8]) -> Result<u64> {
    Ok(u64::from_le_bytes(take(input, 8)?.try_into().unwrap()))
}

pub(super) fn decode(bytes: &[u8], out: &mut [u64]) -> Result<()> {
    let mut input = bytes
        .strip_prefix(FRAME)
        .ok_or_else(|| bad("unsupported frame version"))?;
    for group in out.chunks_mut(128) {
        let mode = take(&mut input, 1)?[0];
        match mode {
            CONSTANT => group.fill(word(&mut input)?),
            RUNS => {
                let count = take(&mut input, 1)?[0];
                let mut rest = group;
                for _ in 0..count {
                    let n = take(&mut input, 1)?[0] as usize;
                    if n == 0 || n > rest.len() {
                        return Err(bad("invalid run length"));
                    }
                    let (run, next) = rest.split_at_mut(n);
                    run.fill(word(&mut input)?);
                    rest = next;
                }
                if !rest.is_empty() {
                    return Err(bad("runs do not cover the group"));
                }
            }
            RAW => {
                for dst in group {
                    *dst = word(&mut input)?;
                }
            }
            FOR | DELTA => {
                let width = take(&mut input, 1)?[0] as usize;
                if group.len() != 128 || !(1..64).contains(&width) {
                    return Err(bad("invalid packed width or group size"));
                }
                let mut base = word(&mut input)?;
                let packed = take(&mut input, 16 * width)?;
                unpack(packed, width, group);
                for v in group {
                    *v = v.checked_add(base).ok_or_else(|| bad("value overflow"))?;
                    if mode == DELTA {
                        base = *v;
                    }
                }
            }
            _ => return Err(bad("unknown group mode")),
        }
    }
    if !input.is_empty() {
        return Err(bad("trailing bytes"));
    }
    Ok(())
}

/// Unpack one group of 128 values of `W` bits from its two lanes. Every pair is written out
/// with its shifts as constants, which the compiler turns into vector instructions of both
/// lanes without branches or bounds checks. One loop over a variable width needs a branch
/// for each pair that crosses a word.
fn unpack_width<const W: usize>(packed: &[u8], out: &mut [u64; 128]) {
    let words: &[[u8; 16]; W] = packed
        .as_chunks()
        .0
        .try_into()
        .expect("a group holds one 16-byte word per bit of its width");
    let word = |at: usize| {
        let word = u128::from_le_bytes(words[at]);
        [word as u64, (word >> 64) as u64]
    };
    let mask = (1u64 << W) - 1;
    let pairs = out.as_chunks_mut::<2>().0;
    macro_rules! pairs {
        ($($pair:literal)*) => {$({
            const PAIR: usize = $pair;
            let (at, shift) = (PAIR * W / 64, PAIR * W % 64);
            let mut value = word(at).map(|lane| lane >> shift);
            if shift + W > 64 {
                // the shift is at least 1 here
                let high = word(at + 1).map(|lane| lane << ((64 - shift) % 64));
                value = [value[0] | high[0], value[1] | high[1]];
            }
            pairs[PAIR] = value.map(|lane| lane & mask);
        })*};
    }
    pairs!(
        0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63
    );
}

/// Unpack a group whose `width` is from 1 to 63.
fn unpack(packed: &[u8], width: usize, out: &mut [u64]) {
    let out = out.try_into().expect("a packed group holds 128 values");
    macro_rules! widths {
        ($($width:literal)*) => {
            match width {
                $($width => unpack_width::<$width>(packed, out),)*
                _ => unreachable!("the caller checked the width"),
            }
        };
    }
    widths!(
        1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unpack one value at a time.
    fn scalar(packed: &[u8], width: usize, out: &mut [u64]) {
        let mask = (1u64 << width) - 1;
        for (i, v) in out.iter_mut().enumerate() {
            let bit = (i / 2) * width;
            let start = (bit / 64) * 16 + (i % 2) * 8;
            let read = |p: usize| u64::from_le_bytes(packed[p..p + 8].try_into().unwrap());
            let shift = bit % 64;
            let mut value = read(start) >> shift;
            if shift + width > 64 {
                value |= read(start + 16) << (64 - shift);
            }
            *v = value & mask;
        }
    }

    #[test]
    fn every_width_matches_scalar_and_roundtrips() {
        for width in 1..64 {
            let mask = (1u64 << width) - 1;
            let mut values = [0; 128];
            for (i, v) in values.iter_mut().enumerate() {
                *v = (i as u64).wrapping_mul(0x9e3779b97f4a7c15) & mask;
            }
            values[1] = mask;
            let mut bytes = Vec::new();
            encode(&values, 0, &mut bytes);
            assert_eq!(&bytes[4..6], &[FOR, width as u8]);
            let mut out = [0; 128];
            scalar(&bytes[14..], width, &mut out);
            assert_eq!(out, values);
            decode(&bytes, &mut out).unwrap();
            assert_eq!(out, values);
            // the last pair ends at the last bit of the group, so no width reads past a
            // group that is cut short
            for end in 0..bytes.len() {
                assert!(decode(&bytes[..end], &mut out).is_err());
            }
        }
    }

    #[test]
    fn rejects_invalid_width_run_and_overflow() {
        let mut packed = Vec::new();
        encode(&(0..128).collect::<Vec<_>>(), 0, &mut packed);
        for width in [0, 64, 255] {
            packed[5] = width;
            assert!(decode(&packed, &mut [0; 128]).is_err());
        }
        packed[5] = 1;
        packed[6..14].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(decode(&packed, &mut [0; 128]).is_err());
        let mut runs = Vec::new();
        encode(&(0..128).map(|i| i / 64).collect::<Vec<_>>(), 0, &mut runs);
        assert_eq!(runs[4], RUNS);
        for n in [0, 1, 129] {
            runs[6] = n;
            assert!(decode(&runs, &mut [0; 128]).is_err());
        }
    }

    #[test]
    fn modes_tails_and_damage() {
        for (mode, values) in [
            (CONSTANT, vec![u64::MAX; 1]),
            (RUNS, (0..127).map(|i| i / 64).collect()),
            (DELTA, (0..128).collect()),
            (RAW, vec![0, u64::MAX, 1]),
        ] {
            let mut bytes = Vec::new();
            encode(&values, 0, &mut bytes);
            assert_eq!(bytes[4], mode);
            let mut out = vec![0; values.len()];
            decode(&bytes, &mut out).unwrap();
            assert_eq!(out, values);
            for end in 0..bytes.len() {
                assert!(decode(&bytes[..end], &mut out).is_err());
            }
            bytes.push(0);
            assert!(decode(&bytes, &mut out).is_err());
            bytes.pop();
            bytes[4] = 255;
            assert!(decode(&bytes, &mut out).is_err());
        }
    }
}
