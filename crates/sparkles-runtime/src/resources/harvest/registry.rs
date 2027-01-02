//! The server-wide `registries` settings kind: the named source registries that the
//! catalog browses.
//!
//! The built-in registries are the kind's defaults, each with its public address, so an
//! override of `endpoint` names a mirror, and clearing it goes back to the public address.
//! `sources.registries` of the root configuration and the settings file's
//! `server.registries` declare entries, and the runtime layer is
//! `<dataDir>/registries.json`.

use crate::resources::valid_id;
use crate::settings::{Declared, Kind, Providers};
use crate::state::AppState;
use anyhow::ensure;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The runtime layer, in the data directory.
pub const REGISTRIES_FILE: &str = "registries.json";

/// How a registry is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Adapter {
    /// The W3C and core vocabularies whose metadata is part of this build.
    Bundled,
    /// The JSON-LD registry document of the OBO Foundry.
    OboFoundry,
    /// The Bioregistry's prefix map as JSON.
    Bioregistry,
    /// The API of Linked Open Vocabularies, version 2.
    Lov,
    /// The SPARQL endpoint of a DBpedia Databus.
    Databus,
    /// A GitHub directory listing of Qleverfiles.
    Qleverfiles,
    /// A Zenodo server.
    Zenodo,
    /// A Dataverse installation.
    Dataverse,
    /// An EBI Ontology Lookup Service, version 4.
    Ols4,
    /// The REST API of an OntoPortal installation.
    Ontoportal,
    /// The Hugging Face Hub.
    HuggingFace,
}

/// One registry. An entry with the name of a built-in registry changes the members it
/// holds, and every other entry needs a `kind` and an `endpoint`. Declaring a registry
/// performs no network request and installs no catalog entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Registry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Adapter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The registry's address, or that of a mirror.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Whether the registry can be browsed, which is the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

struct Builtin {
    name: &'static str,
    kind: Adapter,
    title: &'static str,
    endpoint: Option<&'static str>,
}

const fn builtin(
    name: &'static str,
    kind: Adapter,
    title: &'static str,
    endpoint: &'static str,
) -> Builtin {
    Builtin {
        name,
        kind,
        title,
        endpoint: Some(endpoint),
    }
}

const BUILTIN: [Builtin; 14] = [
    Builtin {
        name: "core",
        kind: Adapter::Bundled,
        title: "W3C and core vocabularies",
        endpoint: None,
    },
    builtin(
        "obo-foundry",
        Adapter::OboFoundry,
        "OBO Foundry",
        "https://obofoundry.org/registry/ontologies.jsonld",
    ),
    builtin(
        "bioregistry",
        Adapter::Bioregistry,
        "Bioregistry",
        "https://raw.githubusercontent.com/biopragmatics/bioregistry/main/exports/registry/registry.json",
    ),
    builtin(
        "lov",
        Adapter::Lov,
        "Linked Open Vocabularies",
        "https://lov.linkeddata.es/dataset/api/v2",
    ),
    builtin(
        "databus",
        Adapter::Databus,
        "DBpedia Databus",
        "https://databus.dbpedia.org/sparql",
    ),
    builtin(
        "qleverfiles",
        Adapter::Qleverfiles,
        "QLever datasets",
        "https://api.github.com/repos/ad-freiburg/qlever-control/contents/src/qlever/Qleverfiles",
    ),
    builtin("zenodo", Adapter::Zenodo, "Zenodo", "https://zenodo.org"),
    builtin(
        "dataverse",
        Adapter::Dataverse,
        "Harvard Dataverse",
        "https://dataverse.harvard.edu",
    ),
    builtin(
        "ols4",
        Adapter::Ols4,
        "EBI Ontology Lookup Service",
        "https://www.ebi.ac.uk/ols4",
    ),
    builtin(
        "bioportal",
        Adapter::Ontoportal,
        "BioPortal",
        "https://data.bioontology.org",
    ),
    builtin(
        "agroportal",
        Adapter::Ontoportal,
        "AgroPortal",
        "https://data.agroportal.eu",
    ),
    builtin(
        "ecoportal",
        Adapter::Ontoportal,
        "EcoPortal",
        "https://data.ecoportal.lifewatch.eu",
    ),
    builtin(
        "matportal",
        Adapter::Ontoportal,
        "MatPortal",
        "https://rest.matportal.org",
    ),
    builtin(
        "hugging-face",
        Adapter::HuggingFace,
        "Hugging Face Hub",
        "https://huggingface.co",
    ),
];

fn builtins(name: &str) -> Option<&'static Builtin> {
    BUILTIN.iter().find(|b| b.name == name)
}

/// The server-wide `registries` kind.
pub static REGISTRIES: Kind = Kind::server(
    "registries",
    REGISTRIES_FILE,
    &["registries"],
    defaults,
    |v| parse(v).map(|_| v.clone()),
    |v, _: Providers| parse(v).map(|_| ()),
);

fn defaults() -> Value {
    let all: BTreeMap<_, _> = BUILTIN
        .iter()
        .map(|b| {
            let registry = Registry {
                kind: Some(b.kind),
                title: Some(b.title.into()),
                endpoint: b.endpoint.map(str::to_owned),
                enabled: Some(true),
            };
            (b.name, registry)
        })
        .collect();
    json!({ "registries": all })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    #[serde(default)]
    registries: BTreeMap<String, Registry>,
}

/// The effective object as its type. Every entry is complete.
fn parse(v: &Value) -> Result<BTreeMap<String, Registry>, String> {
    let document: Document = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    for (name, r) in &document.registries {
        r.complete(name)
            .map_err(|e| format!("registries.{name}: {e:#}"))?;
    }
    Ok(document.registries)
}

impl Registry {
    /// The checks of a layer's entry, which may leave out what a lower layer gives.
    pub(in crate::resources) fn validate(&self, name: &str) -> anyhow::Result<()> {
        ensure!(valid_id(name), "invalid registry name");
        if let Some(b) = builtins(name) {
            ensure!(
                self.kind.is_none_or(|k| k == b.kind),
                "the kind of a built-in registry cannot change; give the other registry a name of its own"
            );
            ensure!(
                b.endpoint.is_some() || self.endpoint.is_none(),
                "the bundled vocabularies have no endpoint"
            );
        } else {
            ensure!(
                self.kind != Some(Adapter::Bundled),
                "the bundled vocabularies are the built-in registry core"
            );
        }
        if let Some(title) = &self.title {
            ensure!(
                (1..=200).contains(&title.len()) && !title.chars().any(char::is_control),
                "invalid registry title"
            );
        }
        if let Some(endpoint) = &self.endpoint {
            use crate::resources::load::Location;
            ensure!(
                matches!(Location::parse(endpoint), Ok(Location::Http))
                    && !endpoint.contains(['?', '#']),
                "invalid registry endpoint; use an http or https URL without credentials, query or fragment"
            );
        }
        Ok(())
    }

    fn complete(&self, name: &str) -> anyhow::Result<()> {
        self.validate(name)?;
        let kind = self
            .kind
            .ok_or_else(|| anyhow::anyhow!("a registry needs a kind"))?;
        ensure!(
            kind == Adapter::Bundled || self.endpoint.is_some(),
            "a registry needs an endpoint"
        );
        Ok(())
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }
}

/// The fields of `server.locked` under `registries`.
pub(crate) fn check_lock(p: &[String]) -> Result<(), String> {
    let known = match p {
        [m] => m == "registries",
        [m, name] => m == "registries" && valid_id(name),
        [m, name, field] => {
            m == "registries"
                && valid_id(name)
                && matches!(field.as_str(), "kind" | "title" | "endpoint" | "enabled")
        }
        _ => false,
    };
    known.then_some(()).ok_or_else(|| {
        "registries are locked whole, by registry or by field, such as registries.registries.lov.endpoint"
            .into()
    })
}

/// Declare `sources.registries` of the root configuration. What it says of a registry
/// belongs to the configuration, so each of these fields is locked.
pub(crate) fn declare(
    d: &mut Declared,
    registries: &BTreeMap<String, Registry>,
) -> anyhow::Result<()> {
    let mut layer = d.server_value(&REGISTRIES).cloned().unwrap_or(json!({}));
    for (name, registry) in registries {
        ensure!(
            layer["registries"][name].is_null(),
            "conflicting sources.registries.{name} and settings.server.registries"
        );
        let entry = json!(registry);
        let fields: Vec<_> = entry
            .as_object()
            .into_iter()
            .flatten()
            .map(|(field, _)| field.clone())
            .collect();
        layer["registries"][name] = entry;
        for field in fields {
            d.server_locked.push((
                REGISTRIES.name.into(),
                vec!["registries".into(), name.clone(), field],
            ));
        }
    }
    parse(&crate::settings::merge::merged(&defaults(), &layer)).map_err(anyhow::Error::msg)?;
    d.declare_server(&REGISTRIES, layer);
    Ok(())
}

/// Every registry of the server, by name, with the bundled one first.
pub fn effective(st: &AppState) -> Vec<(String, Registry)> {
    let r = crate::settings::server::resolved_kind(st, &REGISTRIES);
    let map = parse(&r.effective).unwrap_or_else(|e| {
        tracing::warn!(target: "sparkles::resources", "registry settings: {e}");
        BTreeMap::new()
    });
    ordered(map)
}

fn ordered(map: BTreeMap<String, Registry>) -> Vec<(String, Registry)> {
    let mut all: Vec<_> = map.into_iter().collect();
    all.sort_by_key(|(name, r)| (r.kind != Some(Adapter::Bundled), name.clone()));
    all
}

/// The names of the enabled registries of a data directory that no server has open, with
/// those that its configuration declares.
pub fn enabled_in(
    dir: &std::path::Path,
    declared: &BTreeMap<String, Registry>,
) -> Result<Vec<String>, String> {
    use crate::settings::merge::merged;
    let runtime = match std::fs::read(dir.join(REGISTRIES_FILE)) {
        Ok(bytes) => {
            let mut stored: Value =
                serde_json::from_slice(&bytes).map_err(|e| format!("{REGISTRIES_FILE}: {e}"))?;
            sparkles::formats::check_settings(REGISTRIES_FILE, &stored)
                .map_err(|e| format!("{REGISTRIES_FILE}: {e}"))?;
            if let Some(members) = stored.as_object_mut() {
                members.remove("format");
            }
            stored
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(format!("{REGISTRIES_FILE}: {e}")),
    };
    let all = merged(
        &merged(&defaults(), &runtime),
        &json!({ "registries": declared }),
    );
    let enabled = ordered(parse(&all)?).into_iter();
    Ok(enabled
        .filter(|(_, r)| r.is_enabled())
        .map(|(name, _)| name)
        .collect())
}

/// What the catalog's readers learn of a registry. Its address can name an internal
/// mirror, so only an administrator sees it.
pub fn describe(name: &str, r: &Registry, admin: bool) -> Value {
    let b = builtins(name);
    let mut out = json!({
        "name": name,
        "title": r.title.as_deref().unwrap_or(name),
        "kind": r.kind,
        "enabled": r.is_enabled(),
        "builtin": b.is_some(),
        "offline": r.kind == Some(Adapter::Bundled),
    });
    if admin && let Some(endpoint) = &r.endpoint {
        out["endpoint"] = endpoint.as_str().into();
        if let Some(default) = b.and_then(|b| b.endpoint) {
            out["defaultEndpoint"] = default.into();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{merge::merged, resolve_layers};

    fn resolved(layers: &[&Value], runtime: Value) -> crate::settings::Resolved {
        resolve_layers(
            &REGISTRIES,
            layers,
            Vec::new(),
            runtime,
            Providers::Unchecked,
        )
    }

    #[test]
    fn builtin_registries_take_mirrors_and_revert_to_their_address() {
        let all = parse(&defaults()).unwrap();
        assert_eq!(all.len(), BUILTIN.len());
        for b in &BUILTIN {
            assert_eq!(all[b.name].endpoint.as_deref(), b.endpoint, "{}", b.name);
            assert!(all[b.name].is_enabled());
        }
        let mirror =
            json!({"registries":{"lov":{"endpoint":"https://mirror.example/lov","enabled":false}}});
        let r = resolved(&[], mirror);
        assert!(r.status.is_ok());
        let lov = &r.effective["registries"]["lov"];
        assert_eq!(lov["endpoint"], "https://mirror.example/lov");
        assert_eq!(lov["enabled"], false);
        assert_eq!(lov["kind"], "lov");
        let r = resolved(&[], json!({"registries":{"lov":{"enabled":false}}}));
        assert_eq!(
            r.effective["registries"]["lov"]["endpoint"],
            "https://lov.linkeddata.es/dataset/api/v2"
        );
    }

    #[test]
    fn entries_are_checked() {
        for (entry, ok) in [
            (
                json!({"own":{"kind":"zenodo","endpoint":"https://zenodo.example"}}),
                true,
            ),
            (json!({"own":{"kind":"zenodo"}}), false),
            (json!({"own":{"endpoint":"https://zenodo.example"}}), false),
            (json!({"own":{"kind":"bundled"}}), false),
            (json!({"zenodo":{"kind":"lov"}}), false),
            (json!({"core":{"endpoint":"https://example.org"}}), false),
            (json!({"core":{"enabled":false}}), true),
            (json!({"lov":{"endpoint":"file:///etc/passwd"}}), false),
            (
                json!({"lov":{"endpoint":"https://u:p@example.org/"}}),
                false,
            ),
            (
                json!({"lov":{"endpoint":"https://example.org/?key=1"}}),
                false,
            ),
            (
                json!({"a b":{"kind":"lov","endpoint":"https://example.org"}}),
                false,
            ),
        ] {
            let v = merged(&defaults(), &json!({ "registries": entry }));
            assert_eq!(parse(&v).is_ok(), ok, "{entry}");
        }
    }

    #[test]
    fn configured_registries_lock_the_fields_they_declare() {
        let mut d = Declared::default();
        let own = Registry {
            kind: Some(Adapter::OboFoundry),
            endpoint: Some("https://obo.example/registry.jsonld".into()),
            ..Default::default()
        };
        let off = Registry {
            enabled: Some(false),
            ..Default::default()
        };
        let given = BTreeMap::from([("obo".to_owned(), own), ("lov".to_owned(), off)]);
        declare(&mut d, &given).unwrap();
        let locked = d.server_locked(&REGISTRIES);
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(locked.contains(&path(&["registries", "obo", "endpoint"])));
        assert!(locked.contains(&path(&["registries", "lov", "enabled"])));
        assert!(!locked.contains(&path(&["registries", "lov", "endpoint"])));
        assert!(locked.iter().all(|p| check_lock(p).is_ok()));
        // a second declaration of the same registry conflicts
        assert!(declare(&mut d, &given).is_err());
    }

    #[test]
    fn only_administrators_see_addresses() {
        let all = parse(&defaults()).unwrap();
        let shown = describe("lov", &all["lov"], false);
        assert!(shown.get("endpoint").is_none() && shown.get("defaultEndpoint").is_none());
        assert_eq!(shown["builtin"], true);
        let shown = describe("lov", &all["lov"], true);
        assert_eq!(shown["endpoint"], shown["defaultEndpoint"]);
    }
}
