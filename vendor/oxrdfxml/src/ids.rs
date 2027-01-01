//! Sparkles patch: the `rdf:ID` values of a document that is parsed in fragments.
//!
//! An `rdf:ID` may be used once in a document. The fragments are parsed at the same time,
//! so a second use can be read before the first one. Every use therefore has its place in
//! the document, which is the index of its fragment and its number in the fragment. The
//! registry keeps the first use of each value and the first use that repeats an earlier
//! one. Both are those of the whole document once the fragments up to there are complete,
//! whatever the order in which the fragments ran.

use std::collections::HashMap;
use std::collections::hash_map::{Entry, RandomState};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The maps the values are divided between, so that fragments seldom wait for each other.
const SHARDS: usize = 64;

/// A use of a value, in the order of the document.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    fragment: usize,
    number: usize,
}

pub struct SharedIds {
    hasher: RandomState,
    /// the first use of each value
    first: [Mutex<HashMap<String, Place>>; SHARDS],
    /// the first use that repeats an earlier one, and its value
    repeated: Mutex<Option<(Place, String)>>,
    /// the fragment of `repeated`, or `usize::MAX`
    repeated_in: AtomicUsize,
}

impl Default for SharedIds {
    fn default() -> Self {
        Self {
            hasher: RandomState::new(),
            first: std::array::from_fn(|_| Mutex::default()),
            repeated: Mutex::default(),
            repeated_in: AtomicUsize::new(usize::MAX),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SharedIds {
    /// Adds the use of `id` that is number `number` in `fragment`, and returns whether no
    /// use before it in the document is known.
    pub fn insert(&self, id: &str, fragment: usize, number: usize) -> bool {
        let place = Place { fragment, number };
        let shard = usize::try_from(self.hasher.hash_one(id) % SHARDS as u64).unwrap_or(0);
        let later = match lock(&self.first[shard]).entry(id.to_owned()) {
            Entry::Vacant(entry) => {
                entry.insert(place);
                return true;
            }
            Entry::Occupied(mut entry) => {
                let known = *entry.get();
                entry.insert(known.min(place));
                known.max(place)
            }
        };
        let mut repeated = lock(&self.repeated);
        if repeated.as_ref().is_none_or(|(place, _)| later < *place) {
            *repeated = Some((later, id.to_owned()));
            self.repeated_in.store(later.fragment, Ordering::Relaxed);
        }
        later != place
    }

    /// The fragment of the first known use that repeats an earlier one.
    pub fn repeated_in(&self) -> Option<usize> {
        let fragment = self.repeated_in.load(Ordering::Relaxed);
        (fragment != usize::MAX).then_some(fragment)
    }

    /// The fragment and the value of the first known use that repeats an earlier one.
    pub fn repeated(&self) -> Option<(usize, String)> {
        let repeated = lock(&self.repeated);
        let (place, id) = repeated.as_ref()?;
        Some((place.fragment, id.clone()))
    }

    /// Forgets the uses in `fragment` and the ones after it.
    pub fn release_from(&self, fragment: usize) {
        for shard in &self.first {
            lock(shard).retain(|_, place| place.fragment < fragment);
        }
        let mut repeated = lock(&self.repeated);
        if repeated
            .as_ref()
            .is_some_and(|(place, _)| place.fragment >= fragment)
        {
            *repeated = None;
            self.repeated_in.store(usize::MAX, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever the order in which three uses arrive, the second one is the repeated one.
    #[test]
    fn the_first_repeated_use_does_not_depend_on_the_order() {
        let uses = [(0, 3), (2, 0), (2, 1)];
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let ids = SharedIds::default();
            assert!(ids.insert("other", 1, 0));
            for i in order {
                ids.insert("same", uses[i].0, uses[i].1);
            }
            let (place, id) = lock(&ids.repeated).clone().expect("a repeated use");
            assert!(place == Place { fragment: 2, number: 0 }, "{order:?}");
            assert_eq!(id, "same");
            assert_eq!(ids.repeated_in(), Some(2));
            ids.release_from(2);
            assert_eq!(ids.repeated_in(), None);
            // the use before the released ones is still known
            assert!(!ids.insert("same", 2, 0));
            ids.release_from(0);
            assert!(ids.insert("same", 2, 0));
        }
    }
}
