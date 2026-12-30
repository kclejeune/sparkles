//! Client paths only. Resolving a path never creates it or moves the config root.
use anyhow::{Context, Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    env,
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

fn xdg(key: &str, fallback: &str) -> Result<PathBuf> {
    if let Some(value) = env::var_os(key).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(value);
        ensure!(path.is_absolute(), "{key} must be absolute");
        Ok(path)
    } else {
        Ok(env::home_dir()
            .context("missing home directory")?
            .join(fallback))
    }
}

impl Layout {
    fn root(self, data: bool) -> Result<PathBuf> {
        #[cfg(any(target_os = "macos", windows))]
        if self == Self::Native {
            #[cfg(target_os = "macos")]
            return Ok(env::home_dir()
                .context("missing home directory")?
                .join("Library/Application Support")
                .join(APP));
            #[cfg(windows)]
            return Ok(PathBuf::from(env::var_os("APPDATA").context("missing APPDATA")?).join(APP));
        }
        let base = if data {
            xdg("XDG_DATA_HOME", ".local/share")?
        } else {
            xdg("XDG_CONFIG_HOME", ".config")?
        };
        Ok(base.join(if self == Self::Native {
            APP
        } else {
            "sparkles"
        }))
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

#[derive(Default)]
pub struct Roots {
    pub paths: Vec<PathBuf>,
    pub layout: Layout,
}

impl Roots {
    pub fn discover(mut paths: Vec<PathBuf>) -> Result<Self> {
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
        let mut result = Self::default();
        for layout in [Layout::Native, Layout::Xdg] {
            let dir = layout.config()?;
            for ext in ["json", "jsonc", "yaml", "yml"] {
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
                if result.paths.iter().any(|p| same_file(p, &path)) {
                    continue;
                }
                result.paths.push(path);
                result.layout = layout;
            }
        }
        ensure!(
            result.paths.len() <= 1,
            "multiple configurations found, choose --config PATH from {:?}",
            result.paths
        );
        Ok(result)
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if (a.dev(),a.ino()) == (b.dev(),b.ino()))
    }
    #[cfg(not(unix))]
    {
        matches!((a.canonicalize(),b.canonicalize()),(Ok(a),Ok(b)) if a == b)
    }
}
