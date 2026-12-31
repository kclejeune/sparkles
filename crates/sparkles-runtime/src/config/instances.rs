//! A named client target. These values neither open stores nor load credentials.
use super::{
    Documents,
    layout::{Layout, StorageLayout},
};
use anyhow::{Context, Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Copy, Clone, Deserialize, Serialize, JsonSchema, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Local,
    Staging,
    Prod,
}

#[derive(Debug, Copy, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Local {
    Local,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Instance {
    Embedded {
        environment: Local,
        #[serde(rename = "dataDir", default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "PathBuf")]
        data_dir: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "String")]
        dataset: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "StorageLayout")]
        storage: Option<StorageLayout>,
    },
    Remote {
        environment: Environment,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "String")]
        dataset: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "StorageLayout")]
        storage: Option<StorageLayout>,
    },
}

impl Instance {
    pub fn dataset(&self) -> Option<&str> {
        match self {
            Self::Embedded { dataset, .. } | Self::Remote { dataset, .. } => dataset.as_deref(),
        }
    }
    pub fn layout(&self, fallback: Layout) -> Layout {
        match self {
            Self::Embedded { storage, .. } | Self::Remote { storage, .. } => {
                storage.map_or(fallback, |s| s.layout)
            }
        }
    }
    pub fn catalog(&self, name: &str, fallback: Layout) -> Result<PathBuf> {
        match self {
            Self::Embedded {
                data_dir: Some(path),
                ..
            } => Ok(path.clone()),
            Self::Embedded { .. } => self.layout(fallback).workspace(name),
            Self::Remote { .. } => anyhow::bail!("remote instance has no local catalog"),
        }
    }
}

/// The only client targets a deployment opts in to showing in the browser.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Web {
    pub name: String,
    pub environment: Environment,
    pub publish: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Published {
    current: Option<(String, Environment)>,
    peers: Vec<Peer>,
    public_host: Option<String>,
}

#[derive(Clone)]
struct Peer {
    name: String,
    environment: Environment,
    hostname: String,
    ui_base: String,
}

// URL parsing canonicalizes IDNA, IPv4 spellings and IPv6. A DNS root dot
// and a different port must not make a hostname eligible twice (RFC 6265 §8.5).
fn hostname(url: &url::Url) -> Result<&str> {
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    ensure!(!host.is_empty(), "missing hostname");
    Ok(host)
}

/// The bootstrap identifies the workbench by its first /ui path segment.
/// Inspect decoded segments so escapes cannot disguise a mount or a credential.
pub(crate) fn check_web_path(base: &url::Url) -> Result<()> {
    for segment in base.path().split('/') {
        let decoded = percent_encoding::percent_decode_str(segment).decode_utf8()?;
        ensure!(
            decoded != "ui",
            "the deployment prefix must omit /ui segments"
        );
        ensure!(
            !decoded.contains([';', '=']),
            "public URLs must omit path parameters"
        );
    }
    Ok(())
}

impl Published {
    fn resolve(web: &Web, entries: &BTreeMap<String, Instance>) -> Result<Self> {
        ensure!(valid_name(&web.name), "invalid web.name");
        let mut hosts = std::collections::BTreeSet::new();
        let mut peers = Vec::new();
        for name in &web.publish {
            ensure!(name != &web.name, "web.publish conflicts with web.name");
            let Some(Instance::Remote {
                environment, url, ..
            }) = entries.get(name)
            else {
                anyhow::bail!("web.publish requires declared remote instances");
            };
            let base = url::Url::parse(url)?;
            check_web_path(&base)?;
            let host = hostname(&base)?;
            let loopback = match base.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
                Some(url::Host::Ipv6(ip)) => {
                    ip.is_loopback()
                        || ip.is_unspecified()
                        || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
                }
                _ => host == "localhost" || host.ends_with(".localhost"),
            };
            ensure!(
                base.scheme() == "https" && !loopback,
                "web.publish requires non-loopback HTTPS"
            );
            ensure!(
                hosts.insert(host.to_owned()),
                "web.publish requires distinct hostnames"
            );
            peers.push(Peer {
                name: name.clone(),
                environment: *environment,
                hostname: host.to_owned(),
                ui_base: format!("{url}/ui/"),
            });
        }
        Ok(Self {
            current: Some((web.name.clone(), web.environment)),
            peers,
            public_host: None,
        })
    }

    pub fn check_public_url(&self, public: Option<&str>) -> Result<()> {
        self.validate_host(public).map(drop)
    }

    fn validate_host(&self, public: Option<&str>) -> Result<Option<String>> {
        if let Some(public) = public {
            let base = url::Url::parse(public)?;
            let host = hostname(&base)?;
            ensure!(
                !self.peers.iter().any(|p| p.hostname == host),
                "web.publish must use hostnames distinct from server.public_url"
            );
            return Ok(Some(host.to_owned()));
        }
        Ok(None)
    }

    pub(crate) fn bind(mut self, public: Option<&str>) -> Result<Self> {
        self.public_host = self.validate_host(public)?;
        Ok(self)
    }

    pub(crate) fn response(&self, authority: Option<&str>) -> Value {
        use serde_json::json;
        let host = authority
            .and_then(|a| a.parse::<axum::http::uri::Authority>().ok())
            .and_then(|a| url::Url::parse(&format!("https://{a}")).ok())
            .and_then(|u| hostname(&u).ok().map(str::to_owned));
        let host = host.as_ref().or(self.public_host.as_ref());
        let peers: Vec<_> = self.peers.iter().filter_map(|p| {
            if host.is_none_or(|h| h == &p.hostname) {
                tracing::warn!(peer = %p.name, "omitting web.publish entry without a distinct request hostname");
                return None;
            }
            Some(json!({"id": p.name, "name": p.name, "environment": p.environment, "uiBase": p.ui_base}))
        }).collect();
        let (name, environment) = self
            .current
            .as_ref()
            .map_or(("self", None), |(n, e)| (n.as_str(), Some(*e)));
        json!({"current": {"id":"self","name": name,"environment": environment,"uiBase":"./"}, "peers":peers})
    }
}

#[derive(Default)]
pub struct Instances {
    pub entries: BTreeMap<String, Instance>,
    pub published: Published,
    pub default: Option<String>,
    pub startup: Option<String>,
    pub storage: Option<StorageLayout>,
}

pub fn valid_name(name: &str) -> bool {
    name.len() <= 63
        && !matches!(name, "self" | "desktop")
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

// Inspect the original spelling before URL parsing can erase dot segments,
// strip control characters or silently discard empty userinfo.
pub fn base_url(value: &str, insecure: bool) -> Result<String> {
    let invalid = "invalid instance url, expected an HTTP(S) deployment base without credentials, query or fragment";
    let (_, rest) = value.split_once("://").context(invalid)?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    ensure!(
        !authority.is_empty()
            && !authority.contains(['@', '%'])
            && !value.contains(['\\', '?', '#'])
            && !value.chars().any(|c| c.is_whitespace() || c.is_control()),
        "{invalid}"
    );
    let path = path.trim_end_matches('/');
    ensure!(!path.starts_with('/') && !path.contains("//"), "{invalid}");
    for segment in path.split('/') {
        let bytes = segment.as_bytes();
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'%' {
                ensure!(
                    bytes
                        .get(i + 1..i + 3)
                        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)),
                    "{invalid}"
                );
            }
        }
        let decoded = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .ok()
            .context(invalid)?;
        ensure!(
            !matches!(&*decoded, "." | "..")
                && !decoded.contains(['/', '\\', '%', '?', '#'])
                && !decoded.chars().any(char::is_control),
            "{invalid}"
        );
    }
    let url = url::Url::parse(value).ok().context(invalid)?;
    let host = url.host_str().context(invalid)?;
    ensure!(matches!(url.scheme(), "http" | "https"), "{invalid}");
    ensure!(
        insecure || url.scheme() == "https" || matches!(host, "localhost" | "127.0.0.1" | "[::1]"),
        "instance url requires HTTPS outside loopback (use --insecure-http for this invocation)"
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

impl Instances {
    /// Resolve only after all includes and roots have contributed their entries.
    pub fn resolve(docs: &Documents, insecure: bool) -> Result<Self> {
        let mut result = Self::default();
        if let Some(storage) = docs.fields.get("storage") {
            ensure!(
                storage.is_object(),
                "expected storage object in {}",
                docs.origins["storage"].display()
            );
            result.storage = Some(serde_json::from_value(storage.clone()).ok().with_context(
                || {
                    format!(
                        "invalid storage.layout in {}",
                        docs.origins["storage"].display()
                    )
                },
            )?);
        }
        if let Some(Value::Object(entries)) = docs.fields.get("instances") {
            for (name, raw) in entries {
                let owner = docs
                    .origins
                    .get(&format!("instances.{name}"))
                    .context("missing instance origin")?;
                let field = format!("instances.{name} in {}", owner.display());
                ensure!(
                    valid_name(name),
                    "invalid or reserved instance name in {}",
                    owner.display()
                );
                ensure!(
                    raw.as_object()
                        .is_some_and(|o| o.values().all(|v| !v.is_null())),
                    "invalid or null field in {field}"
                );
                ensure!(
                    raw.get("storage").is_none_or(Value::is_object),
                    "expected storage object in {field}"
                );
                let mut entry: Instance =
                    serde_json::from_value(raw.clone()).ok().with_context(|| {
                        format!("invalid {field}, check kind, environment and target fields")
                    })?;
                if let Some(ds) = entry.dataset() {
                    ensure!(crate::state::valid_name(ds), "invalid dataset in {field}");
                }
                match &mut entry {
                    Instance::Embedded {
                        data_dir: Some(path),
                        ..
                    } => {
                        ensure!(
                            !path.as_os_str().is_empty() && !path.to_string_lossy().contains("://"),
                            "invalid dataDir in {field}"
                        );
                        *path = std::path::absolute(owner)?
                            .parent()
                            .context("missing config directory")?
                            .join(&*path);
                    }
                    Instance::Remote { url, .. } => {
                        *url = base_url(url, insecure)
                            .with_context(|| format!("invalid url in {field}"))?
                    }
                    _ => {}
                }
                result.entries.insert(name.clone(), entry);
            }
        }
        for (key, selection) in [
            ("defaultInstance", &mut result.default),
            ("startupInstance", &mut result.startup),
        ] {
            if let Some(v) = docs.fields.get(key) {
                let name = v
                    .as_str()
                    .filter(|n| result.entries.contains_key(*n))
                    .with_context(|| {
                        format!("invalid {key} reference in {}", docs.origins[key].display())
                    })?;
                *selection = Some(name.to_owned());
            }
        }
        if let Some(raw) = docs.fields.get("web") {
            let source = docs.origins["web"].display();
            ensure!(raw.is_object(), "invalid web in {source}");
            let web: Web = serde_json::from_value(raw.clone())
                .ok()
                .with_context(|| format!("invalid web in {source}"))?;
            result.published = Published::resolve(&web, &result.entries)
                .with_context(|| format!("invalid web in {source}"))?;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalized_bases_are_unambiguous_and_errors_do_not_quote_input() {
        assert_eq!(
            base_url("HTTPS://EXAMPLE.org:443/graphs/", false).unwrap(),
            "https://example.org/graphs"
        );
        assert_eq!(
            base_url("http://[::1]:3030/", false).unwrap(),
            "http://[::1]:3030"
        );
        assert!(base_url("http://example.org", false).is_err());
        assert!(base_url("http://example.org", true).is_ok());
        for url in [
            "SECRET",
            "ftp://SECRET",
            "https:///SECRET",
            "https://@SECRET",
            "https://name:SECRET@host",
            "https://host/?key=SECRET",
            "https://host/#SECRET",
            "https://host/SECRET/../a",
            "https://host/SECRET/%2E.",
            "https://host/SECRET%2fsub",
            "https://host/SECRET%5csub",
            "https://host/SECRET%252Fsub",
            "https://host/SECRET%2",
            "https://host/SECRET\\sub",
            "https://host/SECRET\n",
        ] {
            let e = base_url(url, true).unwrap_err();
            assert!(!format!("{e:#}").contains("SECRET"));
        }
    }

    #[test]
    fn only_closed_typed_instances_and_valid_references_are_accepted() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.json");
        let check = |fields: Value| -> Result<Instances> {
            let mut root = fields;
            root["version"] = json!(1);
            std::fs::write(&p, root.to_string())?;
            Instances::resolve(&Documents::read(std::slice::from_ref(&p))?, false)
        };
        for name in ["", "A", "_x", "desk@x", "self", "desktop", &"a".repeat(64)] {
            assert!(
                check(json!({"instances":{name:{"kind":"embedded","environment":"local"}}}))
                    .is_err(),
                "{name}"
            );
        }
        for bad in [
            json!({"instances":null}),
            json!({"storage":null}),
            json!({"storage":{"layout":"portable"}}),
            json!({"startupInstance":"absent"}),
            json!({"defaultInstance":null}),
            json!({"sessions":{}}),
            json!({"web":{}}),
        ] {
            assert!(check(bad).is_err());
        }
        for bad in [
            json!({"kind":"embedded","environment":"prod"}),
            json!({"kind":"embedded","environment":"local","dataset":"ds@b"}),
            json!({"kind":"embedded","environment":"local","storage":null}),
            json!({"kind":"embedded","environment":"local","url":"https://host"}),
            json!({"kind":"remote","url":"https://host"}),
            json!({"kind":"remote","environment":"local","url":"https://host","dataDir":"dir"}),
            json!({"kind":"remote","environment":"staging","url":"https://host","token":"SECRET"}),
            json!({"kind":"remote","environment":"prod","url":"https://SECRET@host"}),
        ] {
            let error = check(json!({"instances":{"a":bad}})).err().unwrap();
            let message = format!("{error:#}");
            assert!(
                message.contains("a.json") && !message.contains("SECRET"),
                "{message}"
            );
        }
    }

    #[test]
    fn browser_peers_require_distinct_normalized_https_hosts() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("web.json");
        let check = |url: &str, names: &[&str]| -> Result<Published> {
            let doc = json!({"version":1, "web":{"name":"east","environment":"prod","publish":names},
            "instances":{
                "qa":{"kind":"remote","environment":"staging","url":"https://QA.test/graphs"},
                "east":{"kind":"remote","environment":"prod","url":"https://east.test"},
                "desk":{"kind":"embedded","environment":"local","dataDir":"PRIVATE"},
                "other":{"kind":"remote","environment":"prod","url":url}
            }});
            std::fs::write(&path, doc.to_string())?;
            Ok(Instances::resolve(&Documents::read(std::slice::from_ref(&path))?, true)?.published)
        };
        for url in [
            "https://qa.test/other",
            "https://QA.test.:8443",
            "https://qa.test:3030/ui",
            "http://other.test",
            "https://localhost.",
            "https://qa.localhost",
            "https://127.1",
            "https://[::1]",
            "https://[::ffff:127.0.0.1]",
        ] {
            assert!(check(url, &["qa", "other"]).is_err(), "{url}");
        }
        for path in [
            "graphs;jsessionid=SECRET",
            "graphs%3Bjsessionid%3DSECRET",
            "graphs;id_token=SECRET",
            "graphs%3bid_token%3dSECRET",
            "graphs;x-api-key=SECRET",
            "graphs%3Bx-api-key%3DSECRET",
            "graphs;token=SECRET",
            "graphs%3btoken%3dSECRET",
            "team;flag/graphs",
            "team%3Bflag/graphs",
            "team/custom=SECRET/graphs",
            "team/custom%3dSECRET/graphs",
            "graphs%3baccess%5ftoken%3DSECRET",
            "a/%61pi-key=SECRET/b",
            "a&X-Amz-Signature=SECRET",
            "a;client-Secret%3dSECRET",
            "team/ui/graphs",
            "team/%75i",
        ] {
            let url = format!("https://other.test/{path}");
            let error = check(&url, &["other"]).err().expect("invalid public path");
            assert!(!format!("{error:#}").contains("SECRET"));
            #[cfg(feature = "auth")]
            {
                let error = crate::auth::config::check_public_url(&url).unwrap_err();
                assert!(!format!("{error:#}").contains("SECRET"));
            }
        }
        for names in [
            vec!["unknown"],
            vec!["east"],
            vec!["desk"],
            vec!["qa", "qa"],
        ] {
            assert!(check("https://b.test", &names).is_err());
        }
        let list = check("https://b.test/team/sparkles", &["other", "qa"]).unwrap();
        for public in ["https://QA.TEST", "https://qa.test.:444"] {
            assert!(list.check_public_url(Some(public)).is_err());
        }
        assert!(list.check_public_url(Some("https://east.test")).is_ok());
        let peers = &list.response(Some("east.test"))["peers"];
        assert_eq!(peers[0]["id"], "other");
        assert_eq!(peers[0]["uiBase"], "https://b.test/team/sparkles/ui/");
        assert_eq!(peers[1]["uiBase"], "https://qa.test/graphs/ui/");
        for host in ["qa.test", "QA.test.:443", "qa.test:8443"] {
            let response = list.response(Some(host));
            assert_eq!(response["peers"].as_array().unwrap().len(), 1);
            assert_eq!(response["peers"][0]["name"], "other");
        }
        assert_eq!(
            Published::default().response(None),
            json!({"current":{"id":"self","name":"self","environment":null,"uiBase":"./"},"peers":[]})
        );
    }

    #[test]
    fn references_resolve_after_union_and_paths_belong_to_their_owner() {
        let d = tempfile::tempdir().unwrap();
        let team = d.path().join("team");
        std::fs::create_dir(&team).unwrap();
        let root = d.path().join("root.yaml");
        let child = team.join("child.jsonc");
        let second = d.path().join("second.json");
        std::fs::write(
            &root,
            "version: 1\ninclude: [team/child.jsonc]\ndefaultInstance: desk\nstartupInstance: qa\n",
        )
        .unwrap();
        std::fs::write(&child,r#"{"version":1,"instances":{"desk":{"kind":"embedded","dataDir":"db","environment":"local"}}}"#).unwrap();
        std::fs::write(&second,r#"{"version":1,"instances":{"qa":{"kind":"remote","url":"https://HOST/","environment":"prod"}}}"#).unwrap();
        let docs = Documents::read(&[root.clone(), second.clone()]).unwrap();
        let resolved = Instances::resolve(&docs, false).unwrap();
        assert_eq!(docs.origins["instances.desk"], child);
        assert_eq!(
            resolved.entries["desk"]
                .catalog("desk", Layout::Native)
                .unwrap(),
            team.join("db")
        );
        assert_eq!(resolved.default.as_deref(), Some("desk"));
        std::fs::copy(child, &second).unwrap();
        let e = Documents::read(&[root, second]).err().unwrap().to_string();
        assert!(
            e.contains("second.json") && e.contains("child.jsonc"),
            "{e}"
        );
    }
}
