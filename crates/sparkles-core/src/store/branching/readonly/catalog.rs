//! Scalar reconciliation follows Catalog::open without rewriting any file.
use super::*;

/// Selected records are metadata only. A missing supported tail is explicit until
/// its selected replay supplies counts; a pruned prefix must never be resurrected.
pub(super) struct CatalogSelection {
    pub(super) selected: Option<CommitInfo>,
    pub(super) recovered: bool,
    pub(super) last: Option<u64>,
    pub(super) first: u64,
}

pub(super) fn select_catalog(
    root: &Path,
    id: uuid::Uuid,
    at: &At,
    wanted: Option<u64>,
    base: CommitInfo,
    head: u64,
    budget: &mut ColdBudget<'_>,
) -> Result<CatalogSelection> {
    let start = budget.used();
    budget.charge(
        (root.as_os_str().len() as u64)
            .saturating_mul(4)
            .saturating_add(1024),
    )?;
    let result = (|| {
        let mut first = None;
        let mut last = None;
        let mut previous_time = None;
        let mut selected = None;
        let accepts = |commit: &CommitInfo| match at {
            At::Time(ms) => commit.timestamp_ms <= *ms,
            _ => wanted == Some(commit.seq),
        };
        let catalog =
            commit::walk_catalog_with(&root.join("commits.bin"), budget, |commit, budget| {
                budget.check()?;
                if commit.seq > head {
                    return Ok(());
                }
                if previous_time.is_some_and(|time| commit.timestamp_ms < time) {
                    return Err(Error::Corrupt(
                        "retained catalog timestamps are not monotonic".into(),
                    ));
                }
                previous_time = Some(commit.timestamp_ms);
                first.get_or_insert(commit.seq);
                last = Some(commit.seq);
                if accepts(&commit) {
                    selected = Some(commit);
                }
                Ok(())
            })?;
        if catalog.is_some_and(|(found, _, _)| found != id) {
            return Err(Error::Corrupt(
                "retained catalog belongs to another branch".into(),
            ));
        }
        let prefix = commit::catalog_prefix(first.unwrap_or(base.seq), last, base.seq);
        if prefix.restart {
            selected = None;
        }
        if prefix.add_base {
            if accepts(&base) {
                selected = Some(base);
            }
            last = Some(base.seq);
        }
        budget.check()?;
        Ok(CatalogSelection {
            selected,
            recovered: false,
            last,
            first: prefix.first,
        })
    })();
    budget.release(budget.used() - start);
    result
}

/// Recover only the supported missing tail. Already present catalog metadata wins,
/// and a pruned prefix never becomes available merely because generation bytes exist.
#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_tail(
    root: &Path,
    id: uuid::Uuid,
    current: &Current,
    at: &At,
    wanted: Option<u64>,
    head: u64,
    selection: &mut CatalogSelection,
    budget: &mut ColdBudget<'_>,
) -> Result<()> {
    let last = selection.last.unwrap_or(current.base.seq);
    if last >= head {
        return budget.check();
    }
    let start = budget.used();
    let result = (|| {
        let vocab = crate::store::cold::head_vocabulary_controlled(&current.dir, root, budget)?;
        let terms = vocab.value.len_with(&*budget)?;
        let mut previous_time = current.base.timestamp_ms;
        prove_file_with(
            root,
            id,
            current,
            u64::MAX,
            terms,
            budget,
            &mut |observation| {
                let (timestamp_ms, kind, flags, reconstructed) = match observation.metadata {
                    Some((timestamp, kind, flags)) => (timestamp, kind, flags, false),
                    None => (previous_time, commit::CommitKind::Unknown, 0, true),
                };
                previous_time = timestamp_ms;
                let seq = observation.point.seq;
                let accepts = match at {
                    At::Head => seq == head,
                    At::Time(ms) => timestamp_ms <= *ms,
                    _ => wanted == Some(seq),
                };
                if commit::missing_tail(selection.first, Some(last), seq) && accepts {
                    selection.selected = Some(CommitInfo {
                        seq,
                        timestamp_ms,
                        kind,
                        inserted: 0,
                        deleted: 0,
                        quads: 0,
                        generation: current.number,
                        bulk: false,
                        exact: true,
                        reconstructed,
                        default_graph: false,
                        unvalidated: flags & commit::WAL_FLAG_UNVALIDATED != 0,
                    });
                    selection.recovered = true;
                }
                Ok(())
            },
        )?;
        // Nothing escaped until the entire prefix, including its durable boundary,
        // passed. Selected counts are filled by that exact transaction's replay.
        budget.check()
    })();
    budget.release(budget.used() - start);
    result
}

#[test]
fn retained_selection_matches_writable_reconciliation_without_repair() {
    let id = uuid::Uuid::new_v4();
    let root = Store::in_memory(Default::default()).head_commit();
    let commit = |seq| CommitInfo {
        seq,
        timestamp_ms: 100,
        ..root
    };
    // Disconnected prefix, exact predecessor, pruned prefix, and metadata
    // beyond the proven head. Equal timestamps select the last visible record.
    for (first, end, base, head) in [(1, 2, 4, 4), (2, 3, 4, 4), (3, 5, 2, 5), (2, 6, 3, 4)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("commits.bin");
        let suffix = (first + 1..=end).map(commit).collect::<Vec<_>>();
        drop(commit::Catalog::open(&path, id, commit(first), &suffix).unwrap());
        let mut before = std::fs::read(&path).unwrap();
        before.extend_from_slice(b"torn");
        std::fs::write(&path, &before).unwrap();
        let options = crate::history::HistoryOptions::default();
        let mut budget = ColdBudget::new(crate::history::ReadLimit {
            options: &options,
            memory: Some(1 << 20),
            held: 0,
        })
        .unwrap();
        let read = |at: At, wanted, budget: &mut ColdBudget<'_>| {
            select_catalog(dir.path(), id, &at, wanted, commit(base), head, budget).unwrap()
        };
        let selected = read(At::Time(100), None, &mut budget);
        let prior = read(At::Commit(first - 1), Some(first - 1), &mut budget);
        assert!(prior.selected.is_none());
        assert_eq!(budget.used(), 0);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let replay = (base + 1..=head).map(commit).collect::<Vec<_>>();
        let writable = commit::Catalog::open(&path, id, commit(base), &replay).unwrap();
        assert_eq!(selected.first, writable.first().unwrap().seq);
        assert_eq!(selected.selected, writable.at_time(100));
        assert_eq!(selected.last, Some(head));
    }
}
