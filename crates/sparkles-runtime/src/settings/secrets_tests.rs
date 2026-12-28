use super::*;

#[tokio::test]
async fn secret_edits_invalidate_staged_model_reload() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = crate::state::AppState::new(
        dir.path(),
        Default::default(),
        std::time::Duration::from_secs(2),
    )
    .unwrap();
    crate::settings::server::start(&mut state, None, &Default::default()).unwrap();
    let st = std::sync::Arc::new(state);
    let unchanged = crate::settings::server::unchanged_since_now(&st);
    assert!(
        put_secret(
            State(st.clone()),
            Path("example".into()),
            None,
            AdminBody(r#"{"value":"one"}"#.into())
        )
        .await
        .is_ok()
    );
    assert!(!unchanged());
    let unchanged = crate::settings::server::unchanged_since_now(&st);
    assert!(
        delete_secret(State(st.clone()), Path("example".into()), None)
            .await
            .is_ok()
    );
    assert!(!unchanged());
}

#[cfg(all(feature = "backup", unix))]
struct SyncProbe(Option<SyncObservation>);

#[cfg(all(feature = "backup", unix))]
impl SyncProbe {
    fn new(path: &FsPath, fail: bool) -> Self {
        Self::with_phase(path, fail, None)
    }

    fn finalization(path: &FsPath, fail: bool) -> Self {
        Self::with_phase(path, fail, Some(SyncPhase::RekeyFinal))
    }

    fn with_phase(path: &FsPath, fail: bool, phase: Option<SyncPhase>) -> Self {
        Self(DIR_SYNC_PROBE.with(|slot| {
            slot.replace(Some(SyncObservation {
                path: path.to_path_buf(),
                fail_on: if fail { 1..usize::MAX } else { 0..0 },
                calls: 0,
                phase,
            }))
        }))
    }

    fn calls(&self) -> usize {
        DIR_SYNC_PROBE.with(|slot| slot.borrow().as_ref().unwrap().calls)
    }

    fn fail_on(&self, calls: std::ops::Range<usize>) {
        DIR_SYNC_PROBE.with(|slot| slot.borrow_mut().as_mut().unwrap().fail_on = calls);
    }

    fn allow(&self) {
        self.fail_on(0..0);
    }
}

#[cfg(all(feature = "backup", unix))]
impl Drop for SyncProbe {
    fn drop(&mut self) {
        DIR_SYNC_PROBE.with(|slot| slot.replace(self.0.take()));
    }
}

#[cfg(all(feature = "backup", unix))]
fn offline_fixture() -> (tempfile::TempDir, PathBuf, String) {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    private_dir(&data.join(SECRETS_DIR)).unwrap();
    let key = t.path().join("new.key");
    std::fs::write(&key, "07".repeat(32)).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let source = format!("file:{}", key.display());
    (t, data, source)
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_retry_repeats_parent_sync_and_retains_the_generated_key() {
    let (_t, data, source) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    Sealing::start(None, &data)
        .unwrap()
        .write(&dir, "a", b"value-a")
        .unwrap();
    let old = std::fs::read(data.join(SECRETS_KEY_FILE)).unwrap();
    let probe = SyncProbe::finalization(&data, true);
    let e = rekey(&data, None, &source).unwrap_err().to_string();
    assert!(e.contains("cannot flush"), "{e}");
    assert_eq!(probe.calls(), 1);
    assert_eq!(std::fs::read(data.join(SECRETS_KEY_FILE)).unwrap(), old);
    let migrated = std::fs::read(dir.join("a")).unwrap();
    let e = rekey(&data, None, &source).unwrap_err().to_string();
    assert!(e.contains("cannot flush"), "{e}");
    assert_eq!(probe.calls(), 2);
    assert_eq!(std::fs::read(dir.join("a")).unwrap(), migrated);
    probe.allow();
    let done = rekey(&data, None, &source).unwrap();
    assert_eq!((done.values, done.already, done.removed_key), (0, 1, None));
    assert_eq!(probe.calls(), 3);
    assert_eq!(std::fs::read(dir.join("a")).unwrap(), migrated);
    assert_eq!(
        Sealing::start(Some(&source), &data)
            .unwrap()
            .read(&dir.join("a"), "a")
            .unwrap(),
        "value-a"
    );
    assert_eq!(std::fs::read(data.join(SECRETS_KEY_FILE)).unwrap(), old);
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_retry_cleans_stale_keys_after_key_removal() {
    let (_t, data, source) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    Sealing::start(None, &data)
        .unwrap()
        .write(&dir, "a", b"value-a")
        .unwrap();
    let key = data.join(SECRETS_KEY_FILE);
    let old = std::fs::read(&key).unwrap();
    Sealing::start(Some(&source), &data)
        .unwrap()
        .write(&dir, "a", b"value-a")
        .unwrap();
    std::fs::remove_file(&key).unwrap();
    let stale = data.join(".secrets.key.4242.tmp");
    std::fs::write(&stale, old).unwrap();
    let keep = data.join(".notes.tmp");
    std::fs::write(&keep, "keep").unwrap();
    let keep_dir = data.join(".secrets.key.4243.tmp");
    std::fs::create_dir(&keep_dir).unwrap();
    let probe = SyncProbe::new(&data, false);
    let done = rekey(&data, None, &source).unwrap();
    assert_eq!((done.values, done.already, done.removed_key), (0, 1, None));
    assert!(!stale.exists(), "retry left a stale copy of the old key");
    assert_eq!(probe.calls(), 1);
    assert_eq!(std::fs::read_to_string(keep).unwrap(), "keep");
    assert!(keep_dir.is_dir());
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn unseal_cleans_stale_keys_and_preserves_canonical_key() {
    let (_t, data, _source) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    Sealing::start(None, &data)
        .unwrap()
        .write(&dir, "a", b"value-a")
        .unwrap();
    let key = data.join(SECRETS_KEY_FILE);
    let old = std::fs::read(&key).unwrap();
    let stale = data.join(".secrets.key.4242.tmp");
    std::fs::write(&stale, &old).unwrap();
    let keep = data.join(".notes.tmp");
    std::fs::write(&keep, "keep").unwrap();
    let keep_dir = data.join(".secrets.key.4243.tmp");
    std::fs::create_dir(&keep_dir).unwrap();
    let done = unseal(&data, None).unwrap();
    assert_eq!(done.values, 1);
    assert!(!stale.exists(), "unseal left a stale key temporary");
    assert_eq!(std::fs::read(key).unwrap(), old);
    assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "value-a");
    assert_eq!(std::fs::read_to_string(keep).unwrap(), "keep");
    assert!(keep_dir.is_dir());
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_allows_an_absent_secrets_directory() {
    for generated in [false, true] {
        let (_t, data, source) = offline_fixture();
        std::fs::remove_dir(data.join(SECRETS_DIR)).unwrap();
        let key = data.join(SECRETS_KEY_FILE);
        if generated {
            sealer::generate(&key).unwrap();
        }
        let probe = SyncProbe::finalization(&data, false);
        let done = rekey(&data, None, &source).unwrap();
        assert_eq!((done.values, done.already), (0, 0));
        assert_eq!(done.removed_key, None);
        assert_eq!(key.exists(), generated);
        assert!(!data.join(SECRETS_DIR).exists());
        assert_eq!(probe.calls(), 1);
    }
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_empty_directories_and_configured_keys_keep_their_semantics() {
    for present in [false, true] {
        let (t, data, source) = offline_fixture();
        if !present {
            std::fs::remove_dir(data.join(SECRETS_DIR)).unwrap();
        }
        let configured_key = t.path().join("new.key");
        let key_bytes = std::fs::read(&configured_key).unwrap();
        let probe = SyncProbe::new(&data, false);
        let done = rekey(&data, Some(&source), &source).unwrap();
        assert_eq!((done.values, done.already, done.removed_key), (0, 0, None));
        assert_eq!(std::fs::read(configured_key).unwrap(), key_bytes);
        assert!(!data.join(SECRETS_KEY_FILE).exists());
        assert_eq!(data.join(SECRETS_DIR).is_dir(), present);
        assert_eq!(probe.calls(), 0);
    }
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_refuses_non_directory_and_dangling_secrets_paths() {
    use std::os::unix::fs::symlink;
    for kind in ["file", "dangling", "loop"] {
        let (_t, data, source) = offline_fixture();
        let dir = data.join(SECRETS_DIR);
        let key = data.join(SECRETS_KEY_FILE);
        sealer::generate(&key).unwrap();
        let old = std::fs::read(&key).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        match kind {
            "dangling" => symlink(data.join("missing"), &dir).unwrap(),
            "loop" => symlink(&dir, &dir).unwrap(),
            _ => std::fs::write(&dir, "not a directory").unwrap(),
        }
        assert!(rekey(&data, None, &source).is_err());
        assert_eq!(std::fs::read(key).unwrap(), old);
    }
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_empty_directory_sync_error_keeps_the_generated_key() {
    let (_t, data, source) = offline_fixture();
    let key = data.join(SECRETS_KEY_FILE);
    sealer::generate(&key).unwrap();
    let old = std::fs::read(&key).unwrap();
    let probe = SyncProbe::new(&data.join(SECRETS_DIR), true);
    let e = rekey(&data, None, &source).unwrap_err().to_string();
    assert!(e.contains("cannot flush"), "{e}");
    assert_eq!(probe.calls(), 1);
    assert_eq!(std::fs::read(key).unwrap(), old);
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn migration_and_retry_preserve_key_classification() {
    let (_t, data, source) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    let current = Sealing::start(None, &data).unwrap();
    current.write(&dir, "a", b"current").unwrap();
    let next = Sealing::start(Some(&source), &data).unwrap();
    next.write(&dir, "b", b"next").unwrap();
    std::fs::write(dir.join("c"), "plaintext").unwrap();
    let values = current.open_all_with(&dir, Some(&next)).unwrap();
    let got: Vec<_> = values
        .iter()
        .map(|v| (v.name.as_str(), v.held, v.value.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("a", Held::Current, "current"),
            ("b", Held::Next, "next"),
            ("c", Held::Plain, "plaintext")
        ]
    );
    // A normal server does not accept the retry key as a fallback.
    assert!(current.open_all(&dir).is_err());
    std::fs::remove_file(dir.join("b")).unwrap();
    let values = current.open_all_with(&dir, Some(&current)).unwrap();
    assert_eq!(
        values[0].held,
        Held::Current,
        "equal keys prefer the current key"
    );
    assert_eq!(values[1].held, Held::Plain);
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn malformed_utf8_is_refused_before_rekey_changes_any_value() {
    for sealed in [false, true] {
        let (_t, data, source) = offline_fixture();
        let dir = data.join(SECRETS_DIR);
        let current = Sealing::start(None, &data).unwrap();
        current.write(&dir, "a", b"valid").unwrap();
        let invalid = b"invalid-text-\xff";
        if sealed {
            current.write(&dir, "b", invalid).unwrap();
        } else {
            std::fs::write(dir.join("b"), invalid).unwrap();
        }
        let before = std::fs::read(dir.join("a")).unwrap();
        let key = data.join(SECRETS_KEY_FILE);
        let old = std::fs::read(&key).unwrap();
        let e = current
            .open("b", std::fs::read(dir.join("b")).unwrap())
            .unwrap_err();
        assert!(e.contains("not text"), "{e}");
        assert!(rekey(&data, None, &source).is_err());
        assert_eq!(std::fs::read(dir.join("a")).unwrap(), before);
        assert_eq!(std::fs::read(key).unwrap(), old);
    }
}

#[cfg(all(feature = "backup", unix))]
struct ScanFault(Option<(ScanPhase, ScanPoint)>, ScanPhase);

#[cfg(all(feature = "backup", unix))]
impl ScanFault {
    fn new(phase: ScanPhase, point: ScanPoint) -> Self {
        Self(
            SCAN_FAULT.with(|slot| slot.replace(Some((phase, point)))),
            SCAN_PHASE.with(|slot| slot.get()),
        )
    }
}

#[cfg(all(feature = "backup", unix))]
impl Drop for ScanFault {
    fn drop(&mut self) {
        SCAN_FAULT.with(|slot| slot.set(self.0));
        SCAN_PHASE.with(|slot| slot.set(self.1));
    }
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_refuses_an_unsearchable_secrets_directory() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return; // Deterministic scan-fault tests also cover privileged CI.
    }
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let (_t, data, source) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    Sealing::start(None, &data)
        .unwrap()
        .write(&dir, "a", b"value-a")
        .unwrap();
    let key = data.join(SECRETS_KEY_FILE);
    let old = std::fs::read(&key).unwrap();
    let before = std::fs::read(dir.join("a")).unwrap();
    let restore = Restore(dir.clone());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o400)).unwrap();
    let result = rekey(&data, None, &source);
    drop(restore);
    assert!(
        result.is_err(),
        "rekey accepted incomplete enumeration: {result:?}"
    );
    assert_eq!(std::fs::read(dir.join("a")).unwrap(), before);
    assert_eq!(std::fs::read(key).unwrap(), old);
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_refuses_initial_scan_errors_before_writing() {
    for point in [
        ScanPoint::Directory,
        ScanPoint::Entry(1),
        ScanPoint::Metadata,
    ] {
        let (_t, data, source) = offline_fixture();
        let dir = data.join(SECRETS_DIR);
        let current = Sealing::start(None, &data).unwrap();
        current.write(&dir, "a", b"value-a").unwrap();
        current.write(&dir, "b", b"value-b").unwrap();
        let key = data.join(SECRETS_KEY_FILE);
        let old = std::fs::read(&key).unwrap();
        let before: Vec<_> = ["a", "b"]
            .map(|n| std::fs::read(dir.join(n)).unwrap())
            .into();
        let fault = ScanFault::new(ScanPhase::Open, point);
        let result = rekey(&data, None, &source);
        drop(fault);
        let e = result.expect_err("rekey accepted an initial scan error");
        assert!(
            format!("{e:#}").contains("injected secret enumeration failure"),
            "{e:#}"
        );
        assert_eq!(
            ["a", "b"]
                .map(|n| std::fs::read(dir.join(n)).unwrap())
                .as_slice(),
            before
        );
        assert_eq!(std::fs::read(key).unwrap(), old);
    }
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rekey_refuses_verification_scan_errors_and_retries() {
    for point in [
        ScanPoint::Directory,
        ScanPoint::Entry(1),
        ScanPoint::Metadata,
    ] {
        let (_t, data, source) = offline_fixture();
        let dir = data.join(SECRETS_DIR);
        let current = Sealing::start(None, &data).unwrap();
        current.write(&dir, "a", b"value-a").unwrap();
        current.write(&dir, "b", b"value-b").unwrap();
        let key = data.join(SECRETS_KEY_FILE);
        let old = std::fs::read(&key).unwrap();
        let before = std::fs::read(dir.join("a")).unwrap();
        let fault = ScanFault::new(ScanPhase::Verify, point);
        let result = rekey(&data, None, &source);
        drop(fault);
        let e = result.expect_err("rekey accepted an incomplete verification scan");
        assert!(
            format!("{e:#}").contains("injected secret enumeration failure"),
            "{e:#}"
        );
        assert_ne!(std::fs::read(dir.join("a")).unwrap(), before);
        assert_eq!(std::fs::read(&key).unwrap(), old);
        let done = rekey(&data, None, &source).unwrap();
        assert_eq!((done.values, done.already, done.removed_key), (0, 2, None));
        assert_eq!(std::fs::read(key).unwrap(), old);
        let target = Sealing::start(Some(&source), &data).unwrap();
        assert_eq!(target.read(&dir.join("a"), "a").unwrap(), "value-a");
        assert_eq!(target.read(&dir.join("b"), "b").unwrap(), "value-b");
    }
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn unsupported_envelopes_leave_live_files_and_keys_unchanged() {
    for version in ["0", "2", "x", "4294967296", "", "+1", "01"] {
        for generated in [false, true] {
            let (_t, data, source) = offline_fixture();
            let dir = data.join(SECRETS_DIR);
            let current = Sealing::start(None, &data).unwrap();
            if generated {
                current.write(&dir, "a", b"legitimate").unwrap();
            } else {
                std::fs::write(dir.join("a"), "legitimate").unwrap();
            }
            std::fs::write(dir.join("b"), format!("{SEALED_MARK}{version} body")).unwrap();
            let before = ["a", "b"].map(|n| std::fs::read(dir.join(n)).unwrap());
            let key = data.join(SECRETS_KEY_FILE);
            let old_key = std::fs::read(&key).ok();
            for operation in ["prepare", "unseal", "rekey"] {
                let result = match operation {
                    "prepare" => current.prepare(&dir).map(|_| ()),
                    "unseal" => unseal(&data, None).map(|_| ()),
                    _ => rekey(&data, None, &source).map(|_| ()),
                };
                let e = result.unwrap_err();
                assert!(format!("{e:#}").contains("version"), "{e:#}");
                assert_eq!(
                    ["a", "b"].map(|n| std::fs::read(dir.join(n)).unwrap()),
                    before
                );
                assert_eq!(std::fs::read(&key).ok(), old_key);
            }
        }
    }
}

#[test]
fn plaintext_opt_out_preserves_the_existing_raw_value() {
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let dir = data.join(SECRETS_DIR);
    private_dir(&dir).unwrap();
    std::fs::write(dir.join("a"), "plaintext-value").unwrap();
    let plain = Sealing::start(Some("none"), &data).unwrap();
    plain.prepare(&dir).unwrap();
    assert_eq!(plain.read(&dir.join("a"), "a").unwrap(), "plaintext-value");
    assert_eq!(
        std::fs::read_to_string(dir.join("a")).unwrap(),
        "plaintext-value"
    );
    assert!(!data.join(SECRETS_KEY_FILE).exists());
}

#[cfg(not(feature = "backup"))]
#[test]
fn sealed_envelopes_are_refused_without_backup_support() {
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let dir = data.join(SECRETS_DIR);
    private_dir(&dir).unwrap();
    for version in ["0", "1", "2", "x", "4294967296"] {
        let bytes = format!("{SEALED_MARK}{version} body");
        std::fs::write(dir.join("a"), &bytes).unwrap();
        let current = Sealing::start(None, &data).unwrap();
        assert!(current.prepare(&dir).is_err());
        assert!(unseal(&data, None).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), bytes);
        assert!(!data.join(SECRETS_KEY_FILE).exists());
    }
}

#[test]
fn values_are_read_without_being_quoted() {
    let v = SecretValue::from_body(br#"{"value": "  sk-abc  "}"#).unwrap();
    assert_eq!(v.bytes(), b"sk-abc");
    assert_eq!(format!("{v:?}"), "SecretValue([redacted])");
    for body in [
        &br#"sk-abc"#[..],
        br#"{"value": "sk-abc", "x": 1}"#,
        br#"{"valu": "sk-abc"}"#,
        br#"{"value": ["sk-abc"]}"#,
        br#"["sk-abc"]"#,
        br#"{"value": "sk-a\nbc"}"#,
        br#"{"value": "   "}"#,
    ] {
        let e = SecretValue::from_body(body).unwrap_err();
        assert!(!e.contains("sk-"), "{e}");
    }
}

#[test]
fn only_read_only_storage_before_publication_is_a_refusal() {
    let erofs = || std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem);
    let (status, body) = internal("example", erofs()).into_parts();
    assert_eq!(status, 503);
    assert_eq!(body["code"], "storage-read-only");
    assert!(body.get("scope").is_none());
    for error in [
        publication_error(erofs()),
        std::io::ErrorKind::PermissionDenied.into(),
    ] {
        let (status, body) = internal("example", error).into_parts();
        assert_eq!(status, 500);
        assert_ne!(body["code"], "storage-read-only");
        assert_ne!(body["code"], "locked-by-config");
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("example");
    FAIL_DIR_SYNC.with(|flag| flag.set(true));
    let result = write_atomic(&path, b"published", 0o600);
    FAIL_DIR_SYNC.with(|flag| flag.set(false));
    assert_eq!(std::fs::read(path).unwrap(), b"published");
    assert_eq!(internal("example", result.unwrap_err()).status(), 500);
}

#[cfg(unix)]
#[test]
fn files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("secrets");
    private_dir(&dir).unwrap();
    write_atomic(&dir.join("a"), b"x", 0o600).unwrap();
    write_atomic(&dir.join("a"), b"y", 0o600).unwrap();
    let mode = |p: &FsPath| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join("a")), 0o600);
    assert_eq!(std::fs::read(dir.join("a")).unwrap(), b"y");
    std::fs::write(dir.join(".hidden"), "z").unwrap();
    assert_eq!(stored(&dir).keys().collect::<Vec<_>>(), ["a"]);
}

/// A key that is generated is durable before any value is sealed with it. When the
/// directory sync fails, nothing is written, and no key stays.
#[cfg(all(feature = "backup", unix))]
#[test]
fn generated_key_must_be_durable_before_sealing() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let dir = data.join(SECRETS_DIR);
    private_dir(&dir).unwrap();
    let s = Sealing::start(None, &data).unwrap();
    FAIL_DIR_SYNC.with(|f| f.set(true));
    let e = s.write(&dir, "gw", b"v");
    assert!(e.is_err(), "write succeeded without a durable key");
    assert!(!data.join(SECRETS_KEY_FILE).exists());
    assert!(!dir.join("gw").exists());
    assert!(s.key_memory().is_none());
    let old = dir.join("old");
    std::fs::write(&old, "plain").unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(s.prepare(&dir).is_err());
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "plain");
    FAIL_DIR_SYNC.with(|f| f.set(false));
    s.prepare(&dir).unwrap();
    assert!(
        std::fs::read_to_string(&old)
            .unwrap()
            .starts_with("sparkles-sealed-secret/1 ")
    );
    let mode = std::fs::metadata(data.join(SECRETS_KEY_FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o400);
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn generated_key_reader_allocates_its_bound_before_reading() {
    use std::os::unix::fs::PermissionsExt;
    struct ReadProbe(Option<usize>);
    impl Drop for ReadProbe {
        fn drop(&mut self) {
            sealer::KEY_READ_CAPACITY.with(|capacity| capacity.set(self.0));
        }
    }
    let _probe = ReadProbe(sealer::KEY_READ_CAPACITY.with(|capacity| capacity.replace(None)));
    let t = tempfile::tempdir().unwrap();
    for len in [129, 130, 1024, 4096, 4097] {
        let path = t.path().join(format!("key-{len}"));
        let mut input = "07".repeat(32);
        input.extend(std::iter::repeat_n(' ', len - input.len()));
        std::fs::write(&path, input).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        sealer::KEY_READ_CAPACITY.with(|capacity| capacity.set(None));
        let result = sealer::read_file(&path);
        let before_read = sealer::KEY_READ_CAPACITY.with(|capacity| capacity.get());
        if len > 4096 {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("at most 4096 bytes")
            );
            assert_eq!(before_read, None, "oversized input reached the read");
            continue;
        }
        let key = result.unwrap();
        let sealed = sealer::seal(&key, "a", b"padded-key-value").unwrap();
        let opened = sealer::open(&key, "a", &sealed).unwrap();
        assert_eq!(opened.as_slice(), b"padded-key-value");
        // This guards pre-read capacity on the actual reader, not physical
        // realloc movement or erasure of every key copy.
        assert!(
            before_read.is_some_and(|capacity| capacity >= 4097),
            "{len}-byte key input was read before its full bound was allocated: {before_read:?}"
        );
    }
}

/// Recover publication interrupted after hard-linking the synced key file, before
/// its parent was synced. Refusing startup must preserve both key names and values.
#[cfg(all(feature = "backup", unix))]
#[test]
fn loaded_generated_key_must_be_durable_before_migration() {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let (_t, data, _) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    let tmp = data.join(".secrets.key.4242.tmp");
    let key = data.join(SECRETS_KEY_FILE);
    let bytes = "07".repeat(32);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(&tmp)
        .unwrap();
    file.write_all(bytes.as_bytes()).unwrap();
    file.set_permissions(std::fs::Permissions::from_mode(0o400))
        .unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::hard_link(&tmp, &key).unwrap();
    std::fs::write(dir.join("a"), "plain-a").unwrap();
    let probe = SyncProbe::new(&data, true);
    let error = Sealing::start(None, &data).expect_err("loaded key was not made durable");
    assert!(error.to_string().contains("durable"), "{error}");
    assert_eq!(probe.calls(), 1);
    assert_eq!(std::fs::read(&key).unwrap(), bytes.as_bytes());
    assert_eq!(std::fs::read(&tmp).unwrap(), bytes.as_bytes());
    assert_eq!(std::fs::read(dir.join("a")).unwrap(), b"plain-a");
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 3);
    probe.allow();
    let recovered = Sealing::start(None, &data).unwrap();
    assert_eq!(probe.calls(), 2);
    recovered.prepare(&dir).unwrap();
    assert!(is_sealed(&std::fs::read(dir.join("a")).unwrap()));
    assert_eq!(recovered.read(&dir.join("a"), "a").unwrap(), "plain-a");
    assert_eq!(std::fs::read(&key).unwrap(), bytes.as_bytes());
    assert!(!tmp.exists());
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn loaded_generated_key_restart_reads_and_writes_without_resyncing() {
    let (_t, data, source) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    Sealing::start(None, &data)
        .unwrap()
        .write(&dir, "a", b"first")
        .unwrap();
    let key = data.join(SECRETS_KEY_FILE);
    let bytes = std::fs::read(&key).unwrap();
    let probe = SyncProbe::new(&data, false);
    let loaded = Sealing::start(None, &data).unwrap();
    assert_eq!(probe.calls(), 1);
    assert_eq!(loaded.read(&dir.join("a"), "a").unwrap(), "first");
    probe.allow();
    loaded.write(&dir, "b", b"second").unwrap();
    assert_eq!(
        probe.calls(),
        1,
        "loaded writes must not resync the key parent"
    );
    assert_eq!(loaded.read(&dir.join("b"), "b").unwrap(), "second");
    assert_eq!(std::fs::read(&key).unwrap(), bytes);
    Sealing::start(Some(&source), &data).unwrap();
    Sealing::start(Some("none"), &data).unwrap();
    assert_eq!(
        probe.calls(),
        1,
        "explicit sources bypass generated-key loading"
    );
    std::fs::remove_file(key).unwrap();
    Sealing::start(None, &data).unwrap();
    assert_eq!(probe.calls(), 1, "absent keys remain lazy");
    assert!(!data.join(SECRETS_KEY_FILE).exists());
}

/// The generated key is readable by its owner under any umask. The umask is
/// per process, so the test runs [`generated_key_mode_child`] in a child process
/// that sets it, and tests that run in parallel keep theirs.
#[cfg(all(feature = "backup", target_os = "linux"))]
#[test]
fn generated_key_mode_ignores_umask() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "settings::secrets::tests::generated_key_mode_child",
        "--ignored",
    ])
    .env("SPARKLES_TEST_UMASK_DATA", &data);
    // SAFETY: umask is async-signal-safe and the closure does nothing else.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o477);
            Ok(())
        });
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let key = data.join(SECRETS_KEY_FILE);
    let mode = std::fs::metadata(&key).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o400);
    Sealing::start(None, &data).unwrap();
}

/// The child of [`generated_key_mode_ignores_umask`]. It does nothing on its own.
#[cfg(all(feature = "backup", target_os = "linux"))]
#[test]
#[ignore = "runs in a child process of generated_key_mode_ignores_umask"]
fn generated_key_mode_child() {
    let Some(data) = std::env::var_os("SPARKLES_TEST_UMASK_DATA") else {
        return;
    };
    let data = PathBuf::from(data);
    let dir = data.join(SECRETS_DIR);
    private_dir(&dir).unwrap();
    let s = Sealing::start(None, &data).unwrap();
    s.write(&dir, "gw", b"v").unwrap();
}

/// Temporary files that a crashed write left in the data directory or in `secrets/`
/// can hold a key or a plaintext value, so a start removes them.
#[cfg(all(feature = "backup", unix))]
#[test]
fn stale_temporary_files_are_removed() {
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let dir = data.join(SECRETS_DIR);
    private_dir(&dir).unwrap();
    let key_tmp = data.join(".secrets.key.4242.tmp");
    std::fs::write(&key_tmp, "ab".repeat(32)).unwrap();
    let secret_tmp = dir.join(".gw.4242.tmp");
    std::fs::write(&secret_tmp, "plain").unwrap();
    std::fs::create_dir(dir.join(".x.1.tmp")).unwrap();
    std::fs::write(dir.join(".notes.tmp"), "keep").unwrap();
    Sealing::start(None, &data).unwrap().prepare(&dir).unwrap();
    assert!(!key_tmp.exists());
    assert!(!secret_tmp.exists());
    assert!(dir.join(".x.1.tmp").is_dir());
    assert!(dir.join(".notes.tmp").exists());
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn sealing_file_modes_and_key_ring_validation() {
    use std::os::unix::fs::PermissionsExt;
    let (t, data, source) = offline_fixture();
    let file = t.path().join("new.key");
    let chmod =
        |bits| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(bits)).unwrap();
    let relative = tempfile::tempdir_in(".").unwrap();
    let local = relative.path().join("local.key");
    std::fs::copy(&file, &local).unwrap();
    let relative_path = local
        .strip_prefix(std::env::current_dir().unwrap())
        .unwrap_or(&local);
    assert!(relative_path.is_relative());
    let key = Sealing::start(Some(&format!("file:{}", relative_path.display())), &data).unwrap();
    assert_eq!(
        key.ids(),
        Sealing::start(Some(&source), &data).unwrap().ids()
    );
    assert!(
        Sealing::start(Some("ring-file:local.json"), &data)
            .unwrap_err()
            .to_string()
            .contains("absolute")
    );
    chmod(0o440);
    Sealing::start(Some(&source), &data).unwrap();
    std::fs::copy(&file, data.join(SECRETS_KEY_FILE)).unwrap();
    assert!(Sealing::start(None, &data).is_err());
    chmod(0o444);
    assert!(Sealing::start(Some(&source), &data).is_err());
    let source = format!("ring-file:{}", file.display());
    let a = "ab".repeat(32);
    let write = |doc: Value| {
        chmod(0o600);
        std::fs::write(&file, doc.to_string()).unwrap();
        chmod(0o440);
        Sealing::start(Some(&source), &data)
    };
    write(json!({"format":1,"keys":[a]})).unwrap();
    chmod(0o444);
    assert!(Sealing::start(Some(&source), &data).is_err());
    let error = write(json!({"format":2,"keys":[a]}))
        .unwrap_err()
        .to_string();
    assert!(error.contains("unsupported") && error.contains('2') && !error.contains(&a));
    for invalid in [
        json!({"format":1,"keys":[]}),
        json!({"format":1,"keys":[a,a.to_uppercase()]}),
        json!({"format":1,"keys":[a],"extra":true}),
        json!({"format":1,"keys":[a,"invalid"]}),
        json!({"format":1,"keys":(0..17).map(|i|format!("{i:064x}")).collect::<Vec<_>>()}),
    ] {
        assert!(!write(invalid).unwrap_err().to_string().contains(&a));
    }
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn rotation_retries_after_interruption_and_preserves_historical_ciphertext() {
    let (t, data, source) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    let old = Sealing::start(Some(&source), &data).unwrap();
    old.write(&dir, "a", b"first").unwrap();
    old.write(&dir, "b", b"second").unwrap();
    let historical = std::fs::read(dir.join("a")).unwrap();
    let file = t.path().join("new.key");
    let source = format!("ring-file:{}", file.display());
    let ring = |keys: Vec<String>| {
        std::fs::write(&file, json!({"format":1,"keys":keys}).to_string()).unwrap()
    };
    ring(vec!["08".repeat(32), "07".repeat(32)]);
    let current = Sealing::start(Some(&source), &data).unwrap();
    assert_eq!(current.stale_count(&dir), Some(2));
    let block = dir.join(format!(".b.{}.tmp", std::process::id()));
    std::fs::create_dir(&block).unwrap();
    assert!(current.rotate(&dir).is_err());
    assert_eq!(current.stale_count(&dir), Some(1));
    std::fs::remove_dir(block).unwrap();
    ring(vec!["08".repeat(32)]);
    assert!(current.stage_reload(&data).is_err());
    assert_eq!(current.read(&dir.join("b"), "b").unwrap(), "second");
    ring(vec!["08".repeat(32), "07".repeat(32)]);
    current.publish(current.stage_reload(&data).unwrap());
    assert_eq!(current.rotate(&dir).unwrap(), 1);
    assert_eq!(current.rotate(&dir).unwrap(), 0);
    assert_eq!(
        current.open("a", historical.clone()).unwrap().as_str(),
        "first"
    );
    std::fs::write(dir.join("a"), historical).unwrap();
    let restored = Sealing::start(Some(&source), &data).unwrap();
    restored.prepare(&dir).unwrap();
    assert_eq!(restored.rotate(&dir).unwrap(), 1);
    ring(vec!["08".repeat(32)]);
    let probe = SyncProbe::new(&dir, true);
    assert!(restored.stage_reload(&data).is_err());
    assert_eq!(restored.ids().len(), 2);
    probe.allow();
    restored.publish(restored.stage_reload(&data).unwrap());
    assert_eq!(restored.read(&dir.join("a"), "a").unwrap(), "first");
    std::fs::write(dir.join("b"), b"sparkles-sealed-secret/9 body").unwrap();
    assert_eq!(restored.stale_count(&dir), None);
    assert!(restored.rotate(&dir).is_err());
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn file_reload_observes_startup_races_and_waits_for_publication() {
    let (root, data, source) = offline_fixture();
    let sealing = Sealing::start(Some(&source), &data).unwrap();
    let old = sealing.ids();
    let file = root.path().join("new.key");
    std::fs::write(&file, "bb".repeat(32)).unwrap();
    assert_ne!(
        sealing.watch_fingerprint(&data, true),
        sealing.watch_fingerprint(&data, false)
    );
    let candidate = sealing.stage_reload(&data).unwrap();
    assert_ne!(candidate.ids(), old);
    assert_eq!(sealing.ids(), old);
    let reader = sealing.clone();
    sealing.publish(candidate);
    assert_ne!(reader.ids(), old);
    std::fs::write(&file, vec![0u8; 4097]).unwrap();
    assert!(sealing.watch_fingerprint(&data, false).is_none());
    assert!(sealing.stage_reload(&data).is_err());
    assert!(reader.rejected());
    assert_ne!(reader.ids(), old);
}

#[cfg(all(feature = "backup", unix))]
#[test]
fn migrating_to_a_ring_retains_the_generated_key_for_backups() {
    let (root, data, _) = offline_fixture();
    let dir = data.join(SECRETS_DIR);
    let old = Sealing::start(None, &data).unwrap();
    old.write(&dir, "a", b"value").unwrap();
    let historical = std::fs::read(dir.join("a")).unwrap();
    let file = root.path().join("new.key");
    let source = format!("ring-file:{}", file.display());
    std::fs::write(
        &file,
        json!({"format":1,"keys":["08".repeat(32)]}).to_string(),
    )
    .unwrap();
    assert!(rekey(&data, None, &source).unwrap().removed_key.is_none());
    let ring = Sealing::start(Some(&source), &data).unwrap();
    assert_eq!(ring.read(&dir.join("a"), "a").unwrap(), "value");
    let retained = Sealing::start(None, &data).unwrap();
    assert_eq!(retained.open("a", historical).unwrap().as_str(), "value");
}

#[cfg(all(feature = "backup", unix))]
#[tokio::test]
async fn rejected_inventory_sync_keeps_cli_and_http_on_the_accepted_ring() {
    let (root, data, _) = offline_fixture();
    let file = root.path().join("new.key");
    let source = format!("ring-file:{}", file.display());
    let set = |hex: &str| {
        std::fs::write(
            &file,
            json!({"format":1,"keys":[hex.repeat(32)]}).to_string(),
        )
        .unwrap();
    };
    set("ab");
    let mut state =
        AppState::new(&data, Default::default(), std::time::Duration::from_secs(1)).unwrap();
    state.settings.server.sealing = Sealing::start(Some(&source), &data).unwrap();
    crate::settings::server::start(&mut state, None, &Default::default()).unwrap();
    record_inventory(&state).unwrap();
    let st = Arc::new(state);
    let kit = |name: &str| {
        let out = root.path().join(name);
        recovery_kit(&data, &out).unwrap();
        serde_json::from_slice::<Value>(&std::fs::read(out).unwrap()).unwrap()
    };
    let http_id = || async {
        let Ok(Json(status)) = list(State(st.clone())).await else {
            panic!("could not read the live secrets status");
        };
        status["activeKeyId"].clone()
    };
    let initial = kit("initial")["activeKeyId"].clone();
    set("cd");
    let src = crate::reload::Sources::default();
    let probe = SyncProbe::new(&data, true);
    assert!(src.publish(&st).is_err());
    assert!(probe.calls() > 0);
    assert_eq!(kit("rejected")["activeKeyId"], initial);
    assert_eq!(http_id().await, initial);
    probe.allow();
    assert_eq!(src.publish(&st).unwrap(), 1);
    let accepted = kit("accepted")["activeKeyId"].clone();
    assert_ne!(accepted, initial);
    assert_eq!(http_id().await, accepted);
    drop(probe);

    let identical = SyncProbe::new(&data, true);
    assert!(src.publish(&st).is_err());
    assert_eq!(identical.calls(), 1);
    identical.allow();
    assert_eq!(src.publish(&st).unwrap(), 2);
    assert_eq!(identical.calls(), 2);
    assert_eq!(kit("identical")["activeKeyId"], accepted);
}

#[cfg(all(feature = "backup", unix))]
#[tokio::test]
async fn failed_inventory_rollback_blocks_exports_until_rotation_repairs_them() {
    let (root, data, source) = offline_fixture();
    let mut state =
        AppState::new(&data, Default::default(), std::time::Duration::from_secs(1)).unwrap();
    state.settings.server.sealing = Sealing::start(Some(&source), &data).unwrap();
    crate::settings::server::start(&mut state, None, &Default::default()).unwrap();
    record_inventory(&state).unwrap();
    let st = Arc::new(state);
    let initial = st.settings.server.sealing.ids()[0].clone();
    let check_status = async |ready: bool| {
        let Ok(Json(status)) = list(State(st.clone())).await else {
            panic!("could not read the live secrets status");
        };
        assert_eq!(status["activeKeyId"], initial);
        assert_eq!(status["recoveryKit"]["ready"], ready);
    };
    std::fs::write(root.path().join("new.key"), "ab".repeat(32)).unwrap();
    let src = crate::reload::Sources::default();
    // Let the first sync persist the marker. Fail the post-rename sync,
    // then vary whether the rollback can sync the restored inventory.
    for (fail_on, ready) in [(2..3, true), (2..4, false)] {
        let probe = SyncProbe::new(&data, false);
        probe.fail_on(fail_on);
        assert!(src.publish(&st).is_err());
        assert_eq!(probe.calls(), 3);
        drop(probe);
        let out = root.path().join(if ready { "restored" } else { "blocked" });
        assert_eq!(recovery_kit(&data, &out).is_ok(), ready);
        assert_eq!(out.exists(), ready);
        check_status(ready).await;
    }
    assert!(rotate(State(st.clone()), None).await.is_ok());
    check_status(true).await;
    let out = root.path().join("repaired");
    recovery_kit(&data, &out).unwrap();
    let kit: Value = serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap();
    assert_eq!(kit["activeKeyId"], initial);
}

#[cfg(all(feature = "backup", unix))]
#[tokio::test]
async fn interrupted_inventory_stays_private_until_generation_publication() {
    let (root, data, source) = offline_fixture();
    let mut state =
        AppState::new(&data, Default::default(), std::time::Duration::from_secs(1)).unwrap();
    state.settings.server.sealing = Sealing::start(Some(&source), &data).unwrap();
    crate::settings::server::start(&mut state, None, &Default::default()).unwrap();
    record_inventory(&state).unwrap();
    let st = Arc::new(state);
    let live = &st.settings.server.sealing;
    let old = live.ids();
    let initial = st.generation.load_full();
    std::fs::write(root.path().join("new.key"), "ab".repeat(32)).unwrap();
    let next = live.stage_reload(&data).unwrap();
    let out = root.path().join("kit");
    let marker = data.join("secrets-recovery.lock");
    // Dropping the exclusive lock models process exit after durable rename
    // and before ring publication. Retry the exact same candidate as well.
    for _ in 0..2 {
        let pending = recovery::stage_inventory(&st, &next, None).unwrap();
        assert_eq!(std::fs::metadata(&marker).unwrap().len(), 1);
        drop(pending);
        assert_eq!(live.ids(), old);
        assert!(Arc::ptr_eq(&initial, &st.generation.load()));
        assert!(
            recovery_kit(&data, &out)
                .unwrap_err()
                .to_string()
                .contains("incomplete")
        );
        assert!(!out.exists());
    }
    let src = crate::reload::Sources::default();
    assert_eq!(src.publish(&st).unwrap(), 1);
    assert_eq!(live.ids(), next.ids());
    assert_eq!(std::fs::metadata(&marker).unwrap().len(), 0);
    recovery_kit(&data, &out).unwrap();
    let kit: Value = serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap();
    assert_eq!(kit["activeKeyId"], next.ids()[0]);
}

#[cfg(all(feature = "backup", unix))]
#[tokio::test]
async fn failed_completion_sync_blocks_exports_until_retry() {
    let (root, data, source) = offline_fixture();
    let mut state =
        AppState::new(&data, Default::default(), std::time::Duration::from_secs(1)).unwrap();
    state.settings.server.sealing = Sealing::start(Some(&source), &data).unwrap();
    let pending = recovery::stage_inventory(&state, &state.settings.server.sealing, None).unwrap();
    let probe = SyncProbe::new(&data, true);
    assert!(pending.complete(&state).is_err());
    assert!(state.settings.server.sealing.inventory_incomplete());
    let out = root.path().join("kit");
    assert!(recovery_kit(&data, &out).is_err());
    assert!(!out.exists());
    probe.allow();
    record_inventory(&state).unwrap();
    assert!(!state.settings.server.sealing.inventory_incomplete());
    recovery_kit(&data, &out).unwrap();
}
