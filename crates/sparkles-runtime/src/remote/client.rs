//! Remote commands: `auth login|logout|status|token …`, and `query`, `update` and
//! `load` against a server.

use super::credentials::ServerCreds;
use super::{JsonBody, Remote, login, normalize};
use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde_json::{Value as J, json};
use std::io::{Read, Write};
use std::path::PathBuf;

/// `sparkles auth login`
pub fn login(
    server: &str,
    web: bool,
    device: bool,
    name: Option<&str>,
    token: Option<&str>,
    set_default: bool,
    insecure: bool,
) -> Result<()> {
    let base = normalize(server, insecure)?;
    let r = Remote {
        base: base.clone(),
        token: None,
        http: super::client()?,
    };
    let resp = r.check(r.req(Method::GET, "/api/v1/auth/config").send(), None)?;
    let config = resp.json_value()?;
    if config["enabled"] != true {
        println!("{base} does not require authentication");
        return Ok(());
    }
    let label = name.unwrap_or("sparkles CLI");
    let obtained = match token {
        Some(t) => login::Obtained {
            token: t.to_string(),
            principal: None,
        },
        None if device || (!web && !login::can_open_browser()) => login::device(&r, label)?,
        None => match login::web(&r, &config, label) {
            Ok(o) => o,
            Err(Ok(login::WebUnavailable(why))) if !web => {
                eprintln!("Browser login unavailable ({why}); falling back to a device code.\n");
                login::device(&r, label)?
            }
            Err(Ok(login::WebUnavailable(why))) => bail!("browser login unavailable: {why}"),
            Err(Err(e)) => return Err(e),
        },
    };
    let token = obtained.token;
    let r = Remote {
        token: Some(token.clone()),
        ..r
    };
    let who = r
        .check(r.req(Method::GET, "/api/v1/auth/me").send(), None)
        .context("the token does not work")?
        .json_value()?;
    // a token acts for its owner: show who that is
    let principal = obtained
        .principal
        .or_else(|| who["principal"]["owner"].as_str().map(str::to_string))
        .unwrap_or_else(|| {
            format!(
                "{}:{}",
                who["principal"]["kind"].as_str().unwrap_or("?"),
                who["principal"]["name"].as_str().unwrap_or("?")
            )
        });
    let creds = ServerCreds {
        token,
        token_id: who["tokenId"].as_str().map(str::to_string),
        principal: Some(principal.clone()),
        expires: who["expires"].as_str().map(str::to_string),
    };
    let mut all = super::credentials::load()?;
    all.servers.insert(base.clone(), creds.clone());
    if all.default_server.is_none() || set_default {
        all.default_server = Some(base.clone());
    }
    super::credentials::save(&all)?;
    let mut detail = Vec::new();
    if let Some(id) = &creds.token_id {
        detail.push(format!("token {id}"));
    }
    if let Some(e) = &creds.expires {
        detail.push(format!("expires {}", e.get(..10).unwrap_or(e)));
    }
    let detail = if detail.is_empty() {
        String::new()
    } else {
        format!(" ({})", detail.join(", "))
    };
    println!("Logged in to {base} as {principal}{detail}");
    Ok(())
}

/// `sparkles auth logout`: revoke the saved token on the server and forget it. A token in
/// `SPARKLES_TOKEN` is neither used nor revoked.
pub fn logout(server: Option<&str>, insecure: bool) -> Result<()> {
    let r = Remote::open_saved(server, insecure)?;
    let mut all = super::credentials::load()?;
    if r.token.is_none() {
        bail!("not logged in to {}", r.base);
    }
    match r.check(
        r.req(Method::DELETE, "/api/v1/auth/tokens/self").send(),
        None,
    ) {
        Ok(_) => {}
        Err(e) => eprintln!("warning: the token was not revoked on the server: {e:#}"),
    }
    all.servers.remove(&r.base);
    if all.default_server.as_deref() == Some(r.base.as_str()) {
        all.default_server = all.servers.keys().next().cloned();
    }
    super::credentials::save(&all)?;
    println!("Logged out of {}", r.base);
    if std::env::var("SPARKLES_TOKEN").is_ok_and(|t| !t.is_empty()) {
        eprintln!("note: SPARKLES_TOKEN is still set, and remote commands use it");
    }
    Ok(())
}

/// `sparkles auth status`: each saved login by its own token. A server given without a
/// saved login is reported with `SPARKLES_TOKEN`.
pub fn status(server: Option<&str>, insecure: bool) -> Result<()> {
    let all = super::credentials::load()?;
    let servers: Vec<String> = match server {
        Some(s) => vec![normalize(s, insecure)?],
        None => all.servers.keys().cloned().collect(),
    };
    if servers.is_empty() {
        println!("not logged in to any server (run: sparkles auth login --server URL)");
        return Ok(());
    }
    for base in servers {
        let default = all.default_server.as_deref() == Some(base.as_str());
        println!("{base}{}", if default { " (default)" } else { "" });
        let r = if all.servers.contains_key(&base) {
            Remote::open_saved(Some(&base), true)?
        } else {
            Remote::open(Some(&base), true)?
        };
        // without a token, a client certificate can still sign in over TLS
        if r.token.is_none()
            && !(base.starts_with("https://") && sparkles_tls::client::ambient()?.has_identity())
        {
            println!("  not logged in");
            continue;
        }
        match r.check(r.req(Method::GET, "/api/v1/auth/me").send(), None) {
            Ok(resp) => {
                let w = resp.json_value()?;
                if r.token.is_none() && w["principal"]["kind"] == "anonymous" {
                    println!("  not logged in: the server names no principal for the certificate");
                    continue;
                }
                let principal = w["principal"]["owner"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!(
                            "{}:{}",
                            w["principal"]["kind"].as_str().unwrap_or("?"),
                            w["principal"]["name"].as_str().unwrap_or("?")
                        )
                    });
                println!("  principal  {principal}");
                if let Some(id) = w["tokenId"].as_str() {
                    println!("  token      {id}");
                }
                if let Some(e) = w["expires"].as_str() {
                    println!("  expires    {e}");
                }
                let perms: Vec<&str> = w["server"]
                    .as_array()
                    .map(|a| a.iter().filter_map(J::as_str).collect())
                    .unwrap_or_default();
                if !perms.is_empty() {
                    println!("  server     {}", perms.join(", "));
                }
                if let Some(ds) = w["datasets"].as_object() {
                    for (name, level) in ds {
                        println!("  dataset    {name}: {}", level.as_str().unwrap_or("?"));
                    }
                }
            }
            Err(e) if r.token.is_none() => println!("  not logged in: {e:#}"),
            Err(_) => {
                println!("  token invalid or expired: run sparkles auth login --server {base}")
            }
        }
    }
    Ok(())
}

/// `sparkles auth token create`
pub fn token_create(
    server: Option<&str>,
    insecure: bool,
    name: &str,
    datasets: &[String],
    perms: &[String],
    expires: Option<&str>,
) -> Result<()> {
    let r = Remote::open(server, insecure)?;
    let mut ds = serde_json::Map::new();
    for d in datasets {
        let (k, v) = d
            .split_once('=')
            .with_context(|| format!("--dataset {d}: expected NAME=LEVEL"))?;
        ds.insert(k.to_string(), v.into());
    }
    let mut body = json!({ "name": name, "server": perms });
    if !ds.is_empty() {
        body["datasets"] = J::Object(ds);
    }
    if let Some(e) = expires {
        body["expiresIn"] = e.into();
    }
    let j = r
        .check(
            r.req(Method::POST, "/api/v1/auth/tokens")
                .header("content-type", "application/json")
                .body(body.to_string())
                .send(),
            None,
        )?
        .json_value()?;
    println!("{}", j["token"].as_str().unwrap_or_default());
    eprintln!(
        "token {} expires {}",
        j["id"].as_str().unwrap_or("?"),
        j["expires"].as_str().unwrap_or("?")
    );
    Ok(())
}

/// `sparkles auth token list`
pub fn token_list(server: Option<&str>, insecure: bool, all: bool) -> Result<()> {
    let r = Remote::open(server, insecure)?;
    let path = if all {
        "/api/v1/auth/tokens?all=true"
    } else {
        "/api/v1/auth/tokens"
    };
    let j = r.get_json(path)?;
    let short = |s: &J| {
        s.as_str()
            .map_or("-".to_string(), |s| s.chars().take(10).collect())
    };
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "{:<18} {:<24} {:<30} {:<10} {:<10}",
        "ID", "NAME", "SCOPE", "EXPIRES", "LAST USED"
    )?;
    for t in j["tokens"].as_array().into_iter().flatten() {
        let scope = if t["static"] == true {
            format!("static: {}", t["grants"].as_str().unwrap_or(""))
        } else {
            let mut parts: Vec<String> = t["scope"]["datasets"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("?")))
                        .collect()
                })
                .unwrap_or_default();
            parts.extend(
                t["scope"]["server"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(J::as_str)
                    .map(str::to_string),
            );
            parts.join(",")
        };
        writeln!(
            out,
            "{:<18} {:<24} {:<30} {:<10} {:<10}",
            t["id"].as_str().unwrap_or("?"),
            t["name"].as_str().unwrap_or(""),
            scope,
            short(&t["expires"]),
            short(&t["lastUsed"]),
        )?;
    }
    Ok(())
}

/// `sparkles auth token revoke ID`
pub fn token_revoke(server: Option<&str>, insecure: bool, id: &str) -> Result<()> {
    let r = Remote::open(server, insecure)?;
    let path = format!(
        "/api/v1/auth/tokens/{}",
        percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC)
    );
    r.check(r.req(Method::DELETE, &path).send(), None)?;
    println!("revoked {id}");
    Ok(())
}

fn ds_path(ds: &str) -> String {
    percent_encoding::utf8_percent_encode(ds, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// The `Accept` of `query --results F`.
pub fn accept_for(results: &str) -> Result<&'static str> {
    Ok(match results {
        "text" => "text/tab-separated-values, text/turtle;q=0.9",
        "json" => "application/sparql-results+json, application/ld+json;q=0.9",
        "xml" => "application/sparql-results+xml, application/rdf+xml;q=0.9",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "sparkles" => "application/x-sparkles+json",
        "ttl" | "turtle" => "text/turtle",
        "nt" | "ntriples" => "application/n-triples",
        "nq" | "nquads" => "application/n-quads",
        "trig" => "application/trig",
        "jsonld" => "application/ld+json",
        "rdfxml" => "application/rdf+xml",
        other => sparkles::jena_formats::JenaFormat::from_name(other)
            .map(|format| format.media_type())
            .with_context(|| format!("unknown result format '{other}'"))?,
    })
}

/// `sparkles query --server URL --dataset DS`: the response body goes to stdout, and the
/// read receipt that `receipt=true` in `params` asks for to stderr.
pub fn query(
    target: super::RemoteTarget,
    query: &str,
    accept: Option<&str>,
    timeout: Option<f64>,
    params: &[(&str, String)],
) -> Result<()> {
    let mut out = std::io::stdout().lock();
    query_to(target, query, accept, timeout, params, &mut out)
}

/// [`query`] with the response body written to `out`.
pub fn query_to(
    target: super::RemoteTarget,
    query: &str,
    accept: Option<&str>,
    timeout: Option<f64>,
    params: &[(&str, String)],
    out: &mut dyn Write,
) -> Result<()> {
    let super::RemoteTarget { base, dataset } = target;
    let r = Remote::open_base(base)?;
    let explain = accept.is_none();
    let mut path = format!(
        "/{}/{}",
        ds_path(&dataset),
        if explain { "explain" } else { "sparql" }
    );
    let mut q = form_urlencoded::Serializer::new(String::new());
    if let Some(t) = timeout {
        q.append_pair("timeout", &t.to_string());
    }
    for (k, v) in params {
        q.append_pair(k, v);
    }
    let q = q.finish();
    if !q.is_empty() {
        path.push('?');
        path.push_str(&q);
    }
    let req = if let Some(accept) = accept {
        r.req(Method::POST, &path)
            .header("content-type", "application/sparql-query")
            .header("accept", accept)
            .body(query.to_string())
    } else {
        r.req(Method::POST, &path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("query", query)
                    .finish(),
            )
    };
    let mut resp = r.check(req.send(), Some(&dataset))?;
    if explain {
        let j = resp.json_value()?;
        writeln!(out, "{}", j["algebra"].as_str().unwrap_or_default())?;
        writeln!(out, "{}", serde_json::to_string_pretty(&j["plan"])?)?;
    } else {
        let media = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap_or_default()
            .trim();
        let permitted = accept.unwrap_or_default().split(',').any(|item| {
            let offer = item.split(';').next().unwrap_or_default().trim();
            offer.eq_ignore_ascii_case(media)
                || matches!(
                    (offer, media),
                    ("application/sparql-results+json", "application/json")
                        | (
                            "application/sparql-results+xml",
                            "application/xml" | "text/xml"
                        )
                )
        });
        if !permitted {
            bail!("unexpected result media type {media:?}");
        }
        let receipt = (params.iter().any(|(k, _)| *k == "receipt")
            && media != "application/x-sparkles+json")
            .then(|| {
                let header = resp.headers().get("sparkles-read-receipt");
                header.and_then(|v| v.to_str().ok()).map(str::to_string)
            });
        resp.copy_to(&mut *out)
            .context("query interrupted, stdout may contain partial output")?;
        out.flush()?;
        // the receipt speaks for the whole answer, so it follows the answer's end
        match receipt {
            Some(Some(receipt)) => eprintln!("{receipt}"),
            Some(None) => eprintln!(
                "no read receipt: the server does not support it, or streamed an answer that could still be cut short"
            ),
            None => {}
        }
    }
    out.flush()?;
    Ok(())
}

/// The `Sparkles-Commit-Message` value of `m`: as is when it is ASCII, else an RFC 8187
/// extended value (`UTF-8''…`, percent-encoded), which every HTTP stack passes through.
pub fn message_header(m: &str) -> String {
    let ext = m
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("utf-8''"));
    if m.is_ascii() && !ext {
        m.to_string()
    } else {
        format!(
            "UTF-8''{}",
            percent_encoding::utf8_percent_encode(m, percent_encoding::NON_ALPHANUMERIC)
        )
    }
}

/// Add `Sparkles-Commit-Message` to a write request.
fn with_message(
    req: reqwest::blocking::RequestBuilder,
    message: Option<&str>,
) -> reqwest::blocking::RequestBuilder {
    match message {
        Some(m) => req.header("sparkles-commit-message", message_header(m)),
        None => req,
    }
}

/// `sparkles update --server URL --dataset DS`: prints the stats JSON.
pub fn update(
    base: String,
    dataset: &str,
    update: &str,
    message: Option<&str>,
    aggregate_errors: Option<&str>,
) -> Result<()> {
    let r = Remote::open_base(base)?;
    // the reading is one of the three names, which need no escaping
    let params = aggregate_errors
        .map(|m| format!("?aggregate-errors={m}"))
        .unwrap_or_default();
    let req = r
        .req(
            Method::POST,
            &format!("/{}/update{params}", ds_path(dataset)),
        )
        .header("content-type", "application/sparql-update")
        .header("accept", "application/json");
    let resp = r.check(
        with_message(req, message).body(update.to_string()).send(),
        Some(dataset),
    )?;
    let (name, branch) = dataset.split_once('@').unwrap_or((dataset, "main"));
    eprintln!("{} /{name} @ {branch}", r.base);
    println!("{}", resp.text()?);
    Ok(())
}

/// `sparkles load --server URL --dataset DS FILES…`: stream prepared documents to the selected dataset.
pub fn load(
    server: Option<&str>,
    insecure: bool,
    dataset: &str,
    graph: Option<&str>,
    files: &[PathBuf],
    message: Option<&str>,
) -> Result<()> {
    let graph = graph.map(oxrdf::NamedNode::new).transpose()?;
    let sources = files
        .iter()
        .map(|f| sparkles::io::Source::from_path(f, graph.clone()))
        .collect::<Result<Vec<_>, _>>()?;
    load_sources(server, insecure, dataset, &sources, message)
}

#[path = "writes.rs"]
mod writes;
pub use writes::{load_sources, preview_reasoning, preview_update};

/// `sparkles patch --server URL --dataset DS FILES…`: each patch sent to the dataset's
/// patch endpoint, one commit per file.
pub fn patch(
    server: Option<&str>,
    insecure: bool,
    dataset: &str,
    files: &[PathBuf],
    format: Option<&str>,
    message: Option<&str>,
) -> Result<()> {
    let r = Remote::open(server, insecure)?;
    for f in files {
        let binary = crate::tools::rdfpatch::binary_input(f, format);
        let mut body = Vec::new();
        crate::tools::rdfpatch::open(f)?.read_to_end(&mut body)?;
        let req = with_message(
            r.req(
                Method::POST,
                &format!("/{}/patch?receipt=true", ds_path(dataset)),
            ),
            message,
        )
        .header(
            "content-type",
            if binary {
                sparkles::patch::MEDIA_TYPE_BINARY
            } else {
                sparkles::patch::MEDIA_TYPE
            },
        )
        .header("accept", "application/json")
        .body(body);
        let j = r.check(req.send(), Some(dataset))?.json_value()?;
        let seq = j["commit"]["seq"]
            .as_u64()
            .context("patch receipt unknown")?;
        let (name, branch) = dataset.split_once('@').unwrap_or((dataset, "main"));
        let outcome = if j["aborted"] == true {
            format!("aborted · head {seq}")
        } else if j["committed"] == true {
            format!("commit {seq}")
        } else {
            format!("no change · head {seq}")
        };
        let line = format!(
            "{} /{name} @ {branch} · inserted {} · deleted {} · {outcome}",
            r.base,
            j["inserted"].as_u64().unwrap_or(0),
            j["deleted"].as_u64().unwrap_or(0)
        );
        if files.len() > 1 {
            eprintln!("{}: {line}", f.display());
        } else {
            eprintln!("{line}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod message_tests {
    #[test]
    fn non_ascii_messages_travel_as_extended_values() {
        assert_eq!(super::message_header("fix labels"), "fix labels");
        assert_eq!(super::message_header("café"), "UTF-8''caf%C3%A9");
        assert_eq!(super::message_header("utf-8''x"), "UTF-8''utf%2D8%27%27x");
    }
}
