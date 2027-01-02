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

/// Dataset config carried by the dataset-config/1 extension. Existing files
/// have their own capture and validation rules, including retained history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupDisposition {
    Existing,
    Live,
    Paused,
    Exclude,
}

// Keep the public replication table independent of backup policy.
macro_rules! registry {
    ($(($subject:expr, $placement:ident $(, $backup:ident)?)),* $(,)?) => {
        /// The placement of every registered file.
        pub const REGISTRY: &[(Subject, Placement)] = &[$(($subject, $placement)),*];
        const BACKUP: &[(Subject, BackupDisposition)] = &[
            $($(($subject, BackupDisposition::$backup),)?)*
        ];
    };
}

registry! {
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
    (Dataset("queries.json"), Followed, Existing),
    (Dataset("reasoning.json"), Followed, Existing),
    (Dataset("rdfs.json"), Followed, Live),
    (Dataset("rdfs-schema.nt"), Followed, Live),
    (Dataset("query-reasoning.json"), Followed, Live),
    (Dataset("validation.json"), Followed, Existing),
    (Dataset("validation-shapes.ttl"), Followed, Existing),
    (Dataset("validation-schema.shex"), Followed, Existing),
    (Dataset("validation-schema.json"), Followed, Existing),
    (Dataset("text.json"), Followed, Existing),
    (Dataset("geo.json"), Followed, Existing),
    (Dataset("vector.json"), Followed, Existing),
    (DatasetDir("validation"), Followed),
    // typed fields of the settings document rather than files of it
    (Dataset("prefixes.json"), Followed, Existing),
    (Dataset("prefixes-removed.json"), Followed, Existing),
    // ---- the settings that a capture carries and the settings endpoint does not
    (Dataset("describe.json"), Inherited, Existing),
    (Dataset("aggregate-errors.json"), Inherited, Existing),
    (Dataset("mappings.json"), Inherited, Existing),
    (Dataset("algo.json"), Inherited, Existing),
    (Dataset("reasoning-imports.json"), Inherited, Existing),
    (Dataset("graphql.json"), Inherited, Existing),
    (Dataset("cypher.json"), Inherited, Existing),
    (Dataset("gate.json"), Inherited, Existing),
    (Dataset("managed.json"), Inherited, Existing),
    (Dataset("evidence.json"), Inherited, Existing),
    (Dataset("jobs.json"), Inherited, Existing),
    // later marks do not reach a replica, so a primary refuses to replicate a dataset that
    // has a marked graph
    (Dataset(crate::view_contract::graphs::FILE), Inherited, Existing),
    (Dataset(crate::mirror::FILE), Inherited, Existing),
    (Dataset(crate::store::INDEX_SETTINGS_FILE), Inherited, Existing),
    (Dataset("origin.json"), Inherited, Existing),
    // ---- the dataset's other settings
    (Dataset("branches.json"), Definition, Exclude),
    (Dataset("branch.json"), Definition, Exclude),
    (Dataset("assistant.json"), Definition, Live),
    (Dataset("memory.json"), Definition, Paused),
    (Dataset("ingest.json"), Definition, Live),
    (Dataset("asks.json"), Definition, Exclude),
    (Dataset("query-suggestions.json"), Definition, Exclude),
    (Dataset("review.json"), Definition, Exclude),
    (Dataset("graphrag.json"), Definition, Paused),
    (Dataset("temporal.json"), Definition, Live),
    (Dataset("paths.json"), Definition, Live),
    (Dataset("forms.json"), Definition, Live),
    (Dataset("backup.json"), Definition, Live),
    (Dataset("git-sync.json"), Definition, Paused),
    (Dataset("ontology-imports.json"), Definition, Live),
    (Dataset("ontology-classify.json"), Definition, Paused),
    (Dataset("view.json"), Definition, Existing),
    (Dataset("merge-request.json"), Definition, Exclude),
    (Dataset("service-cache.json"), NodeOperational, Exclude),
    (Dataset("compaction.json"), NodeOperational, Exclude),
    (Dataset("quota.json"), NodeOperational, Exclude),
    (Dataset("changelog.json"), NodeOperational, Exclude),
    (Dataset("history.json"), NodeOperational, Existing),
    (Dataset(crate::holds::FILE), NodeOperational, Exclude),
    (Dataset(super::REPLICATION_FILE), NodeOperational, Exclude),
    (Dataset("restore.json"), NodeOperational, Exclude),
    (Dataset("maintenance.json"), NodeOperational, Exclude),
    // the changes that were made to the settings on this node
    (Dataset("settings-log.jsonl"), NodeOperational, Exclude),
    (Dataset("verify.json"), NodeOperational, Exclude),
    (Dataset("rename.json"), NodeOperational, Exclude),
    (Dataset("graphrag/state.json"), NodeOperational, Exclude),
    (Dataset("graphrag/ledger.json"), NodeOperational, Exclude),
    (Dataset("validation-status.json"), NodeDerived, Exclude),
    (Dataset("text.pending.json"), NodeDerived, Exclude),
    (Dataset("text.snapshot.json"), NodeDerived, Exclude),
    (Dataset("reasoning-generalized.json"), NodeDerived, Exclude),
    // ---- the data directory
    (Server("config.json"), Cluster),
    (Server("models.json"), Cluster),
    (Server("notifications.json"), Cluster),
    (Server("watches.json"), Cluster),
    (Server("governance.json"), Cluster),
    (Server("connections.json"), Cluster),
    (Server("registries.json"), Cluster),
    (Server("repositories.json"), Cluster),
    (Server("policies.json"), Cluster),
    (Server("resources.json"), Cluster),
    (Server("source-grants.json"), Cluster),
    (Server("source-state.json"), Cluster),
    (Server("delete.json"), NodeOperational),
    // a follower that took its leader's offline switch would stop following it
    (Server("outbound.json"), NodeOperational),
    (Server("notifications-state.json"), NodeOperational),
    (Server("policy-state.json"), NodeOperational),
    (Server("runs.json"), NodeOperational),
    // sessions and tokens stay on their node until the cluster state can protect them
    (Server("tokens.json"), NodeSecret),
    (Server("sessions.json"), NodeSecret),
    (Server("device-grants.json"), NodeSecret),
    (Server(".key-epoch.json"), NodeSecret),
}

/// New backup settings only. Replication has its own payload contract.
pub fn dataset_configs() -> impl Iterator<Item = (&'static str, BackupDisposition)> {
    BACKUP
        .iter()
        .filter_map(|&(subject, disposition)| match (subject, disposition) {
            (Dataset(name), BackupDisposition::Live | BackupDisposition::Paused) => {
                Some((name, disposition))
            }
            _ => None,
        })
}

/// Restore policy of a dataset-config/1 file, if any.
pub fn dataset_config(path: &str) -> Option<BackupDisposition> {
    dataset_configs().find_map(|(name, policy)| (name == path).then_some(policy))
}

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
            if let Dataset(name) = subject {
                assert_eq!(
                    BACKUP.iter().filter(|(s, _)| s == subject).count(),
                    1,
                    "classify backup of {name}"
                );
            }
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
