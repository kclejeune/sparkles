//! Build identity of the language bindings, as `sparkles-server`'s build script records it
//! for the CLI and the HTTP API. The source distributions carry this crate without the
//! server, so the two scripts do not share a file.
use std::path::Path;
use std::process::Command;

/// The variables that make Git use another repository than the one of its directory. A hook
/// or a shell may set them. `GIT_CONFIG_*` stays, since it can carry `safe.directory`.
const REPOSITORY_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
];

fn git(package: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    command.current_dir(package).args(args);
    for name in REPOSITORY_VARIABLES {
        command.env_remove(name);
    }
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Rebuild when the file `name` of the Git directory changes. False when there is none.
fn watch(package: &Path, name: &str) -> bool {
    // Ask Git for the path since a linked worktree has its own HEAD and shares the refs.
    let Some(path) = git(package, &["rev-parse", "--git-path", name]) else {
        return false;
    };
    let found = package.join(&path).is_file();
    if found {
        println!("cargo:rerun-if-changed={path}");
    }
    found
}

/// Whether the directory `package` of this crate is in a Sparkles checkout, whose root has
/// the Git directory. A source distribution has this crate directly below its own root, so
/// when it is unpacked at the root of another checkout, `../..` is that checkout. It may
/// even be a Sparkles checkout, so its copy of this crate must be the one being built.
fn in_checkout(package: &Path) -> bool {
    let root = package.join("../..");
    let same = |a: &Path, b: &Path| matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b);
    root.join(".git").exists()
        && root.join("crates/sparkles-server/Cargo.toml").is_file()
        && same(&root.join("crates/sparkles-binding-support"), package)
}

/// The commit of the checkout that holds the directory `package` of this crate.
pub fn revision(package: &Path) -> Option<String> {
    if !in_checkout(package) {
        return None;
    }
    // The reflog of HEAD changes with every commit and checkout of this worktree. The refs
    // are shared with every linked worktree, so watching them would rebuild the bindings,
    // and fail a build that is running, whenever another worktree commits or fetches.
    if !watch(package, "logs/HEAD") {
        // Without a reflog, HEAD and its branch are all there is to watch.
        watch(package, "packed-refs");
        if let Some(branch) = git(package, &["symbolic-ref", "-q", "HEAD"])
            && !watch(package, &branch)
        {
            // A packed branch gets a loose ref on the next commit, in a directory that
            // might not exist yet.
            let path = git(package, &["rev-parse", "--git-path", &branch])?;
            if let Some(parent) = Path::new(&path)
                .ancestors()
                .find(|p| package.join(p).is_dir())
            {
                println!("cargo:rerun-if-changed={}", parent.display());
            }
        }
    }
    watch(package, "HEAD");
    git(package, &["rev-parse", "--verify", "HEAD"])
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SPARKLES_BUILD_COMMIT");
    let commit = std::env::var("SPARKLES_BUILD_COMMIT")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| revision(Path::new(".")))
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
