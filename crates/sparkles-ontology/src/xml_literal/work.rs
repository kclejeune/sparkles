use std::borrow::{Borrow, Cow};
use std::cmp::Ordering;
use std::collections::{BTreeMap, hash_map::RandomState};
use std::convert::Infallible;
use std::hash::{BuildHasher, Hash, Hasher};
use std::rc::Rc;

pub(super) enum ParseError<E> {
    Invalid,
    Stopped(E),
}

pub(super) type ParseResult<T, W> = Result<T, ParseError<<W as Work>::Error>>;

pub(super) const CHUNK: usize = 256;
const POLL_INTERVAL: usize = 512;

pub(super) trait Work: Sized {
    type Error;
    const CONTROLLED: bool;

    fn step(&mut self, units: usize) -> ParseResult<(), Self>;

    fn find(&mut self, s: &str, needle: &str) -> ParseResult<Option<usize>, Self> {
        if !Self::CONTROLLED {
            return Ok(s.find(needle));
        }
        let mut start = 0;
        while start < s.len() {
            let next = s.ceil_char_boundary(start + CHUNK);
            // These delimiters are short ASCII strings. Keep their possible starts
            // at this chunk's end in the same search as their remaining bytes.
            let end = s.ceil_char_boundary(next + needle.len() - 1);
            let hit = s[start..end].find(needle);
            self.step(hit.map_or(end - start, |i| i + needle.len()))?;
            if let Some(i) = hit {
                return Ok(Some(start + i));
            }
            start = next;
        }
        Ok(None)
    }

    fn find_any(&mut self, s: &str, chars: &[char]) -> ParseResult<Option<usize>, Self> {
        self.scan(s, |chunk| chunk.find(chars))
    }

    fn scan(
        &mut self,
        s: &str,
        find: impl Fn(&str) -> Option<usize>,
    ) -> ParseResult<Option<usize>, Self> {
        if !Self::CONTROLLED {
            return Ok(find(s));
        }
        let mut start = 0;
        while start < s.len() {
            let end = s.ceil_char_boundary(start + CHUNK);
            let hit = find(&s[start..end]);
            self.step(hit.map_or(end - start, |i| i + 1))?;
            if let Some(i) = hit {
                return Ok(Some(start + i));
            }
            start = end;
        }
        Ok(None)
    }

    fn compare(&mut self, left: &str, right: &str) -> ParseResult<Ordering, Self> {
        if !Self::CONTROLLED {
            return Ok(left.cmp(right));
        }
        let n = left.len().min(right.len());
        for (a, b) in left.as_bytes()[..n]
            .chunks(CHUNK)
            .zip(right.as_bytes()[..n].chunks(CHUNK))
        {
            let order = a.cmp(b);
            self.step(a.len())?;
            if order != Ordering::Equal {
                return Ok(order);
            }
        }
        Ok(left.len().cmp(&right.len()))
    }
}

pub(super) struct Uncontrolled;

impl Work for Uncontrolled {
    type Error = Infallible;
    const CONTROLLED: bool = false;

    fn step(&mut self, _: usize) -> ParseResult<(), Self> {
        Ok(())
    }
}

pub(super) struct Controlled<'a, F> {
    callback: &'a mut F,
    pending: usize,
}

impl<'a, F, E> Controlled<'a, F>
where
    F: FnMut(usize) -> Result<(), E>,
{
    pub(super) fn new(callback: &'a mut F) -> Result<Self, E> {
        callback(0)?;
        Ok(Self {
            callback,
            pending: 0,
        })
    }

    pub(super) fn finish<T>(mut self, result: ParseResult<T, Self>) -> Result<Option<T>, E> {
        let result = match result {
            Ok(value) => Some(value),
            Err(ParseError::Invalid) => None,
            Err(ParseError::Stopped(error)) => return Err(error),
        };
        if self.pending != 0 {
            self.poll()?;
        }
        Ok(result)
    }

    fn poll(&mut self) -> Result<(), E> {
        (self.callback)(std::mem::take(&mut self.pending))
    }
}

impl<F, E> Work for Controlled<'_, F>
where
    F: FnMut(usize) -> Result<(), E>,
{
    type Error = E;
    const CONTROLLED: bool = true;

    fn step(&mut self, units: usize) -> ParseResult<(), Self> {
        debug_assert!(units <= CHUNK + 8);
        self.pending += units;
        if self.pending >= POLL_INTERVAL {
            self.poll().map_err(ParseError::Stopped)?;
        }
        Ok(())
    }
}

pub(super) trait KeyText {
    fn text(&self) -> &str;

    fn group(&self) -> Option<usize> {
        None
    }
}

impl KeyText for str {
    fn text(&self) -> &str {
        self
    }
}

impl KeyText for &str {
    fn text(&self) -> &str {
        self
    }
}

impl KeyText for Cow<'_, str> {
    fn text(&self) -> &str {
        self
    }
}

impl KeyText for Rc<Cow<'_, str>> {
    fn text(&self) -> &str {
        self
    }
}

impl KeyText for (Option<usize>, &str) {
    fn text(&self) -> &str {
        self.1
    }

    fn group(&self) -> Option<usize> {
        self.0
    }
}

// The original trees serve uncontrolled callers. In a controlled tree only
// fixed-size integers reach BTreeMap's infallible comparator. The fingerprint
// finds candidate keys and a fallible comparison verifies each candidate.
pub(super) enum KeyMap<K, V> {
    Ordinary(BTreeMap<K, V>),
    Controlled {
        hash: RandomState,
        entries: BTreeMap<(u64, usize), (K, V)>,
    },
}

impl<K: KeyText + Ord, V> KeyMap<K, V> {
    pub(super) fn new<W: Work>() -> Self {
        if W::CONTROLLED {
            Self::Controlled {
                hash: RandomState::new(),
                entries: BTreeMap::new(),
            }
        } else {
            Self::Ordinary(BTreeMap::new())
        }
    }

    pub(super) fn get<Q, W>(&self, key: &Q, work: &mut W) -> ParseResult<Option<&V>, W>
    where
        Q: KeyText + Ord + ?Sized,
        K: Borrow<Q>,
        W: Work,
    {
        Ok(self.get_key_value(key, work)?.map(|(_, value)| value))
    }

    pub(super) fn get_key_value<Q, W>(
        &self,
        key: &Q,
        work: &mut W,
    ) -> ParseResult<Option<(&K, &V)>, W>
    where
        Q: KeyText + Ord + ?Sized,
        K: Borrow<Q>,
        W: Work,
    {
        match self {
            Self::Ordinary(entries) => Ok(entries.get_key_value(key)),
            Self::Controlled { hash, entries } => {
                let (slot, found) = find_slot(hash, entries, key, work)?;
                Ok(found.then(|| {
                    let (key, value) = &entries[&slot];
                    (key, value)
                }))
            }
        }
    }

    pub(super) fn insert<W: Work>(
        &mut self,
        key: K,
        value: V,
        work: &mut W,
    ) -> ParseResult<Option<V>, W> {
        match self {
            Self::Ordinary(entries) => Ok(entries.insert(key, value)),
            Self::Controlled { hash, entries } => {
                let (slot, _) = find_slot(hash, entries, &key, work)?;
                Ok(entries
                    .insert(slot, (key, value))
                    .map(|(_, previous)| previous))
            }
        }
    }

    pub(super) fn remove<Q, W>(&mut self, key: &Q, work: &mut W) -> ParseResult<Option<V>, W>
    where
        Q: KeyText + Ord + ?Sized,
        K: Borrow<Q>,
        W: Work,
    {
        match self {
            Self::Ordinary(entries) => Ok(entries.remove(key)),
            Self::Controlled { hash, entries } => {
                let (slot, found) = find_slot(hash, entries, key, work)?;
                Ok(found.then(|| entries.remove(&slot).expect("located key").1))
            }
        }
    }
}

fn find_slot<K, Q, V, W>(
    hash: &RandomState,
    entries: &BTreeMap<(u64, usize), (K, V)>,
    key: &Q,
    work: &mut W,
) -> ParseResult<((u64, usize), bool), W>
where
    Q: KeyText + ?Sized,
    K: Borrow<Q>,
    W: Work,
{
    let text = key.text();
    let mut hasher = hash.build_hasher();
    key.group().hash(&mut hasher);
    text.len().hash(&mut hasher);
    for part in text.as_bytes().chunks(CHUNK) {
        hasher.write(part);
        work.step(part.len())?;
    }
    let fingerprint = hasher.finish();
    let mut next = 0;
    // The range seek and following table operation compare only integer pairs.
    // Charge by tree size even when the range contains no candidate.
    work.step(1 + entries.len().checked_ilog2().unwrap_or(0) as usize)?;
    for (&slot, (other, _)) in entries.range((fingerprint, 0)..=(fingerprint, usize::MAX)) {
        work.step(1)?;
        let other = other.borrow();
        if other.group() == key.group()
            && other.text().len() == text.len()
            && work.compare(other.text(), text)? == Ordering::Equal
        {
            return Ok((slot, true));
        }
        // Every new ordinal consumes an insertion, bounded by the input's entries.
        next = slot.1 + 1;
    }
    Ok(((fingerprint, next), false))
}
