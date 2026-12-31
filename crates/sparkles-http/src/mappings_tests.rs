use super::*;
use sparkles::commit::CommitKind;
use sparkles::io::Source;
use sparkles::store::{Store, StoreOptions};
use sparkles_runtime::auth::{Access, Grants, Kind, Restricted, Scheme};
use sparkles_runtime::state::DbType;

#[test]
fn a_task_starter_has_an_identity_and_its_access() {
    let caller = |kind, name: &str, level, graph: &str| {
        let grant = Restricted {
            dataset: "ds".into(),
            level,
            endpoints: None,
            graphs: Some(vec![graph.into()]),
            branches: None,
            lifts: Vec::new(),
            server_models: false,
            views: Vec::new(),
        };
        let access = Access::of(Grants {
            restricted: vec![grant],
            ..Default::default()
        });
        Principal::new(kind, name, Scheme::Basic, access)
    };
    let starter = |p: &Principal| task_starter(p, "ds", "main");
    let ann = caller(Kind::User, "ann", Level::Write, "urn:g");
    assert!(starter(&ann).is_some());
    assert_eq!(starter(&ann), starter(&ann.clone()));
    for other in [
        caller(Kind::User, "ben", Level::Write, "urn:g"),
        caller(Kind::Token, "ann", Level::Write, "urn:g"),
        caller(Kind::User, "ann", Level::Write, "urn:h"),
    ] {
        assert!(starter(&other).is_some());
        assert_ne!(starter(&ann), starter(&other), "{other:?}");
    }
    for none in [
        Principal::local(),
        caller(Kind::Anonymous, "", Level::Write, "urn:g"),
        caller(Kind::User, "ann", Level::Read, "urn:g"),
    ] {
        assert_eq!(starter(&none), None, "{none:?}");
    }
}

/// A state with the dataset `ds` and its branch `dev`, and one quad to load there.
fn branch_state(dir: &std::path::Path) -> (AppState, Arc<Dataset>, Source) {
    let state = AppState::new(
        dir,
        StoreOptions::default(),
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    let ds = state.attach("ds", DbType::Persistent, None).unwrap();
    ds.store.create_branch("dev", &Default::default()).unwrap();
    let quad = b"<urn:s> <urn:p> <urn:o> .\n".to_vec();
    let source = Source::from_bytes(quad, oxrdfio::RdfFormat::NTriples, None);
    (state, ds, source)
}

#[test]
fn a_rename_before_publication_refuses_the_commit() {
    for back in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (state, ds, source) = branch_state(dir.path());
        let dev = state.branch_dataset(&ds, "dev").unwrap();
        let accepted = Accepted {
            st: Arc::new(state),
            ds: dev.clone(),
            principal: None,
            branch: dev.store.branch_identity().unwrap(),
        };
        accepted.check().unwrap();
        let mut opts = WriteOptions::default();
        let _held = accepted.fence(&mut opts);
        // the run passed its first check before the rename
        ds.store.rename_branch("dev", "away").unwrap();
        if back {
            ds.store.rename_branch("away", "dev").unwrap();
        }
        let e = dev
            .store
            .load_with(&[source], CommitKind::Load, &opts)
            .unwrap_err();
        assert!(matches!(e, Error::PreconditionFailed(_)), "{back}: {e}");
        assert_eq!(dev.store.snapshot().len(), 0, "{back}");
        assert!(accepted.check().is_err(), "{back}");
    }
}

#[cfg(feature = "auth")]
#[test]
fn a_commit_holds_the_callers_authority_and_refuses_a_changed_one() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, ds, source) = branch_state(dir.path());
    let config = dir.path().join("auth.toml");
    std::fs::write(&config, "version = 1").unwrap();
    let (auth, _) = sparkles_runtime::auth::Auth::open(&config, dir.path()).unwrap();
    let auth = Arc::new(auth);
    state.auth = Some(auth.clone());
    let ann = Principal::new(
        Kind::User,
        "ann",
        Scheme::Basic,
        Access::of(Grants::default()),
    )
    .with_guard(state.graphrag_guard.clone(), auth.epoch());
    let accepted = Accepted {
        st: Arc::new(state),
        ds: ds.clone(),
        principal: Some(ann),
        branch: ds.store.branch_identity().unwrap(),
    };
    let kept = || AUTHORITY.with(|a| a.borrow().is_some());
    let mut opts = WriteOptions::default();
    let held = accepted.fence(&mut opts);
    ds.store
        .load_with(std::slice::from_ref(&source), CommitKind::Load, &opts)
        .unwrap();
    assert!(kept());
    drop(held);
    assert!(!kept());
    // this returns only because the commit's guard is released
    drop(auth.authority_registry().begin_update());
    let mut opts = WriteOptions::default();
    let _held = accepted.fence(&mut opts);
    let other = b"<urn:s2> <urn:p> <urn:o> .\n".to_vec();
    let other = Source::from_bytes(other, oxrdfio::RdfFormat::NTriples, None);
    let e = ds
        .store
        .load_with(&[other], CommitKind::Load, &opts)
        .unwrap_err();
    assert!(
        matches!(&e, Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged),
        "{e}"
    );
    assert!(!kept());
    assert_eq!(ds.store.snapshot().len(), 1);
}

#[test]
fn failed_lookup_load_rolls_back_terms_blank_ids_and_graph() {
    let dir = tempfile::tempdir().unwrap();
    let state = std::sync::Arc::new(
        AppState::new(
            dir.path(),
            StoreOptions::default(),
            std::time::Duration::from_secs(30),
        )
        .unwrap(),
    );
    let ds = state.attach("ds", DbType::Persistent, None).unwrap();
    let source =
        |nt: &str| Source::from_bytes(nt.as_bytes().to_vec(), oxrdfio::RdfFormat::NTriples, None);
    ds.store
        .load(&[source("<urn:before> <urn:p> <urn:o> .\n")])
        .unwrap();
    let before = ds.store.head_commit();
    let predicate =
        oxrdf::Term::NamedNode(oxrdf::NamedNode::new("urn:lookup-only-predicate").unwrap());
    let next_id = || {
        let mut txn = ds
            .store
            .try_write_with(CommitKind::Load, Default::default())
            .unwrap();
        assert!(
            txn.lookup_key(&sparkles::id::term_key(&predicate))
                .is_none()
        );
        let id = txn.new_bnode();
        txn.discard_terms().unwrap();
        id
    };
    let next = next_id();
    for replace in [false, true] {
        let good = source("_:fresh <urn:lookup-only-predicate> <urn:new-object> .\n");
        // A parse error in the second file comes after the first one's
        // predicate and blank node have been encoded.
        let bad = source("not N-Triples");
        assert!(load_lookup(&ds, &[good, bad], &Default::default(), replace, None).is_err());
        assert_eq!(ds.store.head_commit().seq, before.seq);
        assert_eq!(ds.store.snapshot().len(), 1);
        assert_eq!(ds.store.snapshot().lookup_term(&predicate), None);
        assert_eq!(next_id(), next);

        let cancel = WriteOptions {
            before_publish: Some(PublishHook::new(|| Err(Error::Cancelled))),
            ..Default::default()
        };
        let good = source("_:fresh <urn:lookup-only-predicate> <urn:new-object> .\n");
        assert!(matches!(
            load_lookup(&ds, &[good], &cancel, replace, None),
            Err(Error::Cancelled)
        ));
        assert_eq!(ds.store.head_commit().seq, before.seq);
        assert_eq!(ds.store.snapshot().len(), 1);
        assert_eq!(next_id(), next);
    }
}

#[test]
fn lookup_load_admits_memory_before_encoding_and_reports_preview_refusal() {
    let store = Store::in_memory(StoreOptions {
        max_memory_bytes: Some(1),
        ..Default::default()
    });
    let sources = [Source::from_bytes(
        b"_:fresh <urn:p> <urn:o> .\n".to_vec(),
        oxrdfio::RdfFormat::NTriples,
        None,
    )];
    for replace in [false, true] {
        let result =
            store.load_graph_with_blank_nodes(&sources, &Default::default(), replace, None, |_| {
                panic!("encoded before admission")
            });
        assert!(matches!(result, Err(Error::StorageFull(_))));
        let preview = WriteOptions {
            dry_run: Some(Default::default()),
            ..Default::default()
        };
        let result = store.load_graph_with_blank_nodes(&sources, &preview, replace, None, |_| None);
        assert!(matches!(result, Err(Error::DryRun(p)) if p.storage.refused.is_some()));
        assert_eq!(store.snapshot().len(), 0);
    }
}

#[test]
fn lookup_bulk_add_preserves_old_rows_and_replace_removes_them() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(
        dir.path(),
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let source =
        |nt: &str| Source::from_bytes(nt.as_bytes().to_vec(), oxrdfio::RdfFormat::NTriples, None);
    store
        .load(&[source("<urn:old> <urn:p> <urn:o> .\n")])
        .unwrap();
    let sources = [source(&"<urn:new> <urn:p> <urn:o> .\n".repeat(5))];
    let options = WriteOptions::default();
    assert!(store.load_rebuilds(&sources, &options).unwrap());
    for (replace, size) in [(false, 2), (true, 1)] {
        let before = store.snapshot();
        let preview = WriteOptions {
            dry_run: Some(Default::default()),
            ..Default::default()
        };
        let result = store.load_graph_with_blank_nodes(&sources, &preview, replace, None, |_| None);
        assert!(matches!(result, Err(Error::DryRun(_))));
        assert_eq!(store.snapshot().commit, before.commit);
        store
            .load_graph_with_blank_nodes(&sources, &options, replace, None, |_| None)
            .unwrap();
        let after = store.snapshot();
        assert_eq!(after.len(), size);
        assert!(!std::sync::Arc::ptr_eq(
            &before.generation,
            &after.generation
        ));
    }
    drop(store);
    assert_eq!(
        Store::open(dir.path(), Default::default())
            .unwrap()
            .snapshot()
            .len(),
        1
    );
}
