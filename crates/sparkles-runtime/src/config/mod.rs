//! Shared configuration ownership and mutation policy. Authorization and token
//! policy checks still apply to operations admitted by this layer.
pub mod deployment;
mod document;
pub mod edit;
pub mod instances;
pub mod launch;
pub mod layout;
pub mod session;
pub use document::Documents;
pub use document::{NAMED_MAPS, parse, read_value};

use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Domain {
    Server,
    Datasets,
    Settings,
    Models,
    RateLimits,
    Connections,
    Sources,
    Auth,
    Backup,
    Replication,
    Secrets,
    Tokens,
}

impl Domain {
    pub const SECTIONS: [(&'static str, Self); 10] = [
        ("server", Self::Server),
        ("datasets", Self::Datasets),
        ("settings", Self::Settings),
        ("models", Self::Models),
        ("rateLimits", Self::RateLimits),
        ("connections", Self::Connections),
        ("sources", Self::Sources),
        ("auth", Self::Auth),
        ("backup", Self::Backup),
        ("replication", Self::Replication),
    ];
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Owner {
    #[default]
    Runtime,
    Config,
}

#[derive(Clone, Debug, Default)]
pub struct Registry {
    owners: BTreeMap<Domain, Owner>,
    pub read_only: bool,
    pub lock_config: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum AuthOperation {
    Revoke,
    Session,
    DeviceLogin,
    CliLogin,
    Mint,
}

#[derive(Clone, Copy, Debug)]
pub enum Operational {
    RotateSecrets,
    Promote,
    Demote,
    Pause,
    Resume,
    Reseed,
}

#[derive(Clone, Copy, Debug)]
pub enum Operation {
    Data,
    Config(Domain),
    Operational(Operational),
    Auth(AuthOperation),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "code", rename_all = "kebab-case")]
pub enum Refusal {
    ServerReadOnly,
    LockedByConfig { scope: Domain },
    StorageReadOnly,
}

impl Refusal {
    pub fn status(self) -> axum::http::StatusCode {
        match self {
            Self::StorageReadOnly => axum::http::StatusCode::SERVICE_UNAVAILABLE,
            _ => axum::http::StatusCode::CONFLICT,
        }
    }

    pub fn storage(error: &std::io::Error) -> Option<Self> {
        (error.kind() == std::io::ErrorKind::ReadOnlyFilesystem).then_some(Self::StorageReadOnly)
    }
}

impl Registry {
    pub fn declare(&mut self, domain: Domain) {
        self.owners.insert(domain, Owner::Config);
    }
    pub fn owners(&self) -> BTreeMap<Domain, Owner> {
        Domain::SECTIONS
            .into_iter()
            .map(|(_, d)| (d, self.owner(d)))
            .collect()
    }
    pub fn owner(&self, domain: Domain) -> Owner {
        self.owners.get(&domain).copied().unwrap_or_default()
    }
    /// Runtime-owned state stays readable when frozen, including after restore.
    pub fn frozen_runtime(&self, present: impl IntoIterator<Item = Domain>) -> Vec<Domain> {
        present
            .into_iter()
            .filter(|&d| self.lock_config && self.owner(d) == Owner::Runtime)
            .collect()
    }
    pub fn check(&self, op: Operation) -> Result<(), Refusal> {
        use AuthOperation::*;
        use Operation::*;
        if matches!(op, Auth(Session | Revoke)) {
            return Ok(());
        }
        if self.read_only {
            return Err(Refusal::ServerReadOnly);
        }
        let scope = match op {
            Config(d) => d,
            Auth(Mint) => Domain::Tokens,
            _ => return Ok(()),
        };
        // C19 resolves its own field locks within the declared layer.
        if self.lock_config
            || (self.owner(scope) == Owner::Config
                && !matches!(scope, Domain::Settings | Domain::Models))
        {
            return Err(Refusal::LockedByConfig { scope });
        }
        Ok(())
    }
}

/// A scalar field's winning layer, independent of any particular CLI parser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Provenance {
    Default,
    Config(PathBuf),
    Env(String),
    Cli(String),
}

impl Serialize for Provenance {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Default => s.serialize_str("default"),
            Self::Config(p) => s.collect_str(&format_args!("config:{}", p.display())),
            Self::Env(name) => s.collect_str(&format_args!("env:{name}")),
            Self::Cli(flag) => s.collect_str(&format_args!("cli:{flag}")),
        }
    }
}

#[derive(Clone, Default)]
pub struct Inline {
    pub published: instances::Published,
    pub settings: Option<Value>,
    pub models: Option<Value>,
    pub rate_limits: Option<Value>,
    pub connections: Option<Value>,
    pub outbound: Option<crate::settings::switches::OutboundSettings>,
    pub sources: Option<std::sync::Arc<crate::resources::CatalogFile>>,
}

/// A candidate is published only inside the runtime generation transaction.
#[derive(Default)]
pub struct Candidate {
    pub registry: Option<Registry>,
    pub inline: Inline,
    pub settings: Option<PathBuf>,
    pub models: Option<PathBuf>,
    pub rate_limits: Option<PathBuf>,
    pub files: Vec<PathBuf>,
    pub pending_restart_fields: Vec<String>,
}
pub type Resolver = std::sync::Arc<dyn Fn() -> anyhow::Result<Candidate> + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_catalog_preserves_runtime_file() {
        use crate::resources::{Error, Resources};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resources.json");
        std::fs::write(&path, r#"{"format":1,"resources":[]}"#).unwrap();
        let store = Resources::at_dir(dir.path());
        let stamp = json!({"by":"admin","at":"2025-01-01T00:00:00Z"});
        let catalog = json!({"format":1,"resources":[{"id":"ontology","kind":"source","title":"Ontology","created":stamp,"modified":stamp}]});
        let declared = Resources::configured(catalog).unwrap();
        store.set_declared(Some(declared));
        assert_eq!(store.read().unwrap().resources[0].id, "ontology");
        assert_eq!(store.read_for_export().unwrap().resources.len(), 1);
        assert!(matches!(
            store.update(|_| Ok(())),
            Err(Error::Conflict("locked-by-config", _))
        ));
        store.set_declared(None);
        assert!(store.read().unwrap().resources.is_empty());
        assert!(Resources::configured(json!({"format":999})).is_err());
        assert!(Resources::configured(json!({"resources":[{"unexpected":1}]})).is_err());
    }

    #[test]
    fn mutation_matrix() {
        use AuthOperation::*;
        let mut r = Registry::default();
        r.declare(Domain::Backup);
        assert!(r.check(Operation::Config(Domain::Backup)).is_err());
        r.lock_config = true;
        assert_eq!(
            r.frozen_runtime([Domain::Backup, Domain::Tokens]),
            [Domain::Tokens]
        );
        for op in [
            Operation::Data,
            Operation::Operational(Operational::RotateSecrets),
            Operation::Operational(Operational::Reseed),
            Operation::Auth(DeviceLogin),
            Operation::Auth(CliLogin),
        ] {
            r.check(op).unwrap();
        }
        let err = r.check(Operation::Auth(Mint)).unwrap_err();
        assert_eq!(err.status(), 409);
        assert_eq!(
            serde_json::to_value(err).unwrap(),
            serde_json::json!({"code":"locked-by-config","scope":"tokens"})
        );
        r.read_only = true;
        for op in [DeviceLogin, CliLogin, Mint] {
            assert_eq!(r.check(Operation::Auth(op)), Err(Refusal::ServerReadOnly));
        }
        for op in [Session, Revoke] {
            r.check(Operation::Auth(op)).unwrap();
        }
        assert_eq!(
            Refusal::storage(&std::io::ErrorKind::ReadOnlyFilesystem.into())
                .unwrap()
                .status(),
            503
        );
    }
}

#[cfg(test)]
mod composition_tests;
