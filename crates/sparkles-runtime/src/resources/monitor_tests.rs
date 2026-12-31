use super::*;

fn create(catalog: &Resources) -> Resource {
    let input = serde_json::from_value(json!({"kind": "source", "title": "t"})).unwrap();
    let version = VersionInput {
        version: "1".into(),
        ..Default::default()
    };
    catalog
        .admin()
        .create("open", input, vec![version], "user:alice")
        .unwrap()
}

/// Give the resource three failures, unless it is not the one with `seen`.
fn fail(catalog: &Resources, r: &Resource, seen: Option<Uuid>) -> bool {
    catalog
        .monitor
        .update(catalog, r, seen, |s| s.failures = 3)
        .unwrap()
        .is_some()
}

/// What a clock that was set back does to a resource that is created again.
fn created_at(catalog: &Resources, stamp: &crate::resources::Stamp) {
    catalog
        .update(|c| {
            c.resources[0].created = stamp.clone();
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_late_cleanup_keeps_the_state_of_a_resource_that_was_created_again() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = Resources::at_dir(dir.path());
    create(&catalog);
    let (first, old) = catalog.monitor.current(&catalog, "open").ok().unwrap();
    assert!(fail(&catalog, &first, old.incarnation));
    catalog.admin().delete("open", None).unwrap();
    create(&catalog);
    created_at(&catalog, &first.created);
    let (second, new) = catalog.monitor.current(&catalog, "open").ok().unwrap();
    assert_eq!(new.failures, 0);
    // a check that read the first resource writes nothing
    assert!(!fail(&catalog, &first, old.incarnation));
    assert!(fail(&catalog, &second, new.incarnation));
    // and it cleans up only now
    catalog.monitor.forget(&catalog, "open");
    let (_, kept) = catalog.monitor.current(&catalog, "open").ok().unwrap();
    assert_eq!(kept.failures, 3);
    // an entry of the first resource goes
    catalog.monitor.change("open", |_| Some(old)).unwrap();
    catalog.monitor.forget(&catalog, "open");
    let file = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
    let file: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(file["sources"], json!({}));
    assert_eq!(file["created"]["open"], json!(new.incarnation));
}

#[test]
fn a_restart_and_a_clock_set_back_do_not_join_two_resources_with_one_id() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = Resources::at_dir(dir.path());
    create(&catalog);
    let (first, old) = catalog.monitor.current(&catalog, "open").ok().unwrap();
    assert!(fail(&catalog, &first, old.incarnation));
    // the server stops after it removed the resource and before it dropped the state
    catalog
        .update(|c| {
            c.resources.clear();
            Ok(())
        })
        .unwrap();
    drop(catalog);

    let catalog = Resources::at_dir(dir.path());
    create(&catalog);
    created_at(&catalog, &first.created);
    let (second, new) = catalog.monitor.current(&catalog, "open").ok().unwrap();
    assert_eq!(second.created, first.created);
    assert_ne!(new.incarnation, old.incarnation);
    assert_eq!(new.failures, 0);
    assert!(fail(&catalog, &second, new.incarnation));
    drop(catalog);
    // the resource keeps its identity and its state
    let catalog = Resources::at_dir(dir.path());
    let (_, again) = catalog.monitor.current(&catalog, "open").ok().unwrap();
    assert_eq!((again.incarnation, again.failures), (new.incarnation, 3));
}

#[test]
fn an_unreadable_state_that_comes_back_does_not_reach_a_resource_created_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let catalog = Resources::at_dir(dir.path());
    create(&catalog);
    let (first, old) = catalog.monitor.current(&catalog, "open").ok().unwrap();
    assert!(fail(&catalog, &first, old.incarnation));
    drop(catalog);
    let saved = std::fs::read(&path).unwrap();

    std::fs::write(&path, "{").unwrap();
    let catalog = Resources::at_dir(dir.path());
    catalog.admin().delete("open", None).unwrap();
    let input = first.input.clone();
    let refused = catalog
        .admin()
        .create("open", input, Vec::new(), "user:alice");
    assert!(matches!(refused, Err(Error::StateUnreadable(_))));
    assert!(catalog.read().unwrap().resources.is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), b"{");
    drop(catalog);

    std::fs::write(&path, saved).unwrap();
    let catalog = Resources::at_dir(dir.path());
    create(&catalog);
    created_at(&catalog, &first.created);
    let (_, new) = catalog.monitor.current(&catalog, "open").ok().unwrap();
    assert_ne!(new.incarnation, old.incarnation);
    assert_eq!(new.failures, 0);
}

#[test]
fn a_refused_creation_keeps_the_state_and_the_times_of_a_new_resource_agree() {
    let catalog = Resources::at_dir(std::path::Path::new(""));
    for _ in 0..50 {
        let r = create(&catalog);
        assert_eq!(r.created, r.modified);
        assert_eq!(r.created, r.versions[0].added);
        let (_, before) = catalog.monitor.current(&catalog, "open").ok().unwrap();
        let input = r.input.clone();
        let refused = catalog
            .admin()
            .create("open", input, Vec::new(), "user:bob");
        assert!(refused.is_err());
        let (_, after) = catalog.monitor.current(&catalog, "open").ok().unwrap();
        assert_eq!(after, before);
        catalog.admin().delete("open", None).unwrap();
    }
}
