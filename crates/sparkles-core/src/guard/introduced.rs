//! The search for the commit that introduced a validation result older than the quality
//! record (spec U07 §4.3).
//!
//! It asks for one commit at a time and learns which of the results the commit has. The
//! search is binary and takes a result to appear once and stay. When a commit turns out
//! not to have a result that an earlier one had, the result came and went, and the
//! commits before its known last stretch are read one by one, so that it is attributed to
//! its last appearance.

use std::collections::{BTreeMap, HashSet};

/// Where a result was introduced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Introduced {
    /// the first commit that has the result, of those that can be read
    pub commit: u64,
    /// the last readable commit before it that does not have the result. `None`: every
    /// readable commit has it.
    pub after: Option<u64>,
}

impl Introduced {
    /// Whether the result was introduced by `commit` itself, and not by an earlier commit
    /// that cannot be read.
    pub fn exact(&self) -> bool {
        match self.after {
            Some(a) => a + 1 == self.commit,
            None => self.commit == 0,
        }
    }
}

struct Wanted {
    key: u128,
    /// whether the result is in the state of a commit
    seen: BTreeMap<u64, bool>,
}

/// The search for the introducing commits of several results at once.
pub struct Search {
    /// the readable commits before `origin`, as inclusive ranges in order
    readable: Vec<(u64, u64)>,
    wanted: Vec<Wanted>,
}

impl Search {
    /// Search for `keys`, results of commit `origin`, among the commits before it that
    /// `readable` (inclusive ranges) names.
    pub fn new(keys: &[u128], origin: u64, readable: &[(u64, u64)]) -> Search {
        let mut readable: Vec<(u64, u64)> = readable
            .iter()
            .filter(|r| r.0 < origin)
            .map(|r| (r.0, r.1.min(origin - 1)))
            .filter(|r| r.0 <= r.1)
            .collect();
        readable.sort_unstable();
        Search {
            readable,
            wanted: keys
                .iter()
                .map(|key| Wanted {
                    key: *key,
                    seen: BTreeMap::from([(origin, true)]),
                })
                .collect(),
        }
    }

    /// How many readable commits are before `commit`.
    fn rank(&self, commit: u64) -> u64 {
        self.readable
            .iter()
            .take_while(|r| r.0 < commit)
            .map(|r| r.1.min(commit - 1) - r.0 + 1)
            .sum()
    }

    fn nth(&self, mut n: u64) -> u64 {
        for (a, b) in &self.readable {
            let len = b - a + 1;
            if n < len {
                return a + n;
            }
            n -= len;
        }
        unreachable!("a position among the readable commits")
    }

    /// The next commit to read for a result, or where it was introduced.
    fn step(&self, w: &Wanted) -> Result<u64, Introduced> {
        let after = w.seen.iter().rev().find(|(_, has)| !**has).map(|(c, _)| *c);
        let from = after.map_or(0, |c| c + 1);
        let (commit, _) = w
            .seen
            .range(from..)
            .next()
            .expect("the origin has the result");
        let lo = after.map_or(0, |c| self.rank(c) + 1);
        let hi = self.rank(*commit);
        if lo >= hi {
            return Err(Introduced {
                commit: *commit,
                after,
            });
        }
        let returned = after.is_some_and(|a| w.seen.range(..a).any(|(_, has)| *has));
        Ok(self.nth(if returned { hi - 1 } else { lo + (hi - lo) / 2 }))
    }

    /// The next commit to read, or `None` when every result is placed.
    pub fn next_commit(&self) -> Option<u64> {
        self.wanted.iter().find_map(|w| self.step(w).ok())
    }

    /// The results whose introducing commit is not known yet.
    pub fn open(&self) -> impl Iterator<Item = u128> + '_ {
        self.wanted
            .iter()
            .filter(|w| self.step(w).is_ok())
            .map(|w| w.key)
    }

    /// `commit` has those of the open results that `present` holds, and no other.
    pub fn observe(&mut self, commit: u64, present: &HashSet<u128>) {
        let open: HashSet<u128> = self.open().collect();
        for w in &mut self.wanted {
            if open.contains(&w.key) {
                w.seen.insert(commit, present.contains(&w.key));
            }
        }
    }

    /// `commit` cannot be read after all.
    pub fn unreadable(&mut self, commit: u64) {
        let mut out = Vec::with_capacity(self.readable.len() + 1);
        for &(a, b) in &self.readable {
            if commit < a || commit > b {
                out.push((a, b));
                continue;
            }
            if a < commit {
                out.push((a, commit - 1));
            }
            if commit < b {
                out.push((commit + 1, b));
            }
        }
        self.readable = out;
    }

    /// Where each result was introduced, for those that are placed.
    pub fn placed(&self) -> impl Iterator<Item = (u128, Introduced)> + '_ {
        self.wanted
            .iter()
            .filter_map(|w| Some((w.key, self.step(w).err()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run a search over states given as the commits that have each key.
    fn run(
        keys: &[(u128, &dyn Fn(u64) -> bool)],
        origin: u64,
        readable: &[(u64, u64)],
    ) -> (Vec<Introduced>, usize) {
        let ids: Vec<u128> = keys.iter().map(|k| k.0).collect();
        let mut s = Search::new(&ids, origin, readable);
        let mut reads = 0;
        while let Some(c) = s.next_commit() {
            assert!(readable.iter().any(|r| r.0 <= c && c <= r.1) && c < origin);
            let present = keys.iter().filter(|k| (k.1)(c)).map(|k| k.0).collect();
            s.observe(c, &present);
            reads += 1;
            assert!(reads < 200);
        }
        assert_eq!(s.open().count(), 0);
        (s.placed().map(|p| p.1).collect(), reads)
    }

    #[test]
    fn a_result_is_found_in_a_few_reads() {
        for at in 0..=10 {
            let (found, reads) = run(&[(1, &|c| c >= at)], 10, &[(0, 9)]);
            assert_eq!(found[0].commit, at);
            assert!(found[0].exact(), "{at}: {found:?}");
            assert!(reads <= 4, "{at}: {reads}");
        }
    }

    #[test]
    fn a_result_of_every_readable_commit_is_older() {
        let (found, _) = run(&[(1, &|_| true)], 10, &[(4, 9)]);
        assert_eq!(
            found[0],
            Introduced {
                commit: 4,
                after: None
            }
        );
        assert!(!found[0].exact());
        // nothing can be read before the record
        let (found, reads) = run(&[(1, &|_| true)], 10, &[]);
        assert_eq!((found[0].commit, reads), (10, 0));
        assert!(!found[0].exact());
    }

    #[test]
    fn a_hole_in_the_history_leaves_a_range() {
        let (found, _) = run(&[(1, &|c| c >= 5)], 10, &[(0, 3), (7, 9)]);
        assert_eq!(
            found[0],
            Introduced {
                commit: 7,
                after: Some(3)
            }
        );
        assert!(!found[0].exact());
    }

    #[test]
    fn a_result_that_came_back_is_attributed_to_its_last_appearance() {
        // the other result makes the search read commits that show the first was away
        let a = |c: u64| (10..30).contains(&c) || c >= 77;
        let b = |c: u64| c >= 60;
        let (found, reads) = run(&[(2, &b), (1, &a)], 100, &[(0, 99)]);
        assert_eq!(found[0].commit, 60);
        assert_eq!(found[1].commit, 77);
        assert!(reads < 60, "{reads}");
    }

    #[test]
    fn a_result_away_after_it_was_seen_is_scanned_backwards() {
        let mut s = Search::new(&[1], 20, &[(0, 19)]);
        let has = |c: u64| c == 5 || c >= 17;
        s.observe(5, &HashSet::from([1]));
        s.observe(10, &HashSet::new());
        let mut reads = Vec::new();
        while let Some(c) = s.next_commit() {
            reads.push(c);
            s.observe(
                c,
                &if has(c) {
                    HashSet::from([1])
                } else {
                    HashSet::new()
                },
            );
        }
        assert_eq!(reads, [19, 18, 17, 16]);
        assert_eq!(s.placed().next().unwrap().1.commit, 17);
    }

    #[test]
    fn a_commit_that_cannot_be_read_is_left_out() {
        let mut s = Search::new(&[1], 4, &[(0, 3)]);
        let c = s.next_commit().unwrap();
        s.unreadable(c);
        assert_ne!(s.next_commit(), Some(c));
        assert_eq!(s.rank(4), 3);
    }
}
