//! Verification tests for the content-addressed OWL reference oracle store across
//! `dl603`, `el587`, and `dl712` (and direct-file fallback on non-deduplicated corpora).

use super::oracle_store::{
    BLOBS_DIR, MANIFEST_NAME, expand_corpus, has_oracle, manifest_entries, read_oracle_bytes,
    read_oracle_file, read_oracle_string, sha256_hex,
};
use std::collections::BTreeSet;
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
        manifest_sha256: "153c241d7c57aedf249132a2c83104e3b23103947d1933a4fcf68c9734e55863",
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
        manifest_sha256: "05f8dd70b47a322621e64eff012da3402c53410a1a703019756bd2b3d224333a",
    },
    CorpusSpec {
        name: "dl712",
        cases: 208,
        hermit: 208,
        konclude: 208,
        unique_blobs: 214,
        missing_konclude: &[],
        manifest_sha256: "3ade765c59212de406578064cd9d0ab3aac9427284b5616e65574acb55967e99",
    },
];

#[test]
fn deduplicated_owl_oracles_match_original_digests_and_expand_deterministically() {
    for spec in DEDUPLICATED_CORPORA {
        let dir = fixtures_root().join(spec.name);
        let manifest_bytes = std::fs::read(dir.join(MANIFEST_NAME)).unwrap();
        assert_eq!(
            sha256_hex(&manifest_bytes),
            spec.manifest_sha256,
            "{}: manifest digest changed",
            spec.name
        );

        let manifest_text = std::str::from_utf8(&manifest_bytes).unwrap();
        let manifest_names: Vec<&str> = manifest_text
            .lines()
            .map(|line| line.split_once("  ").unwrap().1)
            .collect();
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
                read_oracle_file(&dir.join(&hermit_name))
                    .unwrap()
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
