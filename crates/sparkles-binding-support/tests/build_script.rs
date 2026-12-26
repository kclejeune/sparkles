//! The commit that the build script records comes from this crate's own checkout only.

#[allow(dead_code)]
#[path = "../build.rs"]
mod build;

use std::path::{Path, PathBuf};
use std::process::Command;

/// Commit in a new repository at `root` and return the commit.
fn repository(root: &Path) -> String {
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.org"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "test"]);
    git(&["rev-parse", "HEAD"])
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
