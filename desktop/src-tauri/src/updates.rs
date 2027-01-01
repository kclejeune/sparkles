//! Only the native Help menu and the startup hook can request updates.
//! No updater permissions are granted to the workbench or remote instances.
use crate::{closing, menu};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use sparkles_runtime::config::layout::Layout;
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use tauri::{
    AppHandle, Manager, Url,
    utils::{config::BundleType, platform::bundle_type},
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio_util::sync::CancellationToken;

const LATEST: &str = "https://github.com/kclejeune/sparkles/releases/latest/download/latest.json";
const PUBLIC_KEY: Option<&str> = option_env!("TAURI_SIGNING_PUBLIC_KEY");
const CONSENT: &[u8] = b"enabled\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
    Standalone,
    Homebrew,
    Debian,
    Disabled,
}

fn channel(exe: &Path, bundle: Option<BundleType>, image: Option<&Path>, cask: bool) -> Channel {
    use BundleType::*;
    if exe.starts_with("/nix/store") || image.is_some_and(|p| p.starts_with("/nix/store")) {
        return Channel::Disabled;
    }
    match bundle {
        Some(App | Dmg) if cask || in_caskroom(exe) => Channel::Homebrew,
        Some(Deb) => Channel::Debian,
        // On macOS Tauri also reports App for a loose executable. Only let
        // the installer replace a real application bundle.
        Some(App | Dmg) if app_bundle(exe).is_some() => Channel::Standalone,
        Some(Msi | Nsis) => Channel::Standalone,
        Some(AppImage) if image.is_some_and(Path::is_absolute) => Channel::Standalone,
        // Fail closed for unpackaged binaries and other distribution formats.
        _ => Channel::Disabled,
    }
}

fn app_bundle(exe: &Path) -> Option<&Path> {
    let app = exe.ancestors().nth(3)?;
    (exe.parent()?.ends_with("Contents/MacOS") && app.extension()? == "app").then_some(app)
}

fn in_caskroom(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == "Caskroom")
}

// Finder starts apps without Homebrew's variables. A custom prefix normally
// appears in the `brew shellenv` line of a shell startup file. These paths are
// only places to look. Ownership also needs a link to the running bundle.
fn caskrooms(var: impl Fn(&str) -> Option<OsString>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut prefixes: Vec<PathBuf> = vec!["/opt/homebrew".into(), "/usr/local".into()];
    prefixes.extend(var("HOMEBREW_PREFIX").map(Into::into));
    if let Some(home) = home {
        prefixes.push(home.join("homebrew"));
        for file in [
            ".zprofile",
            ".zshrc",
            ".zshenv",
            ".profile",
            ".bash_profile",
            ".bashrc",
            ".config/fish/config.fish",
        ] {
            let file = home.join(file);
            if !file.metadata().is_ok_and(|m| m.is_file()) {
                continue;
            }
            let text = fs::read(file).unwrap_or_default();
            for word in String::from_utf8_lossy(&text)
                .split(|c: char| c.is_whitespace() || "\"'`();=&|<>".contains(c))
            {
                let Some(prefix) = word.strip_suffix("/bin/brew") else {
                    continue;
                };
                prefixes.push(
                    ["~/", "$HOME/", "${HOME}/"]
                        .iter()
                        .find_map(|start| prefix.strip_prefix(start))
                        .map_or_else(|| prefix.into(), |rest| home.join(rest)),
                );
            }
        }
    }
    prefixes
        .into_iter()
        .map(|prefix| prefix.join("Caskroom"))
        .chain(var("HOMEBREW_CASKROOM").map(Into::into))
        .filter(|dir| dir.is_absolute())
        .collect()
}

fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.map(|entry| Ok(entry?.path())).collect(),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(vec![])
        }
        Err(e) => Err(e),
    }
}

// Homebrew names itself as the download agent in the third quarantine field.
fn cask_agent(quarantine: &[u8]) -> bool {
    std::str::from_utf8(quarantine)
        .ok()
        .and_then(|value| value.split(';').nth(2))
        .is_some_and(|agent| matches!(agent, "Homebrew Cask" | r"Homebrew\x20Cask"))
}

/// A cask moves its app to Applications and leaves a link to it at
/// `Caskroom/sparkles/VERSION/Sparkles.app`. Match that link to the running
/// bundle, since a Caskroom alone says nothing about another copy. An
/// unreadable Caskroom is an error because ownership is then unknown.
fn cask_owns(exe: &Path, caskrooms: &[PathBuf], quarantine: &[Vec<u8>]) -> io::Result<bool> {
    let real = exe.canonicalize()?;
    let Some(bundle) = app_bundle(&real) else {
        return Ok(false);
    };
    if in_caskroom(exe) || in_caskroom(&real) || quarantine.iter().any(|q| cask_agent(q)) {
        return Ok(true);
    }
    for room in caskrooms {
        for version in entries(&room.join("sparkles"))? {
            for app in entries(&version)? {
                if app.extension().is_none_or(|s| s != "app") {
                    continue;
                }
                match app.canonicalize() {
                    Ok(target) if target == bundle => return Ok(true),
                    Ok(_) => (),
                    // The app was moved or deleted outside Homebrew.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(false)
}

// Homebrew marks every file in the bundle. The usual command to clear the
// attribute without `-r` leaves the files inside it marked.
#[cfg(target_os = "macos")]
fn quarantine(exe: &Path) -> io::Result<Vec<Vec<u8>>> {
    let real = exe.canonicalize()?;
    let Some(bundle) = app_bundle(&real) else {
        return Ok(vec![]);
    };
    let mut found = Vec::new();
    for path in [bundle, &bundle.join("Contents/Info.plist"), &real] {
        found.extend(xattr::get(path, "com.apple.quarantine")?);
    }
    Ok(found)
}

#[cfg(not(target_os = "macos"))]
fn quarantine(_: &Path) -> io::Result<Vec<Vec<u8>>> {
    Ok(vec![])
}

struct Updates {
    channel: Channel,
    consent: PathBuf,
    key: Option<&'static str>,
    active: Mutex<Option<CancellationToken>>,
}

fn allowed(channel: Channel, air_gapped: bool, key: Option<&str>) -> Option<&str> {
    key.map(str::trim)
        .filter(|key| channel == Channel::Standalone && !air_gapped && !key.is_empty())
}

// One process serves windows from both storage layouts, and the updater
// replaces the application for all of them. Keep a single choice in the native
// config directory whichever layout is selected at startup or has focus.
fn consent_path() -> Result<PathBuf> {
    Ok(Layout::Native.config()?.join("update-checks-v1"))
}

pub fn setup(app: &AppHandle) -> Result<()> {
    #[cfg(target_os = "linux")]
    let image = app.env().appimage.map(PathBuf::from);
    #[cfg(not(target_os = "linux"))]
    let image: Option<PathBuf> = None;
    // Unknown ownership disables updates.
    let channel = env::current_exe()
        .and_then(|exe| {
            let cask = cfg!(target_os = "macos") && {
                let rooms = caskrooms(|key| env::var_os(key), env::home_dir().as_deref());
                cask_owns(&exe, &rooms, &quarantine(&exe)?)?
            };
            Ok(channel(&exe, bundle_type(), image.as_deref(), cask))
        })
        .unwrap_or(Channel::Disabled);
    let air_gapped = env::var_os("SPARKLES_AIR_GAPPED").is_some()
        || env::var_os("SPARKLES_DESKTOP_AIR_GAPPED").is_some();
    app.manage(Updates {
        channel,
        consent: consent_path()?,
        key: allowed(channel, air_gapped, PUBLIC_KEY),
        active: Mutex::default(),
    });
    Ok(())
}

impl Updates {
    fn opted_in(&self) -> bool {
        self.key.is_some()
            && fs::symlink_metadata(&self.consent)
                .is_ok_and(|m| m.is_file() && m.len() == CONSENT.len() as u64)
            && fs::read(&self.consent).is_ok_and(|bytes| bytes == CONSENT)
    }

    fn record(&self, enabled: bool) -> Result<()> {
        if enabled {
            let dir = self.consent.parent().unwrap();
            if !dir.try_exists()? {
                sparkles_client::credentials::private::directory(dir)?;
            }
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(CONSENT)?;
            file.persist_noclobber(&self.consent)?;
        } else {
            if let Some(active) = self.active.lock().unwrap().as_ref() {
                active.cancel();
            }
            fs::remove_file(&self.consent)?;
        }
        Ok(())
    }

    fn begin(&self) -> Option<(&'static str, CancellationToken)> {
        let key = self.key?;
        let mut active = self.active.lock().unwrap();
        if active.is_some() || !self.opted_in() {
            return None;
        }
        let cancel = CancellationToken::new();
        *active = Some(cancel.clone());
        Some((key, cancel))
    }
}

pub enum Menu {
    Notice(&'static str),
    Checks(bool),
    Hidden,
}

pub fn options(app: &AppHandle) -> Menu {
    let state = app.state::<Updates>();
    match state.channel {
        Channel::Homebrew => Menu::Notice("Update with brew upgrade --cask sparkles"),
        Channel::Debian => Menu::Notice("Update with sudo apt install --only-upgrade sparkles"),
        Channel::Standalone if state.key.is_some() => Menu::Checks(state.opted_in()),
        _ => Menu::Hidden,
    }
}

pub fn set_enabled(app: &AppHandle, enabled: bool) -> Result<()> {
    let state = app.state::<Updates>();
    if state.key.is_none() {
        return Ok(());
    }
    state.record(enabled)?;
    menu::refresh(app)?;
    if enabled {
        check(app, true);
    }
    Ok(())
}

pub fn check(app: &AppHandle, manual: bool) {
    let Some((key, cancel)) = app.state::<Updates>().begin() else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<Updates>();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => (),
            result = check_and_offer(&app, key, manual) => {
                if result.is_err() && manual {
                    app.dialog()
                        .message("Could not reach the release service or verify the update. Check your connection and try again later.")
                        .title("Sparkles Updates")
                        .show(|_| {});
                }
            }
        }
        state.active.lock().unwrap().take();
    });
}

// Bound even a chunked response before decoding any untrusted metadata.
async fn fetch(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let mut response = client.get(url).send().await?.error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 64 * 1024,
            "Oversized update metadata"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn verified_manifest(key: &str, signature: &[u8], json: &[u8]) -> Result<serde_json::Value> {
    let key = PublicKey::decode(std::str::from_utf8(&STANDARD.decode(key)?)?)?;
    let signature = std::str::from_utf8(signature)?.trim();
    let signature = Signature::decode(std::str::from_utf8(&STANDARD.decode(signature)?)?)?;
    key.verify(json, &signature, false)?;
    Ok(serde_json::from_slice(json)?)
}

async fn check_and_offer(app: &AppHandle, key: &str, manual: bool) -> Result<()> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(12))
        .build()?;
    let json = fetch(&client, LATEST).await?;
    let signature = fetch(&client, &format!("{LATEST}.sig")).await?;
    let manifest = verified_manifest(key, &signature, &json)?;
    // Use the verified bytes directly. A second fetch here could select a
    // different manifest. Tauri checks the installed version and bundle type.
    let updater = app
        .updater_builder()
        .endpoints(vec![Url::parse(LATEST)?])?
        .pubkey(key)
        .configure_client(|client| client.https_only(true).timeout(Duration::from_secs(300)))
        .build()?;
    let Some(update) = updater.restore_update(manifest)? else {
        if manual {
            app.dialog().message("Sparkles is up to date.").show(|_| {});
        }
        return Ok(());
    };
    ensure!(
        update.download_url.scheme() == "https",
        "Invalid update URL"
    );
    let (send, receive) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(format!(
            "Download Sparkles {}, close all windows, install the update and restart?",
            update.version
        ))
        .title("Sparkles Updates")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Install and Restart".into(),
            "Later".into(),
        ))
        .show(move |accept| {
            let _ = send.send(accept);
        });
    if receive.await.unwrap_or(false) && app.state::<Updates>().opted_in() {
        // Tauri checks the package signature and its signed version before
        // closing any workspace. A failed download leaves every window open.
        let Ok(bytes) = update.download(|_, _| {}, || {}).await else {
            app.dialog()
                .message("Could not download or verify the update. Sparkles will stay open.")
                .title("Sparkles Updates")
                .show(|_| {});
            return Ok(());
        };
        if app.state::<Updates>().opted_in() {
            install_on_quit(app, update, bytes);
        }
    }
    Ok(())
}

fn install_on_quit(app: &AppHandle, update: Update, bytes: Vec<u8>) {
    let handle = app.clone();
    // Windows hands restart to the installer and exits inside install().
    // After a failed drain or install, finish quitting without restarting.
    let consent = app.clone();
    closing::request_with_action(
        app,
        None,
        move || {
            ensure!(
                consent.state::<Updates>().opted_in(),
                "Update checks disabled"
            );
            update.install(bytes)?;
            Ok(())
        },
        move |result| match result {
            None => (),
            Some(Ok(())) => handle.request_restart(),
            Some(Err(_)) => {
                handle.dialog()
                    .message("Could not finish the update. Reopen Sparkles or download the installer manually.")
                    .title("Sparkles Updates")
                    .blocking_show();
                handle.exit(1);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use BundleType::*;
    use Channel::*;

    #[test]
    fn bundle_metadata_and_receipts_identify_the_install_owner() {
        let app = Path::new("/Applications/Sparkles.app/Contents/MacOS/sparkles-desktop");
        assert_eq!(channel(app, Some(App), None, false), Standalone);
        assert_eq!(
            channel(Path::new("/tmp/sparkles-desktop"), Some(App), None, false),
            Disabled
        );
        assert_eq!(channel(app, Some(Dmg), None, true), Homebrew);
        assert_eq!(
            channel(
                Path::new("/opt/homebrew/Caskroom/sparkles/1/Sparkles.app"),
                Some(App),
                None,
                false
            ),
            Homebrew
        );
        for bundle in [Msi, Nsis] {
            assert_eq!(
                channel(Path::new("Sparkles.exe"), Some(bundle), None, false),
                Standalone
            );
        }
        let exe = Path::new("/usr/bin/sparkles-desktop");
        let image_path = std::env::temp_dir().join("Sparkles.AppImage");
        let image = Some(image_path.as_path());
        assert_eq!(channel(exe, Some(AppImage), image, false), Standalone);
        assert_eq!(channel(exe, Some(AppImage), None, false), Disabled);
        assert_eq!(channel(exe, Some(Deb), image, false), Debian);
        assert_eq!(channel(exe, None, None, false), Disabled);
        let nix = Path::new("/nix/store/abc-sparkles/bin/sparkles-desktop");
        assert_eq!(channel(nix, Some(AppImage), image, false), Disabled);
        assert_eq!(channel(exe, Some(AppImage), Some(nix), false), Disabled);
    }

    fn installed(dir: &Path) -> PathBuf {
        let exe = dir.join("Sparkles.app/Contents/MacOS/sparkles-desktop");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, "app").unwrap();
        exe
    }

    // Reproduce the files a finished cask install leaves behind.
    #[cfg(unix)]
    fn cask(prefix: &Path, app: &Path) -> PathBuf {
        let room = prefix.join("Caskroom");
        let stage = room.join("sparkles/1.2.3");
        fs::create_dir_all(&stage).unwrap();
        fs::create_dir_all(room.join("sparkles/.metadata/1.2.3")).unwrap();
        std::os::unix::fs::symlink(app, stage.join("Sparkles.app")).unwrap();
        room
    }

    #[cfg(unix)]
    #[test]
    fn standalone_app_keeps_updates_beside_an_unrelated_caskroom() {
        let root = tempfile::tempdir().unwrap();
        let brewed = installed(&root.path().join("Applications"));
        let standalone = installed(&root.path().join("home/Applications"));
        let room = cask(
            &root.path().join("opt/homebrew"),
            &root.path().join("Applications/Sparkles.app"),
        );
        let browser = vec![br"0083;65a0;Safari;ID".to_vec()];
        let detect = |exe: &Path| {
            let owned = cask_owns(exe, std::slice::from_ref(&room), &browser).unwrap();
            channel(exe, Some(App), None, owned)
        };
        assert_eq!(detect(&standalone), Standalone);
        assert_eq!(detect(&brewed), Homebrew);

        // A dangling link or an empty Caskroom does not claim another copy.
        fs::remove_dir_all(root.path().join("Applications")).unwrap();
        assert_eq!(detect(&standalone), Standalone);
        fs::remove_dir_all(room.join("sparkles/1.2.3")).unwrap();
        assert_eq!(detect(&standalone), Standalone);
    }

    #[cfg(unix)]
    #[test]
    fn custom_prefix_cask_is_found_without_homebrew_variables() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir(&home).unwrap();
        let exe = installed(&root.path().join("Applications"));
        let app = root.path().join("Applications/Sparkles.app");
        let owned = || {
            let rooms = caskrooms(|_| None, Some(&home));
            cask_owns(&exe, &rooms[2..], &[]).unwrap()
        };
        assert!(!owned());
        let custom = root.path().join("tools/brew");
        let room = cask(&custom, &app);
        assert!(!owned());
        fs::write(
            home.join(".zprofile"),
            format!("eval \"$({}/bin/brew shellenv)\"\n", custom.display()),
        )
        .unwrap();
        assert!(owned());
        assert_eq!(channel(&exe, Some(App), None, true), Homebrew);

        // Launching through the staged link identifies the cask by itself.
        let link = room.join("sparkles/1.2.3/Sparkles.app/Contents/MacOS/sparkles-desktop");
        assert!(cask_owns(&link, &[], &[]).unwrap());
    }

    #[test]
    fn homebrew_provenance_identifies_a_cask_with_an_unknown_prefix() {
        let root = tempfile::tempdir().unwrap();
        let exe = installed(root.path());
        for (value, owned) in [
            (&br"0181;65a0;Homebrew\x20Cask;ID"[..], true),
            (b"01c1;65a0;Homebrew Cask;ID", true),
            (b"0083;65a0;Google Chrome;ID", false),
            (b"0083;65a0;Safari;Homebrew Cask", false),
            (b"Homebrew Cask", false),
            (b"\xff", false),
        ] {
            assert_eq!(cask_owns(&exe, &[], &[value.to_vec()]).unwrap(), owned);
        }
    }

    #[test]
    fn caskroom_candidates_cover_overrides_and_shell_startup_files() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join(".config/fish")).unwrap();
        fs::write(
            home.path().join(".zshrc"),
            b"# \xff\nexport PATH=\"$HOME/one/bin:$PATH\"; eval $($HOME/one/bin/brew shellenv)\n",
        )
        .unwrap();
        fs::write(
            home.path().join(".config/fish/config.fish"),
            "~/two/bin/brew shellenv | source\nrelative/bin/brew shellenv\n",
        )
        .unwrap();
        let root = home.path().join("env");
        let dirs = caskrooms(
            |key| match key {
                "HOMEBREW_PREFIX" => Some(root.clone().into()),
                "HOMEBREW_CASKROOM" => Some(root.join("casks").into()),
                _ => None,
            },
            Some(home.path()),
        );
        for expected in [
            root.join("Caskroom"),
            root.join("casks"),
            home.path().join("homebrew/Caskroom"),
            home.path().join("one/Caskroom"),
            home.path().join("two/Caskroom"),
        ] {
            assert!(
                dirs.contains(&expected),
                "{expected:?} missing from {dirs:?}"
            );
        }
        assert!(dirs.iter().all(|dir| dir.is_absolute()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_homebrew_provenance_from_the_bundle() {
        let root = tempfile::tempdir().unwrap();
        let exe = installed(root.path());
        let plist = root.path().join("Sparkles.app/Contents/Info.plist");
        fs::write(&plist, "").unwrap();
        assert!(quarantine(&exe).unwrap().is_empty());
        let value = br"0181;65a0;Homebrew\x20Cask;ID";
        xattr::set(&plist, "com.apple.quarantine", value).unwrap();
        assert!(cask_owns(&exe, &[], &quarantine(&exe).unwrap()).unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mixed_layout_windows_share_one_update_choice() -> Result<()> {
        use crate::workspace::{View, WindowRequest, Workspaces};
        use sparkles_runtime::config::launch::Launch;
        if !crate::reset::tests::in_test_home(
            "updates::tests::mixed_layout_windows_share_one_update_choice",
        )? {
            return Ok(());
        }
        for startup in [Layout::Native, Layout::Xdg] {
            // Each launch resolves the choice again, as setup does.
            let launch = || -> Result<Updates> {
                Ok(Updates {
                    channel: Standalone,
                    consent: consent_path()?,
                    key: Some("key"),
                    active: Mutex::default(),
                })
            };
            let state = launch()?;
            let mut work = Workspaces::new(startup.desktop()?.history)?;
            let windows = [(Layout::Native, "native"), (Layout::Xdg, "xdg")];
            for (layout, label) in windows {
                let mut view = View::new(layout.workspace(label)?);
                let request = Launch::resolve(vec![], None, None, None)?;
                view.request = Some(WindowRequest::Launch(request, Some(layout)));
                work.views.insert(label.into(), view);
                work.remember(label)?;
            }
            for (on, off) in [("native", "xdg"), ("xdg", "native")] {
                work.focus(on.into());
                let recent = work.recent().to_vec();
                state.record(true)?;
                assert!(work.focus(off.into()));
                assert_ne!(work.recent(), recent);
                assert!(state.opted_in() && launch()?.opted_in());
                let files: Vec<_> = windows
                    .iter()
                    .map(|(layout, _)| layout.config().unwrap().join("update-checks-v1"))
                    .filter(|path| path.exists())
                    .collect();
                assert_eq!(files, std::slice::from_ref(&state.consent));
                state.record(false)?;
                work.focus(on.into());
                assert!(!state.opted_in() && !launch()?.opted_in());
            }
        }
        Ok(())
    }

    #[test]
    fn checks_require_standalone_consent_key_and_connectivity_policy() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = Updates {
            channel: Standalone,
            consent: dir.path().join("update-checks-v1"),
            key: Some("key"),
            active: Mutex::default(),
        };
        assert!(state.begin().is_none());
        fs::write(&state.consent, b"unknown").unwrap();
        assert!(state.begin().is_none());
        fs::write(&state.consent, b"enabled\n").unwrap();
        for channel in [Standalone, Homebrew, Debian, Disabled] {
            for offline in [true, false] {
                for key in [None, Some(" "), Some("key")] {
                    state.channel = channel;
                    state.key = allowed(channel, offline, key);
                    assert_eq!(
                        state.begin().is_some(),
                        channel == Standalone && !offline && key == Some("key")
                    );
                    assert!(state.begin().is_none(), "duplicate check");
                    state.active.lock().unwrap().take();
                }
            }
        }
    }

    #[test]
    fn verifies_exact_manifest_before_parsing_it() {
        // Detached signature from a disposable Tauri signer key.
        let key = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDgwMDk5QkFBRDY3MzdBMTAKUldRUWVuUFdxcHNKZ0F5TlRySjg1Z2NmNVRtdkdHYkhYazBFeWlyYzdnVElJMFZPSEZ0U0JaMjAK";
        let sig = b"dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRUWVuUFdxcHNKZ0o3amp6a3ZPYmpGRGltM1dKQ0FSek9BRm53bjhvTSt6d3M4RkwySmRxMWNtT0daaUJhTUFrTDlkVXUrZS8zNUV0eHZLY0M5MlBGN1Z0Rk5lZThhR0FNPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4NzgxMDUyCWZpbGU6bGF0ZXN0Lmpzb24JdmVyc2lvbjoxLjIuMwozdkJJOEtXcnNYcE0vWFZVSXdrS1VlSGxtMFpZUmFBOTZkVDNJcDRUNVVlNzlpVnpzaEg5bXNpbW03Ykl2SzhlM2Y5Y3MvL29MZGRUa2ZUS1ZwNk1BQT09Cg==";
        let json = br#"{"version":"1.2.3","platforms":{}}"#;
        assert_eq!(
            verified_manifest(key, sig, json).unwrap()["version"],
            "1.2.3"
        );
        assert!(verified_manifest(key, sig, br#"{"version":"9.9.9","platforms":{}}"#).is_err());
        assert!(verified_manifest(key, b"", json).is_err());
        assert!(verified_manifest("", sig, json).is_err());
    }
}
