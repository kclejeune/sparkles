//! Build identity shared by the server endpoint and the installed CLI.
use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn revision() -> Option<String> {
    // Do not mistake a source distribution unpacked in another repo for that repo.
    if !Path::new("../../.git").exists() {
        return None;
    }
    // Ask Git for the paths since a linked checkout has its own HEAD and shares refs.
    for name in ["HEAD", "packed-refs"]
        .into_iter()
        .map(str::to_owned)
        .chain(git(&["symbolic-ref", "-q", "HEAD"]))
    {
        let path = git(&["rev-parse", "--git-path", &name])?;
        if Path::new(&path).is_file() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    git(&["rev-parse", "--verify", "HEAD"])
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SPARKLES_BUILD_COMMIT");
    let commit = std::env::var("SPARKLES_BUILD_COMMIT")
        .ok()
        .or_else(revision)
        .unwrap_or_else(|| "unknown".into());
    assert!(
        commit == "unknown"
            || (matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit())),
        "SPARKLES_BUILD_COMMIT must be a full Git object ID"
    );
    println!("cargo:rustc-env=SPARKLES_BUILD_COMMIT={commit}");
    println!(
        "cargo:rustc-env=SPARKLES_TARGET={}",
        std::env::var("TARGET").unwrap()
    );
}
