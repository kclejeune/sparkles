//! The prefixes the language server knows for a document (spec C20 §8): the well-known
//! ones, then a server dataset's that the config file's `[lsp]` table names, then the
//! config file's `[prefixes]` table, a later source overriding an earlier one.
//!
//! A server's prefixes are read once per server and dataset, on a thread of their own,
//! the first time a document's config file names them. Until the read finishes, and when
//! it fails, completion goes on without them. A failure is logged to standard error.

use crate::fmt::config::{Editor, ServerSource};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// What became of a server's prefixes.
#[derive(Clone, Debug)]
enum Fetch {
    Pending,
    #[cfg_attr(not(feature = "auth"), allow(dead_code))]
    Done(BTreeMap<String, String>),
    Failed,
}

/// The servers' prefixes, shared with the threads that read them.
#[derive(Clone)]
pub struct Sources {
    well_known: fn() -> BTreeMap<String, String>,
    servers: Arc<Mutex<HashMap<ServerSource, Fetch>>>,
    discover: bool,
}

impl Sources {
    pub fn new(well_known: fn() -> BTreeMap<String, String>) -> Self {
        Self {
            well_known,
            servers: Arc::new(Mutex::new(HashMap::new())),
            discover: false,
        }
    }

    /// The client opts into a visible-data scan through the LSP initialization
    /// option `discoverPrefixes`. It still needs a configured dataset.
    pub fn with_discovery(mut self, discover: bool) -> Self {
        self.discover = discover;
        self
    }

    /// The prefixes known with the config file's tables `editor`. A server named there
    /// for the first time is read in the background.
    pub fn known(&self, editor: &Editor) -> BTreeMap<String, String> {
        let mut out = (self.well_known)();
        if let Some(src) = &editor.server
            && let Fetch::Done(p) = self.fetch(src)
        {
            out.extend(p);
        }
        out.extend(editor.prefixes.clone());
        out
    }

    /// The state of the read of `src`, starting it when it is new.
    fn fetch(&self, src: &ServerSource) -> Fetch {
        let mut m = self.servers.lock();
        if let Some(f) = m.get(src) {
            return f.clone();
        }
        m.insert(src.clone(), Fetch::Pending);
        drop(m);
        self.start(src.clone());
        Fetch::Pending
    }

    #[cfg(feature = "auth")]
    fn start(&self, src: ServerSource) {
        let discover = self.discover;
        let servers = self.servers.clone();
        std::thread::spawn(move || {
            let f = match read(&src, discover) {
                Ok(p) => {
                    eprintln!(
                        "sparkles lsp: {} prefixes from /{} at {}",
                        p.len(),
                        src.dataset,
                        src.server
                    );
                    Fetch::Done(p)
                }
                Err(e) => {
                    eprintln!(
                        "sparkles lsp: cannot read the prefixes of /{} at {}: {e:#}",
                        src.dataset, src.server
                    );
                    Fetch::Failed
                }
            };
            servers.lock().insert(src, f);
        });
    }

    #[cfg(not(feature = "auth"))]
    fn start(&self, src: ServerSource) {
        eprintln!(
            "sparkles lsp: this build has no `auth` feature, so the [lsp] table's server {} is ignored",
            src.server
        );
        self.servers.lock().insert(src, Fetch::Failed);
    }

    /// Wait until no read is pending, for the tests.
    #[cfg(test)]
    pub fn settle(&self) {
        for _ in 0..600 {
            if !self
                .servers
                .lock()
                .values()
                .any(|f| matches!(f, Fetch::Pending))
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// The saved logins, with a warning when others can read the file.
#[cfg(feature = "auth")]
fn load_credentials() -> anyhow::Result<sparkles_client::credentials::Credentials> {
    let p = sparkles_client::credentials::path()?;
    if sparkles_client::credentials::readable_by_others(&p) {
        eprintln!(
            "warning: {} is readable by others; run: chmod 600 {}",
            p.display(),
            p.display()
        );
    }
    Ok(sparkles_client::credentials::Credentials::load_from(&p)?)
}

/// `GET {server}/api/v1/datasets/{dataset}/settings/prefixes` with the token of `SPARKLES_TOKEN` or the saved
/// login. Plain `http` is refused for hosts other than loopback, as in every remote
/// command.
#[cfg(feature = "auth")]
fn read(src: &ServerSource, discover: bool) -> anyhow::Result<BTreeMap<String, String>> {
    use anyhow::Context;
    let base = sparkles_client::credentials::normalize(&src.server, false)?;
    let token = std::env::var("SPARKLES_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .or_else(|| {
            load_credentials()
                .ok()
                .and_then(|c| c.servers.get(&base).map(|c| c.token.clone()))
        });
    let http = reqwest::blocking::Client::builder()
        .tls_backend_preconfigured(sparkles_client::tls::client::ambient_config()?)
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(concat!("sparkles-lsp/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let ds =
        percent_encoding::utf8_percent_encode(&src.dataset, percent_encoding::NON_ALPHANUMERIC);
    let fetch = |suffix: &str| -> anyhow::Result<serde_json::Value> {
        let mut req = http.get(format!("{base}/api/v1/datasets/{ds}/{suffix}"));
        if let Some(t) = &token {
            req = req.bearer_auth(t);
        }
        let r = req.send().with_context(|| format!("cannot reach {base}"))?;
        let status = r.status();
        if !status.is_success() {
            anyhow::bail!("{status}");
        }
        serde_json::from_slice(&r.bytes()?).context("the server did not answer JSON")
    };
    // An older server ignores the selector and returns only stored bindings.
    // Keep C20 completion on such servers and when the scan is refused.
    let body = if discover
        && let Ok(answer) = fetch("prefixes?discover=true")
        && answer["discovered"].is_object()
    {
        answer
    } else {
        fetch("settings/prefixes")?
    };
    let p = body["prefixes"]
        .as_object()
        .context("the answer has no prefixes")?;
    Ok(p.iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_prefixes() -> BTreeMap<String, String> {
        BTreeMap::from([(
            "rdf".to_string(),
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#".to_string(),
        )])
    }

    #[test]
    fn the_config_overrides_the_well_known_prefixes() {
        let s = Sources::new(test_prefixes);
        let mut e = Editor::default();
        e.prefixes
            .insert("kclj".into(), "https://kclj.io/sparkles/".into());
        e.prefixes
            .insert("mem".into(), "https://example.org/mem#".into());
        let k = s.known(&e);
        assert_eq!(k["kclj"], "https://kclj.io/sparkles/");
        assert_eq!(k["mem"], "https://example.org/mem#");
        assert_eq!(k["rdf"], "http://www.w3.org/1999/02/22-rdf-syntax-ns#");
    }

    #[cfg(feature = "auth")]
    #[test]
    fn discovered_bindings_complete_both_languages_in_the_selected_dataset() {
        use sparkles_fmt::Language;
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let src = ServerSource {
            server: format!("http://{}", listener.local_addr().unwrap()),
            dataset: "genes".into(),
        };
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(&stream).lines();
            assert_eq!(
                input.next().unwrap().unwrap(),
                "GET /api/v1/datasets/genes/prefixes?discover=true HTTP/1.1"
            );
            for line in input {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            let body = r#"{"prefixes":{"GO":"http://purl.obolibrary.org/obo/GO_"},"discovered":{"GO":"http://purl.obolibrary.org/obo/GO_"}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let sources = Sources::new(test_prefixes).with_discovery(true);
        let editor = Editor {
            server: Some(src),
            ..Editor::default()
        };
        sources.known(&editor);
        sources.settle();
        server.join().unwrap();
        let known = sources.known(&editor);
        for (lang, text) in [
            (Language::Sparql, "SELECT * { ?s G"),
            (Language::Turtle, "<urn:s> G"),
        ] {
            let items = super::super::complete::complete(text, text.len(), lang, &known);
            let go = items.iter().find(|i| i.label == "GO:").unwrap();
            assert!(
                go.declare
                    .as_ref()
                    .unwrap()
                    .insert
                    .contains("GO: <http://purl.obolibrary.org/obo/GO_>")
            );
        }
        assert!(!sources.known(&Editor::default()).contains_key("GO"));
    }

    #[test]
    fn an_unreachable_server_never_blocks() {
        let s = Sources::new(test_prefixes);
        let e = Editor {
            prefixes: BTreeMap::new(),
            server: Some(ServerSource {
                // nothing listens on port 9 of loopback
                server: "http://127.0.0.1:9".into(),
                dataset: "ds".into(),
            }),
        };
        let start = std::time::Instant::now();
        let k = s.known(&e);
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        assert!(k.contains_key("rdf"));
        s.settle();
        assert!(s.known(&e).contains_key("rdf"));
    }
}
