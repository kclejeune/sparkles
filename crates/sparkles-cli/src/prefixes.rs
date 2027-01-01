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

/// A client for a prefix registry, which is not a Sparkles server. It never
/// uses [`crate::remote::client`], whose TLS configuration can present the
/// certificate of `--tls-identity` or a PKCS#11 token to a host that asks.
/// `ca` adds a trusted authority.
#[cfg(feature = "auth")]
fn registry_client(ca: Option<PathBuf>) -> Result<reqwest::blocking::Client> {
    let tls = sparkles_tls::ClientOptions {
        profile: sparkles_tls::client::ambient_profile()?,
        ca,
        ..Default::default()
    }
    .load()?;
    ensure!(!tls.has_identity(), "a registry client has no identity");
    let timeout = std::time::Duration::from_secs(30);
    Ok(reqwest::blocking::Client::builder()
        .tls_backend_preconfigured(tls.config())
        .connect_timeout(timeout)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .user_agent(concat!("sparkles/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

/// Read a registry document. `error_for_status` accepts a redirect, which the
/// client does not follow, so only a 2xx answer counts.
#[cfg(feature = "auth")]
fn fetch(client: &reqwest::blocking::Client, url: &str) -> Result<reqwest::blocking::Response> {
    let response = client.get(url).send()?;
    let status = response.status();
    ensure!(
        status.is_success(),
        "the prefix registry answered {status}, and a refresh needs a 2xx answer"
    );
    Ok(response)
}

fn registry(source: &str) -> Result<Bindings> {
    if source.starts_with("https://") {
        #[cfg(feature = "auth")]
        return bindings(fetch(&registry_client(None)?, source)?);
        #[cfg(not(feature = "auth"))]
        anyhow::bail!("HTTPS refresh requires the auth feature")
    }
    bindings(fs::File::open(source)?)
}

fn bindings(input: impl Read) -> Result<Bindings> {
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
            json!({"version":1,"server":{"settings":"other.json"}}),
            json!({"version":1,"server":{"maxPrefixes":5},"settings":{}}),
        ] {
            fs::write(&path, doc.to_string()).unwrap();
            assert!(edit_defaults(&path, &import_pack("obo", None).unwrap()).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), doc.to_string());
        }
    }

    #[test]
    fn import_checks_the_limit_of_the_deployment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deployment.json");
        let entries = import_pack("obo", None).unwrap();
        for (limit, allowed) in [(0, true), (entries.len(), true), (entries.len() - 1, false)] {
            let doc = json!({"version":1,"server":{"maxPrefixes":limit}}).to_string();
            fs::write(&path, &doc).unwrap();
            let result = edit_defaults(&path, &entries);
            assert_eq!(result.is_ok(), allowed, "{limit}: {result:?}");
            let now = sparkles_runtime::config::read_value(&path).unwrap();
            assert_eq!(now["server"]["maxPrefixes"], limit);
            if allowed {
                assert_eq!(now["settings"]["defaults"]["prefixes"], json!(entries));
            } else {
                assert!(result.unwrap_err().to_string().contains("maxPrefixes"));
                assert_eq!(fs::read_to_string(&path).unwrap(), doc);
            }
        }
    }

    #[test]
    fn import_keeps_a_removed_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"defaults":{"prefixes":{"GO":null}}}"#).unwrap();
        edit_defaults(&path, &import_pack("obo", None).unwrap()).unwrap();
        let doc = sparkles_runtime::config::read_value(&path).unwrap();
        let prefixes = doc["defaults"]["prefixes"].as_object().unwrap();
        assert_eq!(prefixes["GO"], Value::Null);
        assert!(prefixes["HP"].is_string());
    }

    #[cfg(feature = "auth")]
    #[test]
    fn a_registry_refresh_needs_a_2xx_answer() {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/prefixes.json", listener.local_addr().unwrap());
        // Every answer has a usable body, so only the status can refuse it.
        let answers = [
            ("200 OK", true),
            ("302 Found", false),
            ("304 Not Modified", false),
            ("404 Not Found", false),
            ("503 Service Unavailable", false),
        ];
        let server = std::thread::spawn(move || {
            for (status, _) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                for line in BufReader::new(&stream).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                let body = r#"{"GO":"urn:go:"}"#;
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nLocation: /other\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let client = registry_client(None).unwrap();
        for (status, allowed) in answers {
            match fetch(&client, &url) {
                Ok(r) => {
                    assert!(allowed, "{status} was accepted");
                    assert_eq!(bindings(r).unwrap()["GO"], "urn:go:");
                }
                Err(e) => {
                    assert!(!allowed, "{status}: {e:#}");
                    assert!(e.to_string().contains(&status[..3]), "{e:#}");
                }
            }
        }
        server.join().unwrap();
    }

    /// The TLS identity is process-wide, so the check runs in a child process
    /// that `SPARKLES_TLS_IDENTITY` gives one.
    #[cfg(all(feature = "auth", feature = "tls"))]
    #[test]
    fn a_registry_never_sees_the_client_certificate() {
        use axum::{extract::ConnectInfo, routing::get};
        use sparkles_runtime::auth::Peer;
        use sparkles_runtime::tls::{Certs, ServerTls, TlsListener};
        use sparkles_runtime::transport::{Admission, Limits, Stats, serve};
        use sparkles_tls::client_auth::{ClientAuth, ClientAuthOptions};
        use std::sync::Arc;

        const CHILD: &str = "SPARKLES_TEST_REGISTRY_CHILD";
        let data = |f: &str| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../sparkles-tls/testdata/{f}"))
        };
        if std::env::var_os(CHILD).is_none() {
            let name = "prefixes::tests::a_registry_never_sees_the_client_certificate";
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, "1")
                .env("SPARKLES_TLS_IDENTITY", data("card.pem"))
                .env_remove("SPARKLES_TLS_PROFILE")
                .env_remove("SPARKLES_TLS_PKCS11_MODULE")
                .env_remove("SPARKLES_TLS_PKCS11_URI")
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && log.contains("1 passed"),
                "{log}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        // The server asks for a certificate and names the one it gets.
        let profile = sparkles_tls::Profile::default();
        let certs = Certs::open(profile, &data("server.pem"), &data("server-key.pem")).unwrap();
        let options = ClientAuthOptions {
            required: false,
            ..ClientAuthOptions::new(data("ca.pem"))
        };
        let auth = ClientAuth::open(options, profile.provider()).unwrap();
        let app = axum::Router::new().route(
            "/",
            get(|ConnectInfo(peer): ConnectInfo<Peer>| async move {
                let subject = peer.client_cert().map(|c| c.cert.subject());
                json!({"subject": subject.unwrap_or_default()}).to_string()
            }),
        );
        let rt = tokio::runtime::Runtime::new().unwrap();
        let tcp = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let url = format!("https://localhost:{}/", tcp.local_addr().unwrap().port());
        rt.spawn(async move {
            let (limits, stats) = (Limits::default(), Arc::new(Stats::default()));
            let admission = Admission::new(&limits, stats.clone(), Box::new(|_| false));
            let tls = ServerTls::new(certs, Some(auth)).unwrap();
            let listener = TlsListener::new(tcp, tls, admission);
            serve(listener, app, limits, stats, std::future::pending())
                .await
                .unwrap();
        });
        let subject = |client: &reqwest::blocking::Client| {
            bindings(fetch(client, &url).unwrap()).unwrap()["subject"].clone()
        };

        // The same identity does reach this server through a client that has it.
        assert!(sparkles_tls::client::ambient().unwrap().has_identity());
        let with_identity = sparkles_tls::ClientOptions {
            ca: Some(data("ca.pem")),
            ..sparkles_tls::ClientOptions::from_env().unwrap()
        };
        let with_identity = reqwest::blocking::Client::builder()
            .tls_backend_preconfigured(with_identity.load().unwrap().config())
            .build()
            .unwrap();
        assert!(subject(&with_identity).contains("DOE.JANE"));
        assert_eq!(subject(&registry_client(Some(data("ca.pem"))).unwrap()), "");
    }
}
