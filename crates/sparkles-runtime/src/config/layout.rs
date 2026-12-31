//! Client paths only. Resolving a path never creates it or moves the config root.
use super::{Documents, deployment};
use anyhow::{Context, Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

const APP: &str = "io.github.kclejeune.sparkles";

#[derive(
    Debug, Default, Copy, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Native,
    Xdg,
}

#[derive(Debug, Copy, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageLayout {
    pub layout: Layout,
}

fn xdg_override(key: &str) -> Result<Option<PathBuf>> {
    let path = env::var_os(key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    ensure!(
        path.as_ref().is_none_or(|p| p.is_absolute()),
        "{key} must be absolute"
    );
    Ok(path)
}

fn xdg(key: &str, fallback: &str) -> Result<PathBuf> {
    if let Some(path) = xdg_override(key)? {
        return Ok(path);
    }
    Ok(dirs::home_dir()
        .context("missing home directory")?
        .join(fallback))
}

impl Layout {
    fn root(self, data: bool) -> Result<PathBuf> {
        let (key, fallback) = if data {
            ("XDG_DATA_HOME", ".local/share")
        } else {
            ("XDG_CONFIG_HOME", ".config")
        };
        if self == Self::Xdg {
            return Ok(xdg(key, fallback)?.join("sparkles"));
        }
        // Match Tauri's platform directories, including redirected Windows
        // known folders. On Unix dirs silently ignores relative overrides.
        if cfg!(not(any(target_os = "macos", windows))) {
            return Ok(xdg(key, fallback)?.join(APP));
        }
        let base = if data {
            dirs::data_dir()
        } else {
            dirs::config_dir()
        };
        Ok(base
            .context("missing native application directory")?
            .join(APP))
    }

    pub fn other(self) -> Self {
        match self {
            Self::Native => Self::Xdg,
            Self::Xdg => Self::Native,
        }
    }

    pub fn desktop(self) -> Result<DesktopPaths> {
        Ok(DesktopPaths {
            history: self.config()?.join("recent.json"),
            workspace: self.data()?.join("workspace"),
        })
    }

    pub fn config(self) -> Result<PathBuf> {
        self.root(false)
    }
    pub fn data(self) -> Result<PathBuf> {
        self.root(true)
    }
    pub fn workspace(self, name: &str) -> Result<PathBuf> {
        Ok(self.data()?.join("workspaces").join(name))
    }
    pub fn preferences(self, name: &str) -> Result<PathBuf> {
        Ok(self.config()?.join("instances").join(name))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopPaths {
    pub history: PathBuf,
    pub workspace: PathBuf,
}

/// Before opening a managed workspace, check the other layout. Treat an
/// unreadable directory or a dangling link as an error, never as empty.
pub fn populated_alternative(selected: &Path, other: &Path) -> Result<bool> {
    let mut entries = match fs::read_dir(other) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !other.is_symlink() => {
            return Ok(false);
        }
        Err(e) => return Err(e).with_context(|| format!("checking {}", other.display())),
    };
    if entries.next().transpose()?.is_none() {
        return Ok(false);
    }
    Ok(!selected.try_exists()? || !same_file::is_same_file(selected, other)?)
}

#[derive(Default, Debug)]
pub struct Roots {
    pub paths: Vec<PathBuf>,
    pub layout: Layout,
}

impl Roots {
    pub fn discover(mut paths: Vec<PathBuf>) -> Result<Self> {
        // Even an explicit root or a remote-only list can skip path resolution.
        xdg_override("XDG_CONFIG_HOME")?;
        xdg_override("XDG_DATA_HOME")?;
        if paths.is_empty()
            && let Some(path) = env::var_os("SPARKLES_CONFIG")
        {
            paths.push(path.into());
        }
        if !paths.is_empty() {
            return Ok(Self {
                paths,
                layout: Layout::Native,
            });
        }
        Self::search(Layout::Native.config()?, Layout::Xdg.config()?)
    }

    /// Read the selected document once. Its declaration changes local state
    /// paths without changing which document owns them.
    pub fn desktop_layout(&self) -> Result<Layout> {
        let instances = deployment::client(&mut Documents::read(&self.paths)?, false)?;
        Ok(instances.storage.map_or(self.layout, |s| s.layout))
    }

    fn search(native: PathBuf, xdg: PathBuf) -> Result<Self> {
        let mut result = Self::default();
        for (layout, dir) in [(Layout::Native, native), (Layout::Xdg, xdg)] {
            'candidate: for ext in ["json", "jsonc", "yaml", "yml"] {
                let path = dir.join(format!("sparkles.{ext}"));
                let metadata = match path.metadata() {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
                        continue;
                    }
                    Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
                };
                ensure!(
                    metadata.is_file(),
                    "expected config file {}",
                    path.display()
                );
                for existing in &result.paths {
                    if same_file::is_same_file(existing, &path)? {
                        continue 'candidate;
                    }
                }
                result.paths.push(path);
                result.layout = layout;
            }
        }
        ensure!(
            result.paths.len() <= 1,
            "multiple configurations found, choose --config PATH or set SPARKLES_CONFIG from {:?}",
            result.paths
        );
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_desktop_preserves_the_original_tauri_locations() -> Result<()> {
        let native = Layout::Native.desktop()?;
        assert_eq!(
            native.history,
            dirs::config_dir().unwrap().join(APP).join("recent.json")
        );
        assert_eq!(
            native.workspace,
            dirs::data_dir().unwrap().join(APP).join("workspace")
        );
        assert_eq!(
            Layout::Xdg.preferences("desk")?,
            Layout::Xdg.config()?.join("instances/desk")
        );
        Ok(())
    }

    #[test]
    fn macos_bootstrap_is_read_only_and_never_restarts_discovery() -> Result<()> {
        let home = tempfile::tempdir()?;
        let native = home.path().join("Library/Application Support").join(APP);
        let xdg = home.path().join(".config/sparkles");
        let discover = || Roots::search(native.clone(), xdg.clone());
        assert_eq!(discover()?.desktop_layout()?, Layout::Native);
        assert_eq!(fs::read_dir(home.path())?.count(), 0);
        fs::create_dir_all(&xdg)?;
        let root = xdg.join("sparkles.jsonc");
        fs::write(&root, r#"{"version":1}"#)?;
        assert_eq!(discover()?.desktop_layout()?, Layout::Xdg);
        fs::write(&root, r#"{"version":1,"storage":{"layout":"native"}}"#)?;
        let chosen = discover()?;
        assert_eq!(chosen.desktop_layout()?, Layout::Native);
        assert_eq!(chosen.paths, std::slice::from_ref(&root));
        assert!(!native.exists());
        fs::create_dir_all(&native)?;
        let alias = native.join("sparkles.json");
        fs::hard_link(&root, &alias)?;
        assert_eq!(discover()?.paths, [alias]);
        let second = xdg.join("sparkles.yml");
        fs::write(&second, "version: 1")?;
        let message = discover().unwrap_err().to_string();
        assert!(message.contains("sparkles.json") && message.contains("sparkles.yml"));
        assert_eq!(
            Roots::discover(vec![second])?.desktop_layout()?,
            Layout::Native
        );
        Ok(())
    }

    #[test]
    fn desktop_requires_a_closed_deployment_before_selecting_a_layout() -> Result<()> {
        let home = tempfile::tempdir()?;
        let root = home.path().join("sparkles.json");
        let roots = Roots::discover(vec![root.clone()])?;
        for (document, field) in [
            (r#"{"version":1,"storag":{"layout":"xdg"}}"#, "storag"),
            (r#"{"version":1,"server":{"prot":3030}}"#, "prot"),
        ] {
            fs::write(&root, document)?;
            let error = roots.desktop_layout().unwrap_err();
            assert!(format!("{error:#}").contains(field), "{error:#}");
        }
        // Checking the shape must not follow references or create state.
        fs::write(
            &root,
            r#"{"version":1,"auth":"missing","storage":{"layout":"xdg"}}"#,
        )?;
        assert_eq!(roots.desktop_layout()?, Layout::Xdg);
        assert_eq!(fs::read_dir(home.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn a_populated_workspace_requires_a_choice_without_creating_its_replacement() -> Result<()> {
        let root = tempfile::tempdir()?;
        let selected = root.path().join("new");
        let other = root.path().join("old");
        assert!(!populated_alternative(&selected, &other)?);
        fs::create_dir(&other)?;
        assert!(!populated_alternative(&selected, &other)?);
        fs::write(other.join("sentinel"), "preserve")?;
        assert!(populated_alternative(&selected, &other)?);
        assert!(!populated_alternative(&other.join("."), &other)?);
        assert!(!selected.exists());
        assert_eq!(fs::read_to_string(other.join("sentinel"))?, "preserve");
        Ok(())
    }
}
