# The Sparkles Tauri v2 desktop workbench (desktop/src-tauri) for Linux.
#
# Built in two Crane layers from desktop/src-tauri/Cargo.lock:
#   0. desktopDeps caches third-party Rust crates (Tauri, WebKitGTK, GTK, Tokio, etc.)
#      independently of the web UI bundle and workspace crate edits.
#   1. sparkles-desktop copies the prebuilt `sparkles-ui` bundle into `../../ui/build`
#      (matching `frontendDist` in desktop/src-tauri/tauri.conf.json), compiles the
#      desktop binary with `tauri/custom-protocol` so the SvelteKit workbench is
#      embedded, wraps it with GTK3/WebKitGTK/GIO runtime hooks, and installs the
#      Freedesktop desktop entry and hicolor icons.
#
# macOS Tauri app-bundle packaging is not supported in this Nix derivation yet; macOS
# installs use the Homebrew cask or the native Tauri bundle workflow.
{
  lib,
  craneLib,
  ui,
  pkg-config,
  wrapGAppsHook3,
  copyDesktopItems,
  makeDesktopItem,
  cairo,
  dbus,
  gdk-pixbuf,
  glib,
  glib-networking,
  gtk3,
  librsvg,
  libsoup_3,
  openssl,
  pango,
  webkitgtk_4_1,
}:
let
  crate = (lib.importTOML ../desktop/src-tauri/Cargo.toml).package;
  sources = import ./sources.nix { inherit lib craneLib; };
  cargoArgs = "--locked --features tauri/custom-protocol";

  commonArgs = {
    pname = "sparkles-desktop";
    inherit (crate) version;
    strictDeps = true;
    sourceRoot = "source/desktop/src-tauri";
    CARGO_PROFILE_RELEASE_DEBUG = "0";
    cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ../desktop/src-tauri/Cargo.lock; };

    nativeBuildInputs = [ pkg-config ];

    buildInputs = [
      cairo
      dbus
      gdk-pixbuf
      glib
      glib-networking
      gtk3
      librsvg
      libsoup_3
      openssl
      pango
      webkitgtk_4_1
    ];
  };

  desktopDeps = craneLib.buildDepsOnly (
    commonArgs
    // {
      dummySrc = sources.mkDesktopDummySrc;
      buildPhaseCargoCommand = "cargoWithProfile build ${cargoArgs}";
      doCheck = false;
    }
  );
in
craneLib.buildPackage (
  commonArgs
  // {
    src = sources.mkDesktopSrc;
    cargoArtifacts = desktopDeps;
    cargoExtraArgs = cargoArgs;
    doCheck = false;

    nativeBuildInputs = commonArgs.nativeBuildInputs ++ [
      wrapGAppsHook3
      copyDesktopItems
    ];

    # Reuse the prebuilt `sparkles-ui` bundle where `tauri.conf.json` expects
    # `frontendDist` (`../../ui/build`), and keep Crane's example stubs for
    # transitive workspace crates.
    postPatch = ''
      chmod u+w ../..
      mkdir -p ../../ui
      cp -r --no-preserve=mode ${ui} ../../ui/build
    ''
    + sources.bindingExampleStubsAt "../../crates" desktopDeps.src;

    desktopItems = [
      (makeDesktopItem {
        name = "sparkles-desktop";
        desktopName = "Sparkles";
        genericName = "RDF & SPARQL Workbench";
        comment = "Open local RDF datasets, run SPARQL queries, and edit ontologies in the Sparkles workbench";
        exec = "sparkles-desktop %F";
        icon = "sparkles-desktop";
        categories = [ "Development" ];
        mimeTypes = [
          "text/turtle"
          "application/trig"
          "application/n-triples"
          "application/n-quads"
          "application/rdf+xml"
          "application/ld+json"
          "text/n3"
          "text/owl-functional"
          "application/trix+xml"
          "application/rdf+thrift"
          "application/rdf+protobuf"
          "application/rdf+json"
        ];
        startupWMClass = "sparkles-desktop";
        terminal = false;
      })
    ];

    postInstall = ''
      install -Dm644 icons/32x32.png $out/share/icons/hicolor/32x32/apps/sparkles-desktop.png
      install -Dm644 icons/128x128.png $out/share/icons/hicolor/128x128/apps/sparkles-desktop.png
      install -Dm644 icons/128x128@2x.png $out/share/icons/hicolor/256x256/apps/sparkles-desktop.png
      install -Dm644 icons/icon.png $out/share/icons/hicolor/512x512/apps/sparkles-desktop.png
      install -Dm644 ${../LICENSE} $out/share/doc/sparkles-desktop/LICENSE
      install -Dm644 ${../THIRD_PARTY_LICENSES-DESKTOP.md} $out/share/doc/sparkles-desktop/THIRD_PARTY_LICENSES-DESKTOP.md
      install -Dm644 ${ui}/licenses.txt $out/share/doc/sparkles-desktop/THIRD_PARTY_LICENSES-UI.md
    '';

    passthru = {
      cargoArtifacts = desktopDeps;
      inherit ui;
    };

    meta = {
      description = "Desktop workbench for the Sparkles RDF/SPARQL database";
      homepage = "https://github.com/kclejeune/sparkles";
      license = lib.licenses.asl20;
      mainProgram = "sparkles-desktop";
      platforms = lib.platforms.linux;
    };
  }
)
