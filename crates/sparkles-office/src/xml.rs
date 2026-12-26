//! A bounded XML tree, and helpers for reading XML as a stream.
//!
//! Names are kept without their namespace prefix: the formats read here use fixed
//! prefixes in practice, and the elements the converters look for do not collide within
//! one part. A DOCTYPE is refused, since none of these formats has one, and quick-xml
//! expands only the five predefined entities and character references, so a document
//! cannot expand entities into more text.

use crate::budget::check_deadline;
use crate::{Error, Limits};
use quick_xml::Reader;
use quick_xml::escape::unescape;
use quick_xml::events::{BytesRef, BytesStart, Event};
use std::borrow::Cow;

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Child>,
}

#[derive(Clone, Debug)]
pub enum Child {
    Node(Node),
    Text(String),
}

impl Node {
    /// An attribute by its full name (`r:id`), or else by its name without prefix.
    pub fn attr(&self, name: &str) -> Option<&str> {
        let found = self.attrs.iter().find(|(k, _)| k == name).or_else(|| {
            self.attrs
                .iter()
                .find(|(k, _)| k.rsplit_once(':').is_some_and(|(_, l)| l == name))
        });
        found.map(|(_, v)| v.as_str())
    }

    /// The child elements.
    pub fn elements(&self) -> impl Iterator<Item = &Node> {
        self.children.iter().filter_map(|c| match c {
            Child::Node(n) => Some(n),
            Child::Text(_) => None,
        })
    }

    /// The first child element named `name`.
    pub fn first(&self, name: &str) -> Option<&Node> {
        self.elements().find(|n| n.name == name)
    }

    /// Every descendant element named `name`, in document order.
    pub fn descendants(&self, name: &str) -> Vec<&Node> {
        let mut out = Vec::new();
        self.collect(name, &mut out);
        out
    }

    fn collect<'a>(&'a self, name: &str, out: &mut Vec<&'a Node>) {
        for n in self.elements() {
            if n.name == name {
                out.push(n);
            }
            n.collect(name, out);
        }
    }

    /// The descendant elements named `name` that are not inside another one, in document
    /// order. A matching element's own descendants are not searched, so an element that
    /// holds another of its kind is listed once and its text is read once.
    pub fn outermost(&self, name: &str) -> Vec<&Node> {
        let mut out = Vec::new();
        self.collect_outermost(name, &mut out);
        out
    }

    fn collect_outermost<'a>(&'a self, name: &str, out: &mut Vec<&'a Node>) {
        for n in self.elements() {
            if n.name == name {
                out.push(n);
            } else {
                n.collect_outermost(name, out);
            }
        }
    }

    /// The first descendant element named `name`.
    pub fn find(&self, name: &str) -> Option<&Node> {
        for n in self.elements() {
            if n.name == name {
                return Some(n);
            }
            if let Some(f) = n.find(name) {
                return Some(f);
            }
        }
        None
    }

    /// All the text below this element, concatenated.
    pub fn text(&self) -> String {
        let mut s = String::new();
        self.push_text(&mut s);
        s
    }

    fn push_text(&self, out: &mut String) {
        for c in &self.children {
            match c {
                Child::Text(t) => out.push_str(t),
                Child::Node(n) => n.push_text(out),
            }
        }
    }
}

pub fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_string()
}

/// The most attributes an element may have. Real documents have a few dozen.
pub const MAX_ATTRS: usize = 1024;

pub fn attrs(e: &BytesStart) -> Result<Vec<(String, String)>, Error> {
    let mut out = Vec::new();
    for a in e.attributes().with_checks(false).flatten() {
        if out.len() >= MAX_ATTRS {
            return Err(Error::TooLarge(format!(
                "an XML element has more than {MAX_ATTRS} attributes"
            )));
        }
        out.push((a.key.as_ref().to_string(), text_of(&a.value).into_owned()));
    }
    Ok(out)
}

/// The text that raw XML text stands for, or the raw text when a reference in it is not one
/// of the predefined entities or a character.
pub fn text_of(raw: &str) -> Cow<'_, str> {
    unescape(raw).unwrap_or(Cow::Borrowed(raw))
}

/// Append a reference as it was written. The reader gives each reference in text as an
/// event of its own, between the text before and after it.
pub fn push_raw_reference(name: &BytesRef, out: &mut String) {
    out.push('&');
    out.push_str(name);
    out.push(';');
}

/// Append the character a reference in text stands for.
pub fn push_reference(name: &BytesRef, out: &mut String) {
    let mut raw = String::with_capacity(name.len() + 2);
    push_raw_reference(name, &mut raw);
    out.push_str(&text_of(&raw));
}

fn too_many(limits: &Limits) -> Error {
    Error::TooLarge(format!(
        "an XML part has more than {} elements, attributes and text nodes",
        limits.max_nodes
    ))
}

fn corrupt(e: impl std::fmt::Display) -> Error {
    Error::Corrupt(format!("the XML cannot be read: {e}"))
}

/// The bytes of a part as UTF-8, with a replacement character for each invalid sequence,
/// since the reader refuses a document with one.
pub fn utf8(bytes: &[u8]) -> Cow<'_, str> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    String::from_utf8_lossy(bytes)
}

/// A reader over the text of a part.
pub fn reader(part: &str) -> Reader<&[u8]> {
    let mut r = Reader::from_str(part);
    // a `&` that starts no reference is read as the text it is
    r.config_mut().allow_dangling_amp = true;
    r
}

/// Parse a part into a tree under the limits.
pub fn parse(bytes: &[u8], limits: &Limits) -> Result<Node, Error> {
    let part = utf8(bytes);
    let mut r = reader(&part);
    let mut buf = Vec::new();
    // the raw text read since the last markup, which becomes one text child
    let mut run = String::new();
    let mut stack: Vec<Node> = vec![Node::default()];
    let mut nodes = 0usize;
    let mut events = 0u32;
    loop {
        if events.is_multiple_of(1024) {
            check_deadline(limits.deadline)?;
        }
        events = events.wrapping_add(1);
        let ev = r.read_event_into(&mut buf).map_err(corrupt)?;
        match &ev {
            Event::Text(t) => run.push_str(t),
            Event::GeneralRef(name) => push_raw_reference(name, &mut run),
            _ if run.is_empty() => {}
            _ => {
                let s = text_of(&run);
                if !(s.trim().is_empty() && s.contains(['\n', '\r']))
                    && let Some(top) = stack.last_mut()
                {
                    // a text child costs a slot of the tree like an element does
                    nodes += 1;
                    if nodes > limits.max_nodes {
                        return Err(too_many(limits));
                    }
                    top.children.push(Child::Text(s.into_owned()));
                }
                run.clear();
            }
        }
        match ev {
            Event::Start(e) => {
                let attrs = attrs(&e)?;
                // each attribute counts as a node, so that wide elements are bounded too
                nodes += 1 + attrs.len();
                if nodes > limits.max_nodes || stack.len() > limits.max_depth {
                    return Err(Error::TooLarge(format!(
                        "an XML part has more than {} elements or is nested deeper than {}",
                        limits.max_nodes, limits.max_depth
                    )));
                }
                stack.push(Node {
                    name: local(e.name().as_ref()),
                    attrs,
                    children: Vec::new(),
                });
            }
            Event::Empty(e) => {
                let attrs = attrs(&e)?;
                nodes += 1 + attrs.len();
                if nodes > limits.max_nodes {
                    return Err(Error::TooLarge(format!(
                        "an XML part has more than {} elements",
                        limits.max_nodes
                    )));
                }
                let n = Node {
                    name: local(e.name().as_ref()),
                    attrs,
                    children: Vec::new(),
                };
                if let Some(top) = stack.last_mut() {
                    top.children.push(Child::Node(n));
                }
            }
            Event::End(_) => {
                if stack.len() < 2 {
                    return Err(corrupt("an end tag without a start tag"));
                }
                let n = stack.pop().expect("checked");
                if let Some(top) = stack.last_mut() {
                    top.children.push(Child::Node(n));
                }
            }
            Event::CData(c) => {
                let s = c.to_string();
                if let Some(top) = stack.last_mut() {
                    nodes += 1;
                    if nodes > limits.max_nodes {
                        return Err(too_many(limits));
                    }
                    top.children.push(Child::Text(s));
                }
            }
            Event::DocType(_) => return Err(corrupt("a DOCTYPE is not allowed")),
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if stack.len() != 1 {
        return Err(corrupt("the document ends inside an element"));
    }
    let root = stack.pop().expect("one");
    root.children
        .into_iter()
        .find_map(|c| match c {
            Child::Node(n) => Some(n),
            Child::Text(_) => None,
        })
        .ok_or_else(|| corrupt("the part has no root element"))
}
