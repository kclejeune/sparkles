use super::*;
use clap::{Parser, error::ErrorKind};

/// The runtime that listens for Ctrl-C has one thread. It must run while the library
/// blocks, or a cancellation arrives only after the work.
#[test]
fn a_worker_leaves_the_signal_runtime_running() {
    let cli = Cli::with_cancel(Arc::new(AtomicBool::new(false))).unwrap();
    let (started, start) = tokio::sync::oneshot::channel::<()>();
    let cancel = cli.cancel.clone();
    // stands for the Ctrl-C listener
    cli.rt.spawn(async move {
        start.await.unwrap();
        cancel.store(true, Ordering::Relaxed);
    });
    let error = cli
        .on_worker(|_, ctl| {
            started.send(()).unwrap();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while std::time::Instant::now() < end {
                ctl.check()?;
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Ok(())
        })
        .unwrap_err();
    let error = error.downcast_ref::<sparkles::Error>();
    assert!(matches!(error, Some(sparkles::Error::Cancelled)));
}

#[test]
fn closed_backup_preserves_the_reasoning_format_at_the_capture_commit() {
    let dir = tempfile::tempdir().unwrap();
    for format in [2, 3] {
        let mut record = json!({
            "reasoningFormat": format, "profile": "rdfs", "commit": 7,
            "inferred": 1, "at": "2026-01-01T00:00:00Z"
        });
        if format == 3 {
            record["requestedProfile"] = json!("auto");
            record["resolvedProfile"] = json!("rdfs");
        }
        std::fs::write(dir.path().join("reasoning.json"), record.to_string()).unwrap();
        assert!(reasoning_file(dir.path(), 6).unwrap().is_none());
        let (_, bytes) = reasoning_file(dir.path(), 7).unwrap().unwrap();
        let archived: J = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(archived["reasoningFormat"], format);
        assert_eq!(archived["requestedProfile"], record["requestedProfile"]);
        assert_eq!(archived["resolvedProfile"], record["resolvedProfile"]);
    }
}

#[cfg(unix)]
#[test]
fn managed_backup_config_survives_repo_add_and_remove() {
    std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK)
        .spawn(|| {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("declared.toml");
            let link = dir.path().join("backup.toml");
            let repo = dir.path().join("new");
            let text = "version = 1\n[repositories.old]\ntype = 'fs'\npath = '/srv/old'\n";
            std::fs::write(&target, text).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let run = |args: &[&str]| {
                let cli = crate::Cli::try_parse_from(
                    ["sparkles", "repo"]
                        .into_iter()
                        .chain(args.iter().copied())
                        .chain(["--backup-config", link.to_str().unwrap()]),
                )
                .unwrap();
                let crate::Cmd::Repo { cmd } = cli.cmd else {
                    unreachable!()
                };
                let error = run_repo(cmd).unwrap_err();
                assert!(error.to_string().contains("symlink"), "{error}");
                assert_eq!(std::fs::read_link(&link).unwrap(), target);
            };
            let add = ["add", "new", "--path", repo.to_str().unwrap()];
            run(&add);
            run(&["remove", "old"]);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), text);
            std::fs::remove_file(&target).unwrap();
            run(&add);
            assert!(!repo.exists());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn backup_repo_parser_parity() {
    std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK)
        .spawn(|| {
            for prefix in [&["sparkles", "repo"][..], &["sparkles", "backup", "repo"]] {
                let parse =
                    |args: &[&str]| crate::Cli::try_parse_from(prefix.iter().chain(args).copied());
                let cli = parse(&[
                    "key",
                    "--backup-config",
                    "backup.toml",
                    "list",
                    "--repo",
                    "local",
                    "--repository-key-env",
                    "BACKUP_KEY",
                    "--json",
                ])
                .unwrap();
                let cmd = match cli.cmd {
                    crate::Cmd::Repo { cmd }
                    | crate::Cmd::Backup(crate::cli::commands::backup::BackupArgs {
                        cmd: Some(BackupCmd::Repo { cmd }),
                        ..
                    }) => cmd,
                    _ => panic!("expected a repository command for {prefix:?}"),
                };
                let RepoCmd::Key {
                    command: RepoKeyCmd::List { repo },
                    config,
                    out,
                } = cmd
                else {
                    panic!("expected a key list command for {prefix:?}");
                };
                assert_eq!(repo, "local");
                assert_eq!(
                    config.backup_config.as_deref(),
                    Some(Path::new("backup.toml"))
                );
                assert_eq!(config.repository_key_env, ["BACKUP_KEY"]);
                assert!(out.json);

                for (args, kind) in [
                    (&["add", "local"][..], ErrorKind::MissingRequiredArgument),
                    (
                        &["add", "local", "--path", "repo", "--s3", "bucket"],
                        ErrorKind::ArgumentConflict,
                    ),
                ] {
                    assert_eq!(
                        parse(args).err().unwrap().kind(),
                        kind,
                        "{prefix:?} {args:?}"
                    );
                }
            }
            assert!(
                crate::Cli::try_parse_from(["sparkles", "backup", "--loc", "db", "repo", "list"])
                    .is_err()
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn named_credential_sources_are_defined_once_and_then_named() {
    let file = Path::new("/etc/sparkles/backup.toml");
    let mut f = ConfigFile {
        version: 1,
        ..Default::default()
    };
    let env = parse_credentials("env:MINIO_KEY,MINIO_SECRET").unwrap();
    // without a name: the source itself, the provider chain by default
    assert_eq!(
        credential_source(&mut f, file, None, None).unwrap(),
        (Credentials::Default, false)
    );
    assert_eq!(
        credential_source(&mut f, file, Some(env.clone()), None).unwrap(),
        (env.clone(), false)
    );
    assert!(f.credentials.is_empty());
    // a name not defined yet needs a source
    let e = credential_source(&mut f, file, None, Some("minio".into())).unwrap_err();
    assert!(e.to_string().contains("no [credentials.minio]"), "{e}");
    // defined with one, then named by itself or with the same source
    let named = Credentials::Named {
        name: "minio".into(),
    };
    assert_eq!(
        credential_source(&mut f, file, Some(env.clone()), Some("minio".into())).unwrap(),
        (named.clone(), true)
    );
    assert_eq!(
        Credentials::from(f.credentials["minio"].clone()),
        env.clone()
    );
    assert_eq!(
        credential_source(&mut f, file, None, Some("minio".into())).unwrap(),
        (named.clone(), false)
    );
    assert_eq!(
        credential_source(&mut f, file, Some(env), Some("minio".into())).unwrap(),
        (named.clone(), false)
    );
    // another source under the same name is refused
    let e = credential_source(
        &mut f,
        file,
        Some(Credentials::Default),
        Some("minio".into()),
    )
    .unwrap_err();
    assert!(e.to_string().contains("otherwise"), "{e}");
    assert!(credential_source(&mut f, file, None, Some("Bad Name".into())).is_err());
    // the file a server reads: the repository names the source
    let cfg = RepoConfig {
        name: "s3-main".into(),
        kind: RepoType::S3,
        bucket: Some("kg".into()),
        credentials: named,
        ..Default::default()
    };
    f.repositories
        .insert(cfg.name.clone(), RepoToml::from_config(&cfg));
    let text = f.to_text().unwrap();
    assert!(text.contains("[credentials.minio]"), "{text}");
    let back = ConfigFile::parse(&text).unwrap();
    assert_eq!(back, f);
    assert_eq!(
        back.resolve_credentials(cfg).unwrap().credentials,
        Credentials::from(f.credentials["minio"].clone())
    );
}
