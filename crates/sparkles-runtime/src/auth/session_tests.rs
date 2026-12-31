use super::*;

/// Make writes to `path` fail while `f` runs, and leave the file as it was.
fn unwritable<T>(path: &std::path::Path, f: impl FnOnce() -> T) -> T {
    let kept = path.with_extension("kept");
    std::fs::rename(path, &kept).unwrap();
    // a rename over a directory that is not empty fails for every user
    std::fs::create_dir_all(path.join("x")).unwrap();
    let r = f();
    std::fs::remove_dir_all(path).unwrap();
    std::fs::rename(&kept, path).unwrap();
    r
}

#[test]
fn a_removal_that_could_not_be_stored_is_stored_by_the_next_write() {
    type Step = fn(&SessionStore, &[u8; 32]) -> Result<()>;
    let remove: Step = |s, d| s.remove(d).map(drop);
    let end: Step = |s, _| s.end_oidc(Some("sid"), None).map(drop);
    let prune: Step = |s, _| s.prune(110, None);
    let flush: Step = |s, _| s.flush();
    let retry: Step = |s, _| s.retry_save();
    for (name, first, next) in [
        ("remove again", remove, remove),
        ("remove then prune", remove, prune),
        ("remove then flush", remove, flush),
        ("end again", end, end),
        ("end then prune", end, prune),
        ("end then retry", end, retry),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sessions.json");
        let sessions = SessionStore::open(path.clone(), 0).unwrap();
        let who = Identity {
            kind: super::super::Kind::User,
            name: "ana".into(),
            groups: vec![],
            display_name: None,
        };
        let (_, digest) = sessions
            .create_oidc(
                Method::Oidc,
                who,
                None,
                100,
                1000,
                Some("sid".into()),
                Some("sub".into()),
                None,
            )
            .unwrap();
        assert!(unwritable(&path, || first(&sessions, &digest)).is_err());
        // the session has ended here although the file still has it
        assert!(!sessions.contains(&digest), "{name}");
        next(&sessions, &digest).unwrap();
        let reopened = SessionStore::open(path, 110).unwrap();
        assert!(!reopened.contains(&digest), "{name}: the session came back");
    }
}

#[test]
fn a_group_refresh_that_could_not_be_stored_is_stored_by_the_next_one() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.json");
    let sessions = SessionStore::open(path.clone(), 0).unwrap();
    let mut who = Identity {
        kind: Kind::Oidc,
        name: "ana".into(),
        groups: vec!["admins".into()],
        display_name: None,
    };
    let (_, digest) = sessions
        .create(Method::Oidc, who.clone(), None, 100, 1000)
        .unwrap();
    who.groups.clear();
    let groups = |s: &SessionStore| s.get(&digest, 110, None).unwrap().principal.groups;
    assert!(unwritable(&path, || sessions.refresh_groups(&who)).is_err());
    // the lost group no longer counts here although the file still has it
    assert!(groups(&sessions).is_empty());
    // the retry finds nothing to change, and still fails while the file is unwritable
    assert!(unwritable(&path, || sessions.refresh_groups(&who)).is_err());
    assert_eq!(sessions.refresh_groups(&who).unwrap(), 0);
    let reopened = SessionStore::open(path, 110).unwrap();
    assert!(groups(&reopened).is_empty(), "the lost group came back");
}

/// Two refreshes both find the old groups. The first changes them and fails to write,
/// and the second, which then finds nothing to change, has to write them.
#[test]
fn a_concurrent_group_refresh_stores_what_the_other_could_not() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.json");
    let sessions = SessionStore::open(path.clone(), 0).unwrap();
    let mut who = Identity {
        kind: Kind::Oidc,
        name: "ana".into(),
        groups: vec!["admins".into()],
        display_name: None,
    };
    let (_, digest) = sessions
        .create(Method::Oidc, who.clone(), None, 100, 1000)
        .unwrap();
    who.groups.clear();
    assert!(unwritable(&path, || sessions.store_groups(&who)).is_err());
    assert!(unwritable(&path, || sessions.store_groups(&who)).is_err());
    assert_eq!(sessions.store_groups(&who).unwrap(), 0);
    let reopened = SessionStore::open(path, 110).unwrap();
    let stored = reopened.get(&digest, 110, None).unwrap();
    assert!(stored.principal.groups.is_empty());
}

#[test]
fn pruning_never_moves_the_generation_and_removes_only_ended_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.json");
    let registry = Arc::new(AuthorityRegistry::default());
    let sessions = SessionStore::open_with_registry(path.clone(), 0, registry.clone()).unwrap();
    let initial = registry.generation();
    sessions.prune(100, Some(10)).unwrap();
    assert_eq!(registry.generation(), initial);
    assert!(!path.exists());
    let owner = Identity {
        kind: super::super::Kind::User,
        name: "idle-owner".into(),
        groups: vec![],
        display_name: None,
    };
    let (_, digest) = sessions
        .create(Method::Password, owner, None, 100, 1000)
        .unwrap();
    let accepted = registry.generation();
    let before = std::fs::read(&path).unwrap();
    sessions.prune(105, Some(10)).unwrap();
    assert_eq!(registry.generation(), accepted);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(sessions.get(&digest, 109, Some(10)).is_some());
    // The unsaved last use keeps this session live past created+idle.
    sessions.prune(111, Some(10)).unwrap();
    assert_eq!(registry.generation(), accepted);
    let saved = std::fs::read(&path).unwrap();
    assert_ne!(saved, before);
    let reopened = SessionStore::open(path.clone(), 111).unwrap();
    assert!(reopened.get(&digest, 118, Some(10)).is_some());
    drop(reopened);
    sessions.prune(119, Some(10)).unwrap();
    assert_eq!(registry.generation(), accepted);
    assert!(!sessions.contains(&digest));
    assert!(sessions.get(&digest, 119, Some(10)).is_none());
    let reopened = SessionStore::open(path, 119).unwrap();
    assert_eq!(reopened.active(119), 0);
}

#[test]
fn an_issuance_that_evicts_waits_for_publications_in_progress() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.json");
    let registry = Arc::new(AuthorityRegistry::default());
    let sessions = SessionStore::open_with_registry(path, 0, registry.clone())
        .unwrap()
        .with_caps(1, 1);
    let owner = || Identity {
        kind: super::super::Kind::User,
        name: "evicted-owner".into(),
        groups: vec![],
        display_name: None,
    };
    let (_, first) = sessions
        .create(Method::Password, owner(), None, 100, 1000)
        .unwrap();
    // a publication authorized by the first session has passed its fence
    let hold = registry.begin_hold();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let r = sessions.create(Method::Password, owner(), None, 101, 1000);
            tx.send(r.map(|(_, d)| d).map_err(|e| e.to_string()))
                .unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "the eviction waits for the publication"
        );
        assert!(sessions.contains(&first));
        drop(hold);
        let second = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert!(sessions.contains(&second));
        assert!(!sessions.contains(&first));
    });
}

#[test]
fn checked_issuance_rejects_stale_or_changing_authentication_before_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.json");
    let registry = Arc::new(AuthorityRegistry::default());
    let sessions = SessionStore::open_with_registry(path.clone(), 0, registry.clone())
        .unwrap()
        .with_caps(1, 1);
    let owner = || Identity {
        kind: super::super::Kind::User,
        name: "checked-owner".into(),
        groups: vec![],
        display_name: None,
    };
    let original = registry.generation();
    let (_, kept) = sessions
        .create_checked(original, Method::Password, owner(), None, 100, 200)
        .unwrap();
    assert_eq!(
        registry.generation(),
        original,
        "issuance must not invalidate other authentications"
    );
    let before = std::fs::read(&path).unwrap();
    let next_sequence = sessions.next_seq.load(Ordering::Relaxed);

    // A real authority update invalidates the original generation.
    // At cap=1 an accidental insertion would also evict the existing session.
    drop(registry.begin_update());
    for rejected in [original, registry.generation() + 1] {
        let error = sessions
            .create_checked(rejected, Method::Password, owner(), None, 100, 200)
            .unwrap_err();
        assert!(
            error
                .downcast_ref::<super::super::store::AuthorityChanged>()
                .is_some()
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(sessions.next_seq.load(Ordering::Relaxed), next_sequence);
        assert!(sessions.get(&kept, 100, None).is_some());
        assert_eq!(sessions.active(100), 1);
    }
    let current = registry.generation();
    let (_, replacement) = sessions
        .create_checked(current, Method::Password, owner(), None, 100, 200)
        .unwrap();
    assert!(sessions.get(&kept, 100, None).is_none());
    assert!(sessions.get(&replacement, 100, None).is_some());
    let reopened = SessionStore::open(path, 100).unwrap();
    assert!(reopened.get(&replacement, 100, None).is_some());
}

/// A session opened with a token that a client certificate minted belongs to the
/// certificate's name.
#[test]
fn a_certificates_session_needs_format_two() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("sessions.json");
    let format = || {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        v["format"].as_u64().unwrap()
    };
    let who = |kind| Identity {
        kind,
        name: "jane".into(),
        groups: vec![],
        display_name: None,
    };
    let s = SessionStore::open(path.clone(), 0).unwrap();
    s.create(Method::Password, who(Kind::User), None, 100, 1000)
        .unwrap();
    assert_eq!(format(), 1);
    let token = Some("tok_a".to_string());
    let (_, k) = s
        .create(Method::Token, who(Kind::Cert), token, 100, 200)
        .unwrap();
    assert_eq!(format(), 2);
    let s = SessionStore::open(path.clone(), 100).unwrap();
    assert_eq!(s.active(100), 2);
    assert_eq!(s.get(&k, 100, None).unwrap().principal, who(Kind::Cert));
    s.prune(300, None).unwrap();
    assert_eq!(format(), 1);
    assert_eq!(
        SessionStore::open(path.clone(), 300).unwrap().active(300),
        1
    );
}

#[test]
fn keys_cookies_and_store() {
    let d = tempfile::tempdir().unwrap();
    let kf = d.path().join("auth/session.key");
    let k = Keys::load_or_create(&kf).unwrap();
    let signed = k.sign("s", "abc");
    assert_eq!(k.verify("s", &signed), Some("abc"));
    assert_eq!(k.verify("t", &signed), None);
    assert_eq!(k.verify("s", &signed.replace("abc", "abd")), None);
    let k2 = Keys::load_or_create(&kf).unwrap();
    assert_eq!(k2.verify("s", &signed), Some("abc"));
    assert_eq!(k.csrf("x"), k2.csrf("x"));
    assert_ne!(k.csrf("x"), k.csrf("y"));

    let path = d.path().join("auth/sessions.json");
    let s = SessionStore::open(path.clone(), 0).unwrap();
    let who = Identity {
        kind: super::super::Kind::User,
        name: "bob".into(),
        groups: vec![],
        display_name: None,
    };
    let (raw, digest) = s.create(Method::Password, who, None, 100, 200).unwrap();
    assert!(s.get(&digest, 150, None).is_some());
    assert!(s.get(&digest, 200, None).is_none());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains(&raw));
    let s2 = SessionStore::open(path, 150).unwrap();
    assert_eq!(s2.active(150), 1);
    s2.remove(&digest).unwrap();
    assert!(s2.get(&digest, 150, None).is_none());

    // caps: two sessions per owner, four in all
    let s = SessionStore::open(d.path().join("auth/capped.json"), 0)
        .unwrap()
        .with_caps(4, 2);
    let who = |name: &str| Identity {
        kind: super::super::Kind::User,
        name: name.into(),
        groups: vec![],
        display_name: None,
    };
    let new = |name: &str| {
        s.create(Method::Password, who(name), None, 100, 200)
            .unwrap()
            .1
    };
    let a: Vec<[u8; 32]> = (0..3).map(|_| new("a")).collect();
    // a third session of a ends its first, in the same second too
    assert!(s.get(&a[0], 150, None).is_none());
    assert!(s.get(&a[1], 150, None).is_some() && s.get(&a[2], 150, None).is_some());
    let b = new("b");
    let c = new("c");
    assert_eq!(s.active(150), 4);
    // full: the owner with the most sessions (a) loses its oldest, not b or c
    let d1 = new("d");
    assert!(s.get(&a[1], 150, None).is_none());
    for k in [a[2], b, c, d1] {
        assert!(s.get(&k, 150, None).is_some());
    }
    // all tied: the oldest session goes
    new("e");
    assert!(s.get(&a[2], 150, None).is_none());
    assert!(s.get(&b, 150, None).is_some());
    assert_eq!(s.active(150), 4);
    // the order survives a restart
    let s3 = SessionStore::open(d.path().join("auth/capped.json"), 150)
        .unwrap()
        .with_caps(4, 2);
    s3.create(Method::Password, who("f"), None, 150, 200)
        .unwrap();
    assert!(s3.get(&b, 150, None).is_none());
    assert!(s3.get(&c, 150, None).is_some());

    // idle sessions end; a use keeps one alive, and the last use is written
    let path = d.path().join("auth/idle.json");
    let s = SessionStore::open(path.clone(), 0).unwrap();
    let (_, k) = s
        .create(Method::Password, who("i"), None, 1000, 9000)
        .unwrap();
    assert!(s.get(&k, 1500, Some(600)).is_some());
    assert!(s.get(&k, 2000, Some(600)).is_some());
    assert_eq!(s.get(&k, 2000, Some(600)).unwrap().ends_at(Some(600)), 2600);
    assert!(s.get(&k, 2601, Some(600)).is_none());
    s.flush().unwrap();
    let s2 = SessionStore::open(path.clone(), 3000).unwrap();
    assert!(s2.get(&k, 3500, Some(600)).is_none());
    assert!(s2.get(&k, 3500, Some(2000)).is_some());
    s2.prune(4600, Some(1000)).unwrap();
    assert_eq!(s2.active(4600), 0);
    // without an idle timeout only the absolute expiry counts
    let (_, k) = s
        .create(Method::Password, who("j"), None, 1000, 9000)
        .unwrap();
    assert!(s.get(&k, 8999, None).is_some());
    assert!(s.get(&k, 9000, None).is_none());

    // back-channel logout by sid or by sub
    let s = SessionStore::open(d.path().join("auth/oidc.json"), 0).unwrap();
    let oidc = |sid: &str, sub: &str| {
        s.create_oidc(
            Method::Oidc,
            who(sub),
            None,
            100,
            200,
            Some(sid.into()),
            Some(sub.into()),
            None,
        )
        .unwrap()
        .1
    };
    let (x1, x2, y1) = (oidc("s1", "x"), oidc("s2", "x"), oidc("s3", "y"));
    assert_eq!(s.end_oidc(Some("s1"), Some("y")).unwrap(), 0);
    assert_eq!(s.end_oidc(Some("s1"), None).unwrap(), 1);
    assert!(s.get(&x1, 150, None).is_none() && s.get(&x2, 150, None).is_some());
    assert_eq!(s.end_oidc(None, Some("x")).unwrap(), 1);
    assert!(s.get(&x2, 150, None).is_none() && s.get(&y1, 150, None).is_some());
    assert_eq!(s.end_oidc(None, None).unwrap(), 0);

    let mut h = HeaderMap::new();
    h.insert(
        header::COOKIE,
        HeaderValue::from_static("a=1; sparkles_session=xyz.q; b=2"),
    );
    assert_eq!(cookie(&h, "sparkles_session"), Some("xyz.q"));
    assert_eq!(cookie(&h, "c"), None);
    let m = CookieMode { secure: true };
    assert_eq!(
        m.set("sparkles_session", "v", 60),
        "__Host-sparkles_session=v; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=60"
    );
}
