//! The commit that the build script records comes from this crate's own checkout only.

#[allow(dead_code)]
#[path = "../build.rs"]
mod build;

use std::path::{Path, PathBuf};
use std::process::Command;

/// Run Git in `root` without the caller's Git environment and configuration, so that a
/// `GIT_DIR` of a hook or a shell cannot send a fixture's commit to another repository.
fn git(root: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    let output = command
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(root)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Commit in a new repository at `root` and return the commit.
fn repository(root: &Path) -> String {
    git(root, &["init", "-q", "--template="]);
    // The message differs between repositories, since equal commits of the same second would
    // have the same ID.
    let message = root.display().to_string();
    git(root, &["commit", "-q", "--allow-empty", "-m", &message]);
    git(root, &["rev-parse", "HEAD"])
}

/// A copy of this crate at `path`, which stands for its sources in a checkout or an archive.
fn package(path: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("Cargo.toml"), "").unwrap();
    path
}

/// The files that make `root` a Sparkles checkout, and this crate's directory in it.
fn sparkles(root: &Path) -> PathBuf {
    package(root.join("crates/sparkles-server"));
    package(root.join("crates/sparkles-binding-support"))
}

#[test]
fn a_checkout_reports_its_commit() {
    let dir = tempfile::tempdir().unwrap();
    let package = sparkles(dir.path());
    assert_eq!(build::revision(&package), None, "no repository yet");
    let commit = repository(dir.path());
    assert_eq!(build::revision(&package), Some(commit));
}

#[test]
fn a_source_distribution_in_an_unrelated_repository_has_no_commit() {
    let dir = tempfile::tempdir().unwrap();
    repository(dir.path());
    // maturin puts the path dependencies directly below the archive's root
    let flat = package(
        dir.path()
            .join("sparkles_rdf-0.1.0/sparkles-binding-support"),
    );
    assert!(flat.join("../../.git").exists());
    assert_eq!(build::revision(&flat), None);
    // the same in a repository that has directories of the same names
    let vendored = package(dir.path().join("crates/sparkles-binding-support"));
    assert_eq!(build::revision(&vendored), None);
}

#[test]
fn a_source_distribution_in_a_sparkles_checkout_has_no_commit() {
    let dir = tempfile::tempdir().unwrap();
    sparkles(dir.path());
    repository(dir.path());
    let flat = package(
        dir.path()
            .join("sparkles_rdf-0.1.0/sparkles-binding-support"),
    );
    assert_eq!(build::revision(&flat), None);
}

/// Runs the tests above in a process whose Git variables name another repository. Neither
/// the build script nor the fixtures may use it.
#[test]
fn git_variables_of_the_caller_select_no_other_repository() {
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path();
    let commit = repository(other);
    let refs = git(other, &["for-each-ref"]);
    let config = other.join("hostile.gitconfig");
    std::fs::write(
        &config,
        "[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = false\n",
    )
    .unwrap();
    let git_dir = other.join(".git");
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_checkout_reports_its_commit",
            "a_source_distribution_in_an_unrelated_repository_has_no_commit",
            "a_source_distribution_in_a_sparkles_checkout_has_no_commit",
        ])
        .env("GIT_DIR", &git_dir)
        .env("GIT_COMMON_DIR", &git_dir)
        .env("GIT_WORK_TREE", other)
        .env("GIT_INDEX_FILE", git_dir.join("index"))
        .env("GIT_OBJECT_DIRECTORY", git_dir.join("objects"))
        .env("GIT_CONFIG_GLOBAL", &config)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("3 passed"),
        "{output:?}"
    );
    assert_eq!(git(other, &["rev-parse", "HEAD"]), commit);
    assert_eq!(git(other, &["for-each-ref"]), refs);
}
