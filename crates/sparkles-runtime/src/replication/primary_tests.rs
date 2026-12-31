use super::*;
use sparkles::replication::registry::{Placement, REGISTRY, Subject};
use std::collections::BTreeSet;

#[test]
fn followed_settings_match_the_registry() {
    let registered: BTreeSet<_> = REGISTRY
        .iter()
        .filter(|(_, placement)| *placement == Placement::Followed)
        .map(|(subject, _)| match subject {
            Subject::Dataset(name) => *name,
            Subject::DatasetDir(dir) => {
                assert!(is_allowed_followed_settings_path(&format!(
                    "{dir}/shapes.ttl"
                )));
                *dir
            }
            other => panic!("{other:?} cannot be a followed setting"),
        })
        .collect();
    let served: BTreeSet<_> = FOLLOWED_SETTINGS_FILES
        .iter()
        .copied()
        // the validation directory, and the typed fields of the payload
        .chain(["validation", "prefixes.json", "prefixes-removed.json"])
        .collect();
    assert_eq!(registered, served);
}

/// A replica gets the settings for Cypher and the graphs reserved for views with its
/// capture. A later change of them is no change of the followed settings.
#[test]
fn inherited_settings_travel_only_in_captures() {
    use sparkles::incr::graphs;
    for (subject, placement) in REGISTRY {
        if let (Subject::Dataset(name), Placement::Inherited) = (subject, placement) {
            assert!(!is_allowed_followed_settings_path(name), "{name}");
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let store = sparkles::store::Store::open(&root, Default::default()).unwrap();
    let change = |step: u32| {
        let cypher = json!({ "maxPathLength": step });
        let bytes = sparkles::formats::settings_to_vec("cypher.json", &cypher).unwrap();
        std::fs::write(root.join("cypher.json"), bytes).unwrap();
        graphs::update(&store, |g| g.reserve("types", &format!("urn:types{step}"))).unwrap();
    };
    change(3);
    let cap = store.streaming_replication_capture("inherited").unwrap();
    let manifest = capture_manifest(&cap, "inherited".into(), "ds".into(), 0, None).unwrap();
    let stage = tmp.path().join("stage");
    cap.write_to(&stage).unwrap();
    manifest.validate_staged(&stage).unwrap();
    for name in ["cypher.json", graphs::FILE] {
        assert!(manifest.files.iter().any(|f| f.path == name), "{name}");
        assert_eq!(
            std::fs::read(stage.join(name)).unwrap(),
            std::fs::read(root.join(name)).unwrap(),
            "{name}"
        );
    }

    let before = collect_followed_settings(&store, Some(&root));
    assert!(before.files.is_empty(), "{:?}", before.files);
    change(4);
    for name in ["cypher.json", graphs::FILE] {
        assert_ne!(
            std::fs::read(stage.join(name)).unwrap(),
            std::fs::read(root.join(name)).unwrap(),
            "{name}"
        );
    }
    let after = collect_followed_settings(&store, Some(&root));
    assert_eq!(after.tag, before.tag);
}
