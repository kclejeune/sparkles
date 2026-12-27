//! Mirrors of catalog sources (spec C30, phase 3B): `mirror.json`.
//!
//! A mirror is a dataset whose graph holds one version of a catalog resource. The graph
//! belongs to the managed owner [`crate::managed::OwnerKind::Mirror`], so only a promotion
//! writes it. The settings file names the resource and the graph and never a version: the
//! current version is the one of the newest source manifest after the commit `since`, and
//! that manifest commits together with the graph.
//!
//! ```json
//! {"format": 1, "profile": 1, "resource": "go", "graph": "http://example.org/go",
//!  "since": 7}
//! ```

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};

/// The settings file at the dataset root.
pub const FILE: &str = "mirror.json";
/// The format of [`FILE`] that this build reads and writes.
pub const FORMAT: u32 = 1;
/// The managed profile that this build enforces.
pub const PROFILE: u32 = 1;

/// What a dataset mirrors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    format: u32,
    profile: u32,
    /// The id of the catalog resource.
    pub resource: String,
    /// The IRI of the graph that holds it.
    pub graph: String,
    /// The head commit when the mirror got the empty graph. Only a promotion writes the
    /// graph after it, so a later source manifest tells what the mirror holds, also when
    /// that is an empty version. An earlier one belongs to an ordinary load.
    pub since: u64,
}

impl Settings {
    pub fn new(resource: &str, graph: &str, since: u64) -> Settings {
        Settings {
            format: FORMAT,
            profile: PROFILE,
            resource: resource.into(),
            graph: graph.into(),
            since,
        }
    }

    /// Whether these are the settings of a mirror of `resource` in `graph`.
    pub fn mirrors(&self, resource: &str, graph: &str) -> bool {
        self.resource == resource && self.graph == graph
    }

    /// Parse the settings, and refuse a format or profile this build does not know.
    pub fn from_slice(bytes: &[u8]) -> Result<Settings> {
        let bad = |e: String| Error::invalid(format!("{FILE}: {e}"));
        let raw: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| bad(e.to_string()))?;
        crate::formats::check_settings(FILE, &raw)?;
        let s: Settings = serde_json::from_value(raw).map_err(|e| bad(e.to_string()))?;
        if s.profile != PROFILE {
            return Err(bad(format!("unknown profile {}", s.profile)));
        }
        Ok(s)
    }

    pub fn to_vec(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).expect("the settings serialize")
    }
}

/// Why this build cannot enforce the settings `bytes`, if it cannot.
pub(crate) fn check_settings(bytes: &[u8], profile: u32) -> Option<String> {
    if profile != PROFILE {
        return Some(format!("{FILE} has the managed profile {profile}"));
    }
    Settings::from_slice(bytes).err().map(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::WriteOptions;
    use crate::managed::{ManagedErrorKind, OwnerEntry, OwnerKind};
    use crate::store::{ReplaceTarget, Store, StoreOptions};

    const GRAPH: &str = "urn:mirror";

    struct NoIntent;

    impl crate::guard::CommitIntent for NoIntent {
        fn persist(&self, _: u64) -> Result<()> {
            Ok(())
        }
        fn retire(&self, _: u64) -> Result<()> {
            Ok(())
        }
    }

    fn enable(store: &Store) {
        let settings = Settings::new("src", GRAPH, 0).to_vec();
        let entry = OwnerEntry::for_settings(PROFILE, vec![GRAPH.into()], &settings);
        store
            .enable_managed(OwnerKind::Mirror, entry, &settings)
            .unwrap();
    }

    fn put(store: &Store, data: &'static str, as_mirror: bool) -> Result<u64> {
        let graph = oxrdf::NamedNode::new_unchecked(GRAPH);
        let source = crate::io::Source::from_bytes(
            data.as_bytes().to_vec(),
            crate::io::RdfSyntax::from_name("ntriples").unwrap(),
            Some(graph.clone()),
        );
        let target = ReplaceTarget::Graphs(vec![Some(graph)]);
        let capability = as_mirror
            .then(|| store.managed_writer(OwnerKind::Mirror, uuid::Uuid::new_v4()))
            .transpose()?;
        store
            .replace_managed(
                target,
                &[source],
                crate::commit::CommitKind::Load,
                &WriteOptions::default(),
                &NoIntent,
                Default::default(),
                capability,
            )
            .map(|(_, receipt)| receipt.commit.seq)
    }

    #[test]
    fn only_a_promotion_writes_the_mirror_graph() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        enable(&store);
        let refused = put(&store, "<urn:a> <urn:p> <urn:b> .\n", false).unwrap_err();
        let Error::Managed(e) = refused else {
            panic!("{refused}")
        };
        assert_eq!(e.kind, ManagedErrorKind::Protected);
        assert!(e.message.contains("mirror"), "{}", e.message);
        assert_eq!(store.snapshot().len(), 0);
        let first = put(&store, "<urn:a> <urn:p> <urn:b> .\n", true).unwrap();
        // the replacement is one commit
        let second = put(&store, "<urn:a> <urn:p> <urn:c> .\n", true).unwrap();
        assert_eq!(second, first + 1);
        assert_eq!(store.snapshot().len(), 1);
    }

    #[test]
    fn a_build_that_does_not_know_the_owner_or_its_format_refuses_writes() {
        for (file, from, to) in [
            ("managed.json", "\"mirror\"", "\"reflection\""),
            (FILE, "\"format\": 1", "\"format\": 9"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
            enable(&store);
            drop(store);
            let path = dir.path().join(file);
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains(from), "{text}");
            std::fs::write(&path, text.replace(from, to)).unwrap();
            let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
            let refused = put(&store, "<urn:a> <urn:p> <urn:b> .\n", false).unwrap_err();
            let Error::Managed(e) = refused else {
                panic!("{refused}")
            };
            assert_eq!(e.kind, ManagedErrorKind::Unavailable, "{file}");
        }
    }
}
