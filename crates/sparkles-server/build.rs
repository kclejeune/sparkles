// The web UI is embedded from ui/build when it has been built (`pnpm -C ui build`).
// When ui/build/index.html is absent, `ui.rs` serves a built-in placeholder so building
// the server neither mutates the source tree nor emits `cargo:rerun-if-changed` on a
// missing directory (which Cargo treats as always dirty). Watching the existing `ui/`
// parent directory while `ui/build` is absent keeps unchanged UI-less builds fresh while
// triggering a rebuild as soon as `ui/build` is created.
fn main() {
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
