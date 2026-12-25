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
use std::str;
use std::sync::atomic::{AtomicUsize, Ordering};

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

struct Entity {
    value: String,
    depth: usize,
}

/// The bytes counted against the expansion budget of a document, for each of the fragments
/// it is parsed in. Each fragment is counted by one parser.
pub struct Budget {
    total: AtomicUsize,
    spent: Box<[AtomicUsize]>,
}

impl Budget {
    pub fn new(fragments: usize) -> Self {
        Self {
            total: AtomicUsize::new(0),
            spent: (0..fragments.max(1)).map(|_| AtomicUsize::new(0)).collect(),
        }
    }

    pub fn total(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }

    /// Adds to the count of `fragment`, which stops just past the budget so that no sum
    /// overflows.
    pub fn add(&self, fragment: usize, counted: usize) {
        let spent = &self.spent[fragment];
        let before = spent.load(Ordering::Relaxed);
        let after = before.saturating_add(counted).min(MAX_ENTITY_EXPANSION + 1);
        spent.store(after, Ordering::Relaxed);
        self.total.fetch_add(after - before, Ordering::Relaxed);
    }
}

/// The entities a document type declares.
#[derive(Default)]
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
        self.declarations += 1;
        self.declared += bytes;
        self.values.insert(
            name.to_owned(),
            Entity {
                value,
                depth: references + 1,
            },
        );
        Ok(())
    }

    /// Counts the expansion of `raw`, an attribute value, a text or a name in one fragment
    /// of the document, against the budget. It is called before `raw` is expanded.
    pub fn charge(
        &self,
        raw: &[u8],
        budget: &Budget,
        fragment: usize,
    ) -> Result<(), RdfXmlSyntaxError> {
        if self.values.is_empty() {
            return Ok(());
        }
        let Ok(raw) = str::from_utf8(raw) else {
            return Ok(()); // the decoder refuses it
        };
        let free = raw.len().saturating_mul(FREE_GROWTH).max(FREE_VALUE_BYTES);
        let counted = self.measure(raw).0.saturating_sub(free);
        if counted == 0 {
            return Ok(());
        }
        budget.add(fragment, counted);
        self.check(budget, fragment)
    }

    /// Refuses `fragment` once it and the fragments before it have used up the budget,
    /// which is where a parse of the whole document is refused at the latest.
    pub fn check(&self, budget: &Budget, fragment: usize) -> Result<(), RdfXmlSyntaxError> {
        let spent: usize = budget.spent[..=fragment]
            .iter()
            .map(|s| s.load(Ordering::Relaxed))
            .sum();
        if self.declared + spent > MAX_ENTITY_EXPANSION {
            return Err(exceeded());
        }
        Ok(())
    }

    /// Whether all fragments together have used up the budget, so that the document is
    /// refused, although an earlier fragment may still hold the first error.
    pub fn is_over(&self, budget: &Budget) -> bool {
        self.declared + budget.total() > MAX_ENTITY_EXPANSION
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
