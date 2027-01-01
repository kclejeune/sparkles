//! `sparkles config prefixes`. Catalog inspection and local defaults edits
//! work offline, including builds without the remote client.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sparkles_http::prefixes::{Bindings, PACKS, import_defaults, import_pack};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// List the bundled prefix packs
    List,
    /// Print the bindings of an offline pack
    Show { pack: String },
    /// Find used namespaces and optionally shorten an IRI
    #[cfg(feature = "auth")]
    Discover {
        #[command(flatten)]
        connection: Connection,
        #[arg(long)]
        dataset: String,
        #[arg(long)]
        iri: Option<String>,
    },
    /// Add missing bindings to a settings file or a server dataset
    Import {
        pack: String,
        /// Edit defaults.prefixes in a standalone JSON settings or deployment file
        #[arg(
            long,
            value_name = "FILE",
            required_unless_present = "dataset",
            conflicts_with = "dataset"
        )]
        defaults: Option<PathBuf>,
        /// Install in the runtime settings of this dataset
        #[arg(long, required_unless_present = "defaults")]
        dataset: Option<String>,
        /// Refresh pack entries from a JSON prefix map at FILE or an HTTPS URL
        #[arg(long, value_name = "SOURCE")]
        refresh: Option<String>,
        #[cfg(feature = "auth")]
        #[command(flatten)]
        connection: Connection,
    },
}

#[cfg(feature = "auth")]
#[derive(clap::Args)]
struct Connection {
    /// Server URL or saved default
    #[arg(long, env = "SPARKLES_SERVER")]
    server: Option<String>,
    /// Allow plain HTTP to a non-loopback server
    #[arg(long)]
    insecure_http: bool,
}

#[cfg(feature = "auth")]
impl Connection {
    fn open(&self) -> Result<crate::remote::Remote> {
        crate::remote::Remote::open(self.server.as_deref(), self.insecure_http)
    }
}

fn registry(source: &str) -> Result<Bindings> {
    let input: Box<dyn Read> = if source.starts_with("https://") {
        #[cfg(feature = "auth")]
        {
            // Never forward saved Sparkles credentials to a registry.
            Box::new(
                crate::remote::client()?
                    .get(source)
                    .timeout(std::time::Duration::from_secs(30))
                    .send()?
                    .error_for_status()?,
            )
        }
        #[cfg(not(feature = "auth"))]
        anyhow::bail!("HTTPS refresh requires the auth feature")
    } else {
        Box::new(fs::File::open(source)?)
    };
    const LIMIT: u64 = 8 << 20;
    let mut bytes = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "registry exceeds 8 MiB");
    Ok(serde_json::from_slice(&bytes)?)
}

fn edit_defaults(path: &Path, entries: &Bindings) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && !meta.permissions().readonly(),
        "expected a writable JSON file"
    );
    let file = fs::File::open(path)?;
    file.try_lock().context("settings file is busy")?;
    let original = fs::read_to_string(path)?;
    let _: Value = serde_json::from_str(&original).context("expected plain JSON")?;
    let document = sparkles_runtime::config::parse(path, &original)?;
    let updated = import_defaults(document, entries).map_err(anyhow::Error::msg)?;
    let mut pending = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    serde_json::to_writer_pretty(&mut pending, &updated)?;
    writeln!(pending)?;
    pending.as_file().set_permissions(meta.permissions())?;
    pending.as_file().sync_all()?;
    ensure!(
        original == fs::read_to_string(path)?,
        "settings changed during import"
    );
    pending.persist(path)?;
    Ok(())
}

pub(crate) fn run(args: Args) -> Result<()> {
    #[cfg(feature = "auth")]
    use crate::commands::settings::enc;
    ensure!(
        crate::commands::branch::branch().is_none(),
        "prefix settings are dataset-wide"
    );
    let result = match args.command {
        Command::List => json!({"packs":PACKS}),
        Command::Show { pack } => {
            json!({"prefixes":import_pack(&pack, None).map_err(anyhow::Error::msg)?})
        }
        #[cfg(feature = "auth")]
        Command::Discover {
            connection,
            dataset,
            iri,
        } => {
            let mut path = format!("/api/v1/datasets/{}/prefixes?discover=true", enc(&dataset));
            if let Some(iri) = iri {
                path.push_str(&format!("&iri={}", enc(&iri)));
            }
            let answer = connection.open()?.get_json(&path)?;
            ensure!(
                answer["discovered"].is_object(),
                "server does not support prefix discovery"
            );
            answer
        }
        Command::Import {
            pack,
            defaults,
            dataset,
            refresh,
            #[cfg(feature = "auth")]
            connection,
        } => {
            let refresh = refresh.as_deref().map(registry).transpose()?;
            #[cfg(feature = "auth")]
            let refreshed = refresh.is_some();
            let entries = import_pack(&pack, refresh).map_err(anyhow::Error::msg)?;
            if let Some(path) = defaults {
                edit_defaults(&path, &entries)?;
                json!({"pack":pack,"defaults":path})
            } else {
                let ds = dataset.context("missing dataset")?;
                #[cfg(feature = "auth")]
                {
                    let remote = connection.open()?;
                    let path =
                        format!("/api/v1/datasets/{}/prefixes?pack={}", enc(&ds), enc(&pack));
                    let req = remote
                        .req(reqwest::Method::POST, &path)
                        .header("content-type", "application/json")
                        .body(json!({"refresh":refreshed.then_some(entries)}).to_string());
                    serde_json::from_reader(remote.check(req.send(), Some(&ds))?)?
                }
                #[cfg(not(feature = "auth"))]
                anyhow::bail!("import into {ds} requires the auth feature")
            }
        }
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::FromArgMatches;

    #[test]
    fn public_command_imports_without_replacing_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"defaults":{"prefixes":{"GO":"urn:existing:"}}}"#).unwrap();
        let (_, mut matches, _) = crate::cli::parse(
            [
                "sparkles",
                "config",
                "prefixes",
                "import",
                "obo",
                "--defaults",
                path.to_str().unwrap(),
            ]
            .map(Into::into)
            .to_vec(),
        )
        .unwrap();
        let cli = crate::Cli::from_arg_matches_mut(&mut matches).unwrap();
        let crate::Cmd::Prefixes(args) = cli.cmd else {
            panic!()
        };
        run(args).unwrap();
        let doc = sparkles_runtime::config::read_value(&path).unwrap();
        assert_eq!(doc["defaults"]["prefixes"]["GO"], "urn:existing:");
        assert_eq!(
            doc["defaults"]["prefixes"]["HP"],
            "http://purl.obolibrary.org/obo/HP_"
        );
    }

    #[test]
    fn locked_files_are_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for doc in [
            json!({"defaults":{"locked":["prefixes.GO"]}}),
            json!({"server":{"locked":["prefixes"]}}),
            json!({"version":1,"pinned":["settings"],"settings":{}}),
            json!({"version":1,"server":{"lockConfig":true},"settings":{}}),
        ] {
            fs::write(&path, doc.to_string()).unwrap();
            assert!(edit_defaults(&path, &import_pack("obo", None).unwrap()).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), doc.to_string());
        }
    }
}
