//! Build identity of the language bindings, as `sparkles-server`'s build script records it
//! for the CLI and the HTTP API. The source distributions carry this crate without the
//! server, so the two scripts do not share a file.
use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Rebuild when the file `name` of the Git directory changes. False when there is none.
fn watch(name: &str) -> bool {
    // Ask Git for the path since a linked worktree has its own HEAD and shares the refs.
    let Some(path) = git(&["rev-parse", "--git-path", name]) else {
        return false;
    };
    let found = Path::new(&path).is_file();
    if found {
        println!("cargo:rerun-if-changed={path}");
    }
    found
}

fn revision() -> Option<String> {
    // Do not mistake a source distribution unpacked in another repo for that repo.
    if !Path::new("../../.git").exists() {
        return None;
    }
    // The reflog of HEAD changes with every commit and checkout of this worktree. The refs
    // are shared with every linked worktree, so watching them would rebuild the bindings,
    // and fail a build that is running, whenever another worktree commits or fetches.
    if !watch("logs/HEAD") {
        // Without a reflog, HEAD and its branch are all there is to watch.
        watch("packed-refs");
        if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"])
            && !watch(&branch)
        {
            // A packed branch gets a loose ref on the next commit, in a directory that
            // might not exist yet.
            let path = git(&["rev-parse", "--git-path", &branch])?;
            if let Some(parent) = Path::new(&path).ancestors().find(|p| p.is_dir()) {
                println!("cargo:rerun-if-changed={}", parent.display());
            }
        }
    }
    watch("HEAD");
    git(&["rev-parse", "--verify", "HEAD"])
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SPARKLES_BUILD_COMMIT");
    let commit = std::env::var("SPARKLES_BUILD_COMMIT")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(revision)
        .unwrap_or_else(|| "unknown".into());
    assert!(
        commit == "unknown"
            || (matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit())),
        "SPARKLES_BUILD_COMMIT must be a full Git object ID"
    );
    println!("cargo:rustc-env=SPARKLES_BUILD_COMMIT={commit}");
    for (name, value) in [
        ("SPARKLES_TARGET", "TARGET"),
        ("SPARKLES_PROFILE", "PROFILE"),
    ] {
        println!(
            "cargo:rustc-env={name}={}",
            std::env::var(value).expect("Cargo sets it for build scripts")
        );
    }
}
