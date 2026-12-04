//! Shared helpers for materialized-view and live-query integration tests.
#![allow(dead_code)]

use oxrdf::Term;
use sparkles::Dataset;
use sparkles::incr::{LiveEvent, LiveOptions, LiveQuery, LiveRow};
use sparkles::sparql::QueryResult;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const WAIT: Duration = Duration::from_secs(20);

pub fn show(row: &[Option<Term>]) -> String {
    row.iter()
        .map(|t| t.as_ref().map_or("UNDEF".to_string(), |t| t.to_string()))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn rows(r: QueryResult) -> BTreeMap<String, i64> {
    let mut m = BTreeMap::new();
    for r in r.rows().unwrap() {
        *m.entry(show(r.values())).or_insert(0) += 1;
    }
    m
}

/// The rows of the one-off query with the dataset's query defaults.
pub fn oracle(ds: &Dataset, q: &str) -> BTreeMap<String, i64> {
    rows(ds.query(q).unwrap())
}

/// The view's rows at the head.
pub fn view(ds: &Dataset, name: &str) -> BTreeMap<String, i64> {
    let mut m = BTreeMap::new();
    for (r, w) in ds.views().read(name).unwrap().rows {
        *m.entry(show(&r)).or_insert(0) += w;
    }
    m
}

/// A live query's rows as its events build them.
pub struct Follower {
    pub live: LiveQuery,
    pub rows: BTreeMap<String, i64>,
    pub commit: u64,
}

impl Follower {
    #[track_caller]
    pub fn new(ds: &Dataset, q: &str) -> Self {
        let live = ds.live(q, &LiveOptions::default()).unwrap();
        let mut f = Self {
            live,
            rows: BTreeMap::new(),
            commit: 0,
        };
        f.apply(f.live.next_timeout(WAIT).expect("a first event"));
        f
    }

    #[track_caller]
    pub fn apply(&mut self, e: LiveEvent) {
        let add = |rows: &[LiveRow], sign: i64, m: &mut BTreeMap<String, i64>| {
            for r in rows {
                let k = show(&r.terms);
                let n = m.entry(k.clone()).or_insert(0);
                *n += sign * r.count as i64;
                if *n == 0 {
                    m.remove(&k);
                }
            }
        };
        match e {
            LiveEvent::Snapshot { commit, rows, .. } => {
                self.rows.clear();
                add(&rows, 1, &mut self.rows);
                self.commit = commit;
            }
            LiveEvent::Diff {
                commit,
                removed,
                added,
                ..
            } => {
                add(&removed, -1, &mut self.rows);
                add(&added, 1, &mut self.rows);
                self.commit = commit;
            }
            e => panic!("the live query ended: {e:?}"),
        }
    }

    /// Follow events until the live query's rows equal `want`.
    #[track_caller]
    pub fn settle(&mut self, want: &BTreeMap<String, i64>) {
        let until = Instant::now() + WAIT;
        while &self.rows != want {
            let left = until.saturating_duration_since(Instant::now());
            match self.live.next_timeout(left) {
                Some(e) => self.apply(e),
                None => panic!(
                    "the live query has {:?} at commit {}, the query {want:?}",
                    self.rows, self.commit
                ),
            }
        }
    }
}
