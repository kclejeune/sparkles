//! The views a runtime knows, as they load from `view.json` and as backups capture
//! them.

use super::*;

pub(super) struct ViewEntry {
    /// A fresh identity for each installation, even a byte-identical replacement.
    pub(super) revision: Arc<()>,
    /// the evaluation from scratch that the installation or the last rebuild asked for
    pub(super) build: ViewBuild,
    pub(super) def: ViewDef,
    // Keep the failed revision in the same snapshot as the parsed entries.
    // A later put/delete can replace the disk file before the uploader runs.
    pub(super) failed: Option<Arc<[u8]>>,
    /// why the stored definition could not be parsed, when `def` is only a placeholder
    unreadable: Option<String>,
    pub(super) cell: Option<Arc<Cell>>,
    pub(super) access: Option<Arc<GraphAccess>>,
    /// suspended by its budget until a rebuild
    pub(super) suspended: Option<String>,
    /// why the view could not be attached (its query, its principal)
    pub(super) error: Option<String>,
    /// the host installation its principal was last resolved under, attached or not
    /// (0: none), so that another host resolves it again whatever the hosts' epochs
    pub(super) resolved_under: u64,
    pub(super) checkpointed: u64,
    /// evidence visibility key active when `checkpointed` was written
    pub(super) checkpointed_ev_key: Option<String>,
    /// restored or cloned and not resumed: its `view.json` is the paused format
    pub(super) paused: bool,
    /// what a graph view last wrote to its graph
    pub(super) output: graphs::Output,
}

/// A subscription can keep its queue and circuit alive after the registry drops
/// the circuit. Shutdown needs access to both until the handle is dropped.
pub(super) struct LiveRegistration {
    pub(super) cell: Weak<Cell>,
    pub(super) queue: Weak<Shared>,
}

/// A snapshot of the runtime's target inference and aggregate-error reading with its
/// monotonically increasing mode generation.
#[derive(Clone)]
pub(super) struct TargetMode {
    pub(super) generation: u64,
    pub(super) host_seq: u64,
    pub(super) inference: Option<Arc<Inference>>,
    pub(super) aggregate_errors: sparkles_core::sparql::AggregateErrors,
}

#[derive(Default)]
pub(super) struct Registry {
    pub(super) cells: FxHashMap<u64, Arc<Cell>>,
    pub(super) live: Vec<LiveRegistration>,
    /// monotonically increasing generation bumped whenever `inference` or
    /// `aggregate_errors` changes
    pub(super) mode_gen: u64,
    /// host revision whose mode has been recorded on `reg`
    pub(super) host_seq: u64,
    pub(super) mode_sample: u64,
    /// highest `mode_gen` known to have been applied to every cell in `cells`
    pub(super) switched_gen: u64,
    /// the dataset's inference that every circuit is compiled for
    pub(super) inference: Option<Arc<Inference>>,
    /// the dataset's reading of errors in aggregates, which every circuit runs with
    pub(super) aggregate_errors: sparkles_core::sparql::AggregateErrors,
    pub(super) views: BTreeMap<String, ViewEntry>,
    /// the internal circuits by id (spec F13 §3.6), which no view or live query shares
    pub(super) internal: BTreeMap<String, Arc<InternalCell>>,
    /// why the definitions could not be read; views cannot be changed until it is fixed
    pub(super) broken: Option<String>,
    /// Unknown future formats may be copied but must not be overwritten.
    newer: Option<String>,
}

/// The definitions a capture records ([`DefinitionSource`]).
#[derive(Default)]
pub(super) struct Defs {
    /// why the definitions on disk could not be read: a capture is refused
    pub(super) broken: Option<String>,
    pub(super) files: Arc<[DefinitionFile]>,
}

/// Why a restored or cloned view waits ([`definitions::Paused`]), as its suspension.
fn paused_reason(p: &definitions::Paused) -> String {
    p.reason.clone()
}

/// Why definition `def` does not run in this release, as `{code}: {message}`: an
/// option a later phase adds, such as a graph view maintained at commit
/// (`unsupported-option`), or a definition that is not valid (`invalid-view`). `put`
/// refuses such a definition, and a `view.json` on disk that holds one, written by
/// hand or by another release at the same format, is marked failed instead of running
/// as a table view.
fn unsupported(def: &ViewDef) -> Option<String> {
    def.check().err().map(|e| format!("{}: {e}", e.code()))
}

impl ViewEntry {
    /// The entry of definition `def`, paused when it was restored or cloned and not
    /// resumed. Every entry is checked here, so a definition this release does not run
    /// is failed from the start, whether it comes from `put` or from disk.
    pub(super) fn new(name: &str, def: ViewDef, paused: Option<&definitions::Paused>) -> Self {
        Self::stored(name, def, paused, None)
    }

    /// The entry of a stored definition, which `unreadable` tells could not be parsed.
    fn stored(
        name: &str,
        def: ViewDef,
        paused: Option<&definitions::Paused>,
        unreadable: Option<String>,
    ) -> Self {
        let error = unreadable.clone().or_else(|| unsupported(&def));
        if let Some(e) = &error {
            tracing::warn!(
                target: "sparkles::incr::runtime",
                "view {name}: {e}; it does not run until it is defined again"
            );
        }
        ViewEntry {
            revision: Arc::new(()),
            build: ViewBuild::default(),
            def,
            failed: None,
            unreadable,
            cell: None,
            access: None,
            // a restored or cloned view waits until it is resumed
            suspended: paused.map(paused_reason),
            error,
            resolved_under: 0,
            checkpointed: 0,
            checkpointed_ev_key: None,
            paused: paused.is_some(),
            output: Default::default(),
        }
    }

    /// Why the definition does not run in this release.
    pub(super) fn refusal(&self) -> Option<String> {
        self.unreadable.clone().or_else(|| unsupported(&self.def))
    }
}

impl Registry {
    /// The views defined under `root` (`None`: in memory, none). Definitions that
    /// cannot be read mark the registry broken, and the views cannot be changed until
    /// they are fixed.
    pub(super) fn load(root: Option<&std::path::Path>) -> Registry {
        let mut reg = Registry::default();
        let Some(r) = root else {
            return reg;
        };
        if let Err(e) = reg.load_views(r) {
            tracing::error!(
                target: "sparkles::incr::runtime",
                "views of {}: {e}; they cannot be changed until it is fixed",
                r.display()
            );
            reg.views.clear();
            reg.broken = Some(e.to_string());
        }
        reg
    }

    fn load_views(&mut self, root: &std::path::Path) -> Result<()> {
        definitions::read_views(root, |stored| self.insert_stored(stored))
    }

    pub(super) fn insert_stored(&mut self, stored: definitions::StoredView) {
        let mut entry = ViewEntry::stored(
            &stored.name,
            stored.def,
            stored.paused.as_ref(),
            stored.unreadable,
        );
        if stored.file.kind == definitions::FAILED_VIEW {
            entry.failed = Some(stored.file.bytes);
        }
        if stored.newer.is_some() {
            self.newer = stored.newer;
        }
        self.views.insert(stored.name, entry);
    }

    /// The target inference and aggregate-error reading at the registry's current
    /// mode generation.
    pub(super) fn target_mode(&self) -> TargetMode {
        TargetMode {
            generation: self.mode_gen,
            host_seq: self.host_seq,
            inference: self.inference.clone(),
            aggregate_errors: self.aggregate_errors,
        }
    }

    /// View `name`, or `view-not-found`.
    pub(super) fn view(&self, name: &str) -> Result<&ViewEntry> {
        self.views.get(name).ok_or_else(|| not_found(name))
    }

    /// Refuse a change while the definitions on disk cannot be read.
    pub(super) fn writable(&self) -> Result<()> {
        match self.broken.as_ref().or(self.newer.as_ref()) {
            Some(e) => Err(Error::Unsupported(format!(
                "the views cannot be changed until their definitions are fixed: {e}"
            ))),
            None => Ok(()),
        }
    }

    /// The definition files of the views, as a capture records them.
    pub(super) fn defs(&self) -> Defs {
        let mut files = Vec::with_capacity(self.views.len());
        for (name, e) in &self.views {
            if let Some(bytes) = &e.failed {
                files.push(DefinitionFile {
                    kind: definitions::FAILED_VIEW,
                    path: views_path(name),
                    format: 1,
                    bytes: bytes.clone(),
                });
                continue;
            }
            match views::to_bytes(&e.def, None) {
                Ok(bytes) => files.push(DefinitionFile {
                    kind: "view",
                    path: views_path(name),
                    format: views::running_format(&e.def),
                    bytes: bytes.into(),
                }),
                Err(err) => {
                    return Defs {
                        broken: Some(format!("view {name:?}: {err}")),
                        files: Arc::from([]),
                    };
                }
            }
        }
        Defs {
            broken: self.broken.clone(),
            files: files.into(),
        }
    }
}

/// The error of a view that is not defined.
pub(super) fn not_found(name: &str) -> Error {
    crate::error("view-not-found", format!("no view {name:?}"))
}

/// `views/NAME/view.json`
fn views_path(name: &str) -> String {
    format!("{}/{name}/{}", views::DIR, views::FILE)
}

impl DefinitionSource for Runtime {
    fn kind(&self) -> &'static str {
        "view"
    }

    fn capture_definitions(&self) -> Result<Vec<DefinitionFile>> {
        let d = self.defs.read();
        if let Some(why) = &d.broken {
            return Err(Error::Unsupported(format!(
                "the view definitions cannot be captured until they are fixed: {why}"
            )));
        }
        Ok(d.files.to_vec())
    }
}
