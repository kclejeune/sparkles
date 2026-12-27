//! Where each file of a dataset stands when the dataset is replicated (spec F10 §4.6 and
//! §13.7).
//!
//! Every file kind and settings file that [`crate::formats`] registers has exactly one
//! [`Placement`] here, and so do the files that carry no version. A test fails when a new
//! file is registered without one, so a file is never copied to a follower, or left out,
//! by accident. Nothing copies a whole dataset or server directory.

use crate::formats::Scope;

/// What replication does with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Placement {
    /// Dataset content, or the history that explains it. A capture and the records after
    /// it carry it.
    Stream,
    /// A setting that a follower must share to answer like its primary. The settings
    /// endpoint sends it again after every change.
    Followed,
    /// A setting that a new replica takes from the capture it starts from. No later change
    /// reaches the replica until it is seeded again, because neither the stream nor the
    /// settings endpoint carries it. A later phase gives each one a record or adds it to
    /// the followed settings.
    Inherited,
    /// A definition or policy of the dataset that neither a capture nor the settings
    /// endpoint carries. A later phase gives each one a record or adds it to the followed
    /// settings. A backup can hold the definitions of views, and a replica that starts
    /// from one has them suspended.
    Definition,
    /// State of the whole deployment, which only a cluster authority may replicate.
    Cluster,
    /// State of this node that no other node may inherit, such as its role or its quota. A
    /// replica that starts from a backup drops the validation record that the backup holds.
    NodeOperational,
    /// State that each node builds again from the content it has.
    NodeDerived,
    /// A credential or a key. It never enters a stream or a capture.
    NodeSecret,
    /// A file that is no part of a dataset or data directory, such as a backup.
    NotDataset,
}

/// What an entry of the registry names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Subject {
    /// The `id` of a [`crate::formats::FileKind`].
    Kind(&'static str),
    /// A settings file in a dataset's directory.
    Dataset(&'static str),
    /// A settings file in the data directory.
    Server(&'static str),
    /// Every file directly inside a subdirectory of a dataset's directory.
    DatasetDir(&'static str),
}

use Placement::*;
use Subject::*;

/// The placement of every registered file.
pub const REGISTRY: &[(Subject, Placement)] = &[
    // ---- file kinds
    (Kind("dataset"), Stream),
    (Kind("index"), Stream),
    (Kind("segment-codec"), Stream),
    (Kind("vocab-index"), Stream),
    (Kind("vocab-ids"), Stream),
    (Kind("vocab-fsst"), Stream),
    (Kind("delta-vocab"), Stream),
    (Kind("wal"), Stream),
    (Kind("generation-commit"), Stream),
    (Kind("commits"), Stream),
    (Kind("annotations"), Stream),
    (Kind("source-current"), Stream),
    (Kind("source-manifest"), Stream),
    (Kind("configuration-generation"), Stream),
    (Kind("configuration-coverage"), Stream),
    (Kind("configuration-origin"), Stream),
    // a capture renders a checkpoint and never copies the log
    (Kind("control-checkpoint"), Stream),
    (Kind("control-log"), NodeOperational),
    // a physical link between two generations of one node
    (Kind("link"), NodeOperational),
    // the proof of an object in this node's cold tier
    (Kind("tier-receipt"), NodeOperational),
    (Kind("migration-state"), NodeOperational),
    (Kind("restore-swap-marker"), NodeOperational),
    // what this node's write-time validation found at each commit that it validated
    (Kind("validation-record"), NodeOperational),
    (Kind("segment-cache"), NodeDerived),
    (Kind("numeric-column"), NodeDerived),
    (Kind("patterns"), NodeDerived),
    (Kind("reifiers"), NodeDerived),
    (Kind("planner-statistics"), NodeDerived),
    (Kind("characteristic-sets"), NodeDerived),
    (Kind("changelog"), NodeDerived),
    (Kind("text"), NodeDerived),
    (Kind("vector"), NodeDerived),
    (Kind("vector-projection"), NodeDerived),
    (Kind("geo"), NodeDerived),
    (Kind("validation-typing"), NodeDerived),
    (Kind("view-state"), NodeDerived),
    (Kind("internal-circuit-state"), NodeDerived),
    (Kind("prewarm"), NodeDerived),
    (Kind("service-cache"), NodeDerived),
    // Each server fetches its own copy of the catalog's source bytes.
    (Kind("source-store"), NodeDerived),
    (Kind("derived-layer"), NodeDerived),
    (Kind("kept-classification"), NodeDerived),
    (Kind("reasoning-witnesses"), NodeDerived),
    (Kind("spill"), NodeDerived),
    (Kind("catalog"), Cluster),
    (Kind("runtime-secrets"), NodeSecret),
    (Kind("secrets-key"), NodeSecret),
    (Kind("backup-layout"), NotDataset),
    (Kind("backup-blob"), NotDataset),
    (Kind("backup-slots"), NotDataset),
    (Kind("backup-manifest"), NotDataset),
    (Kind("backup-manifest-pages"), NotDataset),
    (Kind("sparkles-backup-run"), NotDataset),
    (Kind("backup-storage"), NotDataset),
    (Kind("backup-definition"), NotDataset),
    (Kind("backup-data-keys"), NotDataset),
    (Kind("backup-recipients"), NotDataset),
    // ---- followed settings, the allowlist of the settings endpoint
    (Dataset("queries.json"), Followed),
    (Dataset("reasoning.json"), Followed),
    (Dataset("rdfs.json"), Followed),
    (Dataset("rdfs-schema.nt"), Followed),
    (Dataset("query-reasoning.json"), Followed),
    (Dataset("validation.json"), Followed),
    (Dataset("validation-shapes.ttl"), Followed),
    (Dataset("validation-schema.shex"), Followed),
    (Dataset("validation-schema.json"), Followed),
    (Dataset("text.json"), Followed),
    (Dataset("geo.json"), Followed),
    (Dataset("vector.json"), Followed),
    (DatasetDir("validation"), Followed),
    // typed fields of the settings document rather than files of it
    (Dataset("prefixes.json"), Followed),
    (Dataset("prefixes-removed.json"), Followed),
    // ---- the settings that a capture carries and the settings endpoint does not
    (Dataset("describe.json"), Inherited),
    (Dataset("aggregate-errors.json"), Inherited),
    (Dataset("mappings.json"), Inherited),
    (Dataset("algo.json"), Inherited),
    (Dataset("reasoning-imports.json"), Inherited),
    (Dataset("graphql.json"), Inherited),
    (Dataset("cypher.json"), Inherited),
    (Dataset("gate.json"), Inherited),
    (Dataset("managed.json"), Inherited),
    (Dataset("evidence.json"), Inherited),
    (Dataset("jobs.json"), Inherited),
    // later marks do not reach a replica, so a primary refuses to replicate a dataset that
    // has a marked graph
    (Dataset(crate::view_contract::graphs::FILE), Inherited),
    (Dataset(crate::mirror::FILE), Inherited),
    (Dataset(crate::store::INDEX_SETTINGS_FILE), Inherited),
    (Dataset("origin.json"), Inherited),
    // ---- the dataset's other settings
    (Dataset("branches.json"), Definition),
    (Dataset("branch.json"), Definition),
    (Dataset("assistant.json"), Definition),
    (Dataset("memory.json"), Definition),
    (Dataset("ingest.json"), Definition),
    (Dataset("asks.json"), Definition),
    (Dataset("query-suggestions.json"), Definition),
    (Dataset("review.json"), Definition),
    (Dataset("graphrag.json"), Definition),
    (Dataset("temporal.json"), Definition),
    (Dataset("paths.json"), Definition),
    (Dataset("forms.json"), Definition),
    (Dataset("backup.json"), Definition),
    (Dataset("git-sync.json"), Definition),
    (Dataset("ontology-imports.json"), Definition),
    (Dataset("ontology-classify.json"), Definition),
    (Dataset("view.json"), Definition),
    (Dataset("merge-request.json"), Definition),
    (Dataset("service-cache.json"), NodeOperational),
    (Dataset("compaction.json"), NodeOperational),
    (Dataset("quota.json"), NodeOperational),
    (Dataset("changelog.json"), NodeOperational),
    (Dataset("history.json"), NodeOperational),
    (Dataset(crate::holds::FILE), NodeOperational),
    (Dataset(super::REPLICATION_FILE), NodeOperational),
    (Dataset("restore.json"), NodeOperational),
    (Dataset("maintenance.json"), NodeOperational),
    // the changes that were made to the settings on this node
    (Dataset("settings-log.jsonl"), NodeOperational),
    (Dataset("verify.json"), NodeOperational),
    (Dataset("rename.json"), NodeOperational),
    (Dataset("graphrag/state.json"), NodeOperational),
    (Dataset("graphrag/ledger.json"), NodeOperational),
    (Dataset("validation-status.json"), NodeDerived),
    (Dataset("text.pending.json"), NodeDerived),
    (Dataset("text.snapshot.json"), NodeDerived),
    (Dataset("reasoning-generalized.json"), NodeDerived),
    // ---- the data directory
    (Server("config.json"), Cluster),
    (Server("models.json"), Cluster),
    (Server("notifications.json"), Cluster),
    (Server("watches.json"), Cluster),
    (Server("governance.json"), Cluster),
    (Server("connections.json"), Cluster),
    (Server("repositories.json"), Cluster),
    (Server("policies.json"), Cluster),
    (Server("resources.json"), Cluster),
    (Server("source-grants.json"), Cluster),
    (Server("source-state.json"), Cluster),
    (Server("delete.json"), NodeOperational),
    (Server("notifications-state.json"), NodeOperational),
    (Server("policy-state.json"), NodeOperational),
    (Server("runs.json"), NodeOperational),
    // sessions and tokens stay on their node until the cluster state can protect them
    (Server("tokens.json"), NodeSecret),
    (Server("sessions.json"), NodeSecret),
    (Server("device-grants.json"), NodeSecret),
    (Server(".key-epoch.json"), NodeSecret),
];

/// The placement of `subject`, or `None` for a file that the registry does not know. A
/// caller treats an unknown file as one that must not leave the node.
pub fn placement(subject: Subject) -> Option<Placement> {
    REGISTRY
        .iter()
        .find(|(s, _)| *s == subject)
        .map(|(_, p)| *p)
}

/// The placement of a settings file by its scope and name.
pub fn settings_placement(scope: Scope, name: &'static str) -> Option<Placement> {
    placement(match scope {
        Scope::Dataset => Dataset(name),
        Scope::Server => Server(name),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::{KINDS, SETTINGS, UNMARKED_SETTINGS};
    use std::collections::BTreeSet;

    #[test]
    fn every_registered_file_has_one_placement() {
        let mut seen = BTreeSet::new();
        for (subject, _) in REGISTRY {
            assert!(seen.insert(*subject), "{subject:?} is classified twice");
        }
        for k in KINDS {
            assert!(
                placement(Kind(k.id)).is_some(),
                "classify the kind {}",
                k.id
            );
        }
        for s in SETTINGS {
            assert!(
                settings_placement(s.scope, s.name).is_some(),
                "classify {:?} {}",
                s.scope,
                s.name
            );
        }
        for (name, _) in UNMARKED_SETTINGS {
            assert!(
                settings_placement(Scope::Dataset, name).is_some(),
                "classify {name}"
            );
        }
        // no entry outlives the kind it names
        for (subject, _) in REGISTRY {
            if let Kind(id) = subject {
                assert!(crate::formats::kind(id).is_some(), "{id} is no file kind");
            }
            if let Server(name) = subject {
                assert!(
                    SETTINGS
                        .iter()
                        .any(|s| s.scope == Scope::Server && s.name == *name),
                    "{name} is no server file"
                );
            }
        }
    }

    /// A capture carries every inherited setting, and of the other settings only followed
    /// ones, which the settings endpoint also sends.
    #[test]
    fn a_capture_carries_the_inherited_settings() {
        let carried = crate::store::BackupCapture::replication_payload;
        for (subject, placement) in REGISTRY {
            let Dataset(name) = subject else { continue };
            match placement {
                Inherited => assert!(carried(name), "a capture leaves out {name}"),
                Followed => {}
                _ => assert!(!carried(name), "a capture carries {name}"),
            }
        }
        assert_eq!(placement(Kind("validation-record")), Some(NodeOperational));
        for name in crate::guard::quality::FILES {
            assert!(!carried(name), "a capture carries {name}");
        }
    }

    #[test]
    fn secrets_and_local_state_never_travel() {
        for (subject, expected) in [
            (Dataset("replication.json"), NodeOperational),
            (Dataset("holds.json"), NodeOperational),
            (Kind("control-log"), NodeOperational),
            (Kind("source-store"), NodeDerived),
            (Dataset("mirror.json"), Inherited),
            (Server("source-grants.json"), Cluster),
            (Server("source-state.json"), Cluster),
            (Kind("runtime-secrets"), NodeSecret),
            (Kind("secrets-key"), NodeSecret),
            (Server("tokens.json"), NodeSecret),
        ] {
            assert_eq!(placement(subject), Some(expected), "{subject:?}");
        }
        assert_eq!(placement(Dataset("unheard-of.json")), None);
    }
}
