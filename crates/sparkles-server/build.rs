// The web UI is embedded from ui/build when it has been built (`pnpm -C ui build`).
// When ui/build/index.html is absent, `ui.rs` serves a built-in placeholder so building
// the server neither mutates the source tree nor emits `cargo:rerun-if-changed` on a
// missing directory (which Cargo treats as always dirty).
fn main() {
    println!("cargo::rustc-check-cfg=cfg(sparkles_ui_built)");
    println!("cargo:rerun-if-changed=build.rs");

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/build");
    if dir.join("index.html").is_file() {
        println!("cargo:rustc-cfg=sparkles_ui_built");
        println!("cargo:rerun-if-changed=../../ui/build");
    } else if dir.exists() {
        println!("cargo:rerun-if-changed=../../ui/build");
    }
}
