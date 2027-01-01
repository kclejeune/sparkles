//! Only the native Help menu and the startup hook can request updates.
//! No updater permissions are granted to the workbench or remote instances.
use crate::{closing, menu};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use std::{
    env, fs,
    io::Write,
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
        Some(App | Dmg) if cask || exe.components().any(|part| part.as_os_str() == "Caskroom") => {
            Channel::Homebrew
        }
        Some(Deb) => Channel::Debian,
        // On macOS Tauri also reports App for a loose executable. Only let
        // the installer replace a real application bundle.
        Some(App | Dmg)
            if exe
                .parent()
                .is_some_and(|dir| dir.ends_with("Contents/MacOS"))
                && exe
                    .ancestors()
                    .nth(3)
                    .is_some_and(|p| p.extension().is_some_and(|s| s == "app")) =>
        {
            Channel::Standalone
        }
        Some(Msi | Nsis) => Channel::Standalone,
        Some(AppImage) if image.is_some_and(Path::is_absolute) => Channel::Standalone,
        // Fail closed for unpackaged binaries and other distribution formats.
        _ => Channel::Disabled,
    }
}

// Cask installs normally move the app to /Applications. The executable path
// alone cannot distinguish that app from one dragged out of the DMG.
fn cask_installed() -> bool {
    let custom = env::var_os("HOMEBREW_CASKROOM").map(PathBuf::from);
    let prefix = env::var_os("HOMEBREW_PREFIX").map(|p| PathBuf::from(p).join("Caskroom"));
    custom
        .into_iter()
        .chain(prefix)
        .chain([
            "/opt/homebrew/Caskroom".into(),
            "/usr/local/Caskroom".into(),
        ])
        .any(|dir| dir.join("sparkles").try_exists().unwrap_or(true))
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

pub fn setup(app: &AppHandle, history: &Path) {
    #[cfg(target_os = "linux")]
    let image = app.env().appimage.map(PathBuf::from);
    #[cfg(not(target_os = "linux"))]
    let image: Option<PathBuf> = None;
    let channel = env::current_exe().map_or(Channel::Disabled, |exe| {
        channel(
            &exe,
            bundle_type(),
            image.as_deref(),
            cfg!(target_os = "macos") && cask_installed(),
        )
    });
    let air_gapped = env::var_os("SPARKLES_AIR_GAPPED").is_some()
        || env::var_os("SPARKLES_DESKTOP_AIR_GAPPED").is_some();
    app.manage(Updates {
        channel,
        consent: history.with_file_name("update-checks-v1"),
        key: allowed(channel, air_gapped, PUBLIC_KEY),
        active: Mutex::default(),
    });
}

impl Updates {
    fn opted_in(&self) -> bool {
        self.key.is_some()
            && fs::symlink_metadata(&self.consent)
                .is_ok_and(|m| m.is_file() && m.len() == CONSENT.len() as u64)
            && fs::read(&self.consent).is_ok_and(|bytes| bytes == CONSENT)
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
    if enabled {
        let dir = state.consent.parent().unwrap();
        if !dir.try_exists()? {
            sparkles_client::credentials::private::directory(dir)?;
        }
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(CONSENT)?;
        file.persist_noclobber(&state.consent)?;
    } else {
        if let Some(active) = state.active.lock().unwrap().as_ref() {
            active.cancel();
        }
        fs::remove_file(&state.consent)?;
    }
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
