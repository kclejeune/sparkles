#![allow(dead_code)]

//! Content-addressed OWL reference oracle reader and expander.
//!
//! Deduplicated fixture corpora (`dl603`, `el587`, `dl712`) store each distinct
//! `.hermit.ofn` / `.konclude.ofn` byte string once under `oracles/<sha256>.ofn`,
//! indexed by `oracles.sha256` (`<sha256>  <filename>`). Non-deduplicated fixture
//! directories continue to read `<case>.<engine>.ofn` directly.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const MANIFEST_NAME: &str = "oracles.sha256";
pub const BLOBS_DIR: &str = "oracles";

type ManifestCache = Mutex<HashMap<PathBuf, Option<BTreeMap<String, String>>>>;

fn cache() -> &'static ManifestCache {
    static CACHE: OnceLock<ManifestCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn parse_manifest(manifest_path: &Path) -> io::Result<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(manifest_path)?;
    let mut entries = BTreeMap::new();
    for (idx, line) in text.lines().enumerate() {
        let Some((digest, name)) = line.split_once("  ") else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}:{}: expected `<sha256>  <filename>`",
                    manifest_path.display(),
                    idx + 1
                ),
            ));
        };
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}:{}: invalid sha256 digest `{digest}`",
                    manifest_path.display(),
                    idx + 1
                ),
            ));
        }
        if entries.insert(name.to_owned(), digest.to_owned()).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}:{}: duplicate oracle entry `{name}`",
                    manifest_path.display(),
                    idx + 1
                ),
            ));
        }
    }
    Ok(entries)
}

fn manifest_for(corpus_dir: &Path) -> io::Result<Option<BTreeMap<String, String>>> {
    let key = std::fs::canonicalize(corpus_dir).unwrap_or_else(|_| corpus_dir.to_path_buf());
    if let Some(cached) = cache().lock().unwrap().get(&key) {
        return Ok(cached.clone());
    }
    let manifest_path = corpus_dir.join(MANIFEST_NAME);
    let parsed = match parse_manifest(&manifest_path) {
        Ok(entries) => Some(entries),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    cache().lock().unwrap().insert(key, parsed.clone());
    Ok(parsed)
}

fn oracle_file_name(case_path: &Path, engine: &str) -> io::Result<String> {
    let stem = case_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("missing file stem for {}", case_path.display()),
            )
        })?;
    Ok(format!("{stem}.{engine}.ofn"))
}

/// Reads raw bytes for `(corpus_dir, oracle_name)` from the corpus manifest store when
/// present, or directly from `corpus_dir/oracle_name` in non-deduplicated directories.
pub fn read_named_bytes(corpus_dir: &Path, oracle_name: &str) -> io::Result<Option<Vec<u8>>> {
    if let Some(manifest) = manifest_for(corpus_dir)? {
        let Some(digest) = manifest.get(oracle_name) else {
            return Ok(None);
        };
        let blob_path = corpus_dir.join(BLOBS_DIR).join(format!("{digest}.ofn"));
        return std::fs::read(blob_path).map(Some);
    }
    match std::fs::read(corpus_dir.join(oracle_name)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Reads raw oracle bytes for `case_path` (`<stem>.ofn`) and `engine` (`"hermit"` or `"konclude"`).
pub fn read_oracle_bytes(case_path: &Path, engine: &str) -> io::Result<Option<Vec<u8>>> {
    let corpus_dir = case_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("missing parent directory for {}", case_path.display()),
        )
    })?;
    let name = oracle_file_name(case_path, engine)?;
    read_named_bytes(corpus_dir, &name)
}

/// Reads UTF-8 oracle text for `case_path` (`<stem>.ofn`) and `engine` (`"hermit"` or `"konclude"`).
pub fn read_oracle_string(case_path: &Path, engine: &str) -> io::Result<Option<String>> {
    match read_oracle_bytes(case_path, engine)? {
        Some(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
        None => Ok(None),
    }
}

/// Reads UTF-8 oracle text given a virtual or physical oracle file path (`.../<stem>.<engine>.ofn`).
pub fn read_oracle_file(oracle_path: &Path) -> io::Result<Option<String>> {
    let corpus_dir = oracle_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("missing parent directory for {}", oracle_path.display()),
        )
    })?;
    let name = oracle_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("missing file name for {}", oracle_path.display()),
            )
        })?;
    match read_named_bytes(corpus_dir, name)? {
        Some(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
        None => Ok(None),
    }
}

/// Returns whether an oracle record exists for `case_path` and `engine`.
pub fn has_oracle(case_path: &Path, engine: &str) -> io::Result<bool> {
    let corpus_dir = case_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("missing parent directory for {}", case_path.display()),
        )
    })?;
    let name = oracle_file_name(case_path, engine)?;
    if let Some(manifest) = manifest_for(corpus_dir)? {
        return Ok(manifest.contains_key(&name));
    }
    Ok(corpus_dir.join(name).exists())
}

/// Returns the parsed `oracles.sha256` manifest entries for `corpus_dir`, if present.
pub fn manifest_entries(corpus_dir: &Path) -> io::Result<Option<BTreeMap<String, String>>> {
    manifest_for(corpus_dir)
}

/// Deterministically expands a deduplicated corpus's oracle files back to their original
/// `<case>.<engine>.ofn` filenames and exact bytes inside `dest_dir`, verifying every SHA-256.
pub fn expand_corpus(corpus_dir: &Path, dest_dir: &Path) -> io::Result<usize> {
    let manifest = parse_manifest(&corpus_dir.join(MANIFEST_NAME))?;
    std::fs::create_dir_all(dest_dir)?;
    let blobs_dir = corpus_dir.join(BLOBS_DIR);
    for (name, digest) in &manifest {
        let bytes = std::fs::read(blobs_dir.join(format!("{digest}.ofn")))?;
        let actual = sha256_hex(&bytes);
        if actual != *digest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: digest mismatch for `{name}`: expected {digest}, got {actual}",
                    corpus_dir.display()
                ),
            ));
        }
        std::fs::write(dest_dir.join(name), &bytes)?;
    }
    Ok(manifest.len())
}

/// Computes lowercase hexadecimal SHA-256 (FIPS 180-4) without external crate dependencies.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, &word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}
