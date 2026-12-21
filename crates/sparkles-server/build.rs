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
        let path = Path::new(&path);
        if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
        } else if name.starts_with("refs/") {
            // A packed branch gets a new loose ref on the next commit. Its
            // containing directory might itself not have been created yet.
            if let Some(parent) = path.ancestors().find(|p| p.is_dir()) {
                println!("cargo:rerun-if-changed={}", parent.display());
            }
        }
    }
    git(&["rev-parse", "--verify", "HEAD"])
}

fn build_identity() {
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
