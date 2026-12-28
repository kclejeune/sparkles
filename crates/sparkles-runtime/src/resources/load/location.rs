//! Parse the original spelling before URL normalization can erase traversal.
use super::*;
use crate::resources::{Error, Result, invalid};
use percent_encoding::percent_decode_str;

const STORE_BYTES: u64 = 128 << 30;

#[derive(Clone, Debug, clap::Args)]
#[group(skip)]
pub struct SourceConfig {
    /// Maximum stored catalog source bytes, counting shared chunks once. The unpinned
    /// source installed first is evicted first.
    #[arg(long, default_value_t = STORE_BYTES)]
    pub source_store_bytes: u64,
    /// Maximum raw bytes held for resumable transfers, including the active file.
    #[arg(long, default_value_t = DOWNLOAD_LIMIT)]
    pub source_partial_bytes: u64,
    /// Maximum bytes that upstream checks fetch for one source in a day.
    #[arg(long, default_value_t = DOWNLOAD_LIMIT)]
    pub source_check_bytes: u64,
    /// Let schedules add versions of this resource that were reached over plain HTTP.
    /// Repeat for several resources.
    #[arg(long, value_name = "ID")]
    pub source_insecure_promotion: Vec<String>,
    /// Keep this raw SHA-256 digest in the source store. Repeat for several pins.
    #[arg(long, value_parser = pin)]
    pub source_pin: Vec<String>,
    /// Permit file:/// distributions beneath this canonical absolute directory, which
    /// must not contain the data directory or a dataset, or lie inside one.
    #[arg(long, value_parser = root)]
    pub source_file_root: Vec<PathBuf>,
    /// Permit reads from this S3 bucket using the server's AWS configuration.
    #[cfg(feature = "backup")]
    #[arg(long, value_parser = bucket)]
    pub source_s3_bucket: Vec<String>,
}

impl Default for SourceConfig {
    fn default() -> Self {
        Self {
            source_store_bytes: STORE_BYTES,
            source_partial_bytes: DOWNLOAD_LIMIT,
            source_check_bytes: DOWNLOAD_LIMIT,
            source_insecure_promotion: Vec::new(),
            source_pin: Vec::new(),
            source_file_root: Vec::new(),
            #[cfg(feature = "backup")]
            source_s3_bucket: Vec::new(),
        }
    }
}

impl SourceConfig {
    /// Refuse import roots that would expose the server's own files, such as source
    /// credentials, tokens and other datasets.
    pub fn check_roots<'a>(
        &self,
        locations: impl IntoIterator<Item = &'a Path>,
    ) -> std::result::Result<(), String> {
        if self.source_file_root.is_empty() {
            return Ok(());
        }
        for path in &self.source_file_root {
            if !path.is_dir() || !path.canonicalize().is_ok_and(|p| p == *path) {
                return Err(format!(
                    "--source-file-root {} must be an existing canonical directory",
                    path.display()
                ));
            }
        }
        for location in locations {
            let location = resolve(location);
            if let Some(root) = self
                .source_file_root
                .iter()
                .find(|r| r.starts_with(&location) || location.starts_with(r))
            {
                return Err(format!(
                    "--source-file-root {} overlaps the server's directory {}",
                    root.display(),
                    location.display()
                ));
            }
        }
        Ok(())
    }
}

/// The canonical form of a path whose last components may not exist yet.
fn resolve(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    for base in path.ancestors() {
        if let (Ok(real), Ok(rest)) = (base.canonicalize(), path.strip_prefix(base)) {
            // Joining an empty rest would add a trailing separator.
            return if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            };
        }
    }
    path
}

fn pin(value: &str) -> std::result::Result<String, String> {
    if value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err("expected a hexadecimal SHA-256 digest".into())
    }
}

fn root(value: &str) -> std::result::Result<PathBuf, String> {
    let path = Path::new(value);
    if cfg!(unix)
        && path.is_absolute()
        && path.parent().is_some()
        && !path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        Ok(path.to_owned())
    } else {
        Err("expected a canonical absolute directory other than / on Unix".into())
    }
}

fn bucket(name: &str) -> std::result::Result<String, String> {
    if (3..=63).contains(&name.len())
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && name.parse::<std::net::Ipv4Addr>().is_err()
    {
        Ok(name.to_owned())
    } else {
        Err("invalid S3 bucket name".into())
    }
}

pub(in crate::resources) enum Location {
    Http,
    File(PathBuf),
    #[cfg_attr(not(feature = "backup"), allow(dead_code))]
    S3 {
        bucket: String,
        key: String,
    },
}

impl Location {
    pub(in crate::resources) fn parse(raw: &str) -> Result<Self> {
        let bad = || invalid("invalid source URL, credentials, fragment or unsafe path");
        let url = url::Url::parse(raw).map_err(|_| bad())?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err(bad());
        }
        if matches!(url.scheme(), "http" | "https") && url.host().is_some() {
            return Ok(Self::Http);
        }
        let (authority, path) = raw
            .split_once("://")
            .and_then(|(_, tail)| tail.split_once('/'))
            .ok_or_else(bad)?;
        if url.query().is_some() || raw.contains('\\') {
            return Err(bad());
        }
        let mut decoded = String::new();
        for segment in path.split('/') {
            let part = percent_decode_str(segment)
                .decode_utf8()
                .map_err(|_| bad())?;
            if matches!(part.as_ref(), "" | "." | "..") || part.contains(['/', '\\', '\0']) {
                return Err(bad());
            }
            if !decoded.is_empty() {
                decoded.push('/');
            }
            decoded.push_str(&part);
        }
        match url.scheme() {
            "file" if authority.is_empty() => Ok(Self::File(Path::new("/").join(decoded))),
            "s3" => Ok(Self::S3 {
                bucket: bucket(authority).map_err(Error::Invalid)?,
                key: decoded,
            }),
            _ => Err(bad()),
        }
    }

    /// Whether the source reads with the server's own authority.
    pub(super) fn scoped(&self) -> bool {
        !matches!(self, Self::Http)
    }

    /// A dataset attached after startup can lie beneath an import root.
    pub(super) fn outside<'a>(
        &self,
        locations: impl IntoIterator<Item = &'a Path>,
    ) -> ApiResult<()> {
        match self {
            Self::File(path) if locations.into_iter().any(|l| path.starts_with(resolve(l))) => {
                Err(not_enabled())
            }
            _ => Ok(()),
        }
    }

    pub(super) fn authorize(&self, config: &SourceConfig) -> ApiResult<()> {
        match self {
            Self::Http => Ok(()),
            Self::File(path)
                if cfg!(unix)
                    && config
                        .source_file_root
                        .iter()
                        .any(|r| r.is_absolute() && path != r && path.starts_with(r)) =>
            {
                Ok(())
            }
            #[cfg(feature = "backup")]
            Self::S3 { bucket, .. } if config.source_s3_bucket.contains(bucket) => Ok(()),
            _ => Err(not_enabled()),
        }
    }
}

fn not_enabled() -> crate::http::ApiError {
    forbidden("the source location is not enabled by the operator")
}

/// Open every component, including the configured root, relative to its pinned
/// parent descriptor. Never reopen a checked pathname or block on a FIFO.
#[cfg(unix)]
pub(super) fn open_local(path: &Path) -> ApiResult<File> {
    use rustix::fs::{Mode, OFlags, openat};
    let denied = || forbidden("source must be a regular file without symbolic links");
    let mut parent = File::open("/").map_err(|_| denied())?;
    let mut parts = path
        .strip_prefix("/")
        .map_err(|_| denied())?
        .components()
        .peekable();
    while let Some(component) = parts.next() {
        let std::path::Component::Normal(name) = component else {
            return Err(denied());
        };
        let mut flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        if parts.peek().is_some() {
            flags |= OFlags::DIRECTORY;
        }
        parent = openat(&parent, name, flags, Mode::empty())
            .map_err(|_| denied())?
            .into();
    }
    if !parent.metadata().is_ok_and(|m| m.is_file()) {
        return Err(denied());
    }
    Ok(parent)
}
