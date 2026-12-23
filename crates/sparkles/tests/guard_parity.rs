#![cfg(all(feature = "shacl", feature = "shex"))]

use serde_json::{Value, json};
use sparkles_core::Error;
use sparkles_core::guard::config::{Baseline, CONFIG_FILE, STATUS_FILE, StatusFile, sha256_hex};
use sparkles_core::guard::{GuardMode, GuardStatus, ValidationSummary};
use sparkles_core::sparql::update::update;
use sparkles_core::store::Store;
use sparkles_shacl::guard as shacl;
use sparkles_shex::{NoImports, guard as shex};
use std::fs;

const BAD: &str = "INSERT DATA { <urn:a> <urn:p> 1, 2 }";

#[derive(Clone, Copy, Debug)]
enum Language {
    Shacl,
    Shex,
}

impl Language {
    fn configure(self, store: &Store, mode: GuardMode) -> Option<ValidationSummary> {
        match self {
            Self::Shacl => {
                let cfg = serde_json::from_value(json!({
                    "mode": mode, "baseline": "grandfather",
                    "shapes": {"inline": "@prefix sh: <http://www.w3.org/ns/shacl#> .
                        <urn:S> a sh:PropertyShape ; sh:targetNode <urn:a> ;
                        sh:path <urn:p> ; sh:maxCount 1 ."}
                }))
                .unwrap();
                match shacl::set_config(store, Some(cfg)).unwrap() {
                    shacl::SetOutcome::Installed(_, s) => Some(s),
                    shacl::SetOutcome::Removed => None,
                    shacl::SetOutcome::NotConforming(_) => panic!("empty store must conform"),
                }
            }
            Self::Shex => {
                let cfg = serde_json::from_value(json!({
                    "language": "shex", "mode": mode, "baseline": "grandfather",
                    "schema": {"inline": "<urn:S> { <urn:p> . ? }", "format": "shexc"},
                    "shapeMap": "<urn:a>@<urn:S>"
                }))
                .unwrap();
                match shex::set_config(store, Some(cfg), &NoImports).unwrap() {
                    shex::SetOutcome::Installed(_, s) => Some(s),
                    shex::SetOutcome::Removed => None,
                    shex::SetOutcome::NotConforming(_) => panic!("empty store must conform"),
                }
            }
        }
    }

    fn restore(self, store: &Store) -> Option<Baseline> {
        match self {
            Self::Shacl => shacl::install(store).unwrap().unwrap().status().baseline,
            Self::Shex => shex::install(store).unwrap().unwrap().status().baseline,
        }
    }

    fn check_violation(self, s: &ValidationSummary, mode: GuardMode, decision: GuardStatus) {
        let key = match self {
            Self::Shacl => "focusNode",
            Self::Shex => "node",
        };
        assert_eq!(
            (s.mode, s.status, s.blocking, s.introduced),
            (mode, decision, 1, Some(1))
        );
        assert_eq!(s.results[0][key]["value"], "urn:a");
    }
}

#[test]
fn the_same_cardinality_rule_tracks_only_committed_heads() {
    for language in [Language::Shacl, Language::Shex] {
        for mode in [GuardMode::Reject, GuardMode::Warn] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let open = || Store::open(root, Default::default()).unwrap();
            let store = open();
            let installed = language.configure(&store, mode).unwrap();
            assert_eq!((installed.mode, installed.blocking), (mode, 0));
            let head = store.head_commit().seq;
            let config = root.join(CONFIG_FILE);
            let bytes = fs::read(&config).unwrap();
            let hash = sha256_hex(&bytes);
            let write = || update(&store, BAD, &Default::default());
            let (committed, blocking, repair) = if mode == GuardMode::Reject {
                // A leaked speculative baseline would allow the second attempt.
                for _ in 0..2 {
                    let Err(Error::Rejected(r)) = write() else {
                        panic!("expected rejection")
                    };
                    language.check_violation(&r.summary, mode, GuardStatus::Rejected);
                }
                (head, 0, "INSERT DATA { <urn:a> <urn:p> 1 }")
            } else {
                let commit = write().unwrap().commit.unwrap();
                language.check_violation(
                    commit.validation.as_ref().unwrap(),
                    mode,
                    GuardStatus::Warned,
                );
                (head + 1, 1, "DELETE DATA { <urn:a> <urn:p> 2 }")
            };
            assert_eq!(store.head_commit().seq, committed);
            assert_eq!(
                StatusFile::read(root, committed, &hash).unwrap().blocking,
                blocking
            );
            drop(store);

            let store = open();
            let restored = language.restore(&store).unwrap();
            assert_eq!((restored.commit, restored.blocking), (committed, blocking));
            drop(store);

            // Whitespace preserves the parsed value but invalidates the old status.
            fs::write(&config, [bytes.as_slice(), b"\n"].concat()).unwrap();
            let store = open();
            assert!(language.restore(&store).is_none());
            let commit = update(&store, repair, &Default::default())
                .unwrap()
                .commit
                .unwrap();
            let s = commit.validation.as_ref().unwrap();
            assert_eq!((s.status, s.blocking), (GuardStatus::Passed, 0));
            let new_hash = sha256_hex(&fs::read(&config).unwrap());
            assert!(StatusFile::read(root, committed + 1, &new_hash).is_some());

            assert!(language.configure(&store, GuardMode::Off).is_none());
            assert!(!config.exists() && !root.join(STATUS_FILE).exists());
            let commit = update(&store, BAD, &Default::default())
                .unwrap()
                .commit
                .unwrap();
            assert!(commit.validation.is_none());
        }
    }
}

#[test]
fn both_readers_refuse_malformed_and_future_configurations() {
    for language in [Language::Shacl, Language::Shex] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let store = Store::open(root, Default::default()).unwrap();
        language.configure(&store, GuardMode::Reject).unwrap();
        drop(store);
        let config = root.join(CONFIG_FILE);
        let mut value: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        value["format"] = json!(999);
        for invalid in [b"{".to_vec(), serde_json::to_vec(&value).unwrap()] {
            fs::write(&config, invalid).unwrap();
            assert!(match language {
                Language::Shacl => shacl::read_config(root).is_err(),
                Language::Shex => shex::read_config(root).is_err(),
            });
        }
    }
}
