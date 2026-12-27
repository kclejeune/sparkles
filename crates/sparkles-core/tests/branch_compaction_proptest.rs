//! Stateful checks of persistent branches, approved merges and snapshot isolation.
use sparkles_core::{
    branch::{BranchOptions, DeleteOptions, MAIN, MergeOutcome},
    sparql::update::update,
    store::Store,
};

#[test]
fn deleting_an_intermediate_merge_preserves_transitive_ancestry() {
    for (cold, retire) in [(false, false), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ds");
        let mut store = Store::open(&root, Default::default()).unwrap();
        for name in ["a", "b"] {
            store
                .create_branch(name, &BranchOptions::default())
                .unwrap();
        }
        update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> <urn:v> }",
            &Default::default(),
        )
        .unwrap();
        for (src, dst) in [(MAIN, "b"), ("b", "a")] {
            assert!(matches!(
                store.merge(src, dst, &Default::default()).unwrap(),
                MergeOutcome::Merged(_)
            ));
        }
        if retire {
            let from_b = BranchOptions {
                from: "b".into(),
                ..Default::default()
            };
            store.create_branch("child", &from_b).unwrap();
            store
                .delete_branch_with(
                    "b",
                    &DeleteOptions {
                        force: true,
                        reparent: true,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        if cold {
            drop(store);
            store = Store::open(&root, Default::default()).unwrap();
        }
        store
            .delete_branch(if retire { "child" } else { "b" }, true)
            .unwrap();
        let table = sparkles_core::store::read_branch_table(&root)
            .unwrap()
            .unwrap();
        assert_eq!(table["format"], 9);
        let check = |s: &Store| {
            assert!(matches!(
                s.merge(MAIN, "a", &Default::default()).unwrap(),
                MergeOutcome::UpToDate(_)
            ));
        };
        check(&store);
        drop(store);
        check(&Store::open(&root, Default::default()).unwrap());
    }
}
