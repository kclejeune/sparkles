//! Build identity shared by the server endpoint and the installed CLI.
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

// An archive unpacked inside another repository must not inherit its revision.
fn in_checkout(package: &Path) -> bool {
    let root = package.join("../..");
    root.join(".git").exists()
        && root.join("Cargo.toml").is_file()
        && matches!(
            (root.join("crates/sparkles-server").canonicalize(), package.canonicalize()),
            (Ok(expected), Ok(actual)) if expected == actual
        )
}

/// The commit of the checkout that holds the directory `package` of this crate.
fn revision(package: &Path) -> Option<String> {
    if !in_checkout(package) {
        return None;
    }
    // The reflog of HEAD changes with every commit and checkout of this worktree. The refs
    // are shared with every linked worktree, so watching them would rebuild the server,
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

fn build_identity() {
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
    println!(
        "cargo:rustc-env=SPARKLES_TARGET={}",
        std::env::var("TARGET").unwrap()
    );
}

// The web UI is embedded from ui/build when it has been built (`pnpm -C ui build`).
// When ui/build/index.html is absent, `ui.rs` serves a built-in placeholder so building
// the server neither mutates the source tree nor emits `cargo:rerun-if-changed` on a
// missing directory (which Cargo treats as always dirty). Watching the existing `ui/`
// parent directory while `ui/build` is absent keeps unchanged UI-less builds fresh while
// triggering a rebuild as soon as `ui/build` is created.
fn main() {
    build_identity();
    println!("cargo::rustc-check-cfg=cfg(sparkles_ui_built)");
    println!("cargo:rerun-if-changed=build.rs");

    let mut features: Vec<_> = std::env::vars_os()
        .filter_map(|(key, _)| {
            key.to_str()?
                .strip_prefix("CARGO_FEATURE_")
                .map(|name| name.to_ascii_lowercase().replace('_', "-"))
        })
        .collect();
    features.sort_unstable();
    println!("cargo:rustc-env=SPARKLES_FEATURES={}", features.join(","));
    println!(
        "cargo:rustc-env=SPARKLES_PROFILE={}",
        std::env::var("PROFILE").unwrap()
    );

    let ui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui");
    let build_dir = ui_dir.join("build");
    if build_dir.join("index.html").is_file() {
        println!("cargo:rustc-cfg=sparkles_ui_built");
        println!("cargo:rerun-if-changed=../../ui/build");
    } else if build_dir.exists() {
        println!("cargo:rerun-if-changed=../../ui/build");
    } else if ui_dir.exists() {
        println!("cargo:rerun-if-changed=../../ui");
    }
}
