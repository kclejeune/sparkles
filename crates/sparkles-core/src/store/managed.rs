//! The store side of the managed-graph boundary (see [`crate::managed`]): loading,
//! enabling and detaching the family's registry, and admitting each candidate commit.

use super::{Snapshot, Store, sync_dir, write_atomic};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::managed::{
    Admission, GraphFence, Installed, ManagedError, ManagedErrorKind, ManagedGraphs, ManagedState,
    ManagedWrite, OwnerEntry, OwnerKind,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// The registry recorded at `root`, `None` without `managed.json`. A registry that
/// cannot be read or verified is unavailable, which refuses writes and keeps reads. So is
/// one that does not record the marks of view graphs that the directory holds.
pub(super) fn load_dir(root: &Path) -> Option<ManagedState> {
    let bytes = match std::fs::read(root.join(crate::managed::FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return check_view_marks_recorded(root, None).err().map(|e| {
                tracing::error!(target: "sparkles::store", "{}: writes are refused: {e}", root.display());
                ManagedState::Unavailable {
                    reason: e.to_string(),
                    repairable: false,
                }
            });
        }
        Err(e) => {
            return Some(ManagedState::Unavailable {
                reason: format!("{}: {e}", crate::managed::FILE),
                repairable: false,
            });
        }
    };
    // format 3, and format 4+ carrying configurationHistory, is written only once
    // configuration history is activated, so in a dataset without it the file is a
    // newer release's registry
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(format) = value.get("format").and_then(serde_json::Value::as_u64)
        && (format == 3 || (format >= 4 && value.get("configurationHistory").is_some()))
        && let Some(reader) = crate::commit::dataset_reader_requirements(root)
            .ok()
            .flatten()
            .map(|readers| readers.configuration)
        && let Err(error) = crate::formats::admit_configuration_version(
            reader,
            crate::managed::FILE,
            u32::try_from(format).unwrap_or(u32::MAX),
        )
    {
        return Some(ManagedState::Unavailable {
            reason: error.to_string(),
            repairable: false,
        });
    }
    let mut state = crate::managed::decode(&bytes, |owner| read_settings(root, owner));
    if !matches!(
        state,
        ManagedState::Unavailable {
            repairable: false,
            ..
        }
    ) && let Err(e) = check_view_marks_recorded(root, Some(&bytes))
    {
        state = ManagedState::Unavailable {
            reason: e.to_string(),
            repairable: false,
        };
    }
    // A settings mismatch can still be repaired against a verified old root. A
    // missing/corrupt anchored lineage cannot be reset through that repair path.
    let history_check = crate::managed::recorded_history(&bytes).and_then(|history| {
        if history.is_some() {
            verified_history_registry(root, &bytes)?;
        }
        Ok(())
    });
    if let Err(error) = history_check {
        state = ManagedState::Unavailable {
            reason: error.to_string(),
            repairable: false,
        };
    }
    if let ManagedState::Unavailable { reason, .. } = &state {
        tracing::error!(target: "sparkles::store", "{}: writes are refused: {reason}", root.display());
    }
    Some(state)
}

/// A coherent view of a dataset's managed-graph registry
/// ([`Store::managed_snapshot`]).
#[derive(Clone, Debug)]
pub struct ManagedSnapshot {
    pub graphs: ManagedGraphs,
    /// Each owner's settings file, as the registry records it, or as found on disk
    /// when the registry is unavailable.
    pub settings: BTreeMap<OwnerKind, Arc<[u8]>>,
    /// Why writes are refused until an owner is enabled again, when they are.
    pub unavailable: Option<String>,
}

/// What the settings of [`Store::enable_managed_when`] need from the dataset before
/// they are written.
#[derive(Clone, Copy, Debug, Default)]
pub struct ManagedRequirements {
    /// Enable the control keyspace, which raises the dataset reader to 9 first.
    pub control: bool,
    /// Raise the dataset reader to at least this one.
    pub reader: Option<u32>,
}

/// Retains the one actual admission state through guards, bulk builds and queues.
pub(super) struct AdmittedManaged {
    pub(super) configuration: crate::history::ConfigurationBinding,
    state: Option<Arc<ManagedState>>,
}

impl AdmittedManaged {
    pub(super) fn admit_ids(
        &self,
        snap: &Snapshot,
        graphs: impl Iterator<Item = Id>,
        capability: Option<&ManagedWrite>,
    ) -> Result<()> {
        Store::admit_managed_ids_at(self.state.as_ref(), snap, graphs, capability)
    }

    pub(super) fn fence(&self) -> Result<Option<GraphFence>> {
        Ok(Admission::start(self.state.as_ref(), None)?.map(|a| a.installed().iris()))
    }
}

impl Store {
    /// Raise the dataset's `minimumReader` to at least `reader` durably, before the
    /// first file that reader needs is written. A store without a directory does
    /// nothing. Through the main store of the dataset.
    pub fn require_dataset_reader(&self, reader: u32) -> Result<()> {
        if reader > crate::commit::DATASET_READER {
            return Err(Error::invalid(format!(
                "reader {reader} is above what Sparkles {} reads",
                crate::formats::SPARKLES_VERSION
            )));
        }
        match self.managed_root() {
            Some(root) if reader >= crate::jobs::DELIVERY_READER => {
                crate::commit::require_reader_with_history(
                    &root,
                    reader,
                    self.configuration_activated(),
                )
            }
            Some(root) => crate::commit::require_reader(&root, reader),
            None => Ok(()),
        }
    }

    fn managed_state(&self) -> Option<Arc<ManagedState>> {
        self.family.managed.load_full()
    }

    /// The running registry state, shared and not copied, for controlled readers.
    pub(crate) fn managed_state_shared(&self) -> Option<Arc<ManagedState>> {
        self.managed_state()
    }

    /// Whether this store's family has activated configuration history, which
    /// selects the newer versions of the files it writes from now on (see
    /// [`super::managed_history::activated`]).
    pub(crate) fn configuration_activated(&self) -> bool {
        super::managed_history::activated(
            self.managed_state().as_deref(),
            self.managed_root().as_deref(),
        )
    }

    pub(super) fn same_managed_state(&self, captured: &Option<Arc<ManagedState>>) -> bool {
        match (self.managed_state(), captured) {
            (None, None) => true,
            (Some(current), Some(captured)) => Arc::ptr_eq(&current, captured),
            _ => false,
        }
    }

    /// Whether `capability` still matches this dataset's currently installed managed-graph
    /// registry (the same pointer identity checked by write admission at commit time).
    pub fn managed_writer_current(&self, capability: &ManagedWrite) -> bool {
        self.managed_state()
            .is_some_and(|current| Arc::ptr_eq(&current, &capability.state))
    }

    /// The managed graphs of this store's dataset, `None` when no owner manages any.
    /// Fails with `managed-unavailable` when the registry cannot be enforced.
    pub fn managed_graphs(&self) -> Result<Option<ManagedGraphs>> {
        match self.managed_state().as_deref() {
            None => Ok(None),
            Some(ManagedState::Installed(i)) => Ok(Some(i.graphs.clone())),
            Some(ManagedState::Unavailable { reason, .. }) => Err(ManagedError::error(
                ManagedErrorKind::Unavailable,
                reason.clone(),
            )),
        }
    }

    /// The capability for one typed operation of `owner` to change its managed graphs
    /// through [`WriteTxn::set_managed`](super::WriteTxn::set_managed). It is valid for
    /// this dataset's registry as it is now, and is refused once the registry changes.
    ///
    /// In library mode this guards against accidental writes, not against a hostile
    /// embedder: any code in the process can call it.
    pub fn managed_writer(&self, owner: OwnerKind, operation: uuid::Uuid) -> Result<ManagedWrite> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        let Some(state) = self.managed_state() else {
            return Err(not_enabled(owner));
        };
        match &*state {
            ManagedState::Unavailable { reason, .. } => {
                return Err(ManagedError::error(
                    ManagedErrorKind::Unavailable,
                    format!("the managed-graph registry cannot be enforced: {reason}"),
                ));
            }
            ManagedState::Installed(i) if !i.graphs.owners.contains_key(&owner) => {
                return Err(not_enabled(owner));
            }
            ManagedState::Installed(_) => {}
        }
        Ok(ManagedWrite {
            owner,
            operation,
            state,
        })
    }

    /// Hand the graphs of `entry` to `owner`, whose settings are `settings`, replacing
    /// the owner's previous entry. Through the dataset's main store, under its writer
    /// lock, in this order: the dataset reader rises to 6 durably, the owner's settings
    /// file is replaced durably, `managed.json` is replaced durably, which is the commit
    /// point, and the registry is installed for main and every branch. A crash before
    /// `managed.json` is replaced leaves the previous registry, or, when the owner's
    /// settings changed, a registry whose digest does not match, which refuses writes
    /// until the owner is enabled again. An in-memory store keeps the registry in memory.
    ///
    /// Returns the installed registry. When this returns, every commit of the dataset
    /// that has not yet published is admitted against it: it waits for every writer of
    /// the dataset and its branches that entered before the new registry was installed,
    /// so a thread that holds one of their write transactions must not call it. Those
    /// writers can still take nested family operations while it waits. A change that fails or unwinds after its
    /// first file is written leaves every write refused until the owner is enabled
    /// again.
    pub fn enable_managed(
        &self,
        owner: OwnerKind,
        entry: OwnerEntry,
        settings: &[u8],
    ) -> Result<ManagedGraphs> {
        self.enable_managed_checked(
            owner,
            entry,
            settings,
            None,
            &crate::guard::WriteOptions::default(),
            ManagedRequirements::default(),
            || Ok(()),
        )
    }

    /// [`enable_managed`](Self::enable_managed) only while the registry's revision is
    /// still `expected`, which is 0 when no registry is installed. Under the writer lock
    /// of main, any other revision refuses with a conflict and writes nothing, so a
    /// caller that derived `entry` from the registry it read cannot overwrite a change
    /// made since.
    pub fn enable_managed_at(
        &self,
        owner: OwnerKind,
        entry: OwnerEntry,
        settings: &[u8],
        expected: u64,
    ) -> Result<ManagedGraphs> {
        self.enable_managed_checked(
            owner,
            entry,
            settings,
            Some(expected),
            &crate::guard::WriteOptions::default(),
            ManagedRequirements::default(),
            || Ok(()),
        )
    }

    /// [`enable_managed_at`](Self::enable_managed_at) only while `admit` allows it. The
    /// check runs under the writer lock of main after every pending commit of main is
    /// durable, and the lock is kept until the registry is installed, so no commit of
    /// main can change what `admit` read. `requires` is met once the change is admitted and
    /// before the first settings file is written, so a refusal by the revision or by
    /// `admit` leaves the dataset's format and its control keyspace as they were.
    /// `admit` must not take a writer of the dataset.
    pub fn enable_managed_when(
        &self,
        owner: OwnerKind,
        entry: OwnerEntry,
        settings: &[u8],
        expected: u64,
        requires: ManagedRequirements,
        admit: impl FnOnce() -> Result<()>,
    ) -> Result<ManagedGraphs> {
        self.enable_managed_checked(
            owner,
            entry,
            settings,
            Some(expected),
            &crate::guard::WriteOptions::default(),
            requires,
            admit,
        )
    }

    /// [`enable_managed_at`](Self::enable_managed_at) honoring the cancellation flag and
    /// deadline of `options` while waiting for the writer lock and before the first
    /// durable registry mutation. Once the registry is published, the family barrier
    /// still runs to completion so every previously admitted writer finishes.
    pub fn enable_managed_at_with(
        &self,
        owner: OwnerKind,
        entry: OwnerEntry,
        settings: &[u8],
        expected: u64,
        options: &crate::guard::WriteOptions,
    ) -> Result<ManagedGraphs> {
        self.enable_managed_checked(
            owner,
            entry,
            settings,
            Some(expected),
            options,
            ManagedRequirements::default(),
            || Ok(()),
        )
    }

    /// Monotonic counter incremented on every managed-graph registry publication or
    /// availability transition for this store's family, including same-commit changes.
    pub fn managed_generation(&self) -> u64 {
        self.family.managed_generation()
    }

    /// The installed registry revision, or zero before its first publication.
    /// Reads one in-memory snapshot and never takes a dataset writer.
    pub fn managed_revision(&self) -> Result<u64> {
        match self.managed_state().as_deref() {
            None => Ok(0),
            Some(ManagedState::Installed(i)) => Ok(i.graphs.revision),
            Some(ManagedState::Unavailable { reason, .. }) => Err(ManagedError::error(
                ManagedErrorKind::Unavailable,
                reason.clone(),
            )),
        }
    }

    /// The graphs that a view without `declassify` wrote and nobody declassified since,
    /// for this store's dataset (see [`crate::view_contract::graphs`]). It reads one
    /// in-memory snapshot. When the registry cannot be enforced, the marks come from the
    /// file on disk, which must be the one that `managed.json` records. A recorded file
    /// that is missing or does not match is an error, so that a caller refuses the read.
    pub fn undeclassified_view_graphs(&self) -> Result<Arc<[Box<str>]>> {
        match self.managed_state().as_deref() {
            None => Ok(Arc::default()),
            Some(ManagedState::Installed(i)) => Ok(i.view_marks()),
            Some(ManagedState::Unavailable { reason, .. }) => match self.managed_root() {
                Some(root) => recorded_view_marks(&root).map_err(|e| {
                    ManagedError::error(ManagedErrorKind::Unavailable, format!("{reason}; {e}"))
                }),
                None => Err(ManagedError::error(
                    ManagedErrorKind::Unavailable,
                    reason.clone(),
                )),
            },
        }
    }

    /// Whether the settings file of `owner` on disk holds `bytes`. It can differ from the
    /// recorded settings after an interrupted change. A file that is missing, too large or
    /// unreadable does not hold them.
    pub(crate) fn managed_settings_on_disk_are(&self, owner: OwnerKind, bytes: &[u8]) -> bool {
        self.managed_root().is_some_and(
            |root| matches!(read_settings(&root, owner), Ok(Some(disk)) if disk == bytes),
        )
    }

    /// The vocabulary keys of the graphs whose content belongs to one branch: the run
    /// records of gated merges (spec C31) and the output graphs of views, which each
    /// branch's own view maintains. Merges and replays leave them out on both sides.
    pub(super) fn branch_local_graphs(&self) -> rustc_hash::FxHashSet<Box<[u8]>> {
        let mut out = rustc_hash::FxHashSet::default();
        out.insert(crate::id::iri_key(crate::guard::RUNS_GRAPH).into());
        if let Some(ManagedState::Installed(i)) = self.managed_state().as_deref()
            && let Some(views) = i.graphs.owners.get(&OwnerKind::Views)
        {
            out.extend(views.graphs.iter().map(|g| crate::id::iri_key(g).into()));
        }
        out
    }

    /// The bytes of `owner`'s settings file as the installed registry records them,
    /// `None` when the owner is not enabled. Fails with `managed-unavailable` when the
    /// registry cannot be enforced.
    pub fn managed_settings(&self, owner: OwnerKind) -> Result<Option<Arc<[u8]>>> {
        match self.managed_state().as_deref() {
            None => Ok(None),
            Some(ManagedState::Installed(i)) => Ok(i.settings.get(&owner).cloned()),
            Some(ManagedState::Unavailable { reason, .. }) => Err(ManagedError::error(
                ManagedErrorKind::Unavailable,
                reason.clone(),
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn enable_managed_checked(
        &self,
        owner: OwnerKind,
        entry: OwnerEntry,
        settings: &[u8],
        expected: Option<u64>,
        options: &crate::guard::WriteOptions,
        requires: ManagedRequirements,
        admit: impl FnOnce() -> Result<()>,
    ) -> Result<ManagedGraphs> {
        options.check()?;
        if !owner.supports_profile(entry.profile) {
            return Err(ManagedError::error(
                ManagedErrorKind::UnsupportedProfile,
                format!(
                    "{owner} profile {} is not supported by Sparkles {}",
                    entry.profile,
                    crate::formats::SPARKLES_VERSION
                ),
            ));
        }
        if let Some(why) = entry.reserved() {
            return Err(ManagedError::error(
                ManagedErrorKind::UnsupportedProfile,
                why,
            ));
        }
        if let Some(why) = owner.check_settings(settings, entry.profile) {
            return Err(ManagedError::error(
                ManagedErrorKind::UnsupportedProfile,
                why,
            ));
        }
        crate::managed::check_graphs(&entry.graphs)?;
        if settings.len() > crate::managed::MAX_SETTINGS_BYTES {
            return Err(Error::invalid(format!(
                "{} is larger than {} bytes",
                owner.settings_file(),
                crate::managed::MAX_SETTINGS_BYTES
            )));
        }
        if crate::managed::settings_digest(settings) != entry.settings_digest {
            return Err(Error::invalid(format!(
                "settingsDigest does not match the {} bytes",
                owner.settings_file()
            )));
        }
        self.change_managed(options, requires, |current| {
            let revision = current.map_or(0, |i| i.graphs.revision);
            if let Some(expected) = expected
                && expected != revision
            {
                return Err(Error::Conflict(format!(
                    "the managed-graph registry is at revision {revision}, not {expected}; read it again"
                )));
            }
            admit()?;
            let mut graphs = current.map_or_else(
                || ManagedGraphs {
                    revision: 0,
                    owners: BTreeMap::new(),
                },
                |i| i.graphs.clone(),
            );
            let mut files = current.map(|i| i.settings.clone()).unwrap_or_default();
            graphs.revision = graphs.revision.checked_add(1)
                .ok_or_else(|| Error::invalid("managed registry revision overflow"))?;
            // A graph that stays protected keeps its nonce; one that becomes protected
            // gets a new random one, which nobody could have known before. Dedicated
            // evidence projection outputs are recorded in `entry.projection_only`
            // (writing `managed.json` format 4) rather than encoding role bits in the
            // UUID, so upgrading a legacy pre-format-4 dedicated output that holds no
            // genuinely published `ev:Operation` history anywhere in the family
            // preserves its existing protection nonce for active resolution maps and
            // same-version rival drift guards. Promoting a projection-only output into
            // a record role without detaching drops it from `projection_only` and
            // rotates its nonce so previously projected lookalikes cannot authenticate
            // as published records, while a record-role graph moved into `projections`
            // without detaching stays out of `projection_only` and keeps its nonce so
            // its record history remains protected and discoverable for replay.
            let new_roles = if owner == OwnerKind::Evidence {
                evidence_graph_roles(settings)
            } else {
                EvidenceGraphRoles::default()
            };
            let previous = graphs.owners.get(&owner);
            let prev_roles = if owner == OwnerKind::Evidence {
                current
                    .and_then(|i| i.settings.get(&OwnerKind::Evidence))
                    .filter(|b| {
                        previous
                            .is_some_and(|p| crate::managed::settings_digest(b) == p.settings_digest)
                    })
                    .map(|b| evidence_graph_roles(b))
                    .unwrap_or_default()
            } else {
                EvidenceGraphRoles::default()
            };
            let mut entry = entry;
            let mut protections = BTreeMap::new();
            let mut projection_only = std::collections::BTreeSet::new();
            for g in &entry.graphs {
                let is_projection =
                    owner == OwnerKind::Evidence && new_roles.projection_only.contains(g);
                let kept = previous
                    .filter(|p| p.graphs.contains(g))
                    .and_then(|p| p.protections.get(g).copied());
                let was_projection_only = previous
                    .is_some_and(|p| p.graphs.contains(g) && p.projection_only.contains(g));
                let (nonce, mark_projection_only) = match kept {
                    Some(_) if !is_projection && was_projection_only => {
                        (uuid::Uuid::new_v4(), false)
                    }
                    Some(prev) if is_projection && was_projection_only => (prev, true),
                    Some(prev)
                        if owner == OwnerKind::Evidence
                            && is_projection
                            && !was_projection_only
                            && prev_roles.projection_only.contains(g) =>
                    {
                        let mark = !self.output_has_published_operation_in_family(
                            g,
                            prev,
                        );
                        (prev, mark)
                    }
                    Some(prev)
                        if owner == OwnerKind::Evidence
                            && !is_projection
                            && !was_projection_only
                            && prev_roles.projection_only.contains(g)
                            && !self.output_has_published_operation_in_family(
                                g,
                                prev,
                                ) =>
                    {
                        (uuid::Uuid::new_v4(), false)
                    }
                    Some(prev) => (prev, false),
                    None => (uuid::Uuid::new_v4(), is_projection),
                };
                protections.insert(g.clone(), nonce);
                if mark_projection_only {
                    projection_only.insert(g.clone());
                }
            }
            entry.protections = protections;
            entry.projection_only = projection_only;
            graphs.owners.insert(owner, entry);
            files.insert(owner, Arc::from(settings));
            Ok((Installed::new(graphs, files)?, Some(owner)))
        })
    }

    /// Stop managing `graph`, which `owner` manages, so that ordinary writes can change
    /// it again. The owner keeps its other graphs and its settings. Dependent outputs
    /// are the owner's to mark unavailable.
    pub fn detach_managed(&self, owner: OwnerKind, graph: &str) -> Result<ManagedGraphs> {
        self.detach_managed_checked(owner, graph, None)
    }

    /// [`detach_managed`](Self::detach_managed) only while the registry's revision is
    /// still `expected`. Any other revision refuses with a conflict and writes nothing,
    /// so a caller that checked the registry it read cannot detach under a newer one.
    pub fn detach_managed_at(
        &self,
        owner: OwnerKind,
        graph: &str,
        expected: u64,
    ) -> Result<ManagedGraphs> {
        self.detach_managed_checked(owner, graph, Some(expected))
    }

    /// One coherent view of the dataset's registry: its graphs and the owner settings
    /// files it records, from a single load. `None` without a registry. A registry
    /// that enabling an owner again repairs, such as one whose owner settings file does
    /// not match its digest or one whose change did not complete, is returned as
    /// `managed.json` records it, or empty at revision 0 when there is no such file,
    /// with the settings files on disk and [`ManagedSnapshot::unavailable`] set. Such a
    /// registry of a store without a directory, as an in-memory clone can inherit,
    /// fails with `managed-unavailable`. Any other registry that cannot
    /// be enforced fails with `managed-unavailable`.
    pub fn managed_snapshot(&self) -> Result<Option<ManagedSnapshot>> {
        let Some(state) = self.managed_state() else {
            return Ok(None);
        };
        match &*state {
            ManagedState::Installed(i) => Ok(Some(ManagedSnapshot {
                graphs: i.graphs.clone(),
                settings: i.settings.clone(),
                unavailable: None,
            })),
            ManagedState::Unavailable {
                reason,
                repairable: true,
            } => {
                // What `managed.json` records, or no registry at all when a first
                // enablement stopped before writing it: the same state that enabling
                // the owner again starts from.
                // A store without a directory, such as an in-memory clone of a
                // dataset whose change did not complete, has no recorded registry to
                // repair from, so it is not repaired from nothing.
                let Some(root) = self.managed_root() else {
                    return Err(rootless_repair(reason));
                };
                let recorded = recorded_entries(&root).map_err(|e| {
                    ManagedError::error(
                        ManagedErrorKind::Unavailable,
                        format!("{reason}; {}: {e}", crate::managed::FILE),
                    )
                })?;
                let (graphs, settings) = match recorded {
                    Some(i) => (i.graphs, i.settings),
                    None => (
                        ManagedGraphs {
                            revision: 0,
                            owners: BTreeMap::new(),
                        },
                        BTreeMap::new(),
                    ),
                };
                Ok(Some(ManagedSnapshot {
                    graphs,
                    settings,
                    unavailable: Some(reason.clone()),
                }))
            }
            ManagedState::Unavailable { reason, .. } => Err(ManagedError::error(
                ManagedErrorKind::Unavailable,
                reason.clone(),
            )),
        }
    }

    fn detach_managed_checked(
        &self,
        owner: OwnerKind,
        graph: &str,
        expected: Option<u64>,
    ) -> Result<ManagedGraphs> {
        let options = crate::guard::WriteOptions::default();
        self.change_managed(&options, ManagedRequirements::default(), |current| {
            let Some(current) = current else {
                return Err(not_enabled(owner));
            };
            if let Some(expected) = expected
                && expected != current.graphs.revision
            {
                return Err(Error::Conflict(format!(
                    "the managed-graph registry is at revision {}, not {expected}; read it again",
                    current.graphs.revision
                )));
            }
            let mut graphs = current.graphs.clone();
            let Some(entry) = graphs.owners.get_mut(&owner) else {
                return Err(not_enabled(owner));
            };
            let Some(at) = entry.graphs.iter().position(|g| g == graph) else {
                return Err(Error::NotFound(format!(
                    "graph <{graph}> is not managed by {owner}"
                )));
            };
            // A legacy record-role detach also upgrades dedicated outputs
            // whose current protection has no record history in the family.
            if owner == OwnerKind::Evidence
                && let Some(settings_bytes) = current.settings.get(&OwnerKind::Evidence)
                && crate::managed::settings_digest(settings_bytes) == entry.settings_digest
            {
                let roles = evidence_graph_roles(settings_bytes);
                if roles.record_roles.contains(graph) {
                    let candidates: Vec<(String, uuid::Uuid)> = roles
                        .projection_only
                        .iter()
                        .filter(|out| {
                            out.as_str() != graph && !entry.projection_only.contains(out.as_str())
                        })
                        .filter_map(|out| {
                            let &nonce = entry.protections.get(out)?;
                            Some((out.clone(), nonce))
                        })
                        .collect();
                    for (out, out_nonce) in candidates {
                        if !self.output_has_published_operation_in_family(&out, out_nonce) {
                            entry.projection_only.insert(out);
                        }
                    }
                }
            }
            entry.graphs.remove(at);
            // Protecting the graph again chooses a new nonce, so a record written while
            // it is detached never carries the nonce of a protection.
            entry.protections.remove(graph);
            entry.projection_only.remove(graph);
            graphs.revision = graphs
                .revision
                .checked_add(1)
                .ok_or_else(|| Error::invalid("managed registry revision overflow"))?;
            Ok((Installed::new(graphs, current.settings.clone())?, None))
        })
    }

    /// Replace the registry with what `change` makes of the installed one, writing the
    /// owner settings file of the owner it names first.
    fn change_managed(
        &self,
        options: &crate::guard::WriteOptions,
        requires: ManagedRequirements,
        change: impl FnOnce(Option<&Installed>) -> Result<(Installed, Option<OwnerKind>)>,
    ) -> Result<ManagedGraphs> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        if self.is_branch() {
            return Err(crate::branch::invalid_branch(
                "managed graphs are changed through the dataset's main store",
            ));
        }
        options.check()?;
        let _managed_change =
            super::branching::controlled_lock(&self.family.managed_change, options)?;
        let mut w = self.lock_writer(options)?;
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        options.check()?;
        let current = self.managed_state();
        let installed = match current.as_deref() {
            None => None,
            Some(ManagedState::Installed(i)) => Some(i),
            Some(ManagedState::Unavailable {
                repairable: true, ..
            }) => {
                // A settings file that does not match: the owner's entry is written
                // again from the files on disk, which this build reads.
                None
            }
            Some(ManagedState::Unavailable { reason, .. }) => {
                return Err(ManagedError::error(
                    ManagedErrorKind::Unavailable,
                    format!("the managed-graph registry cannot be changed by this build: {reason}"),
                ));
            }
        };
        let repaired;
        let installed = match (installed, current.as_deref(), &self.root) {
            (None, Some(ManagedState::Unavailable { .. }), Some(root)) => {
                let registry = read_optional(&root.join(crate::managed::FILE))?;
                check_view_marks_recorded(root, registry.as_deref())?;
                repaired = recorded_entries(root)?;
                repaired.as_ref()
            }
            // Repairing without the recorded files could drop protected graphs.
            (None, Some(ManagedState::Unavailable { reason, .. }), None) => {
                return Err(rootless_repair(reason));
            }
            (i, _, _) => i,
        };
        let (mut next, written) = change(installed)?;
        for (owner, entry) in &next.graphs.owners {
            let matches = next
                .settings
                .get(owner)
                .is_some_and(|b| crate::managed::settings_digest(b) == entry.settings_digest);
            if !matches {
                return Err(ManagedError::error(
                    ManagedErrorKind::Unavailable,
                    format!(
                        "{} does not match its recorded digest; enable {owner} again with its settings",
                        owner.settings_file()
                    ),
                ));
            }
        }
        let previous_history = installed.and_then(|i| i.configuration_history.as_ref());
        let preparation = previous_history
            .map(|_| super::managed_history::administrative_preparation())
            .transpose()?;
        let mut prepared_history = match (previous_history, preparation.as_ref()) {
            (Some(history), Some(preparation)) => {
                let ordinal = if let Some(root) = &self.root {
                    let current = super::managed_history::resolve(
                        root,
                        self.owner_dataset_id(),
                        history,
                        history.identity(self.owner_dataset_id()),
                        preparation,
                    )?;
                    current.value.ordinal
                } else {
                    installed
                        .and_then(|i| i.history_memory.as_ref())
                        .filter(|memory| {
                            memory.prepared.identity == history.identity(self.owner_dataset_id())
                        })
                        .ok_or_else(|| {
                            super::managed_history::unavailable(
                                "in-memory configuration lineage missing",
                            )
                        })?
                        .prepared
                        .document
                        .value
                        .ordinal
                };
                let prepared = super::managed_history::prepare(
                    self.owner_dataset_id(),
                    history.lineage_id,
                    ordinal
                        .checked_add(1)
                        .ok_or_else(|| Error::invalid("configuration ordinal overflow"))?,
                    Some(history.current_generation),
                    &next,
                    preparation,
                )?;
                next.configuration_history = Some(super::managed_history::Root {
                    current_generation: prepared.identity.generation,
                    ..history.clone()
                });
                Some(prepared)
            }
            _ => None,
        };
        if self.root.is_none()
            && let Some(prepared) = prepared_history.take()
        {
            let previous = installed
                .and_then(|i| i.history_memory.as_ref())
                .ok_or_else(|| {
                    super::managed_history::unavailable("in-memory configuration lineage missing")
                })?
                .clone();
            let old_size = previous.retained();
            let memory = super::managed_history::MemoryHistory::next(prepared, previous)?;
            let snapshot = self.snapshot();
            let data = snapshot
                .generation
                .disk_bytes()
                .checked_add(super::delta_bytes(&snapshot.delta))
                .and_then(|n| n.checked_add(snapshot.generation.dvocab.with(|v| v.bytes()) as u64))
                .and_then(|n| n.checked_add(memory.retained() - old_size))
                .ok_or_else(|| Error::invalid("configuration memory size overflow"))?;
            self.check_memory(data)?;
            next.history_memory = Some(memory);
        }
        options.check()?;
        // The change is admitted, so what its settings need becomes durable before them.
        // A crash in between leaves requirements that the next change finds met.
        if requires.control {
            self.enable_control_locked(&mut w)?;
        }
        if let Some(reader) = requires.reader {
            self.require_dataset_reader(reader)?;
        }
        // From the first registry file written until the new registry is installed,
        // the files may no longer match the installed registry. An error or unwind
        // in between leaves the family refusing every write, so that no ordinary
        // write lands under a registry that may already be the old one on disk.
        let mut fence = UncertainRegistry {
            family: &self.family,
            armed: false,
        };
        if let Some(root) = &self.root {
            let _quota_invalidation = RegistryQuota(&self.quota);
            // 1. the reader that enforces the registry, before anything relies on it
            crate::commit::require_reader(
                root,
                if previous_history.is_some() {
                    super::managed_history::READER
                } else {
                    crate::managed::READER
                },
            )?;
            self.failpoint("managed-reader-raised");
            let _history_reservation = if let (Some(prepared), Some(preparation)) =
                (prepared_history.as_ref(), preparation.as_ref())
            {
                let additional = (prepared.bytes.value.len() as u64)
                    .checked_add(next.settings.values().map(|b| b.len() as u64).sum::<u64>())
                    .and_then(|n| {
                        n.checked_add((prepared.bytes.value.len() as u64).saturating_mul(2))
                    })
                    .ok_or_else(|| Error::invalid("configuration disk size overflow"))?;
                let reservation = self.quota.reserve(additional);
                let volume = self.reserve_disk(additional)?;
                self.quota.check_commit(self.quota.unwritten())?;
                self.quota.invalidate();
                let persisted = super::managed_history::persist(root, prepared, preparation);
                self.quota.invalidate();
                persisted?;
                self.failpoint("managed-history-written");
                Some((reservation, volume))
            } else {
                None
            };
            fence.armed = true;
            // 2. the owner's settings, which the registry's digest names
            if next.configuration_history.is_some() {
                // A verified historical root can repair interrupted settings. Write
                // every owner from that complete candidate, not an old digest paired
                // with another owner's damaged mutable file.
                for (owner, bytes) in &next.settings {
                    write_atomic(&root.join(owner.settings_file()), bytes)?;
                    sync_dir(root)?;
                }
            } else if let Some(owner) = written {
                let bytes = &next.settings[&owner];
                write_atomic(&root.join(owner.settings_file()), bytes)?;
                sync_dir(root)?;
            }
            self.failpoint("managed-settings-written");
            // 3. the commit point
            let _root_bytes = preparation
                .as_ref()
                .map(|preparation| {
                    let bytes = prepared_history
                        .as_ref()
                        .map_or(0, |p| p.bytes.value.len() as u64);
                    preparation.reserve(bytes.saturating_mul(2).saturating_add(4096))
                })
                .transpose()?;
            write_atomic(&root.join(crate::managed::FILE), &next.file_bytes())?;
            sync_dir(root)?;
            self.quota.invalidate();
            self.failpoint("managed-published");
        }
        let graphs = next.graphs.clone();
        // 4. main and every branch admit against the new registry from here on
        self.family
            .store_managed(Some(Arc::new(ManagedState::Installed(next))));
        fence.armed = false;
        drop(w);
        self.managed_barrier()?;
        Ok(graphs)
    }

    /// Wait until every writer of the family that may have been admitted against the
    /// previous registry has published or refused. Each writer holds a family permit
    /// from before it takes its writer lock until its commit is durably published or
    /// refused, including a pending group commit whose submitter has gone and a writer
    /// of a branch that was deleted or retired while a handle to it is retained. The
    /// registry is installed before the gate starts a new cohort, so a permit of the
    /// new cohort admits against it, and the wait covers exactly the permits entered
    /// before. New permits are not held back, so a waited-for writer can still take
    /// nested family permits. While it waits, the pending group publications of each
    /// live member are driven when that member's writer is free. A thread that holds a
    /// write transaction of the family must not enable or detach managed graphs.
    fn managed_barrier(&self) -> Result<()> {
        let o = crate::guard::WriteOptions::default();
        let set = self.branch_set();
        self.family.gate.wait_for_cohorts_before(&o, || {
            self.failpoint("managed-barrier-waiting");
            let mut members: Vec<Arc<Store>> = Vec::new();
            if let Some(set) = &set {
                members.extend(set.stores.lock().values().cloned());
                members.extend(
                    set.openings
                        .lock()
                        .values()
                        .filter_map(|o| o.store.upgrade()),
                );
            }
            let drive = |m: &Store| {
                if let Some(mut w) = m.try_lock_writer_mutex() {
                    m.drain_group(&mut w, None).ok();
                }
            };
            drive(self);
            for m in &members {
                drive(m);
            }
            // Members are released after their writers, outside any lock.
            drop(members);
            Ok(())
        })
    }

    /// Admit a candidate commit's changes, as WAL records, against the registry: a
    /// managed graph changes only with its owner's capability. Built-in graphs
    /// remain protected even without a dataset registry.
    pub(super) fn admit_managed_commit(
        &self,
        snap: &Snapshot,
        log: &[(u8, [Id; 4])],
        bulk: impl Iterator<Item = Id>,
        managed: Option<&ManagedWrite>,
    ) -> Result<AdmittedManaged> {
        // Both graph checks and the returned reference use this one actual state.
        // Configure may install a later state while guard callbacks run; it cannot
        // replace the reference that admitted this publication.
        let admitted = self.capture_managed_admission(managed)?;
        admitted.admit_ids(snap, log.iter().map(|(_, q)| q[3]), managed)?;
        admitted.admit_ids(snap, bulk, None)?;
        Ok(admitted)
    }

    /// The replay preview checks a log before its guard without publishing a
    /// transaction. Real commits retain their admitted state through publication.
    pub(super) fn admit_managed_log(
        &self,
        snapshot: &Snapshot,
        log: &[(u8, [Id; 4])],
        managed: Option<&ManagedWrite>,
    ) -> Result<()> {
        self.admit_managed_commit(snapshot, log, std::iter::empty(), managed)
            .map(|_| ())
    }

    pub(super) fn capture_managed_admission(
        &self,
        capability: Option<&ManagedWrite>,
    ) -> Result<AdmittedManaged> {
        let state = self.family.managed.load_full();
        Admission::start(state.as_ref(), capability)?;
        let configuration = match state.as_deref() {
            Some(ManagedState::Installed(i)) => i.configuration_history.as_ref().map_or(
                crate::history::ConfigurationBinding::LegacyUnbound,
                |history| {
                    super::managed_history::binding(history.identity(self.owner_dataset_id()))
                },
            ),
            _ => crate::history::ConfigurationBinding::LegacyUnbound,
        };
        Ok(AdmittedManaged {
            configuration,
            state,
        })
    }

    fn admit_managed_ids_at(
        state: Option<&Arc<ManagedState>>,
        snap: &Snapshot,
        graphs: impl Iterator<Item = Id>,
        managed: Option<&ManagedWrite>,
    ) -> Result<()> {
        let mut admission = Admission::start(state, managed)?;
        let mut last = None;
        let mut runs = None;
        for g in graphs {
            if last == Some(g) || g == Id::DEFAULT_GRAPH {
                continue;
            }
            last = Some(g);
            // Include terms appended by this transaction, beyond the base
            // snapshot's vocabulary cut. Default-only writes need no lookup.
            let runs = runs.get_or_insert_with(|| {
                let key = crate::id::iri_key(crate::guard::RUNS_GRAPH);
                snap.generation
                    .dvocab
                    .find(&key)
                    .map(Id::delta)
                    .or_else(|| snap.lookup_key(&key))
            });
            if *runs == Some(g) {
                return Err(crate::managed::protected(crate::guard::RUNS_GRAPH));
            }
            if let Some(a) = &mut admission {
                a.graph(g.0, || snap.key(g))?;
            }
        }
        Ok(())
    }

    /// Admit changes given as vocabulary keys of their graphs (a merge plan's).
    pub(crate) fn admit_managed_keys<'k>(
        &self,
        graphs: impl Iterator<Item = &'k [u8]>,
    ) -> Result<()> {
        let state = self.family.managed.load_full();
        let Some(admission) = Admission::start(state.as_ref(), None)? else {
            return Ok(());
        };
        for key in graphs {
            admission.key(key)?;
        }
        Ok(())
    }

    /// The registry's files for a backup or clone: `managed.json` and each owner's
    /// settings, as installed. An unavailable registry is copied from the directory as
    /// it is, so that the copy refuses writes too.
    pub(crate) fn managed_files(&self) -> Result<Vec<(&'static str, Vec<u8>)>> {
        let state = self.managed_state();
        self.managed_files_at(state.as_deref())
    }

    pub(super) fn managed_files_at(
        &self,
        state: Option<&ManagedState>,
    ) -> Result<Vec<(&'static str, Vec<u8>)>> {
        match state {
            None => Ok(Vec::new()),
            Some(ManagedState::Installed(i)) => {
                let mut out = vec![(crate::managed::FILE, i.file_bytes())];
                for (owner, bytes) in &i.settings {
                    out.push((owner.settings_file(), bytes.to_vec()));
                }
                Ok(out)
            }
            Some(ManagedState::Unavailable { .. }) => {
                let Some(root) = self.managed_root() else {
                    return Err(ManagedError::error(
                        ManagedErrorKind::Unavailable,
                        "the managed-graph registry cannot be enforced or copied",
                    ));
                };
                // Only a registry whose owners, and so whose settings files, this
                // build can name is copied whole. Anything else would make a copy
                // without some of the registry's dependencies.
                let refuse = |why: &str| {
                    Err(ManagedError::error(
                        ManagedErrorKind::Unavailable,
                        format!("the managed-graph registry cannot be copied: {why}"),
                    ))
                };
                let bytes = match std::fs::read(root.join(crate::managed::FILE)) {
                    Ok(b) => b,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return refuse("its change did not complete; enable the owner again");
                    }
                    Err(e) => return Err(e.into()),
                };
                // A registry of a newer format is refused as a copy, as any other
                // registry whose dependencies this build cannot name.
                match crate::managed::recorded_history(&bytes) {
                    Ok(Some(_)) => {
                        return refuse("its anchored configuration history is unavailable");
                    }
                    Ok(None) => {}
                    Err(error) => return refuse(&error.to_string()),
                }
                let owners = match crate::managed::recorded_owners(&bytes) {
                    Ok(owners) => owners,
                    Err(why) => return refuse(&why),
                };
                // the copy would carry the graphs and not their marks
                if let Err(error) = check_view_marks_recorded(&root, Some(&bytes)) {
                    return refuse(&error.to_string());
                }
                let mut out = vec![(crate::managed::FILE, bytes)];
                for owner in owners {
                    match read_settings(&root, owner) {
                        Ok(Some(b)) => out.push((owner.settings_file(), b)),
                        Ok(None) => {}
                        Err(e) => return refuse(&e.to_string()),
                    }
                }
                Ok(out)
            }
        }
    }

    /// The directory that holds the family's `managed.json`: the dataset root.
    pub(super) fn managed_root(&self) -> Option<std::path::PathBuf> {
        if !self.is_branch() {
            return self.root.clone();
        }
        self.branch_set()
            .filter(|s| !s.is_memory())
            .map(|s| s.root().to_path_buf())
    }

    /// Install the registry of a copy made from `files` ([`Self::managed_files`]),
    /// such as an in-memory clone's.
    pub(crate) fn install_managed_files(&self, files: &[(&'static str, Vec<u8>)]) {
        let Some((_, bytes)) = files.iter().find(|(n, _)| *n == crate::managed::FILE) else {
            return;
        };
        let state = crate::managed::decode(bytes, |owner| {
            Ok(files
                .iter()
                .find(|(n, _)| *n == owner.settings_file())
                .map(|(_, b)| b.clone()))
        });
        self.family.store_managed(Some(Arc::new(state)));
    }
    /// Whether `output` holds any genuinely published `ev:Operation` under its legacy
    /// v4 protection `nonce` on `main` or any listed branch (failing safe to `true` if
    /// any branch is broken or unreadable or if preparation fails).
    fn output_has_published_operation_in_family(&self, output: &str, nonce: uuid::Uuid) -> bool {
        let Ok(preparation) = crate::access::Preparation::new(
            crate::task::Control::none(),
            crate::evidence::resolve::MEMORY_BYTES,
        ) else {
            return true;
        };
        let check_store = |store: &Store| -> bool {
            let snap = store.snapshot();
            let reads = crate::evidence::write::Reads::new(&preparation, &snap);
            reads
                .has_published_operation_in_output(output, Some(nonce))
                .unwrap_or(true)
        };
        if check_store(self) {
            return true;
        }
        if let Some(set) = self.branch_set() {
            let Some(branch_ids) = set.listed_branch_ids_if_healthy() else {
                return true;
            };
            for id in branch_ids {
                let Ok(branch_store) = set.open_store(id) else {
                    return true;
                };
                if check_store(&branch_store) {
                    return true;
                }
            }
        }
        false
    }
}

/// Fences a family whose registry files changed without the new registry being
/// installed: every write is refused until the owner is enabled again.
struct UncertainRegistry<'a> {
    family: &'a super::family::Family,
    armed: bool,
}

/// Registry/history files can remain after a failed preparation. Future quota
/// checks must measure those real bytes, including after an unwind.
struct RegistryQuota<'a>(&'a Arc<super::quota::Quota>);
impl Drop for RegistryQuota<'_> {
    fn drop(&mut self) {
        self.0.invalidate();
    }
}

impl Drop for UncertainRegistry<'_> {
    fn drop(&mut self) {
        if self.armed {
            tracing::error!(target: "sparkles::store", "a managed-graph registry change did not complete; writes are refused until it is made again");
            self.family
                .store_managed(Some(Arc::new(ManagedState::Unavailable {
                    reason: "a change of the registry did not complete; enable the owner again"
                        .into(),
                    repairable: true,
                })));
        }
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The settings file of `owner` in the dataset directory `root`, `None` without one. A
/// file above the size limit is an error, and no more than the limit is read of it.
fn read_settings(root: &Path, owner: OwnerKind) -> Result<Option<Vec<u8>>> {
    let limit = crate::managed::MAX_SETTINGS_BYTES;
    match crate::formats::read_bounded(&root.join(owner.settings_file()), limit as u64) {
        Ok(Some(b)) => Ok(Some(b)),
        Ok(None) => Err(Error::invalid(format!("larger than {limit} bytes"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Fails when the directory `root` holds marks of view graphs that `registry`, the bytes
/// of its `managed.json`, does not record, as after the registry was lost or replaced by
/// an older one. The first record of view graphs never holds a mark, so the file that an
/// interrupted first enablement leaves passes.
fn check_view_marks_recorded(root: &Path, registry: Option<&[u8]>) -> Result<()> {
    let owner = OwnerKind::Views;
    let unrecorded = |why: String| {
        ManagedError::error(
            ManagedErrorKind::Unavailable,
            format!(
                "{} is not recorded in {} and {why}; restore the {} that records it",
                owner.settings_file(),
                crate::managed::FILE,
                crate::managed::FILE
            ),
        )
    };
    if let Some(registry) = registry
        && crate::managed::recorded_settings_digest(registry, owner)
            .map_err(Error::Corrupt)?
            .is_some()
    {
        return Ok(());
    }
    let file = read_settings(root, owner).map_err(|e| unrecorded(format!("is unreadable: {e}")))?;
    let Some(bytes) = file else {
        return Ok(());
    };
    let graphs = crate::view_contract::graphs::ViewGraphs::parse(&bytes)
        .map_err(|e| unrecorded(format!("is unreadable: {e}")))?;
    if graphs.undeclassified().next().is_some() {
        return Err(unrecorded("marks graphs as undeclassified".into()));
    }
    Ok(())
}

/// The marked view graphs of the dataset at `root`, whose registry is unavailable.
fn recorded_view_marks(root: &Path) -> Result<Arc<[Box<str>]>> {
    use crate::view_contract::graphs;
    let owner = OwnerKind::Views;
    let bytes = read_settings(root, owner)?;
    // the first record of a view graph raises the reader before it is written, so an
    // older reader without the file proves that no graph was ever marked
    if bytes.is_none()
        && crate::commit::read_dataset_versions(root)?
            .is_some_and(|v| v.minimum_reader < graphs::READER)
    {
        return Ok(Arc::default());
    }
    let registry = read_optional(&root.join(crate::managed::FILE))?;
    let recorded = match &registry {
        Some(b) => crate::managed::recorded_settings_digest(b, owner).map_err(Error::Corrupt)?,
        None => None,
    };
    let Some(recorded) = recorded else {
        // a first change stopped before its commit point, so no view has written under it
        check_view_marks_recorded(root, registry.as_deref())?;
        return Ok(Arc::default());
    };
    let Some(bytes) = bytes.filter(|b| crate::managed::settings_digest(b) == recorded) else {
        return Err(Error::Corrupt(format!(
            "{} is missing or does not match the digest {} records for it",
            owner.settings_file(),
            crate::managed::FILE
        )));
    };
    Ok(graphs::ViewGraphs::parse(&bytes)?
        .undeclassified()
        .map(Box::from)
        .collect())
}

/// The owners recorded on disk, read without their digests, for repairing a registry
/// whose settings file does not match.
fn recorded_entries(root: &Path) -> Result<Option<Installed>> {
    #[derive(serde::Deserialize)]
    struct Raw {
        revision: u64,
        owners: BTreeMap<OwnerKind, OwnerEntry>,
    }
    let bytes = match std::fs::read(root.join(crate::managed::FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if crate::managed::recorded_history(&bytes)?.is_some() {
        return verified_history_registry(root, &bytes).map(Some);
    }
    let mut raw: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| Error::Corrupt(format!("{}: {e}", crate::managed::FILE)))?;
    if let Some(o) = raw.as_object_mut() {
        o.remove("format");
    }
    let raw: Raw = serde_json::from_value(raw)
        .map_err(|e| Error::Corrupt(format!("{}: {e}", crate::managed::FILE)))?;
    let mut settings = BTreeMap::new();
    for owner in raw.owners.keys() {
        if let Ok(Some(b)) = read_settings(root, *owner) {
            settings.insert(*owner, Arc::from(b));
        }
    }
    Installed::new(
        ManagedGraphs {
            revision: raw.revision,
            owners: raw.owners,
        },
        settings,
    )
    .map(Some)
}

/// The old generation supplies exact owner bytes only after its entire anchored
/// lineage and the registry document have been checked. Current bytes alone are
/// never retroactively certified by this recovery helper.
fn verified_history_registry(root: &Path, bytes: &[u8]) -> Result<Installed> {
    let history = crate::managed::recorded_history(bytes)?
        .ok_or_else(|| super::managed_history::unavailable("configuration history root missing"))?;
    let dataset_id = crate::commit::read_dataset_file(root)?.ok_or_else(|| {
        super::managed_history::unavailable("configuration dataset identity missing")
    })?;
    let preparation = super::managed_history::administrative_preparation()?;
    let document = super::managed_history::resolve(
        root,
        dataset_id,
        &history,
        history.identity(dataset_id),
        &preparation,
    )?;
    match crate::managed::decode(bytes, |owner| {
        Ok(document
            .value
            .owner_settings
            .get(&owner)
            .map(|text| text.as_bytes().to_vec()))
    }) {
        ManagedState::Installed(installed) if document.value.matches_installed(&installed) => {
            Ok(installed)
        }
        _ => Err(super::managed_history::unavailable(
            "published configuration and registry differ",
        )),
    }
}

fn rootless_repair(reason: &str) -> Error {
    ManagedError::error(
        ManagedErrorKind::Unavailable,
        format!("{reason}; a store without a directory has no recorded registry to repair it from"),
    )
}

#[derive(Default)]
struct EvidenceGraphRoles {
    projection_only: std::collections::BTreeSet<String>,
    record_roles: std::collections::BTreeSet<String>,
}

fn evidence_graph_roles(settings: &[u8]) -> EvidenceGraphRoles {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(settings) else {
        return EvidenceGraphRoles::default();
    };
    let mut projection_only: std::collections::BTreeSet<String> = v
        .get("projections")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect();
    for section in ["policies", "matchingPolicies"] {
        if let Some(map) = v.get(section).and_then(serde_json::Value::as_object) {
            for pol in map.values() {
                if let Some(output) = pol.get("output").and_then(serde_json::Value::as_str) {
                    projection_only.insert(output.to_owned());
                }
            }
        }
    }
    let mut record_roles = std::collections::BTreeSet::new();
    for role in [
        "sourceRecords",
        "proposals",
        "decisions",
        "supports",
        "identity",
    ] {
        if let Some(arr) = v.get(role).and_then(serde_json::Value::as_array) {
            for g in arr.iter().filter_map(serde_json::Value::as_str) {
                projection_only.remove(g);
                record_roles.insert(g.to_owned());
            }
        }
    }
    EvidenceGraphRoles {
        projection_only,
        record_roles,
    }
}

fn not_enabled(owner: OwnerKind) -> Error {
    ManagedError::error(
        ManagedErrorKind::UnsupportedProfile,
        format!("the {owner} profile does not manage graphs in this dataset"),
    )
}
