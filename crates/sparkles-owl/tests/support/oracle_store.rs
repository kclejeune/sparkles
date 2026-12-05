#![allow(dead_code)]

//! Content-addressed OWL reference oracle reader and expander.
//!
//! Deduplicated fixture corpora (`dl603`, `el587`, `dl712`) store each distinct
//! `.hermit.ofn` / `.konclude.ofn` byte string once under `oracles/<sha256>.ofn`,
//! indexed by a versioned `oracles.sha256` manifest (`# sparkles-oracle-store v1`
//! followed by sorted `<sha256>  <filename>` rows). Packed corpora require their
//! manifest and refuse falling back to loose files; non-deduplicated fixture
//! directories continue to read `<case>.<engine>.ofn` directly.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const MANIFEST_NAME: &str = "oracles.sha256";
pub const MANIFEST_HEADER: &str = "# sparkles-oracle-store v1";
pub const BLOBS_DIR: &str = "oracles";
pub const PACKED_CORPORA: &[&str] = &["dl603", "el587", "dl712"];
pub const ORACLE_SUFFIXES: &[&str] = &[".hermit.ofn", ".konclude.ofn"];

type ManifestCache = Mutex<HashMap<PathBuf, Option<BTreeMap<String, String>>>>;

fn cache() -> &'static ManifestCache {
    static CACHE: OnceLock<ManifestCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn corpus_label(corpus_dir: &Path) -> String {
    corpus_dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| corpus_dir.display().to_string())
}

pub fn is_packed_corpus(corpus_dir: &Path) -> bool {
    corpus_dir
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| PACKED_CORPORA.contains(&name))
}

/// Validates that `name` is a safe oracle basename (`<stem>.hermit.ofn` or
/// `<stem>.konclude.ofn`) with no path separators, drive prefixes, control/line-break
/// characters, or traversal components.
pub fn validate_oracle_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("empty oracle filename".to_owned());
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') || name.contains(':') {
        return Err(format!(
            "invalid path characters in oracle filename `{name}`"
        ));
    }
    for ch in name.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            return Err(format!(
                "control or line-break character `{}` in oracle filename `{name}`",
                ch.escape_unicode()
            ));
        }
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return Err(format!(
            "absolute path not allowed in oracle filename `{name}`"
        ));
    }
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(part)), None) if part == OsStr::new(name) => {}
        _ => {
            return Err(format!(
                "oracle filename `{name}` must be a single normal path component"
            ));
        }
    }
    let Some(suffix) = ORACLE_SUFFIXES.iter().find(|s| name.ends_with(*s)) else {
        return Err(format!("unexpected oracle suffix in `{name}`"));
    };
    let stem = &name[..name.len() - suffix.len()];
    if stem.is_empty() || stem == "." || stem == ".." {
        return Err(format!("invalid case stem in oracle filename `{name}`"));
    }
    Ok(())
}

/// Parses and validates a versioned, strictly LF-delimited `oracles.sha256` manifest file.
pub fn parse_manifest(manifest_path: &Path) -> io::Result<BTreeMap<String, String>> {
    let raw = std::fs::read(manifest_path)?;
    if raw.contains(&b'\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}:1: CR byte found; manifest must use LF line endings",
                manifest_path.display()
            ),
        ));
    }
    let text = std::str::from_utf8(&raw).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: invalid UTF-8: {err}", manifest_path.display()),
        )
    })?;

    if text.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}:1: empty manifest; missing version header `{MANIFEST_HEADER}`",
                manifest_path.display()
            ),
        ));
    }
    let Some(body) = text.strip_suffix('\n') else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: manifest must end with a single LF newline",
                manifest_path.display()
            ),
        ));
    };

    // Split strictly on LF to match `oracles.py`'s line-boundary grammar.
    let mut lines = body.split('\n');
    let first = lines.next().unwrap_or_default();
    if first != MANIFEST_HEADER {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}:1: unsupported or missing oracle manifest version header `{first}` (expected `{MANIFEST_HEADER}`)",
                manifest_path.display()
            ),
        ));
    }

    let mut entries = BTreeMap::new();
    let mut prev_name: Option<String> = None;
    for (idx, line) in lines.enumerate() {
        let lineno = idx + 2;
        let Some((digest, name)) = line.split_once("  ") else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}:{lineno}: expected `<sha256>  <filename>`",
                    manifest_path.display()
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
                    "{}:{lineno}: invalid sha256 digest `{digest}`",
                    manifest_path.display()
                ),
            ));
        }
        if let Err(reason) = validate_oracle_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{lineno}: {reason}", manifest_path.display()),
            ));
        }
        if let Some(prev) = &prev_name {
            if name == prev.as_str() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{}:{lineno}: duplicate oracle entry `{name}`",
                        manifest_path.display()
                    ),
                ));
            }
            if name < prev.as_str() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{}:{lineno}: unsorted oracle entry `{name}` after `{prev}`",
                        manifest_path.display()
                    ),
                ));
            }
        }
        prev_name = Some(name.to_owned());
        if entries.insert(name.to_owned(), digest.to_owned()).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}:{lineno}: duplicate oracle entry `{name}`",
                    manifest_path.display()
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
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if is_packed_corpus(corpus_dir) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "packed corpus `{}` is missing required manifest {}",
                        corpus_label(corpus_dir),
                        manifest_path.display()
                    ),
                ));
            }
            None
        }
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
    let corpus = corpus_label(corpus_dir);
    if let Some(manifest) = manifest_for(corpus_dir)? {
        let Some(digest) = manifest.get(oracle_name) else {
            return Ok(None);
        };
        let blob_path = corpus_dir.join(BLOBS_DIR).join(format!("{digest}.ofn"));
        return std::fs::read(&blob_path).map(Some).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!(
                    "corpus `{corpus}`: failed to read blob `{digest}` for oracle `{oracle_name}` ({}): {err}",
                    blob_path.display()
                ),
            )
        });
    }
    let path = corpus_dir.join(oracle_name);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io::Error::new(
            err.kind(),
            format!(
                "corpus `{corpus}`: failed to read oracle `{oracle_name}` ({}): {err}",
                path.display()
            ),
        )),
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
        Some(bytes) => String::from_utf8(bytes).map(Some).map_err(|err| {
            let corpus = case_path.parent().map(corpus_label).unwrap_or_default();
            let name = oracle_file_name(case_path, engine).unwrap_or_default();
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("corpus `{corpus}`: oracle `{name}` is not valid UTF-8: {err}"),
            )
        }),
        None => Ok(None),
    }
}

/// Reads required UTF-8 oracle text for `case_path` and `engine`, returning an error that
/// names the corpus and virtual oracle filename if absent.
pub fn require_oracle_string(case_path: &Path, engine: &str) -> io::Result<String> {
    read_oracle_string(case_path, engine)?.ok_or_else(|| {
        let corpus = case_path.parent().map(corpus_label).unwrap_or_default();
        let name = oracle_file_name(case_path, engine).unwrap_or_default();
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("corpus `{corpus}`: missing required oracle `{name}`"),
        )
    })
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
        Some(bytes) => String::from_utf8(bytes).map(Some).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "corpus `{}`: oracle `{name}` is not valid UTF-8: {err}",
                    corpus_label(corpus_dir)
                ),
            )
        }),
        None => Ok(None),
    }
}

/// Reads required UTF-8 oracle text given a virtual or physical oracle file path, returning
/// an error naming the corpus and virtual oracle filename if absent.
pub fn require_oracle_file(oracle_path: &Path) -> io::Result<String> {
    read_oracle_file(oracle_path)?.ok_or_else(|| {
        let corpus = oracle_path.parent().map(corpus_label).unwrap_or_default();
        let name = oracle_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("corpus `{corpus}`: missing required oracle `{name}`"),
        )
    })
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
/// `<case>.<engine>.ofn` filenames and exact bytes inside `dest_dir`, validating the
/// manifest and every SHA-256 digest before creating or writing any files.
pub fn expand_corpus(corpus_dir: &Path, dest_dir: &Path) -> io::Result<usize> {
    let corpus = corpus_label(corpus_dir);
    let manifest = parse_manifest(&corpus_dir.join(MANIFEST_NAME))?;
    let blobs_dir = corpus_dir.join(BLOBS_DIR);
    let mut payloads = Vec::with_capacity(manifest.len());
    for (name, digest) in &manifest {
        let blob_path = blobs_dir.join(format!("{digest}.ofn"));
        let bytes = std::fs::read(&blob_path).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!(
                    "corpus `{corpus}`: failed to read blob `{digest}` for oracle `{name}` ({}): {err}",
                    blob_path.display()
                ),
            )
        })?;
        let actual = sha256_hex(&bytes);
        if actual != *digest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "corpus `{corpus}`: digest mismatch for oracle `{name}` (blob `{digest}`): got {actual}"
                ),
            ));
        }
        payloads.push((name.as_str(), bytes));
    }
    std::fs::create_dir_all(dest_dir)?;
    for (name, bytes) in &payloads {
        std::fs::write(dest_dir.join(name), bytes)?;
    }
    Ok(payloads.len())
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
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}
