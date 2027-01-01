//! Sparkles patch: the entities that a document type declares, and the budget that their
//! expansion is held to.
//!
//! An entity is expanded once, when it is declared, so its value holds no reference that
//! is expanded again. A short document can still describe a very large one, by entities
//! that repeat each other or by many references to one long entity. Every value is
//! therefore measured before it is expanded, and a document past a limit is refused
//! before the memory for the expansion is allocated:
//!
//! - a document declares at most [`MAX_ENTITIES`] entities,
//! - an entity expands to at most [`MAX_ENTITY_BYTES`],
//! - entities refer to each other at most [`MAX_ENTITY_DEPTH`] levels deep,
//! - the declared values and the expansions in the document take at most
//!   [`MAX_ENTITY_EXPANSION`] bytes together.
//!
//! The usual entities stand for namespaces and are short, but a large ontology refers to
//! them millions of times. An attribute value, a text or a name is therefore counted only
//! where its expansion passes [`FREE_VALUE_BYTES`] and [`FREE_GROWTH`] times what is
//! written, which keeps the uncounted part in proportion to the document. What is counted
//! does not depend on the order in which the values are read.

use crate::error::{RdfXmlParseError, RdfXmlSyntaxError};
use quick_xml::Error;
use quick_xml::escape::{resolve_xml_entity, unescape_with};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The most entities a document may declare.
pub const MAX_ENTITIES: usize = 1024;
/// The most bytes the value of one entity may take once it is expanded.
pub const MAX_ENTITY_BYTES: usize = 16 << 10;
/// The most levels that entities may refer to each other. An entity without references
/// is one level.
pub const MAX_ENTITY_DEPTH: usize = 8;
/// The most bytes that the declared values and the counted expansions of a document may
/// take together.
pub const MAX_ENTITY_EXPANSION: usize = 1 << 20;
/// An expanded value of this size or less is not counted.
const FREE_VALUE_BYTES: usize = 256;
/// An expanded value of at most this many times its written length is not counted.
const FREE_GROWTH: usize = 4;

#[derive(Clone)]
struct Entity {
    value: String,
    /// `value` with its whitespace characters as spaces, where that is different
    in_attribute: Option<String>,
    depth: usize,
}

/// The bytes counted against the expansion budget of a document, which the parsers of its
/// fragments share. They are reserved before a value is expanded, so all parsers together
/// never expand more than the budget.
pub struct Budget {
    /// what the fragments, and the part of the document before them, have reserved
    total: AtomicUsize,
    /// what each fragment has reserved, where one without an entry has reserved nothing
    spent: Mutex<Vec<usize>>,
    /// whether a reservation was refused
    over: AtomicBool,
}

impl Budget {
    /// A budget for the fragments of a document that has reserved `used` bytes before them.
    /// There is room for `fragments` of them, and it grows when there are more.
    pub fn new(fragments: usize, used: usize) -> Self {
        Self {
            total: AtomicUsize::new(used),
            spent: Mutex::new(vec![0; fragments]),
            over: AtomicBool::new(false),
        }
    }

    pub fn total(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }

    /// Whether a fragment was refused, which means that the document is.
    pub fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }

    /// Reserves `bytes` for `fragment` if the total stays within `limit`.
    fn reserve(&self, fragment: usize, bytes: usize, limit: usize) -> bool {
        // few values are counted, so the lock is seldom taken
        let mut spent = self.spent();
        let Some(sum) = self.total().checked_add(bytes).filter(|sum| *sum <= limit) else {
            self.over.store(true, Ordering::Relaxed);
            return false;
        };
        if spent.len() <= fragment {
            spent.resize(fragment + 1, 0);
        }
        spent[fragment] += bytes;
        self.total.store(sum, Ordering::Relaxed);
        true
    }

    /// Takes back what `fragment` and the ones after it have reserved.
    pub fn release_from(&self, fragment: usize) {
        let mut spent = self.spent();
        let keep = fragment.min(spent.len());
        let released: usize = spent.drain(keep..).sum();
        self.total.store(self.total() - released, Ordering::Relaxed);
        self.over.store(false, Ordering::Relaxed);
    }

    /// What each fragment has reserved. `total` changes only under this lock.
    fn spent(&self) -> MutexGuard<'_, Vec<usize>> {
        self.spent.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The entities a document type declares.
#[derive(Clone, Default)]
pub struct Entities {
    values: HashMap<String, Entity>,
    declarations: usize,
    /// the bytes of all declared values
    declared: usize,
}

impl Entities {
    pub fn resolve(&self, name: &str) -> Option<&str> {
        resolve_xml_entity(name).or_else(|| Some(self.values.get(name)?.value.as_str()))
    }

    /// What a reference in an attribute value stands for. XML 1.0 §3.3.3 replaces each
    /// whitespace character of the entity's value with a space.
    pub fn resolve_in_attribute(&self, name: &str) -> Option<&str> {
        resolve_xml_entity(name).or_else(|| {
            let entity = self.values.get(name)?;
            Some(entity.in_attribute.as_deref().unwrap_or(&entity.value))
        })
    }

    /// Expands and keeps the entity `name`, whose declared value is `raw`.
    pub fn declare(&mut self, name: &str, raw: &str) -> Result<(), RdfXmlParseError> {
        if self.declarations >= MAX_ENTITIES {
            return Err(RdfXmlSyntaxError::msg(format!(
                "The document type declares more than {MAX_ENTITIES} entities"
            ))
            .into());
        }
        let (bytes, references) = self.measure(raw);
        if references >= MAX_ENTITY_DEPTH {
            return Err(RdfXmlSyntaxError::msg(format!(
                "Entities refer to each other more than {MAX_ENTITY_DEPTH} levels deep"
            ))
            .into());
        }
        if bytes > MAX_ENTITY_BYTES {
            return Err(RdfXmlSyntaxError::msg(format!(
                "An entity expands to more than {MAX_ENTITY_BYTES} bytes"
            ))
            .into());
        }
        if self.declared + bytes > MAX_ENTITY_EXPANSION {
            return Err(exceeded().into());
        }
        let value = unescape_with(raw, |e| self.resolve(e))
            .map_err(Error::from)?
            .into_owned();
        let whitespace = ['\t', '\n', '\r'];
        let in_attribute = value
            .contains(whitespace)
            .then(|| value.replace(whitespace, " "));
        self.declarations += 1;
        self.declared += bytes;
        self.values.insert(
            name.to_owned(),
            Entity {
                value,
                in_attribute,
                depth: references + 1,
            },
        );
        Ok(())
    }

    /// Counts the expansion of `raw`, an attribute value, a text or a name in one fragment
    /// of the document, against the budget. It is called before `raw` is expanded.
    pub fn charge(
        &self,
        raw: &str,
        budget: &Budget,
        fragment: usize,
    ) -> Result<(), RdfXmlSyntaxError> {
        if self.values.is_empty() {
            return Ok(());
        }
        let free = raw.len().saturating_mul(FREE_GROWTH).max(FREE_VALUE_BYTES);
        let counted = self.measure(raw).0.saturating_sub(free);
        if counted == 0 {
            return Ok(());
        }
        if budget.reserve(fragment, counted, MAX_ENTITY_EXPANSION - self.declared) {
            Ok(())
        } else {
            Err(exceeded())
        }
    }

    /// The most bytes that `raw` takes once its references are expanded, and the depth of
    /// the deepest entity it refers to.
    fn measure(&self, raw: &str) -> (usize, usize) {
        let mut bytes = raw.len();
        let mut depth = 0;
        let mut rest = raw;
        while let Some(start) = rest.find('&') {
            rest = &rest[start + 1..];
            let Some(end) = rest.find(';') else {
                break; // the expansion refuses it
            };
            let name = &rest[..end];
            // what the reference stands for, or `None` if the expansion refuses it
            let decoded = if let Some(number) = name.strip_prefix('#') {
                character(number).map(char::len_utf8)
            } else if let Some(value) = resolve_xml_entity(name) {
                Some(value.len())
            } else if let Some(entity) = self.values.get(name) {
                depth = depth.max(entity.depth);
                Some(entity.value.len())
            } else {
                None
            };
            if let Some(decoded) = decoded {
                // the reference is `&`, the name and `;`
                bytes = (bytes - (end + 2)).saturating_add(decoded);
            }
            rest = &rest[end + 1..];
        }
        (bytes, depth)
    }
}

/// The character that `&#number;` refers to.
fn character(number: &str) -> Option<char> {
    let (digits, radix) = match number.strip_prefix('x') {
        Some(hex) => (hex, 16),
        None => (number, 10),
    };
    if digits.starts_with('+') {
        return None; // which `from_str_radix` would accept
    }
    char::from_u32(u32::from_str_radix(digits, radix).ok()?).filter(|c| *c != '\0')
}

fn exceeded() -> RdfXmlSyntaxError {
    RdfXmlSyntaxError::msg(format!(
        "The entities of the document expand to more than {MAX_ENTITY_EXPANSION} bytes"
    ))
}
