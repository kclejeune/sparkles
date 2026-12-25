//! The Cypher settings of a dataset (spec F01 §7.6), in `<db>/cypher.json`, or in memory
//! for a dataset without a directory. They are configuration, so a change makes no
//! commit.

use oxrdf::NamedNode;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sparkles_core::error::{Error, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The file of a database directory that holds the settings.
pub const FILE: &str = "cypher.json";

/// The greatest upper bound of a variable-length pattern unless a setting lowers it or
/// the server's flag changes it.
pub const DEFAULT_MAX_PATH_LENGTH: u32 = 10;

/// What `n.p` is when a node has several values for `p` outside of a condition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MultiValued {
    /// the least value in SPARQL's order, with a notification
    #[default]
    First,
    /// the query fails
    Error,
}

impl MultiValued {
    pub fn parse(s: &str) -> Option<MultiValued> {
        match s {
            "first" => Some(MultiValued::First),
            "error" => Some(MultiValued::Error),
            _ => None,
        }
    }
}

/// Names that stand for IRIs, apart for each role a name can have.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct NameMap {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub types: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, String>,
}

impl NameMap {
    fn is_empty(&self) -> bool {
        *self == NameMap::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(skip_serializing_if = "NameMap::is_empty")]
    pub names: NameMap,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_valued: Option<MultiValued>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_path_length: Option<u32>,
}

/// Whether `namespace` can start an IRI.
pub fn check_namespace(namespace: &str) -> std::result::Result<(), String> {
    NamedNode::new(format!("{namespace}x"))
        .map(drop)
        .map_err(|e| format!("namespace '{namespace}' is not an IRI: {e}"))
}

/// Whether `tag` can be a language of the `languages` list.
pub fn check_language(tag: &str) -> std::result::Result<(), String> {
    oxrdf::Literal::new_language_tagged_literal("", tag)
        .map(drop)
        .map_err(|e| format!("'{tag}' is not a language tag: {e}"))
}

impl Settings {
    /// Refuse a value that no query could use.
    pub fn check(&self) -> Result<()> {
        let bad = |m: String| Err(Error::Invalid(m));
        if let Some(n) = &self.namespace
            && let Err(e) = check_namespace(n)
        {
            return bad(e);
        }
        for (role, map) in [
            ("labels", &self.names.labels),
            ("types", &self.names.types),
            ("keys", &self.names.keys),
        ] {
            for (name, iri) in map {
                if name.is_empty() {
                    return bad(format!("names.{role} has an empty name"));
                }
                if let Err(e) = NamedNode::new(iri.as_str()) {
                    return bad(format!("names.{role}.{name}: '{iri}' is not an IRI: {e}"));
                }
            }
        }
        for l in &self.languages {
            if let Err(e) = check_language(l) {
                return bad(format!("languages: {e}"));
            }
        }
        if self.max_path_length == Some(0) {
            return bad("maxPathLength must be at least 1".into());
        }
        Ok(())
    }
}

/// The settings of one dataset, as every request reads them.
#[derive(Debug, Default)]
pub struct Catalog {
    root: Option<PathBuf>,
    current: RwLock<Arc<Settings>>,
    broken: Option<String>,
}

impl Catalog {
    pub fn open(root: Option<&Path>) -> Result<Catalog> {
        let settings = match root.map(|r| std::fs::read(r.join(FILE))) {
            None => Settings::default(),
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Some(Err(e)) => return Err(e.into()),
            Some(Ok(bytes)) => {
                let mut v: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|e| Error::Invalid(format!("{FILE}: {e}")))?;
                // a newer format is Unsupported, a malformed one is not
                sparkles_core::formats::check_settings(FILE, &v)?;
                if let Some(o) = v.as_object_mut() {
                    o.remove("format");
                }
                let s: Settings = serde_json::from_value(v)
                    .map_err(|e| Error::Invalid(format!("{FILE}: {e}")))?;
                s.check()?;
                s
            }
        };
        Ok(Catalog {
            root: root.map(Path::to_path_buf),
            current: RwLock::new(Arc::new(settings)),
            broken: None,
        })
    }

    /// The catalog of `root`, or one that serves the defaults and refuses changes when
    /// the file cannot be read.
    pub fn open_or_broken(root: Option<&Path>) -> Catalog {
        Catalog::open(root).unwrap_or_else(|e| Catalog {
            root: root.map(Path::to_path_buf),
            current: RwLock::default(),
            broken: Some(e.to_string()),
        })
    }

    /// Why the file could not be read, if it could not.
    pub fn broken(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    pub fn get(&self) -> Arc<Settings> {
        self.current.read().clone()
    }

    /// Replace the settings.
    pub fn set(&self, settings: Settings) -> Result<()> {
        if let Some(e) = &self.broken {
            return Err(Error::Conflict(format!(
                "the Cypher settings cannot be changed until {FILE} is fixed or removed: {e}"
            )));
        }
        settings.check()?;
        let mut current = self.current.write();
        if let Some(root) = &self.root {
            let bytes = sparkles_core::formats::settings_to_vec(FILE, &settings)?;
            sparkles_core::guard::config::write_atomic(&root.join(FILE), &bytes)?;
        }
        *current = Arc::new(settings);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_reopen_and_refuse_a_newer_format() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::open(Some(dir.path())).unwrap();
        assert_eq!(*c.get(), Settings::default());
        let given = serde_json::json!({
            "namespace": "http://example.org/",
            "names": {"types": {"KNOWS": "http://xmlns.com/foaf/0.1/knows"}},
            "languages": ["en"],
            "multiValued": "error",
            "maxPathLength": 4
        });
        let s: Settings = serde_json::from_value(given.clone()).unwrap();
        // the maps without names are left out, as every setting without a value is
        assert_eq!(serde_json::to_value(&s).unwrap(), given);
        c.set(s.clone()).unwrap();
        assert_eq!(*Catalog::open(Some(dir.path())).unwrap().get(), s);

        std::fs::write(dir.path().join(FILE), r#"{"format": 99}"#).unwrap();
        assert!(matches!(
            Catalog::open(Some(dir.path())),
            Err(Error::Unsupported(_))
        ));
        let broken = Catalog::open_or_broken(Some(dir.path()));
        assert!(broken.broken().is_some());
        assert!(broken.set(Settings::default()).is_err());
    }

    #[test]
    fn unusable_values_are_refused() {
        let bad = |v: serde_json::Value| {
            serde_json::from_value::<Settings>(v).map_or(true, |s| s.check().is_err())
        };
        assert!(bad(serde_json::json!({"namespace": "not an iri"})));
        assert!(bad(serde_json::json!({"names": {"keys": {"a": "b c"}}})));
        assert!(bad(serde_json::json!({"languages": ["not a tag"]})));
        assert!(bad(serde_json::json!({"maxPathLength": 0})));
        assert!(bad(serde_json::json!({"multiValued": "list"})));
        assert!(bad(serde_json::json!({"unknown": 1})));
    }
}
