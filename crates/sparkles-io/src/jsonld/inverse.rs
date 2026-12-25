//! Inverse contexts, term selection, and IRI and value compaction (JSON-LD 1.1 API §4.3,
//! §4.4, §6.2 and §6.3).

use super::context::{CACHED_NAMES, Container, Context, Direction, NAME_ENTRY};
use super::error::{ErrorCode, JsonLdError, Result};
use super::iri::relativize;
use super::options::Processor;
use super::value::{Map, has_keyword_form, is_blank, is_graph_object, is_scalar};
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::borrow::Cow;
use std::cell::RefCell;

/// The terms of an active context by what they can compact.
#[derive(Debug, Default)]
pub(super) struct Inverse {
    /// IRI, then container mapping, then the values a term is for.
    terms: FxHashMap<String, FxHashMap<Container, Selectors>>,
    /// The terms that can be the prefix of a compact IRI, with their IRIs.
    prefixes: Vec<(String, String)>,
    /// What the names that no term stands for compact to: properties and types, first
    /// those that hold a value and then those that hold none.
    names: [RefCell<FxHashMap<String, String>>; 2],
}

/// The term for each language or type, where the shortest and then the least term wins.
#[derive(Debug, Default)]
struct Selectors {
    language: FxHashMap<String, String>,
    types: FxHashMap<String, String>,
    any: Option<String>,
}

/// Which of the maps of [`Selectors`] a value looks in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    Language,
    Type,
    Any,
}

impl Inverse {
    fn new(context: &Context) -> Inverse {
        let mut inverse = Inverse::default();
        let default_language = language_key(context.language.as_deref(), context.direction)
            .unwrap_or(Cow::Borrowed("@none"));
        let mut terms: Vec<_> = context.terms.iter().collect();
        terms.sort_by_key(|(term, _)| (term.chars().count(), term.as_str()));
        for (term, def) in terms {
            let Some(iri) = &def.iri else { continue };
            if def.prefix {
                inverse.prefixes.push((term.clone(), iri.clone()));
            }
            let selectors = inverse
                .terms
                .entry(iri.clone())
                .or_default()
                .entry(def.container)
                .or_default();
            selectors.any.get_or_insert_with(|| term.clone());
            let mut set = |by: By, key: &str| {
                let map = match by {
                    By::Language => &mut selectors.language,
                    _ => &mut selectors.types,
                };
                map.entry(key.to_string()).or_insert_with(|| term.clone());
            };
            if def.reverse {
                set(By::Type, "@reverse");
            } else if let Some(ty) = &def.type_mapping {
                if ty == "@none" {
                    set(By::Language, "@any");
                    set(By::Type, "@any");
                } else {
                    set(By::Type, ty);
                }
            } else {
                match (&def.language, def.direction) {
                    (Some(language), direction) => {
                        let key = language_key(language.as_deref(), direction.flatten());
                        set(By::Language, key.as_deref().unwrap_or("@null"));
                    }
                    (None, Some(direction)) => {
                        let key = language_key(None, direction);
                        set(By::Language, key.as_deref().unwrap_or("@none"));
                    }
                    (None, None) => {
                        set(By::Language, &default_language);
                        set(By::Language, "@none");
                        set(By::Type, "@none");
                    }
                }
            }
        }
        inverse
    }

    /// The term selection algorithm.
    fn select(
        &self,
        iri: &str,
        containers: &[Container],
        by: By,
        preferred: &[&str],
    ) -> Option<&str> {
        let by_container = self.terms.get(iri)?;
        containers
            .iter()
            .filter_map(|c| by_container.get(c))
            .find_map(|s| {
                preferred.iter().find_map(|p| match by {
                    By::Language => s.language.get(*p).map(String::as_str),
                    By::Type => s.types.get(*p).map(String::as_str),
                    By::Any => s.any.as_deref().filter(|_| *p == "@none"),
                })
            })
    }
}

/// `en`, `en_ltr` or `_ltr` in lower case, `None` without a language and direction.
fn language_key(language: Option<&str>, direction: Option<Direction>) -> Option<Cow<'_, str>> {
    let language = language.map(|l| match l.bytes().any(|b| b.is_ascii_uppercase()) {
        true => Cow::Owned(l.to_ascii_lowercase()),
        false => Cow::Borrowed(l),
    });
    match (language, direction) {
        (l, Some(d)) => Some(format!("{}_{}", l.unwrap_or_default(), d.as_str()).into()),
        (l, None) => l,
    }
}

/// The language key of a value object, from its own entries.
fn value_language_key(value: &Map) -> Option<Cow<'_, str>> {
    language_key(
        value.get("@language").and_then(Value::as_str),
        value
            .get("@direction")
            .and_then(Value::as_str)
            .and_then(Direction::parse),
    )
}

/// Containers in order of preference. No value can go in more of them than there is room
/// for here.
struct Containers {
    all: [Container; 16],
    len: usize,
}

impl Containers {
    fn push(&mut self, c: Container) {
        self.all[self.len] = c;
        self.len += 1;
    }

    fn extend(&mut self, containers: impl IntoIterator<Item = Container>) {
        containers.into_iter().for_each(|c| self.push(c));
    }

    fn as_slice(&self) -> &[Container] {
        &self.all[..self.len]
    }
}

/// What can hold a value, in order of preference, and how to pick among the terms.
struct Selection<'v> {
    containers: Containers,
    by: By,
    value: Cow<'v, str>,
}

impl<'v> Selection<'v> {
    /// Steps 4.3 to 4.12 of IRI compaction.
    fn of(value: Option<&'v Value>, reverse: bool) -> Selection<'v> {
        use Container as C;
        let mut containers = Containers {
            all: [C::NONE; 16],
            len: 0,
        };
        let mut by = By::Language;
        let mut key = Cow::Borrowed("@null");
        let map = value.and_then(Value::as_object);
        let has = |k: &str| map.is_some_and(|m| m.contains_key(k));
        let graph = value.is_some_and(is_graph_object);
        let has_index = has("@index");
        let set = |c: C| [c, c.and(C::SET)];
        if has_index && !graph {
            containers.extend(set(C::INDEX));
        }
        if reverse {
            (by, key) = (By::Type, Cow::Borrowed("@reverse"));
            containers.push(C::SET);
        } else if let Some(list) = map.and_then(|m| m.get("@list")) {
            if !has_index {
                containers.push(C::LIST);
            }
            let list = list.as_array().map_or(&[][..], Vec::as_slice);
            (by, key) = if list.is_empty() {
                (By::Any, Cow::Borrowed("@none"))
            } else {
                list_type_or_language(list)
            };
        } else if graph {
            let (by_index, by_id) = (set(C::GRAPH.and(C::INDEX)), set(C::GRAPH.and(C::ID)));
            let has_id = has("@id");
            if has_index {
                containers.extend(by_index);
            }
            if has_id {
                containers.extend(by_id);
            }
            containers.extend(set(C::GRAPH));
            containers.push(C::SET);
            if !has_index {
                containers.extend(by_index);
            }
            if !has_id {
                containers.extend(by_id);
            }
            containers.extend(set(C::INDEX));
            (by, key) = (By::Type, Cow::Borrowed("@id"));
        } else {
            match map.filter(|m| m.contains_key("@value")) {
                Some(m) => {
                    if let Some(k) = value_language_key(m).filter(|_| !has_index) {
                        key = k;
                        containers.extend(set(C::LANGUAGE));
                    } else if let Some(ty) = m.get("@type").and_then(Value::as_str) {
                        (by, key) = (By::Type, Cow::Borrowed(ty));
                    }
                }
                None => {
                    (by, key) = (By::Type, Cow::Borrowed("@id"));
                    containers.extend(set(C::ID));
                    containers.extend(set(C::TYPE));
                }
            }
            containers.push(C::SET);
        }
        containers.push(C::NONE);
        if !has_index {
            containers.extend(set(C::INDEX));
        }
        if map.is_some_and(|m| m.len() == 1 && m.contains_key("@value")) {
            containers.extend(set(C::LANGUAGE));
        }
        Selection {
            containers,
            by,
            value: key,
        }
    }
}

/// Steps 4.7.3 to 4.7.8: the type or language that every item of a list has.
fn list_type_or_language(list: &[Value]) -> (By, Cow<'_, str>) {
    const NONE: Cow<'static, str> = Cow::Borrowed("@none");
    let mut language: Option<Cow<'_, str>> = None;
    let mut ty: Option<Cow<'_, str>> = None;
    for item in list {
        let mut item_language = NONE;
        let mut item_type = NONE;
        let value = item.as_object().filter(|m| m.contains_key("@value"));
        match value {
            Some(m) => match (value_language_key(m), m.get("@type")) {
                (Some(l), _) => item_language = l,
                (None, Some(Value::String(t))) => item_type = Cow::Borrowed(t),
                _ => item_language = Cow::Borrowed("@null"),
            },
            None => item_type = Cow::Borrowed("@id"),
        }
        match &language {
            None => language = Some(item_language),
            Some(l) if *l != item_language && value.is_some() => language = Some(NONE),
            Some(_) => {}
        }
        match &ty {
            None => ty = Some(item_type),
            Some(t) if *t != item_type => ty = Some(NONE),
            Some(_) => {}
        }
        if language.as_deref() == Some("@none") && ty.as_deref() == Some("@none") {
            break;
        }
    }
    match ty.filter(|t| t != "@none") {
        Some(t) => (By::Type, t),
        None => (By::Language, language.unwrap_or(NONE)),
    }
}

/// What a term takes in an inverse context at the most, besides the text: an entry for its
/// IRI, one for its container and three for its language or type.
const INVERSE_TERM: usize = 5 * NAME_ENTRY + 512;

impl Processor<'_> {
    fn inverse<'c>(&self, context: &'c Context) -> Result<&'c Inverse> {
        if context.inverse.get().is_none() {
            self.step(context.terms.len() as u64)?;
            let language = context.language.as_ref().map_or(0, String::len);
            for (term, def) in context.terms.iter() {
                let Some(iri) = &def.iri else { continue };
                let own = def.language.as_ref().and_then(Option::as_ref);
                let key = [Some(iri), def.type_mapping.as_ref(), own];
                let key: usize = key.into_iter().flatten().map(String::len).sum();
                let size = INVERSE_TERM + 6 * term.len() + 2 * key + language;
                self.charge_bytes(size as u64)?;
            }
        }
        Ok(context.inverse.get_or_init(|| Inverse::new(context)))
    }

    /// Compact a keyword, which only an alias can replace.
    pub(super) fn alias(&self, context: &Context, keyword: &str) -> Result<String> {
        self.compact_iri(context, keyword, None, true, false)
    }

    /// The IRI compaction algorithm. `vocab` is whether terms and the vocabulary mapping
    /// may be used, `value` is what the property holds, and `reverse` whether the
    /// property is reversed.
    pub(super) fn compact_iri(
        &self,
        context: &Context,
        iri: &str,
        value: Option<&Value>,
        vocab: bool,
        reverse: bool,
    ) -> Result<String> {
        self.step(1)?;
        let inverse = self.inverse(context)?;
        if vocab && inverse.terms.contains_key(iri) {
            let selection = Selection::of(value, reverse);
            let key = selection.value.as_ref();
            // `@reverse`, three choices for a reference, `@any` and a direction
            let mut preferred = ["@any"; 6];
            let mut len = 0;
            let mut prefer = |k| {
                preferred[len] = k;
                len += 1;
            };
            let id = value
                .and_then(|v| v.get("@id"))
                .and_then(Value::as_str)
                .filter(|_| matches!(key, "@id" | "@reverse"));
            if key == "@reverse" {
                prefer("@reverse");
            }
            match id {
                Some(id) => {
                    // a term for the node itself speaks for `@vocab`
                    let compact = self.compact_iri(context, id, None, true, false)?;
                    let term = context
                        .term(&compact)
                        .is_some_and(|d| d.iri.as_deref() == Some(id));
                    let order = if term {
                        ["@vocab", "@id", "@none"]
                    } else {
                        ["@id", "@vocab", "@none"]
                    };
                    order.into_iter().for_each(&mut prefer);
                }
                None => [key, "@none"].into_iter().for_each(&mut prefer),
            }
            prefer("@any");
            if selection.by == By::Language
                && let Some(i) = key.find('_')
            {
                prefer(&key[i..]);
            }
            let containers = selection.containers.as_slice();
            if let Some(term) = inverse.select(iri, containers, selection.by, &preferred[..len]) {
                self.charge_bytes(term.len() as u64)?;
                return Ok(term.to_string());
            }
        }
        if vocab {
            let names = &inverse.names[usize::from(value.is_none())];
            if let Some(name) = names.borrow().get(iri) {
                self.charge_bytes(name.len() as u64)?;
                return Ok(name.clone());
            }
            let name = self.compact_without_term(context, inverse, iri, value.is_none(), true)?;
            let mut names = names.borrow_mut();
            if names.len() < CACHED_NAMES {
                self.charge_bytes((NAME_ENTRY + iri.len() + name.len()) as u64)?;
                names.insert(iri.to_string(), name.clone());
            }
            return Ok(name);
        }
        self.compact_without_term(context, inverse, iri, value.is_none(), false)
    }

    /// Steps 5 to 10 of IRI compaction: by the vocabulary mapping, a prefix or the base.
    fn compact_without_term(
        &self,
        context: &Context,
        inverse: &Inverse,
        iri: &str,
        no_value: bool,
        vocab: bool,
    ) -> Result<String> {
        // the IRI, or what is left of it after the vocabulary mapping or the base
        let base = context.base.as_ref().filter(|_| !vocab);
        self.charge_bytes(2 * (iri.len() + base.map_or(0, String::len)) as u64)?;
        if vocab
            && let Some(v) = &context.vocab
            && let Some(suffix) = iri.strip_prefix(v.as_str())
            && !suffix.is_empty()
            && context.term(suffix).is_none()
        {
            return Ok(suffix.to_string());
        }
        let mut best: Option<String> = None;
        for (prefix, namespace) in &inverse.prefixes {
            let Some(suffix) = iri.strip_prefix(namespace.as_str()) else {
                continue;
            };
            if suffix.is_empty() {
                continue;
            }
            self.charge_bytes((prefix.len() + 1 + suffix.len()) as u64)?;
            let candidate = format!("{prefix}:{suffix}");
            let better = best
                .as_ref()
                .is_none_or(|b| (candidate.chars().count(), &candidate) < (b.chars().count(), b));
            let free = match context.term(&candidate) {
                None => true,
                Some(d) => no_value && d.iri.as_deref() == Some(iri),
            };
            if better && free {
                best = Some(candidate);
            }
        }
        if let Some(best) = best {
            return Ok(best);
        }
        if let Some((scheme, rest)) = iri.split_once(':')
            && !rest.starts_with("//")
            && context.term(scheme).is_some_and(|d| d.prefix)
        {
            return Err(JsonLdError::new(
                ErrorCode::IriConfusedWithPrefix,
                format!("<{iri}> would read as a compact IRI with the prefix '{scheme}'"),
            ));
        }
        if !vocab
            && !is_blank(iri)
            && let Some(base) = &context.base
        {
            // the lists of path segments, which can grow to twice what they hold, and a `../`
            // for each segment
            let slashes = |s: &str| s.bytes().filter(|b| *b == b'/').count();
            let segments = slashes(base) + slashes(iri) + 2;
            self.charge_bytes((segments * (2 * size_of::<&str>() + 3)) as u64)?;
            let relative = relativize(self, base, iri)?;
            return Ok(if has_keyword_form(&relative) {
                format!("./{relative}")
            } else {
                relative
            });
        }
        Ok(iri.to_string())
    }

    /// The value compaction algorithm for a value object or a node object with an
    /// `@id`: the value it compacts to, or `None` when it stays a map, whose entries the
    /// compaction algorithm then compacts one by one.
    pub(super) fn compact_value(
        &self,
        context: &Context,
        property: Option<&str>,
        value: &Map,
    ) -> Result<Option<Value>> {
        let mapping = context.type_mapping(property);
        // an index that the property's container does not carry would be lost
        let index_kept =
            !value.contains_key("@index") || context.container(property).any(Container::INDEX);
        if let Some(id) = value.get("@id") {
            let only = value.keys().all(|k| k == "@id" || k == "@index");
            let vocab = match mapping {
                Some("@id") => false,
                Some("@vocab") => true,
                _ => return Ok(None),
            };
            return match id.as_str().filter(|_| only && index_kept) {
                Some(id) => {
                    let id = self.compact_iri(context, id, None, vocab, false)?;
                    Ok(Some(Value::String(id)))
                }
                None => Ok(None),
            };
        }
        let Some(inner) = value.get("@value") else {
            return Ok(None);
        };
        let ty = value.get("@type").and_then(Value::as_str);
        let bare = match (ty, mapping) {
            (Some(t), Some(m)) if t == m => t == "@json" || (index_kept && is_scalar(inner)),
            (Some(_), _) | (None, Some("@none")) => false,
            // the property would give an untyped value its type
            (None, Some(m)) if !matches!(m, "@id" | "@vocab") => false,
            _ if !inner.is_string() => index_kept,
            _ => {
                let (language, direction) = context.string_defaults(property);
                let own_language = value.get("@language").and_then(Value::as_str);
                let own_direction = value.get("@direction").and_then(Value::as_str);
                let same_language = match (own_language, language) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    (None, None) => true,
                    _ => false,
                };
                index_kept
                    && same_language
                    && own_direction == direction.map(Direction::as_str)
                    && mapping.is_none()
            }
        };
        if !bare {
            return Ok(None);
        }
        self.charge_deep(inner)?;
        Ok(Some(inner.clone()))
    }
}
