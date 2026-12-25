//! Names and IRIs (spec F01 §3), and the facts about the caller's view that decide a
//! plan (§6.4). Both come from the same two aggregate queries, which run with the
//! caller's own options, so a class or predicate of a hidden graph never shows.

use crate::ast::{Form, Name};
use crate::compile::alg;
use crate::error::{Code, CypherError, Diagnostic, Result};
use crate::meter::Meter;
use crate::read::Reader;
use crate::settings::Settings;
use oxrdf::vocab::{rdf, rdfs, xsd};
use oxrdf::{NamedNode, Term, Variable};
use parking_lot::Mutex;
use spargebra::SparqlParser;
use spargebra::algebra::Function;
use sparkles_core::access::GraphAccess;
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::Snapshot;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock, Weak};

pub const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";

pub fn reifies() -> NamedNode {
    NamedNode::new_unchecked(RDF_REIFIES)
}

/// The part of an IRI after its last `#`, `/` or `:`.
pub fn local_name(iri: &str) -> &str {
    iri.rfind(['#', '/', ':']).map_or(iri, |i| &iri[i + 1..])
}

/// What a view holds: its classes and predicates.
#[derive(Debug, Default)]
pub struct ViewFacts {
    /// the classes with an instance, without blank nodes and `rdfs:Resource`
    classes: HashMap<String, Vec<NamedNode>>,
    /// the predicates that can be a type or a key, by local name
    predicates: HashMap<String, Vec<NamedNode>>,
    /// for each predicate, whether no subject has two values
    single: HashMap<String, bool>,
    pub has_reifiers: bool,
    /// what the numbers of a predicate need as join keys, read when a query first asks
    numbers: Mutex<HashMap<NamedNode, Numbers>>,
    /// the predicates with a node as an object, and those with a literal, read when a
    /// query first lists them
    linking: OnceLock<Vec<NamedNode>>,
    keys: OnceLock<Vec<NamedNode>>,
}

/// Which numbers a predicate has that equal another number whose double differs from
/// theirs (spec F01 §4.2).
#[derive(Clone, Copy, Debug, Default)]
pub struct Numbers {
    /// it has `xsd:float` values
    pub floats: bool,
    /// it has integers or decimals that a float rounds
    pub wide: bool,
}

impl ViewFacts {
    /// Read the facts of the reader's snapshot as its queries see it.
    pub(crate) fn read(reader: &Reader) -> Result<ViewFacts> {
        let mut out = ViewFacts::default();
        let parsed = |text: &str| -> Result<spargebra::Query> {
            Ok(SparqlParser::new()
                .parse_query(text)
                .map_err(sparkles_core::Error::from)?)
        };
        // a name is stored in a list of its local name, and with it in a table
        let mut meter = Meter::new(&reader.budget)?;
        let number = |t: &Option<Term>| match t {
            Some(Term::Literal(l)) => l.value().parse::<u64>().ok(),
            _ => None,
        };
        let predicates = parsed(
            "SELECT ?p (COUNT(*) AS ?n) (COUNT(DISTINCT ?s) AS ?d) WHERE { ?s ?p ?o } GROUP BY ?p",
        )?;
        reader.facts(&predicates, &mut |row| {
            let [Some(Term::NamedNode(p)), n, d] = row else {
                return Ok(());
            };
            meter.many(3, p.as_str().len() + 64)?;
            if p.as_str() == RDF_REIFIES {
                out.has_reifiers = true;
            } else if p.as_ref() != rdf::TYPE {
                let (n, d) = (number(n), number(d));
                out.single
                    .insert(p.as_str().to_string(), n.is_some() && n == d);
                out.predicates
                    .entry(local_name(p.as_str()).to_string())
                    .or_default()
                    .push(p.clone());
            }
            Ok(())
        })?;
        let classes = parsed(
            "SELECT DISTINCT ?c WHERE { ?s <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> ?c }",
        )?;
        reader.facts(&classes, &mut |row| {
            if let [Some(Term::NamedNode(c))] = row
                && c.as_ref() != rdfs::RESOURCE
            {
                meter.many(2, c.as_str().len() + 64)?;
                out.classes
                    .entry(local_name(c.as_str()).to_string())
                    .or_default()
                    .push(c.clone());
            }
            Ok(())
        })?;
        for v in out.classes.values_mut().chain(out.predicates.values_mut()) {
            v.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        }
        Ok(out)
    }

    /// What the numbers of `p` need as join keys.
    pub(crate) fn numbers(&self, reader: &Reader, p: &NamedNode) -> Result<Numbers> {
        if let Some(n) = self.numbers.lock().get(p) {
            return Ok(*n);
        }
        let (s, v) = (Variable::new_unchecked("s"), Variable::new_unchecked("v"));
        let having = |test: alg::E| {
            let read = alg::bgp(vec![alg::tp(s.clone(), p.clone(), v.clone())]);
            reader.any(alg::filter(read, Some(test)), &v)
        };
        let float = alg::same(
            alg::call(Function::Datatype, vec![alg::var(&v)]),
            alg::iri(&xsd::FLOAT.into_owned()),
        );
        let second = alg::spk(
            "cypherKey",
            vec![alg::var(&v), alg::boolean(false), alg::integer(1)],
        );
        let found = Numbers {
            floats: having(alg::holds(float))?,
            wide: having(alg::holds(alg::spk("cypherBound", vec![second])))?,
        };
        self.numbers.lock().insert(p.clone(), found);
        Ok(found)
    }

    /// The predicates that are a relationship type of the view.
    pub(crate) fn linking(&self, reader: &Reader) -> Result<Vec<NamedNode>> {
        self.having(reader, &self.linking, |v| {
            alg::not(alg::call(Function::IsLiteral, vec![v]))
        })
    }

    /// The predicates that are a property key of the view.
    pub(crate) fn keys(&self, reader: &Reader) -> Result<Vec<NamedNode>> {
        self.having(reader, &self.keys, |v| {
            alg::call(Function::IsLiteral, vec![v])
        })
    }

    /// The predicates that have an object which passes a test. The search for one stops
    /// at the first.
    fn having(
        &self,
        reader: &Reader,
        known: &OnceLock<Vec<NamedNode>>,
        test: impl Fn(alg::E) -> alg::E,
    ) -> Result<Vec<NamedNode>> {
        if let Some(found) = known.get() {
            return Ok(found.clone());
        }
        let (s, v) = (Variable::new_unchecked("s"), Variable::new_unchecked("v"));
        let mut meter = Meter::new(&reader.budget)?;
        let mut found = Vec::new();
        for p in self.predicates() {
            let read = alg::bgp(vec![alg::tp(s.clone(), p.clone(), v.clone())]);
            if reader.any(alg::filter(read, Some(test(alg::var(&v)))), &v)? {
                meter.many(2, p.as_str().len() + 64)?;
                found.push(p.clone());
            }
        }
        Ok(known.get_or_init(|| found).clone())
    }

    /// Whether `n.p` has at most one value for every node of the view.
    pub fn single_valued(&self, p: &NamedNode) -> bool {
        self.single.get(p.as_str()).copied().unwrap_or(true)
    }

    /// Every class that can be a label.
    pub fn classes(&self) -> impl Iterator<Item = &NamedNode> {
        self.classes.values().flatten()
    }

    /// Every predicate that can be a relationship type.
    pub fn predicates(&self) -> impl Iterator<Item = &NamedNode> {
        self.predicates.values().flatten()
    }

    pub fn uses(&self, p: &NamedNode) -> bool {
        self.single.contains_key(p.as_str())
    }

    pub fn has_class(&self, c: &NamedNode) -> bool {
        self.classes
            .get(local_name(c.as_str()))
            .is_some_and(|v| v.contains(c))
    }
}

/// What makes two requests on one snapshot see the same facts.
struct Key {
    snap: Weak<Snapshot>,
    graphs: Option<Arc<GraphAccess>>,
    scope: Vec<Vec<String>>,
    union: Option<bool>,
    asserted_only: bool,
}

impl Key {
    fn of(snap: &Arc<Snapshot>, o: &QueryOptions) -> Option<Key> {
        // entailed classes depend on rules that carry no comparable identity here
        if o.rdfs.is_some() || o.reasoning.is_some() {
            return None;
        }
        Some(Key {
            snap: Arc::downgrade(snap),
            graphs: o.graphs.clone(),
            scope: vec![
                o.default_graph_uris.clone(),
                o.named_graph_uris.clone(),
                o.default_graph_extra.clone(),
            ],
            union: o.union_default_graph,
            asserted_only: o.exclude_inferred_from_union,
        })
    }

    fn same(&self, other: &Key) -> bool {
        let view =
            |g: &Option<Arc<GraphAccess>>| g.as_ref().map(|g| (g.read.clone(), g.triples.clone()));
        self.snap.ptr_eq(&other.snap)
            && self.union == other.union
            && self.asserted_only == other.asserted_only
            && self.scope == other.scope
            && view(&self.graphs) == view(&other.graphs)
    }
}

/// The facts of the views read last, one entry per snapshot and view.
#[derive(Default)]
pub struct FactsCache {
    entries: Mutex<Vec<(Key, Arc<ViewFacts>)>>,
}

impl std::fmt::Debug for FactsCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FactsCache")
            .field("entries", &self.entries.lock().len())
            .finish()
    }
}

/// Views whose facts are kept. A dataset rarely has more access policies in use at once.
const CACHED_VIEWS: usize = 16;

impl FactsCache {
    pub(crate) fn get(&self, reader: &Reader) -> Result<Arc<ViewFacts>> {
        let Some(key) = Key::of(&reader.snap, &reader.options) else {
            return ViewFacts::read(reader).map(Arc::new);
        };
        {
            let mut entries = self.entries.lock();
            if let Some(i) = entries.iter().position(|(k, _)| k.same(&key)) {
                let hit = entries.remove(i);
                let facts = hit.1.clone();
                entries.push(hit);
                return Ok(facts);
            }
        }
        // two first requests may both read the facts, which costs time and is correct
        let facts = Arc::new(ViewFacts::read(reader)?);
        let mut entries = self.entries.lock();
        entries.retain(|(k, _)| k.snap.strong_count() > 0 && !k.same(&key));
        if entries.len() >= CACHED_VIEWS {
            entries.remove(0);
        }
        entries.push((key, facts.clone()));
        Ok(facts)
    }
}

/// The role of a name, which decides where it is looked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Label,
    Type,
    Key,
}

impl Role {
    pub fn noun(self) -> &'static str {
        match self {
            Role::Label => "label",
            Role::Type => "relationship type",
            Role::Key => "property key",
        }
    }
}

/// The names of one request: the settings, the prefixes and the view's facts.
pub struct Names {
    pub facts: Arc<ViewFacts>,
    settings: Arc<Settings>,
    namespace: Option<String>,
    prefixes: BTreeMap<String, String>,
}

impl Names {
    /// `prefixes` in order, a later declaration overriding an earlier one of its name.
    pub fn new(
        facts: Arc<ViewFacts>,
        settings: Arc<Settings>,
        namespace: Option<String>,
        prefixes: impl IntoIterator<Item = (String, String)>,
    ) -> Names {
        Names {
            facts,
            namespace: namespace.or_else(|| settings.namespace.clone()),
            settings,
            prefixes: prefixes.into_iter().collect(),
        }
    }

    fn map(&self, role: Role) -> &BTreeMap<String, String> {
        match role {
            Role::Label => &self.settings.names.labels,
            Role::Type => &self.settings.names.types,
            Role::Key => &self.settings.names.keys,
        }
    }

    fn candidates(&self, role: Role, local: &str) -> &[NamedNode] {
        let table = match role {
            Role::Label => &self.facts.classes,
            Role::Type | Role::Key => &self.facts.predicates,
        };
        table.get(local).map_or(&[], Vec::as_slice)
    }

    fn iri(name: &Name, iri: &str) -> Result<NamedNode> {
        NamedNode::new(iri).map_err(|e| {
            Diagnostic::new(
                Code::Semantic,
                "InvalidName",
                format!("`{}` is not an IRI: {e}", name.text),
            )
            .at(name.pos)
            .into()
        })
    }

    /// The IRI a name stands for, or `None` when the view has nothing of that name.
    pub fn resolve(&self, role: Role, name: &Name) -> Result<Option<NamedNode>> {
        if name.form == Form::Quoted
            && let Some(iri) = name
                .text
                .strip_prefix('<')
                .and_then(|t| t.strip_suffix('>'))
        {
            return Self::iri(name, iri).map(Some);
        }
        if name.form != Form::Bare
            && let Some((prefix, local)) = name.text.split_once(':')
        {
            match self.prefixes.get(prefix) {
                Some(ns) => return Self::iri(name, &format!("{ns}{local}")).map(Some),
                None if name.form == Form::Prefixed => {
                    return Err(Diagnostic::new(
                        Code::UnknownPrefix,
                        "UnknownPrefix",
                        format!(
                            "the prefix '{prefix}' is not declared. Add PREFIX {prefix}: <…> before the query"
                        ),
                    )
                    .at(name.pos)
                    .into());
                }
                None => {}
            }
        }
        if let Some(iri) = self.map(role).get(&name.text) {
            return Self::iri(name, iri).map(Some);
        }
        if let Some(ns) = &self.namespace {
            // a name that no IRI can hold, such as one with a space, names nothing
            return Ok(NamedNode::new(format!("{ns}{}", name.text)).ok());
        }
        match self.candidates(role, &name.text) {
            [] => Ok(None),
            [one] => Ok(Some(one.clone())),
            many => {
                let shown: Vec<String> = many.iter().map(|n| self.qualified(n)).collect();
                Err(CypherError::from(
                    Diagnostic::new(
                        Code::AmbiguousName,
                        "AmbiguousName",
                        format!(
                            "the {} '{}' is ambiguous: it can be {}",
                            role.noun(),
                            name.text,
                            shown.join(" or ")
                        ),
                    )
                    .at(name.pos)
                    .with("candidates", shown),
                ))
            }
        }
    }

    /// Whether the view has nothing for the IRI of a resolved name, so that a pattern
    /// with it cannot match.
    pub fn unused(&self, role: Role, iri: &NamedNode) -> bool {
        match role {
            Role::Label => !self.facts.has_class(iri),
            Role::Type | Role::Key => !self.facts.uses(iri),
        }
    }

    /// `prefix:local` with a declared prefix, else `<iri>`.
    fn qualified(&self, iri: &NamedNode) -> String {
        self.prefixes
            .iter()
            .filter(|(p, ns)| {
                !ns.is_empty() && !p.contains(':') && iri.as_str().starts_with(ns.as_str())
            })
            .max_by_key(|(_, ns)| ns.len())
            .map_or_else(
                || iri.to_string(),
                |(p, ns)| format!("{p}:{}", &iri.as_str()[ns.len()..]),
            )
    }

    /// The shortest name that resolves back to `iri` (§3.3).
    pub fn show(&self, role: Role, iri: &NamedNode) -> String {
        let s = iri.as_str();
        if let Some((name, _)) = self.map(role).iter().find(|(n, i)| {
            // a mapped name that reads as another form inside backticks would not
            // resolve back
            i.as_str() == s && self.plain(n)
        }) {
            return name.clone();
        }
        let local = match &self.namespace {
            Some(ns) => s.strip_prefix(ns.as_str()),
            None => Some(local_name(s)).filter(|l| self.candidates(role, l) == [iri.clone()]),
        };
        if let Some(l) = local
            && !l.is_empty()
            && !self.map(role).contains_key(l)
            && self.plain(l)
        {
            return l.to_string();
        }
        self.qualified(iri)
    }

    /// Whether `name` in backticks is a bare name.
    fn plain(&self, name: &str) -> bool {
        !(name.starts_with('<') && name.ends_with('>'))
            && name
                .split_once(':')
                .is_none_or(|(p, _)| !self.prefixes.contains_key(p))
    }
}
