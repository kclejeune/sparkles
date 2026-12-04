//! Verification tests for the versioned content-addressed OWL reference oracle store
//! across `dl603`, `el587`, and `dl712` (plus fallback and negative-path guarantees).

use super::oracle_store::{
    BLOBS_DIR, MANIFEST_HEADER, MANIFEST_NAME, expand_corpus, has_oracle, manifest_entries,
    parse_manifest, read_oracle_bytes, read_oracle_file, read_oracle_string, require_oracle_file,
    require_oracle_string, sha256_hex,
};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("sparkles-owl-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct CorpusSpec {
    name: &'static str,
    cases: usize,
    hermit: usize,
    konclude: usize,
    unique_blobs: usize,
    missing_konclude: &'static [&'static str],
    manifest_sha256: &'static str,
}

const DEDUPLICATED_CORPORA: &[CorpusSpec] = &[
    CorpusSpec {
        name: "dl603",
        cases: 640,
        hermit: 640,
        konclude: 630,
        unique_blobs: 334,
        missing_konclude: &[
            "data-017",
            "data-028",
            "data-048",
            "horn-sroiq-028",
            "horn-sroiq-033",
            "mixed-044",
            "shi-007",
            "shoi-036",
            "shq-013",
            "sroiq-049",
        ],
        manifest_sha256: "783d7e9be7bbd99a9719a6e68671897bebd0263909649461a11775217edab4f0",
    },
    CorpusSpec {
        name: "el587",
        cases: 400,
        hermit: 400,
        konclude: 390,
        unique_blobs: 212,
        missing_konclude: &[
            "case-059", "case-090", "case-141", "case-153", "case-168", "case-229", "case-237",
            "case-260", "case-292", "case-302",
        ],
        manifest_sha256: "2056ce2db5eccdc27cfb9cbd4f51128892746bb9ec478c8ce207c9bc1dc83336",
    },
    CorpusSpec {
        name: "dl712",
        cases: 208,
        hermit: 208,
        konclude: 208,
        unique_blobs: 214,
        missing_konclude: &[],
        manifest_sha256: "1573710d648af15611dd0c8429da57dc7098cd9c8cdac022f3d7e6fb2db883c3",
    },
];

#[test]
fn deduplicated_owl_oracles_match_original_digests_and_expand_deterministically() {
    for spec in DEDUPLICATED_CORPORA {
        let dir = fixtures_root().join(spec.name);
        let manifest_bytes = std::fs::read(dir.join(MANIFEST_NAME)).unwrap();
        assert!(
            !manifest_bytes.contains(&b'\r'),
            "{}: manifest must use LF line endings",
            spec.name
        );
        assert_eq!(
            sha256_hex(&manifest_bytes),
            spec.manifest_sha256,
            "{}: manifest digest changed",
            spec.name
        );

        let manifest_text = std::str::from_utf8(&manifest_bytes).unwrap();
        let mut lines = manifest_text.lines();
        assert_eq!(
            lines.next(),
            Some(MANIFEST_HEADER),
            "{}: missing version header",
            spec.name
        );
        let manifest_names: Vec<&str> =
            lines.map(|line| line.split_once("  ").unwrap().1).collect();
        let mut sorted_names = manifest_names.clone();
        sorted_names.sort_unstable();
        sorted_names.dedup();
        assert_eq!(
            manifest_names, sorted_names,
            "{}: manifest entries must be strictly sorted and unique",
            spec.name
        );

        let manifest = manifest_entries(&dir).unwrap().unwrap();
        assert_eq!(manifest.len(), spec.hermit + spec.konclude);

        let mut cases = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if !path.is_file() {
                continue;
            }
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(
                !name.ends_with(".hermit.ofn") && !name.ends_with(".konclude.ofn"),
                "{}: unexpected loose oracle file {name}",
                spec.name
            );
            if name.ends_with(".ofn") && name.matches('.').count() == 1 {
                cases.push(path);
            }
        }
        cases.sort();
        assert_eq!(cases.len(), spec.cases, "{}: case count", spec.name);

        let missing_konclude: BTreeSet<&str> = spec.missing_konclude.iter().copied().collect();
        let mut hermit_present = 0usize;
        let mut konclude_present = 0usize;
        let mut referenced_blobs = BTreeSet::new();

        for case in &cases {
            let stem = case.file_stem().unwrap().to_str().unwrap();

            assert!(
                has_oracle(case, "hermit").unwrap(),
                "{}/{stem}: missing hermit oracle",
                spec.name
            );
            let hermit_name = format!("{stem}.hermit.ofn");
            let expected_h = manifest.get(&hermit_name).unwrap();
            let hermit_bytes = read_oracle_bytes(case, "hermit").unwrap().unwrap();
            assert_eq!(sha256_hex(&hermit_bytes), *expected_h);
            assert_eq!(
                require_oracle_file(&dir.join(&hermit_name))
                    .unwrap()
                    .as_bytes(),
                hermit_bytes.as_slice()
            );
            referenced_blobs.insert(format!("{expected_h}.ofn"));
            hermit_present += 1;

            let konclude_name = format!("{stem}.konclude.ofn");
            let konclude_bytes = read_oracle_bytes(case, "konclude").unwrap();
            if missing_konclude.contains(stem) {
                assert!(
                    !has_oracle(case, "konclude").unwrap(),
                    "{}/{stem}: konclude oracle should be absent",
                    spec.name
                );
                assert!(konclude_bytes.is_none());
                assert!(
                    read_oracle_file(&dir.join(&konclude_name))
                        .unwrap()
                        .is_none()
                );
            } else {
                assert!(
                    has_oracle(case, "konclude").unwrap(),
                    "{}/{stem}: missing konclude oracle",
                    spec.name
                );
                let expected_k = manifest.get(&konclude_name).unwrap();
                let bytes = konclude_bytes.unwrap();
                assert_eq!(sha256_hex(&bytes), *expected_k);
                referenced_blobs.insert(format!("{expected_k}.ofn"));
                konclude_present += 1;
            }
        }

        assert_eq!(hermit_present, spec.hermit, "{}: hermit count", spec.name);
        assert_eq!(
            konclude_present, spec.konclude,
            "{}: konclude count",
            spec.name
        );
        assert_eq!(
            referenced_blobs.len(),
            spec.unique_blobs,
            "{}: unique blob count",
            spec.name
        );

        let actual_blobs: BTreeSet<String> = std::fs::read_dir(dir.join(BLOBS_DIR))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(
            actual_blobs, referenced_blobs,
            "{}: blob directory must have no missing or orphan blobs",
            spec.name
        );

        let expanded = TempDir::new(spec.name);
        let written = expand_corpus(&dir, expanded.path()).unwrap();
        assert_eq!(written, manifest.len());

        let expanded_files: BTreeSet<String> = std::fs::read_dir(expanded.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        let expected_files: BTreeSet<String> = manifest.keys().cloned().collect();
        assert_eq!(expanded_files, expected_files);

        for (name, expected_digest) in &manifest {
            let bytes = std::fs::read(expanded.path().join(name)).unwrap();
            assert_eq!(
                sha256_hex(&bytes),
                *expected_digest,
                "{}/{name}: expanded byte stream mismatch",
                spec.name
            );
        }
    }
}

#[test]
fn non_deduplicated_corpora_fall_back_to_direct_oracle_files() {
    let horn_ranges = fixtures_root().join("horn_ranges");
    assert!(manifest_entries(&horn_ranges).unwrap().is_none());

    let superrole = horn_ranges.join("superrole.ofn");
    assert!(has_oracle(&superrole, "hermit").unwrap());
    let hermit_text = read_oracle_string(&superrole, "hermit").unwrap().unwrap();
    assert!(!hermit_text.is_empty());

    let subrole_chain = horn_ranges.join("subrole-chain.ofn");
    assert!(has_oracle(&subrole_chain, "konclude").unwrap());
    let konclude_text = read_oracle_string(&subrole_chain, "konclude")
        .unwrap()
        .unwrap();
    assert!(!konclude_text.is_empty());

    let repair = fixtures_root().join("dl_repair_bounds/s2-g2-011.hermit.ofn");
    assert!(read_oracle_file(&repair).unwrap().is_some());
}

#[test]
fn manifest_parser_rejects_missing_or_unknown_version_and_crlf() {
    let tmp = TempDir::new("version-check");
    let digest = sha256_hex(b"");

    let cases = [
        ("empty", Vec::new(), "empty manifest"),
        (
            "unversioned",
            format!("{digest}  case-000.hermit.ofn\n").into_bytes(),
            "unsupported or missing oracle manifest version header",
        ),
        (
            "future-version",
            format!("# sparkles-oracle-store v2\n{digest}  case-000.hermit.ofn\n").into_bytes(),
            "unsupported or missing oracle manifest version header",
        ),
        (
            "crlf",
            format!("{MANIFEST_HEADER}\r\n{digest}  case-000.hermit.ofn\r\n").into_bytes(),
            "CR byte found",
        ),
        (
            "missing-trailing-lf",
            format!("{MANIFEST_HEADER}\n{digest}  case-000.hermit.ofn").into_bytes(),
            "must end with a single LF newline",
        ),
    ];

    for (label, content, expected_msg) in cases {
        let path = tmp.path().join(format!("{label}.sha256"));
        std::fs::write(&path, content).unwrap();
        let err = parse_manifest(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{label}");
        assert!(
            err.to_string().contains(expected_msg),
            "{label}: unexpected error `{err}`"
        );
    }
}

#[test]
fn manifest_parser_rejects_unsafe_basenames_and_suffixes_before_writing() {
    let tmp = TempDir::new("unsafe-names");
    let digest = sha256_hex(b"ok\n");
    let bad_names = [
        "../escape.hermit.ofn",
        "/abs.hermit.ofn",
        "nested/case.hermit.ofn",
        "nested\\case.hermit.ofn",
        "C:case.hermit.ofn",
        "case\t000.hermit.ofn",
        "case\u{000b}000.hermit.ofn",
        "case\u{000c}000.hermit.ofn",
        "case\u{0085}000.hermit.ofn",
        "case\u{2028}000.hermit.ofn",
        "case\u{2029}000.hermit.ofn",
        ".hermit.ofn",
        "case.ofn",
        "case.txt",
    ];

    for (idx, bad) in bad_names.iter().enumerate() {
        let corpus = tmp.path().join(format!("corpus-{idx}"));
        std::fs::create_dir_all(corpus.join(BLOBS_DIR)).unwrap();
        std::fs::write(
            corpus.join(BLOBS_DIR).join(format!("{digest}.ofn")),
            b"ok\n",
        )
        .unwrap();
        std::fs::write(
            corpus.join(MANIFEST_NAME),
            format!("{MANIFEST_HEADER}\n{digest}  {bad}\n"),
        )
        .unwrap();

        let dest = tmp.path().join(format!("dest-{idx}"));
        let err = expand_corpus(&corpus, &dest).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{bad}");
        assert!(
            err.to_string().contains(":2:"),
            "{bad}: expected line number `:2:` in `{err}`"
        );
        assert!(
            !dest.exists(),
            "{bad}: expander must not create destination before validating manifest"
        );
    }
}

#[test]
fn packed_corpus_requires_manifest_and_errors_include_corpus_oracle_and_digest() {
    let tmp = TempDir::new("packed-errors");

    // A packed corpus name without `oracles.sha256` must fail loudly instead of falling back.
    let missing_manifest_dir = tmp.path().join("dl603");
    std::fs::create_dir_all(&missing_manifest_dir).unwrap();
    let case_path = missing_manifest_dir.join("alc-000.ofn");
    std::fs::write(&case_path, "").unwrap();
    let err = read_oracle_string(&case_path, "hermit").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert!(
        err.to_string().contains("dl603") && err.to_string().contains(MANIFEST_NAME),
        "unexpected error: {err}"
    );

    // Missing required row names corpus and virtual oracle filename; missing blob also names digest.
    let broken_dir = tmp.path().join("el587");
    std::fs::create_dir_all(broken_dir.join(BLOBS_DIR)).unwrap();
    let missing_digest = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    std::fs::write(
        broken_dir.join(MANIFEST_NAME),
        format!("{MANIFEST_HEADER}\n{missing_digest}  case-000.hermit.ofn\n"),
    )
    .unwrap();

    let missing_row_err =
        require_oracle_string(&broken_dir.join("case-001.ofn"), "hermit").unwrap_err();
    assert_eq!(missing_row_err.kind(), io::ErrorKind::NotFound);
    assert!(
        missing_row_err.to_string().contains("el587")
            && missing_row_err.to_string().contains("case-001.hermit.ofn"),
        "unexpected missing-row error: {missing_row_err}"
    );

    let missing_blob_err =
        require_oracle_string(&broken_dir.join("case-000.ofn"), "hermit").unwrap_err();
    assert_eq!(missing_blob_err.kind(), io::ErrorKind::NotFound);
    let msg = missing_blob_err.to_string();
    assert!(
        msg.contains("el587")
            && msg.contains("case-000.hermit.ofn")
            && msg.contains(missing_digest),
        "unexpected missing-blob error: {msg}"
    );
}
