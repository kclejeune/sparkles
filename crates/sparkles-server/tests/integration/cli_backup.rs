//! N-Quads dumps and repository backups through the installed CLI.

use super::common::{self, stderr, stdout};

use serde_json::Value as J;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(any(not(feature = "backup-encryption"), unix))]
use std::process::{Child, Stdio};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn private_key(path: &Path, bytes: &[u8]) {
    // Printable raw keys are refused as likely passwords, so write hex.
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(path, hex).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
#[cfg(not(feature = "backup-encryption"))]
fn backup_repo_refuses_encryption_before_provider_access() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let repo = h.join("encrypted");
    let missing = h.join("missing-key");
    let o = expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "enc",
            "--path",
            s(&repo),
            "--encrypt",
            "--key-file",
            s(&missing),
            "--single-key-ok",
        ],
        1,
    );
    assert!(stderr(&o).contains("backup-encryption"));
    assert!(!repo.exists());
    let nested = expect(h, &["backup", "repo", "key", "list", "--repo", "enc"], 1);
    assert!(stderr(&nested).contains("backup-encryption"));
}

#[test]
#[cfg(not(feature = "backup-encryption"))]
fn encrypted_configuration_is_rejected_by_the_server_without_opening_it() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let config = h.join("encrypted.toml");
    std::fs::write(&config,format!("version=1\n[repositories.enc]\ntype='fs'\npath='{}'\n[repositories.enc.encryption]\nkeys=[{{label='online',key={{source='file',path='{}'}}}}]\n",h.join("encrypted").display(),h.join("missing-key").display())).unwrap();
    let o = expect(
        h,
        &[
            "serve",
            "--port",
            "0",
            "--data-dir",
            s(&h.join("data")),
            "--backup-config",
            s(&config),
        ],
        1,
    );
    assert!(stderr(&o).contains("backup-encryption"), "{}", stderr(&o));
    assert!(!h.join("encrypted").exists());
}

#[test]
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn encrypted_cli_roundtrip_rotation_and_independent_recovery() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let repo = h.join("encrypted");
    let key = h.join("online-key");
    private_key(&key, &[61; 32]);
    let phrase = h.join("offline-phrase");
    private_key(&phrase, b"exact offline recovery\n");
    let refused = expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "enc",
            "--path",
            s(&repo),
            "--encrypt",
            "--key-file",
            s(&key),
        ],
        1,
    );
    assert!(stderr(&refused).contains("single-key-ok"));
    assert!(!repo.exists());
    expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "enc",
            "--path",
            s(&repo),
            "--encrypt",
            "--key-file",
            s(&key),
            "--single-key-ok",
        ],
        0,
    );
    let db = database(h);
    expect(
        h,
        &[
            "backup", "create", "--store", &db, "--repo", "enc", "--name", "b1",
        ],
        0,
    );
    expect(
        h,
        &["backup", "repo", "verify", "enc", "--level", "data"],
        0,
    );
    let added = json_of(&expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "add",
            "--repo",
            "enc",
            "--passphrase-file",
            s(&phrase),
            "--key-label",
            "offline",
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(added["slots"].as_array().unwrap().len(), 1);
    let again = json_of(&expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "add",
            "--repo",
            "enc",
            "--passphrase-file",
            s(&phrase),
            "--key-label",
            "offline",
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(added, again);
    let slots = json_of(&expect(
        h,
        &[
            "backup", "repo", "key", "list", "--repo", "enc", "--format", "json",
        ],
        0,
    ));
    let online = slots["slots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["source"] == "file")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::rename(&key, h.join("online-key-offline")).unwrap();
    expect(h, &["backup", "list", "--repo", "enc"], 1);
    let restored = h.join("restored");
    expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            "enc",
            "b1",
            "--to",
            s(&restored),
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        0,
    );
    assert_eq!(count(h, &restored), 2);
    let wrong = h.join("wrong-key");
    private_key(&wrong, &[62; 32]);
    expect(
        h,
        &[
            "backup",
            "list",
            "--repo",
            "enc",
            "--repository-key-file",
            s(&wrong),
        ],
        1,
    );
    expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "remove",
            "--yes",
            "--repo",
            "enc",
            "--slot",
            &online,
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "rotate-master",
            "--repo",
            "enc",
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "create",
            "--store",
            &db,
            "--repo",
            "enc",
            "--name",
            "b2",
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "retire",
            "--yes",
            "--repo",
            "enc",
            "--epoch",
            "1",
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        1,
    );
    expect(
        h,
        &[
            "backup",
            "delete",
            "--yes",
            "--repo",
            "enc",
            "b1",
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        0,
    );
    // Age native blob mtimes deterministically; GC still retains referenced blobs.
    let mut blob_dirs = vec![repo.join("blobs")];
    while let Some(directory) = blob_dirs.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                blob_dirs.push(path);
            } else {
                std::fs::File::open(path)
                    .unwrap()
                    .set_times(
                        std::fs::FileTimes::new().set_modified(
                            std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1),
                        ),
                    )
                    .unwrap();
            }
        }
    }
    expect(
        h,
        &[
            "backup",
            "repo",
            "gc",
            "--yes",
            "enc",
            "--grace",
            "1s",
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "retire",
            "--yes",
            "--repo",
            "enc",
            "--epoch",
            "1",
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "repo",
            "verify",
            "enc",
            "--level",
            "data",
            "--repository-passphrase-file",
            s(&phrase),
            "--repository-key-label",
            "offline",
        ],
        0,
    );
    let config = std::fs::read_to_string(h.join("config/sparkles/backup.toml")).unwrap();
    assert!(!config.contains("exact offline recovery"));
    assert!(!config.contains("offline-phrase")); // independent recovery input was never persisted online
    let mut todo = vec![repo];
    while let Some(path) = todo.pop() {
        for file in std::fs::read_dir(path).unwrap().flatten() {
            if file.path().is_dir() {
                todo.push(file.path());
                continue;
            }
            let bytes = std::fs::read(file.path()).unwrap();
            assert!(!bytes.windows(5).any(|w| w == b"urn:a"));
            assert!(!bytes.windows(22).any(|w| w == b"exact offline recovery"));
        }
    }
}

#[test]
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn recovery_identity_restores_read_only_and_follows_the_key_policy() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let key = h.join("online-key");
    private_key(&key, &[63; 32]);
    let generate = |suite: &str, code: i32| {
        let (identity, recipient) = (
            h.join(format!("{suite}.identity")),
            h.join(format!("{suite}.recipient")),
        );
        let output = expect(
            h,
            &[
                "backup",
                "repo",
                "key",
                "generate",
                "--identity-file",
                s(&identity),
                "--recipient-file",
                s(&recipient),
                "--suite",
                suite,
                "--format",
                "json",
            ],
            code,
        );
        (identity, recipient, output)
    };
    let (identity, recipient, output) = generate("ml-kem-1024", 0);
    let made = json_of(&output);
    assert_eq!(made["suite"], "ml-kem-1024");
    let mode = std::fs::metadata(&identity).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let identity_text = std::fs::read_to_string(&identity).unwrap();
    let secret = identity_text.trim_end().rsplit(' ').next().unwrap();
    assert!(!stdout(&output).contains(secret) && !stderr(&output).contains(secret));
    // A second run never replaces an identity.
    generate("ml-kem-1024", 1);
    assert_eq!(std::fs::read_to_string(&identity).unwrap(), identity_text);
    let (_, classical, output) = generate("p384", 0);
    assert!(stderr(&output).contains("quantum"));

    let repo = h.join("encrypted");
    let add = |recipient: &Path, code: i32| {
        expect(
            h,
            &[
                "backup",
                "repo",
                "add",
                "enc",
                "--path",
                s(&repo),
                "--encrypt",
                "--key-file",
                s(&key),
                "--recipient-file",
                s(recipient),
                "--key-policy",
                "cnsa-2.0",
            ],
            code,
        )
    };
    let refused = add(&classical, 1);
    assert!(
        stderr(&refused).contains("cnsa-2.0"),
        "{}",
        stderr(&refused)
    );
    assert!(!repo.join("sparkles-repo.json").exists());
    add(&recipient, 0);
    let slots = json_of(&expect(
        h,
        &[
            "backup", "repo", "key", "list", "--repo", "enc", "--format", "json",
        ],
        0,
    ));
    let slots = slots["slots"].as_array().unwrap();
    assert_eq!(slots.len(), 2);
    assert!(slots.iter().any(|slot| slot["kekId"] == made["kekId"]));
    // The policy in the config file also governs later slots.
    let added = expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "add",
            "--repo",
            "enc",
            "--recipient-file",
            s(&classical),
            "--key-label",
            "classical",
        ],
        1,
    );
    assert!(stderr(&added).contains("cnsa-2.0"), "{}", stderr(&added));
    let db = database(h);
    let create = [
        "backup", "create", "--store", &db, "--repo", "enc", "--name", "b1",
    ];
    expect(h, &create, 0);
    expect(
        h,
        &["backup", "repo", "key", "rotate-master", "--repo", "enc"],
        0,
    );

    std::fs::remove_file(&key).unwrap();
    let with_identity = ["--repository-identity-file", s(&identity)];
    let restored = h.join("restored");
    let restore = [
        "backup",
        "restore",
        "--yes",
        "--repo",
        "enc",
        "b1",
        "--to",
        s(&restored),
    ];
    expect(h, &[&restore[..], &with_identity].concat(), 0);
    assert_eq!(count(h, &restored), 2);
    let rotate = ["backup", "repo", "key", "rotate-master", "--repo", "enc"];
    for command in [&create[..], &rotate[..]] {
        let refused = expect(h, &[command, &with_identity].concat(), 1);
        assert!(!stderr(&refused).contains(secret));
    }
    let config = std::fs::read_to_string(h.join("config/sparkles/backup.toml")).unwrap();
    assert!(config.contains("cnsa-2.0"));
    assert!(!config.contains(secret));

    // A config that names only the identity is read-only without saying so, and a key
    // given for one command makes the repository writable again.
    let mut file = sparkles::backup::config::ConfigFile::parse(&config).unwrap();
    let table = file.repositories.get_mut("enc").unwrap();
    let encryption = table.encryption.as_mut().unwrap();
    encryption.recipients.clear();
    encryption.keys = vec![sparkles::backup::config::KeyInput {
        label: "restore".into(),
        key: sparkles::backup::config::KeySource::IdentityFile {
            path: s(&identity).into(),
        },
    }];
    assert!(!table.readonly);
    std::fs::write(
        h.join("config/sparkles/backup.toml"),
        file.to_text().unwrap(),
    )
    .unwrap();
    let listed = json_of(&expect(
        h,
        &["backup", "repo", "list", "--format", "json"],
        0,
    ));
    assert_eq!(listed["repositories"][0]["readonly"], true);
    let create = [
        "backup", "create", "--store", &db, "--repo", "enc", "--name", "b2",
    ];
    expect(h, &create, 1);
    private_key(&key, &[63; 32]);
    let with_key = ["--repository-key-file", s(&key)];
    expect(h, &[&create[..], &with_key].concat(), 0);
}

#[test]
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn write_only_repository_backs_up_without_reading_and_recovers_with_an_identity() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let key = h.join("writer-key");
    private_key(&key, &[64; 32]);
    let generate = |name: &str| {
        let (identity, recipient) = (
            h.join(format!("{name}.identity")),
            h.join(format!("{name}.recipient")),
        );
        let args = [
            "backup",
            "repo",
            "key",
            "generate",
            "--identity-file",
            s(&identity),
            "--recipient-file",
            s(&recipient),
            "--format",
            "json",
        ];
        let made = json_of(&expect(h, &args, 0));
        (
            identity,
            recipient,
            made["kekId"].as_str().unwrap().to_owned(),
        )
    };
    let (identity, recipient, kek_id) = generate("first");
    let repo = h.join("encrypted");
    let add = [
        "backup",
        "repo",
        "add",
        "enc",
        "--path",
        s(&repo),
        "--encrypt",
        "--write-only",
        "--key-file",
        s(&key),
        "--key-policy",
        "cnsa-2.0",
    ];
    // Without a recipient nobody could read the backups.
    expect(h, &add, 2);
    let add = [&add[..], &["--recipient-file", s(&recipient)]].concat();
    let refused = expect(h, &add, 1);
    assert!(stderr(&refused).contains("--single-key-ok"));
    assert!(!repo.exists());
    expect(h, &[&add[..], &["--single-key-ok"]].concat(), 0);
    let db = database(h);
    let create = |name: &str| {
        let args = [
            "backup", "create", "--store", &db, "--repo", "enc", "--name", name,
        ];
        expect(h, &args, 0);
    };
    create("b1");
    expect(h, &["backup", "repo", "verify", "enc"], 0);
    let restored = h.join("restored");
    let restore = [
        "backup",
        "restore",
        "--yes",
        "--repo",
        "enc",
        "b1",
        "--to",
        s(&restored),
    ];
    let verify = ["backup", "repo", "verify", "enc", "--level", "data"];
    for args in [&restore[..], &verify[..]] {
        let refused = expect(h, args, 1);
        let message = stderr(&refused);
        assert!(message.contains("recovery identity"), "{message}");
    }
    assert!(!restored.exists());
    let with_identity = ["--repository-identity-file", s(&identity)];
    expect(h, &[&verify[..], &with_identity].concat(), 0);
    expect(h, &[&restore[..], &with_identity].concat(), 0);
    assert_eq!(count(h, &restored), 2);

    // The recipients change with the epoch, to the ones in the config file.
    let (second, other, other_id) = generate("second");
    let list = [
        "backup", "repo", "key", "list", "--repo", "enc", "--format", "json",
    ];
    let listed = |epoch: u64| {
        let slots = json_of(&expect(h, &list, 0));
        let slots = slots["slots"].as_array().unwrap().clone();
        slots
            .into_iter()
            .filter(|slot| slot["epoch"] == epoch && slot["source"] == "recipient")
            .map(|slot| slot["kekId"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(listed(1), [kek_id]);
    let refused = expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "add",
            "--repo",
            "enc",
            "--recipient-file",
            s(&other),
            "--key-label",
            "second",
        ],
        1,
    );
    assert!(stderr(&refused).contains("rotated"));
    let config = h.join("config/sparkles/backup.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("write_only = true"));
    std::fs::write(&config, text.replace(s(&recipient), s(&other))).unwrap();
    expect(
        h,
        &["backup", "repo", "key", "rotate-master", "--repo", "enc"],
        0,
    );
    assert_eq!(listed(2), [other_id]);
    create("b2");
    let to = |name: &str| h.join(format!("restored-{name}"));
    let restore = |name: &str, extra: &[&str], code: i32| {
        let target = to(name);
        let args = [
            "backup",
            "restore",
            "--yes",
            "--repo",
            "enc",
            name,
            "--to",
            s(&target),
        ];
        expect(h, &[&args[..], extra].concat(), code);
        assert_eq!(target.exists(), code == 0);
    };
    restore("b2", &["--repository-identity-file", s(&second)], 0);
    // An earlier identity needs the writer key beside it, which opens the repository.
    restore("b1", &with_identity, 1);
    let both = [&with_identity[..], &["--repository-key-file", s(&key)]].concat();
    restore("b1", &both, 0);
}

#[test]
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn a_labelled_passphrase_beside_an_identity_reads_a_write_only_repository() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let (key, phrase) = (h.join("writer-key"), h.join("phrase"));
    let second_phrase = h.join("second-phrase");
    private_key(&key, &[65; 32]);
    private_key(&phrase, b"exact writer recovery");
    private_key(&second_phrase, b"second writer recovery");
    let (identity, recipient) = (h.join("identity"), h.join("recipient"));
    let repo = h.join("encrypted");
    let run = |args: &[&[&str]], code: i32| expect(h, &args.concat(), code);
    let files = [
        "--identity-file",
        s(&identity),
        "--recipient-file",
        s(&recipient),
    ];
    run(&[&["backup", "repo", "key", "generate"], &files], 0);
    let add = [
        "backup",
        "repo",
        "add",
        "enc",
        "--path",
        s(&repo),
        "--encrypt",
    ];
    let keys = [
        "--write-only",
        "--key-file",
        s(&key),
        "--recipient-file",
        s(&recipient),
        "--single-key-ok",
    ];
    run(&[&add, &keys], 0);
    let db = database(h);
    let create = ["backup", "create", "--store", &db, "--repo", "enc"];
    run(&[&create, &["--name", "b1"]], 0);
    let slot = ["--passphrase-file", s(&phrase), "--key-label", "offline"];
    run(
        &[&["backup", "repo", "key", "add", "--repo", "enc"], &slot],
        0,
    );
    // This slot has the label that a first identity file would otherwise be given.
    let second = ["--passphrase-file", s(&second_phrase)];
    let second_label = ["--key-label", "identity-1"];
    let add_second = ["backup", "repo", "key", "add", "--repo", "enc"];
    run(&[&add_second, &second, &second_label], 0);
    std::fs::rename(&key, h.join("unavailable-key")).unwrap();

    let restored = h.join("restored");
    let restore = ["backup", "restore", "--yes", "--repo", "enc", "b1", "--to"];
    let phrase = ["--repository-passphrase-file", s(&phrase)];
    let identity = ["--repository-identity-file", s(&identity)];
    let label = ["--repository-key-label", "offline"];
    // The label names the passphrase's slot, and never the identity.
    run(&[&restore, &[s(&restored)], &phrase, &identity], 1);
    run(&[&restore, &[s(&restored)], &phrase, &label], 1);
    assert!(!restored.exists());
    run(&[&restore, &[s(&restored)], &phrase, &identity, &label], 0);
    assert_eq!(count(h, &restored), 2);
    // With two other keys the label stays ambiguous.
    let other = h.join("unavailable-key");
    let both = ["--repository-key-file", s(&other)];
    let verify = ["backup", "repo", "verify", "enc", "--level", "data"];
    let refused = run(&[&verify, &phrase, &both, &identity, &label], 1);
    assert!(stderr(&refused).contains("exactly one"));
    run(&[&verify, &identity, &label], 0);
    let second = ["--repository-passphrase-file", s(&second_phrase)];
    let second_label = ["--repository-key-label", "identity-1"];
    run(&[&verify, &second, &identity, &second_label], 0);
    run(&[&verify, &identity, &second_label], 0);
}

/// The binary with its home, config and cache directories inside `home`.
#[test]
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn encrypted_cli_resolves_env_credential_command_and_refuses_dataset_keys() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let repo = h.join("encrypted");
    let credentials = h.join("credentials");
    std::fs::create_dir(&credentials).unwrap();
    private_key(&credentials.join("online"), &[77; 32]);
    let command = h.join("provider");
    std::fs::write(
        &command,
        "#!/bin/sh\nprintf '4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d'\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
    let run = |args: &[&str]| {
        let o = sparkles(h)
            .env("F11_TEST_KEY", "4d".repeat(32))
            .env("CREDENTIALS_DIRECTORY", &credentials)
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{args:?}: {}", stderr(&o));
        o
    };
    run(&[
        "backup",
        "repo",
        "add",
        "enc",
        "--path",
        s(&repo),
        "--encrypt",
        "--key-env",
        "F11_TEST_KEY",
        "--single-key-ok",
    ]);
    let recovery_file = h.join("env-recovery-key");
    private_key(&recovery_file, &[77; 32]);
    let recovered = sparkles(h)
        .env_remove("F11_TEST_KEY")
        .args([
            "backup",
            "repo",
            "key",
            "list",
            "--repo",
            "enc",
            "--repository-key-file",
            s(&recovery_file),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(recovered.status.success(), "{}", stderr(&recovered));
    assert!(
        json_of(&recovered)["slots"]
            .as_array()
            .unwrap()
            .iter()
            .all(|slot| slot["source"] == "env")
    );
    let db = database(h);
    run(&[
        "backup",
        "create",
        "--store",
        &db,
        "--repo",
        "enc",
        "--name",
        "env-backup",
    ]);
    let restored = h.join("env-recovered");
    let recovered = sparkles(h)
        .env_remove("F11_TEST_KEY")
        .args([
            "backup",
            "restore",
            "--yes",
            "--repo",
            "enc",
            "env-backup",
            "--to",
            s(&restored),
            "--repository-key-file",
            s(&recovery_file),
        ])
        .output()
        .unwrap();
    assert!(recovered.status.success(), "{}", stderr(&recovered));
    assert_eq!(count(h, &restored), 2);
    run(&[
        "backup",
        "repo",
        "key",
        "add",
        "--repo",
        "enc",
        "--key-credential",
        "online",
        "--key-label",
        "credential",
    ]);
    run(&[
        "backup",
        "repo",
        "key",
        "list",
        "--repo",
        "enc",
        "--repository-credential",
        "online",
    ]);
    let argv = serde_json::to_string(&vec![s(&command)]).unwrap();
    run(&[
        "backup",
        "repo",
        "key",
        "add",
        "--repo",
        "enc",
        "--key-command-argv",
        &argv,
        "--key-label",
        "command",
    ]);
    run(&[
        "backup",
        "repo",
        "key",
        "list",
        "--repo",
        "enc",
        "--repository-key-command-argv",
        &argv,
    ]);
    let configuration = std::fs::read_to_string(h.join("config/sparkles/backup.toml")).unwrap();
    assert!(configuration.contains("F11_TEST_KEY"));
    assert!(!configuration.contains(&"4d".repeat(32)));
    let unsafe_key = Path::new(&db).join("key");
    private_key(&unsafe_key, &[77; 32]);
    let refused = h.join("refused");
    let o = expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "bad",
            "--path",
            s(&refused),
            "--encrypt",
            "--key-file",
            s(&unsafe_key),
            "--single-key-ok",
        ],
        1,
    );
    assert!(stderr(&o).contains("dataset"), "{}", stderr(&o));
    assert!(!refused.exists());
}

fn sparkles(home: &Path) -> Command {
    let mut c = common::cli();
    c.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("SPARKLES_BACKUP_CONFIG")
        .env_remove("SPARKLES_GROUP_COMMIT")
        // the checks of stderr expect the default log level
        .env_remove("RUST_LOG")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .env_remove("SPARKLES_GEO_CRS");
    c
}

fn run_in(home: &Path, args: &[&str]) -> Output {
    sparkles(home).args(args).output().unwrap()
}

fn run(args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    run_in(home.path(), args)
}

/// Run and expect exit status `code`.
#[track_caller]
fn expect(home: &Path, args: &[&str], code: i32) -> Output {
    let o = run_in(home, args);
    common::assert_exit_code(&o, code, args);
    o
}

#[track_caller]
fn json_of(o: &Output) -> J {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}\n{}", stdout(o), stderr(o)))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn backup_repo_explicit_config_overrides_environment() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let config = tempfile::NamedTempFile::new_in(h).unwrap();
    let config_text = b"version = 1\n";
    std::fs::write(config.path(), config_text).unwrap();
    let config_path = s(config.path());
    let ambient = h.join("ambient.toml");
    std::fs::write(&ambient, "invalid backup config").unwrap();
    let run_repo = |args: &[&str]| {
        sparkles(h)
            .env("SPARKLES_BACKUP_CONFIG", &ambient)
            .args(["backup", "repo"])
            .args(args)
            .args(["--backup-config", config_path])
            .output()
            .unwrap()
    };
    for (args, code) in [
        (&["list"][..], 0),
        (&["list", "--format", "json"][..], 0),
        (&["show", "missing"][..], 1),
    ] {
        let output = run_repo(args);
        assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
        if args.windows(2).any(|w| w == ["--format", "json"]) {
            assert_eq!(
                json_of(&output),
                serde_json::json!({"config": config_path, "repositories": []})
            );
        }
    }
    assert_eq!(std::fs::read(config.path()).unwrap(), config_text);
}

fn file_url(p: &Path) -> String {
    format!("file://{}", p.display())
}

fn database(dir: &Path) -> String {
    let nt = dir.join("d.nt");
    std::fs::write(&nt, "<urn:a> <urn:p> \"1\" .\n<urn:b> <urn:p> \"2\" .\n").unwrap();
    let db = dir.join("db");
    let o = run(&["load", "--create", "--store", s(&db), s(&nt)]);
    assert!(o.status.success(), "{}", stderr(&o));
    s(&db).to_string()
}

/// The quad count of the database at `loc`.
fn count(home: &Path, loc: &Path) -> u64 {
    let o = expect(
        home,
        &[
            "query",
            "--store",
            s(loc),
            "--format",
            "json",
            "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }",
        ],
        0,
    );
    json_of(&o)["results"]["bindings"][0]["n"]["value"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

/// A database `db` with backups `b1` (2 quads) and `b2` (2 quads, one changed) in the
/// fs repository `r`; returns (db, repository URL).
fn two_backups(home: &Path) -> (PathBuf, String) {
    let db = PathBuf::from(database(home));
    let url = file_url(&home.join("r"));
    let o = expect(
        home,
        &[
            "backup",
            "create",
            "--store",
            s(&db),
            "--repo",
            &url,
            "--name",
            "b1",
        ],
        0,
    );
    assert!(
        stdout(&o).starts_with("backup b1 of db ("),
        "{}",
        stdout(&o)
    );
    expect(
        home,
        &[
            "update",
            "--store",
            s(&db),
            "DELETE DATA { <urn:a> <urn:p> \"1\" } ; INSERT DATA { <urn:c> <urn:p> \"3\" }",
        ],
        0,
    );
    expect(
        home,
        &[
            "backup",
            "create",
            "--store",
            s(&db),
            "--repo",
            &url,
            "--name",
            "b2",
            "--note",
            "second",
        ],
        0,
    );
    (db, url)
}

#[test]
fn the_legacy_dump_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path());
    let out = dir.path().join("out");
    let o = run(&[
        "dump",
        "--store",
        &db,
        "--output-dir",
        out.to_str().unwrap(),
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("N-Quads archive written to"),
        "{}",
        stderr(&o)
    );
    let files: Vec<_> = std::fs::read_dir(&out).unwrap().flatten().collect();
    assert_eq!(files.len(), 1);
    // zstd by default
    assert!(
        files[0].file_name().to_string_lossy().ends_with(".nq.zst"),
        "{:?}",
        files[0].file_name()
    );
    // with a codec
    let o = run(&[
        "dump",
        "--store",
        &db,
        "--output-dir",
        out.to_str().unwrap(),
        "--compress",
        "gzip",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    let gz = std::fs::read_dir(&out)
        .unwrap()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().ends_with(".nq.gz"))
        .count();
    assert_eq!(gz, 1);

    // without --loc and without a subcommand: a usage error
    let o = run(&["backup"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("backup"), "{}", stderr(&o));
    // the legacy flags do not mix with subcommands
    let o = run(&["backup", "--store", &db, "list", "--repo", "x"]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn local_backup_create_records_the_supplied_dataset_name() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let db = database(h);
    let url = file_url(&h.join("r"));
    let backup = json_of(&expect(
        h,
        &[
            "backup",
            "create",
            "--dataset",
            "renamed",
            "--store",
            &db,
            "--repo",
            &url,
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(backup["dataset"]["name"], "renamed");
}

#[test]
fn bad_combinations_are_usage_errors() {
    // clap refuses them before anything runs
    for args in [
        vec!["backup", "create", "--repo", "r", "--dataset", "db"],
        vec!["backup", "restore", "--yes", "--repo", "r", "b1"],
        vec![
            "backup",
            "restore",
            "--yes",
            "--repo",
            "r",
            "b1",
            "--to",
            "x",
            "--data-dir",
            "y",
        ],
        vec![
            "backup",
            "restore",
            "--yes",
            "--repo",
            "r",
            "b1",
            "--to",
            "x",
            "--identity",
            "maybe",
        ],
        vec![
            "backup", "restore", "--yes", "--repo", "r", "b1", "--to", "x", "--as", "y",
        ],
        vec!["backup", "list", "--repo", "r", "--format", "yaml"],
        vec!["backup", "repo", "add", "x"],
        vec!["backup", "repo", "add", "x", "--path", "/p", "--s3", "b"],
        vec![
            "backup", "repo", "add", "x", "--path", "/p", "--prefix", "p",
        ],
        vec![
            "backup",
            "repo",
            "add",
            "x",
            "--path",
            "/p",
            "--credentials",
            "env",
        ],
        vec![
            "backup",
            "repo",
            "add",
            "x",
            "--path",
            "/p",
            "--credentials-name",
            "c",
        ],
        vec![
            "backup",
            "restore",
            "--yes",
            "--repo",
            "r",
            "b1",
            "--data-dir",
            "x",
            "--replace",
        ],
        vec!["backup", "repo", "verify", "x", "--level", "restore"],
    ] {
        let o = run(&args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
        assert!(stderr(&o).starts_with("error:"), "{args:?}: {}", stderr(&o));
    }
}

#[test]
fn repositories_are_named_or_given_by_url() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    // no config file
    let o = expect(h, &["backup", "list", "--repo", "local"], 1);
    assert!(stderr(&o).contains("does not exist"), "{}", stderr(&o));
    // credentials never go in URLs
    let o = expect(
        h,
        &["backup", "list", "--repo", "s3://key:secret@bucket/p"],
        1,
    );
    assert!(stderr(&o).contains("credentials"), "{}", stderr(&o));
    // listing never initializes a location
    let empty = h.join("empty");
    let o = expect(h, &["backup", "list", "--repo", &file_url(&empty)], 1);
    assert!(!empty.join("sparkles-repo.json").exists());
    assert!(!stderr(&o).is_empty());
}

/// `repo add --credentials-name` names a credential source of the config file: one
/// that is not defined needs `--credentials`, one that is must match it. Nothing is
/// written (or connected to) when they do not.
#[test]
fn named_credential_sources_are_checked_before_connecting() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let cfg = h.join("config/sparkles/backup.toml");
    let add = |extra: &[&str]| -> Output {
        let mut args = vec!["backup", "repo", "add", "s3-main", "--s3", "kg"];
        args.extend_from_slice(extra);
        expect(h, &args, 1)
    };
    let o = add(&["--credentials-name", "minio"]);
    assert!(
        stderr(&o).contains("has no [credentials.minio]"),
        "{}",
        stderr(&o)
    );
    assert!(!cfg.exists());
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(
        &cfg,
        "version = 1\n\n[credentials.minio]\nsource = \"env\"\naccess_key_id_var = \"K\"\nsecret_access_key_var = \"S\"\n",
    )
    .unwrap();
    let before = std::fs::read(&cfg).unwrap();
    let o = add(&["--credentials-name", "minio", "--credentials", "default"]);
    assert!(stderr(&o).contains("otherwise"), "{}", stderr(&o));
    // a bad name, before any connection
    let o = add(&["--credentials-name", "Not Valid", "--credentials", "env"]);
    assert!(
        stderr(&o).contains("invalid credential source name"),
        "{}",
        stderr(&o)
    );
    assert_eq!(std::fs::read(&cfg).unwrap(), before);
}

/// Offline disaster recovery: list and restore from a repository with the server
/// stopped, restore into a stopped server's data directory, and the refusals while
/// the server runs.
#[test]
fn offline_disaster_recovery() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let (_db, url) = two_backups(h);

    let o = expect(h, &["backup", "list", "--repo", &url], 0);
    let text = stdout(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("name  dataset  commit"), "{text}");
    assert!(lines[1].starts_with("b2    db"), "{text}");
    assert!(lines[2].starts_with("b1    db"), "{text}");
    assert!(
        lines[3].starts_with("repository ") && lines[3].contains("2 backups · 1 dataset"),
        "{text}"
    );
    let list = json_of(&expect(
        h,
        &["backup", "list", "--repo", &url, "--format", "json"],
        0,
    ));
    let backups = list["backups"].as_array().unwrap();
    assert_eq!(backups.len(), 2);
    assert_eq!(backups[0]["name"], "b2");
    assert_eq!(backups[0]["note"], "second");
    let b2_seq = backups[0]["commit"]["seq"].as_u64().unwrap();
    assert!(b2_seq > backups[1]["commit"]["seq"].as_u64().unwrap());
    let filtered = json_of(&expect(
        h,
        &[
            "backup",
            "list",
            "--repo",
            &url,
            "--dataset",
            "other",
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(filtered["backups"].as_array().unwrap().len(), 0);
    let show = json_of(&expect(
        h,
        &["backup", "show", "--repo", &url, "b2", "--format", "json"],
        0,
    ));
    assert_eq!(show["name"], "b2");
    assert!(!show["files"].as_array().unwrap().is_empty());
    let o = expect(h, &["backup", "show", "--repo", &url, "b2"], 0);
    assert!(
        stdout(&o)
            .lines()
            .any(|l| l.starts_with("commits.bin ") && l.contains(" append ")),
        "{}",
        stdout(&o)
    );
    expect(h, &["backup", "show", "--repo", &url, "b9"], 1);

    // restore into a directory, then query and check it
    let dr = h.join("dr").join("ds");
    let o = expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            &url,
            "b2",
            "--to",
            s(&dr),
        ],
        0,
    );
    assert!(
        stdout(&o).starts_with("restored b2 of db"),
        "{}",
        stdout(&o)
    );
    assert!(stdout(&o).contains("(kept)"), "{}", stdout(&o));
    assert_eq!(count(h, &dr), 2);
    expect(h, &["dataset", "verify", "--store", s(&dr)], 0);
    // a database is only replaced on request
    let o = expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            &url,
            "b1",
            "--to",
            s(&dr),
        ],
        1,
    );
    assert!(stderr(&o).contains("--replace"), "{}", stderr(&o));
    let o = expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            &url,
            "b1",
            "--to",
            s(&dr),
            "--replace",
            "--identity",
            "new",
            "--check",
            "full",
            "--format",
            "json",
        ],
        0,
    );
    let r = json_of(&o);
    assert_eq!(r["identity"], "new");
    assert_eq!(r["forkedFrom"]["seq"], backups[1]["commit"]["seq"]);
    expect(h, &["dataset", "verify", "--store", s(&dr)], 0);
    let leftovers: Vec<_> = std::fs::read_dir(h.join("dr"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(leftovers, vec![std::ffi::OsString::from("ds")]);

    // into a stopped server's data directory
    let data = h.join("data");
    let o = expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            &url,
            "b2",
            "--data-dir",
            s(&data),
            "--as",
            "ds",
        ],
        0,
    );
    assert!(stdout(&o).contains("as /ds"), "{}", stdout(&o));
    let reg: J = serde_json::from_slice(&std::fs::read(data.join("config.json")).unwrap()).unwrap();
    assert_eq!(reg["datasets"][0]["name"], "ds");
    // the name is taken now
    let o = expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            &url,
            "b1",
            "--data-dir",
            s(&data),
            "--as",
            "ds",
        ],
        1,
    );
    assert!(stderr(&o).contains("already registered"), "{}", stderr(&o));
    // the backup's dataset name by default; the source id is taken, so `auto` mints one
    let o = expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            &url,
            "b1",
            "--data-dir",
            s(&data),
            "--format",
            "json",
        ],
        0,
    );
    let r = json_of(&o);
    assert_eq!(r["dataset"], "db");
    assert_eq!(r["identity"], "new");

    let server = Server::start(&data);
    let info = server.get("/api/v1/datasets/ds");
    assert_eq!(info["head"].as_u64(), Some(b2_seq), "{info}");
    assert_eq!(info["quads"].as_u64(), Some(2), "{info}");
    assert!(server.get("/api/v1/datasets/db")["id"].is_string());

    // while it runs: its data directory and its databases are refused
    let o = expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            &url,
            "b2",
            "--data-dir",
            s(&data),
            "--as",
            "ds2",
        ],
        1,
    );
    assert!(stderr(&o).contains("in use"), "{}", stderr(&o));
    assert!(!stderr(&o).contains(s(&data)), "{}", stderr(&o));
    assert!(!data.join("databases").join("ds2").exists());
    let live = data.join("databases").join("ds");
    let o = expect(
        h,
        &[
            "backup",
            "restore",
            "--yes",
            "--repo",
            &url,
            "b1",
            "--to",
            s(&live),
            "--replace",
        ],
        1,
    );
    assert!(
        stderr(&o).contains("in use by another process"),
        "{}",
        stderr(&o)
    );
    assert!(!stderr(&o).contains(s(&live)), "{}", stderr(&o));
    assert!(!stderr(&o).contains("pid "), "{}", stderr(&o));
    let o = expect(
        h,
        &["backup", "create", "--store", s(&live), "--repo", &url],
        1,
    );
    assert!(
        stderr(&o).contains("in use by another process"),
        "{}",
        stderr(&o)
    );
    assert!(!stderr(&o).contains(s(&live)), "{}", stderr(&o));
    assert!(!stderr(&o).contains("pid "), "{}", stderr(&o));
    drop(server);
    assert_eq!(count(h, &live), 2);
}

#[test]
fn verify_exit_codes() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let (_db, url) = two_backups(h);
    let o = expect(h, &["backup", "repo", "verify", &url], 0);
    assert!(stdout(&o).contains("b2  ok"), "{}", stdout(&o));
    expect(h, &["backup", "repo", "verify", &url, "--level", "data"], 0);
    let o = expect(
        h,
        &[
            "backup", "verify", "--repo", &url, "b2", "--level", "restore",
        ],
        0,
    );
    assert!(stdout(&o).starts_with("b2  ok"), "{}", stdout(&o));

    // deleting b2 orphans the blobs only it used: a warning
    expect(h, &["backup", "delete", "--yes", "--repo", &url, "b2"], 0);
    expect(h, &["backup", "delete", "--yes", "--repo", &url, "b2"], 1);
    let o = expect(
        h,
        &["backup", "repo", "verify", &url, "--format", "json"],
        2,
    );
    let v = json_of(&o);
    assert_eq!(v["status"], "warning");
    assert!(v["orphans"]["blobs"].as_u64().unwrap() > 0, "{v}");
    let o = expect(h, &["backup", "repo", "verify", &url], 2);
    assert!(stdout(&o).contains("orphans:"), "{}", stdout(&o));
    // GC keeps them during the grace period, then collects them
    let g = json_of(&expect(
        h,
        &[
            "backup",
            "repo",
            "gc",
            "--yes",
            &url,
            "--dry-run",
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(g["candidates"], 0);
    assert!(g["keptYoung"].as_u64().unwrap() > 0, "{g}");
    std::thread::sleep(Duration::from_millis(2100));
    let o = expect(
        h,
        &[
            "backup",
            "repo",
            "gc",
            "--yes",
            &url,
            "--grace",
            "1s",
            "--dry-run",
        ],
        0,
    );
    assert!(stdout(&o).contains("would delete"), "{}", stdout(&o));
    let g = json_of(&expect(
        h,
        &[
            "backup", "repo", "gc", "--yes", &url, "--grace", "1s", "--format", "json",
        ],
        0,
    ));
    assert!(g["deleted"].as_u64().unwrap() > 0, "{g}");
    expect(h, &["backup", "repo", "verify", &url], 0);
    expect(
        h,
        &["backup", "repo", "gc", "--yes", &url, "--grace", "soon"],
        1,
    );

    // a missing blob is an error
    let blob = first_file(&h.join("r").join("blobs"));
    std::fs::remove_file(&blob).unwrap();
    let o = expect(h, &["backup", "repo", "verify", &url], 1);
    assert!(stdout(&o).contains("b1  error"), "{}", stdout(&o));
    expect(h, &["backup", "verify", "--repo", &url, "b1"], 1);
    expect(h, &["backup", "verify", "--repo", &url, "b9"], 1);

    // no locks are left behind
    let o = expect(h, &["backup", "repo", "locks", &url], 0);
    assert_eq!(stdout(&o).trim(), "no locks");
    expect(h, &["backup", "repo", "locks", &url, "--break", "nope"], 1);
}

/// Some file under `dir`, searching every subdirectory (GC can leave empty ones behind).
pub(super) fn first_file(dir: &Path) -> PathBuf {
    fn find(dir: &Path) -> Option<PathBuf> {
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            let p = e.path();
            if p.is_file() {
                return Some(p);
            }
            if p.is_dir()
                && let Some(f) = find(&p)
            {
                return Some(f);
            }
        }
        None
    }
    find(dir).unwrap_or_else(|| panic!("no file under {}", dir.display()))
}

#[test]
fn the_config_file_is_rewritten_in_place() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let cfg = h.join("backup.toml");
    let main = h.join("main-repo");
    std::fs::write(
        &cfg,
        format!(
            "# my comment\nversion = 1\n\n[repositories.main]\ntype = \"fs\"\npath = \"{}\"\n\n[policies.nightly]\nrepository = \"main\"\nschedule = \"30 2 * * *\"\ntimezone = \"Europe/Berlin\"\nretention = {{ expire_after = \"30d\", min_count = 7 }}\n",
            main.display()
        ),
    )
    .unwrap();
    let c = s(&cfg);
    let local = h.join("local-repo");
    let o = expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "local",
            "--path",
            s(&local),
            "--backup-config",
            c,
        ],
        0,
    );
    assert!(
        stdout(&o).starts_with("added repository local (fs "),
        "{}",
        stdout(&o)
    );
    assert!(local.join("sparkles-repo.json").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.starts_with("# Sparkles backup"), "{text}");
    assert!(!text.contains("my comment"), "{text}");
    for want in [
        "[repositories.local]",
        "[repositories.main]",
        "[policies.nightly]",
        "Europe/Berlin",
        "min_count = 7",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    // names are unique
    expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "local",
            "--path",
            "/elsewhere",
            "--backup-config",
            c,
        ],
        1,
    );
    expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "nightly",
            "--path",
            "/elsewhere",
            "--backup-config",
            c,
        ],
        1,
    );
    // and so are locations
    expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "again",
            "--path",
            s(&local),
            "--backup-config",
            c,
        ],
        1,
    );
    // an attach-only add of an empty location fails and changes nothing
    let o = expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "fresh",
            "--path",
            s(&h.join("fresh")),
            "--no-init",
            "--backup-config",
            c,
        ],
        1,
    );
    assert!(!stderr(&o).is_empty());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), text);

    let list = json_of(&expect(
        h,
        &[
            "backup",
            "repo",
            "list",
            "--backup-config",
            c,
            "--format",
            "json",
        ],
        0,
    ));
    let names: Vec<&str> = list["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["local", "main"]);
    let o = expect(h, &["backup", "repo", "list", "--backup-config", c], 0);
    assert!(stdout(&o).contains("local  fs"), "{}", stdout(&o));

    let o = expect(
        h,
        &["backup", "repo", "show", "local", "--backup-config", c],
        0,
    );
    assert!(stdout(&o).contains("reachable  yes"), "{}", stdout(&o));
    let v = json_of(&expect(
        h,
        &[
            "backup",
            "repo",
            "show",
            "main",
            "--backup-config",
            c,
            "--format",
            "json",
        ],
        1,
    ));
    // `main` was never initialized
    assert_eq!(v["status"]["reachable"], false);
    assert_eq!(v["policies"][0], "nightly");
    let t = json_of(&expect(
        h,
        &[
            "backup",
            "repo",
            "test",
            "local",
            "--backup-config",
            c,
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(t["ok"], true);
    assert_eq!(t["conditionalWrites"], true);

    // a backup through the name, cached under XDG_CACHE_HOME
    let db = database(h);
    expect(
        h,
        &[
            "backup",
            "create",
            "--store",
            &db,
            "--repo",
            "local",
            "--backup-config",
            c,
        ],
        0,
    );
    let o = expect(
        h,
        &["backup", "list", "--repo", "local", "--backup-config", c],
        0,
    );
    assert!(
        stdout(&o).lines().nth(1).unwrap().starts_with("db-"),
        "{}",
        stdout(&o)
    );
    assert!(
        h.join("cache/sparkles/backup")
            .read_dir()
            .unwrap()
            .next()
            .is_some()
    );

    // policies
    let o = expect(h, &["backup", "policy", "list", "--backup-config", c], 0);
    assert!(stdout(&o).contains("nightly  main"), "{}", stdout(&o));
    let p = json_of(&expect(
        h,
        &[
            "backup",
            "policy",
            "show",
            "nightly",
            "--backup-config",
            c,
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(p["next"].as_array().unwrap().len(), 5);
    assert_eq!(p["retention"]["minCount"], 7);
    expect(
        h,
        &["backup", "policy", "show", "weekly", "--backup-config", c],
        1,
    );
    // its repository was never initialized
    expect(
        h,
        &[
            "backup",
            "policy",
            "history",
            "nightly",
            "--backup-config",
            c,
        ],
        1,
    );
    expect(
        h,
        &["backup", "policy", "run", "nightly", "--backup-config", c],
        2,
    );

    // a repository a policy uses stays
    let o = expect(
        h,
        &[
            "backup",
            "repo",
            "remove",
            "--yes",
            "main",
            "--backup-config",
            c,
        ],
        1,
    );
    assert!(stderr(&o).contains("nightly"), "{}", stderr(&o));
    expect(
        h,
        &[
            "backup",
            "repo",
            "remove",
            "--yes",
            "local",
            "--backup-config",
            c,
        ],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "repo",
            "remove",
            "--yes",
            "local",
            "--backup-config",
            c,
        ],
        1,
    );
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(!text.contains("[repositories.local]"), "{text}");
    assert!(text.contains("[repositories.main]") && text.contains("[policies.nightly]"));
    // the repository's contents stay
    assert!(local.join("backups").is_dir());

    // the default file is $XDG_CONFIG_HOME/sparkles/backup.toml
    expect(
        h,
        &["backup", "repo", "add", "x", "--path", s(&h.join("x"))],
        0,
    );
    assert!(h.join("config/sparkles/backup.toml").is_file());
    let o = expect(h, &["backup", "repo", "list"], 0);
    assert!(stdout(&o).contains("x     fs"), "{}", stdout(&o));
    // the environment variable names a file too
    let o = sparkles(h)
        .env("SPARKLES_BACKUP_CONFIG", &cfg)
        .args(["backup", "repo", "list"])
        .output()
        .unwrap();
    assert!(stdout(&o).contains("main"), "{}", stdout(&o));
}

#[test]
fn offline_policy_run_backs_up_selected_datasets_and_skips_unchanged() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        for name in ["a", "b", "excluded"] {
            catalog
                .create(name, &Default::default())
                .unwrap()
                .update("INSERT DATA { <urn:s> <urn:p> 1 }")
                .unwrap();
        }
    }
    let cfg = h.join("backup.toml");
    let repo = h.join("repo");
    expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "local",
            "--path",
            s(&repo),
            "--backup-config",
            s(&cfg),
        ],
        0,
    );
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str("\n[policies.manual]\nrepository = \"local\"\ndatasets = [\"a\", \"b\"]\nschedule = \"every 1h\"\nenabled = false\nskip_unchanged = true\n");
    std::fs::write(&cfg, text).unwrap();
    let args = [
        "backup",
        "policy",
        "run",
        "manual",
        "--data-dir",
        s(&data),
        "--backup-config",
        s(&cfg),
        "--format",
        "json",
    ];
    let report = json_of(&expect(h, &args, 0));
    assert_eq!(report["result"], "ok");
    assert_eq!(report["trigger"], "manual");
    let datasets = report["datasets"].as_array().unwrap();
    assert_eq!(datasets.len(), 2);
    assert_eq!(datasets[0]["dataset"], "a");
    assert_eq!(datasets[1]["dataset"], "b");
    assert!(datasets.iter().all(|d| d["result"] == "ok"));
    let listed = json_of(&expect(
        h,
        &[
            "backup",
            "list",
            "--repo",
            "local",
            "--backup-config",
            s(&cfg),
            "--format",
            "json",
        ],
        0,
    ));
    let backups = listed["backups"].as_array().unwrap();
    assert_eq!(backups.len(), 2);
    assert!(
        backups
            .iter()
            .all(|b| b["policy"] == "manual" && b["run"] == report["id"])
    );
    let again = json_of(&expect(h, &args, 0));
    assert_eq!(again["result"], "ok");
    assert!(
        again["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["result"] == "skipped" && d["reason"] == "unchanged")
    );
    let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
    let blocked = expect(h, &args, 1);
    assert!(!stderr(&blocked).is_empty());
    assert_eq!(catalog.list().len(), 3);
    let listed = json_of(&expect(
        h,
        &[
            "backup",
            "list",
            "--repo",
            "local",
            "--backup-config",
            s(&cfg),
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(listed["backups"].as_array().unwrap().len(), 2);
}

#[test]
fn offline_policy_runs_apply_the_licence_gate_to_each_capture() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        for dataset in ["first", "second"] {
            catalog
                .create(dataset, &Default::default())
                .unwrap()
                .update("INSERT DATA { <urn:s> <urn:p> 1 }")
                .unwrap();
        }
    }
    let config = h.join("backup.toml");
    let repo = h.join("repo");
    std::fs::write(&config, format!(
        "version=1\n[repositories.local]\ntype='fs'\npath='{}'\n[policies.manual]\nrepository='local'\ndatasets=['*']\nschedule='every 1h'\nskip_unchanged=false\n",
        repo.display(),
    )).unwrap();
    let license = |terms| {
        let stamp = serde_json::json!({"by": "test", "at": "2026-01-01T00:00:00Z"});
        let resources = ["first", "second"].map(|dataset| {
            serde_json::json!({
                "id": dataset, "kind": "dataset", "title": dataset, "dataset": dataset,
                "license": terms, "created": stamp, "modified": stamp,
            })
        });
        std::fs::write(
            data.join("resources.json"),
            serde_json::json!({"format": 1, "resources": resources}).to_string(),
        )
        .unwrap();
    };
    let run = |policy, exit| {
        expect(
            h,
            &[
                "backup",
                "policy",
                "run",
                "manual",
                "--data-dir",
                s(&data),
                "--backup-config",
                s(&config),
                "--license-policy",
                policy,
                "--format",
                "json",
            ],
            exit,
        )
    };
    license("CC-BY-NC-4.0");
    let refused = run("enforce", 1);
    assert!(
        json_of(&refused)["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| {
                d["result"] == "failed"
                    && d["reason"]
                        .as_str()
                        .unwrap()
                        .contains("license-policy-refused")
            })
    );
    let warned = run("warn", 0);
    assert_eq!(stderr(&warned).matches("license-policy-warning").count(), 1);
    assert_eq!(json_of(&warned)["result"], "ok");
    license("CC0-1.0");
    let allowed = run("enforce", 0);
    assert_eq!(json_of(&allowed)["result"], "ok");
    assert!(!stderr(&allowed).contains("license-policy-"));
}

#[cfg(unix)]
#[test]
fn offline_policy_run_refuses_links_during_interrupted_rename_recovery() {
    use std::{fs, os::unix::fs::symlink};

    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    let cfg = h.join("backup.toml");
    let repo = h.join("repo");
    let id = {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog
            .create("before", &Default::default())
            .unwrap()
            .dataset_id()
    };
    fs::write(&cfg, format!(
        "version=1\n[repositories.local]\ntype='fs'\npath='{}'\n[policies.manual]\nrepository='local'\ndatasets=['before']\nschedule='every 1h'\n",
        repo.display(),
    )).unwrap();
    let args = policy_args(&cfg, &data);

    // The directory moved before the registry commit. Recovery must verify
    // the intent and the moved dataset before putting it back under /before.
    let intent = data.join("rename.json");
    let bytes =
        serde_json::to_vec(&serde_json::json!({"from":"before", "to":"after", "id":id})).unwrap();
    fs::write(&intent, &bytes).unwrap();
    let before = data.join("databases/before");
    let after = data.join("databases/after");
    fs::rename(&before, &after).unwrap();
    let outside = h.join("outside");
    for path in [&intent, &after.join("dataset.json"), &after] {
        fs::rename(path, &outside).unwrap();
        symlink(&outside, path).unwrap();
        expect(h, &args, 1);
        assert_eq!(fs::read_link(path).unwrap(), outside);
        fs::remove_file(path).unwrap();
        fs::rename(&outside, path).unwrap();
        assert_eq!(fs::read(&intent).unwrap(), bytes);
        assert!(!before.exists() && after.is_dir());
        assert!(!repo.exists());
    }
    // A dangling link at the registered alias must not be overwritten.
    symlink(&outside, &before).unwrap();
    expect(h, &args, 1);
    assert_eq!(fs::read_link(&before).unwrap(), outside);
    assert_eq!(fs::read(&intent).unwrap(), bytes);
    assert!(!repo.exists());
    fs::remove_file(&before).unwrap();

    let report = json_of(&expect(h, &args, 0));
    assert_eq!(report["result"], "ok");
    assert_eq!(report["datasets"][0]["dataset"], "before");
    assert!(before.is_dir() && !after.exists() && !intent.exists());
    assert_eq!(sparkles::Catalog::inspect(&data).unwrap()[0].id, id);
}

#[cfg(unix)]
#[test]
fn offline_policy_run_refuses_links_before_opening_any_dataset() {
    use std::{fs, os::unix::fs::symlink};

    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    let cfg = h.join("backup.toml");
    let repo = h.join("repo");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        for name in ["a", "excluded"] {
            catalog.create(name, &Default::default()).unwrap();
        }
    }
    fs::write(&cfg, format!(
        "version=1\n[repositories.local]\ntype='fs'\npath='{}'\n[policies.manual]\nrepository='local'\ndatasets=['a']\nschedule='every 1h'\n",
        repo.display(),
    )).unwrap();
    let args = policy_args(&cfg, &data);
    let lock = data.join("databases/a/sparkles.lock");
    let holder = fs::read(&lock).unwrap();
    // A valid record would be accepted by normal dataset startup. Even a
    // dataset outside the selection is opened when the catalog starts.
    let record = r#"{"reasoningFormat":2,"profile":"rdfs","commit":0,"inferred":1,"at":"2026-01-01T00:00:00Z"}"#;
    for name in ["a", "excluded"] {
        fs::write(
            data.join("databases").join(name).join("reasoning.json"),
            record,
        )
        .unwrap();
    }
    for entry in [
        "databases/a/reasoning.json",
        "databases/excluded/reasoning.json",
        "databases/a/dataset.json",
        "databases/a",
        "databases",
        "catalog.lock",
        "config.json",
    ] {
        let path = data.join(entry);
        let outside = h.join("outside");
        fs::rename(&path, &outside).unwrap();
        symlink(&outside, &path).unwrap();
        let output = expect(h, &args, 1);
        let message = stderr(&output);
        assert!(message.contains("symbolic link"), "{entry}: {message}");
        if entry.ends_with("reasoning.json") {
            assert!(message.contains("reasoning.json"), "{message}");
        }
        fs::remove_file(&path).unwrap();
        fs::rename(&outside, &path).unwrap();
        assert_eq!(
            fs::read(&lock).unwrap(),
            holder,
            "opened a store for {entry}"
        );
        assert!(!repo.exists(), "initialized a repository for {entry}");
    }
    let report = json_of(&expect(h, &args, 0));
    assert_eq!(report["result"], "ok");
    assert_eq!(report["datasets"].as_array().unwrap().len(), 1);
}

#[test]
fn offline_policy_run_rejects_missing_catalog_and_reports_backup_failures() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    let cfg = h.join("backup.toml");
    let repo = h.join("repo");
    expect(
        h,
        &[
            "backup",
            "repo",
            "add",
            "local",
            "--path",
            s(&repo),
            "--backup-config",
            s(&cfg),
        ],
        0,
    );
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str("\n[policies.manual]\nrepository = \"local\"\nschedule = \"every 1h\"\n");
    std::fs::write(&cfg, &text).unwrap();
    let args = [
        "backup",
        "policy",
        "run",
        "manual",
        "--data-dir",
        s(&data),
        "--backup-config",
        s(&cfg),
        "--format",
        "json",
    ];
    let o = expect(h, &args, 1);
    assert!(stderr(&o).contains("not a managed catalog"));
    assert!(!data.exists());
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog.create("a", &Default::default()).unwrap();
    }
    // A read-only repository can open and list, but every attempted backup fails.
    text = text.replace(
        "[repositories.local]",
        "[repositories.local]\nreadonly = true",
    );
    std::fs::write(&cfg, text).unwrap();
    let report = json_of(&expect(h, &args, 1));
    assert_eq!(report["result"], "failed");
    assert_eq!(report["datasets"][0]["result"], "failed");
    assert!(report["datasets"][0]["reason"].is_string());
    let locks = json_of(&expect(
        h,
        &[
            "backup",
            "repo",
            "locks",
            "local",
            "--backup-config",
            s(&cfg),
            "--format",
            "json",
        ],
        0,
    ));
    assert_eq!(locks["locks"].as_array().unwrap().len(), 0);
}

#[test]
fn schedule_preview() {
    let o = run(&[
        "backup",
        "policy",
        "preview",
        "30 2 * * *",
        "--tz",
        "Europe/Berlin",
        "--format",
        "json",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    let p = json_of(&o);
    assert_eq!(p["next"].as_array().unwrap().len(), 5);
    assert!(p["description"].as_str().unwrap().contains("02:30"), "{p}");
    let o = run(&["backup", "policy", "preview", "every 6h", "--count", "2"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o).lines().count(), 3, "{}", stdout(&o));
    let o = run(&["backup", "policy", "preview", "61 * * * *"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("invalid schedule"), "{}", stderr(&o));
}

#[test]
fn memory_repositories() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let t = json_of(&expect(
        h,
        &["backup", "repo", "test", "memory://", "--format", "json"],
        0,
    ));
    assert_eq!(t["ok"], true);
    let o = expect(h, &["backup", "repo", "test", "memory://"], 0);
    assert!(stdout(&o).contains("create-again"), "{}", stdout(&o));
    let db = database(h);
    let o = expect(
        h,
        &[
            "backup",
            "create",
            "--store",
            &db,
            "--repo",
            "memory://",
            "--name",
            "m1",
            "--format",
            "json",
        ],
        0,
    );
    let b = json_of(&o);
    assert_eq!(b["name"], "m1");
    assert!(b["stats"]["files"].as_u64().unwrap() > 0, "{b}");
    // backup names take upper case too, and the message says so
    for (name, code) in [("Nightly.2026-09-30", 0), (".bad", 1), ("a b", 1)] {
        let o = expect(
            h,
            &[
                "backup",
                "create",
                "--store",
                &db,
                "--repo",
                "memory://",
                "--name",
                name,
            ],
            code,
        );
        if code == 1 {
            assert!(
                stderr(&o).contains("A-Z, a-z, 0-9, '.', '_' and '-'"),
                "{}",
                stderr(&o)
            );
        }
    }
    // no progress is drawn on a stderr that is no terminal
    assert!(!stderr(&o).contains('%'), "{}", stderr(&o));
    // each process has its own memory repository
    let o = expect(h, &["backup", "list", "--repo", "memory://"], 0);
    assert!(stdout(&o).starts_with("no backups"), "{}", stdout(&o));
    expect(h, &["backup", "repo", "verify", "memory://"], 0);
    expect(h, &["backup", "show", "--repo", "memory://", "m1"], 1);
    expect(
        h,
        &["backup", "repo", "gc", "--yes", "memory://", "--dry-run"],
        0,
    );
}

/// A server on a data directory, stopped when dropped.
struct Server {
    _child: common::ServerProcess,
    port: u16,
}

impl Server {
    fn start(data: &Path) -> Server {
        Self::start_with(data, &[])
    }

    fn start_with(data: &Path, args: &[&str]) -> Server {
        let (child, port) = common::ServerProcess::start(
            common::serve()
                .args(args)
                .arg("--data-dir")
                .arg(data)
                .env_remove("SPARKLES_BACKUP_CONFIG"),
            &data.with_extension("server.log"),
        );
        let s = Server {
            _child: child,
            port,
        };
        let t0 = Instant::now();
        while s.try_get("/api/v1/server/ready").is_none() {
            assert!(
                t0.elapsed() < Duration::from_secs(30),
                "server did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        s
    }

    fn try_get(&self, path: &str) -> Option<String> {
        let mut c = std::net::TcpStream::connect(("127.0.0.1", self.port)).ok()?;
        write!(c, "GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").ok()?;
        let mut buf = String::new();
        c.read_to_string(&mut buf).ok()?;
        let (head, body) = buf.split_once("\r\n\r\n")?;
        head.starts_with("HTTP/1.0 200")
            .then(|| body.to_string())
            .or_else(|| head.starts_with("HTTP/1.1 200").then(|| body.to_string()))
    }

    fn get(&self, path: &str) -> J {
        let body = self.try_get(path).unwrap_or_else(|| panic!("GET {path}"));
        serde_json::from_str(&body).unwrap()
    }
}

#[test]
fn selected_branch_backup_is_standalone_and_restores_with_fresh_identity() {
    let home = tempfile::tempdir().unwrap();
    let db = database(home.path());
    let store = sparkles::store::Store::open(Path::new(&db), Default::default()).unwrap();
    store.create_branch("work", &Default::default()).unwrap();
    let branch = store.branch("work").unwrap();
    sparkles::sparql::update::update(
        &branch,
        "INSERT DATA { <urn:branch> <urn:p> 3 }",
        &Default::default(),
    )
    .unwrap();
    let branch_id = branch.dataset_id();
    drop(branch);
    drop(store);
    let url = file_url(&home.path().join("repo"));
    expect(
        home.path(),
        &[
            "backup", "create", "--store", &db, "--branch", "work", "--repo", &url, "--name",
            "branch",
        ],
        0,
    );
    let copy = home.path().join("copy");
    expect(
        home.path(),
        &[
            "backup",
            "restore",
            "--yes",
            "branch",
            "--repo",
            &url,
            "--to",
            s(&copy),
        ],
        0,
    );
    let restored = sparkles::store::Store::open(&copy, Default::default()).unwrap();
    assert_eq!(restored.snapshot().len(), 3);
    assert_ne!(restored.dataset_id(), branch_id);
    assert_eq!(restored.forked_from().unwrap().id, branch_id);
    assert_eq!(restored.branches().unwrap().len(), 1);
}

#[cfg(any(not(feature = "backup-encryption"), unix))]
fn encrypted_policy_config(
    home: &Path,
    source: sparkles::backup::config::KeySource,
    datasets: &[&str],
) -> (PathBuf, PathBuf) {
    use sparkles::backup::config::{ConfigFile, KeyInput, RepoToml, RepositoryEncryption};
    let repo = home.join("policy-encrypted");
    let config = home.join("policy-encrypted.toml");
    let mut file = ConfigFile {
        version: 1,
        ..Default::default()
    };
    let mut table = RepoToml::from_config(
        &sparkles::backup::RepoConfig::from_url("enc", &file_url(&repo)).unwrap(),
    );
    table.encryption = Some(RepositoryEncryption {
        keys: vec![KeyInput {
            label: "online-private-reference".into(),
            key: source,
        }],
        single_key_ok: true,
        ..Default::default()
    });
    file.repositories.insert("enc".into(), table);
    let policy: sparkles::backup::PolicyConfig = serde_json::from_value(serde_json::json!({
        "name":"manual", "repository":"enc", "datasets":datasets, "schedule":"every 1h",
        "enabled":false, "skipUnchanged":true, "nameTemplate":"{policy}-{dataset}-{run}",
        "retention":{"minCount":0,"maxCount":1}, "gcAfterRetention":true
    }))
    .unwrap();
    file.policies.insert(
        "manual".into(),
        sparkles::backup::config::PolicyToml::from_config(&policy),
    );
    std::fs::write(&config, file.to_text().unwrap()).unwrap();
    (config, repo)
}

#[cfg(any(not(feature = "backup-encryption"), unix))]
fn policy_args<'a>(config: &'a Path, data: &'a Path) -> Vec<&'a str> {
    vec![
        "backup",
        "policy",
        "run",
        "manual",
        "--data-dir",
        s(data),
        "--backup-config",
        s(config),
        "--format",
        "json",
    ]
}

#[cfg(any(not(feature = "backup-encryption"), unix))]
fn finish_policy_child(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!("policy CLI exceeded bounded wait: {}", stderr(&output));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(any(not(feature = "backup-encryption"), unix))]
fn bounded_policy(home: &Path, config: &Path, data: &Path, code: i32) -> Output {
    let child = sparkles(home)
        .args(policy_args(config, data))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = finish_policy_child(child);
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        stdout(&output),
        stderr(&output)
    );
    output
}

#[test]
#[cfg(not(feature = "backup-encryption"))]
fn encrypted_offline_policy_default_off_refuses_before_mutation() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog.create("unselected", &Default::default()).unwrap();
    }
    let before = std::fs::read(data.join("config.json")).unwrap();
    let (config, repo) = encrypted_policy_config(
        h,
        sparkles::backup::config::KeySource::Command {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("touch {}", h.join("provider-ran").display()),
            ],
            timeout_secs: 1,
        },
        &["*"],
    );
    let output = bounded_policy(h, &config, &data, 1);
    assert!(stderr(&output).contains("backup-encryption"));
    assert!(!repo.exists());
    assert!(!h.join("provider-ran").exists());
    assert_eq!(before, std::fs::read(data.join("config.json")).unwrap());
}

#[test]
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn encrypted_offline_policy_roundtrip_epochs_retention_and_selected_only_inputs() {
    use sparkles::backup::config::{
        ConfigFile, KeyInput, KeySource, RepoToml, RepositoryEncryption,
    };
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        for name in ["a", "b", "excluded"] {
            catalog
                .create(name, &Default::default())
                .unwrap()
                .update("INSERT DATA { <urn:s> <urn:p> 1 }")
                .unwrap();
        }
    }
    let key = h.join("policy-key");
    private_key(&key, &[98; 32]);
    let (config, repo) = encrypted_policy_config(
        h,
        KeySource::File {
            path: s(&key).into(),
        },
        &["a", "b"],
    );
    let mut file = ConfigFile::parse(&std::fs::read_to_string(&config).unwrap()).unwrap();
    let unused_repo = h.join("unused-repository");
    let mut unused = RepoToml::from_config(
        &sparkles::backup::RepoConfig::from_url("unused", &file_url(&unused_repo)).unwrap(),
    );
    unused.encryption = Some(RepositoryEncryption {
        keys: vec![KeyInput {
            label: "unused".into(),
            key: KeySource::Command {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("touch {}", h.join("unused-provider-ran").display()),
                ],
                timeout_secs: 1,
            },
        }],
        single_key_ok: true,
        ..Default::default()
    });
    file.repositories.insert("unused".into(), unused);
    std::fs::write(&config, file.to_text().unwrap()).unwrap();
    let first = json_of(&bounded_policy(h, &config, &data, 0));
    let rows = first["datasets"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["result"] == "ok"));
    let epoch_one_b = rows.iter().find(|row| row["dataset"] == "b").unwrap()["backup"]
        .as_str()
        .unwrap()
        .to_owned();
    let marker: J =
        serde_json::from_slice(&std::fs::read(repo.join("sparkles-repo.json")).unwrap()).unwrap();
    assert!(!marker["encryption"].is_null());
    assert!(!unused_repo.exists());
    assert!(!h.join("unused-provider-ran").exists());
    let second = json_of(&bounded_policy(h, &config, &data, 0));
    assert!(
        second["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["result"] == "skipped" && row["reason"] == "unchanged")
    );
    expect(
        h,
        &[
            "backup",
            "repo",
            "key",
            "rotate-master",
            "--repo",
            "enc",
            "--backup-config",
            s(&config),
        ],
        0,
    );
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog
            .get("a")
            .unwrap()
            .update("INSERT DATA { <urn:second> <urn:p> 2 }")
            .unwrap();
    }
    let third = json_of(&bounded_policy(h, &config, &data, 0));
    let rows = third["datasets"].as_array().unwrap();
    let epoch_two_a = rows.iter().find(|row| row["dataset"] == "a").unwrap()["backup"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(third["retention"]["deleted"].as_array().unwrap().len(), 1);
    assert_eq!(third["gc"]["task"], "completed");
    for (name, expected) in [(&epoch_one_b, 1), (&epoch_two_a, 2)] {
        let restored = h.join(format!("restore-{expected}"));
        expect(
            h,
            &[
                "backup",
                "restore",
                "--yes",
                "--repo",
                "enc",
                name,
                "--to",
                s(&restored),
                "--backup-config",
                s(&config),
            ],
            0,
        );
        assert_eq!(count(h, &restored), expected);
    }
    expect(
        h,
        &[
            "backup",
            "repo",
            "verify",
            "enc",
            "--level",
            "data",
            "--backup-config",
            s(&config),
        ],
        2,
    );
    let locks = json_of(&expect(
        h,
        &[
            "backup",
            "repo",
            "locks",
            "enc",
            "--backup-config",
            s(&config),
            "--format",
            "json",
        ],
        0,
    ));
    assert!(locks["locks"].as_array().unwrap().is_empty());
    let original_config = std::fs::read_to_string(&config).unwrap();
    let mut read_only = ConfigFile::parse(&original_config).unwrap();
    read_only.repositories.get_mut("enc").unwrap().readonly = true;
    read_only.policies.get_mut("manual").unwrap().skip_unchanged = false;
    std::fs::write(&config, read_only.to_text().unwrap()).unwrap();
    let failed = json_of(&bounded_policy(h, &config, &data, 1));
    assert!(
        failed["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["reason"] == "encrypted repository backup failed")
    );
    assert!(!failed.to_string().contains(s(&key)));
    assert!(!failed.to_string().contains("online-private-reference"));
    std::fs::write(&config, original_config).unwrap();
    // Existing wrong/missing keys fail statically and never replace the marker.
    let marker_before = std::fs::read(repo.join("sparkles-repo.json")).unwrap();
    private_key(&key, &[99; 32]);
    let wrong = bounded_policy(h, &config, &data, 1);
    assert!(stderr(&wrong).contains("encrypted policy key did not unlock"));
    assert!(!stderr(&wrong).contains(s(&key)));
    assert!(!stderr(&wrong).contains("online-private-reference"));
    std::fs::remove_file(&key).unwrap();
    let missing = bounded_policy(h, &config, &data, 1);
    assert!(!stderr(&missing).contains(s(&key)));
    assert_eq!(
        marker_before,
        std::fs::read(repo.join("sparkles-repo.json")).unwrap()
    );
}

#[test]
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn encrypted_offline_policy_validates_catalog_roots_and_overrides_before_open() {
    use sparkles::backup::config::KeySource;
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    let external = h.join("external-dataset");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog.create("managed", &Default::default()).unwrap();
        catalog
            .attach(
                "external",
                sparkles::catalog::Attach::Directory(external.clone()),
            )
            .unwrap();
    }
    let key = external.join("private-key");
    private_key(&key, &[78; 32]);
    let (config, repo) = encrypted_policy_config(
        h,
        KeySource::File {
            path: s(&key).into(),
        },
        &["external"],
    );
    let refused = bounded_policy(h, &config, &data, 1);
    assert!(!stderr(&refused).contains(s(&key)));
    assert!(!repo.exists());
    let override_key = h.join("valid-override");
    private_key(&override_key, &[78; 32]);
    let args = policy_args(&config, &data);
    let output = expect(
        h,
        &[
            args.as_slice(),
            &["--repository-key-file", s(&override_key)],
        ]
        .concat(),
        1,
    );
    assert!(stderr(&output).contains("key overrides are unavailable"));
    assert!(!repo.exists());
    let mut file =
        sparkles::backup::config::ConfigFile::parse(&std::fs::read_to_string(&config).unwrap())
            .unwrap();
    file.repositories.get_mut("enc").unwrap().path =
        Some(s(&external.join("backup-inside-dataset")).into());
    std::fs::write(&config, file.to_text().unwrap()).unwrap();
    bounded_policy(h, &config, &data, 1);
    assert!(!external.join("backup-inside-dataset").exists());
    // A held catalog lock and namespace collision must precede provider access/init.
    file.repositories.get_mut("enc").unwrap().path = Some(s(&repo).into());
    file.repositories
        .get_mut("enc")
        .unwrap()
        .encryption
        .as_mut()
        .unwrap()
        .keys[0]
        .key = KeySource::File {
        path: s(&override_key).into(),
    };
    std::fs::write(&config, file.to_text().unwrap()).unwrap();
    let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
    let held = bounded_policy(h, &config, &data, 1);
    let err = stderr(&held);
    assert!(err.contains("in use by another process"), "{err}");
    assert!(!err.contains(s(&data)), "{err}");
    assert!(!err.contains("pid "), "{err}");
    assert!(!repo.exists());
    catalog
        .repositories()
        .unwrap()
        .add(
            sparkles::backup::RepoConfig::from_url("enc", &file_url(&h.join("registered")))
                .unwrap(),
        )
        .unwrap();
    drop(catalog);
    let collision = bounded_policy(h, &config, &data, 1);
    assert!(
        stderr(&collision).contains("already registered"),
        "{}",
        stderr(&collision)
    );
    assert!(!repo.exists());
}

#[test]
#[cfg(all(
    feature = "backup-encryption",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
fn encrypted_offline_zero_dataset_policy_provider_cancellation_is_reaped_and_redacted() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("catalog");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog.create("unselected", &Default::default()).unwrap();
    }
    let pidfile = h.join("provider-pid");
    let script = h.join("provider-script");
    std::fs::write(
        &script,
        "echo $$ > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"\nexec sleep 30\n",
    )
    .unwrap();
    let (config, repo) = encrypted_policy_config(
        h,
        sparkles::backup::config::KeySource::Command {
            argv: vec!["/bin/sh".into(), s(&script).into(), s(&pidfile).into()],
            timeout_secs: 20,
        },
        &["missing-*"],
    );
    let child = sparkles(h)
        .args(policy_args(&config, &data))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pidfile.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if !pidfile.exists() {
        let output = finish_policy_child(child);
        panic!(
            "provider must start before cancellation: {}",
            stderr(&output)
        );
    }
    use rustix::process::{Pid, Signal, kill_process, test_kill_process};
    let pid = std::fs::read_to_string(&pidfile).unwrap();
    let pid = Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
    kill_process(Pid::from_child(&child), Signal::INT).unwrap();
    let output = finish_policy_child(child);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("cancelled"), "{}", stderr(&output));
    assert!(!stderr(&output).contains(s(&script)));
    assert!(!repo.exists());
    let provider_exists = || match test_kill_process(pid) {
        Ok(()) => true,
        Err(rustix::io::Errno::SRCH) => false,
        Err(e) => panic!("provider absence must be confirmed: {e}"),
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while provider_exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!provider_exists(), "provider must be reaped");
    let key = h.join("recovery-key");
    private_key(&key, &[83; 32]);
    let mut file =
        sparkles::backup::config::ConfigFile::parse(&std::fs::read_to_string(&config).unwrap())
            .unwrap();
    file.repositories
        .get_mut("enc")
        .unwrap()
        .encryption
        .as_mut()
        .unwrap()
        .keys[0]
        .key = sparkles::backup::config::KeySource::File {
        path: s(&key).into(),
    };
    std::fs::write(&config, file.to_text().unwrap()).unwrap();
    let report = json_of(&bounded_policy(h, &config, &data, 0));
    assert!(report["datasets"].as_array().unwrap().is_empty());
}

#[test]
fn offline_catalog_runs_preserve_history_and_survive_repository_copy() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("data");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        for name in ["alpha", "beta", "gamma"] {
            let ds = catalog.create(name, &Default::default()).unwrap();
            ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").unwrap();
            ds.store()
                .create_snapshot("one", &sparkles::history::At::Head, Some("original".into()))
                .unwrap();
            ds.update("INSERT DATA { <urn:b> <urn:p> 2 }").unwrap();
            ds.store().compact().unwrap();
        }
    }
    std::fs::write(data.join("models.json"), br#"{"format":1,"roles":{}}"#).unwrap();
    for repo in ["src", "dst"] {
        expect(
            h,
            &[
                "backup",
                "repo",
                "add",
                repo,
                "--path",
                s(&h.join(repo)),
                "--fastcdc",
            ],
            0,
        );
    }
    expect(
        h,
        &[
            "backup",
            "create",
            "--data-dir",
            s(&data),
            "--repo",
            "src",
            "--dataset",
            "alpha,beta",
            "--name",
            "pair",
        ],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "create",
            "--data-dir",
            s(&data),
            "--repo",
            "src",
            "--whole-server",
            "--include-history",
            "--name",
            "whole",
        ],
        0,
    );
    expect(h, &["backup", "repo", "copy", "src", "dst"], 0);
    expect(h, &["backup", "repo", "gc", "--yes", "dst", "--dry-run"], 0);
    expect(
        h,
        &["backup", "repo", "verify", "dst", "--level", "data"],
        0,
    );
    let marker = h.join("src").join(sparkles_backup::layout::MARKER);
    let mut value: J = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    assert!(value.as_object_mut().unwrap().remove("chunking").is_some());
    // A structurally valid downgrade must still conflict with the operator's pin.
    value["format"] = sparkles_backup::layout::FORMAT.into();
    std::fs::write(&marker, serde_json::to_vec(&value).unwrap()).unwrap();
    let refusal = expect(h, &["backup", "repo", "test", "src"], 1);
    assert!(
        stderr(&refusal).contains("chunking"),
        "{}",
        stderr(&refusal)
    );
    for (name, count) in [("pair", 2), ("whole", 3)] {
        let out = h.join(name);
        std::fs::create_dir(&out).unwrap();
        let view = json_of(&expect(
            h,
            &["backup", "show", name, "--repo", "dst", "--format", "json"],
            0,
        ));
        assert_eq!(view["members"].as_array().unwrap().len(), count);
        expect(
            h,
            &[
                "backup",
                "restore-server",
                "--yes",
                name,
                "--data-dir",
                s(&out),
                "--repo",
                "dst",
            ],
            0,
        );
        expect(
            h,
            &[
                "backup",
                "restore-server",
                "--yes",
                name,
                "--data-dir",
                s(&out),
                "--repo",
                "dst",
            ],
            1,
        );
        assert!(!out.join("models.json").exists());
        assert_eq!(
            out.join("restore-paused/models.json").exists(),
            name == "whole"
        );
        assert_eq!(sparkles::Catalog::inspect(&out).unwrap().len(), count);
        let catalog = sparkles::Catalog::open(&out, Default::default()).unwrap();
        let ds = catalog.get("alpha").unwrap();
        assert_eq!(ds.store().snapshot().len(), 2);
        assert_eq!(ds.store().named_snapshot("one").is_some(), name == "whole");
        if name == "whole" {
            assert_eq!(
                ds.store()
                    .snapshot_at(
                        &sparkles::history::At::Snapshot("one".into()),
                        &Default::default()
                    )
                    .unwrap()
                    .0
                    .len(),
                1
            );
        }
    }
}

#[test]
fn remote_commands_wait_for_tasks_and_restore_the_server_offline() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("data");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        for name in ["alpha", "beta"] {
            catalog
                .create(name, &Default::default())
                .unwrap()
                .update("INSERT DATA { <urn:a> <urn:p> 1 }")
                .unwrap();
        }
    }
    let server = Server::start(&data);
    let url = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::blocking::Client::new();
    for repo in ["src", "dst"] {
        let response = client
            .post(format!("{url}/api/v1/server/backups/repositories"))
            .header("content-type", "application/json")
            .body(serde_json::json!({"name":repo,"type":"fs","path":h.join(repo)}).to_string())
            .send()
            .unwrap();
        assert!(
            response.status().is_success(),
            "{}",
            response.text().unwrap()
        );
    }
    let remote = |args: &[&str]| {
        let mut args = args.to_vec();
        args.extend(["--server", &url]);
        json_of(&expect(h, &args, 0))
    };
    assert_eq!(
        remote(&[
            "backup",
            "create",
            "--repo",
            "src",
            "--dataset",
            "alpha",
            "--name",
            "single",
            "--include-history"
        ])["state"],
        "done"
    );
    assert_eq!(
        remote(&["backup", "list", "--repo", "src"])["backups"][0]["name"],
        "single"
    );
    assert_eq!(
        remote(&["backup", "show", "single", "--repo", "src"])["dataset"]["name"],
        "alpha"
    );
    assert_eq!(
        remote(&[
            "backup", "verify", "single", "--level", "restore", "--repo", "src"
        ])["state"],
        "done"
    );
    assert_eq!(
        remote(&[
            "backup",
            "create",
            "--repo",
            "src",
            "--dataset",
            "*",
            "--name",
            "all"
        ])["state"],
        "done"
    );
    assert_eq!(
        remote(&[
            "backup",
            "create",
            "--repo",
            "src",
            "--whole-server",
            "--name",
            "server"
        ])["state"],
        "done"
    );
    assert_eq!(
        remote(&["backup", "show", "server", "--repo", "src"])["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        remote(&[
            "backup", "verify", "all", "--level", "restore", "--repo", "src"
        ])["state"],
        "done"
    );
    assert_eq!(
        remote(&["backup", "repo", "copy", "src", "dst", "--name", "server"])["detail"]["copied"]
            [0],
        "server"
    );
    assert_eq!(
        remote(&[
            "backup",
            "restore",
            "--yes",
            "single",
            "--as",
            "recovered",
            "--repo",
            "src"
        ])["state"],
        "done"
    );
    assert!(remote(&["backup", "delete", "--yes", "single", "--repo", "src"]).is_null());
    assert!(remote(&["backup", "repo", "verify", "dst", "--no-wait"])["id"].is_string());
    let restored = h.join("restored");
    expect(
        h,
        &[
            "backup",
            "restore-server",
            "--yes",
            "server",
            "--repo",
            &file_url(&h.join("dst")),
            "--data-dir",
            s(&restored),
        ],
        0,
    );
    assert_eq!(sparkles::Catalog::inspect(&restored).unwrap().len(), 2);
}

#[cfg(unix)]
#[test]
fn offline_capture_refuses_linked_license_catalogs_even_under_warn() {
    use std::{fs, os::unix::fs::symlink};

    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("data");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog.create("wiki", &Default::default()).unwrap();
    }
    // A partial run never reaches the whole-server file capture. The license
    // lookup itself must refuse the link before it can warn and continue.
    let capture = |extra: &[&str]| {
        let mut args = vec![
            "backup",
            "create",
            "--data-dir",
            s(&data),
            "--dataset",
            "wiki",
            "--repo",
            "memory://",
        ];
        args.extend_from_slice(extra);
        run_in(h, &args)
    };
    let external = h.join("external");
    fs::create_dir(&external).unwrap();
    let target = h.join("catalog");
    fs::write(&target, r#"{"format":1,"resources":[]}"#).unwrap();
    for (root, args) in [
        (&data, vec![]),
        (&external, vec!["--license-catalog", s(&external)]),
    ] {
        let path = root.join("resources.json");
        symlink(&target, &path).unwrap();
        let output = capture(&args);
        assert!(!output.status.success());
        let message = stderr(&output);
        assert!(
            message.contains("resources.json") && message.contains("symbolic link"),
            "{message}"
        );
        fs::remove_file(&path).unwrap();
        fs::copy(&target, path).unwrap();
        let output = capture(&args);
        assert!(output.status.success(), "{}", stderr(&output));
    }
}

#[cfg(unix)]
#[test]
fn offline_capture_refuses_linked_reasoning_records_before_open() {
    use std::{fs, os::unix::fs::symlink};

    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let db = database(h);
    let root = Path::new(&db);
    let branch = {
        let store = sparkles::store::Store::open(root, Default::default()).unwrap();
        store.create_branch("work", &Default::default()).unwrap();
        root.join("branches")
            .join(store.branch_id_of("work").unwrap().to_string())
    };
    let target = h.join("record");
    fs::write(&target, r#"{"reasoningFormat":2,"profile":"rdfs","commit":0,"inferred":1,"at":"2026-01-01T00:00:00Z"}"#).unwrap();
    for (dir, name) in [(root, "main"), (branch.as_path(), "work")] {
        let record = dir.join("reasoning.json");
        let args = [
            "backup",
            "create",
            "--store",
            &db,
            "--branch",
            name,
            "--repo",
            "memory://",
        ];
        symlink(&target, &record).unwrap();
        let output = run_in(h, &args);
        assert!(!output.status.success());
        let message = stderr(&output);
        assert!(
            message.contains("reasoning.json") && message.contains("symbolic link"),
            "{message}"
        );
        fs::remove_file(&record).unwrap();
        fs::copy(&target, record).unwrap();
        expect(h, &args, 0);
    }
}

#[cfg(unix)]
#[test]
fn offline_capture_refuses_links_before_writing_or_reading_through_them() {
    use std::{fs, os::unix::fs::symlink};
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("data");
    let actual = h.join("actual");
    fs::create_dir(&actual).unwrap();
    let capture = || {
        run_in(
            h,
            &[
                "backup",
                "create",
                "--data-dir",
                s(&data),
                "--whole-server",
                "--repo",
                "memory://",
                "--name",
                "nightly",
            ],
        )
    };
    symlink(&actual, &data).unwrap();
    let output = capture();
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("symbolic links"),
        "{}",
        stderr(&output)
    );
    assert!(!actual.join("catalog.lock").exists());
    fs::remove_file(&data).unwrap();
    fs::create_dir(&data).unwrap();
    let lock = data.join("catalog.lock");
    let sentinel = actual.join("sentinel");
    fs::write(&sentinel, "untouched").unwrap();
    symlink(&sentinel, &lock).unwrap();
    assert!(!capture().status.success());
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched");
    fs::remove_file(lock).unwrap();
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog.create("wiki", &Default::default()).unwrap();
    }
    // Valid metadata reached through a link must be refused even when the
    // catalog and the dataset directory themselves are regular directories.
    for path in [
        "databases/wiki/dataset.json",
        "databases/wiki",
        "databases",
        "config.json",
    ] {
        let original = data.join(path);
        let outside = actual.join("outside");
        fs::rename(&original, &outside).unwrap();
        symlink(&outside, &original).unwrap();
        assert!(!capture().status.success(), "followed {path}");
        fs::remove_file(&original).unwrap();
        fs::rename(&outside, &original).unwrap();
    }
    let output = capture();
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn restored_server_sends_no_embeddings_until_reinstated() {
    check_paused_startup(true);
}

#[test]
fn restored_standalone_sends_no_embeddings_until_reinstated() {
    check_paused_startup(false);
}

fn check_paused_startup(whole: bool) {
    use sparkles::vector::embed::mock::MockProvider;
    use std::fs;

    let mock = MockProvider::start(8);
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("data");
    let out = h.join("restored");
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        let ds = catalog.create("wiki", &Default::default()).unwrap();
        ds.update(r#"INSERT DATA { <urn:a> <urn:label> "private text" }"#)
            .unwrap();
    }
    // A direct URL bypasses model resolution, so moving models.json alone
    // would leave a live worker on the first writable startup.
    let vectors = serde_json::to_vec(&serde_json::json!({
        "formatVersion": 1,
        "indexes": {
            "names": {"predicate":"urn:emb","dimension":8,"embedding":{
                "model":"mock-model","url":mock.url(),"predicates":["urn:label"]
            }},
            "plain": {"predicate":"urn:other","dimension":8}
        }
    }))
    .unwrap();
    let models = br#"{"format":1,"roles":{}}"#;
    let path = "databases/wiki/vector.json";
    fs::write(data.join(path), &vectors).unwrap();
    fs::write(data.join("models.json"), models).unwrap();
    let configs = [
        ("git-sync.json", r#"{"formatVersion":1,"remotes":{}}"#),
        ("graphrag.json", r#"{"format":1}"#),
        (
            "memory.json",
            r#"{"format":2,"scratchBranches":{"ttl":"1d"}}"#,
        ),
        ("ontology-classify.json", r#"{"format":1}"#),
    ];
    let db = data.join("databases/wiki");
    for (file, contents) in configs {
        fs::write(db.join(file), contents).unwrap();
    }
    expect(
        h,
        &["backup", "repo", "add", "src", "--path", s(&h.join("repo"))],
        0,
    );
    if whole {
        expect(
            h,
            &[
                "backup",
                "create",
                "--data-dir",
                s(&data),
                "--whole-server",
                "--repo",
                "src",
                "--name",
                "nightly",
            ],
            0,
        );
        expect(
            h,
            &[
                "backup",
                "restore-server",
                "--yes",
                "nightly",
                "--data-dir",
                s(&out),
                "--repo",
                "src",
            ],
            0,
        );
    } else {
        expect(
            h,
            &[
                "backup",
                "create",
                "--store",
                s(&db),
                "--repo",
                "src",
                "--name",
                "nightly",
            ],
            0,
        );
        expect(
            h,
            &[
                "backup",
                "restore",
                "--yes",
                "nightly",
                "--data-dir",
                s(&out),
                "--as",
                "wiki",
                "--repo",
                "src",
            ],
            0,
        );
    }
    let restored = out.join("databases/wiki");
    let local = restored.join("restore-paused");
    let start = || Server::start_with(&out, &["--outbound-allow-private"]);
    let wait_for_request = || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while mock.state().requests == 0 {
            assert!(
                Instant::now() < deadline,
                "embedding worker did not contact the mock"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    {
        let server = start();
        let status = server.get("/api/v1/datasets/wiki");
        let files = status["restoredFrom"]["quarantined"].as_array().unwrap();
        for (file, contents) in configs {
            assert!(!restored.join(file).exists(), "activated {file}");
            assert_eq!(fs::read_to_string(local.join(file)).unwrap(), contents);
            assert!(files.contains(&J::String(format!("restore-paused/{file}"))));
        }
        assert_eq!(
            files.contains(&J::String("restore-paused/vector.json".into())),
            !whole
        );
        let index = server.get("/$/vector/wiki/names");
        let index = server.get("/api/v1/datasets/wiki/indexes/vector/names");
        if !index["embedding"].is_null() {
            wait_for_request();
        }
        assert_eq!(mock.state().requests, 0);
        assert!(index["embedding"].is_null(), "{index}");
        assert_eq!(
            server.get("/api/v1/datasets/wiki/indexes/vector/plain")["predicate"],
            "urn:other"
        );
    }
    assert_eq!(mock.state().requests, 0);
    assert!(!out.join("models.json").exists());
    let paused = out.join("restore-paused");
    let original = if whole {
        paused.join(path)
    } else {
        local.join("vector.json")
    };
    assert_eq!(fs::read(&original).unwrap(), vectors);
    fs::copy(original, out.join(path)).unwrap();
    if whole {
        assert_eq!(fs::read(paused.join("models.json")).unwrap(), models);
        fs::copy(paused.join("models.json"), out.join("models.json")).unwrap();
    }
    let _server = start();
    wait_for_request();
    assert_eq!(mock.state().inputs, ["private text"]);
}

#[path = "../../../sparkles-backup/tests/common/protected.rs"]
mod protected;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protected_inventory_recovers_shadowed_versions_without_overwriting() {
    let fixture = protected::Fixture::create().await;
    let home = fixture.home.path();
    let config = home.join("backup.toml");
    std::fs::write(&config, &fixture.config).unwrap();
    let run = |cmd, args: &[&str], code| {
        let mut argv = vec![
            "backup",
            "protected",
            cmd,
            "--repo",
            "test",
            "--backup-config",
            s(&config),
            "--format",
            "json",
        ];
        if cmd == "restore" {
            argv.push("--yes");
        }
        argv.extend_from_slice(args);
        expect(home, &argv, code)
    };
    let export = run("export", &["--name", "good"], 0);
    let file = home.join("inventory.json");
    std::fs::write(&file, &export.stdout).unwrap();
    let check = || ["--inventory", s(&file)];
    assert_eq!(
        json_of(&run("check", &check(), 0))["shadowedObjects"],
        serde_json::json!([])
    );
    let keys = fixture.shadow(&json_of(&export));
    let output = run("check", &check(), 2);
    assert_eq!(json_of(&output)["shadowedObjects"], serde_json::json!(keys));
    let target = home.join("recovered");
    let restore = ["--inventory", s(&file), "--to", s(&target)];
    let mut dry = restore.to_vec();
    dry.push("--dry-run");
    run("restore", &dry, 2);
    assert!(!target.exists());
    run("restore", &restore, 0);
    let recovered = sparkles::Dataset::open(&target).unwrap();
    assert_eq!(
        recovered.dataset_id(),
        sparkles::Dataset::open(home.join("original"))
            .unwrap()
            .dataset_id()
    );
    assert!(recovered.ask("ASK { <urn:good> <urn:p> 7 }").unwrap());
    drop(recovered);
    run("restore", &restore, 1);
    run("check", &check(), 2);
    std::fs::write(&file, b"{}").unwrap();
    assert!(stderr(&run("check", &check(), 1)).contains("invalid Object Lock inventory"));
}

#[cfg(unix)]
#[test]
fn restored_server_rotates_secrets_from_a_retired_key() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let data = h.join("data");
    let restored = h.join("restored");
    let ring = h.join("ring.json");
    let source = format!("ring-file:{}", s(&ring));
    let primary = "01".repeat(32);
    let retired = "02".repeat(32);
    let write_ring = |keys: J| {
        fs::write(
            &ring,
            serde_json::json!({"format":1,"keys":keys}).to_string(),
        )
        .unwrap();
        fs::set_permissions(&ring, fs::Permissions::from_mode(0o600)).unwrap();
    };
    write_ring(serde_json::json!([retired]));
    {
        let catalog = sparkles::Catalog::open(&data, Default::default()).unwrap();
        catalog.create("wiki", &Default::default()).unwrap();
    }
    fs::create_dir_all(data.join("secrets")).unwrap();
    fs::write(data.join("secrets/gw"), "old-value").unwrap();
    let start = |path: &Path| Server::start_with(path, &["--secrets-key", &source]);
    let old = start(&data).get("/api/v1/server/secrets")["activeKeyId"].clone();
    expect(
        h,
        &["backup", "repo", "add", "src", "--path", s(&h.join("repo"))],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "create",
            "--data-dir",
            s(&data),
            "--whole-server",
            "--repo",
            "src",
            "--name",
            "nightly",
        ],
        0,
    );
    expect(
        h,
        &[
            "backup",
            "restore-server",
            "--yes",
            "--yes",
            "nightly",
            "--data-dir",
            s(&restored),
            "--repo",
            "src",
        ],
        0,
    );
    assert!(!restored.join("secrets-recovery.json").exists());
    write_ring(serde_json::json!([primary, retired]));
    {
        let server = start(&restored);
        let status = server.get("/api/v1/server/secrets");
        assert_eq!(status["ringKeyIds"][1], old);
        assert_eq!(status["staleKeyCount"], 1);
        let response = reqwest::blocking::Client::new()
            .post(format!(
                "http://127.0.0.1:{}/api/v1/server/secrets/rotate",
                server.port
            ))
            .send()
            .unwrap();
        assert_eq!(response.status(), 200);
    }
    write_ring(serde_json::json!([primary]));
    assert_eq!(
        start(&restored).get("/api/v1/server/secrets")["staleKeyCount"],
        0
    );
}
