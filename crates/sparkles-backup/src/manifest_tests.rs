use super::*;
use crate::{BlobRef, FileEntry};
use serde_json::json;

const PIECE: u64 = 100;

#[test]
fn future_chunker_refuses_with_incompatible_format() {
    let mut value = serde_json::to_value(good()).unwrap();
    value["files"][0]["chunker"] = json!("future-chunker/2");
    value["requires"] = json!(["future-chunker/2"]);
    let manifest = parse(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(
        validate(&manifest, PIECE, &[2]).unwrap_err().code(),
        Code::IncompatibleFormat
    );
}

fn hex64(c: char) -> String {
    c.to_string().repeat(64)
}

fn file(path: &str, sizes: &[u64]) -> FileEntry {
    FileEntry {
        path: path.into(),
        kind: sparkles_core::store::FileKind::Immutable,
        size: sizes.iter().sum(),
        sha256: hex64('a'),
        blobs: sizes
            .iter()
            .map(|s| BlobRef {
                id: hex64('b'),
                size: *s,
            })
            .collect(),
        chunker: None,
        definition: None,
    }
}

/// A manifest that validates.
fn good() -> Manifest {
    let mut m: Manifest = serde_json::from_value(json!({
        "format": 1, "kind": "sparkles-backup", "name": "b1",
        "id": "0b6e5c1a-0000-4000-8000-000000000001",
        "repositoryId": "7d0e5c1a-0000-4000-8000-000000000002",
        "dataset": {"name": "ds", "id": "3f1c9a2e-0000-4000-8000-000000000003", "type": "persistent"},
        "commit": {"seq": 4, "parent": 3, "ref": "commit:4", "timestamp": "2026-09-30T14:05:11.990Z",
                   "kind": "update", "inserted": 1, "deleted": 0, "quads": 3,
                   "generation": "gen-0001", "bulk": false, "exact": true},
        "generation": "gen-0001", "indexFormat": 2,
        "created": "2026-09-30T14:05:11.995Z", "completed": "2026-09-30T14:05:12.101Z",
        "millis": 106, "server": {"version": "0.1.0"}, "parent": null,
        "policy": null, "run": null, "note": null, "files": [],
        "stats": {"logicalBytes": 0, "addedBytes": 0, "files": 0, "blobs": 0,
                  "newBlobs": 0, "reusedBlobs": 0},
        "derived": {"text": null}, "encryption": null
    }))
    .unwrap();
    m.files = vec![
        file("CURRENT", &[8]),
        file("commits.bin", &[64]),
        file("gen-0001/spo.dat", &[100, 100, 7]),
        file("gen-0001/wal.log", &[0]),
    ];
    m
}

fn field_of(m: &Manifest) -> (Code, String) {
    let e = validate(m, PIECE, &[2]).unwrap_err();
    let body = e.body();
    (e.code(), body["field"].as_str().unwrap_or("").to_string())
}

#[test]
fn parse_refuses_what_it_cannot_read() {
    assert_eq!(parse(b"{}").unwrap_err().code(), Code::InvalidBackup);
    let big = vec![b' '; (MAX_MANIFEST_BYTES + 1) as usize];
    assert_eq!(parse(&big).unwrap_err().code(), Code::InvalidBackup);
    let m = good();
    assert_eq!(parse(&serde_json::to_vec(&m).unwrap()).unwrap(), m);
}

#[test]
fn paged_manifest_has_a_separate_registry_entry() {
    let framing = sparkles_core::formats::KINDS
        .iter()
        .find(|kind| kind.id == "backup-manifest-pages")
        .unwrap();
    assert_eq!(framing.writes, 1);
    assert_eq!(framing.reads, &[1]);
    assert_eq!(sparkles_core::formats::BACKUP_MANIFEST.writes, 2);
    assert!(pages::check_version_byte(framing.writes as u8).is_ok());
    assert!(pages::check_version_byte(2).is_err());
}

#[test]
fn large_retained_inventory_checks_paths_and_cancellation() {
    let mut m = good();
    m.requires.push(crate::history::FEATURE.into());
    let mut history = file("history.json", &[1]);
    history.kind = sparkles_core::store::FileKind::Meta;
    m.files.push(history);
    for i in 1..=4096 {
        let name = format!("gen-{i:04}");
        m.files.push(file(&format!("{name}/commit.json"), &[8]));
        m.files.push(file(&format!("{name}/meta.json"), &[8]));
        m.retained.push(crate::history::Generation {
            name,
            base_seq: 0,
            end_seq: m.commit.seq,
        });
    }
    m.generation = "gen-4096".into();
    let ctl = crate::Ctl::default();
    validate_controlled(&m, PIECE, &[2], &ctl).unwrap();
    let inventory = generation_files(&m, &ctl).unwrap();
    assert_eq!(inventory.len(), 4096);
    assert_eq!(inventory["gen-4096"]["meta.json"].size, 8);
    m.files.pop();
    assert_eq!(field_of(&m).0, Code::InvalidBackup);
    ctl.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(
        validate_controlled(&m, PIECE, &[2], &ctl)
            .unwrap_err()
            .is_cancelled()
    );
    assert!(
        crate::history::validate(&m, &HashSet::from(["history.json"]), false, &ctl)
            .unwrap_err()
            .is_cancelled()
    );
}

#[test]
fn a_good_manifest_validates() {
    validate(&good(), PIECE, &[2]).unwrap();
    assert_eq!(logical_size(&good()), 8 + 64 + 207);
    // captured after a compaction: the head commit is in the previous generation
    let mut m = good();
    m.generation = "gen-0002".into();
    for f in &mut m.files {
        f.path = f.path.replace("gen-0001/", "gen-0002/");
    }
    validate(&m, PIECE, &[2]).unwrap();
}

/// Astra r2 9: a branch backup of a `git/` tracking branch is written as format 2,
/// which older releases refuse by its version, and the format matches the name.
#[test]
fn hierarchical_branch_names_need_manifest_format_two() {
    let branch = |name: &str| sparkles_core::store::BackupBranch {
        dataset_id: uuid::Uuid::new_v4(),
        id: good().dataset.id,
        name: name.into(),
        next_ordinal: 2,
    };
    for (name, format, ok) in [
        ("git/origin/main", 2, true),
        ("git/origin/main", 1, false),
        ("dev", 1, true),
        ("dev", 2, false),
    ] {
        let mut m = good();
        m.dataset.branch = Some(branch(name));
        m.format = format;
        assert_eq!(
            manifest_format(Some(name)),
            if name == "dev" { 1 } else { 2 }
        );
        assert_eq!(
            validate(&m, PIECE, &[2]).is_ok(),
            ok,
            "{name} format {format}"
        );
        let bytes = serde_json::to_vec(&m).unwrap();
        assert!(parse(&bytes).is_ok(), "{name} format {format} parses");
    }
    let mut m = good();
    m.format = 3;
    assert!(parse(&serde_json::to_vec(&m).unwrap()).is_err());
}

/// A22: the control feature and the jobs settings need the checkpoint, and the
/// checkpoint needs the feature (spec C26 §7.3).
#[test]
fn the_control_closure_needs_the_checkpoint_and_the_feature() {
    let with = |paths: &[&str], feature: bool| {
        let mut m = good();
        for (i, p) in paths.iter().enumerate() {
            m.files.push(file(p, &[40 + i as u64]));
        }
        if feature {
            m.requires.push("control/1".into());
        }
        validate(&m, PIECE, &[2])
    };
    with(&["control.bin", "jobs.json"], true).unwrap();
    with(&["control.bin"], true).unwrap();
    assert!(with(&["jobs.json"], true).is_err());
    assert!(with(&["jobs.json"], false).is_err());
    assert!(with(&[], true).is_err());
    assert!(with(&["control.bin"], false).is_err());
    assert!(with(&["control.log", "control.bin"], true).is_err());
}

#[test]
fn configuration_history_requires_immutable_digest_named_primary_files() {
    let lineage = "0b6e5c1a-0000-4000-8000-000000000001";
    let mut manifest = good();
    let mut generation = file(
        &format!("evidence-history/{lineage}/generations/{}.json", hex64('a')),
        &[33],
    );
    generation.kind = sparkles_core::store::FileKind::Immutable;
    generation.sha256 = hex64('a');
    manifest.files.push(file("managed.json", &[32]));
    manifest.files.push(generation);
    assert!(validate(&manifest, PIECE, &[2]).is_err());
    manifest
        .requires
        .push("evidence-configuration-history/1".into());
    validate(&manifest, PIECE, &[2]).unwrap();
    let original = manifest.clone();
    manifest.files.last_mut().unwrap().kind = sparkles_core::store::FileKind::Meta;
    assert!(validate(&manifest, PIECE, &[2]).is_err());
    manifest = original.clone();
    manifest.files.last_mut().unwrap().sha256 = hex64('b');
    assert!(validate(&manifest, PIECE, &[2]).is_err());
    manifest = original.clone();
    manifest.files.retain(|file| file.path != "managed.json");
    assert!(validate(&manifest, PIECE, &[2]).is_err());
    manifest = good();
    manifest
        .requires
        .push("evidence-configuration-history/1".into());
    assert!(validate(&manifest, PIECE, &[2]).is_err());
}

#[test]
fn hostile_paths_are_refused() {
    for p in [
        "../x",
        "gen-0001/../../x",
        "/etc/passwd",
        "gen-0002/spo.dat",
        "text/meta.json",
        "sparkles.lock",
        "gen-0001/a/b",
    ] {
        let mut m = good();
        m.files[2].path = p.into();
        assert_eq!(
            field_of(&m),
            (Code::InvalidBackup, "files[2].path".into()),
            "{p}"
        );
    }
    let mut m = good();
    m.files[3].path = "gen-0001/spo.dat".into();
    assert_eq!(field_of(&m), (Code::InvalidBackup, "files[3].path".into()));
    let mut m = good();
    m.files.remove(0);
    assert_eq!(field_of(&m), (Code::InvalidBackup, "files".into()));
}

#[test]
fn sizes_and_ids_are_checked() {
    let mut m = good();
    m.files[2].size += 1;
    assert_eq!(field_of(&m), (Code::InvalidBackup, "files[2].size".into()));
    let mut m = good();
    m.files[2].blobs[0].size = PIECE + 1;
    m.files[2].size += 1;
    assert_eq!(
        field_of(&m),
        (Code::InvalidBackup, "files[2].blobs[0].size".into())
    );
    let mut m = good();
    m.files[1].blobs[0].id = "ABC".into();
    assert_eq!(
        field_of(&m),
        (Code::InvalidBackup, "files[1].blobs[0].id".into())
    );
    let mut m = good();
    m.files[1].blobs[0].id = hex64('B');
    assert_eq!(
        field_of(&m),
        (Code::InvalidBackup, "files[1].blobs[0].id".into())
    );
    let mut m = good();
    m.files[1].sha256 = "x".into();
    assert_eq!(
        field_of(&m),
        (Code::InvalidBackup, "files[1].sha256".into())
    );
    let mut m = good();
    m.files[1].blobs.clear();
    m.files[1].size = 0;
    assert_eq!(field_of(&m), (Code::InvalidBackup, "files[1].blobs".into()));
    // sizes that overflow when summed
    let mut m = good();
    m.files[1].blobs = vec![
        BlobRef {
            id: hex64('c'),
            size: u64::MAX,
        },
        BlobRef {
            id: hex64('c'),
            size: 1,
        },
    ];
    assert_eq!(
        validate(&m, u64::MAX, &[2]).unwrap_err().code(),
        Code::InvalidBackup
    );
}

/// A manifest field and a change that breaks it.
type Case = (&'static str, Box<dyn Fn(&mut Manifest)>);

#[test]
fn identity_and_commit_fields_are_checked() {
    let cases: Vec<Case> = vec![
        ("kind", Box::new(|m| m.kind = "other".into())),
        ("format", Box::new(|m| m.format = 2)),
        ("name", Box::new(|m| m.name = "../b".into())),
        ("dataset.id", Box::new(|m| m.dataset.id = uuid::Uuid::nil())),
        ("dataset.name", Box::new(|m| m.dataset.name.clear())),
        ("generation", Box::new(|m| m.generation = "gen-1".into())),
        (
            "commit.generation",
            Box::new(|m| m.commit.generation = "gen-0002".into()),
        ),
        (
            "commit.ref",
            Box::new(|m| m.commit.reference = "commit:5".into()),
        ),
        ("commit.parent", Box::new(|m| m.commit.parent = None)),
        (
            "commit.timestamp",
            Box::new(|m| m.commit.timestamp = "yesterday".into()),
        ),
        (
            "encryption",
            Box::new(|m| m.encryption = Some(json!({"scheme": "age"}))),
        ),
    ];
    for (field, f) in cases {
        let mut m = good();
        f(&mut m);
        assert_eq!(field_of(&m), (Code::InvalidBackup, field.into()), "{field}");
    }
    let mut m = good();
    m.commit.seq = 0;
    m.commit.reference = "commit:0".into();
    m.commit.parent = None;
    validate(&m, PIECE, &[2]).unwrap();
}

/// A backup of a generation with an index feature this build does not read is
/// refused before anything is written, naming the feature (spec X11 §7.3).
#[test]
fn an_unknown_index_feature_is_incompatible() {
    let mut m = good();
    m.index_format = sparkles_core::builder::FORMAT_VERSION;
    m.index_features = vec!["fsst-vocab".into()];
    validate(&m, PIECE, sparkles_core::formats::READABLE_INDEX_FORMATS).unwrap();
    m.index_features.push("zz-future".into());
    let e = validate(&m, PIECE, sparkles_core::formats::READABLE_INDEX_FORMATS).unwrap_err();
    assert_eq!(e.code(), Code::IncompatibleFormat);
    assert!(e.to_string().contains("`zz-future`"), "{e}");
}

#[test]
fn a_newer_index_format_is_incompatible() {
    let mut m = good();
    m.index_format = sparkles_core::formats::INDEX.reads.last().unwrap() + 1;
    let e = validate(&m, PIECE, sparkles_core::formats::READABLE_INDEX_FORMATS).unwrap_err();
    assert_eq!(e.code(), Code::IncompatibleFormat);
    assert_eq!(e.http_status(), 422);
    let v = *sparkles_core::formats::INDEX.reads.last().unwrap();
    let reads = sparkles_core::formats::READABLE_INDEX_FORMATS
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    assert!(
        e.message()
            .contains(&format!("index format {}, written by Sparkles", v + 1))
            && e.message().contains(&format!("this build reads {reads}:")),
        "{e}"
    );
}
/// `good()` with view definitions `names`, announced by `requires`.
fn with_views(names: &[&str]) -> Manifest {
    let mut m = good();
    m.requires = vec!["definitions".into()];
    for n in names {
        let mut f = file(&format!("views/{n}/view.json"), &[40]);
        f.kind = sparkles_core::store::FileKind::Meta;
        f.definition = Some(crate::DefinitionRef {
            kind: "view".into(),
            format: 1,
            required: true,
        });
        m.files.push(f);
    }
    m
}

#[test]
fn definition_entries_validate() {
    let m = with_views(&["a", "b-2"]);
    validate(&m, PIECE, &[2]).unwrap();
    assert_eq!(restored_files(&m).len(), m.files.len());
    // the serialized entry carries its kind and version, and no default member
    let v = serde_json::to_value(&m.files[4]).unwrap();
    assert_eq!(v["definition"], json!({"kind": "view", "format": 1}));
    // a manifest without definitions serializes as before
    let v = serde_json::to_value(good()).unwrap();
    assert!(v.get("requires").is_none() && v["files"][0].get("definition").is_none());
}

#[test]
fn hostile_definition_entries_are_refused() {
    let n = good().files.len();
    let cases: Vec<Case> = vec![
        (
            "traversal",
            Box::new(move |m| m.files[n].path = "views/../../etc/view.json".into()),
        ),
        (
            "nested",
            Box::new(move |m| m.files[n].path = "views/a/b/view.json".into()),
        ),
        (
            "other file",
            Box::new(move |m| m.files[n].path = "views/a/paused.json".into()),
        ),
        (
            "absolute",
            Box::new(move |m| m.files[n].path = "/views/a/view.json".into()),
        ),
        (
            "generation",
            Box::new(move |m| m.files[n].path = "gen-0001/view.json".into()),
        ),
        (
            "duplicate",
            Box::new(move |m| m.files[n + 1].path = "views/a/view.json".into()),
        ),
        (
            "not meta",
            Box::new(move |m| m.files[n].kind = sparkles_core::store::FileKind::Immutable),
        ),
        (
            "too large",
            Box::new(move |m| {
                m.files[n].size = MAX_DEFINITION_BYTES + 1;
                m.files[n].blobs = vec![BlobRef {
                    id: hex64('b'),
                    size: MAX_DEFINITION_BYTES + 1,
                }];
            }),
        ),
        (
            "version 0",
            Box::new(move |m| m.files[n].definition.as_mut().unwrap().format = 0),
        ),
        ("unannounced", Box::new(|m| m.requires.clear())),
    ];
    for (what, f) in cases {
        let mut m = with_views(&["a", "b"]);
        f(&mut m);
        let e = validate(&m, MAX_DEFINITION_BYTES + 1, &[2]).unwrap_err();
        assert_eq!(e.code(), Code::InvalidBackup, "{what}: {e}");
    }
    // an older reader ignores `definition` and `requires`, so it sees a plain file
    // path that it does not allow, and refuses the backup before writing anything
    let mut m = with_views(&["a"]);
    m.files[n].definition = None;
    assert_eq!(
        field_of(&m),
        (Code::InvalidBackup, format!("files[{n}].path"))
    );
}

#[test]
fn unknown_definition_semantics_are_refused_or_skipped() {
    let n = good().files.len();
    // a newer definition file version
    let mut m = with_views(&["a"]);
    m.files[n].definition.as_mut().unwrap().format = 2;
    let e = validate(&m, PIECE, &[2]).unwrap_err();
    assert_eq!(e.code(), Code::IncompatibleFormat, "{e}");
    assert!(e.message().contains("views/a/view.json"), "{e}");
    // an unknown required kind
    let mut m = with_views(&["a"]);
    m.files[n].path = "analyses/a/analysis.json".into();
    m.files[n].definition.as_mut().unwrap().kind = "analysis".into();
    let e = validate(&m, PIECE, &[2]).unwrap_err();
    assert_eq!(e.code(), Code::IncompatibleFormat, "{e}");
    assert!(e.message().contains("\"analysis\""), "{e}");
    // the same kind, not required: validated as a plain path and left out
    m.files[n].definition.as_mut().unwrap().required = false;
    validate(&m, PIECE, &[2]).unwrap();
    assert_eq!(restored_files(&m).len(), n);
    m.files[n].path = "analyses/../x".into();
    assert_eq!(
        validate(&m, PIECE, &[2]).unwrap_err().code(),
        Code::InvalidBackup
    );
    // an unknown manifest feature
    let mut m = with_views(&["a"]);
    m.requires.push("retained-history".into());
    let e = validate(&m, PIECE, &[2]).unwrap_err();
    assert_eq!(e.code(), Code::IncompatibleFormat, "{e}");
    assert!(e.message().contains("retained-history"), "{e}");
}

#[test]
fn branch_provenance_is_validated_without_breaking_legacy_manifests() {
    let mut m = good();
    assert!(m.dataset.branch.is_none());
    assert!(m.dataset.next_ordinal.is_none());
    for next in [0, 65_537] {
        m.dataset.next_ordinal = Some(next);
        assert_eq!(field_of(&m).1, "dataset.nextOrdinal");
    }
    for next in [1, 65_536] {
        m.dataset.next_ordinal = Some(next);
        validate(&m, PIECE, &[2]).unwrap();
    }
    m.dataset.next_ordinal = None;
    m.dataset.branch = Some(sparkles_core::store::BackupBranch {
        dataset_id: uuid::Uuid::new_v4(),
        id: m.dataset.id,
        name: "work".into(),
        next_ordinal: 2,
    });
    validate(&m, PIECE, &[2]).unwrap();
    for next in [0, 1, 65_537] {
        m.dataset.branch.as_mut().unwrap().next_ordinal = next;
        assert_eq!(field_of(&m).1, "dataset.branch");
    }
    m.dataset.branch.as_mut().unwrap().next_ordinal = 2;
    m.dataset.branch.as_mut().unwrap().name = "main".into();
    assert_eq!(field_of(&m).1, "dataset.branch");
    m.dataset.branch.as_mut().unwrap().name = "work".into();
    m.dataset.branch.as_mut().unwrap().id = uuid::Uuid::new_v4();
    assert_eq!(field_of(&m).1, "dataset.branch");
}

#[tokio::test]
async fn paged_manifest_roundtrip_and_version_refusal() {
    use object_store::{ObjectStoreExt, memory::InMemory};
    let security = crate::security::Security::default();
    let mut m = good();
    let (body, cached) = encode(&m, &security, &Default::default()).unwrap();
    assert_eq!(cached.unwrap(), serde_json::to_vec(&m).unwrap());
    assert!(body.content_length() < 4096);
    m.files[2] = file("gen-0001/spo.dat", &vec![PIECE; 210_000]);
    let (body, cached) = encode(&m, &security, &Default::default()).unwrap();
    assert!(cached.is_none());
    assert!(body.content_length() as u64 > MAX_MANIFEST_BYTES);
    let store = InMemory::new();
    let key = manifest_key(&m.name);
    store.put(&key, body).await.unwrap();
    let (decoded, mut stored) = read_manifest(store.get(&key).await.unwrap(), &m.name, &security)
        .await
        .unwrap();
    assert_eq!(decoded.files, m.files);
    validate(&decoded, PIECE, &[2]).unwrap();
    stored[4] = 99;
    assert_eq!(parse(&stored).unwrap_err().code(), Code::IncompatibleFormat);
    stored[4] = 1;
    stored.pop();
    assert!(parse(&stored).is_err());
    stored.fill(b' ');
    store.put(&key, stored.into()).await.unwrap();
    assert!(
        read_manifest(store.get(&key).await.unwrap(), &m.name, &security)
            .await
            .is_err()
    );
}

#[test]
fn generated_addresses_require_the_feature_and_a_canonical_generation() {
    let mut m = good();
    m.files[0].blobs[0].id.push_str(".v1.1");
    assert_eq!(field_of(&m).1, "requires");
    m.requires.push(GENERATION.into());
    validate(&m, PIECE, &[2]).unwrap();
    for suffix in [
        "",
        ".v2.1",
        ".v1.0",
        ".v1.01",
        ".v1.+1",
        ".v1.18446744073709551616",
    ] {
        m.files[0].blobs[0].id = format!("{}{suffix}", hex64('b'));
        assert_eq!(field_of(&m).0, Code::InvalidBackup);
    }
}
