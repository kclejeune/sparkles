use super::*;
use crate::fixture::{self, Flaky};
use crate::layout;
use crate::{BlobRef, CheckLevel, VerifyLevel};
use object_store::{ObjectStoreExt, PutPayload};
use sparkles_core::store::StoreOptions;
use std::cell::Cell;
use std::sync::atomic::Ordering::SeqCst;

thread_local! {
    /// `swap_dir`'s second rename fails on this thread
    pub(super) static FAIL_SECOND_RENAME: Cell<bool> = const { Cell::new(false) };
    static FAIL_PUBLICATION: Cell<Option<&'static str>> = const { Cell::new(None) };
}

pub(super) fn publication_step(step: &str) -> std::io::Result<()> {
    if FAIL_PUBLICATION.get() == Some(step) {
        FAIL_PUBLICATION.set(None);
        return Err(std::io::Error::other(format!(
            "publication failure at {step}"
        )));
    }
    Ok(())
}

#[tokio::test]
async fn publication_failure_cleans_only_the_unpublished_child() {
    let (dir, repo, _) = setup().await;
    let volume = dir.path().join("volume");
    let sibling = volume.join("lost+found");
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::write(sibling.join("keep"), "unrelated").unwrap();
    repo.create_run(
        vec![],
        Some(dir.path()),
        &crate::CreateOptions {
            name: "whole".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for step in ["rename", "sync"] {
        let target = volume.join("catalog");
        FAIL_PUBLICATION.set(Some(step));
        let err = repo
            .restore_run("whole", &target, &Default::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains(step), "{err}");
        assert_eq!(FAIL_PUBLICATION.get(), None);
        assert_eq!(target.exists(), step == "sync");
        assert!(entries(&volume).iter().all(|p| !p.starts_with(".restore-")));

        let stage = volume.join(".database-stage");
        let database = volume.join("database");
        repo.restore("b1", &stage, &Default::default())
            .await
            .unwrap();
        FAIL_PUBLICATION.set(Some(step));
        let err = swap_dir(&database, &stage, false).unwrap_err();
        assert!(err.to_string().contains(step), "{err}");
        assert_eq!(FAIL_PUBLICATION.get(), None);
        assert_eq!(stage.exists(), step == "rename");
        assert_eq!(database.exists(), step == "sync");
        if step == "rename" {
            // The standalone stage belongs to the caller, as in the CLI.
            remove_dir(&stage);
            assert_eq!(entries(&volume), ["lost+found"]);
        }
    }
    assert!(volume.join("catalog/config.json").is_file());
    assert_eq!(
        nquads(&volume.join("database")),
        nquads(&dir.path().join("src"))
    );
    assert_eq!(
        std::fs::read_to_string(sibling.join("keep")).unwrap(),
        "unrelated"
    );
    assert_eq!(entries(&volume), ["catalog", "database", "lost+found"]);
}

/// A repository holding backup `b1` of the acceptance database (head 3, one quad).
async fn setup() -> (tempfile::TempDir, Repository, Manifest) {
    let dir = tempfile::tempdir().unwrap();
    fixture::make_db(&dir.path().join("src"));
    let repo = fixture::memory_repo().await;
    let m = fixture::put_backup(&repo, &dir.path().join("src"), "b1").await;
    (dir, repo, m)
}

/// A repository holding backup `b1` of the larger database (head 5, 3002 quads,
/// `gen-0002` with multi-piece index files).
async fn setup_big() -> (tempfile::TempDir, Repository, Manifest) {
    let dir = tempfile::tempdir().unwrap();
    fixture::make_big_db(&dir.path().join("src"));
    let repo = fixture::memory_repo().await;
    let m = fixture::put_backup(&repo, &dir.path().join("src"), "b1").await;
    (dir, repo, m)
}

fn nquads(root: &Path) -> String {
    let s = Store::open(root, StoreOptions::default()).unwrap();
    let mut out = Vec::new();
    s.dump_nquads(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// The entries of a directory, sorted.
/// The names in `dir`, without the migration lock that a swap on Windows leaves there.
fn entries(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| !n.starts_with(".migrate.lock-"))
        .collect();
    v.sort();
    v
}

/// The id of the last blob of the file `path` of `m`.
fn blob_of(m: &Manifest, path: &str) -> String {
    m.files
        .iter()
        .find(|f| f.path == path)
        .unwrap()
        .blobs
        .last()
        .unwrap()
        .id
        .clone()
}

#[tokio::test]
async fn a_restore_reproduces_the_backed_up_database() {
    let (dir, repo, m) = setup_big().await;
    assert_eq!((m.commit.seq, m.commit.quads), (5, 3002));
    assert!(m.files.iter().any(|f| f.path == "gen-0002/stats.bin"));
    // the vocabulary spans several pieces
    let vocab = m
        .files
        .iter()
        .find(|f| f.path == "gen-0002/vocab.dat")
        .unwrap();
    assert!(vocab.blobs.len() > 1, "{vocab:?}");
    let tmp = dir.path().join("restored");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let o = RestoreOptions {
        ctl: Ctl {
            progress: Some(Arc::new(move |f, msg: &str| {
                s2.lock().unwrap().push((f, msg.to_string()))
            })),
            ..Default::default()
        },
        ..Default::default()
    };
    let r = repo.restore("b1", &tmp, &o).await.unwrap();
    assert_eq!(r.identity, "kept");
    assert_eq!(r.dataset_id, m.dataset.id);
    assert_eq!(r.forked_from, None);
    assert_eq!(r.backup.name, "b1");
    assert_eq!(r.backup.commit.seq, 5);
    assert_eq!(r.check.as_ref().unwrap()["mode"], "quick");
    assert_ne!(r.check.as_ref().unwrap()["status"], "error");
    {
        let progress = seen.lock().unwrap();
        assert!(progress.iter().any(|(_, m)| m.starts_with("downloading")));
        assert_eq!(progress.last().unwrap().0, 1.0);
        assert!(progress.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    // byte-identical files, and the recorded provenance
    let src = dir.path().join("src");
    for p in [
        "commits.bin",
        "CURRENT",
        "gen-0002/wal.log",
        "gen-0002/spo.dat",
    ] {
        assert_eq!(
            std::fs::read(tmp.join(p)).unwrap(),
            std::fs::read(src.join(p)).unwrap(),
            "{p}"
        );
    }
    let rec: RestoreRecord =
        serde_json::from_slice(&std::fs::read(tmp.join("restore.json")).unwrap()).unwrap();
    assert_eq!(rec.backup, "b1");
    assert_eq!(rec.repository.id, repo.id());
    assert_eq!(rec.repository.name, "local");
    assert_eq!(
        (
            rec.source.dataset_id,
            rec.source.seq,
            rec.source.name.as_str()
        ),
        (m.dataset.id, 5, "ds")
    );
    assert_eq!(rec.identity, "kept");

    // the restored database opens at the backed-up commit
    let s = Store::open(&tmp, StoreOptions::default()).unwrap();
    assert_eq!(s.head_commit().seq, 5);
    assert_eq!(s.dataset_id(), m.dataset.id);
    drop(s);
    let dump = nquads(&tmp);
    assert_eq!(dump, nquads(&src));
    assert!(dump.contains("<urn:c>") && !dump.contains("<urn:a>"));

    // the shared lock is released
    assert!(repo.locks().await.unwrap().is_empty());
}

#[tokio::test]
async fn check_levels() {
    let (dir, repo, _) = setup().await;
    for (level, mode) in [(CheckLevel::Full, Some("full")), (CheckLevel::None, None)] {
        let tmp = dir.path().join(format!("r-{}", mode.unwrap_or("none")));
        let o = RestoreOptions {
            check: level,
            ..Default::default()
        };
        let r = repo.restore("b1", &tmp, &o).await.unwrap();
        assert_eq!(r.check.as_ref().map(|c| c["mode"].as_str().unwrap()), mode);
    }
}

#[tokio::test]
async fn unsupported_dataset_metadata_is_refused_even_without_integrity_checks() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    fixture::make_db(&source);
    let repo = fixture::memory_repo().await;
    let original = std::fs::read(source.join("dataset.json")).unwrap();
    for (field, value) in [
        ("format", sparkles_core::commit::DATASET_FORMAT + 1),
        ("minimumReader", sparkles_core::commit::DATASET_READER + 1),
    ] {
        let mut capture = crate::Source::from_closed_dir(&source).unwrap();
        let mut metadata: serde_json::Value = serde_json::from_slice(&original).unwrap();
        metadata[field] = value.into();
        let bytes = serde_json::to_vec(&metadata).unwrap();
        let file = capture
            .files
            .iter_mut()
            .find(|f| f.path == "dataset.json")
            .unwrap();
        file.len = bytes.len() as u64;
        file.src = sparkles_core::store::FileSource::Bytes(bytes.into());
        repo.create(
            capture,
            &crate::CreateOptions {
                name: field.into(),
                dataset_name: "ds".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for identity in [Identity::New, Identity::Keep] {
            let destination = dir.path().join(format!("{field}-{identity:?}"));
            let error = repo
                .restore(
                    field,
                    &destination,
                    &RestoreOptions {
                        check: CheckLevel::None,
                        identity,
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err();
            assert!(
                error
                    .message()
                    .contains("written by a newer release: open it with that release"),
                "{error}"
            );
            assert!(!destination.exists());
            assert_eq!(
                std::fs::read(source.join("dataset.json")).unwrap(),
                original
            );
        }
    }
    assert!(repo.locks().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_corrupt_blob_fails_the_restore_and_leaves_nothing() {
    let (dir, repo, m) = setup_big().await;
    let id = blob_of(&m, "gen-0002/spo.dat");
    fixture::tamper_blob(&repo, &id, |b| {
        let last = b.len() - 1;
        b[last] ^= 1;
    })
    .await;
    let parent = dir.path().join("databases");
    std::fs::create_dir(&parent).unwrap();
    let tmp = parent.join(".restore-x-1");
    let e = repo
        .restore("b1", &tmp, &RestoreOptions::default())
        .await
        .unwrap_err();
    assert!(
        e.message().contains(&format!(
            "checksum mismatch in blob {id} (gen-0002/spo.dat)"
        )),
        "{e}"
    );
    assert_eq!(e.body()["blob"], id.as_str());
    assert!(entries(&parent).is_empty());
    assert!(repo.locks().await.unwrap().is_empty());

    // verification at the restore level reports it
    let v = repo
        .verify_restore(
            "b1",
            &VerifyOptions {
                tmp_dir: Some(parent.clone()),
                level: VerifyLevel::Restore,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(v.status, VerifyStatus::Error);
    assert_eq!(v.corrupt, std::slice::from_ref(&id));
    assert!(entries(&parent).is_empty());

    // a missing blob
    repo.store.delete(&layout::blob_key(&id)).await.unwrap();
    let e = repo
        .restore("b1", &tmp, &RestoreOptions::default())
        .await
        .unwrap_err();
    assert!(e.message().contains(&format!("missing blob {id}")), "{e}");
    let v = repo
        .verify_restore(
            "b1",
            &VerifyOptions {
                tmp_dir: Some(parent.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!((v.missing, v.corrupt), (vec![id], vec![]));
    assert!(entries(&parent).is_empty());
}

#[tokio::test]
async fn a_blob_that_fails_its_hash_is_fetched_again_twice() {
    let (dir, repo, m) = setup_big().await;
    let flaky = Arc::new(Flaky::new(repo.store.clone()));
    let id = blob_of(&m, "gen-0002/spo.dat");
    *flaky.target.lock().unwrap() = Some(layout::blob_key(&id));
    let repo = fixture::repo_with(flaky.clone(), |_| {}).await;
    let blobs: usize = m.files.iter().map(|f| f.blobs.len()).sum();

    // two bad reads: the third succeeds
    flaky.corrupt.store(2, SeqCst);
    flaky.gets.store(0, SeqCst);
    repo.restore("b1", &dir.path().join("a"), &RestoreOptions::default())
        .await
        .unwrap();
    // the manifest, every blob once, and two retries
    assert_eq!(flaky.gets.load(SeqCst), 1 + blobs + 2);

    // three bad reads fail
    flaky.corrupt.store(3, SeqCst);
    let e = repo
        .restore("b1", &dir.path().join("b"), &RestoreOptions::default())
        .await
        .unwrap_err();
    assert!(e.message().contains("checksum mismatch"), "{e}");
    assert!(!dir.path().join("b").exists());
}

/// Add all closed history path shapes, reusing a genuine fixture blob. These
/// download-only controls test staging, before history document authentication.
fn nested_history_manifest(mut manifest: Manifest) -> (Manifest, Vec<String>) {
    let lineage = "00000000-0000-0000-0000-000000000001";
    let paths = vec![
        format!("evidence-history/{lineage}/coverage.json"),
        format!(
            "evidence-history/{lineage}/generations/{}.json",
            "ab".repeat(32)
        ),
        "evidence-history/origin.json".into(),
    ];
    let entry = manifest
        .files
        .iter()
        .find(|file| file.path == "CURRENT")
        .unwrap()
        .clone();
    for path in &paths {
        assert!(layout::configuration_history_path(path));
        manifest.files.push(crate::FileEntry {
            path: path.clone(),
            ..entry.clone()
        });
    }
    (manifest, paths)
}

#[tokio::test]
async fn nested_history_download_stages_plain_parents_and_syncs() {
    let (dir, repo, manifest) = setup().await;
    let (manifest, paths) = nested_history_manifest(manifest);
    let target = dir.path().join("staged");
    std::fs::create_dir(&target).unwrap();
    repo.download(
        &manifest,
        &target,
        &Ctl::default(),
        &Reader::default(),
        &LockGuard::none(),
        reserve_restore_space(
            &target,
            manifest::logical_size(&manifest),
            0,
            "test restore",
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let expected = std::fs::read(dir.path().join("src/CURRENT")).unwrap();
    for path in paths {
        assert_eq!(std::fs::read(target.join(&path)).unwrap(), expected);
        let mut parent = target.join(&path);
        while parent.pop() && parent != target {
            assert!(std::fs::symlink_metadata(&parent).unwrap().is_dir());
        }
    }
    // The production restore uses this same bottom-up recursion before returning
    // a publishable directory. Newly staged history participates in that tree.
    sync_tree(&target).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn nested_history_download_refuses_parent_aliases_and_existing_leaves() {
    use std::os::unix::fs::symlink;

    let (dir, repo, manifest) = setup().await;
    let (manifest, paths) = nested_history_manifest(manifest);
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let sentinel = outside.join("sentinel");
    std::fs::write(&sentinel, b"unchanged").unwrap();
    let lineage = "evidence-history/00000000-0000-0000-0000-000000000001";
    for (index, parent) in [
        "evidence-history".to_string(),
        lineage.to_string(),
        format!("{lineage}/generations"),
    ]
    .iter()
    .enumerate()
    {
        for alias in [true, false] {
            let target = dir.path().join(format!("parent-{index}-{alias}"));
            std::fs::create_dir(&target).unwrap();
            let blocked = target.join(parent);
            std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
            if alias {
                symlink(&outside, &blocked).unwrap();
            } else {
                std::fs::write(&blocked, b"parent file").unwrap();
            }
            let error: BackupError = repo
                .download(
                    &manifest,
                    &target,
                    &Ctl::default(),
                    &Reader::default(),
                    &LockGuard::none(),
                    reserve_restore_space(
                        &target,
                        manifest::logical_size(&manifest),
                        0,
                        "test restore",
                    )
                    .unwrap(),
                )
                .await
                .unwrap_err()
                .into();
            assert_eq!(error.code(), Code::InvalidBackup, "{parent}: {error}");
            assert_eq!(entries(&outside), ["sentinel"]);
            assert_eq!(std::fs::read(&sentinel).unwrap(), b"unchanged");
        }
    }
    let target = dir.path().join("leaf");
    std::fs::create_dir(&target).unwrap();
    let leaf = sparkles_core::store::definitions::stage_file(&target, &paths[0]).unwrap();
    symlink(&sentinel, &leaf).unwrap();
    assert!(
        repo.download(
            &manifest,
            &target,
            &Ctl::default(),
            &Reader::default(),
            &LockGuard::none(),
            reserve_restore_space(
                &target,
                manifest::logical_size(&manifest),
                0,
                "test restore"
            )
            .unwrap(),
        )
        .await
        .is_err()
    );
    assert!(std::fs::symlink_metadata(&leaf).unwrap().is_symlink());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"unchanged");
}

#[tokio::test]
async fn hostile_manifests_are_refused_before_anything_is_written() {
    let (dir, repo, good) = setup().await;
    let parent = dir.path().join("out");
    std::fs::create_dir(&parent).unwrap();
    let tmp = parent.join("t");
    let attempt = |m: Manifest| {
        let (repo, tmp) = (&repo, tmp.clone());
        async move {
            let m = Manifest {
                name: "evil".into(),
                ..m
            };
            fixture::put_manifest(repo, &m).await;
            repo.restore("evil", &tmp, &RestoreOptions::default())
                .await
                .unwrap_err()
        }
    };
    let i = good
        .files
        .iter()
        .position(|f| f.path == "gen-0001/spo.dat")
        .unwrap();
    for (path, field) in [
        ("../x", format!("files[{i}].path")),
        ("gen-0001/../../x", format!("files[{i}].path")),
        ("/etc/passwd", format!("files[{i}].path")),
        (
            "evidence-history/../managed.json",
            format!("files[{i}].path"),
        ),
        (
            "evidence-history/00000000-0000-0000-0000-000000000001/other.json",
            format!("files[{i}].path"),
        ),
        ("CURRENT", format!("files[{}].path", i.max(1))),
    ] {
        let mut m = good.clone();
        m.files[i].path = path.into();
        let e = attempt(m).await;
        assert_eq!(e.code(), Code::InvalidBackup, "{path}: {e}");
        if path != "CURRENT" {
            assert_eq!(e.body()["field"], field.as_str(), "{path}");
        }
    }
    let mut m = good.clone();
    m.files[i].size += 1;
    assert_eq!(
        attempt(m).await.body()["field"],
        format!("files[{i}].size").as_str()
    );
    let mut m = good.clone();
    m.files[i].blobs[0].id = "ABC".into();
    assert_eq!(
        attempt(m).await.body()["field"],
        format!("files[{i}].blobs[0].id").as_str()
    );

    // CURRENT naming another generation: found after the download
    let mut m = good.clone();
    let e = crate::blob::encode(b"gen-0002", false);
    repo.store
        .put(&layout::blob_key(&e.id), PutPayload::from(e.bytes.clone()))
        .await
        .unwrap();
    let c = m.files.iter_mut().find(|f| f.path == "CURRENT").unwrap();
    c.size = 8;
    c.sha256 = e.id.clone();
    c.blobs = vec![BlobRef {
        id: e.id.clone(),
        size: 8,
    }];
    let e = attempt(m).await;
    assert_eq!(e.body()["field"], "CURRENT", "{e}");

    // a file whose blobs do not hash to its recorded sha256
    let mut m = good.clone();
    m.files[i].sha256 = "0".repeat(64);
    assert_eq!(
        attempt(m).await.body()["field"],
        format!("files[{i}].sha256").as_str()
    );

    // a manifest over 16 MiB is refused unread
    repo.store
        .put(
            &layout::manifest_key("big"),
            PutPayload::from(vec![b' '; 20 << 20]),
        )
        .await
        .unwrap();
    let e = repo
        .restore("big", &tmp, &RestoreOptions::default())
        .await
        .unwrap_err();
    assert_eq!(
        (e.code(), e.body()["field"].clone()),
        (Code::InvalidBackup, "manifest".into())
    );

    // nothing was created outside, and the temporary directory is gone
    assert!(entries(&parent).is_empty());
    assert!(!dir.path().join("x").exists());
}

#[tokio::test]
async fn a_newer_index_format_is_refused() {
    let (dir, repo, mut m) = setup().await;
    m.index_format = sparkles_core::formats::INDEX.reads.last().unwrap() + 1;
    fixture::put_manifest(&repo, &m).await;
    let e = repo
        .restore("b1", &dir.path().join("t"), &RestoreOptions::default())
        .await
        .unwrap_err();
    assert_eq!((e.code(), e.http_status()), (Code::IncompatibleFormat, 422));
    assert!(!dir.path().join("t").exists());
}

#[tokio::test]
async fn unknown_backups_existing_targets_and_disk_space() {
    let (dir, repo, m) = setup().await;
    let e = repo
        .restore("nope", &dir.path().join("t"), &RestoreOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::NoSuchBackup);
    assert!(!dir.path().join("t").exists());

    // an existing directory is refused and left alone
    let existing = dir.path().join("existing");
    std::fs::create_dir(&existing).unwrap();
    std::fs::write(existing.join("keep"), b"x").unwrap();
    let e = repo
        .restore("b1", &existing, &RestoreOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::InvalidRequest);
    assert_eq!(e.message(), "the restore directory already exists");
    // the path is for the log only
    let root = dir.path().display().to_string();
    let private = |e: &BackupError| {
        assert!(!e.body().to_string().contains(&root), "{}", e.body());
        assert!(e.to_string().contains(&root), "{e}");
    };
    private(&e);
    assert_eq!(entries(&existing), ["keep"]);

    // a backup larger than the free disk space
    let mut big = fixture::repo_with(repo.store.clone(), |_| {}).await;
    big.marker.piece_bytes = u64::MAX;
    let mut huge = m.clone();
    huge.name = "huge".into();
    huge.files[0].size = 1 << 60;
    huge.files[0].blobs = vec![BlobRef {
        id: "0".repeat(64),
        size: 1 << 60,
    }];
    fixture::put_manifest(&big, &huge).await;
    let e = big
        .restore("huge", &dir.path().join("t"), &RestoreOptions::default())
        .await
        .unwrap_err();
    assert_eq!(
        (e.code(), e.http_status()),
        (Code::InsufficientStorage, 507)
    );
    private(&e);
    assert!(!dir.path().join("t").exists());

    // a backup that fits, but would leave less than the store's disk reserve free
    let o = RestoreOptions {
        store_opts: StoreOptions {
            min_free_disk_bytes: Some(u64::MAX / 2),
            ..Default::default()
        },
        ..Default::default()
    };
    let e = repo
        .restore("b1", &dir.path().join("t"), &o)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::InsufficientStorage);
    assert!(e.message().contains("--min-free-disk-mb"), "{e}");
    private(&e);
    assert!(!dir.path().join("t").exists());
}

#[tokio::test]
async fn cancellation_removes_the_directory() {
    let (dir, repo, _) = setup().await;
    let ctl = Ctl::default();
    let cancel = ctl.cancel.clone();
    let o = RestoreOptions {
        ctl: Ctl {
            progress: Some(Arc::new(move |_, msg: &str| {
                if msg.starts_with("downloading") {
                    cancel.store(true, SeqCst);
                }
            })),
            ..ctl
        },
        ..Default::default()
    };
    let e = repo
        .restore("b1", &dir.path().join("t"), &o)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::Cancelled);
    assert!(!dir.path().join("t").exists());
    assert!(repo.locks().await.unwrap().is_empty());
}

fn opts(identity: Identity, in_use: bool, in_place_head: Option<u64>) -> RestoreOptions {
    RestoreOptions {
        identity,
        id_in_use: Arc::new(move |_| in_use),
        in_place_head,
        ..Default::default()
    }
}

#[tokio::test]
async fn the_identity_rule() {
    let (_dir, _repo, m) = setup().await;
    let rule = |i, used, head| identity_rule(&m, &opts(i, used, head));
    // auto keeps the id only when no dataset has it (in place: the replaced one counts)
    assert!(rule(Identity::Auto, false, None).unwrap());
    assert!(!rule(Identity::Auto, true, None).unwrap());
    assert!(!rule(Identity::Auto, true, Some(3)).unwrap());
    assert!(!rule(Identity::New, false, None).unwrap());
    // keep: refused when the id is used elsewhere, or in place over a newer head
    assert!(rule(Identity::Keep, false, None).unwrap());
    assert_eq!(
        rule(Identity::Keep, true, None).unwrap_err().code(),
        Code::DuplicateDatasetId
    );
    let e = rule(Identity::Keep, true, Some(6)).unwrap_err();
    assert_eq!((e.code(), e.http_status()), (Code::DuplicateDatasetId, 409));
    assert!(e.message().contains("commits 4 to 6"), "{e}");
    assert!(rule(Identity::Keep, true, Some(3)).unwrap());
}

#[tokio::test]
async fn keep_is_refused_before_downloading() {
    let (dir, repo, _) = setup().await;
    let e = repo
        .restore(
            "b1",
            &dir.path().join("t"),
            &opts(Identity::Keep, true, None),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::DuplicateDatasetId);
    assert!(!dir.path().join("t").exists());
}

#[tokio::test]
async fn a_new_identity_forks_the_lineage() {
    let (dir, repo, m) = setup().await;
    let tmp = dir.path().join("t");
    let r = repo
        .restore("b1", &tmp, &opts(Identity::Auto, true, None))
        .await
        .unwrap();
    assert_eq!(r.identity, "new");
    assert_ne!(r.dataset_id, m.dataset.id);
    assert_eq!(
        r.forked_from,
        Some(ForkedFrom {
            id: m.dataset.id,
            seq: 3
        })
    );
    let s = Store::open(&tmp, StoreOptions::default()).unwrap();
    assert_eq!(s.dataset_id(), r.dataset_id);
    assert_eq!(s.head_commit().seq, 3);
    fixture::upd(&s, "INSERT DATA { <urn:c> <urn:p> 3 }");
    assert_eq!(s.head_commit().seq, 4);
}

#[tokio::test]
async fn read_only_repositories_restore_without_locks() {
    let (dir, repo, _) = setup().await;
    let ro = fixture::repo_with(repo.store.clone(), |c| c.readonly = true).await;
    // a lock would be refused: a fresh exclusive lock is planted
    let plant = serde_json::json!({"kind": "exclusive", "operation": "gc", "created": "x",
        "holder": {"host": "h", "pid": 1, "server": "", "version": "0"}});
    repo.store
        .put(
            &layout::lock_key("x"),
            PutPayload::from(serde_json::to_vec(&plant).unwrap()),
        )
        .await
        .unwrap();
    ro.restore("b1", &dir.path().join("t"), &RestoreOptions::default())
        .await
        .unwrap();
    assert_eq!(repo.locks().await.unwrap().len(), 1);
}

#[tokio::test]
async fn verify_at_the_restore_level() {
    let (dir, repo, _) = setup().await;
    let o = VerifyOptions {
        level: VerifyLevel::Restore,
        tmp_dir: Some(dir.path().join("tmp")),
        ..Default::default()
    };
    let v = repo.verify_restore("b1", &o).await.unwrap();
    assert_eq!(v.status, VerifyStatus::Ok, "{v:#?}");
    let check = v.check.unwrap();
    assert_eq!(check["mode"], "full");
    assert_eq!(check["status"], "ok", "{check:#}");
    // the report does not name the server's directory
    assert_eq!(check["root"], ".");
    assert!(v.missing.is_empty() && v.corrupt.is_empty());
    assert!(entries(&dir.path().join("tmp")).is_empty());
    assert_eq!(
        repo.verify_restore("nope", &o).await.unwrap_err().code(),
        Code::NoSuchBackup
    );
}

/// A relative destination named like a word of the report changes no word of it. The
/// restore runs in a child process, whose working directory holds the destination.
#[tokio::test]
async fn a_relative_destination_leaves_the_check_report_intact() {
    const CHILD: &str = "SPARKLES_RELATIVE_RESTORE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let cwd = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("a_relative_destination_leaves_the_check_report_intact")
            .current_dir(cwd.path())
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        // the child did restore
        assert!(cwd.path().join("ok/CURRENT").is_file());
        return;
    }
    let (_dir, repo, _) = setup().await;
    let r = repo
        .restore("b1", Path::new("ok"), &RestoreOptions::default())
        .await
        .unwrap();
    let check = r.check.unwrap();
    assert_eq!(check["root"], ".");
    assert_eq!(check["status"], "ok", "{check:#}");
    for c in check["checks"].as_array().unwrap() {
        assert_eq!(c["status"], "ok", "{c:#}");
    }
}

#[test]
fn hiding_the_directory_changes_only_paths_and_diagnostics() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("ok");
    fixture::make_db(&dir);
    let mut report = sparkles_core::check::check(&dir, &CheckOptions { quick: true }).unwrap();
    let name = report.checks[0].name.clone();
    let text = |d: &str| format!("the token is ok, {d}/CURRENT is not");
    let full = text(&dir.display().to_string());
    report.checks[0].summary = full.clone();
    report.checks[0].issues = vec![sparkles_core::check::Issue {
        status: Status::Warning,
        message: full.clone(),
        file: Some(dir.join("CURRENT").display().to_string()),
        offset: None,
        block: None,
        row: None,
        seq: None,
        id: Some("ok".into()),
    }];
    hide_dir(&mut report, &dir);
    assert_eq!(report.root, Path::new("."));
    let c = &report.checks[0];
    assert_eq!((&c.name, &c.summary), (&name, &text(".")));
    assert_eq!(c.issues[0].message, text("."));
    let file = c.issues[0].file.as_deref().unwrap();
    assert_eq!(Path::new(file), Path::new(".").join("CURRENT"));
    assert_eq!(c.issues[0].id.as_deref(), Some("ok"));
}

#[tokio::test]
async fn verify_at_the_restore_level_through_verify() {
    let (dir, repo, _) = setup().await;
    let o = VerifyOptions {
        level: VerifyLevel::Restore,
        tmp_dir: Some(dir.path().join("tmp")),
        ..Default::default()
    };
    let v = repo.verify(&["b1".to_string()], &o).await.unwrap();
    assert_eq!(
        (v.level, v.status),
        (VerifyLevel::Restore, VerifyStatus::Ok)
    );
    assert_eq!(v.backups[0].check.as_ref().unwrap()["status"], "ok");
    assert!(entries(&dir.path().join("tmp")).is_empty());
}

#[tokio::test]
async fn verify_reports_a_backup_that_does_not_restore_to_its_commit() {
    let (dir, repo, mut m) = setup().await;
    m.commit.quads += 1;
    fixture::put_manifest(&repo, &m).await;
    let o = VerifyOptions {
        tmp_dir: Some(dir.path().join("tmp")),
        ..Default::default()
    };
    let v = repo.verify_restore("b1", &o).await.unwrap();
    assert_eq!(v.status, VerifyStatus::Error);
    assert_eq!(v.check.unwrap()["code"], "restore-mismatch");
    assert!(entries(&dir.path().join("tmp")).is_empty());
}

// ------------------------------------------------------------------ swap_dir ------

fn db_with(dir: &Path, name: &str, marker: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::create_dir(&p).unwrap();
    std::fs::write(p.join("marker"), marker).unwrap();
    p
}

#[test]
fn swap_dir_replaces_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let target = db_with(dir.path(), "db", "old");
    let restored = db_with(dir.path(), "db.restore-1", "new");
    swap_dir(&target, &restored, false).unwrap();
    assert_eq!(
        std::fs::read_to_string(target.join("marker")).unwrap(),
        "new"
    );
    assert_eq!(entries(dir.path()), ["db"]);

    // kept on request
    let restored = db_with(dir.path(), "db.restore-2", "newer");
    swap_dir(&target, &restored, true).unwrap();
    assert_eq!(
        entries(dir.path()),
        [
            "db".to_string(),
            format!("db.replaced-{}", std::process::id())
        ]
    );
    let kept = dir
        .path()
        .join(format!("db.replaced-{}", std::process::id()));
    assert_eq!(std::fs::read_to_string(kept.join("marker")).unwrap(), "new");
    // a leftover replaced directory is not overwritten
    let restored = db_with(dir.path(), "db.restore-3", "x");
    assert_eq!(
        swap_dir(&target, &restored, false).unwrap_err().code(),
        Code::DatasetExists
    );
    std::fs::remove_dir_all(&kept).unwrap();

    // a missing target is a plain rename
    let fresh = dir.path().join("fresh");
    swap_dir(&fresh, &restored, false).unwrap();
    assert_eq!(std::fs::read_to_string(fresh.join("marker")).unwrap(), "x");
}

#[test]
fn swap_dir_refuses_a_target_with_a_pending_migration() {
    for present in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("db");
        if present {
            db_with(dir.path(), "db", "original");
        }
        let work = db_with(dir.path(), ".migrate-db", "checked copy");
        std::fs::write(work.join(".migrate-checked"), "remove-old").unwrap();
        let restored = db_with(dir.path(), "db.restore-1", "backup");
        let e = swap_dir(&target, &restored, false).unwrap_err();
        assert_eq!(e.code(), Code::DatasetBusy);
        assert!(e.message().contains("sparkles migrate"), "{e}");
        // the directories are the private cause, for the log
        assert!(e.to_string().contains(".migrate-db"), "{e}");
        for text in [e.message().to_string(), e.public().to_string()] {
            assert!(!text.contains(".migrate-db"), "{text}");
            assert!(!text.contains(dir.path().to_str().unwrap()), "{text}");
        }
        assert_eq!(target.exists(), present);
        if present {
            assert_eq!(
                std::fs::read_to_string(target.join("marker")).unwrap(),
                "original"
            );
            assert!(!target.join("sparkles.lock").exists());
        }
        assert_eq!(
            std::fs::read_to_string(work.join("marker")).unwrap(),
            "checked copy"
        );
        assert_eq!(
            std::fs::read_to_string(restored.join("marker")).unwrap(),
            "backup"
        );
    }
}

/// Windows cannot rename a directory whose lock file is open, so its swap must have closed
/// the lock by the first rename, while other systems hold it across both renames.
#[test]
fn swap_dir_releases_the_lock_before_renaming_only_when_asked() {
    for release in [true, cfg!(windows)] {
        let dir = tempfile::tempdir().unwrap();
        let target = db_with(dir.path(), "db", "old");
        let restored = db_with(dir.path(), "db.restore-1", "new");
        let free = std::rc::Rc::new(std::cell::Cell::new(None));
        let (seen, locked) = (free.clone(), target.clone());
        BEFORE_FIRST_RENAME.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                seen.set(Some(lock_database(&locked).is_ok()));
            }));
        });
        swap_dir_with(&target, &restored, false, release).unwrap();
        assert_eq!(free.get(), Some(release));
        assert_eq!(
            std::fs::read_to_string(target.join("marker")).unwrap(),
            "new"
        );
        assert_eq!(entries(dir.path()), ["db"]);
    }
}

/// A migration releases the database's lock before it renames, so a pending check cannot
/// exclude one that starts once the swap has released that lock too.
#[test]
fn swap_dir_excludes_a_migration_between_the_unlock_and_the_rename() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("db");
    fixture::make_db(&target);
    let restored = db_with(dir.path(), "db.restore-1", "new");
    let outcome = std::rc::Rc::new(std::cell::RefCell::new(None));
    let (slot, root) = (outcome.clone(), target.clone());
    BEFORE_FIRST_RENAME.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            // the database's own lock is free, so only the migration lock can refuse
            drop(lock_database(&root).unwrap());
            *slot.borrow_mut() = Some(sparkles_core::migrate::migrate(&root, false).map(drop));
        }));
    });
    swap_dir_with(&target, &restored, false, true).unwrap();
    assert!(matches!(
        outcome.take(),
        Some(Err(sparkles_core::Error::Locked { .. }))
    ));
    assert_eq!(
        std::fs::read_to_string(target.join("marker")).unwrap(),
        "new"
    );
    assert_eq!(entries(dir.path()), ["db"]);
    // the swap released the migration lock
    drop(sparkles_core::migrate::exclude(&target).unwrap());

    // and a migration that is already running refuses the swap
    let restored = db_with(dir.path(), "db.restore-2", "newer");
    let migration = sparkles_core::migrate::exclude(&target).unwrap();
    let e = swap_dir_with(&target, &restored, false, true).unwrap_err();
    assert_eq!(e.code(), Code::DatasetBusy);
    drop(migration);
    assert_eq!(
        std::fs::read_to_string(target.join("marker")).unwrap(),
        "new"
    );
    assert_eq!(entries(dir.path()), ["db", "db.restore-2"]);
}

/// A process that opens the database after the swap released the lock keeps it.
#[cfg(windows)]
#[test]
fn swap_dir_refuses_a_database_opened_before_the_first_rename() {
    let dir = tempfile::tempdir().unwrap();
    let target = db_with(dir.path(), "db", "old");
    let restored = db_with(dir.path(), "db.restore-1", "new");
    let held = std::rc::Rc::new(std::cell::RefCell::new(None));
    let (slot, locked) = (held.clone(), target.clone());
    BEFORE_FIRST_RENAME.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            *slot.borrow_mut() = Some(lock_database(&locked).unwrap());
        }));
    });
    let e = swap_dir(&target, &restored, false).unwrap_err();
    assert_eq!(e.code(), Code::DatasetBusy);
    assert_eq!(
        std::fs::read_to_string(target.join("marker")).unwrap(),
        "old"
    );
    assert_eq!(entries(dir.path()), ["db", "db.restore-1"]);
    drop(held);
}

#[test]
fn swap_dir_refuses_an_open_database() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("db");
    let s = Store::open(&target, StoreOptions::default()).unwrap();
    let restored = db_with(dir.path(), "db.restore-1", "new");
    let e = swap_dir(&target, &restored, false).unwrap_err();
    assert_eq!(e.code(), Code::DatasetBusy);
    assert!(e.to_string().contains(target.to_str().unwrap()), "{e}");
    #[cfg(unix)]
    assert!(
        e.to_string()
            .contains(&format!("pid {}", std::process::id())),
        "{e}"
    );
    #[cfg(windows)]
    assert!(!e.to_string().contains("pid "), "{e}");
    for text in [e.message().to_string(), e.public().to_string()] {
        assert!(text.contains("in use by another process"), "{text}");
        assert!(!text.contains("pid"), "{text}");
        assert!(!text.contains(target.to_str().unwrap()), "{text}");
    }
    drop(s);
    assert!(target.join("CURRENT").exists() && restored.exists());
}

#[test]
fn swap_dir_refuses_a_held_lock_without_a_recorded_pid() {
    let dir = tempfile::tempdir().unwrap();
    let target = db_with(dir.path(), "db", "old");
    let restored = db_with(dir.path(), "db.restore-1", "new");
    let _lock = lock_database(&target).unwrap();
    let e = swap_dir(&target, &restored, false).unwrap_err();
    assert_eq!(e.code(), Code::DatasetBusy);
    assert!(!e.to_string().contains("pid "), "{e}");
    assert_eq!(
        std::fs::read_to_string(target.join("marker")).unwrap(),
        "old"
    );
    assert!(restored.exists());
}

#[test]
fn swap_dir_rolls_back_when_the_second_rename_fails() {
    let dir = tempfile::tempdir().unwrap();
    let target = db_with(dir.path(), "db", "old");
    let restored = db_with(dir.path(), "db.restore-1", "new");
    FAIL_SECOND_RENAME.with(|f| f.set(true));
    let e = swap_dir(&target, &restored, false).unwrap_err();
    FAIL_SECOND_RENAME.with(|f| f.set(false));
    assert!(e.message().contains("failpoint"), "{e}");
    assert_eq!(
        std::fs::read_to_string(target.join("marker")).unwrap(),
        "old"
    );
    assert_eq!(entries(dir.path()), ["db", "db.restore-1"]);
    // and the lock was released
    drop(lock_database(&target).unwrap());
    swap_dir(&target, &restored, false).unwrap();
}

// ------------------------------------------------------------- full round trip ------

/// Backups of a live store, taken while another thread commits, restore to exactly
/// their captured commits.
#[tokio::test(flavor = "multi_thread")]
async fn backups_under_concurrent_writes_restore_to_their_commits() {
    restore_under_concurrent_writes().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "quiet-host F05 A5 latency check"]
async fn backup_capture_p99_lock_hold_under_concurrent_writes() {
    let holds = restore_under_concurrent_writes().await;
    // The nearest-rank p99 of the five A5 captures is the maximum.
    let p99 = holds.iter().max().unwrap();
    assert!(*p99 < std::time::Duration::from_millis(5), "{holds:?}");
}

async fn restore_under_concurrent_writes() -> Vec<std::time::Duration> {
    use crate::{CreateOptions, Source};
    use sparkles_core::history::At;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    let store = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
    let repo = fixture::memory_repo().await;
    // Bound the writer to one completed commit ahead of the receiver.
    // It keeps writing across the capture and the transfer of each backup.
    let (sent, commits) = std::sync::mpsc::sync_channel(0);
    let writer = {
        let store = store.clone();
        std::thread::spawn(move || {
            for i in 0..10 {
                fixture::upd(&store, &format!("INSERT DATA {{ <urn:w{i}> <urn:p> {i} }}"));
                sent.send(store.head_commit().seq).unwrap();
            }
        })
    };
    let mut holds = Vec::new();
    let mut names = Vec::new();
    for n in 1..=5 {
        let before = commits.recv().unwrap();
        let name = format!("c{n}");
        let cap = store.backup_capture(&name).unwrap();
        assert!(cap.commit.seq >= before);
        holds.push(cap.lock_hold);
        let o = CreateOptions {
            name: name.clone(),
            dataset_name: "ds".into(),
            ..Default::default()
        };
        repo.create(Source::from(cap), &o).await.unwrap();
        assert!(commits.recv().unwrap() > before);
        names.push(name);
    }
    writer.join().unwrap();

    for name in names {
        let m = repo.manifest(&name).await.unwrap();
        let tmp = dir.path().join(&name);
        let o = RestoreOptions {
            check: CheckLevel::Full,
            ..Default::default()
        };
        let r = repo.restore(&name, &tmp, &o).await.unwrap();
        assert_eq!(r.check.unwrap()["status"], "ok");
        let restored = Store::open(&tmp, StoreOptions::default()).unwrap();
        assert_eq!(restored.head_commit().seq, m.commit.seq);
        assert_eq!(restored.snapshot().len(), m.commit.quads);
        let mut got = Vec::new();
        restored.dump_nquads(&mut got).unwrap();
        let mut want = Vec::new();
        store
            .dump_nquads_at(&At::Commit(m.commit.seq), &mut want)
            .unwrap();
        assert_eq!(got, want, "{name}");
    }
    holds
}

#[tokio::test]
async fn branch_ordinal_reservation_reads_legacy_and_current_manifest_metadata() {
    for next_ordinal in [None, Some(7)] {
        let (dir, repo, mut manifest) = setup().await;
        manifest.dataset.branch = Some(sparkles_core::store::BackupBranch {
            dataset_id: Uuid::new_v4(),
            id: manifest.dataset.id,
            name: "work".into(),
            next_ordinal: 4,
        });
        manifest.dataset.next_ordinal = next_ordinal;
        fixture::put_manifest(&repo, &manifest).await;
        let target = dir.path().join("restore");
        repo.restore("b1", &target, &RestoreOptions::default())
            .await
            .unwrap();
        let store = Store::open(&target, StoreOptions::default()).unwrap();
        let branch = store.create_branch("new", &Default::default()).unwrap();
        assert_eq!(branch.ordinal as u32, next_ordinal.unwrap_or(4));
        assert_ne!(store.dataset_id(), manifest.dataset.id);
    }
}

thread_local! {
    static AFTER_LOCK_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static BEFORE_FIRST_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Runs the hook that [`BEFORE_FIRST_RENAME`] holds, once.
pub(super) fn before_first_rename() {
    let hook = BEFORE_FIRST_RENAME.with(|h| h.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

pub(super) fn after_lock_open() {
    let hook = AFTER_LOCK_OPEN.with(|h| h.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(unix)]
#[test]
fn swap_dir_rejects_a_lock_from_the_previous_root() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("db");
    let restored = dir.path().join("restored");
    fixture::make_db(&target);
    std::fs::create_dir(&restored).unwrap();
    std::fs::write(restored.join("sentinel"), b"restored copy").unwrap();
    let expected = nquads(&target);
    // An offline migration replaces the root by two renames once its copy passed the
    // check (see `sparkles_core::migrate`). This release registers no step, so the hook
    // performs the renames itself with a copy of the database, after `swap_dir` opened
    // the lock file of the root that the renames move aside.
    let (copy, previous) = (dir.path().join("db.copy"), dir.path().join("db.previous"));
    copy_dir(&target, &copy);
    let swapped = target.clone();
    AFTER_LOCK_OPEN.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            std::fs::rename(&swapped, &previous).unwrap();
            std::fs::rename(&copy, &swapped).unwrap();
        }));
    });
    let result = swap_dir(&target, &restored, false);
    assert!(
        matches!(&result, Err(e) if e.code() == Code::DatasetBusy),
        "stale lock authorized restore: {result:?}"
    );
    assert_eq!(nquads(&target), expected);
    assert_eq!(
        std::fs::read(restored.join("sentinel")).unwrap(),
        b"restored copy"
    );
}

/// Copy the directory `from` to the new directory `to`, with its subdirectories.
#[cfg(unix)]
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let destination = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &destination);
        } else {
            std::fs::copy(entry.path(), destination).unwrap();
        }
    }
}

/// A child forked from this process and held before exec, so that it shares every
/// descriptor the process had open when it forked, until [`PreExecChild::release`].
#[cfg(unix)]
struct PreExecChild {
    resume: std::os::unix::net::UnixStream,
    worker: std::thread::JoinHandle<std::process::ExitStatus>,
}

#[cfg(unix)]
impl PreExecChild {
    /// Fork a child that waits before exec, and return once it is waiting. After exec it
    /// runs this test binary with `--list` for a filter that matches no test.
    fn hold() -> Self {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        use std::os::unix::{net::UnixStream, process::CommandExt};
        use std::time::{Duration, Instant};

        let (mut ready_parent, ready_child) = UnixStream::pair().unwrap();
        let (resume_parent, resume_child) = UnixStream::pair().unwrap();
        ready_parent
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let close_ready = ready_parent.as_raw_fd();
        let close_resume = resume_parent.as_raw_fd();
        let worker = std::thread::spawn(move || {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--list", "--exact", "no::such::test"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let ready = ready_child.as_raw_fd();
            let resume = resume_child.as_raw_fd();
            // SAFETY: only async-signal-safe close/write/poll/read syscalls run after
            // fork. The parent holds both pairs until the spawn has completed, and the
            // poll timeout bounds cleanup even if the parent fails before releasing it.
            unsafe {
                command.pre_exec(move || {
                    libc::close(close_ready);
                    libc::close(close_resume);
                    if libc::write(ready, b"x".as_ptr().cast(), 1) != 1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let mut poll = libc::pollfd {
                        fd: resume,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    if libc::poll(&mut poll, 1, 10_000) <= 0 {
                        return Err(std::io::Error::from_raw_os_error(libc::ETIMEDOUT));
                    }
                    let mut byte = 0u8;
                    if libc::read(resume, (&mut byte as *mut u8).cast(), 1) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let spawned = command.spawn();
            drop(ready_child);
            drop(resume_child);
            let mut child = spawned.unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    return status;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("the pre-exec child failed to exit");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        ready_parent
            .read_exact(&mut [0u8])
            .expect("the child reached pre-exec");
        PreExecChild {
            resume: resume_parent,
            worker,
        }
    }

    /// Let the child exec and exit, and reap it.
    fn release(self) {
        drop(self.resume);
        assert!(self.worker.join().unwrap().success());
    }
}

/// The restore's hold on `sparkles.lock` ends when its guard drops, even while a child
/// forked meanwhile still shares the locked descriptor before exec.
#[cfg(unix)]
#[test]
fn restore_lock_unlocks_during_an_unrelated_pre_exec_child() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("db");
    std::fs::create_dir(&target).unwrap();
    let lock = lock_database(&target).unwrap();
    let child = PreExecChild::hold();
    drop(lock);
    let again = lock_database(&target);
    // reaped before asserting, so the expected failure before the fix also cleans up
    child.release();
    let again = again.expect("a pre-exec child kept the restore's lock");
    // the new owner holds the lock
    assert_eq!(
        lock_database(&target).unwrap_err().code(),
        crate::error::Code::DatasetBusy
    );
    drop(again);
    drop(lock_database(&target).unwrap());
}

#[tokio::test]
async fn format6_lowered_backup_reader() {
    if std::env::var("SPARKLES_FORMAT6_DEFAULT_GSPO").as_deref() != Ok("1") {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("format6_lowered_backup_reader")
                .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("db");
    let db = Store::open(&root, Default::default()).unwrap();
    fixture::upd(&db, "INSERT DATA { <urn:s> <urn:p> 1 }");
    let opts = sparkles_core::store::CompactOptions {
        format6: true,
        ..Default::default()
    };
    db.compact_with(&opts).unwrap();
    let virtual_name = db.snapshot().generation.name.clone();
    db.create_snapshot(
        "early",
        &sparkles_core::history::At::Commit(db.head_commit().seq),
        None,
    )
    .unwrap();
    let repo = fixture::memory_repo().await;
    let mut rejected = Vec::new();
    for name in ["current", "datasets", "server", "retained"] {
        let mut src = if name != "retained" {
            crate::Source::from(db.backup_capture(name).unwrap())
        } else {
            fixture::upd(&db, "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 2 } }");
            db.compact_with(&opts).unwrap();
            assert!(!db.snapshot().generation.meta.has_feature("default-gspo-v1"));
            crate::Source::with_history(&db, name, &Default::default()).unwrap()
        };
        assert!(
            src.files
                .iter()
                .any(|f| f.path == format!("{virtual_name}/meta.json"))
        );
        let file = src
            .files
            .iter_mut()
            .find(|f| f.path == "dataset.json")
            .unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&crate::Source::read_file(file).unwrap()).unwrap();
        assert_eq!(value["minimumReader"], 19);
        value["minimumReader"] = 18.into();
        let bytes = serde_json::to_vec_pretty(&value).unwrap();
        file.len = bytes.len() as u64;
        file.src = sparkles_core::store::FileSource::Bytes(bytes.into());
        let options = crate::CreateOptions {
            name: name.into(),
            dataset_name: "ds".into(),
            ..Default::default()
        };
        let run = matches!(name, "datasets" | "server");
        if run {
            let first = Store::open(&temp.path().join(name), Default::default()).unwrap();
            let valid = crate::CreateOptions {
                dataset_name: "another".into(),
                ..Default::default()
            };
            repo.create_run(
                vec![
                    (first.backup_capture(name).unwrap().into(), valid),
                    (src, options.clone()),
                ],
                (name == "server").then_some(temp.path()),
                &options,
            )
            .await
            .unwrap();
        } else {
            repo.create(src, &options).await.unwrap();
        }
        let result = repo
            .verify(
                &[name.into()],
                &crate::VerifyOptions {
                    level: VerifyLevel::Data,
                    ..Default::default()
                },
            )
            .await;
        rejected.push(result.is_err_and(|e| e.message().contains("reader")));
        for check in [CheckLevel::None, CheckLevel::Full] {
            let dest = temp.path().join(format!("{name}-{check:?}"));
            let opts = RestoreOptions {
                check,
                ..Default::default()
            };
            let result = if run {
                repo.restore_run(name, &dest, &opts).await.map(|_| ())
            } else {
                repo.restore(name, &dest, &opts).await.map(|_| ())
            };
            rejected.push(result.is_err_and(|e| e.message().contains("reader")) && !dest.exists());
        }
    }
    assert_eq!(rejected, vec![true; 12]);
}

#[test]
fn format7_repository_roundtrip() {
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg("format6_repository_roundtrip")
            .env("SPARKLES_FORMAT7_LSM", "1")
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn format6_virtual_repository_roundtrip() {
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg("format6_repository_roundtrip")
            .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "1")
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn format6_repository_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("source");
    fixture::make_big_db(&root);
    let db = Store::open(&root, Default::default()).unwrap();
    db.compact_with(&sparkles_core::store::CompactOptions {
        format6: true,
        ..Default::default()
    })
    .unwrap();
    let repo = fixture::memory_repo().await;
    let mut full = Vec::new();
    db.dump_nquads(&mut full).unwrap();
    // The writer profile decides what the generation needs. The source was a flat dataset
    // at reader 17, which only a writer switch converts to virtual GSPO.
    let on = |name: &str| std::env::var_os(name).as_deref() == Some(std::ffi::OsStr::new("1"));
    // Either the format's name, its number or the older switch selects the `lsm` writer.
    let runs = cfg!(unix)
        && (on("SPARKLES_FORMAT7_LSM")
            || matches!(
                std::env::var("SPARKLES_INDEX_FORMAT").as_deref(),
                Ok("lsm" | "7")
            ));
    let virtual_gspo = runs || on("SPARKLES_FORMAT6_DEFAULT_GSPO");
    let floor = if runs {
        20
    } else if virtual_gspo {
        19
    } else if on("SPARKLES_FORMAT6_BP128") {
        18
    } else {
        17
    };
    assert_eq!(db.snapshot().generation.meta.required_reader(true), floor);
    repo.create(
        db.backup_capture("full").unwrap().into(),
        &crate::CreateOptions {
            name: "full".into(),
            dataset_name: "source".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fixture::upd(&db, "INSERT DATA { <urn:s1!> <urn:p0> \"new\" }");
    let partial = db
        .compact_with(&sparkles_core::store::CompactOptions {
            format6: true,
            partial: Some(sparkles_core::store::PartialMode::Always),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(partial.mode, "partial");
    repo.create(
        db.backup_capture("format6").unwrap().into(),
        &crate::CreateOptions {
            name: "format6".into(),
            dataset_name: "source".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    drop(db);
    let m = repo.manifest("format6").await.unwrap();
    if runs {
        assert_eq!(m.index_format, 7);
        assert!(m.requires.iter().any(|f| f == "delta-runs/1"));
        assert!(m.files.iter().any(|f| f.path.contains("/run-")));
        let mut bad = m.clone();
        bad.requires.retain(|f| f != "delta-runs/1");
        assert!(crate::manifest::validate(&bad, 16 << 20, &[5, 6, 7]).is_err());
    } else {
        assert_eq!(m.index_format, 6);
    }
    let report = repo
        .verify(
            &["full".into(), "format6".into()],
            &crate::VerifyOptions {
                level: crate::VerifyLevel::Data,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(report.status, crate::VerifyStatus::Ok);
    let meta = std::fs::read(root.join(&m.generation).join("meta.json")).unwrap();
    for file in ["/stats.json", "/stats.bin"] {
        let mut incomplete = m.clone();
        incomplete.files.retain(|f| !f.path.ends_with(file));
        assert_ne!(incomplete.files.len(), m.files.len());
        assert!(crate::manifest::check_index(&incomplete, &m.generation, &meta).is_err());
    }
    let future = br#"{"format_version":777}"#;
    assert_eq!(
        crate::manifest::check_index(&m, &m.generation, future)
            .unwrap_err()
            .code(),
        crate::error::Code::IncompatibleFormat
    );
    let f = m
        .files
        .iter()
        .find(|f| f.path.contains("/v-") && f.path.ends_with(".dat"))
        .unwrap();
    assert!(!crate::chunking::eligible(&f.path, f.kind));
    assert!(f.chunker.is_none());
    let original = temp.path().join("full");
    repo.restore("full", &original, &RestoreOptions::default())
        .await
        .unwrap();
    assert_eq!(nquads(&original).as_bytes(), full);
    assert_eq!(
        sparkles_core::commit::read_dataset_versions(&original)
            .unwrap()
            .unwrap()
            .minimum_reader,
        floor
    );
    let dest = temp.path().join("restored");
    repo.restore("format6", &dest, &RestoreOptions::default())
        .await
        .unwrap();
    assert_eq!(
        m.index_features.iter().any(|f| f == "default-gspo-v1"),
        virtual_gspo
    );
    assert_eq!(
        sparkles_core::commit::read_dataset_versions(&dest)
            .unwrap()
            .unwrap()
            .minimum_reader,
        floor
    );
    assert_eq!(nquads(&root), nquads(&dest));
}

#[tokio::test]
async fn merge_requests_survive_restore_and_clone_and_reject_unknown_formats() {
    use sparkles_core::store::merge_requests::{MergeRequest, Review, Status};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    fixture::make_db(&root);
    let id = uuid::Uuid::new_v4();
    let gate = br#"{"format":1,"maxResults":42}"#;
    std::fs::write(root.join("gate.json"), gate).unwrap();
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    let source = store.create_branch("work", &Default::default()).unwrap();
    store.set_branch_protected("main", true).unwrap();
    let request = MergeRequest {
        format: 1,
        id,
        revision: 1,
        dataset_id: store.dataset_id(),
        source: "work".into(),
        source_id: source.id,
        source_head: store.branch("work").unwrap().snapshot().commit,
        target: "main".into(),
        target_id: store.branch_id(),
        target_head: store.snapshot().commit,
        title: "example".into(),
        description: String::new(),
        author: "user:alice".into(),
        created: "2026-01-01T00:00:00Z".into(),
        status: Status::Approved,
        reviews: vec![Review {
            by: "user:bob".into(),
            at: "2026-01-01T00:01:00Z".into(),
            verdict: "approve".into(),
            body: String::new(),
        }],
        suites: vec![],
        gate: Some(serde_json::json!({"passed":false})),
        commit: None,
    };
    store
        .save_merge_request(request.clone(), &Default::default())
        .unwrap();
    assert!(
        store
            .save_merge_request(request.clone(), &Default::default())
            .is_err()
    );
    let verify = |s: &Store| {
        let found = s.merge_request(id).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&*found).unwrap(),
            serde_json::to_value(&request).unwrap()
        );
    };
    let copy = dir.path().join("copy");
    store.clone_to(&copy, &Default::default()).unwrap();
    let clone = Store::open(&copy, StoreOptions::default()).unwrap();
    verify(&clone);
    assert_eq!(std::fs::read(copy.join("gate.json")).unwrap(), gate);
    assert_ne!(clone.dataset_id(), request.dataset_id);
    drop(clone);
    let (mem, _) = store
        .clone_to_memory(&Default::default(), StoreOptions::default())
        .unwrap();
    verify(&mem);
    let repo = fixture::memory_repo().await;
    let capture = store.backup_capture("b1").unwrap();
    repo.create(
        crate::Source::from(capture),
        &crate::CreateOptions {
            name: "b1".into(),
            dataset_name: "ds".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    drop(store);
    let restored = dir.path().join("restored");
    repo.restore("b1", &restored, &RestoreOptions::default())
        .await
        .unwrap();
    verify(&Store::open(&restored, StoreOptions::default()).unwrap());
    assert_eq!(std::fs::read(restored.join("gate.json")).unwrap(), gate);
    let mut unknown = request;
    unknown.format = 2;
    std::fs::write(
        restored.join(format!("merge-requests/{id}/merge-request.json")),
        serde_json::to_vec(&unknown).unwrap(),
    )
    .unwrap();
    assert!(Store::open(&restored, StoreOptions::default()).is_err());
}
