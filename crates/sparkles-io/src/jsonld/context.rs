//! Context processing, term definitions and IRI expansion (JSON-LD 1.1 API §4 and §5.2).

use super::error::{ErrorCode, JsonLdError, Result};
use super::inverse::Inverse;
use super::iri::resolve;
use super::options::Processor;
use super::value::{
    Map, has_keyword_form, has_scheme, is_blank, is_iri_or_blank, is_keyword, items, single,
};
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

/// A container mapping: a set of the seven container keywords.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Container(u8);

impl Container {
    pub(super) const NONE: Container = Container(0);
    pub(super) const LIST: Container = Container(1);
    pub(super) const SET: Container = Container(2);
    pub(super) const INDEX: Container = Container(4);
    pub(super) const LANGUAGE: Container = Container(8);
    pub(super) const ID: Container = Container(16);
    pub(super) const TYPE: Container = Container(32);
    pub(super) const GRAPH: Container = Container(64);

    pub(super) const fn and(self, other: Container) -> Container {
        Container(self.0 | other.0)
    }

    /// Whether the mapping includes any keyword of `other`.
    pub(super) fn any(self, other: Container) -> bool {
        self.0 & other.0 != 0
    }

    /// The mapping that an `@container` entry names, when its combination is allowed.
    fn parse(value: &Value) -> Option<Container> {
        let mut c = Container::NONE;
        let named = items(value);
        for v in named {
            c = c.and(match v.as_str()? {
                "@list" => Container::LIST,
                "@set" => Container::SET,
                "@index" => Container::INDEX,
                "@language" => Container::LANGUAGE,
                "@id" => Container::ID,
                "@type" => Container::TYPE,
                "@graph" => Container::GRAPH,
                _ => return None,
            });
        }
        let others = Container(c.0 & !Container::SET.0);
        let allowed = match others.0.count_ones() {
            0 | 1 => !(c.any(Container::LIST) && c.any(Container::SET)),
            2 => {
                others == Container::GRAPH.and(Container::ID)
                    || others == Container::GRAPH.and(Container::INDEX)
            }
            _ => false,
        };
        (allowed && !named.is_empty()).then_some(c)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Ltr,
    Rtl,
}

impl Direction {
    pub(super) fn parse(s: &str) -> Option<Direction> {
        match s {
            "ltr" => Some(Direction::Ltr),
            "rtl" => Some(Direction::Rtl),
            _ => None,
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Direction::Ltr => "ltr",
            Direction::Rtl => "rtl",
        }
    }
}

/// A term definition. The outer `Option` of `language` and `direction` is whether the
/// definition has the mapping, which can be null.
#[derive(Clone, Debug, Default)]
pub(super) struct TermDef {
    /// The IRI mapping, or `None` for a term that is explicitly not mapped.
    pub(super) iri: Option<String>,
    pub(super) prefix: bool,
    pub(super) protected: bool,
    pub(super) reverse: bool,
    /// The scoped context and the IRI it resolves relative context IRIs against.
    pub(super) context: Option<Rc<Value>>,
    pub(super) base_url: Option<String>,
    pub(super) container: Container,
    pub(super) type_mapping: Option<String>,
    pub(super) language: Option<Option<String>>,
    pub(super) direction: Option<Option<Direction>>,
    pub(super) index: Option<String>,
    pub(super) nest: Option<String>,
}

impl TermDef {
    /// Whether two definitions differ at most in their protection.
    fn same(&self, other: &TermDef) -> bool {
        self.iri == other.iri
            && self.prefix == other.prefix
            && self.reverse == other.reverse
            && self.context == other.context
            && self.container == other.container
            && self.type_mapping == other.type_mapping
            && self.language == other.language
            && self.direction == other.direction
            && self.index == other.index
            && self.nest == other.nest
    }
}

/// An active context.
#[derive(Debug, Default)]
pub(super) struct Context {
    pub(super) base: Option<String>,
    original_base: Option<String>,
    pub(super) vocab: Option<String>,
    pub(super) language: Option<String>,
    pub(super) direction: Option<Direction>,
    pub(super) terms: Rc<FxHashMap<String, Rc<TermDef>>>,
    /// The context to return to when a node object ends the reach of a scoped context
    /// that does not propagate.
    pub(super) previous: Option<Rc<Context>>,
    pub(super) inverse: OnceCell<Inverse>,
    /// The expansions of the keys of maps so far. Nodes repeat the same few keys.
    keys: RefCell<FxHashMap<String, Option<Rc<str>>>>,
}

/// The most entries that a cache of expanded or compacted names holds, which bounds what
/// a document with ever new names can make it use.
pub(super) const CACHED_NAMES: usize = 1 << 14;

/// What an entry of a hash map from a name takes besides the text, with the free room of
/// the table.
pub(super) const NAME_ENTRY: usize = 128;

/// A scoped context applied to an active one: the two and the scope that name it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ScopedKey {
    active: *const Context,
    local: *const Value,
    override_protected: bool,
    propagate: bool,
}

/// The result, with what the pointers of its key point to, so that no other value can
/// take their addresses while the entry lives.
pub(super) struct ScopedEntry {
    result: Rc<Context>,
    _active: Rc<Context>,
    _local: Rc<Value>,
}

impl Context {
    fn new(base: Option<String>) -> Self {
        Context {
            original_base: base.clone(),
            base,
            ..Default::default()
        }
    }

    /// A copy to change, without the inverse context of the original.
    fn derive(&self) -> Context {
        Context {
            base: self.base.clone(),
            original_base: self.original_base.clone(),
            vocab: self.vocab.clone(),
            language: self.language.clone(),
            direction: self.direction,
            terms: self.terms.clone(),
            previous: self.previous.clone(),
            inverse: OnceCell::new(),
            keys: RefCell::default(),
        }
    }

    pub(super) fn term(&self, term: &str) -> Option<&TermDef> {
        self.terms.get(term).map(Rc::as_ref)
    }

    pub(super) fn container(&self, term: Option<&str>) -> Container {
        term.and_then(|t| self.term(t))
            .map_or(Container::NONE, |d| d.container)
    }

    pub(super) fn type_mapping(&self, term: Option<&str>) -> Option<&str> {
        self.term(term?)?.type_mapping.as_deref()
    }

    /// The language and direction that a plain string of `term` has.
    pub(super) fn string_defaults(&self, term: Option<&str>) -> (Option<&str>, Option<Direction>) {
        let def = term.and_then(|t| self.term(t));
        let language = match def.and_then(|d| d.language.as_ref()) {
            Some(l) => l.as_deref(),
            None => self.language.as_deref(),
        };
        let direction = def.and_then(|d| d.direction).unwrap_or(self.direction);
        (language, direction)
    }

    /// IRI expansion outside context processing. `None` is the null of a term that is
    /// not mapped or of a reserved `@word`.
    fn expansion<'a>(
        &'a self,
        value: &'a str,
        vocab: bool,
        document_relative: bool,
    ) -> Option<Expansion<'a>> {
        if is_keyword(value) {
            return Some(Expansion::Joined(value, ""));
        }
        if has_keyword_form(value) {
            return None;
        }
        if let Some(def) = self.term(value)
            && (vocab || def.iri.as_deref().is_some_and(is_keyword))
        {
            return def.iri.as_deref().map(|iri| Expansion::Joined(iri, ""));
        }
        if let Some((prefix, suffix)) = compact_parts(value) {
            if prefix == "_" || suffix.starts_with("//") {
                return Some(Expansion::Joined(value, ""));
            }
            if let Some(def) = self.term(prefix)
                && def.prefix
                && let Some(iri) = &def.iri
            {
                return Some(Expansion::Joined(iri, suffix));
            }
            if has_scheme(value) {
                return Some(Expansion::Joined(value, ""));
            }
        }
        if vocab && let Some(v) = &self.vocab {
            return Some(Expansion::Joined(v, value));
        }
        Some(match self.base.as_deref() {
            Some(base) if document_relative => Expansion::Resolved(base, value),
            _ => Expansion::Joined(value, ""),
        })
    }
}

/// What a name expands to, before the text is made.
enum Expansion<'a> {
    /// The two parts one after the other.
    Joined(&'a str, &'a str),
    /// A reference, the second, resolved against a base.
    Resolved(&'a str, &'a str),
}

impl Expansion<'_> {
    /// At least the length of the text.
    fn size(&self) -> usize {
        match self {
            Expansion::Joined(a, b) => a.len() + b.len(),
            Expansion::Resolved(base, reference) => resolved_size(Some(base), reference),
        }
    }

    fn text(&self) -> String {
        match self {
            Expansion::Joined(a, b) => [*a, *b].concat(),
            Expansion::Resolved(base, reference) => resolve(Some(base), reference),
        }
    }
}

/// What resolving a reference takes: the result, and the path before its dot segments go.
fn resolved_size(base: Option<&str>, reference: &str) -> usize {
    2 * (base.map_or(0, str::len) + reference.len()) + 1
}

/// The parts of a possible compact IRI: around the first colon, which is not the first
/// character.
fn compact_parts(value: &str) -> Option<(&str, &str)> {
    value.split_once(':').filter(|(p, _)| !p.is_empty())
}

/// How a local context applies.
#[derive(Clone, Copy)]
pub(super) struct Scope<'a> {
    /// Redefine protected terms, as a property-scoped context may.
    pub(super) override_protected: bool,
    pub(super) propagate: bool,
    /// Follow a context that is already being loaded, up to the limit.
    validate: bool,
    /// The remote contexts being processed around this one.
    remote: &'a [String],
}

impl Scope<'_> {
    /// An `@context` in a document, and a context given to the API.
    pub(super) const LOCAL: Scope<'static> = Scope {
        override_protected: false,
        propagate: true,
        validate: true,
        remote: &[],
    };
    /// The scoped context of a property.
    pub(super) const PROPERTY: Scope<'static> = Scope {
        override_protected: true,
        ..Scope::LOCAL
    };
    /// The scoped context of a type.
    pub(super) const TYPE: Scope<'static> = Scope {
        propagate: false,
        ..Scope::LOCAL
    };
}

/// The local context whose terms are being defined.
struct Defining<'a> {
    local: &'a Map,
    /// Terms started (`false`) and finished (`true`).
    defined: FxHashMap<String, bool>,
    base_url: Option<&'a str>,
    protected: bool,
    scope: Scope<'a>,
}

impl Processor<'_> {
    /// IRI expansion outside context processing. `None` is the null of a term that is
    /// not mapped or of a reserved `@word`.
    pub(super) fn expand_iri(
        &self,
        context: &Context,
        value: &str,
        vocab: bool,
        document_relative: bool,
    ) -> Result<Option<String>> {
        let Some(expansion) = context.expansion(value, vocab, document_relative) else {
            return Ok(None);
        };
        self.charge_bytes(expansion.size() as u64)?;
        Ok(Some(expansion.text()))
    }

    /// Expand a property, a type or another string that names a term (`vocab` true and
    /// `document relative` false in the specification).
    pub(super) fn expand_vocab(&self, context: &Context, value: &str) -> Result<Option<String>> {
        self.expand_iri(context, value, true, false)
    }

    /// The expansion of the key of a map, kept for the next map that has the key.
    pub(super) fn expand_key(&self, context: &Context, key: &str) -> Result<Option<Rc<str>>> {
        if let Some(expanded) = context.keys.borrow().get(key) {
            return Ok(expanded.clone());
        }
        let expanded = self.expand_vocab(context, key)?;
        let copies = key.len() + expanded.as_ref().map_or(0, String::len) + NAME_ENTRY;
        self.charge_bytes(copies as u64)?;
        let expanded: Option<Rc<str>> = expanded.map(Into::into);
        let mut keys = context.keys.borrow_mut();
        if keys.len() < CACHED_NAMES {
            keys.insert(key.to_string(), expanded.clone());
        }
        Ok(expanded)
    }

    /// A reference in a context, resolved against the IRI of that context.
    fn resolve(&self, base: Option<&str>, reference: &str) -> Result<String> {
        self.charge_bytes(resolved_size(base, reference) as u64)?;
        Ok(resolve(base, reference))
    }

    /// The context that an operation starts with, which holds nothing but the base IRI.
    pub(super) fn initial_context(&self) -> Result<Rc<Context>> {
        let base = self.opts.base.as_ref().map_or(0, String::len);
        self.charge_bytes((size_of::<Context>() + 2 * base) as u64)?;
        Ok(Rc::new(Context::new(self.opts.base.clone())))
    }

    /// A copy of a context to change, which shares the terms until one changes.
    pub(super) fn derive(&self, context: &Context) -> Result<Context> {
        let names = [
            &context.base,
            &context.original_base,
            &context.vocab,
            &context.language,
        ];
        let names: usize = names.into_iter().flatten().map(String::len).sum();
        self.charge_bytes((size_of::<Context>() + names) as u64)?;
        Ok(context.derive())
    }

    /// The terms of a context to change, which are copied when another context has them.
    fn own_terms<'c>(
        &self,
        context: &'c mut Context,
    ) -> Result<&'c mut FxHashMap<String, Rc<TermDef>>> {
        if Rc::get_mut(&mut context.terms).is_none() {
            let names: usize = context.terms.keys().map(String::len).sum();
            self.charge_bytes((names + context.terms.len() * NAME_ENTRY) as u64)?;
        }
        Ok(Rc::make_mut(&mut context.terms))
    }

    /// The scoped context of a term definition applied to `active`. The result is kept,
    /// and with it its inverse context, since every node of a type asks for the same one.
    pub(super) fn scoped(
        &self,
        active: &Rc<Context>,
        def: Option<&TermDef>,
        scope: Scope<'_>,
    ) -> Result<Rc<Context>> {
        match def.and_then(|d| Some((d, d.context.as_ref()?))) {
            Some((d, local)) => {
                let key = ScopedKey {
                    active: Rc::as_ptr(active),
                    local: Rc::as_ptr(local),
                    override_protected: scope.override_protected,
                    propagate: scope.propagate,
                };
                if let Some(entry) = self.scoped.borrow().get(&key) {
                    return Ok(entry.result.clone());
                }
                let result = self.process_context(active, local, d.base_url.as_deref(), scope)?;
                let entry = ScopedEntry {
                    result: result.clone(),
                    _active: active.clone(),
                    _local: local.clone(),
                };
                let mut cache = self.scoped.borrow_mut();
                if cache.len() < CACHED_NAMES {
                    cache.insert(key, entry);
                }
                Ok(result)
            }
            None => Ok(active.clone()),
        }
    }

    /// The context processing algorithm: `active` updated with `local`.
    pub(super) fn process_context(
        &self,
        active: &Rc<Context>,
        local: &Value,
        base_url: Option<&str>,
        scope: Scope<'_>,
    ) -> Result<Rc<Context>> {
        self.nested(|| self.process_context_inner(active, local, base_url, scope))
    }

    fn process_context_inner(
        &self,
        active: &Rc<Context>,
        local: &Value,
        base_url: Option<&str>,
        scope: Scope<'_>,
    ) -> Result<Rc<Context>> {
        let mut result = self.derive(active)?;
        let propagate = match local.as_object().and_then(|m| m.get("@propagate")) {
            Some(Value::Bool(p)) => *p,
            _ => scope.propagate,
        };
        if !propagate && result.previous.is_none() {
            result.previous = Some(active.clone());
        }
        for context in items(local) {
            match context {
                Value::Null => {
                    if !scope.override_protected && result.terms.values().any(|d| d.protected) {
                        return Err(JsonLdError::new(
                            ErrorCode::InvalidContextNullification,
                            "a null context cannot clear protected terms",
                        ));
                    }
                    let base = result.original_base.as_ref().map_or(0, String::len);
                    self.charge_bytes((size_of::<Context>() + 2 * base) as u64)?;
                    let mut empty = Context::new(result.original_base.clone());
                    if !propagate {
                        empty.previous = Some(Rc::new(result));
                    }
                    result = empty;
                }
                Value::String(reference) => {
                    result = self.remote_context(result, reference, base_url, scope)?;
                }
                Value::Object(definition) => {
                    self.apply_definition(&mut result, definition, base_url, scope)?;
                }
                _ => {
                    return Err(JsonLdError::new(
                        ErrorCode::InvalidLocalContext,
                        "a context is a map, an IRI, null or an array of these",
                    ));
                }
            }
        }
        Ok(Rc::new(result))
    }

    /// Step 5.2: a context named by IRI.
    fn remote_context(
        &self,
        active: Context,
        reference: &str,
        base_url: Option<&str>,
        scope: Scope<'_>,
    ) -> Result<Context> {
        let iri = self.resolve(base_url, reference)?;
        if !scope.validate && scope.remote.contains(&iri) {
            return Ok(active);
        }
        if scope.remote.len() >= self.opts.limits.max_remote_contexts {
            return Err(JsonLdError::new(
                ErrorCode::ContextOverflow,
                format!(
                    "more than {} contexts load one another",
                    self.opts.limits.max_remote_contexts
                ),
            ));
        }
        let document = self.load(&iri)?;
        let loaded = loaded_context(&document.document, &iri)?;
        let names: usize = scope.remote.iter().map(String::len).sum();
        self.charge_bytes((names + (scope.remote.len() + 1) * size_of::<String>()) as u64)?;
        let mut remote = scope.remote.to_vec();
        remote.push(iri);
        let processed = self.process_context(
            &Rc::new(active),
            loaded,
            Some(&document.document_url),
            Scope {
                // the propagation of the outer context already set the previous context
                propagate: true,
                remote: &remote,
                ..scope
            },
        )?;
        match Rc::try_unwrap(processed) {
            Ok(context) => Ok(context),
            Err(shared) => self.derive(&shared),
        }
    }

    /// Steps 5.5 to 5.13: a context definition.
    fn apply_definition(
        &self,
        result: &mut Context,
        definition: &Map,
        base_url: Option<&str>,
        scope: Scope<'_>,
    ) -> Result<()> {
        // the entries of an imported context, which this definition's own replace
        let merged;
        let definition = match definition.get("@import") {
            None => definition,
            Some(import) => {
                merged = self.import(definition, import, base_url)?;
                &merged
            }
        };
        if let Some(v) = definition.get("@version")
            && v.as_f64() != Some(1.1)
        {
            return Err(JsonLdError::new(
                ErrorCode::InvalidVersionValue,
                format!("@version is {v}, not 1.1"),
            ));
        }
        if let Some(base) = definition.get("@base")
            && scope.remote.is_empty()
        {
            result.base = match base {
                Value::Null => None,
                Value::String(s) if has_scheme(s) => {
                    self.charge(base)?;
                    Some(s.clone())
                }
                Value::String(s) if result.base.is_some() => {
                    Some(self.resolve(result.base.as_deref(), s)?)
                }
                _ => {
                    return Err(JsonLdError::new(
                        ErrorCode::InvalidBaseIri,
                        format!("@base is {base}, which is neither an IRI nor null"),
                    ));
                }
            };
        }
        if let Some(vocab) = definition.get("@vocab") {
            result.vocab = match vocab {
                Value::Null => None,
                Value::String(s) => self.expand_iri(result, s, true, true)?,
                _ => {
                    return Err(JsonLdError::new(
                        ErrorCode::InvalidVocabMapping,
                        format!("@vocab is {vocab}, which is neither an IRI nor null"),
                    ));
                }
            };
        }
        if let Some(language) = definition.get("@language") {
            result.language = match language {
                Value::Null => None,
                Value::String(s) => {
                    self.charge(language)?;
                    Some(s.clone())
                }
                _ => {
                    return Err(JsonLdError::new(
                        ErrorCode::InvalidDefaultLanguage,
                        format!("@language is {language}, which is neither a string nor null"),
                    ));
                }
            };
        }
        if let Some(direction) = definition.get("@direction") {
            result.direction = parse_direction(direction)?;
        }
        if let Some(p) = definition.get("@propagate")
            && !p.is_boolean()
        {
            return Err(JsonLdError::new(
                ErrorCode::InvalidPropagateValue,
                format!("@propagate is {p}, not a boolean"),
            ));
        }
        // defining a term can copy the terms so far
        self.step((result.terms.len() + definition.len()) as u64)?;
        let protected = match definition.get("@protected") {
            None => false,
            Some(p) => protected_flag(p)?,
        };
        let mut defining = Defining {
            local: definition,
            defined: FxHashMap::default(),
            base_url,
            protected,
            scope,
        };
        for (term, _) in self.entries(definition)? {
            if !matches!(
                term.as_str(),
                "@base"
                    | "@direction"
                    | "@import"
                    | "@language"
                    | "@propagate"
                    | "@protected"
                    | "@version"
                    | "@vocab"
            ) {
                self.create_term(result, &mut defining, term)?;
            }
        }
        Ok(())
    }

    /// Step 5.6: `definition` merged into the context that its `@import` names.
    fn import(&self, definition: &Map, import: &Value, base_url: Option<&str>) -> Result<Map> {
        let Value::String(import) = import else {
            return Err(JsonLdError::new(
                ErrorCode::InvalidImportValue,
                format!("@import is {import}, not a string"),
            ));
        };
        let iri = self.resolve(base_url, import)?;
        let document = self.load(&iri)?;
        let Value::Object(imported) = loaded_context(&document.document, &iri)? else {
            return Err(JsonLdError::new(
                ErrorCode::InvalidRemoteContext,
                format!("the context imported from <{iri}> is not a map"),
            ));
        };
        if imported.contains_key("@import") {
            return Err(JsonLdError::new(
                ErrorCode::InvalidContextEntry,
                format!("the context imported from <{iri}> has an @import of its own"),
            ));
        }
        self.step(imported.len() as u64)?;
        self.charge_entries(imported)?;
        self.charge_entries(definition)?;
        let mut merged = imported.clone();
        for (k, v) in definition {
            merged.insert(k.clone(), v.clone());
        }
        Ok(merged)
    }

    /// The create term definition algorithm (§4.2).
    fn create_term(
        &self,
        active: &mut Context,
        defining: &mut Defining<'_>,
        term: &str,
    ) -> Result<()> {
        match defining.defined.get(term) {
            Some(true) => return Ok(()),
            Some(false) => {
                return Err(JsonLdError::new(
                    ErrorCode::CyclicIriMapping,
                    format!("the definition of '{term}' depends on itself"),
                ));
            }
            None => {}
        }
        self.nested(|| self.create_term_inner(active, defining, term))
    }

    fn create_term_inner(
        &self,
        active: &mut Context,
        defining: &mut Defining<'_>,
        term: &str,
    ) -> Result<()> {
        let invalid = |message: &str| {
            JsonLdError::new(
                ErrorCode::InvalidTermDefinition,
                format!("the definition of '{term}' {message}"),
            )
        };
        let bad_iri = |message: String| {
            JsonLdError::new(
                ErrorCode::InvalidIriMapping,
                format!("the definition of '{term}' {message}"),
            )
        };
        if term.is_empty() {
            return Err(invalid("has an empty name"));
        }
        // the definition, and the name where it is started, finished, stored and an IRI
        self.charge_bytes((size_of::<TermDef>() + 2 * NAME_ENTRY + 4 * term.len()) as u64)?;
        defining.defined.insert(term.to_string(), false);
        // borrowed from the local context and not from `defining`, which changes below
        let local = defining.local;
        let raw = local.get(term).unwrap_or(&Value::Null);
        if term == "@type" {
            // only its container and protection can be set
            let allowed = raw.as_object().is_some_and(|m| {
                !m.is_empty()
                    && m.iter().all(|(k, v)| match k.as_str() {
                        "@container" => {
                            v == "@set"
                                || v.as_array().is_some_and(|a| a.len() == 1 && a[0] == "@set")
                        }
                        "@protected" => true,
                        _ => false,
                    })
            });
            if !allowed {
                return Err(JsonLdError::new(
                    ErrorCode::KeywordRedefinition,
                    "a definition of @type sets only @container to @set, and @protected",
                ));
            }
        } else if is_keyword(term) {
            return Err(JsonLdError::new(
                ErrorCode::KeywordRedefinition,
                format!("the keyword {term} cannot be defined"),
            ));
        } else if has_keyword_form(term) {
            // reserved for later keywords, and ignored
            return Ok(());
        }
        let previous = if active.terms.contains_key(term) {
            self.own_terms(active)?.remove(term)
        } else {
            None
        };

        let as_map;
        let (value, simple) = match raw {
            Value::Null | Value::String(_) => {
                self.charge_map(1, 0)?;
                self.charge(raw)?;
                as_map = single("@id", raw.clone());
                (&as_map, raw.is_string())
            }
            Value::Object(m) => (m, false),
            _ => return Err(invalid("is neither a map, a string nor null")),
        };
        let mut def = TermDef {
            protected: match value.get("@protected") {
                Some(p) => protected_flag(p)?,
                None => defining.protected,
            },
            ..Default::default()
        };

        if let Some(ty) = value.get("@type") {
            let bad_type = || {
                JsonLdError::new(
                    ErrorCode::InvalidTypeMapping,
                    format!("the @type of '{term}' is {ty}, which is not an IRI"),
                )
            };
            let name = ty.as_str().ok_or_else(bad_type)?;
            let iri = self
                .expand_defining(active, defining, name)?
                .filter(|i| {
                    matches!(i.as_str(), "@id" | "@json" | "@none" | "@vocab")
                        || (has_scheme(i) && !is_blank(i))
                })
                .ok_or_else(bad_type)?;
            def.type_mapping = Some(iri);
        }

        if let Some(reverse) = value.get("@reverse") {
            if value.contains_key("@id") || value.contains_key("@nest") {
                return Err(JsonLdError::new(
                    ErrorCode::InvalidReverseProperty,
                    format!("'{term}' has @reverse beside @id or @nest"),
                ));
            }
            let Value::String(reverse) = reverse else {
                return Err(bad_iri(format!("has the @reverse {reverse}, not a string")));
            };
            if has_keyword_form(reverse) {
                return Ok(());
            }
            let iri = self
                .expand_defining(active, defining, reverse)?
                .filter(|i| is_iri_or_blank(i))
                .ok_or_else(|| bad_iri(format!("reverses '{reverse}', which is not an IRI")))?;
            def.iri = Some(iri);
            def.reverse = true;
            match value.get("@container") {
                None | Some(Value::Null) => {}
                Some(c) => {
                    def.container = Container::parse(c)
                        .filter(|c| matches!(*c, Container::SET | Container::INDEX))
                        .ok_or_else(|| {
                            JsonLdError::new(
                                ErrorCode::InvalidReverseProperty,
                                format!("the reverse property '{term}' has the container {c}"),
                            )
                        })?;
                }
            }
            def.index = self.index_mapping(active, defining, term, value, def.container)?;
            return self.finish_term(active, defining, term, def, previous);
        }

        match value.get("@id") {
            Some(id) if id.as_str() != Some(term) => match id {
                // kept, so that the term is known not to be mapped
                Value::Null => {}
                Value::String(id) => {
                    if !is_keyword(id) && has_keyword_form(id) {
                        return Ok(());
                    }
                    let iri = self
                        .expand_defining(active, defining, id)?
                        .filter(|i| is_keyword(i) || is_iri_or_blank(i))
                        .ok_or_else(|| {
                            bad_iri(format!("maps it to '{id}', which is not an IRI"))
                        })?;
                    if iri == "@context" {
                        return Err(JsonLdError::new(
                            ErrorCode::InvalidKeywordAlias,
                            format!("'{term}' cannot be an alias of @context"),
                        ));
                    }
                    let inner_colon = term
                        .char_indices()
                        .any(|(i, c)| c == ':' && i > 0 && i + 1 < term.len());
                    if inner_colon || term.contains('/') {
                        defining.defined.insert(term.to_string(), true);
                        let own = self.expand_defining(active, defining, term)?;
                        if own.as_deref() != Some(iri.as_str()) {
                            return Err(bad_iri(format!(
                                "maps it to <{iri}>, but its name expands to another IRI"
                            )));
                        }
                    }
                    def.prefix = simple
                        && !term.contains([':', '/'])
                        && (is_blank(&iri) || iri.ends_with([':', '/', '?', '#', '[', ']', '@']));
                    def.iri = Some(iri);
                }
                _ => return Err(bad_iri(format!("has the @id {id}, not a string"))),
            },
            _ => {
                if let Some((prefix, suffix)) = compact_parts(term) {
                    if local.contains_key(prefix) {
                        self.create_term(active, defining, prefix)?;
                    }
                    def.iri = Some(match active.term(prefix) {
                        Some(d) => match &d.iri {
                            Some(iri) => {
                                self.charge_bytes((iri.len() + suffix.len()) as u64)?;
                                format!("{iri}{suffix}")
                            }
                            None => term.to_string(),
                        },
                        None => term.to_string(),
                    });
                } else if term.contains('/') {
                    let iri = self
                        .expand_vocab(active, term)?
                        .filter(|i| has_scheme(i))
                        .ok_or_else(|| bad_iri("does not name an IRI".to_string()))?;
                    def.iri = Some(iri);
                } else if term == "@type" {
                    def.iri = Some("@type".to_string());
                } else if let Some(vocab) = &active.vocab {
                    self.charge_bytes((vocab.len() + term.len()) as u64)?;
                    def.iri = Some(format!("{vocab}{term}"));
                } else {
                    return Err(bad_iri(
                        "has no @id, and the context has no @vocab".to_string(),
                    ));
                }
            }
        }

        if let Some(c) = value.get("@container") {
            def.container = Container::parse(c).ok_or_else(|| {
                JsonLdError::new(
                    ErrorCode::InvalidContainerMapping,
                    format!("the container of '{term}' is {c}"),
                )
            })?;
            if def.container.any(Container::TYPE) {
                let mapping = def.type_mapping.get_or_insert_with(|| "@id".to_string());
                if mapping != "@id" && mapping != "@vocab" {
                    return Err(JsonLdError::new(
                        ErrorCode::InvalidTypeMapping,
                        format!("'{term}' is a type map, so its @type is @id or @vocab"),
                    ));
                }
            }
        }
        def.index = self.index_mapping(active, defining, term, value, def.container)?;
        if let Some(context) = value.get("@context") {
            // processed now only to find its errors, and again wherever it applies
            let scope = Scope {
                override_protected: true,
                validate: false,
                ..defining.scope
            };
            let copy = Rc::new(self.derive(active)?);
            self.process_context(&copy, context, defining.base_url, scope)
                .map_err(|e| match e {
                    e if e.is_abort() => e,
                    e => JsonLdError::new(
                        ErrorCode::InvalidScopedContext,
                        format!("in the context of '{term}': {e}"),
                    ),
                })?;
            self.charge_deep(context)?;
            self.charge_bytes(defining.base_url.map_or(0, str::len) as u64)?;
            def.context = Some(Rc::new(context.clone()));
            def.base_url = defining.base_url.map(str::to_string);
        }
        if let Some(language) = value.get("@language")
            && !value.contains_key("@type")
        {
            def.language = Some(match language {
                Value::Null => None,
                Value::String(s) => {
                    self.charge(language)?;
                    Some(s.clone())
                }
                _ => {
                    return Err(JsonLdError::new(
                        ErrorCode::InvalidLanguageMapping,
                        format!("the @language of '{term}' is {language}"),
                    ));
                }
            });
        }
        if let Some(direction) = value.get("@direction")
            && !value.contains_key("@type")
        {
            def.direction = Some(parse_direction(direction)?);
        }
        if let Some(nest) = value.get("@nest") {
            let nest = nest
                .as_str()
                .filter(|n| *n == "@nest" || !is_keyword(n))
                .ok_or_else(|| {
                    JsonLdError::new(
                        ErrorCode::InvalidNestValue,
                        format!("the @nest of '{term}' is {nest}"),
                    )
                })?;
            self.charge_bytes(nest.len() as u64)?;
            def.nest = Some(nest.to_string());
        }
        if let Some(prefix) = value.get("@prefix") {
            if term.contains([':', '/']) {
                return Err(invalid(
                    "has @prefix, but its name is a compact or relative IRI",
                ));
            }
            def.prefix = prefix.as_bool().ok_or_else(|| {
                JsonLdError::new(
                    ErrorCode::InvalidPrefixValue,
                    format!("the @prefix of '{term}' is {prefix}, not a boolean"),
                )
            })?;
            if def.prefix && def.iri.as_deref().is_some_and(is_keyword) {
                return Err(invalid("makes an alias of a keyword a prefix"));
            }
        }
        if let Some(unknown) = value.keys().find(|k| {
            !matches!(
                k.as_str(),
                "@id"
                    | "@reverse"
                    | "@container"
                    | "@context"
                    | "@direction"
                    | "@index"
                    | "@language"
                    | "@nest"
                    | "@prefix"
                    | "@protected"
                    | "@type"
            )
        }) {
            return Err(invalid(&format!("has the unknown entry '{unknown}'")));
        }
        self.finish_term(active, defining, term, def, previous)
    }

    /// Step 20: the property that indexes the values of a term.
    fn index_mapping(
        &self,
        active: &mut Context,
        defining: &mut Defining<'_>,
        term: &str,
        definition: &Map,
        container: Container,
    ) -> Result<Option<String>> {
        let Some(index) = definition.get("@index") else {
            return Ok(None);
        };
        let invalid = |message: &str| {
            JsonLdError::new(
                ErrorCode::InvalidTermDefinition,
                format!("the definition of '{term}' {message}"),
            )
        };
        let name = index
            .as_str()
            .filter(|_| container.any(Container::INDEX))
            .ok_or_else(|| invalid("has an @index without an @index container"))?;
        let is_iri = self
            .expand_defining(active, defining, name)?
            .is_some_and(|i| has_scheme(&i));
        if !is_iri {
            return Err(invalid("has an @index that is not an IRI"));
        }
        self.charge(index)?;
        Ok(Some(name.to_string()))
    }

    /// Steps 27 and 28: check the protection of the definition being replaced, and store
    /// the new one.
    fn finish_term(
        &self,
        active: &mut Context,
        defining: &mut Defining<'_>,
        term: &str,
        def: TermDef,
        previous: Option<Rc<TermDef>>,
    ) -> Result<()> {
        let def = match previous {
            Some(p) if p.protected && !defining.scope.override_protected => {
                if !p.same(&def) {
                    return Err(JsonLdError::new(
                        ErrorCode::ProtectedTermRedefinition,
                        format!("the protected term '{term}' is redefined"),
                    ));
                }
                p
            }
            _ => Rc::new(def),
        };
        self.own_terms(active)?.insert(term.to_string(), def);
        defining.defined.insert(term.to_string(), true);
        Ok(())
    }

    /// IRI expansion during context processing, which first defines the terms of the
    /// local context that `value` uses.
    fn expand_defining(
        &self,
        active: &mut Context,
        defining: &mut Defining<'_>,
        value: &str,
    ) -> Result<Option<String>> {
        if !is_keyword(value) && !has_keyword_form(value) {
            let pending = |d: &Defining<'_>, term: &str| {
                d.local.contains_key(term) && d.defined.get(term) != Some(&true)
            };
            if pending(defining, value) {
                self.create_term(active, defining, value)?;
            }
            if active.term(value).is_none()
                && let Some((prefix, suffix)) = compact_parts(value)
                && prefix != "_"
                && !suffix.starts_with("//")
                && pending(defining, prefix)
            {
                self.create_term(active, defining, prefix)?;
            }
        }
        self.expand_vocab(active, value)
    }
}

/// The `@context` entry of a loaded document.
fn loaded_context<'a>(document: &'a Value, iri: &str) -> Result<&'a Value> {
    document
        .as_object()
        .and_then(|m| m.get("@context"))
        .ok_or_else(|| {
            JsonLdError::new(
                ErrorCode::InvalidRemoteContext,
                format!("<{iri}> is not a map with an @context entry"),
            )
        })
}

fn parse_direction(value: &Value) -> Result<Option<Direction>> {
    match value {
        Value::Null => Ok(None),
        v => match v.as_str().and_then(Direction::parse) {
            Some(d) => Ok(Some(d)),
            None => Err(JsonLdError::new(
                ErrorCode::InvalidBaseDirection,
                format!("@direction is {v}, which is not \"ltr\", \"rtl\" or null"),
            )),
        },
    }
}

fn protected_flag(value: &Value) -> Result<bool> {
    value.as_bool().ok_or_else(|| {
        JsonLdError::new(
            ErrorCode::InvalidProtectedValue,
            format!("@protected is {value}, not a boolean"),
        )
    })
}
