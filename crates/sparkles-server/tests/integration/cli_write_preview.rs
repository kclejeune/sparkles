//! Local update preview against settled, branched and recovering datasets.

use super::cli_update_support as support;

use serde_json::{Value, json};
use sparkles::store::{Store, StoreOptions};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use support::{HttpProbe, expect, run};

const SEED: &str = r#"INSERT DATA { <urn:a> <urn:p> "main" }"#;
const BRANCH_EDIT: &str = r#"DELETE { <urn:a> <urn:p> ?o } INSERT { <urn:a> <urn:p> "branch" } WHERE { <urn:a> <urn:p> ?o }"#;
const CANDIDATE: &str = "DELETE { <urn:a> <urn:p> ?o }     INSERT { GRAPH <urn:g> { <urn:b> <urn:p> [] } } WHERE { <urn:a> <urn:p> ?o }";
const MESSAGE: &str = "preview fixture";

fn opts() -> StoreOptions {
    StoreOptions {
        wal_prealloc_bytes: 0,
        group_commit: false,
        ..Default::default()
    }
}

fn invoke(dir: &Path, args: &[&str]) -> Output {
    run(dir, None, args)
}

fn ok(dir: &Path, args: &[&str]) -> Output {
    let output = invoke(dir, args);
    expect(&output, 0);
    output
}

fn preview(dir: &Path, loc: &str, text: &str, extra: &[&str], status: i32) -> Value {
    let args = &["update", "--store", loc, "--dry-run", "--format", "json"];
    let output = invoke(dir, &[args.as_slice(), extra, &[text]].concat());
    expect(&output, status);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn seed(dir: &Path, branch: bool) -> Option<PathBuf> {
    ok(dir, &["update", "--create", "--store", "db", SEED]);
    if branch {
        ok(dir, &["branch", "create", "--store", "db", "review"]);
        ok(
            dir,
            &["update", "--store", "db", "--branch", "review", BRANCH_EDIT],
        );
        Some(settle(&dir.join("db"), Some("review")).unwrap())
    } else {
        let _ = settle(&dir.join("db"), None);
        None
    }
}

fn settle(root: &Path, branch: Option<&str>) -> Option<PathBuf> {
    let main = Store::open_existing(root, opts(), None).unwrap();
    main.flush_change_log().unwrap();
    branch.map(|branch| {
        let member = main.branch(branch).unwrap();
        member.flush_change_log().unwrap();
        member.root().unwrap().to_owned()
    })
}

fn files(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(root: &Path, dir: &Path, paths: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            let bytes = if kind.is_dir() {
                visit(root, &path, paths);
                None
            } else if entry.file_name() == "sparkles.lock" {
                // Ignore the holder PID, but compare the lock file's existence.
                assert!(kind.is_file(), "{}", path.display());
                Some(Vec::new())
            } else {
                assert!(kind.is_file(), "{}", path.display());
                Some(fs::read(&path).unwrap())
            };
            paths.insert(path.strip_prefix(root).unwrap().to_owned(), bytes);
        }
    }
    let mut paths = BTreeMap::new();
    visit(root, root, &mut paths);
    paths
}

fn assert_same_files(
    before: &BTreeMap<PathBuf, Option<Vec<u8>>>,
    after: &BTreeMap<PathBuf, Option<Vec<u8>>>,
) {
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    for (path, bytes) in before {
        assert!(bytes == &after[path], "changed {}", path.display());
    }
}

fn active_generation(root: &Path) -> PathBuf {
    root.join(fs::read_to_string(root.join("CURRENT")).unwrap().trim())
}

fn dump(store: &Store) -> String {
    let mut data = Vec::new();
    store.dump_nquads(&mut data).unwrap();
    String::from_utf8(data).unwrap()
}

#[test]
fn named_branch_preview_uses_its_head_and_does_not_publish() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let root = d.join("db");
    let _ = seed(d, true);
    let (dataset, branch, main_head, branch_head, main_data, branch_data) = {
        let main = Store::open_existing(&root, opts(), None).unwrap();
        let review = main.branch("review").unwrap();
        (
            main.dataset_id(),
            review.branch_id(),
            main.head_commit(),
            review.head_commit(),
            dump(&main),
            dump(&review),
        )
    };
    assert_ne!(dataset, branch);
    assert_ne!(main_head.seq, branch_head.seq);
    assert!(branch_data.contains("\"branch\""), "{branch_data}");
    let before = files(&root);

    let limited = preview(
        d,
        "db",
        CANDIDATE,
        &["--branch", "review", "--message", MESSAGE, "--changes", "1"],
        0,
    );
    assert_eq!(limited["dataset"], "db");
    assert_eq!(limited["datasetId"], dataset.to_string());
    assert_eq!(limited["branchId"], branch.to_string());
    assert_eq!(limited["branch"], "review");
    assert_eq!(limited["outcome"], "commit");
    assert_eq!(limited["dryRun"], true);
    assert_eq!(limited["committed"], false);
    assert_eq!(limited["wouldCommit"], true);
    assert_eq!(limited["head"], branch_head.seq);
    let commit = &limited["commit"];
    assert_eq!(commit["seq"], branch_head.seq + 1);
    assert_eq!(commit["inserted"], 1);
    assert_eq!(commit["deleted"], 1);
    assert_eq!(commit["message"], MESSAGE);
    assert!(commit.get("timestamp").is_none());
    assert!(commit.get("digest").is_none());
    assert_eq!(
        limited["graphs"],
        json!([
            { "graph": null, "inserted": 0, "deleted": 1 },
            { "graph": "urn:g", "inserted": 1, "deleted": 0 }
        ]),
    );
    assert_eq!(
        limited["changes"],
        json!({
            "total": 2, "limit": 1, "truncated": true,
            "quads": [{"op":"-", "subject":"<urn:a>", "predicate":"<urn:p>", "object":"\"branch\"", "graph":null}]
        }),
    );

    let full = preview(
        d,
        "db",
        CANDIDATE,
        &["--branch", "review", "--changes", "10000"],
        0,
    );
    assert_eq!(full["changes"]["truncated"], false);
    let blank = full["changes"]["quads"][1]["object"].as_str().unwrap();
    assert!(blank.starts_with("_:"), "{blank}");
    assert_same_files(&before, &files(&root));

    {
        let main = Store::open_existing(&root, opts(), None).unwrap();
        let review = main.branch("review").unwrap();
        assert_eq!(main.head_commit(), main_head);
        assert_eq!(review.head_commit(), branch_head);
        assert_eq!(dump(&main), main_data);
        assert_eq!(dump(&review), branch_data);
        assert!(review.annotation(branch_head.seq + 1).is_none());
    }
    ok(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "--message",
            MESSAGE,
            CANDIDATE,
        ],
    );
    let main = Store::open_existing(&root, opts(), None).unwrap();
    let review = main.branch("review").unwrap();
    let next = review.head_commit();
    assert_eq!(main.head_commit(), main_head);
    assert_eq!(commit["seq"], next.seq);
    assert_eq!(commit["inserted"], next.inserted);
    assert_eq!(commit["deleted"], next.deleted);
    assert_eq!(
        review.annotation(next.seq).unwrap().message.as_deref(),
        Some(MESSAGE),
    );
    assert!(dump(&review).contains(&format!(" {blank} <urn:g>")));
}

#[test]
fn no_change_returns_the_main_head_and_no_listing_at_zero() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let _ = seed(d, false);
    let root = d.join("db");
    let before = files(&root);
    for (text, flags) in [
        (SEED, &["--changes", "0"][..]),
        ("DELETE WHERE { <urn:absent> ?p ?o }", &["--branch", "main"]),
    ] {
        let report = preview(d, "db", text, flags, 0);
        assert_eq!(report["outcome"], "no-change");
        assert_eq!(report["wouldCommit"], false);
        assert_eq!(report["branch"], "main");
        assert_eq!(report["datasetId"], report["branchId"]);
        assert_eq!(report["head"], 1);
        assert_eq!(report["commit"]["seq"], report["head"]);
        assert!(report["commit"].get("timestamp").is_some());
        assert!(report.get("changes").is_none());
    }
    assert_same_files(&before, &files(&root));
}

#[test]
fn explicit_local_preview_ignores_ambient_and_reports_rollback_in_text() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let _ = seed(d, false);
    let before = files(&d.join("db"));
    let output = run(
        d,
        Some("invalid://remote"),
        &[
            "update",
            "--store",
            "db",
            "--dry-run",
            "--changes",
            "1",
            CANDIDATE,
        ],
    );
    expect(&output, 0);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("no candidate changes published"), "{text}");
    assert!(text.contains("candidate commit 2"), "{text}");
    assert!(text.contains("Showing 1 of 2 changes"), "{text}");
    assert_same_files(&before, &files(&d.join("db")));
}

#[test]
fn missing_preview_file_precedes_credentials_and_connections() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let server = HttpProbe::new(None);
    let config = d.join("config/sparkles");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("credentials.toml"), "bad TOML").unwrap();
    let remote = ["--server", &server.url];
    for (ambient, flags) in [
        (None, remote.as_slice()),
        (Some(server.url.as_str()), &[][..]),
    ] {
        let args = [
            "update",
            "--dataset",
            "ds",
            "--dry-run",
            "--file",
            "missing.rq",
        ];
        let output = run(d, ambient, &[args.as_slice(), flags].concat());
        let stderr = expect(&output, 1);
        #[cfg(feature = "auth")]
        assert!(stderr.contains("missing.rq"), "{stderr}");
        #[cfg(not(feature = "auth"))]
        assert!(stderr.contains("remote client"), "{stderr}");
        assert!(output.stdout.is_empty());
    }
    assert!(server.finish().is_empty());
}

#[test]
fn invalid_preview_options_cannot_open_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    for flags in [
        &["--dry-run", "--changes", "10001"][..],
        &["--dry-run", "--changes", "-1"],
        &["--changes", "1"],
        &["--format", "invalid"],
        &["--dry-run", "--commit-digests"],
    ] {
        let output = invoke(
            d,
            &[&["update", "--store", "missing"][..], flags, &[CANDIDATE]].concat(),
        );
        expect(&output, 2);
        assert!(output.stdout.is_empty());
        assert!(!d.join("missing").exists());
    }
    ok(
        d,
        &[
            "update",
            "--create",
            "--store",
            "db",
            "--commit-digests",
            SEED,
        ],
    );
    let _ = settle(&d.join("db"), None);
    let before = files(&d.join("db"));
    let report = preview(d, "db", CANDIDATE, &[], 0);
    assert!(report["commit"].get("digest").is_none());
    assert_same_files(&before, &files(&d.join("db")));
}

#[test]
fn preview_requires_an_existing_root_and_selected_member() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let empty = d.join("empty");
    fs::create_dir(&empty).unwrap();
    for path in ["missing", "empty"] {
        let output = invoke(d, &["update", "--store", path, "--dry-run", CANDIDATE]);
        expect(&output, 1);
        assert!(output.stdout.is_empty());
    }
    assert!(!d.join("missing").exists());
    assert_eq!(fs::read_dir(empty).unwrap().count(), 0);

    let member = seed(d, true).unwrap();
    let relative = member.strip_prefix(d).unwrap().to_str().unwrap();
    for flags in [
        &["--store", relative][..],
        &["--store", "db", "--branch", "missing"],
    ] {
        let output = invoke(
            d,
            &[&["update", "--dry-run", CANDIDATE][..], flags].concat(),
        );
        expect(&output, 1);
        assert!(output.stdout.is_empty());
    }
    let root = d.join("db");
    let id_path = member.join("dataset.json");
    let original = fs::read(&id_path).unwrap();
    let mut wrong_id: Value = serde_json::from_slice(&original).unwrap();
    wrong_id["id"] = json!("11111111-1111-1111-1111-111111111111");
    fs::write(&id_path, wrong_id.to_string()).unwrap();
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "--dry-run",
            CANDIDATE,
        ],
    );
    let member_id: Value = serde_json::from_slice(&original).unwrap();
    let member_id = member_id["id"].as_str().unwrap();
    let foreign_id = "11111111-1111-1111-1111-111111111111";
    let refusal = expect(&output, 1);
    assert!(
        refusal.contains(&format!(
            "existing dataset identity is missing or differs from expected {member_id}"
        )) || refusal.contains(&format!(
            "history.json belongs to dataset {member_id}, not {foreign_id}"
        )),
        "{refusal}"
    );
    assert!(output.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&id_path).unwrap()).unwrap()["id"],
        foreign_id
    );
    fs::write(&id_path, original).unwrap();

    fs::remove_dir_all(active_generation(&member)).unwrap();
    fs::remove_file(member.join("CURRENT")).unwrap();
    let before = files(&root);
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "--dry-run",
            CANDIDATE,
        ],
    );
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_same_files(&before, &files(&root));

    let query_output = invoke(
        d,
        &[
            "query",
            "--store",
            "db",
            "--branch",
            "review",
            "ASK { ?s ?p ?o }",
        ],
    );
    expect(&query_output, 1);
    assert!(query_output.stdout.is_empty());
    assert_same_files(&before, &files(&root));
}

#[cfg(unix)]
#[test]
fn preview_confines_redirected_storage_locks_and_current() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let member = seed(d, true).unwrap();
    let root = d.join("db");

    let outside = tempfile::tempdir().unwrap();
    let sentinel = outside.path().join("sentinel.txt");
    let sentinel_bytes = b"external-sentinel-must-stay-identical\n";
    fs::write(&sentinel, sentinel_bytes).unwrap();

    // 1. Redirected root lock file must not be truncated or overwritten.
    let saved_root_lock = fs::read(root.join("sparkles.lock")).unwrap();
    fs::remove_file(root.join("sparkles.lock")).unwrap();
    symlink(&sentinel, root.join("sparkles.lock")).unwrap();
    let output = invoke(d, &["update", "--store", "db", "--dry-run", CANDIDATE]);
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&sentinel).unwrap(), sentinel_bytes);
    fs::remove_file(root.join("sparkles.lock")).unwrap();
    fs::write(root.join("sparkles.lock"), saved_root_lock).unwrap();

    // 2. Out-of-namespace CURRENT value (resolved from db's parent) and symlinked
    // generation dir must not touch external files.
    let saved_current = fs::read(root.join("CURRENT")).unwrap();
    let real_gen = active_generation(&root);
    let outside_gen = d.join("outside-gen");
    copy_tree(&real_gen, &outside_gen);
    let outside_gen_wal = outside_gen.join("wal.log");
    let mut outside_wal_bytes = fs::read(&outside_gen_wal).unwrap_or_default();
    outside_wal_bytes.extend_from_slice(sentinel_bytes);
    fs::write(&outside_gen_wal, &outside_wal_bytes).unwrap();
    fs::write(root.join("CURRENT"), b"../outside-gen\n").unwrap();
    let output = invoke(d, &["update", "--store", "db", "--dry-run", CANDIDATE]);
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&outside_gen_wal).unwrap(), outside_wal_bytes);
    fs::write(root.join("CURRENT"), &saved_current).unwrap();

    let saved_gen = d.join("saved-gen");
    fs::rename(&real_gen, &saved_gen).unwrap();
    symlink(&outside_gen, &real_gen).unwrap();
    let output = invoke(d, &["update", "--store", "db", "--dry-run", CANDIDATE]);
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&outside_gen_wal).unwrap(), outside_wal_bytes);
    fs::remove_file(&real_gen).unwrap();
    fs::rename(&saved_gen, &real_gen).unwrap();

    // 3. Redirected member lock file must not be truncated or overwritten.
    let member_lock = member.join("sparkles.lock");
    let saved_member_lock = fs::read(&member_lock).ok();
    let _ = fs::remove_file(&member_lock);
    symlink(&sentinel, &member_lock).unwrap();
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "--dry-run",
            CANDIDATE,
        ],
    );
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&sentinel).unwrap(), sentinel_bytes);
    fs::remove_file(&member_lock).unwrap();
    if let Some(bytes) = saved_member_lock {
        fs::write(&member_lock, bytes).unwrap();
    }

    // 4. Redirected `branches` directory must not run scratch cleanup outside the family.
    let outside_branches = outside.path().join("branches-target");
    let create_scratch = outside_branches.join(".create-scratch");
    let deleting_scratch = outside_branches.join("stale.deleting");
    fs::create_dir_all(&create_scratch).unwrap();
    fs::create_dir_all(&deleting_scratch).unwrap();
    let create_file = create_scratch.join("untouched.txt");
    let deleting_file = deleting_scratch.join("untouched.txt");
    fs::write(&create_file, sentinel_bytes).unwrap();
    fs::write(&deleting_file, sentinel_bytes).unwrap();
    let saved_branches = d.join("saved-branches");
    fs::rename(root.join("branches"), &saved_branches).unwrap();
    symlink(&outside_branches, root.join("branches")).unwrap();
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "--dry-run",
            CANDIDATE,
        ],
    );
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&create_file).unwrap(), sentinel_bytes);
    assert_eq!(fs::read(&deleting_file).unwrap(), sentinel_bytes);
    fs::remove_file(root.join("branches")).unwrap();
    fs::rename(&saved_branches, root.join("branches")).unwrap();

    // 5. Redirected member directory with valid storage and a stale rename must not be
    // modified outside the family.
    let outside_member = outside.path().join("member-target");
    copy_tree(&member, &outside_member);
    let outside_member_before = files(&outside_member);
    ok(
        d,
        &["branch", "rename", "--store", "db", "review", "renamed"],
    );
    let saved_member = d.join("saved-member");
    fs::rename(&member, &saved_member).unwrap();
    symlink(&outside_member, &member).unwrap();
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "renamed",
            "--dry-run",
            CANDIDATE,
        ],
    );
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_same_files(&outside_member_before, &files(&outside_member));
    fs::remove_file(&member).unwrap();
    fs::rename(&saved_member, &member).unwrap();

    // 6. Symlinked recovery writers (`branch.tmp`, `delta.vocab`, `merges.bin`) inside
    // real directories must never write or truncate external sentinels.
    let stale_desc = fs::read(outside_member.join("branch.json")).unwrap();
    fs::write(member.join("branch.json"), &stale_desc).unwrap();
    let tmp_sentinel = outside.path().join("branch-tmp-sentinel.txt");
    fs::write(&tmp_sentinel, sentinel_bytes).unwrap();
    symlink(&tmp_sentinel, member.join("branch.tmp")).unwrap();
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "renamed",
            "--dry-run",
            CANDIDATE,
        ],
    );
    expect(&output, 0);
    assert_eq!(fs::read(&tmp_sentinel).unwrap(), sentinel_bytes);
    assert_eq!(fs::read(member.join("branch.json")).unwrap(), stale_desc);
    fs::remove_file(member.join("branch.tmp")).unwrap();

    let dvocab_path = active_generation(&root).join("delta.vocab");
    let saved_dvocab = fs::read(&dvocab_path).unwrap();
    let dvocab_sentinel = outside.path().join("dvocab-sentinel.bin");
    let mut dvocab_bytes = saved_dvocab.clone();
    dvocab_bytes.extend_from_slice(sentinel_bytes);
    fs::write(&dvocab_sentinel, &dvocab_bytes).unwrap();
    fs::remove_file(&dvocab_path).unwrap();
    symlink(&dvocab_sentinel, &dvocab_path).unwrap();
    let output = invoke(d, &["update", "--store", "db", "--dry-run", CANDIDATE]);
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&dvocab_sentinel).unwrap(), dvocab_bytes);
    fs::remove_file(&dvocab_path).unwrap();
    fs::write(&dvocab_path, saved_dvocab).unwrap();

    let merges_path = root.join("merges.bin");
    let merges_sentinel = outside.path().join("merges-sentinel.bin");
    fs::write(&merges_sentinel, sentinel_bytes).unwrap();
    let _ = fs::remove_file(&merges_path);
    symlink(&merges_sentinel, &merges_path).unwrap();
    let output = invoke(d, &["update", "--store", "db", "--dry-run", CANDIDATE]);
    expect(&output, 1);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&merges_sentinel).unwrap(), sentinel_bytes);
    fs::remove_file(&merges_path).unwrap();
}

#[test]
fn preview_leaves_a_substituted_member_descriptor_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let member = seed(d, true).unwrap();

    let foreign = tempfile::tempdir().unwrap();
    let foreign_member = seed(foreign.path(), true).unwrap();
    ok(
        foreign.path(),
        &["branch", "rename", "--store", "db", "review", "foreign"],
    );
    let descriptor = fs::read(foreign_member.join("branch.json")).unwrap();
    let identity: Value = serde_json::from_slice(&descriptor).unwrap();
    assert_eq!(identity["name"], "foreign");
    fs::remove_dir_all(&member).unwrap();
    copy_tree(&foreign_member, &member);

    let root = d.join("db");
    let before = files(&root);
    let lock = fs::read(member.join("sparkles.lock")).unwrap();
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "--dry-run",
            "--format",
            "json",
            CANDIDATE,
        ],
    );
    assert!(expect(&output, 1).contains("branch descriptor disagrees with its family table"));
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(member.join("branch.json")).unwrap(), descriptor);
    assert_eq!(fs::read(member.join("sparkles.lock")).unwrap(), lock);
    assert_same_files(&before, &files(&root));
}

#[test]
fn preview_preserves_holds_when_a_member_descriptor_masks_substituted_storage() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let root = d.join("db");
    let member = seed(d, true).unwrap();
    let table = fs::read(root.join("branches.json")).unwrap();
    let branches: Value = serde_json::from_slice(&table).unwrap();
    let review = branches["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "review")
        .unwrap();
    assert!(!review["holds"].as_array().unwrap().is_empty());
    let descriptor = fs::read(member.join("branch.json")).unwrap();
    let foreign = tempfile::tempdir().unwrap();
    let foreign_member = seed(foreign.path(), true).unwrap();
    fs::remove_dir_all(&member).unwrap();
    copy_tree(&foreign_member, &member);
    fs::write(member.join("branch.json"), descriptor).unwrap();
    let before = files(&root);

    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "--dry-run",
            "--format",
            "json",
            CANDIDATE,
        ],
    );
    assert!(expect(&output, 1).contains("existing dataset identity"));
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(root.join("branches.json")).unwrap(), table);
    assert_same_files(&before, &files(&root));
}

#[test]
fn preview_repairs_a_stale_member_name_only_under_the_member_lock() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let root = d.join("db");
    let member = seed(d, true).unwrap();
    let descriptor = member.join("branch.json");
    let old = fs::read(&descriptor).unwrap();
    ok(
        d,
        &["branch", "rename", "--store", "db", "review", "renamed"],
    );
    let renamed = files(&root);
    // The rename's table commit survives, but its descriptor write did not.
    fs::write(&descriptor, &old).unwrap();
    let stale = files(&root);

    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(member.join("sparkles.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "renamed",
            "--dry-run",
            "--format",
            "json",
            CANDIDATE,
        ],
    );
    assert!(expect(&output, 1).contains("is in use"));
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&descriptor).unwrap(), old);
    assert_same_files(&stale, &files(&root));
    let main = preview(d, "db", CANDIDATE, &[], 0);
    assert_eq!(main["branch"], "main");
    assert_same_files(&stale, &files(&root));
    lock.unlock().unwrap();

    let report = preview(d, "db", CANDIDATE, &["--branch", "renamed"], 0);
    assert_eq!(report["branch"], "renamed");
    assert_same_files(&renamed, &files(&root));
}

#[test]
fn preview_observes_root_and_member_locks_and_protection() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let member = seed(d, true).unwrap();
    for path in [d.join("db"), member] {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.join("sparkles.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let output = invoke(
            d,
            &[
                "update",
                "--store",
                "db",
                "--branch",
                "review",
                "--dry-run",
                CANDIDATE,
            ],
        );
        assert!(expect(&output, 1).contains("is in use"));
        assert!(output.stdout.is_empty());
        lock.unlock().unwrap();
    }

    ok(d, &["branch", "protect", "--store", "db", "review"]);
    let root = d.join("db");
    let before = files(&root);
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--branch",
            "review",
            "--dry-run",
            CANDIDATE,
        ],
    );
    assert!(expect(&output, 1).contains("protected"));
    assert!(output.stdout.is_empty());
    assert_same_files(&before, &files(&root));
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn preview_uses_normal_torn_wal_recovery_on_root_and_member() {
    for branch in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let root = d.join("db");
        let member = seed(d, branch);
        let selected = member.as_deref().unwrap_or(&root);
        let wal = active_generation(selected).join("wal.log");
        let relative = wal.strip_prefix(&root).unwrap();
        let good = fs::read(&wal).unwrap();
        // The same torn record as the core recovery test in commits.rs.
        OpenOptions::new()
            .append(true)
            .open(&wal)
            .unwrap()
            .write_all(&good[..33])
            .unwrap();
        let control = d.join("control");
        copy_tree(&root, &control);
        let branch_name = branch.then_some("review");
        let _ = settle(&control, branch_name);
        let expected_head = {
            let main = Store::open_existing(&control, opts(), None).unwrap();
            match branch_name {
                Some(name) => main.branch(name).unwrap().head_commit().seq,
                None => main.head_commit().seq,
            }
        };
        let flags = if branch {
            &["--branch", "review", "--message", MESSAGE][..]
        } else {
            &["--message", MESSAGE]
        };
        let report = preview(d, "db", CANDIDATE, flags, 0);
        assert_eq!(report["head"], expected_head);
        assert_eq!(report["commit"]["seq"], expected_head + 1);
        assert_eq!(fs::read(control.join(relative)).unwrap(), good);
        assert_eq!(fs::read(&wal).unwrap(), good);
        assert_same_files(&files(&control), &files(&root));

        let mut damaged = good;
        damaged[5] ^= 0x55;
        fs::write(&wal, damaged).unwrap();
        let args = &["update", "--store", "db", "--dry-run", CANDIDATE];
        let output = invoke(d, &[args.as_slice(), flags].concat());
        assert!(expect(&output, 1).contains("wal.log"));
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn parse_and_load_follow_the_regular_update_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let root = d.join("db");
    let _ = seed(d, false);
    let before = files(&root);
    let output = invoke(d, &["update", "--store", "db", "--dry-run", "INSERT ???"]);
    expect(&output, 1);
    assert!(output.stdout.is_empty());

    let message = "x".repeat(sparkles::annotations::MAX_MESSAGE_BYTES + 1);
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--dry-run",
            "--message",
            &message,
            CANDIDATE,
        ],
    );
    assert!(expect(&output, 1).contains("commit message"));
    assert!(output.stdout.is_empty());

    let source = d.join("payload.nt");
    fs::write(&source, "<urn:loaded> <urn:p> \"payload\" .\n").unwrap();
    let update = format!(
        "LOAD <file://{}> INTO GRAPH <urn:loaded-graph>",
        source.display()
    );
    let report = preview(d, "db", &update, &["--changes", "1"], 0);
    assert_eq!(report["outcome"], "commit");
    assert_eq!(report["commit"]["inserted"], 1);
    assert_eq!(report["graphs"][0]["graph"], "urn:loaded-graph");
    assert_eq!(report["changes"]["quads"][0]["subject"], "<urn:loaded>");
    assert_same_files(&before, &files(&root));
    ok(d, &["update", "--store", "db", &update]);
    let store = Store::open_existing(&root, opts(), None).unwrap();
    assert_eq!(report["commit"]["seq"], store.head_commit().seq);
    assert!(dump(&store).contains("<urn:loaded> <urn:p> \"payload\" <urn:loaded-graph>"));
}

#[test]
fn preview_rolls_back_a_staged_insert_when_a_later_local_load_fails() {
    const INSERT: &str = r#"INSERT DATA { GRAPH <urn:fresh-graph> {
        <urn:fresh-subject> <urn:fresh-predicate> _:fresh .
        _:fresh <urn:label> "fresh literal" .
    } }"#;
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let root = d.join("db");
    ok(
        d,
        &[
            "update",
            "--create",
            "--store",
            "db",
            "--message",
            MESSAGE,
            SEED,
        ],
    );
    let _ = settle(&root, None);
    let (head, quads, annotation) = {
        let store = Store::open_existing(&root, opts(), None).unwrap();
        let head = store.head_commit();
        let annotation = store.annotation(head.seq).unwrap();
        assert_eq!(annotation.message.as_deref(), Some(MESSAGE));
        (head, dump(&store), annotation)
    };
    let before = files(&root);
    let control = d.join("control");
    copy_tree(&root, &control);
    let source = d.join("broken-load.nt");
    fs::write(&source, "<urn:loaded> <urn:p> <urn:o> .\n<urn:broken>\n").unwrap();
    let update = format!("{INSERT}; LOAD <file://{}>", source.display());
    let output = invoke(
        d,
        &[
            "update",
            "--store",
            "db",
            "--dry-run",
            "--format",
            "json",
            "--changes",
            "10",
            "--message",
            "failed candidate",
            &update,
        ],
    );
    let stderr = expect(&output, 1);
    assert!(stderr.contains("broken-load.nt"), "{stderr}");
    assert!(output.stdout.is_empty());
    assert_same_files(&before, &files(&root));
    {
        let store = Store::open_existing(&root, opts(), None).unwrap();
        assert_eq!(store.head_commit(), head);
        assert_eq!(dump(&store), quads);
        assert_eq!(store.annotation(head.seq), Some(annotation.clone()));
        assert!(store.annotation(head.seq + 1).is_none());
    }

    for loc in ["db", "control"] {
        let output = ok(d, &["update", "--store", loc, "--message", "next", INSERT]);
        assert!(output.stdout.is_empty());
    }
    let store = Store::open_existing(&root, opts(), None).unwrap();
    let control = Store::open_existing(&control, opts(), None).unwrap();
    let next = store.head_commit();
    assert_eq!(next.seq, head.seq + 1);
    assert_eq!(next.seq, control.head_commit().seq);
    assert_eq!(next.inserted, 2);
    assert_eq!(store.annotation(head.seq), Some(annotation));
    assert_eq!(
        store.annotation(next.seq).unwrap().message.as_deref(),
        Some("next")
    );
    // N-Quads includes the store's allocated blank-node ID.
    let actual = dump(&store);
    assert!(actual.contains("<urn:fresh-predicate> _:"), "{actual}");
    assert_eq!(actual, dump(&control));
}

#[test]
fn quota_refusal_returns_the_candidate_and_storage_check() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let root = d.join("db");
    let _ = seed(d, false);
    let limit = {
        let store = Store::open_existing(&root, opts(), None).unwrap();
        let limit = store.disk_usage() + 10;
        store.set_quota(Some(limit)).unwrap();
        limit
    };
    let before = files(&root);
    let report = preview(
        d,
        "db",
        "INSERT DATA { <urn:fresh> <urn:p> \"this candidate exceeds the dataset quota\" }",
        &["--changes", "1"],
        1,
    );
    assert_eq!(report["outcome"], "storage-refused");
    assert_eq!(report["committed"], false);
    assert_eq!(report["wouldCommit"], true);
    assert_eq!(report["commit"]["inserted"], 1);
    assert_eq!(report["storage"]["status"], "refused");
    assert_eq!(report["storage"]["budget"], "dataset-bytes");
    assert_eq!(report["storage"]["limit"], limit);
    assert_same_files(&before, &files(&root));
}

#[cfg(feature = "shacl")]
#[test]
fn guard_rejection_and_bypass_keep_c15_preview_and_real_write_statuses() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let root = d.join("db");
    let _ = seed(d, false);
    fs::write(
        d.join("shapes.ttl"),
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         <urn:shape> a sh:NodeShape ; sh:targetClass <urn:Person> ;\n\
         sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .\n",
    )
    .unwrap();
    ok(
        d,
        &[
            "config",
            "set",
            "validation",
            "--store",
            "db",
            "--shapes",
            "shapes.ttl",
            "--mode",
            "reject",
        ],
    );
    let _ = settle(&root, None);
    let before = files(&root);
    let update = "INSERT DATA { <urn:invalid> a <urn:Person> }";
    let report = preview(d, "db", update, &["--changes", "1"], 1);
    assert_eq!(report["outcome"], "rejected");
    assert_eq!(report["committed"], false);
    assert_eq!(report["wouldCommit"], true);
    assert_eq!(report["commit"]["inserted"], 1);
    assert_eq!(report["validation"]["status"], "rejected");
    assert_eq!(
        report["validation"]["results"][0]["focusNode"]["value"],
        "urn:invalid"
    );
    assert_same_files(&before, &files(&root));

    let bypassed = preview(d, "db", update, &["--no-validate"], 0);
    assert_eq!(bypassed["outcome"], "commit");
    assert_eq!(bypassed["validation"]["status"], "bypassed");
    assert_same_files(&before, &files(&root));

    let real = invoke(d, &["update", "--store", "db", update]);
    let stderr = expect(&real, 3);
    assert!(real.stdout.is_empty());
    assert!(
        stderr.contains("validation") && stderr.contains("urn:invalid"),
        "{stderr}"
    );
    let store = Store::open_existing(&root, opts(), None).unwrap();
    assert_eq!(store.head_commit().seq, 1);
    assert!(!dump(&store).contains("<urn:invalid>"));
}

/// Previews of `infer` against a running server.
#[cfg(all(feature = "auth", feature = "reasoning"))]
mod remote_infer {
    use super::*;

    const DATA: &str = "<urn:C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> .\n\
                        <urn:x> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:C> .\n";

    #[test]
    fn an_inference_preview_leaves_the_server_unreasoned() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        // the `review` branch of `db` is one commit ahead
        let _ = seed(d, true);
        fs::write(d.join("a.nt"), DATA).unwrap();
        let (_child, port) = crate::common::ServerProcess::start(
            crate::common::serve()
                .arg("--data-dir")
                .arg(d.join("data"))
                .arg("--mount")
                .arg(format!("ds={}", d.join("db").display())),
            &d.join("server.log"),
        );
        crate::common::wait_ready(port);
        let base = format!("http://127.0.0.1:{port}");
        let call = |command: &[&str], dataset: &str, args: &[&str]| {
            let target = &["--server", &base, "--dataset", dataset];
            let output = invoke(d, &[command, target.as_slice(), args].concat());
            expect(&output, 0);
            output.stdout
        };
        for (dataset, branch) in [("ds", "main"), ("ds@review", "review")] {
            call(&["load"], dataset, &["a.nt"]);
            let preview = || -> Value {
                let args = ["--dry-run", "--profile", "rdfs"];
                serde_json::from_slice(&call(&["graph", "reason", "run"], dataset, &args)).unwrap()
            };
            let r = preview();
            assert_eq!(r["outcome"], "commit", "{r}");
            assert_eq!(r["branch"], branch, "{r}");
            assert_eq!(r["commit"]["kind"], "reason", "{r}");
            assert_eq!(r["graphs"].as_array().unwrap().len(), 1, "{r}");
            assert!(r["graphs"][0]["inserted"].as_u64().unwrap() > 0, "{r}");
            assert!(r["version"].is_number(), "{r}");
            // a published run would have moved the head and left nothing to infer
            let again = preview();
            assert_eq!(
                (&again["head"], &again["outcome"]),
                (&r["head"], &r["outcome"])
            );
        }
    }

    /// What a remote target does not take fails before the server is asked.
    #[test]
    fn remote_inference_options_are_checked_first() {
        let dir = tempfile::tempdir().unwrap();
        for (args, status, what) in [
            (&["--dry-run", "--store", "db"][..], 2, "--store"),
            (&[], 2, "--dry-run"),
            (&["--dry-run", "--storage", "layer"], 1, "graph storage"),
            (&["--dry-run", "--refresh-imports"], 1, "imports"),
            (&["--dry-run", "--imports", "fetch"], 1, "imports"),
            (&["--dry-run", "--max-inferred", "0"], 1, "--max-inferred"),
            (&["--dry-run", "--status"], 1, "materialization"),
        ] {
            let target = &[
                "graph",
                "reason",
                "run",
                "--server",
                "http://127.0.0.1:1",
                "--dataset",
                "ds",
            ];
            let output = invoke(dir.path(), &[target.as_slice(), args].concat());
            let stderr = expect(&output, status);
            assert!(stderr.contains(what), "{args:?}: {stderr}");
        }
    }

    /// A limit that was given is sent, also when it is the default of a local run, and an
    /// omitted one leaves the server's own.
    #[test]
    fn a_remote_preview_sends_the_limit_it_was_given() {
        const DISCOVERY: &str = r##"{"paths":{"/api/v1/datasets/{ds}/reasoning":{"post":{"parameters":[{"$ref":"#/components/parameters/dryRun"}]}}},"components":{"parameters":{"dryRun":{"name":"dryRun","in":"query"}}}}"##;
        let dir = tempfile::tempdir().unwrap();
        for (limit, sent) in [
            (None, Value::Null),
            (Some("50000000"), json!(50_000_000)),
            (Some("7"), json!(7)),
        ] {
            // the answer to the run is no preview, which fails the command after the request
            let probe = HttpProbe::responses(
                |n| Some(("200 OK", if n == 0 { DISCOVERY } else { "{}" })),
                "application/json",
            );
            let mut args = vec![
                "graph",
                "reason",
                "run",
                "--server",
                &probe.url,
                "--dataset",
                "ds",
                "--dry-run",
            ];
            if let Some(limit) = limit {
                args.extend(["--max-inferred", limit]);
            }
            expect(&invoke(dir.path(), &args), 1);
            let requests = probe.finish();
            assert_eq!(requests.len(), 2, "{requests:?}");
            assert!(
                requests[1]
                    .line
                    .starts_with("POST /api/v1/datasets/ds/reasoning?dryRun=true "),
                "{requests:?}"
            );
            let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
            assert_eq!(body["maxInferred"], sent, "{body}");
        }
    }

    /// An older server ignores the flag and materializes, so nothing is sent to one.
    #[test]
    fn a_server_without_reasoning_previews_receives_no_run() {
        let dir = tempfile::tempdir().unwrap();
        for discovery in [
            r#"{"paths":{"/api/v1/datasets/{ds}/reasoning":{"post":{"parameters":[{"name":"ds"}]}}}}"#,
            // a header of that name, a reference to one, and a reference to nothing
            r#"{"paths":{"/api/v1/datasets/{ds}/reasoning":{"post":{"parameters":[{"name":"dryRun","in":"header"}]}}}}"#,
            r##"{"paths":{"/api/v1/datasets/{ds}/reasoning":{"post":{"parameters":[{"$ref":"#/components/parameters/dryRun"}]}}},"components":{"parameters":{"dryRun":{"name":"dryRun","in":"header"}}}}"##,
            r##"{"paths":{"/api/v1/datasets/{ds}/reasoning":{"post":{"parameters":[{"$ref":"#/components/parameters/dryRun"}]}}}}"##,
            // a path with the parameter and without the operation
            r#"{"paths":{"/api/v1/datasets/{ds}/reasoning":{"get":{},"parameters":[{"name":"dryRun","in":"query"}]}}}"#,
            r#"{"paths":{}}"#,
        ] {
            let probe = HttpProbe::new(Some(("200 OK", discovery)));
            let args = [
                "graph",
                "reason",
                "run",
                "--server",
                &probe.url,
                "--dataset",
                "ds",
                "--dry-run",
            ];
            let output = invoke(dir.path(), &args);
            assert!(expect(&output, 1).contains("does not advertise"));
            assert!(output.stdout.is_empty());
            let requests = probe.finish();
            assert!(!requests.is_empty());
            assert!(
                requests
                    .iter()
                    .all(|r| r.line.starts_with("GET /api/v1/openapi.json ")),
                "{requests:?}"
            );
        }
    }
}
