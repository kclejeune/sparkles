//! The CLI and the GUI resolve the same typed choices. Only the CLI supplies an
//! ambient server. Keep the selected deployment fixed until a new window opens.
use super::{
    Documents, deployment,
    instances::{Environment, Instance, base_url},
    layout::{Layout, Roots, populated_alternative},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
#[doc(hidden)]
pub use sparkles::catalog::recovery;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub enum Target {
    Catalog(PathBuf),
    Store(PathBuf),
    Remote(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub target: Target,
    pub name: String,
    /// `None` when the user gave a path or URL instead of an instance. `name`
    /// is then a placeholder that a configured instance can also use.
    pub environment: Option<Environment>,
    pub dataset: Option<String>,
    pub alternative: Option<PathBuf>,
}

impl Choice {
    pub fn validate(&self) -> Result<()> {
        if let Some(other) = &self.alternative
            && let Target::Catalog(dir) = &self.target
        {
            ensure!(
                !populated_alternative(dir, other)?,
                "Workspace {} contains data. Choose {} or {} explicitly with --data-dir",
                other.display(),
                dir.display(),
                other.display()
            );
        }
        match &self.target {
            Target::Remote(s) => ensure!(base_url(s, false)? == *s, "invalid remote selection"),
            Target::Catalog(p) => ensure!(p.is_absolute(), "expected absolute workspace path"),
            Target::Store(p) => ensure!(
                p.is_absolute() && p.join("CURRENT").is_file(),
                "expected an existing Sparkles store"
            ),
        }
        Ok(())
    }

    pub fn display(&self) -> String {
        match &self.target {
            Target::Remote(s) => s.clone(),
            Target::Store(p) | Target::Catalog(p) => p.display().to_string(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    #[serde(default)]
    pub config: Vec<PathBuf>,
    pub selected: Choice,
    pub choices: BTreeMap<String, Choice>,
    pub layout: Layout,
}

impl Launch {
    pub fn resolve(
        config: Vec<PathBuf>,
        profile: Option<String>,
        server: Option<String>,
        local: Option<Target>,
    ) -> Result<Self> {
        let roots = Roots::discover(config)?;
        let entries = deployment::client(&mut Documents::read(&roots.paths)?, false)?;
        let layout = entries.storage.map_or(roots.layout, |s| s.layout);
        let mut choices = BTreeMap::new();
        for (name, entry) in &entries.entries {
            let (target, environment, alternative) = match entry {
                Instance::Remote {
                    url, environment, ..
                } => (Target::Remote(url.clone()), *environment, None),
                Instance::Embedded { data_dir, .. } => (
                    Target::Catalog(std::path::absolute(entry.catalog(name, layout)?)?),
                    Environment::Local,
                    if data_dir.is_none() {
                        Some(entry.layout(layout).other().workspace(name)?)
                    } else {
                        None
                    },
                ),
            };
            choices.insert(
                name.clone(),
                Choice {
                    target,
                    name: name.clone(),
                    environment: Some(environment),
                    dataset: entry.dataset().map(str::to_owned),
                    alternative,
                },
            );
        }
        let name = profile
            .as_deref()
            .or_else(|| server.as_deref().and_then(|s| s.strip_prefix('@')));
        let selected = if let Some(target) = local {
            Choice {
                target,
                name: "local".into(),
                environment: None,
                dataset: None,
                alternative: None,
            }
        } else if let Some(s) = server.as_deref().filter(|_| name.is_none()) {
            let base = if s.contains("://") {
                s.to_owned()
            } else {
                format!("https://{s}")
            };
            Choice {
                target: Target::Remote(base_url(&base, false)?),
                name: "remote".into(),
                environment: None,
                dataset: None,
                alternative: None,
            }
        } else if let Some(name) = name
            .or(entries.startup.as_deref())
            .or(entries.default.as_deref())
        {
            let choice = choices
                .get(name)
                .context("unknown instance, see sparkles instance list")?;
            ensure!(
                server.is_none() || matches!(choice.target, Target::Remote(_)),
                "--server requires a remote instance"
            );
            choice.clone()
        } else {
            Choice {
                target: Target::Catalog(layout.desktop()?.workspace),
                name: "desktop".into(),
                environment: Some(Environment::Local),
                dataset: None,
                alternative: Some(layout.other().desktop()?.workspace),
            }
        };
        Ok(Self {
            config: roots
                .paths
                .iter()
                .map(std::path::absolute)
                .collect::<std::io::Result<_>>()?,
            selected,
            choices,
            layout,
        })
    }
}

#[cfg(feature = "auth")]
pub mod ipc {
    use super::*;
    use sparkles_client::credentials::private;
    use std::{
        fs,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    use uuid::Uuid;

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Message {
        version: u32,
        id: Uuid,
        expires: u64,
        request: Launch,
    }

    fn directory() -> Result<PathBuf> {
        let root = Layout::Native.config()?;
        // A first launch may also be the first creator of the session root.
        if !root.try_exists()? {
            private::directory(&root)?;
        }
        let dir = root.join("launch");
        private::directory(&dir)?;
        Ok(dir)
    }
    fn now() -> Result<u64> {
        Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
    }

    /// Serialize invocations through acknowledgement. The single-instance
    /// callback is only a wakeup, never a source of targets or credentials.
    pub fn send(request: Launch, start: impl FnOnce() -> Result<()>) -> Result<()> {
        exchange(directory()?, request, start)
    }

    fn exchange(dir: PathBuf, request: Launch, start: impl FnOnce() -> Result<()>) -> Result<()> {
        let _lock = private::lock(&dir.join("sender.lock"))?;
        let id = Uuid::new_v4();
        let path = dir.join("request.json");
        let ack = dir.join(id.to_string());
        let msg = Message {
            version: 1,
            id,
            expires: now()? + 30,
            request,
        };
        private::replace(&path, &serde_json::to_vec(&msg)?)?;
        let result = (|| {
            start()?;
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                if ack.try_exists()?
                    && let Some(bytes) = private::read(&ack)?
                {
                    ensure!(
                        bytes == b"ok",
                        "Desktop refused the target. Check its workspace lock and login."
                    );
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            anyhow::bail!(
                "Desktop did not acknowledge the launch. Check its installation or connection."
            )
        })();
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(ack);
        result
    }

    pub struct Pending {
        pub request: Launch,
        ack: PathBuf,
    }
    impl Pending {
        pub fn finish(self, success: bool) -> Result<()> {
            private::replace(&self.ack, if success { b"ok" } else { b"failed" })?;
            Ok(())
        }
    }
    pub fn receive() -> Result<Option<Pending>> {
        let dir = Layout::Native.config()?.join("launch");
        if !dir.join("request.json").try_exists()? {
            return Ok(None);
        }
        private::directory(&dir)?;
        take(dir)
    }
    fn take(dir: PathBuf) -> Result<Option<Pending>> {
        let _lock = private::lock(&dir.join("receiver.lock"))?;
        let path = dir.join("request.json");
        let Some(bytes) = private::read(&path)? else {
            return Ok(None);
        };
        fs::remove_file(path)?;
        let msg: Message = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid launch request"))?;
        ensure!(msg.version == 1, "unsupported launch version");
        if msg.expires < now()? {
            return Ok(None);
        }
        // A crashed sender must not leave a request for a later GUI startup.
        if !private::is_locked(&dir.join("sender.lock"))? {
            return Ok(None);
        }
        Ok(Some(Pending {
            request: msg.request,
            ack: dir.join(msg.id.to_string()),
        }))
    }

    #[test]
    fn existing_process_consumes_once_and_acknowledges() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("ipc");
        private::directory(&dir)?;
        let request = Launch {
            config: vec![],
            layout: Layout::Native,
            choices: BTreeMap::new(),
            selected: Choice {
                target: Target::Remote("https://example.org/path".into()),
                name: "qa".into(),
                environment: None,
                dataset: None,
                alternative: None,
            },
        };
        for accept in [true, false] {
            let result = exchange(dir.clone(), request.clone(), || {
                let pending = take(dir.clone())?.unwrap();
                assert_eq!(pending.request.selected.target, request.selected.target);
                assert!(take(dir.clone())?.is_none());
                pending.finish(accept)
            });
            assert_eq!(result.is_ok(), accept);
        }
        Ok(())
    }
}

/// `$BROWSER`, else the platform opener.
pub fn open_browser(url: &str) -> Result<()> {
    let mut cmd = match std::env::var("BROWSER").ok().filter(|b| !b.is_empty()) {
        Some(b) => std::process::Command::new(b),
        None if cfg!(target_os = "macos") => std::process::Command::new("open"),
        None if cfg!(target_os = "windows") => {
            let mut c = std::process::Command::new("rundll32");
            c.arg("url.dll,FileProtocolHandler");
            c
        }
        None => std::process::Command::new("xdg-open"),
    };
    use std::{io::Read, process::Stdio, sync::mpsc, thread, time::Duration};

    let mut child = cmd
        .arg(url)
        .env_remove("SPARKLES_TOKEN")
        .env_remove("SPARKLES_TLS_IDENTITY")
        .env_remove("SPARKLES_TLS_PKCS11_PIN")
        .env_remove("SPARKLES_TLS_PKCS11_URI")
        .env_remove("SPARKLES_TLS_PKCS11_MODULE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("launching a browser")?;
    // Drain in parallel so a verbose opener cannot fill its pipe. A browser
    // or descendant may keep stderr open long after the opener has exited.
    let mut stderr = child.stderr.take().unwrap();
    let (output, diagnostic) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.by_ref().take(4096).read_to_end(&mut bytes);
        let _ = output.send(bytes);
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
    });
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(child.wait());
    });
    match result.recv_timeout(Duration::from_millis(250)) {
        Ok(status) => {
            let status = status.context("waiting for browser opener")?;
            if !status.success() {
                let bytes = diagnostic
                    .recv_timeout(Duration::from_millis(30))
                    .unwrap_or_default();
                let text = String::from_utf8_lossy(&bytes).replace(url, "[URL]");
                anyhow::bail!("browser opener failed ({status}): {}", text.trim());
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) => (), // foreground browser
        Err(mpsc::RecvTimeoutError::Disconnected) => anyhow::bail!("lost browser opener"),
    }
    Ok(())
}
