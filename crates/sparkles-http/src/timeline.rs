//! `GET /api/v1/datasets/{ds}/commits/timeline`: the commit history of a branch in buckets, for a time
//! slider over a history too long to list.
//!
//! The commits from `from` to `to` (commit numbers; the whole history by default) are cut
//! into at most `buckets` runs of consecutive numbers (default 200, at most 2,000). Each
//! bucket says which commits it covers, when, and how many quads they added and removed.
//! `readable` lists the ranges of commits whose state can still be read. A caller whose
//! grants cover only some graphs gets no quad counts, which would count every graph.

use super::*;
use sparkles::commit::{CommitInfo, CommitKind};
use std::collections::{BTreeMap, HashMap};

/// The buckets of a request without `buckets`.
const DEFAULT_BUCKETS: u64 = 200;
/// The most buckets a request may ask for.
const MAX_BUCKETS: u64 = 2_000;

/// The page bounds scratch and the distance between cancellation checks.
const PAGE: u64 = 512;

/// One run of consecutive commits.
struct Bucket {
    first_seq: u64,
    last_seq: u64,
    first_time: i64,
    last_time: i64,
    commits: u64,
    inserted: u64,
    deleted: u64,
    kinds: BTreeMap<&'static str, u64>,
    merges: u64,
    snapshots: u64,
}

impl Bucket {
    fn new(c: &CommitInfo) -> Bucket {
        Bucket {
            first_seq: c.seq,
            last_seq: c.seq,
            first_time: c.timestamp_ms,
            last_time: c.timestamp_ms,
            commits: 0,
            inserted: 0,
            deleted: 0,
            kinds: BTreeMap::new(),
            merges: 0,
            snapshots: 0,
        }
    }

    fn add(&mut self, c: &CommitInfo, snapshots: u64) {
        self.last_seq = c.seq;
        self.last_time = c.timestamp_ms;
        self.commits += 1;
        self.inserted += c.inserted;
        self.deleted += c.deleted;
        *self.kinds.entry(c.kind.name()).or_default() += 1;
        if c.kind == CommitKind::Merge {
            self.merges += 1;
        }
        self.snapshots += snapshots;
    }

    fn json(&self, restricted: bool) -> J {
        let time = |ms: i64| sparkles::commit::rfc3339_ms(ms);
        let mut j = json!({
            "firstSeq": self.first_seq,
            "lastSeq": self.last_seq,
            "firstTime": time(self.first_time),
            "lastTime": time(self.last_time),
            "commits": self.commits,
            "inserted": self.inserted,
            "deleted": self.deleted,
            "kinds": self.kinds,
            "merges": self.merges,
            "snapshots": self.snapshots,
        });
        if restricted && let Some(m) = j.as_object_mut() {
            m.remove("inserted");
            m.remove("deleted");
        }
        j
    }
}

fn bad(msg: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, msg)
}

/// The commit numbers from `lo` to `hi` (the head at most): how many commits a request
/// reads, none when the range starts after the head. The work ceiling
/// applies to the complete range even when some metadata is missing.
fn range_len(lo: u64, hi: u64, max: u64) -> ApiResult<u64> {
    let wanted = if lo > hi {
        0
    } else {
        (hi - lo).saturating_add(1)
    };
    if wanted > max {
        return Err(bad(format!(
            "the range holds {wanted} commits, more than the {max} a timeline reads: narrow it with from and to"
        )));
    }
    Ok(wanted)
}

pub(super) async fn timeline(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let num = |k: &str| -> ApiResult<Option<u64>> {
        params
            .get(k)
            .map(|v| {
                v.parse::<u64>()
                    .map_err(|_| bad(format!("{k} must be a non-negative integer, not {v:?}")))
            })
            .transpose()
    };
    let buckets = num("buckets")?.unwrap_or(DEFAULT_BUCKETS);
    if buckets == 0 || buckets > MAX_BUCKETS {
        return Err(bad(format!("buckets must be from 1 to {MAX_BUCKETS}")));
    }
    let (lo, hi) = (num("from")?.unwrap_or(0), num("to")?.unwrap_or(u64::MAX));
    if lo > hi {
        return Err(bad("from is after to"));
    }
    // the head first, and no commit after it: a commit made while the catalog is read
    // would otherwise give a bucket past the head the response names
    let head = ds.store.head_commit().seq;
    let hi = hi.min(head);
    let wanted = range_len(lo, hi, st.limits.max_timeline_commits)?;
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    let restricted = p.restricted(&ds.name);
    let mut charge = sparkles_runtime::linked_data::MemoryCharge::new(
        sparkles_runtime::server_memory::current_grant(),
        st.limits.query_memory_bytes,
    );
    let page = PAGE.min(wanted);
    // Bucket records include a small tree of counts and their JSON representation.
    charge.charge(page * size_of::<CommitInfo>() as u64 + wanted.min(buckets) * 4096)?;
    let cancel_history = cancel.clone();
    let (width, first, last, count, out, mut charge) = blocking({
        let ds = ds.clone();
        move || {
            let main = ds.main().unwrap_or_else(|| ds.clone());
            let mut commits = Vec::with_capacity(page as usize);
            let read = |first, through, out: &mut Vec<CommitInfo>| -> sparkles::Result<()> {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(sparkles::Error::Cancelled);
                }
                if ds.kind == DbType::Persistent {
                    main.store.timeline_page(&ds.store, first, through, out)?;
                } else {
                    out.clear();
                    out.extend((first..=through).filter_map(|seq| ds.store.commit(seq)));
                }
                Ok(())
            };
            // Width depends on the actual endpoints, including when the
            // first retained record is later than the requested lower bound.
            let mut last = None;
            let mut end = hi;
            while end >= lo {
                let start = lo.max(end.saturating_sub(PAGE - 1));
                read(start, end, &mut commits)?;
                if let Some(c) = commits.last() {
                    last = Some(c.seq);
                    break;
                }
                if start == lo {
                    break;
                }
                end = start - 1;
            }
            let Some(last) = last else {
                return Ok((1, 0, 0, 0, Vec::new(), charge));
            };
            let mut snapshots: HashMap<u64, u64> = HashMap::new();
            ds.store.visit_snapshot_sequences(|seq| {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(sparkles::Error::Cancelled);
                }
                if (lo..=last).contains(&seq) {
                    if !snapshots.contains_key(&seq) {
                        charge.charge(64)?;
                    }
                    *snapshots.entry(seq).or_default() += 1;
                }
                Ok(())
            })?;
            let mut first = None;
            let mut width = 1;
            let mut out = Vec::with_capacity(wanted.min(buckets) as usize);
            let mut current = None;
            let mut count = 0u64;
            let mut start = lo;
            loop {
                let end = last.min(start.saturating_add(PAGE - 1));
                read(start, end, &mut commits)?;
                for c in &commits {
                    let base = *first.get_or_insert_with(|| {
                        width = (last - c.seq).saturating_add(1).div_ceil(buckets);
                        c.seq
                    });
                    let index = (c.seq - base) / width;
                    if current != Some(index) {
                        out.push(Bucket::new(c));
                        current = Some(index);
                    }
                    out.last_mut()
                        .unwrap()
                        .add(c, snapshots.get(&c.seq).copied().unwrap_or(0));
                    count += 1;
                }
                if end == last {
                    break;
                }
                start = end + 1;
            }
            Ok((width, first.unwrap_or(0), last, count, out, charge))
        }
    })
    .await?;
    // History can have many more generations and pins than the requested
    // page. Bound the range merge independently of the number of buckets.
    let (ranges, _charge) = blocking({
        let ds = ds.clone();
        move || {
            let reserved = charge.reserve_replay(u64::MAX)?;
            let room = reserved.unwrap_or(u64::MAX);
            let prep = sparkles::access::Preparation::new(
                sparkles::task::Control::with_cancel(cancel_history),
                room,
            )?;
            let ranges = ds
                .store
                .published_history_ranges(&prep, room.saturating_sub(prep.used()))?;
            prep.check()?;
            drop(prep);
            let bytes = (ranges.capacity() as u64)
                .saturating_mul(16)
                .saturating_add((ranges.len() as u64).saturating_mul(1024));
            charge.settle_replay(reserved, bytes)?;
            Ok((ranges, charge))
        }
    })
    .await?;
    let oldest = ranges.first().map(|r| r.0);
    let readable = history::ranges(&ranges);
    Ok(Json(json!({
        "dataset": name,
        "datasetId": ds.store.owner_dataset_id(),
        "head": head,
        "firstSeq": first,
        "lastSeq": last,
        "commits": count,
        "bucketWidth": width,
        "oldestReconstructable": oldest,
        "readable": readable,
        "buckets": out.iter().map(|b| b.json(restricted)).collect::<Vec<_>>(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_counted_and_capped() {
        const MAX: u64 = 10_000_000;
        assert_eq!(range_len(0, 0, MAX).ok(), Some(1));
        assert_eq!(range_len(2, 3, MAX).ok(), Some(2));
        // from after the clamped head: nothing to read
        assert_eq!(range_len(50, 4, MAX).ok(), Some(0));
        assert_eq!(range_len(0, MAX - 1, MAX).ok(), Some(MAX));
        let Err(e) = range_len(0, MAX, MAX) else {
            panic!("a range past the ceiling is refused");
        };
        assert_eq!(e.0, StatusCode::BAD_REQUEST);
        assert!(e.1["error"].as_str().unwrap().contains("10000000"));
        assert!(range_len(0, u64::MAX, MAX).is_err());
    }
}
