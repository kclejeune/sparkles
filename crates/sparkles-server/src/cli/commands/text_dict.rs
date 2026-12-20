//! `sparkles text-dict`: the dictionaries of the `ja-dict`, `zh-dict` and `ko-dict`
//! full-text analyzers (spec F03, CJK dictionary segmentation). `fetch` downloads a
//! pinned source with a verified SHA-256 and compiles it, `install` compiles a local
//! source, and `list` reads the installed dictionaries. Each dictionary is
//! `DIR/<name>.sdict`, with its source's license beside it as `DIR/<name>.license.txt`
//! and a description of where it came from as `DIR/<name>.json`.

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::json;
use sha2::Digest;
use sparkles::text::dict;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::outbound::OutboundArgs;

#[derive(Args, Debug)]
pub struct TextDictArgs {
    #[command(subcommand)]
    cmd: TextDictCmd,
}

/// Where the dictionaries are: `--dir`, or `<--data>/text-dicts`, or
/// `$SPARKLES_TEXT_DICTS`, or `./data/text-dicts` (the default of `serve --data`).
#[derive(Args, Debug, Clone)]
pub struct DictDirArgs {
    /// The directory of installed dictionaries
    #[arg(long, value_name = "DIR", conflicts_with = "data")]
    dir: Option<PathBuf>,
    /// A server's data directory; the dictionaries are DIR/text-dicts
    #[arg(long, value_name = "DIR")]
    data: Option<PathBuf>,
}

impl DictDirArgs {
    pub fn apply(&self) {
        match (&self.dir, &self.data) {
            (Some(d), _) => dict::set_dir(d),
            (None, Some(d)) => dict::set_dir(d.join("text-dicts")),
            (None, None) => {}
        }
    }
}

#[derive(Subcommand, Debug)]
enum TextDictCmd {
    /// Download a dictionary's pinned source, check its SHA-256, compile and install it
    Fetch {
        /// ja-dict (IPADIC), zh-dict (SmartChinese) or ko-dict (mecab-ko-dic)
        name: String,
        #[command(flatten)]
        dir: DictDirArgs,
        #[command(flatten)]
        outbound: OutboundArgs,
    },
    /// Compile and install a dictionary from a local source: a MeCab dictionary
    /// directory for ja-dict and ko-dict, or a SmartCN directory with coredict
    /// and bigramdict (.mem or .txt), Lucene jar or legacy word list for zh-dict
    Install {
        name: String,
        /// The source directory or file
        #[arg(long, value_name = "PATH")]
        from: PathBuf,
        /// The source's license, copied beside the dictionary
        #[arg(long, value_name = "FILE")]
        license: Option<PathBuf>,
        #[command(flatten)]
        dir: DictDirArgs,
    },
    /// Install a UTF-8 Kuromoji or Nori user dictionary beside the base dictionary
    InstallUser {
        #[arg(value_parser = ["ja-dict", "ko-dict"])]
        name: String,
        #[arg(long, value_name = "FILE")]
        from: PathBuf,
        #[command(flatten)]
        dir: DictDirArgs,
    },
    /// List the installed dictionaries, reading and checking each
    List {
        #[command(flatten)]
        dir: DictDirArgs,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
}

/// A pinned dictionary source.
struct Pinned {
    name: &'static str,
    url: &'static str,
    sha256: &'static str,
    license: &'static str,
    /// lexicon lines added to the source, as Lucene adds them to the dictionary it
    /// bundles
    extra: &'static [&'static str],
}

const PINNED: [Pinned; 3] = [
    Pinned {
        name: "ja-dict",
        url: "https://deb.debian.org/debian/pool/main/m/mecab-ipadic/mecab-ipadic_2.7.0-20070801+main.orig.tar.gz",
        sha256: "b62f527d881c504576baed9c6ef6561554658b175ce6ae0096a60307e49e3523",
        license: "IPADIC 2.7.0 (NAIST and ICOT terms, permissive with notice)",
        // Lucene's Kuromoji adds the era name of 2019
        extra: &["令和,1288,1288,5904,名詞,固有名詞,一般,*,*,*,令和,レイワ,レイワ"],
    },
    Pinned {
        name: "ko-dict",
        // the version Lucene's Nori bundles
        url: "https://bitbucket.org/eunjeon/mecab-ko-dic/downloads/mecab-ko-dic-2.0.3-20170922.tar.gz",
        sha256: "c929f0f457ea58b97d0dc79f6504b1cd9e5c011817b17b3fc2031cc7ea2bcbb5",
        license: "mecab-ko-dic 2.0.3 (Apache-2.0)",
        extra: &[],
    },
    Pinned {
        name: "zh-dict",
        url: "https://repo.maven.apache.org/maven2/org/apache/lucene/lucene-analysis-smartcn/9.11.1/lucene-analysis-smartcn-9.11.1.jar",
        sha256: "d574ad04cf5c0154a3f6d59b5ffcd1428304da5bf16f6f94dd48ebd1c6934f51",
        license: "Apache Lucene SmartCN 9.11.1 (Apache-2.0)",
        extra: &[],
    },
];

fn layout_of(name: &str) -> Result<dict::Layout> {
    dict::Layout::of(name).with_context(|| {
        format!("{name:?} is not a dictionary analyzer (ja-dict, zh-dict or ko-dict)")
    })
}

pub fn run(args: TextDictArgs) -> Result<()> {
    match args.cmd {
        TextDictCmd::Fetch {
            name,
            dir,
            outbound,
        } => {
            dir.apply();
            layout_of(&name)?;
            let p = PINNED
                .iter()
                .find(|p| p.name == name)
                .expect("every analyzer is pinned");
            let policy = crate::model_store::download_policy(&outbound.local_policy()?);
            eprintln!("downloading {}", p.url);
            let source = download(&policy, p.url, p.sha256)?;
            let work = tempfile::tempdir()?;
            let license = if name == "zh-dict" {
                Some(extract_smartcn(std::io::Cursor::new(source), work.path())?)
            } else {
                let license = extract(&source, work.path(), Some("COPYING"))?;
                if !p.extra.is_empty() {
                    std::fs::write(
                        work.path().join("sparkles-extra.csv"),
                        p.extra.join("\n") + "\n",
                    )?;
                }
                license
            };
            let meta = json!({
                "source": p.url,
                "sourceSha256": p.sha256,
                "license": p.license,
            });
            install(&name, work.path(), license.as_deref(), meta)
        }
        TextDictCmd::InstallUser { name, from, dir } => {
            dir.apply();
            let text = std::fs::read_to_string(&from)
                .with_context(|| format!("cannot read {}", from.display()))?;
            dict::install_user(&name, &text)?;
            println!("installed {}", dict::user_dict_path_of(&name).display());
            Ok(())
        }
        TextDictCmd::Install {
            name,
            from,
            license,
            dir,
        } => {
            dir.apply();
            layout_of(&name)?;
            let license = match &license {
                Some(f) => {
                    Some(std::fs::read(f).with_context(|| format!("cannot read {}", f.display()))?)
                }
                None => None,
            };
            let meta = json!({ "source": from.display().to_string() });
            if name == "zh-dict" && from.extension().is_some_and(|ext| ext == "jar") {
                let work = tempfile::tempdir()?;
                let notices = extract_smartcn(std::fs::File::open(&from)?, work.path())?;
                return install(&name, work.path(), Some(&notices), meta);
            }
            install(&name, &from, license.as_deref(), meta)
        }
        TextDictCmd::List { dir, json } => {
            dir.apply();
            let mut rows = Vec::new();
            for name in ["ja-dict", "zh-dict", "ko-dict"] {
                let path = dict::path_of(name);
                if !path.exists() {
                    continue;
                }
                let meta: serde_json::Value =
                    std::fs::read(dict::dir().join(format!("{name}.json")))
                        .ok()
                        .and_then(|b| serde_json::from_slice(&b).ok())
                        .unwrap_or(serde_json::Value::Null);
                let row = match dict::load(name) {
                    Ok(d) => json!({
                        "name": name,
                        "path": path.display().to_string(),
                        "words": d.words(),
                        "fingerprint": d.fingerprint(),
                        "sha256": d.sha256,
                        "source": meta.get("source"),
                        "license": meta.get("license"),
                    }),
                    Err(e) => json!({
                        "name": name,
                        "path": path.display().to_string(),
                        "error": e.to_string(),
                    }),
                };
                rows.push(row);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if rows.is_empty() {
                println!("no dictionaries in {}", dict::dir().display());
            } else {
                for r in &rows {
                    match r.get("error") {
                        Some(e) => println!("{} {} damaged: {}", r["name"], r["path"], e),
                        None => println!(
                            "{} {} words, sha256 {} ({})",
                            r["name"].as_str().unwrap_or(""),
                            r["words"],
                            r["sha256"].as_str().unwrap_or(""),
                            r["source"].as_str().unwrap_or("unknown source")
                        ),
                    }
                }
            }
            if rows.iter().any(|r| r.get("error").is_some()) {
                bail!("a dictionary could not be read");
            }
            Ok(())
        }
    }
}

/// Compiles `from` and installs it as `name`, with its license and description.
fn install(
    name: &str,
    from: &Path,
    license: Option<&[u8]>,
    mut meta: serde_json::Value,
) -> Result<()> {
    let t = std::time::Instant::now();
    let layout = if name == "zh-dict" && from.is_dir() {
        dict::Layout::SmartCn
    } else {
        layout_of(name)?
    };
    let bytes = dict::compile(from, layout)?;
    let d = dict::Dictionary::from_bytes(&bytes)?;
    let words = d.words();
    let sha = d.sha256;
    meta["sha256"] = json!(sha);
    meta["words"] = json!(words);
    meta["formatVersion"] = json!(dict::FORMAT_VERSION);
    publish(name, &bytes, license, &serde_json::to_vec_pretty(&meta)?)?;
    eprintln!(
        "installed {name}: {} words, {:.1} MiB, sha256 {sha}, in {:.1} s ({})",
        words,
        bytes.len() as f64 / (1 << 20) as f64,
        t.elapsed().as_secs_f64(),
        dict::path_of(name).display()
    );
    eprintln!(
        "a full-text index that uses {name} is built again with this dictionary when its store next opens"
    );
    Ok(())
}

/// Serialize installers and stage complete sidecars on the destination
/// filesystem. Publish the dictionary last. Keep the previous files until
/// publication succeeds so a failed install can restore the prior set.
fn publish(name: &str, bytes: &[u8], license: Option<&[u8]>, meta: &[u8]) -> Result<()> {
    use std::fs::{self, File};
    use std::io::Write;
    let dir = dict::dir();
    fs::create_dir_all(&dir)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(format!(".{name}.install.lock")))?;
    lock.lock()?;
    let stage = tempfile::tempdir_in(&dir)?;
    let sides = [
        (format!("{name}.license.txt"), license),
        (format!("{name}.json"), Some(meta)),
    ];
    for (file, contents) in &sides {
        if let Some(data) = contents {
            let mut pending = File::create_new(stage.path().join(file))?;
            pending.write_all(data)?;
            pending.sync_all()?;
        }
    }
    let mut backups = Vec::new();
    for path in sides
        .iter()
        .map(|(file, _)| dir.join(file))
        .chain([dict::path_of(name)])
    {
        let backup = stage.path().join(format!("old-{}", backups.len()));
        let prior = match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => {
                fs::hard_link(&path, &backup)?;
                Some(backup)
            }
            Ok(_) => bail!("{} is not a regular file", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        backups.push((path, prior));
    }
    let result = (|| -> Result<()> {
        for ((file, contents), (path, prior)) in sides.iter().zip(&backups) {
            if contents.is_some() {
                fs::rename(stage.path().join(file), path)?;
            } else if prior.is_some() {
                fs::remove_file(path)?;
            }
        }
        dict::install(name, bytes)?;
        Ok(())
    })();
    if let Err(error) = result {
        for (path, prior) in backups.into_iter().rev() {
            let restore = match prior {
                Some(old) => fs::rename(old, &path),
                None if path.try_exists()? => fs::remove_file(&path),
                None => Ok(()),
            };
            if let Err(e) = restore {
                let saved = stage.keep();
                return Err(error.context(format!(
                    "could not restore {}: {e}. Backups remain in {}",
                    path.display(),
                    saved.display()
                )));
            }
        }
        return Err(error);
    }
    Ok(())
}

/// Downloads `url` within the outbound policy and checks its SHA-256.
fn download(
    policy: &sparkles::outbound::OutboundPolicy,
    url: &str,
    sha256: &str,
) -> Result<Vec<u8>> {
    let (status, mut body) = sparkles::outbound::get_stream(policy, url, &[], policy.timeout)
        .map_err(|f| anyhow::anyhow!("{url}: {f}"))?;
    if status != 200 {
        bail!("{url}: HTTP {status}");
    }
    let mut bytes = Vec::new();
    body.read_to_end(&mut bytes)
        .with_context(|| format!("reading {url}"))?;
    let got: String = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != sha256 {
        bail!("{url}: SHA-256 {got}, expected {sha256}; nothing was installed");
    }
    Ok(bytes)
}

/// Extracts the files a MeCab dictionary needs (`*.csv`, `matrix.def`, `char.def` and
/// `unk.def`) from a gzipped tar archive into `to`, and returns the license member.
fn extract(archive: &[u8], to: &Path, license: Option<&str>) -> Result<Option<Vec<u8>>> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(archive)
        .read_to_end(&mut tar)
        .context("the archive is not gzip")?;
    let mut found_license = None;
    let mut long_name: Option<String> = None;
    let mut at = 0;
    while at + 512 <= tar.len() {
        let h = &tar[at..at + 512];
        if h.iter().all(|&b| b == 0) {
            break;
        }
        let field = |r: std::ops::Range<usize>| {
            let f = &h[r];
            let end = f.iter().position(|&b| b == 0).unwrap_or(f.len());
            String::from_utf8_lossy(&f[..end]).into_owned()
        };
        let size = usize::from_str_radix(field(124..136).trim(), 8)
            .context("a tar header has a bad size")?;
        let kind = h[156];
        let mut name = field(0..100);
        let prefix = field(345..500);
        if !prefix.is_empty() && &h[257..262] == b"ustar" {
            name = format!("{prefix}/{name}");
        }
        if let Some(l) = long_name.take() {
            name = l;
        }
        let data_at = at + 512;
        let end = data_at
            .checked_add(size)
            .filter(|&e| e <= tar.len())
            .context("the archive is truncated")?;
        let data = &tar[data_at..end];
        match kind {
            b'L' => {
                long_name = Some(
                    String::from_utf8_lossy(data)
                        .trim_end_matches('\0')
                        .to_string(),
                )
            }
            b'0' | 0 => {
                // the file name alone: the archive's directories are not kept
                let base = name.rsplit('/').next().unwrap_or("");
                let wanted =
                    base.ends_with(".csv") || matches!(base, "matrix.def" | "char.def" | "unk.def");
                // only the archive's top directory: mecab-ko-dic keeps sample user
                // dictionaries in a subdirectory
                let top = name.trim_start_matches("./").matches('/').count() <= 1;
                if wanted && top && !base.is_empty() {
                    std::fs::write(to.join(base), data)?;
                }
                if license == Some(base) && top {
                    found_license = Some(data.to_vec());
                }
            }
            _ => {}
        }
        at = data_at + size.div_ceil(512) * 512;
    }
    Ok(found_license)
}

/// Read only the two fixed dictionary entries and their notices. Local jars
/// need the same bounds as downloads, including after decompression.
fn extract_smartcn(source: impl Read + std::io::Seek, to: &Path) -> Result<Vec<u8>> {
    let mut jar = zip::ZipArchive::new(source)?;
    let mut member = |name: &str| -> Result<Vec<u8>> {
        const LIMIT: u64 = 64 << 20;
        let mut bytes = Vec::new();
        jar.by_name(name)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            bail!("oversized SmartCN archive member {name}");
        }
        Ok(bytes)
    };
    for name in ["coredict.mem", "bigramdict.mem"] {
        let path = format!("org/apache/lucene/analysis/cn/smart/hhmm/{name}");
        std::fs::write(to.join(name), member(&path)?)?;
    }
    let mut license = member("META-INF/LICENSE.txt")?;
    license.push(b'\n');
    license.extend(member("META-INF/NOTICE.txt")?);
    Ok(license)
}
