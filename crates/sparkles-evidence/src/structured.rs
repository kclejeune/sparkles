//! One explicitly versioned selected-value encoding, without a floating-point tree.

use super::{RecordKey, Sha256Digest};
use crate::{Budget, BudgetKind, ControlCheck, DefaultPrimitives, Error, Primitives, Result};
use serde::Deserialize;
use sparkles_io::nesting;
use std::{borrow::Cow, collections::BTreeSet, io::Read};

/// External memory reservation hook for callers that charge JSON selection scratch
/// to a shared preparation budget.
pub trait MemoryReserve<E = Error> {
    fn add(&mut self, bytes: usize) -> std::result::Result<(), E>;
    fn remove(&mut self, bytes: usize);
}

/// The selected JSON value's exact retained UTF-8 bytes, without outer whitespace.
/// Object order, number spelling and string escapes are preserved. This is not a
/// universal semantic canonicalization, and it makes no authenticity claim.
pub const JSON_LEXICAL_UTF8_V1: &str = "urn:x-sparkles:evidence:normalization:json-lexical-utf8:1";

/// The encoding is identified by both its immutable method IRI and this version.
pub const JSON_LEXICAL_UTF8_VERSION: &str = "1";

#[doc(hidden)]
pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct SelectedJsonValue<'a, P: Primitives = DefaultPrimitives> {
    pub utf8: &'a str,
    pub digest: P::Digest,
}

/// Resolve a strict RFC 6901 pointer without reserializing JSON or rounding numbers.
/// Duplicate decoded object keys anywhere in the revision are refused, including
/// in a subtree outside the selected value. All strings must contain Unicode scalar
/// values. There are no URI-fragment pointers or append-only array selectors here.
pub fn select_json_lexical_utf8<'a>(
    source: &'a str,
    pointer: &str,
    control: &dyn ControlCheck,
) -> Result<SelectedJsonValue<'a>> {
    select_json_lexical_utf8_as(source, pointer, control)
}

#[doc(hidden)]
pub fn select_json_lexical_utf8_as<'a, P: Primitives>(
    source: &'a str,
    pointer: &str,
    control: &dyn ControlCheck,
) -> Result<SelectedJsonValue<'a, P>> {
    let mut selected = select_json_lexical_utf8_batch_with::<P, Error>(
        source,
        &[pointer],
        control,
        MEMORY_LIMIT,
        None,
    )?;
    Ok(selected.swap_remove(0))
}

/// Like [`select_json_lexical_utf8`], charging all temporary and retained selection
/// scratch directly to `reserve` instead of a separate 64 MiB counter. The caller
/// is responsible for keeping `source` charged to `reserve`.
#[doc(hidden)]
pub fn select_json_lexical_utf8_with_reserve<'a, P: Primitives, E: From<Error>>(
    source: &'a str,
    pointer: &str,
    control: &dyn ControlCheck,
    reserve: &mut dyn MemoryReserve<E>,
) -> std::result::Result<SelectedJsonValue<'a, P>, E> {
    let mut selected = select_json_lexical_utf8_batch_with::<P, E>(
        source,
        &[pointer],
        control,
        MEMORY_LIMIT,
        Some(reserve),
    )?;
    Ok(selected.swap_remove(0))
}

/// A revision is validated and traversed once for its entire set of mandatory
/// pointers. Outputs retain their input positions, including duplicate pointers.
pub fn select_json_lexical_utf8_batch<'a>(
    source: &'a str,
    pointers: &[&str],
    control: &dyn ControlCheck,
) -> Result<Vec<SelectedJsonValue<'a>>> {
    select_json_lexical_utf8_batch_limited(source, pointers, MEMORY_LIMIT, control)
}

/// [`select_json_lexical_utf8_batch`] bounded by `memory_limit` bytes.
pub fn select_json_lexical_utf8_batch_limited<'a>(
    source: &'a str,
    pointers: &[&str],
    memory_limit: usize,
    control: &dyn ControlCheck,
) -> Result<Vec<SelectedJsonValue<'a>>> {
    select_json_lexical_utf8_batch_with::<DefaultPrimitives, Error>(
        source,
        pointers,
        control,
        memory_limit,
        None,
    )
}

fn select_json_lexical_utf8_batch_with<'a, P: Primitives, E: From<Error>>(
    source: &'a str,
    pointers: &[&str],
    control: &dyn ControlCheck,
    memory_limit: usize,
    reserve: Option<&mut dyn MemoryReserve<E>>,
) -> std::result::Result<Vec<SelectedJsonValue<'a, P>>, E> {
    let selected = select_json_lexical_utf8_batch_optional_with::<P, E>(
        source,
        pointers,
        memory_limit,
        control,
        reserve,
    )?;
    selected
        .into_iter()
        .map(|value| {
            value.ok_or_else(|| {
                Error::invalid("span-mismatch: JSON Pointer does not select a retained value")
                    .into()
            })
        })
        .collect()
}

/// Like [`select_json_lexical_utf8_batch_limited`], returning `None` at positions whose
/// pointer does not select a value so callers can attribute a miss to its exact key.
#[doc(hidden)]
pub fn select_json_lexical_utf8_batch_optional<'a>(
    source: &'a str,
    pointers: &[&str],
    memory_limit: usize,
    control: &dyn ControlCheck,
) -> Result<Vec<Option<SelectedJsonValue<'a>>>> {
    select_json_lexical_utf8_batch_optional_as(source, pointers, memory_limit, control)
}

#[doc(hidden)]
pub fn select_json_lexical_utf8_batch_optional_as<'a, P: Primitives>(
    source: &'a str,
    pointers: &[&str],
    memory_limit: usize,
    control: &dyn ControlCheck,
) -> Result<Vec<Option<SelectedJsonValue<'a, P>>>> {
    select_json_lexical_utf8_batch_optional_with::<P, Error>(
        source,
        pointers,
        memory_limit,
        control,
        None,
    )
}

fn select_json_lexical_utf8_batch_optional_with<'a, P: Primitives, E: From<Error>>(
    source: &'a str,
    pointers: &[&str],
    memory_limit: usize,
    control: &dyn ControlCheck,
    reserve: Option<&mut dyn MemoryReserve<E>>,
) -> std::result::Result<Vec<Option<SelectedJsonValue<'a, P>>>, E> {
    control.check()?;
    if pointers.is_empty() {
        return Ok(Vec::new());
    }
    input_bound(source.len())?;
    let mut memory = match reserve {
        Some(res) => {
            let initial = pointers
                .iter()
                .fold(0usize, |total, pointer| total.saturating_add(pointer.len()));
            res.add(initial)?;
            Memory::External(res)
        }
        None => Memory::<E>::new(
            pointers.iter().fold(source.len(), |total, pointer| {
                total.saturating_add(pointer.len())
            }),
            memory_limit,
        )?,
    };
    memory.add(
        pointers.len().saturating_mul(
            (std::mem::size_of::<SelectedJsonValue<'_, P>>()
                + std::mem::size_of::<Option<(usize, usize)>>())
            .saturating_mul(4),
        ),
    )?;
    let trie = pointer_trie(pointers, &mut memory, control)?;
    validate_json(source, &mut memory, control)?;
    let bytes = source.as_bytes();
    let mut position = whitespace(bytes, 0, control)?;
    let mut matched = Some(0);
    let mut stack: Vec<Frame> = Vec::new();
    let mut selected = vec![None; pointers.len()];
    loop {
        control.check()?;
        let start = position;
        match bytes[position] {
            b'{' | b'[' => {
                memory.add(std::mem::size_of::<Frame>().saturating_mul(4))?;
                stack.push(Frame {
                    start,
                    matched,
                    first: true,
                    kind: if bytes[position] == b'{' {
                        Children::Object {
                            keys: BTreeSet::new(),
                            charged: 0,
                        }
                    } else {
                        Children::Array { next: 0 }
                    },
                });
                position += 1;
            }
            b'"' => {
                position = string_end(bytes, position, control)?;
                // IgnoredAny validates JSON syntax without converting numbers. Its
                // ignored strings do not require paired UTF-16 escapes, so validate
                // escaped string values separately using the string deserializer.
                let raw = &source[start..position];
                if raw.as_bytes().contains(&b'\\') {
                    let decoded = decode_string(raw, &mut memory, control)?;
                    memory.remove(decoded.capacity().saturating_add(96));
                }
                select(start, position, matched, &trie, &mut selected);
            }
            _ => {
                while position < bytes.len()
                    && !matches!(
                        bytes[position],
                        b',' | b']' | b'}' | b' ' | b'\n' | b'\r' | b'\t'
                    )
                {
                    if position.is_multiple_of(CHUNK) {
                        control.check()?;
                    }
                    position += 1;
                }
                select(start, position, matched, &trie, &mut selected);
            }
        }
        loop {
            control.check()?;
            position = whitespace(bytes, position, control)?;
            let Some(frame) = stack.last_mut() else {
                let mut values = Vec::with_capacity(selected.len());
                let mut digests = std::collections::BTreeMap::new();
                for range in selected {
                    control.check()?;
                    let Some((start, end)) = range else {
                        values.push(None);
                        continue;
                    };
                    let utf8 = &source[start..end];
                    let digest = match digests.entry((start, end)) {
                        std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            memory.add(144)?;
                            *entry.insert(P::Digest::from(
                                *Sha256Digest::of_bytes(utf8.as_bytes(), control)?.as_bytes(),
                            ))
                        }
                    };
                    values.push(Some(SelectedJsonValue { utf8, digest }));
                }
                return Ok(values);
            };
            let closing = match frame.kind {
                Children::Object { .. } => b'}',
                Children::Array { .. } => b']',
            };
            if bytes[position] == closing {
                position += 1;
                let frame = stack.pop().expect("last frame exists");
                select(frame.start, position, frame.matched, &trie, &mut selected);
                if let Children::Object { charged, .. } = frame.kind {
                    memory.remove(charged);
                }
                memory.remove(std::mem::size_of::<Frame>().saturating_mul(4));
                continue;
            }
            if !frame.first {
                // The grammar was validated before traversal, so only a comma can
                // appear between children of an open container.
                position = whitespace(bytes, position + 1, control)?;
            }
            frame.first = false;
            matched = match &mut frame.kind {
                Children::Object { keys, charged } => {
                    let end = string_end(bytes, position, control)?;
                    let key = decode_string(&source[position..end], &mut memory, control)?;
                    let key_charge = key.capacity().saturating_add(96);
                    let child = frame
                        .matched
                        .and_then(|node| trie[node].children.get(key.as_str()).copied());
                    if !keys.insert(key) {
                        return Err(Error::invalid(
                            "span-mismatch: duplicate decoded JSON object key",
                        )
                        .into());
                    }
                    *charged += key_charge;
                    position = whitespace(bytes, end, control)?;
                    position = whitespace(bytes, position + 1, control)?; // colon
                    child
                }
                Children::Array { next } => {
                    let child = frame.matched.and_then(|node| {
                        trie[node].children.get(next.to_string().as_str()).copied()
                    });
                    *next += 1;
                    child
                }
            };
            break;
        }
    }
}

#[doc(hidden)]
pub fn validate_pointer(pointer: &str, control: &dyn ControlCheck) -> Result<()> {
    control.check()?;
    input_bound(pointer.len())?;
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err(Error::invalid("JSON Pointer must be empty or start with /"));
    }
    let mut bytes = pointer.bytes().enumerate();
    while let Some((index, byte)) = bytes.next() {
        if index.is_multiple_of(CHUNK) {
            control.check()?;
        }
        if byte == b'~' && !matches!(bytes.next(), Some((_, b'0' | b'1'))) {
            return Err(Error::invalid(
                "JSON Pointer requires RFC 6901 ~0/~1 escapes",
            ));
        }
    }
    Ok(())
}

struct PointerTokens<'a> {
    tokens: Vec<Cow<'a, str>>,
    charged: usize,
}

fn pointer_tokens<'a, E: From<Error>>(
    pointer: &'a str,
    memory: &mut Memory<'_, E>,
    control: &dyn ControlCheck,
) -> std::result::Result<PointerTokens<'a>, E> {
    let mut tokens: Vec<Cow<'a, str>> = Vec::new();
    let mut charged = 0;
    if let Some(pointer) = pointer.strip_prefix('/') {
        for raw in pointer.split('/') {
            control.check()?;
            if tokens.len() == tokens.capacity() {
                let old = tokens.capacity();
                let capacity = old.saturating_mul(2).max(4);
                // Charge the new buffer while the old buffer is still alive. An
                // explicit reserve avoids an unaccounted implicit Vec growth.
                let bytes = capacity.saturating_mul(std::mem::size_of::<Cow<'_, str>>());
                memory.add(bytes)?;
                tokens.reserve_exact(capacity - old);
                let old_bytes = old.saturating_mul(std::mem::size_of::<Cow<'_, str>>());
                memory.remove(old_bytes);
                charged += bytes - old_bytes;
            }
            let token = if raw.contains('~') {
                // Both replace results can coexist. Keep only the retained key's
                // actual capacity charged after the temporary decode buffers drop.
                let scratch = raw.len().saturating_mul(2);
                memory.add(scratch)?;
                let decoded = raw.replace("~1", "/").replace("~0", "~");
                memory.remove(scratch);
                memory.add(decoded.capacity())?;
                charged += decoded.capacity();
                Cow::Owned(decoded)
            } else {
                Cow::Borrowed(raw)
            };
            tokens.push(token);
        }
    }
    Ok(PointerTokens { tokens, charged })
}

fn input_bound(len: usize) -> Result<()> {
    if len > RecordKey::MAX_BYTES {
        return Err(Error::BudgetExceeded(Budget {
            kind: BudgetKind::DecompressedBytes,
            limit: RecordKey::MAX_BYTES as u64,
            requested: len as u64,
        }));
    }
    Ok(())
}

#[derive(Default)]
struct PointerNode<'a> {
    children: std::collections::BTreeMap<Cow<'a, str>, usize>,
    outputs: Vec<usize>,
}

#[cfg(test)]
std::thread_local! {
    static TRIE_INSERTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CANCEL_TRIE_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn trie_insertion_step(control: &dyn ControlCheck) {
    let steps = TRIE_INSERTIONS.with(|steps| {
        steps.set(steps.get() + 1);
        steps.get()
    });
    if CANCEL_TRIE_AT.with(|target| target.get() == Some(steps)) {
        control.test_cancel();
    }
}

fn pointer_trie<'a, E: From<Error>>(
    pointers: &[&'a str],
    memory: &mut Memory<'_, E>,
    control: &dyn ControlCheck,
) -> std::result::Result<Vec<PointerNode<'a>>, E> {
    memory.add(std::mem::size_of::<PointerNode<'_>>().saturating_mul(4))?;
    let mut nodes = vec![PointerNode::default()];
    for (output, pointer) in pointers.iter().enumerate() {
        validate_pointer(pointer, control)?;
        let mut node = 0;
        let PointerTokens { tokens, charged } = pointer_tokens(pointer, memory, control)?;
        let mut retained_keys = 0;
        for token in tokens {
            #[cfg(test)]
            trie_insertion_step(control);
            control.check()?;
            if let Some(child) = nodes[node].children.get(token.as_ref()) {
                node = *child;
            } else {
                memory.add(
                    std::mem::size_of::<PointerNode<'_>>()
                        .saturating_mul(4)
                        .saturating_add(1024),
                )?;
                // A sparse BTreeMap allocates a complete leaf, not one small
                // entry. The per-edge allowance covers a leaf and split overhead;
                // prior edges retain their own allowance as the map grows.
                if let Cow::Owned(key) = &token {
                    retained_keys += key.capacity();
                }
                let child = nodes.len();
                nodes.push(PointerNode::default());
                nodes[node].children.insert(token, child);
                node = child;
            }
        }
        // The IntoIter and discarded duplicate keys are now gone. Only decoded
        // keys transferred into newly created edges remain part of the trie.
        memory.remove(charged - retained_keys);
        memory.add(std::mem::size_of::<usize>().saturating_mul(4))?;
        nodes[node].outputs.push(output);
    }
    Ok(nodes)
}

fn select(
    start: usize,
    end: usize,
    matched: Option<usize>,
    trie: &[PointerNode<'_>],
    selected: &mut [Option<(usize, usize)>],
) {
    if let Some(node) = matched {
        for output in &trie[node].outputs {
            selected[*output] = Some((start, end));
        }
    }
}

struct Frame {
    start: usize,
    matched: Option<usize>,
    first: bool,
    kind: Children,
}

enum Children {
    Object {
        keys: BTreeSet<String>,
        charged: usize,
    },
    Array {
        next: usize,
    },
}

fn whitespace(bytes: &[u8], mut position: usize, control: &dyn ControlCheck) -> Result<usize> {
    while position < bytes.len() && matches!(bytes[position], b' ' | b'\n' | b'\r' | b'\t') {
        if position.is_multiple_of(CHUNK) {
            control.check()?;
        }
        position += 1;
    }
    Ok(position)
}

fn string_end(bytes: &[u8], start: usize, control: &dyn ControlCheck) -> Result<usize> {
    let mut position = start + 1;
    while position < bytes.len() {
        if position.is_multiple_of(CHUNK) {
            control.check()?;
        }
        match bytes[position] {
            b'"' => return Ok(position + 1),
            b'\\' => position += 2,
            _ => position += 1,
        }
    }
    Err(Error::invalid("invalid JSON string"))
}

fn decode_string<E: From<Error>>(
    raw: &str,
    memory: &mut Memory<'_, E>,
    control: &dyn ControlCheck,
) -> std::result::Result<String, E> {
    control.check()?;
    // String parsing may temporarily grow a decode scratch allocation. Reserve
    // before allocating, then retain only the actual string and tree-node bound.
    let temporary = raw.len().saturating_mul(4).saturating_add(96);
    memory.add(temporary)?;
    let decoded: String = serde_json::from_str(raw).map_err(|_| {
        Error::invalid("span-mismatch: JSON strings require valid Unicode scalar values")
    })?;
    let retained = decoded.capacity().saturating_add(96);
    memory.remove(temporary);
    memory.add(retained)?;
    control.check()?;
    Ok(decoded)
}

enum Memory<'m, E = Error> {
    Local { used: usize, limit: usize },
    External(&'m mut dyn MemoryReserve<E>),
}
impl<E: From<Error>> Memory<'_, E> {
    fn new(bytes: usize, limit: usize) -> std::result::Result<Self, E> {
        let mut memory = Self::Local { used: 0, limit };
        memory.add(bytes)?;
        Ok(memory)
    }
    fn add(&mut self, bytes: usize) -> std::result::Result<(), E> {
        match self {
            Self::Local { used, limit } => {
                let requested = used.saturating_add(bytes);
                if requested > *limit {
                    return Err(Error::BudgetExceeded(Budget {
                        kind: BudgetKind::Memory,
                        limit: *limit as u64,
                        requested: requested as u64,
                    })
                    .into());
                }
                *used = requested;
                Ok(())
            }
            Self::External(res) => res.add(bytes),
        }
    }
    fn remove(&mut self, bytes: usize) {
        match self {
            Self::Local { used, .. } => *used = used.saturating_sub(bytes),
            Self::External(res) => res.remove(bytes),
        }
    }
    #[cfg(test)]
    fn used(&self) -> usize {
        match self {
            Self::Local { used, .. } => *used,
            Self::External(_) => 0,
        }
    }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static JSON_REVISION_VALIDATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Bounded scratch allocated by `serde_json::Deserializer::ignore_value` up to
/// `nesting::MAX_ELEMENTS` (one byte per open container, rounded up for Vec growth)
/// plus fixed parser overhead.
const VALIDATE_SCRATCH_BYTES: usize = nesting::MAX_ELEMENTS.next_power_of_two() * 2 + 2048;

fn validate_json<E: From<Error>>(
    source: &str,
    memory: &mut Memory<'_, E>,
    control: &dyn ControlCheck,
) -> std::result::Result<(), E> {
    #[cfg(test)]
    JSON_REVISION_VALIDATIONS.with(|count| count.set(count.get() + 1));
    let mut nesting = nesting::Scanner::new(nesting::Syntax::Json, nesting::MAX_ELEMENTS);
    for chunk in source.as_bytes().chunks(CHUNK) {
        control.check()?;
        nesting.feed(chunk).map_err(|_| {
            Error::invalid("span-mismatch: JSON reference exceeds the nesting bound")
        })?;
    }
    memory.add(VALIDATE_SCRATCH_BYTES)?;
    let mut reader = ControlledRead {
        bytes: source.as_bytes(),
        until_check: 0,
        control,
        failure: None,
    };
    let parsed = {
        let mut parser = serde_json::Deserializer::from_reader(&mut reader);
        serde::de::IgnoredAny::deserialize(&mut parser).and_then(|_| parser.end())
    };
    memory.remove(VALIDATE_SCRATCH_BYTES);
    if let Some(error) = reader.failure {
        return Err(error.into());
    }
    parsed.map_err(|_| Error::invalid("span-mismatch: invalid retained JSON revision"))?;
    control.check()?;
    Ok(())
}

struct ControlledRead<'a> {
    bytes: &'a [u8],
    until_check: usize,
    control: &'a dyn ControlCheck,
    failure: Option<Error>,
}
impl Read for ControlledRead<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.until_check == 0 {
            if let Err(error) = self.control.check() {
                self.failure = Some(error);
                return Err(std::io::Error::other("JSON reference interrupted"));
            }
            self.until_check = CHUNK;
        }
        let len = buffer.len().min(self.bytes.len()).min(self.until_check);
        buffer[..len].copy_from_slice(&self.bytes[..len]);
        self.bytes = &self.bytes[len..];
        self.until_check -= len;
        Ok(len)
    }
}

#[cfg(test)]
#[path = "structured_tests.rs"]
mod tests;
