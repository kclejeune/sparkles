//! The graphs a materialization reads: data graphs, ontology graphs, and the graphs that
//! their `owl:imports` lead to.
//!
//! The reasoner reads the union of the triples of these graphs. A blank node that occurs
//! in two of them is one node, as in the union default graph. An import `?o owl:imports
//! <I>` in an input graph resolves, after the location mapping turns `I` into `L`, to the
//! named graph `I`, or else the named graph `L`. With [`ImportMode::Fetch`],
//! [`fetch_imports`] loads a missing one from `L` into the graph `I` beforehand, under the
//! rules of `LOAD`, so later runs find the copy in the dataset (Jena's
//! `OntDocumentManager` reads imports from the location its `LocationMapper` gives, and
//! keeps them in a model cache).

use crate::INFERRED_GRAPH;
use crate::budget::{Budget, BudgetFailure, Held, WorkingWarnings, table_bytes, table_grown};
use anyhow::Context as _;
use oxrdf::Term;
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use sparkles_core::access::GraphAccess;
use sparkles_core::id::{self, Id, Tag};
use sparkles_core::index::Perm;
use sparkles_core::sparql::reasoning::SessionPolicy;
use sparkles_core::store::{Chunk, Snapshot, Store, TermKind};
use sparkles_incremental::footprint::{FGraph, Footprint};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

/// `owl:imports`
pub const OWL_IMPORTS: &str = "http://www.w3.org/2002/07/owl#imports";

/// Default number of distinct imports one run follows and fetches.
pub const MAX_IMPORTS: usize = 100;
/// Hard limit for a materialization, including refreshes.
pub const IMPORT_CEILING: usize = 1000;

fn default_max_imports() -> usize {
    MAX_IMPORTS
}
fn default_limit(limit: &usize) -> bool {
    *limit == MAX_IMPORTS
}

/// A graph of the dataset: the default graph or a named graph. Its text form is `default`
/// or the graph's IRI.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GraphRef {
    Default,
    Named(String),
}

impl GraphRef {
    /// `default`, or an absolute IRI.
    pub fn parse(s: &str) -> Result<GraphRef, String> {
        if s == "default" {
            return Ok(GraphRef::Default);
        }
        oxrdf::NamedNode::new(s).map_err(|e| format!("graph '{s}': {e}"))?;
        Ok(GraphRef::Named(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        match self {
            GraphRef::Default => "default",
            GraphRef::Named(g) => g,
        }
    }

    /// This graph reference as a shared incremental [`FGraph`].
    pub fn to_fgraph(&self) -> FGraph {
        match self {
            GraphRef::Default => FGraph::Default,
            GraphRef::Named(g) => {
                FGraph::Graph(Term::NamedNode(oxrdf::NamedNode::new_unchecked(g.clone())))
            }
        }
    }

    /// Recover a [`GraphRef`] from a shared incremental [`FGraph`], when it names a
    /// concrete default or named graph.
    pub fn from_fgraph(g: &FGraph) -> Option<GraphRef> {
        match g {
            FGraph::Default => Some(GraphRef::Default),
            FGraph::Graph(Term::NamedNode(n)) => Some(GraphRef::Named(n.as_str().to_string())),
            _ => None,
        }
    }

    /// The graph's id in a snapshot, if it has quads there.
    pub fn id(&self, snap: &Snapshot) -> Option<Id> {
        self.try_id(snap).unwrap_or(None)
    }

    /// [`id`](Self::id), with an error when the index cannot say whether the graph has
    /// quads, rather than counting it absent.
    pub fn try_id(&self, snap: &Snapshot) -> sparkles_core::Result<Option<Id>> {
        match self {
            GraphRef::Default => Ok(Some(Id::DEFAULT_GRAPH)),
            GraphRef::Named(g) => {
                let Some(id) = snap.lookup_iri(g) else {
                    return Ok(None);
                };
                Ok((snap.count(Perm::Gspo, &[id.0])? > 0).then_some(id))
            }
        }
    }

    /// Controlled [`id`](Self::id) that admits IRI lookup scratch against
    /// `budget` and polls `check`.
    fn try_id_controlled(&self, snap: &Snapshot, ctrl: &Control<'_>) -> anyhow::Result<Option<Id>> {
        ctrl.check()?;
        match self {
            GraphRef::Default => Ok(Some(Id::DEFAULT_GRAPH)),
            GraphRef::Named(g) => {
                let Some(id) = lookup_iri_controlled(snap, g, ctrl)? else {
                    return Ok(None);
                };
                Ok(has_quads_controlled(snap, id, ctrl)?.then_some(id))
            }
        }
    }
}

struct Control<'a> {
    budget: &'a Arc<Budget>,
    check: std::cell::RefCell<&'a mut dyn FnMut() -> anyhow::Result<()>>,
}

impl Control<'_> {
    fn check(&self) -> anyhow::Result<()> {
        (self.check.borrow_mut())()
    }
}

fn lookup_iri_controlled(
    snap: &Snapshot,
    iri: &str,
    ctrl: &Control<'_>,
) -> anyhow::Result<Option<Id>> {
    ctrl.check()?;
    let len = iri
        .len()
        .checked_add(1)
        .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
    let mut key_held = match Held::try_new_exact(ctrl.budget, len) {
        Ok(held) => held,
        Err(err) => {
            ctrl.check()?;
            return Err(err.into());
        }
    };
    let mut key = Vec::with_capacity(len);
    if key.capacity() > len
        && let Err(err) = key_held.try_grow(key.capacity() - len)
    {
        ctrl.check()?;
        return Err(err.into());
    }
    key.push(b'<');
    key.extend_from_slice(iri.as_bytes());
    snap.lookup_key_controlled(&key, |_, _| Ok(()), |_| Ok(()), || ctrl.check())
}

enum ImportObject {
    Iri(String),
    NonIri(Term),
}

fn admit_string(s: &str, ctrl: &Control<'_>) -> anyhow::Result<(String, Held)> {
    ctrl.check()?;
    let len = s.len();
    let mut held = match Held::try_new_exact(ctrl.budget, len) {
        Ok(held) => held,
        Err(err) => {
            ctrl.check()?;
            return Err(err.into());
        }
    };
    let mut out = String::with_capacity(len);
    if out.capacity() > len
        && let Err(err) = held.try_grow(out.capacity() - len)
    {
        ctrl.check()?;
        return Err(err.into());
    }
    out.push_str(s);
    Ok((out, held))
}

fn push_warning(
    warnings: &mut WorkingWarnings,
    args: std::fmt::Arguments<'_>,
    ctrl: &Control<'_>,
) -> anyhow::Result<()> {
    ctrl.check()?;
    if let Err(err) = warnings.push_fmt(args) {
        ctrl.check()?;
        return Err(err.into());
    }
    Ok(())
}

fn push_vec_controlled<T>(
    vec: &mut Vec<T>,
    value: T,
    held: &mut Held,
    ctrl: &Control<'_>,
) -> anyhow::Result<()> {
    let old_cap = vec.capacity();
    let elem = std::mem::size_of::<T>();
    let next_cap = sparkles_budget::sizes::vec_grown(old_cap, vec.len(), 1, elem);
    if next_cap != old_cap {
        let next_bytes = next_cap
            .checked_mul(elem)
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let mut grow = match Held::try_new_exact(ctrl.budget, next_bytes) {
            Ok(h) => h,
            Err(err) => {
                ctrl.check()?;
                return Err(err.into());
            }
        };
        vec.reserve_exact(next_cap - vec.len());
        let actual = vec
            .capacity()
            .checked_mul(elem)
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        if actual > next_bytes {
            if let Err(err) = grow.try_grow(actual - next_bytes) {
                ctrl.check()?;
                return Err(err.into());
            }
        } else {
            grow.shrink(next_bytes - actual);
        }
        held.try_merge(&mut grow)?;
        held.shrink(old_cap * elem);
    }
    vec.push(value);
    Ok(())
}

fn push_deque_controlled<T>(
    deque: &mut VecDeque<T>,
    value: T,
    held: &mut Held,
    ctrl: &Control<'_>,
) -> anyhow::Result<()> {
    if deque.len() == deque.capacity() {
        let old_cap = deque.capacity();
        let next_cap = old_cap
            .checked_mul(2)
            .map(|n| n.max(4))
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let next_bytes = next_cap
            .checked_mul(std::mem::size_of::<T>())
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        let mut grow = match Held::try_new_exact(ctrl.budget, next_bytes) {
            Ok(h) => h,
            Err(err) => {
                ctrl.check()?;
                return Err(err.into());
            }
        };
        deque.reserve(1);
        let actual = deque
            .capacity()
            .checked_mul(std::mem::size_of::<T>())
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        if actual > next_bytes {
            if let Err(err) = grow.try_grow(actual - next_bytes) {
                ctrl.check()?;
                return Err(err.into());
            }
        } else {
            grow.shrink(next_bytes - actual);
        }
        held.try_merge(&mut grow)?;
        held.shrink(old_cap * std::mem::size_of::<T>());
    }
    deque.push_back(value);
    Ok(())
}

fn insert_id_set_controlled(
    set: &mut FxHashSet<Id>,
    id: Id,
    held: &mut Held,
    ctrl: &Control<'_>,
) -> anyhow::Result<bool> {
    if set.contains(&id) {
        return Ok(false);
    }
    let old_cap = set.capacity();
    let next_cap = table_grown(old_cap, set.len(), 1);
    if next_cap != old_cap {
        let elem = std::mem::size_of::<Id>();
        let old_bytes = table_bytes(old_cap, elem);
        let next_bytes = table_bytes(next_cap, elem);
        let mut grow = match Held::try_new_exact(ctrl.budget, next_bytes) {
            Ok(h) => h,
            Err(err) => {
                ctrl.check()?;
                return Err(err.into());
            }
        };
        set.reserve(1);
        let actual = table_bytes(set.capacity(), elem);
        if actual > next_bytes {
            if let Err(err) = grow.try_grow(actual - next_bytes) {
                ctrl.check()?;
                return Err(err.into());
            }
        } else {
            grow.shrink(next_bytes - actual);
        }
        held.try_merge(&mut grow)?;
        held.shrink(old_bytes);
    }
    Ok(set.insert(id))
}

fn has_quads_controlled(snap: &Snapshot, id: Id, ctrl: &Control<'_>) -> anyhow::Result<bool> {
    ctrl.check()?;
    Ok(snap.count(Perm::Gspo, &[id.0])? > 0)
}

fn decode_iri_controlled(
    snap: &Snapshot,
    id: Id,
    ctrl: &Control<'_>,
) -> anyhow::Result<Option<(String, Held)>> {
    ctrl.check()?;
    let decode_key = |key: &[u8]| -> anyhow::Result<Option<(String, Held)>> {
        if let Some(iri_bytes) = key.strip_prefix(b"<")
            && let Ok(iri) = std::str::from_utf8(iri_bytes)
        {
            return admit_string(iri, ctrl).map(Some);
        }
        Ok(None)
    };
    match id.tag() {
        Tag::Vocab => {
            if !snap.generation.vocab.is_iri(id) {
                return Ok(None);
            }
            let scratch = std::cell::RefCell::new(Held::new(ctrl.budget));
            Ok(snap
                .generation
                .vocab
                .get_with_controlled_capacity_checked(
                    snap.generation.vocab.rank_or_end(id),
                    |old, new| -> anyhow::Result<()> {
                        if let Err(err) = scratch.borrow_mut().try_set(old.saturating_add(new)) {
                            ctrl.check()?;
                            return Err(err.into());
                        }
                        Ok(())
                    },
                    |capacity| -> anyhow::Result<()> {
                        if let Err(err) = scratch.borrow_mut().try_set(capacity) {
                            ctrl.check()?;
                            return Err(err.into());
                        }
                        Ok(())
                    },
                    |_| ctrl.check(),
                    decode_key,
                )?
                .flatten())
        }
        Tag::Delta => snap.generation.dvocab.with(|vocab| {
            let Some(key) = vocab.get(id.payload()) else {
                return Ok(None);
            };
            decode_key(key)
        }),
        _ => Ok(None),
    }
}

fn decode_import_object_controlled(
    snap: &Snapshot,
    id: Id,
    need_non_iri: bool,
    ctrl: &Control<'_>,
) -> anyhow::Result<Option<(ImportObject, Held)>> {
    ctrl.check()?;
    if !need_non_iri {
        return Ok(decode_iri_controlled(snap, id, ctrl)?
            .map(|(iri, held)| (ImportObject::Iri(iri), held)));
    }
    let decode_key = |key: &[u8]| -> anyhow::Result<(ImportObject, Held)> {
        if let Some(iri_bytes) = key.strip_prefix(b"<")
            && let Ok(iri) = std::str::from_utf8(iri_bytes)
        {
            let (s, held) = admit_string(iri, ctrl)?;
            return Ok((ImportObject::Iri(s), held));
        }
        let bytes = usize::try_from(id::key_decode_bytes(key)?).unwrap_or(usize::MAX);
        let held = match Held::try_new_exact(ctrl.budget, bytes) {
            Ok(held) => held,
            Err(err) => {
                ctrl.check()?;
                return Err(err.into());
            }
        };
        ctrl.check()?;
        Ok((ImportObject::NonIri(id::key_to_term(key)), held))
    };
    match id.tag() {
        Tag::Vocab => {
            let scratch = std::cell::RefCell::new(Held::new(ctrl.budget));
            snap.generation.vocab.get_with_controlled_capacity_checked(
                snap.generation.vocab.rank_or_end(id),
                |old, new| -> anyhow::Result<()> {
                    if let Err(err) = scratch.borrow_mut().try_set(old.saturating_add(new)) {
                        ctrl.check()?;
                        return Err(err.into());
                    }
                    Ok(())
                },
                |capacity| -> anyhow::Result<()> {
                    if let Err(err) = scratch.borrow_mut().try_set(capacity) {
                        ctrl.check()?;
                        return Err(err.into());
                    }
                    Ok(())
                },
                |_| ctrl.check(),
                decode_key,
            )
        }
        Tag::Delta => snap.generation.dvocab.with(|vocab| {
            let Some(key) = vocab.get(id.payload()) else {
                return Ok(None);
            };
            decode_key(key).map(Some)
        }),
        _ => {
            let Some(term) = snap.term(id) else {
                return Ok(None);
            };
            let bytes = match &term {
                Term::BlankNode(b) => b.as_str().len(),
                Term::Literal(l) => l.value().len(),
                Term::NamedNode(n) => n.as_str().len(),
                Term::Triple(_) => 64,
            }
            .saturating_add(std::mem::size_of::<Term>());
            let held = match Held::try_new_exact(ctrl.budget, bytes) {
                Ok(held) => held,
                Err(err) => {
                    ctrl.check()?;
                    return Err(err.into());
                }
            };
            Ok(Some((ImportObject::NonIri(term), held)))
        }
    }
}

impl Serialize for GraphRef {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for GraphRef {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<GraphRef, D::Error> {
        let s = String::deserialize(d)?;
        GraphRef::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// What a run does with `owl:imports`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportMode {
    /// ignore them
    None,
    /// follow them to graphs of the dataset
    #[default]
    Dataset,
    /// also fetch the missing ones ([`fetch_imports`])
    Fetch,
}

impl std::str::FromStr for ImportMode {
    type Err = String;
    fn from_str(s: &str) -> Result<ImportMode, String> {
        match s {
            "none" => Ok(ImportMode::None),
            "dataset" => Ok(ImportMode::Dataset),
            "fetch" => Ok(ImportMode::Fetch),
            _ => Err(format!(
                "unknown imports mode '{s}' (expected none, dataset or fetch)"
            )),
        }
    }
}

/// One mapping of a location mapping, as Jena's `lm:mapping` entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MappingEntry {
    #[serde(rename_all = "camelCase")]
    Name { name: String, alt_name: String },
    #[serde(rename_all = "camelCase")]
    Prefix { prefix: String, alt_prefix: String },
}

/// Where an import is read from: an exact entry (`name` → `altName`) wins over a prefix
/// rewrite (`prefix` → `altPrefix`), and the longest matching prefix wins (Jena's
/// `LocationMapper`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "Vec<MappingEntry>")]
pub struct LocationMapping {
    pub names: BTreeMap<String, String>,
    pub prefixes: BTreeMap<String, String>,
}

/// Written as a list of [`MappingEntry`], without copying the mapping.
impl Serialize for LocationMapping {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(untagged)]
        enum Entry<'a> {
            #[serde(rename_all = "camelCase")]
            Name { name: &'a str, alt_name: &'a str },
            #[serde(rename_all = "camelCase")]
            Prefix {
                prefix: &'a str,
                alt_prefix: &'a str,
            },
        }
        let names = self
            .names
            .iter()
            .map(|(name, alt_name)| Entry::Name { name, alt_name });
        let prefixes = self
            .prefixes
            .iter()
            .map(|(prefix, alt_prefix)| Entry::Prefix { prefix, alt_prefix });
        serializer.collect_seq(names.chain(prefixes))
    }
}

impl From<Vec<MappingEntry>> for LocationMapping {
    fn from(v: Vec<MappingEntry>) -> LocationMapping {
        let mut m = LocationMapping::default();
        for e in v {
            match e {
                MappingEntry::Name { name, alt_name } => {
                    m.names.insert(name, alt_name);
                }
                MappingEntry::Prefix { prefix, alt_prefix } => {
                    m.prefixes.insert(prefix, alt_prefix);
                }
            }
        }
        m
    }
}

impl From<LocationMapping> for Vec<MappingEntry> {
    fn from(m: LocationMapping) -> Vec<MappingEntry> {
        let names = m
            .names
            .into_iter()
            .map(|(name, alt_name)| MappingEntry::Name { name, alt_name });
        let prefixes = m
            .prefixes
            .into_iter()
            .map(|(prefix, alt_prefix)| MappingEntry::Prefix { prefix, alt_prefix });
        names.chain(prefixes).collect()
    }
}

impl LocationMapping {
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.prefixes.is_empty()
    }

    /// Where `iri` is read from.
    pub fn map(&self, iri: &str) -> String {
        let (start, rest) = self.mapped(iri);
        [start, rest].concat()
    }

    /// The two parts of where `iri` is read from, which a caller can measure before it
    /// joins them.
    fn mapped<'a>(&'a self, iri: &'a str) -> (&'a str, &'a str) {
        if let Some(alt) = self.names.get(iri) {
            return (alt.as_str(), "");
        }
        self.prefixes
            .iter()
            .filter(|(p, _)| iri.starts_with(p.as_str()))
            .max_by_key(|(p, _)| p.len())
            .map_or((iri, ""), |(p, alt)| (alt.as_str(), &iri[p.len()..]))
    }

    /// Mapped location for `iri` only when it differs from `iri`, admitting the
    /// allocated string against `ctrl.budget` and keeping its credit with the result.
    fn map_controlled(
        &self,
        iri: &str,
        ctrl: &Control<'_>,
    ) -> anyhow::Result<Option<(String, Held)>> {
        ctrl.check()?;
        if let Some(alt) = self.names.get(iri) {
            if alt == iri {
                return Ok(None);
            }
            return admit_string(alt, ctrl).map(Some);
        }
        if let Some((prefix, alt)) = self
            .prefixes
            .iter()
            .filter(|(p, _)| iri.starts_with(p.as_str()))
            .max_by_key(|(p, _)| p.len())
        {
            if alt == prefix {
                return Ok(None);
            }
            let suffix = &iri[prefix.len()..];
            let len = alt
                .len()
                .checked_add(suffix.len())
                .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
            let mut held = match Held::try_new_exact(ctrl.budget, len) {
                Ok(held) => held,
                Err(err) => {
                    ctrl.check()?;
                    return Err(err.into());
                }
            };
            let mut out = String::with_capacity(len);
            if out.capacity() > len
                && let Err(err) = held.try_grow(out.capacity() - len)
            {
                ctrl.check()?;
                return Err(err.into());
            }
            out.push_str(alt);
            out.push_str(suffix);
            return Ok(Some((out, held)));
        }
        Ok(None)
    }

    /// A Jena location-mapping document (Turtle or another RDF syntax that `format`
    /// names): `[] lm:mapping [ lm:name "…" ; lm:altName "…" ] , [ lm:prefix "…" ;
    /// lm:altPrefix "…" ]`. Literals and IRIs are accepted alike.
    pub fn from_jena(
        bytes: &[u8],
        format: sparkles_core::io::RdfFormat,
    ) -> anyhow::Result<LocationMapping> {
        const LM: &str = "http://jena.hpl.hp.com/2004/08/location-mapping#";
        let (quads, _) = sparkles_core::io::parse_to_vec(&sparkles_core::io::Source::from_bytes(
            bytes.to_vec(),
            format,
            None,
        ))
        .context("parsing the location mapping")?;
        let text = |t: &Term| match t {
            Term::Literal(l) => Some(l.value().to_string()),
            Term::NamedNode(n) => Some(n.as_str().to_string()),
            _ => None,
        };
        let mut by_node: BTreeMap<String, BTreeMap<&str, String>> = BTreeMap::new();
        for q in &quads {
            let Some(local) = q.predicate.as_str().strip_prefix(LM) else {
                continue;
            };
            if let ("name" | "altName" | "prefix" | "altPrefix", Some(v)) = (local, text(&q.object))
            {
                by_node
                    .entry(q.subject.to_string())
                    .or_default()
                    .insert(local, v);
            }
        }
        let mut m = LocationMapping::default();
        for (node, e) in by_node {
            match (
                e.get("name"),
                e.get("altName"),
                e.get("prefix"),
                e.get("altPrefix"),
            ) {
                (Some(n), Some(a), None, None) => {
                    m.names.insert(n.clone(), a.clone());
                }
                (None, None, Some(p), Some(a)) => {
                    m.prefixes.insert(p.clone(), a.clone());
                }
                _ => anyhow::bail!(
                    "location mapping {node}: expected lm:name with lm:altName, or lm:prefix with lm:altPrefix"
                ),
            }
        }
        Ok(m)
    }
}

/// The graphs a run reads, as configured.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inputs {
    /// graphs whose triples the rules read
    #[serde(default = "default_data")]
    pub data_graphs: Vec<GraphRef>,
    /// graphs that hold the ontology, read the same way
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ontology_graphs: Vec<GraphRef>,
    #[serde(default)]
    pub imports: ImportMode,
    #[serde(default, skip_serializing_if = "LocationMapping::is_empty")]
    pub location_mapping: LocationMapping,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub skip_imports: BTreeSet<String>,
    #[serde(default = "default_max_imports", skip_serializing_if = "default_limit")]
    pub max_imports: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_warnings: Vec<String>,
}

fn default_data() -> Vec<GraphRef> {
    vec![GraphRef::Default]
}

impl Default for Inputs {
    fn default() -> Inputs {
        Inputs {
            data_graphs: default_data(),
            ontology_graphs: Vec::new(),
            imports: ImportMode::Dataset,
            location_mapping: LocationMapping::default(),
            skip_imports: BTreeSet::new(),
            max_imports: MAX_IMPORTS,
            policy_warnings: Vec::new(),
        }
    }
}

impl Inputs {
    /// Apply a Jena ontology document manager policy. Only the supplied RDF is
    /// parsed. No policy URL is opened and the policy cannot enable network access.
    /// Explicit location mappings take precedence over the policy.
    pub fn apply_ont_policy(
        &mut self,
        bytes: &[u8],
        format: sparkles_core::io::RdfFormat,
    ) -> anyhow::Result<()> {
        const OM: &str = "http://jena.hpl.hp.com/schemas/2003/03/ont-manager#";
        const LM: &str = "http://jena.hpl.hp.com/2004/08/location-mapping#";
        let (quads, _) = sparkles_core::io::parse_to_vec(&sparkles_core::io::Source::from_bytes(
            bytes.to_vec(),
            format,
            None,
        ))
        .context("parsing ontPolicy")?;
        let mut entries: BTreeMap<String, BTreeMap<&str, String>> = BTreeMap::new();
        let mut process = None;
        let mut warnings = BTreeSet::new();
        for q in &quads {
            let p = q.predicate.as_str();
            if p == oxrdf::vocab::rdf::TYPE.as_str() {
                continue;
            }
            let Some(key) = p.strip_prefix(OM).or_else(|| p.strip_prefix(LM)) else {
                warnings.insert(format!("ontPolicy ignored unsupported property <{p}>"));
                continue;
            };
            if key == "mapping" {
                continue;
            }
            let value = match &q.object {
                Term::NamedNode(n) => n.as_str(),
                Term::Literal(l) => l.value(),
                _ => {
                    warnings.insert(format!("ontPolicy ignored unusable {key}"));
                    continue;
                }
            };
            match key {
                "processImports" => {
                    let enabled = match value {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => anyhow::bail!("ontPolicy processImports requires a boolean"),
                    };
                    if process.replace(enabled).is_some_and(|v| v != enabled) {
                        anyhow::bail!("ontPolicy has conflicting processImports settings");
                    }
                }
                "ignoreImport" => {
                    self.skip_imports.insert(value.to_owned());
                }
                "publicURI" | "altURL" | "prefix" | "altPrefix" | "name" | "altName" => {
                    let key = match key {
                        "name" => "publicURI",
                        "altName" => "altURL",
                        _ => key,
                    };
                    if entries
                        .entry(q.subject.to_string())
                        .or_default()
                        .insert(key, value.to_owned())
                        .is_some_and(|old| old != value)
                    {
                        anyhow::bail!("ontPolicy has conflicting {key} values");
                    }
                }
                _ => {
                    warnings.insert(format!("ontPolicy ignored unsupported property <{p}>"));
                }
            }
        }
        let mut map = LocationMapping::default();
        for (node, row) in entries {
            for (key, alt, dest) in [
                ("publicURI", "altURL", &mut map.names),
                ("prefix", "altPrefix", &mut map.prefixes),
            ] {
                match (row.get(key), row.get(alt)) {
                    (None, None) => (),
                    (Some(n), Some(a))
                        if oxrdf::NamedNodeRef::new(n).is_ok()
                            && oxrdf::NamedNodeRef::new(a).is_ok() =>
                    {
                        if dest
                            .insert(n.clone(), a.clone())
                            .is_some_and(|old| old != *a)
                        {
                            anyhow::bail!("ontPolicy has conflicting mappings for {n}");
                        }
                    }
                    _ => {
                        // Keep blank nodes distinct while grouping the mapping
                        // triples, but omit parser-generated IDs from diagnostics.
                        let subject = if node.starts_with("_:") {
                            "an anonymous mapping entry"
                        } else {
                            &node
                        };
                        warnings.insert(format!(
                            "ontPolicy ignored {subject}: expected absolute {key} and {alt}"
                        ));
                    }
                }
            }
        }
        map.names.append(&mut self.location_mapping.names);
        map.prefixes.append(&mut self.location_mapping.prefixes);
        self.location_mapping = map;
        match process {
            Some(false) => self.imports = ImportMode::None,
            Some(true) if self.imports != ImportMode::Fetch => self.imports = ImportMode::Dataset,
            _ => (),
        }
        warnings.extend(std::mem::take(&mut self.policy_warnings));
        self.policy_warnings = warnings.into_iter().collect();
        Ok(())
    }

    /// The configured graphs, data graphs first, each once.
    pub fn configured(&self) -> Vec<GraphRef> {
        let mut out: Vec<GraphRef> = Vec::new();
        for g in self.data_graphs.iter().chain(&self.ontology_graphs) {
            if !out.contains(g) {
                out.push(g.clone());
            }
        }
        out
    }

    /// An error for a configuration that reads no graph or reads the inferred graph.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.max_imports > IMPORT_CEILING {
            anyhow::bail!("maxImports exceeds the ceiling of {IMPORT_CEILING}");
        }
        for iri in &self.skip_imports {
            oxrdf::NamedNodeRef::new(iri).context("skipImports requires absolute IRIs")?;
        }
        let all = self.configured();
        if all.is_empty() {
            anyhow::bail!("no input graph: name a data graph or an ontology graph");
        }
        if all.iter().any(|g| g.as_str() == INFERRED_GRAPH) {
            anyhow::bail!("the inferred graph <{INFERRED_GRAPH}> cannot be an input");
        }
        Ok(())
    }
}

/// An import a run found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Import {
    pub iri: String,
    /// where the location mapping sends it, when that differs from the IRI
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// the graph it resolved to (`None`: it did not resolve)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
}

impl Import {
    /// Where the import is read from.
    pub fn source(&self) -> &str {
        self.location.as_deref().unwrap_or(&self.iri)
    }
}

/// The graphs a run reads, with its imports resolved against one snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolved {
    /// the graphs read: the configured ones, then those imports resolved to
    pub graphs: Vec<GraphRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<Import>,
    /// graphs the run read besides its input graphs, such as the shapes graphs of the
    /// `shacl-af` profile, whose changes also make the inferences stale
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_read: Vec<GraphRef>,
    #[serde(skip)]
    pub warnings: Vec<String>,
}

impl Resolved {
    /// The footprint of the graphs whose changes make the inferences stale: those read,
    /// and those an import that did not resolve would be read from, in deterministic
    /// graph order.
    pub fn footprint(&self) -> Footprint {
        let entries = self
            .watched()
            .into_iter()
            .map(|g| sparkles_incremental::footprint::Entry {
                g: g.to_fgraph(),
                s: None,
                p: None,
                o: None,
            })
            .collect();
        Footprint {
            entries,
            all: false,
        }
    }

    /// The graphs whose changes make the inferences stale: those read, and those an
    /// import that did not resolve would be read from.
    pub fn watched(&self) -> Vec<GraphRef> {
        let mut out: BTreeSet<GraphRef> = self.graphs.iter().cloned().collect();
        out.extend(self.also_read.iter().cloned());
        for i in self.imports.iter().filter(|i| i.graph.is_none()) {
            out.insert(GraphRef::Named(i.iri.clone()));
            if let Some(l) = &i.location {
                out.insert(GraphRef::Named(l.clone()));
            }
        }
        out.into_iter().collect()
    }

    /// The heap the graphs, imports and warnings take.
    fn heap_bytes(&self) -> usize {
        let graph = |g: &GraphRef| match g {
            GraphRef::Default => 0,
            GraphRef::Named(name) => name.capacity(),
        };
        let text = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
        self.graphs.capacity() * size_of::<GraphRef>()
            + self.graphs.iter().map(graph).sum::<usize>()
            + self.imports.capacity() * size_of::<Import>()
            + self
                .imports
                .iter()
                .map(|i| i.iri.capacity() + text(&i.location) + text(&i.graph))
                .sum::<usize>()
            + self.warnings.capacity() * size_of::<String>()
            + self.warnings.iter().map(String::capacity).sum::<usize>()
    }

    /// The graphs read, sorted: two runs over the same set read the same triples.
    pub fn graph_set(&self) -> Vec<GraphRef> {
        let mut g = self.graphs.clone();
        g.sort();
        g.dedup();
        g
    }

    /// Whether the run reads the default graph alone.
    pub fn default_only(&self) -> bool {
        self.graph_set() == [GraphRef::Default]
    }

    /// The ids of the graphs read that have quads in `snap`. A graph that the index cannot
    /// count is left out, so a run that must read all of them uses [`try_ids`](Self::try_ids).
    pub fn ids(&self, snap: &Snapshot) -> Vec<Id> {
        let mut ids: Vec<Id> = self.graph_set().iter().filter_map(|g| g.id(snap)).collect();
        ids.dedup();
        ids
    }

    /// [`ids`](Self::ids), with an error when the index cannot say whether a graph has
    /// quads.
    pub fn try_ids(&self, snap: &Snapshot) -> anyhow::Result<Vec<Id>> {
        let mut ids = Vec::new();
        for g in self.graph_set() {
            let id = g
                .try_id(snap)
                .with_context(|| format!("testing the graph <{}> for quads", g.as_str()))?;
            ids.extend(id);
        }
        ids.dedup();
        Ok(ids)
    }

    /// The ids of the readable graphs read that have quads in `snap`, checking
    /// readability by known [`GraphRef`] name before looking up the graph id.
    pub fn readable_ids(&self, snap: &Snapshot, readable: &dyn Fn(&GraphRef) -> bool) -> Vec<Id> {
        let mut ids: Vec<Id> = self
            .graph_set()
            .into_iter()
            .filter(|g| readable(g))
            .filter_map(|g| g.id(snap))
            .collect();
        ids.dedup();
        ids
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static UNCONTROLLED_IMPORT_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static IMPORT_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The `owl:imports` objects in graph `g` of `snap`. A strict read fails on a scan
/// error or an object it cannot decode, and a lenient one skips them.
fn imports_in(
    snap: &Snapshot,
    g: Id,
    warnings: &mut Vec<String>,
    strict: bool,
) -> anyhow::Result<Vec<String>> {
    let Some(p) = snap.lookup_iri(OWL_IMPORTS) else {
        return Ok(Vec::new());
    };
    #[cfg(test)]
    UNCONTROLLED_IMPORT_SCANS.set(UNCONTROLLED_IMPORT_SCANS.get() + 1);
    let keys = match snap.scan_keys(Perm::Pos, &[p.0]) {
        Ok(keys) => keys,
        Err(e) if strict => {
            return Err(anyhow::Error::new(e).context("reading the owl:imports statements"));
        }
        Err(_) => Vec::new(),
    };
    let mut out = Vec::new();
    for k in keys {
        let q = Perm::Pos.to_quad(&k);
        if q[3] != g {
            continue;
        }
        match snap.term(q[2]) {
            Some(Term::NamedNode(n)) => out.push(n.into_string()),
            Some(t) => warnings.push(format!("owl:imports {t} is not an IRI and was ignored")),
            None if strict => {
                anyhow::bail!(
                    "the object of an owl:imports statement cannot be decoded: the index is damaged"
                )
            }
            None => {}
        }
    }
    Ok(out)
}

/// The graphs `inputs` reads in `snap`, with the imports resolved.
pub fn resolve(snap: &Snapshot, inputs: &Inputs) -> Resolved {
    resolve_readable(snap, inputs, &|_| true)
}

/// [`resolve`] for a caller that must read every input graph: an index error is an error
/// rather than a missing graph or import (see [`try_resolve_closure`]).
pub fn try_resolve(
    snap: &Snapshot,
    inputs: &Inputs,
    check: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<Resolved> {
    try_resolve_closure(snap, inputs, &|_| true, &ImportTargets::default(), check)
        .map(|(resolved, _)| resolved)
}

/// [`resolve`] for a caller who reads only the graphs `readable` admits. Imports are
/// followed only through readable graphs, a graph the caller cannot read counts as
/// absent, and no warning names what such a graph holds.
pub fn resolve_readable(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: &dyn Fn(Id) -> bool,
) -> Resolved {
    resolve_closure(snap, inputs, readable, &ImportTargets::default()).0
}

/// [`resolve_readable`] checking readability by known [`GraphRef`] name without
/// decoding graph IDs back through `Snapshot::term`.
pub fn resolve_readable_iri(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: &dyn Fn(&GraphRef) -> bool,
) -> Resolved {
    match closure(
        snap,
        inputs,
        ReadableCheck::ByRef(readable),
        &ImportTargets::default(),
        false,
        &|| Ok(()),
        None,
    ) {
        Ok((r, _)) => r,
        Err(_) => unreachable!("a lenient resolution does not fail"),
    }
}

/// Controlled graph and `owl:imports` resolution for a demand session.
///
/// Checks readability using known graph IRI names without decoding IDs via
/// `Snapshot::term`, processes `owl:imports` objects incrementally while keeping
/// budget credit alive with each decoded name, writes retained warnings directly
/// into `warnings`, and returns a dedicated [`Held`] that keeps the resolved
/// graph vector charged for the caller's lifetime.
pub(crate) fn resolve_session_inputs_controlled(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: Option<&SessionPolicy>,
    warnings: &mut WorkingWarnings,
    budget: &Arc<Budget>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Vec<Id>, Held)> {
    let result = resolve_read_inputs(snap, inputs, readable, Some(warnings), budget, check)?;
    Ok((result.ids, result.held))
}

/// Keep the graph ID vector admitted across routing or TBox lookup. Missing
/// imports block QL but routing doesn't need to retain their lexical forms.
pub(crate) struct ReadInputs {
    pub(crate) ids: Vec<Id>,
    pub(crate) unresolved: bool,
    held: Held,
}

pub(crate) fn resolve_read_inputs(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: Option<&SessionPolicy>,
    warnings: Option<&mut WorkingWarnings>,
    budget: &Arc<Budget>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<ReadInputs> {
    let allows = |iri: Option<&str>| {
        readable.is_none_or(|a| match iri {
            None => a.allows_default(),
            Some(iri) => a.allows_named_iri(iri),
        })
    };
    resolve_inputs_controlled_inner(snap, inputs, &allows, warnings, None, budget, check)
}

pub(crate) fn named_graphs(
    snap: &Snapshot,
    ids: &[Id],
    budget: &Arc<Budget>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Held, Vec<oxrdf::NamedNode>)> {
    let ctrl = Control {
        budget,
        check: std::cell::RefCell::new(check),
    };
    let mut held = Held::new(budget);
    let mut names = Vec::new();
    for &id in ids {
        ctrl.check()?;
        if id != Id::DEFAULT_GRAPH
            && let Some((name, mut charge)) = decode_iri_controlled(snap, id, &ctrl)?
        {
            push_vec_controlled(
                &mut names,
                oxrdf::NamedNode::new_unchecked(name),
                &mut held,
                &ctrl,
            )?;
            held.try_merge(&mut charge)?;
        }
    }
    // The old graph_set order is observable in the rewritten algebra.
    crate::router::polled_heapsort_by(&mut names, &mut 0, &|| ctrl.check(), |a, b| {
        a.as_str().cmp(b.as_str())
    })?;
    Ok((held, names))
}

/// Controlled graph and `owl:imports` resolution returning resolved graph IDs and the
/// retained heap bytes of the returned vector, bounded by `max_memory` and `check`.
pub fn resolve_ids_controlled(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: Option<&GraphAccess>,
    max_memory: Option<usize>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Vec<Id>, usize)> {
    resolve_ids_controlled_with_parent(snap, inputs, readable, max_memory, None, check)
}

/// [`resolve_ids_controlled`], reserving from `memory_parent` when present.
pub fn resolve_ids_controlled_with_parent(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: Option<&GraphAccess>,
    max_memory: Option<usize>,
    memory_parent: Option<crate::ParentHandle>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Vec<Id>, usize)> {
    let budget = Budget::with_parent(max_memory, memory_parent);
    let allows = |iri: Option<&str>| {
        readable.is_none_or(|a| match iri {
            None => a.read.default_graph(),
            Some(iri) => a.read.allows_named_iri(iri),
        })
    };
    let result =
        resolve_inputs_controlled_inner(snap, inputs, &allows, None, None, &budget, check)?;
    Ok((result.ids, result.held.bytes()))
}

/// Convert resolved graph IDs (plus any extra [`GraphRef`] entries) into a retained
/// `Vec<GraphRef>` under `max_memory` and `check`, decoding named graph IRIs without
/// unchecked `Snapshot::term` calls and returning the retained heap bytes.
pub fn graph_refs_controlled(
    snap: &Snapshot,
    graphs: &[Id],
    extra: &[GraphRef],
    max_memory: Option<usize>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Vec<GraphRef>, usize)> {
    graph_refs_controlled_with_parent(snap, graphs, extra, max_memory, None, check)
}

/// [`graph_refs_controlled`], reserving from `memory_parent` when present.
pub fn graph_refs_controlled_with_parent(
    snap: &Snapshot,
    graphs: &[Id],
    extra: &[GraphRef],
    max_memory: Option<usize>,
    memory_parent: Option<crate::ParentHandle>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<(Vec<GraphRef>, usize)> {
    let budget = Budget::with_parent(max_memory, memory_parent);
    let ctrl = Control {
        budget: &budget,
        check: std::cell::RefCell::new(check),
    };
    let mut refs: Vec<GraphRef> = Vec::new();
    let mut held = Held::new(&budget);
    for &id in graphs {
        ctrl.check()?;
        if id == Id::DEFAULT_GRAPH {
            push_vec_controlled(&mut refs, GraphRef::Default, &mut held, &ctrl)?;
        } else if let Some((iri, mut iri_held)) = decode_iri_controlled(snap, id, &ctrl)? {
            push_vec_controlled(&mut refs, GraphRef::Named(iri), &mut held, &ctrl)?;
            held.try_merge(&mut iri_held)?;
        }
    }
    for graph in extra {
        ctrl.check()?;
        match graph {
            GraphRef::Default => {
                push_vec_controlled(&mut refs, GraphRef::Default, &mut held, &ctrl)?;
            }
            GraphRef::Named(name) => {
                let (iri, mut iri_held) = admit_string(name, &ctrl)?;
                push_vec_controlled(&mut refs, GraphRef::Named(iri), &mut held, &ctrl)?;
                held.try_merge(&mut iri_held)?;
            }
        }
    }
    let bytes = held.bytes();
    Ok((refs, bytes))
}

struct MissingImports {
    names: Vec<String>,
    held: Held,
}

/// Visit the selected graph's import objects in POS order. A failed index read
/// discards the graph's partial discovery. Request control errors still propagate.
fn scan_import_objects(
    snap: &Snapshot,
    predicate: Id,
    graph: Id,
    ctrl: &Control<'_>,
    mut visit: impl FnMut(Id) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let failure = std::cell::RefCell::new(None);
    let fail = |err| {
        failure.replace(Some(err));
        sparkles_core::Error::Cancelled
    };
    let mut steps = 0usize;
    let scanned = snap.scan_checked(
        Perm::Pos,
        &[predicate.0],
        || ctrl.check().map_err(fail),
        |chunk| {
            let mut row = |key: [u64; 4]| -> sparkles_core::Result<()> {
                #[cfg(test)]
                IMPORT_ROWS.set(IMPORT_ROWS.get() + 1);
                steps = steps.wrapping_add(1);
                if steps.is_multiple_of(32) {
                    ctrl.check().map_err(fail)?;
                }
                let quad = Perm::Pos.to_quad(&key);
                if quad[3] == graph {
                    visit(quad[2]).map_err(fail)?;
                }
                Ok(())
            };
            match chunk {
                Chunk::Block(block, start, end) => {
                    for i in start..end {
                        row(block.key(i))?;
                    }
                }
                Chunk::Row(key) => row(key)?,
            }
            Ok(true)
        },
    );
    if let Some(err) = failure.into_inner() {
        return Err(err);
    }
    match scanned {
        Ok(()) => Ok(true),
        Err(
            e @ (sparkles_core::Error::Cancelled
            | sparkles_core::Error::Timeout
            | sparkles_core::Error::BudgetExceeded(_)),
        ) => Err(e.into()),
        Err(_) => Ok(false),
    }
}

fn resolve_inputs_controlled_inner(
    snap: &Snapshot,
    inputs: &Inputs,
    allows: &dyn Fn(Option<&str>) -> bool,
    mut warnings: Option<&mut WorkingWarnings>,
    mut missing: Option<&mut MissingImports>,
    budget: &Arc<Budget>,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<ReadInputs> {
    let ctrl = Control {
        budget,
        check: std::cell::RefCell::new(check),
    };
    let allows_named = |iri: &str| iri != INFERRED_GRAPH && allows(Some(iri));
    ctrl.check()?;
    let limit = inputs.max_imports.min(IMPORT_CEILING);
    if let Some(warnings) = warnings.as_deref_mut() {
        for warning in &inputs.policy_warnings {
            push_warning(warnings, format_args!("{warning}"), &ctrl)?;
        }
    }
    let mut unresolved = false;
    let mut state_held = Held::new(budget);
    let mut graphs_held = Held::new(budget);
    let mut graphs: Vec<Id> = Vec::new();
    let mut graph_set: FxHashSet<Id> = FxHashSet::default();
    let mut queue: VecDeque<Id> = VecDeque::new();

    let mut seen_configured: Vec<&GraphRef> = Vec::new();
    for g in inputs.data_graphs.iter().chain(&inputs.ontology_graphs) {
        ctrl.check()?;
        let mut duplicate = false;
        for chunk in seen_configured.chunks(32) {
            ctrl.check()?;
            if chunk.contains(&g) {
                duplicate = true;
                break;
            }
        }
        if duplicate {
            continue;
        }
        push_vec_controlled(&mut seen_configured, g, &mut state_held, &ctrl)?;
        if !allows(match g {
            GraphRef::Default => None,
            GraphRef::Named(iri) => Some(iri),
        }) {
            continue;
        }
        match g.try_id_controlled(snap, &ctrl)? {
            Some(gid) => {
                if insert_id_set_controlled(&mut graph_set, gid, &mut state_held, &ctrl)? {
                    push_vec_controlled(&mut graphs, gid, &mut graphs_held, &ctrl)?;
                    push_deque_controlled(&mut queue, gid, &mut state_held, &ctrl)?;
                }
            }
            None => {
                if let Some(warnings) = warnings.as_deref_mut() {
                    push_warning(
                        warnings,
                        format_args!("the input graph <{}> is empty", g.as_str()),
                        &ctrl,
                    )?;
                }
            }
        }
    }

    if inputs.imports != ImportMode::None
        && !queue.is_empty()
        && let Some(owl_imports) = lookup_iri_controlled(snap, OWL_IMPORTS, &ctrl)?
    {
        let mut seen_iris: FxHashSet<Id> = FxHashSet::default();
        let mut import_count = 0usize;
        let mut stopped = false;

        while let Some(g) = queue.pop_front() {
            ctrl.check()?;
            // Stage just the distinct IRIs this graph contributes. POS places rows
            // with the same object together even after filtering by graph.
            let mut staged_held = Held::new(budget);
            let mut staged = Vec::new();
            let mut last_iri = None;
            let mut count = import_count;
            let mut capped = stopped;
            let mut missing_graph = false;
            let warning_start = warnings.as_ref().map_or(0, |w| w.len());
            let missing_start = missing.as_ref().map_or(0, |m| m.names.len());
            let scan = scan_import_objects(snap, owl_imports, g, &ctrl, |obj_id| {
                if last_iri == Some(obj_id)
                    || seen_iris.contains(&obj_id)
                    || (capped && (warnings.is_none() || snap.term_kind(obj_id) == TermKind::Iri))
                {
                    return Ok(());
                }
                let Some((obj, mut obj_held)) =
                    decode_import_object_controlled(snap, obj_id, warnings.is_some(), &ctrl)?
                else {
                    return Ok(());
                };
                let iri = match obj {
                    ImportObject::Iri(iri) => iri,
                    ImportObject::NonIri(term) => {
                        if let Some(warnings) = warnings.as_deref_mut() {
                            push_warning(
                                warnings,
                                format_args!("owl:imports {term} is not an IRI and was ignored"),
                                &ctrl,
                            )?;
                        }
                        return Ok(());
                    }
                };
                last_iri = Some(obj_id);
                if inputs.skip_imports.contains(&iri) {
                    return Ok(());
                }
                let mapped = inputs.location_mapping.map_controlled(&iri, &ctrl)?;
                if iri == INFERRED_GRAPH
                    || mapped
                        .as_ref()
                        .is_some_and(|(name, _)| name == INFERRED_GRAPH)
                {
                    if let Some(warnings) = warnings.as_deref_mut() {
                        push_warning(
                            warnings,
                            format_args!(
                                "owl:imports <{iri}> targets the inferred graph and was ignored"
                            ),
                            &ctrl,
                        )?;
                        // Keep ignored IDs only for warning deduplication across graphs.
                        push_vec_controlled(&mut staged, (obj_id, None), &mut staged_held, &ctrl)?;
                    }
                    return Ok(());
                }
                if count >= limit {
                    if let Some(warnings) = warnings.as_deref_mut() {
                        push_warning(
                            warnings,
                            format_args!(
                                "more than {limit} imports: <{iri}> and later ones were not followed"
                            ),
                            &ctrl,
                        )?;
                    }
                    capped = true;
                    return Ok(());
                }
                count += 1;
                let resolved_id =
                    if allows_named(&iri) && has_quads_controlled(snap, obj_id, &ctrl)? {
                        Some(obj_id)
                    } else if let Some((location, _loc_held)) = mapped
                        && allows_named(&location)
                        && let Some(loc_id) = lookup_iri_controlled(snap, &location, &ctrl)?
                        && has_quads_controlled(snap, loc_id, &ctrl)?
                    {
                        Some(loc_id)
                    } else {
                        None
                    };
                if resolved_id.is_none() {
                    missing_graph = true;
                    if let Some(warnings) = warnings.as_deref_mut() {
                        push_warning(
                            warnings,
                            format_args!("owl:imports <{iri}> did not resolve to a graph"),
                            &ctrl,
                        )?;
                    }
                    if let Some(missing) = missing.as_deref_mut() {
                        missing.held.try_merge(&mut obj_held)?;
                        push_vec_controlled(&mut missing.names, iri, &mut missing.held, &ctrl)?;
                    }
                }
                push_vec_controlled(&mut staged, (obj_id, resolved_id), &mut staged_held, &ctrl)
            });
            if !matches!(&scan, Ok(true)) {
                if let Some(warnings) = warnings.as_deref_mut() {
                    warnings.truncate(warning_start);
                }
                if let Some(missing) = missing.as_deref_mut() {
                    let bytes = missing.names[missing_start..]
                        .iter()
                        .map(String::capacity)
                        .sum();
                    missing.names.truncate(missing_start);
                    missing.held.shrink(bytes);
                }
                scan?;
                continue;
            }
            import_count = count;
            stopped = capped;
            unresolved |= missing_graph;
            for (iri, graph) in staged {
                ctrl.check()?;
                insert_id_set_controlled(&mut seen_iris, iri, &mut state_held, &ctrl)?;
                if let Some(gid) = graph
                    && insert_id_set_controlled(&mut graph_set, gid, &mut state_held, &ctrl)?
                {
                    push_vec_controlled(&mut graphs, gid, &mut graphs_held, &ctrl)?;
                    push_deque_controlled(&mut queue, gid, &mut state_held, &ctrl)?;
                }
            }
        }
    }

    // The set already made the IDs unique.
    crate::router::polled_heapsort_by(&mut graphs, &mut 0, &|| ctrl.check(), Id::cmp)?;
    Ok(ReadInputs {
        ids: graphs,
        unresolved,
        held: graphs_held.split(graphs_held.bytes()),
    })
}

/// Which source resolved an import (spec U12, import resolution).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    /// the dataset's import map
    Map,
    /// the graph named by the import's IRI, or by its location mapping
    Graph,
    /// a vocabulary resource of the resource catalog
    Resource,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Map => "map",
            Via::Graph => "graph",
            Via::Resource => "resource",
        }
    }
}

/// The graphs an import IRI may resolve to besides the graph it names: the dataset's
/// import map, tried first, and the vocabulary resources, tried last.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ImportTargets {
    /// import IRI → the graph the import map names
    pub map: BTreeMap<String, String>,
    /// import IRI → the graphs of the vocabulary resources it matches
    pub resources: BTreeMap<String, Vec<String>>,
}

impl ImportTargets {
    pub fn is_empty(&self) -> bool {
        self.map.is_empty() && self.resources.is_empty()
    }

    /// A digest of the targets, stable across runs: two sets of targets with the same
    /// digest resolve every import alike.
    pub fn digest(&self) -> u64 {
        // FNV-1a over a canonical text, since the std hasher is not stable across builds
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut eat = |s: &str| {
            for b in s.bytes().chain([0xff]) {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for (k, v) in &self.map {
            eat("m");
            eat(k);
            eat(v);
        }
        for (k, v) in &self.resources {
            eat("r");
            eat(k);
            for g in v {
                eat(g);
            }
        }
        h
    }
}

/// One `owl:imports` triple of a graph read, as resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportEdge {
    /// the importing graph
    pub from: GraphRef,
    pub iri: String,
    /// the graphs it resolved to (empty: unresolved)
    pub graphs: Vec<String>,
    /// the source that resolved it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
    /// whether one of its graphs is the importing graph or imports it
    pub cycle: bool,
}

enum ReadableCheck<'a> {
    ById(&'a dyn Fn(Id) -> bool),
    ByRef(&'a dyn Fn(&GraphRef) -> bool),
}

/// [`resolve_readable`] with `targets`, and the edges of the imports closure. An import
/// resolves to the import map's graph, else to the graph its IRI (or location mapping)
/// names, else to the graphs of the vocabulary resources it matches; a candidate counts
/// only when it holds quads the caller may read. The edges list each `owl:imports`
/// triple found in a graph read, also when an earlier one named the same IRI.
pub fn resolve_closure(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: &dyn Fn(Id) -> bool,
    targets: &ImportTargets,
) -> (Resolved, Vec<ImportEdge>) {
    match closure(
        snap,
        inputs,
        ReadableCheck::ById(readable),
        targets,
        false,
        &|| Ok(()),
        None,
    ) {
        Ok(r) => r,
        Err(_) => unreachable!("a lenient resolution does not fail"),
    }
}

/// [`resolve_closure`] for a caller that must not lose input: an index error while
/// testing a graph for quads or scanning its `owl:imports`, or an import object that
/// cannot be decoded, is an error rather than an absent graph or import. `check` runs
/// before each graph is scanned, for a deadline or a cancellation.
pub fn try_resolve_closure(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: &dyn Fn(Id) -> bool,
    targets: &ImportTargets,
    check: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<(Resolved, Vec<ImportEdge>)> {
    closure(
        snap,
        inputs,
        ReadableCheck::ById(readable),
        targets,
        true,
        check,
        None,
    )
}

/// Resolve an ontology's import edges, checking and admitting work before each
/// graph or import is collected and before decoding its IRI.
pub fn resolve_closure_admitted(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: &dyn Fn(Id) -> bool,
    targets: &ImportTargets,
    check: &dyn Fn() -> sparkles_core::Result<()>,
    admit: &dyn Fn(usize) -> sparkles_core::Result<()>,
) -> anyhow::Result<(Resolved, Vec<ImportEdge>)> {
    closure(
        snap,
        inputs,
        ReadableCheck::ById(readable),
        targets,
        false,
        &|| check().map_err(Into::into),
        Some(ClosureAdmission {
            check,
            admit,
            edges: true,
        }),
    )
}

/// [`resolve`] for a run, which may hold the writer lock meanwhile. The statements are
/// read in place, `check` runs between them, and what they need is charged to `budget`
/// before it is allocated. The result comes with the charge of what it keeps. An index
/// that cannot be read fails the run, both for the statements and for the graphs they
/// name, since inferences without an import would be wrong.
pub(crate) fn resolve_run(
    snap: &Snapshot,
    inputs: &Inputs,
    budget: &Arc<Budget>,
    check: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<(Resolved, Held)> {
    let held = std::cell::RefCell::new(Held::new(budget));
    // the scans take core errors only, so the run's own error waits here
    let stopped = std::cell::RefCell::new(None);
    let stop = |error: anyhow::Error| {
        stopped.replace(Some(error));
        sparkles_core::Error::Cancelled
    };
    let poll = || check().map_err(stop);
    let admit = |bytes: usize| {
        held.borrow_mut()
            .try_grow(bytes)
            .map_err(|refused| stop(refused.into()))
    };
    let result = closure(
        snap,
        inputs,
        ReadableCheck::ById(&|_: Id| true),
        &ImportTargets::default(),
        true,
        &|| poll().map_err(Into::into),
        Some(ClosureAdmission {
            check: &poll,
            admit: &admit,
            edges: false,
        }),
    );
    let resolved = match result {
        Ok((resolved, _)) => resolved,
        Err(error) => return Err(stopped.take().unwrap_or(error)),
    };
    // the admission also covered what the resolution has dropped by now
    let mut held = held.into_inner();
    held.shrink(held.bytes().saturating_sub(resolved.heap_bytes()));
    Ok((resolved, held))
}

/// The controls of a resolution that charges its work before it does it.
#[derive(Clone, Copy)]
struct ClosureAdmission<'a> {
    check: &'a dyn Fn() -> sparkles_core::Result<()>,
    admit: &'a dyn Fn(usize) -> sparkles_core::Result<()>,
    /// collect the edges of the closure, which a run does not read
    edges: bool,
}

/// [`Snapshot::lookup_iri`] with `check` between its steps, and with its read errors.
fn lookup_iri_checked(
    snap: &Snapshot,
    iri: &str,
    check: &dyn Fn() -> sparkles_core::Result<()>,
) -> sparkles_core::Result<Option<Id>> {
    snap.lookup_key_controlled(&id::iri_key(iri), |_, _| Ok(()), |_| Ok(()), check)
}

/// [`GraphRef::try_id`] within the controls of a run. It reads up to the graph's first
/// quad, and `check` also runs between the deleted ones before it.
fn graph_id_admitted(
    snap: &Snapshot,
    graph: &GraphRef,
    ClosureAdmission { check, admit, .. }: ClosureAdmission<'_>,
) -> sparkles_core::Result<Option<Id>> {
    let GraphRef::Named(name) = graph else {
        return Ok(Some(Id::DEFAULT_GRAPH));
    };
    admit(name.len() + 1)?;
    let Some(id) = lookup_iri_checked(snap, name, check)? else {
        return Ok(None);
    };
    let mut found = false;
    snap.scan_checked(Perm::Gspo, &[id.0], check, |_| {
        found = true;
        Ok(false)
    })?;
    Ok(found.then_some(id))
}

/// [`imports_in`] within the controls of an admitted resolution. A scan error always
/// fails it, and an object that cannot be decoded fails a strict one.
fn imports_in_admitted(
    snap: &Snapshot,
    graph: Id,
    warnings: &mut Vec<String>,
    strict: bool,
    ClosureAdmission { check, admit, .. }: ClosureAdmission<'_>,
) -> sparkles_core::Result<Vec<String>> {
    let Some(predicate) = lookup_iri_checked(snap, OWL_IMPORTS, check)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut visited = 0usize;
    let mut visit = |key: [u64; 4]| -> sparkles_core::Result<()> {
        visited += 1;
        if visited.is_multiple_of(4096) {
            check()?;
        }
        let quad = Perm::Pos.to_quad(&key);
        if quad[3] != graph {
            return Ok(());
        }
        let peak = std::cell::Cell::new(0usize);
        let cover = |bytes: usize| {
            admit(bytes.saturating_sub(peak.get()))?;
            peak.set(peak.get().max(bytes));
            Ok(())
        };
        let term = snap.term_controlled_owned(
            quad[2],
            &mut |old, new| cover(old.saturating_add(new)),
            &mut |_| Ok(()),
            &mut |scratch, key| cover(scratch.saturating_add(256 + key.saturating_mul(8))),
            &mut || check(),
        )?;
        match term {
            Some(Term::NamedNode(name)) => out.push(name.into_string()),
            Some(term) => {
                warnings.push(format!("owl:imports {term} is not an IRI and was ignored"))
            }
            None if strict => {
                return Err(sparkles_core::Error::Corrupt(
                    "the object of an owl:imports statement cannot be decoded".into(),
                ));
            }
            None => {}
        }
        Ok(())
    };
    // the control also runs between deleted rows, which the visitor never sees
    snap.scan_checked(Perm::Pos, &[predicate.0], check, |chunk| {
        check()?;
        match chunk {
            Chunk::Block(block, start, end) => {
                for index in start..end {
                    visit(block.key(index))?;
                }
            }
            Chunk::Row(key) => visit(key)?,
        }
        Ok(true)
    })?;
    Ok(out)
}

fn closure(
    snap: &Snapshot,
    inputs: &Inputs,
    readable: ReadableCheck<'_>,
    targets: &ImportTargets,
    strict: bool,
    check: &dyn Fn() -> anyhow::Result<()>,
    admission: Option<ClosureAdmission<'_>>,
) -> anyhow::Result<(Resolved, Vec<ImportEdge>)> {
    let admit = |bytes: usize| -> anyhow::Result<()> {
        if let Some(admission) = admission {
            (admission.admit)(bytes)?;
        }
        Ok(())
    };
    let with_edges = admission.is_none_or(|admission| admission.edges);
    let present = |g: &GraphRef| -> anyhow::Result<Option<Id>> {
        if !strict {
            return Ok(g.id(snap));
        }
        match admission {
            Some(admission) => graph_id_admitted(snap, g, admission),
            None => g.try_id(snap),
        }
        .with_context(|| format!("testing the graph <{}> for quads", g.as_str()))
    };
    let id = |g: &GraphRef| -> anyhow::Result<Option<Id>> {
        match readable {
            ReadableCheck::ByRef(allow) => {
                if !allow(g) {
                    return Ok(None);
                }
                present(g)
            }
            ReadableCheck::ById(allow) => Ok(present(g)?.filter(|i| allow(*i))),
        }
    };
    check()?;
    for graph in inputs.data_graphs.iter().chain(&inputs.ontology_graphs) {
        admit(256 + graph.as_str().len() * 4)?;
    }
    let mut r = Resolved {
        graphs: inputs.configured(),
        ..Default::default()
    };
    let limit = inputs.max_imports.min(IMPORT_CEILING);
    for warning in &inputs.policy_warnings {
        admit(64 + warning.len())?;
        r.warnings.push(warning.clone());
    }
    let mut edges: Vec<ImportEdge> = Vec::new();
    for g in &r.graphs {
        check()?;
        // through `id`: a graph the caller cannot read gives the warning of a missing one
        if id(g)?.is_none() {
            r.warnings
                .push(format!("the input graph <{}> is empty", g.as_str()));
        }
    }
    if inputs.imports == ImportMode::None {
        return Ok((r, edges));
    }
    let exists = |name: &str| -> anyhow::Result<bool> {
        Ok(name != INFERRED_GRAPH && id(&GraphRef::Named(name.to_string()))?.is_some())
    };
    // import IRI → what it resolved to, so a second importer gets the same edge
    let mut seen: BTreeMap<String, (Vec<String>, Option<Via>)> = BTreeMap::new();
    let mut stopped = false;
    let mut i = 0;
    while i < r.graphs.len() {
        check()?;
        admit(64 + r.graphs[i].as_str().len())?;
        let from = r.graphs[i].clone();
        let Some(g) = id(&from)? else {
            i += 1;
            continue;
        };
        i += 1;
        check()?;
        let mut warnings = Vec::new();
        let imports = match admission {
            Some(admission) => imports_in_admitted(snap, g, &mut warnings, strict, admission)?,
            None => imports_in(snap, g, &mut warnings, strict)?,
        };
        for iri in imports {
            check()?;
            if inputs.skip_imports.contains(&iri) {
                continue;
            }
            if !with_edges && (stopped || seen.contains_key(&iri)) {
                continue;
            }
            admit(384 + 4 * from.as_str().len() + 8 * iri.len())?;
            if let Some((graphs, via)) = seen.get(&iri) {
                admit(graphs.iter().map(|g| 48 + g.len()).sum())?;
                edges.push(ImportEdge {
                    from: from.clone(),
                    iri,
                    graphs: graphs.clone(),
                    via: *via,
                    cycle: false,
                });
                continue;
            }
            // an import past the bound keeps its edge, unresolved, and the warning says
            // why it was not followed
            if !stopped && r.imports.len() >= limit {
                warnings.push(format!(
                    "more than {limit} imports: <{iri}> and later ones were not followed"
                ));
                stopped = true;
            }
            if stopped {
                if !with_edges {
                    continue;
                }
                edges.push(ImportEdge {
                    from: from.clone(),
                    iri,
                    graphs: Vec::new(),
                    via: None,
                    cycle: false,
                });
                continue;
            }
            let (start, rest) = inputs.location_mapping.mapped(&iri);
            if iri.strip_prefix(start) != Some(rest) {
                admit(128 + (start.len() + rest.len()) * 4)?;
            }
            let location = [start, rest].concat();
            if iri == INFERRED_GRAPH || location == INFERRED_GRAPH {
                warnings.push(format!(
                    "owl:imports <{iri}> targets the inferred graph and was ignored"
                ));
                seen.insert(iri.clone(), (Vec::new(), None));
                continue;
            }
            let mapped = match targets.map.get(&iri) {
                Some(g) => {
                    admit(256 + g.len() * 8)?;
                    exists(g)?.then(|| g.clone())
                }
                _ => None,
            };
            let (graphs, via): (Vec<String>, Option<Via>) = if let Some(g) = mapped {
                (vec![g], Some(Via::Map))
            } else if exists(&iri)? {
                (vec![iri.clone()], Some(Via::Graph))
            } else if location != iri && exists(&location)? {
                (vec![location.clone()], Some(Via::Graph))
            } else {
                let mut found: Vec<String> = Vec::new();
                for g in targets.resources.get(&iri).into_iter().flatten() {
                    admit(256 + g.len() * 8)?;
                    if exists(g)? {
                        found.push(g.clone());
                    }
                }
                if found.is_empty() {
                    (found, None)
                } else {
                    (found, Some(Via::Resource))
                }
            };
            if graphs.is_empty() {
                warnings.push(format!("owl:imports <{iri}> did not resolve to a graph"));
            }
            for name in &graphs {
                let gr = GraphRef::Named(name.clone());
                if !r.graphs.contains(&gr) {
                    r.graphs.push(gr);
                }
            }
            r.imports.push(Import {
                location: (location != iri).then_some(location),
                iri: iri.clone(),
                graph: graphs.first().cloned(),
            });
            seen.insert(iri.clone(), (graphs.clone(), via));
            if !with_edges {
                continue;
            }
            edges.push(ImportEdge {
                from: from.clone(),
                iri,
                graphs,
                via,
                cycle: false,
            });
        }
        r.warnings.extend(warnings);
    }
    mark_cycles(&mut edges);
    Ok((r, edges))
}

/// Mark the edges whose target graphs reach their importing graph.
fn mark_cycles(edges: &mut [ImportEdge]) {
    let mut next: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in edges.iter() {
        for g in &e.graphs {
            next.entry(e.from.as_str()).or_default().insert(g.as_str());
        }
    }
    let reaches = |start: &str, goal: &str| {
        let mut stack = vec![start];
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        while let Some(n) = stack.pop() {
            if n == goal {
                return true;
            }
            if seen.insert(n) {
                stack.extend(next.get(n).into_iter().flatten().copied());
            }
        }
        false
    };
    let cycles: Vec<bool> = edges
        .iter()
        .map(|e| e.graphs.iter().any(|g| reaches(g, e.from.as_str())))
        .collect();
    for (e, c) in edges.iter_mut().zip(cycles) {
        e.cycle = c;
    }
}

/// What [`fetch_imports`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fetched {
    /// the imports whose documents were loaded, by IRI
    pub fetched: Vec<String>,
    pub warnings: Vec<String>,
}

fn push_fetch_warning(
    out: &mut Fetched,
    held: &mut Held,
    warning: std::fmt::Arguments<'_>,
) -> anyhow::Result<()> {
    use std::fmt::Write;
    #[derive(Default)]
    struct Len(usize);
    impl Write for Len {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 = self.0.saturating_add(s.len());
            Ok(())
        }
    }
    let mut len = Len::default();
    len.write_fmt(warning)?;
    // Cover vector growth and temporary copies while the fetch is active.
    held.try_grow(len.0.saturating_mul(2).saturating_add(128))
        .map_err(|e| crate::query::memory_error(e, "keeping import warnings"))?;
    let mut text = String::with_capacity(len.0);
    text.write_fmt(warning)?;
    out.warnings.push(text);
    Ok(())
}

/// Whether a location is a document `LOAD` can read.
fn fetchable(location: &str) -> bool {
    ["http://", "https://", "file:"]
        .iter()
        .any(|p| location.starts_with(p))
}

/// Load the imports of `inputs` that resolve to no graph from their locations, each into
/// the graph named by its IRI, until every import resolves or cannot be fetched. With
/// [`ImportMode::Fetch`] only. The imports in `refresh` (by IRI) are loaded again,
/// replacing their graphs.
///
/// Each document is loaded by a SPARQL `LOAD` with `opts`, in its own commit, so the
/// outbound policy, the file-load rules, the timeouts and the response ceiling of `opts`
/// apply, and all the fetches share one request budget. A refused destination, spent
/// budget, caller deadline, cancellation or write failure fails the call. A document
/// that is missing, malformed or over its own time limit produces a warning.
/// The returned report is owned by the application. Use [`fetch_imports_admitted`]
/// when an engine operation holds the report while doing additional budgeted work.
pub fn fetch_imports(
    store: &Store,
    inputs: &Inputs,
    refresh: &[String],
    opts: &sparkles_core::sparql::QueryOptions,
) -> anyhow::Result<Fetched> {
    fetch_imports_admitted(store, inputs, refresh, opts).map(|(fetched, _)| fetched)
}

/// Live work credit for the backing of a fetch report.
#[derive(Debug)]
pub struct FetchMemory {
    bytes: usize,
    _lease: Option<sparkles_budget::MemoryLease>,
}

impl FetchMemory {
    fn new(fetched: &Fetched, held: Held) -> Self {
        let bytes = [&fetched.fetched, &fetched.warnings]
            .into_iter()
            .map(|strings| {
                strings.capacity() * size_of::<String>()
                    + strings.iter().map(String::capacity).sum::<usize>()
            })
            .sum();
        Self {
            bytes,
            _lease: held.into_parent_lease(bytes),
        }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// Fetch imports and return their report with the exact credit for its backing.
/// Hold the credit while using the report in an engine operation.
pub fn fetch_imports_admitted(
    store: &Store,
    inputs: &Inputs,
    refresh: &[String],
    opts: &sparkles_core::sparql::QueryOptions,
) -> anyhow::Result<(Fetched, FetchMemory)> {
    fetch_imports_classified(store, inputs, refresh.iter(), opts, |_, update, opts| {
        sparkles_core::sparql::update::load_import(store, update, opts, None).map(|_| ())
    })
}

/// Fetch with a caller that tracks the identity of each independent LOAD.
#[doc(hidden)]
pub fn fetch_imports_with_load<'a>(
    store: &Store,
    inputs: &Inputs,
    refresh: impl Iterator<Item = &'a String>,
    opts: &sparkles_core::sparql::QueryOptions,
    execute: impl FnMut(&str, &str, &sparkles_core::sparql::QueryOptions) -> sparkles_core::Result<()>,
) -> anyhow::Result<(Fetched, FetchMemory)> {
    fetch_imports_with_names(store, inputs, refresh, opts, execute)
}

/// Fetch using names whose backing may be shared with a materialization record.
#[doc(hidden)]
pub fn fetch_imports_with_names(
    store: &Store,
    inputs: &Inputs,
    refresh: impl Iterator<Item = impl AsRef<str>>,
    opts: &sparkles_core::sparql::QueryOptions,
    mut execute: impl FnMut(
        &str,
        &str,
        &sparkles_core::sparql::QueryOptions,
    ) -> sparkles_core::Result<()>,
) -> anyhow::Result<(Fetched, FetchMemory)> {
    // An opaque callback cannot distinguish a source I/O error from a failed
    // publication. Only a caller with provenance may downgrade an error.
    fetch_imports_classified(store, inputs, refresh, opts, |iri, update, load| {
        execute(iri, update, load).map_err(sparkles_core::store::SparqlLoadError::Store)
    })
}

/// Only failures of an optional document are warnings. Store failures retain
/// their original type, even when a guard returns the same error as a parser.
#[doc(hidden)]
pub fn fetch_imports_classified(
    store: &Store,
    inputs: &Inputs,
    refresh: impl Iterator<Item = impl AsRef<str>>,
    opts: &sparkles_core::sparql::QueryOptions,
    mut execute: impl FnMut(
        &str,
        &str,
        &sparkles_core::sparql::QueryOptions,
    ) -> Result<(), sparkles_core::store::SparqlLoadError>,
) -> anyhow::Result<(Fetched, FetchMemory)> {
    use sparkles_core::store::SparqlLoadError;
    let mut refresh = refresh.peekable();
    let parent = opts
        .grant
        .as_ref()
        .map(|grant| grant.report_memory_parent())
        .or_else(|| opts.pool.as_ref().map(|pool| pool.work_parent()));
    let budget = Budget::with_parent(opts.max_memory_bytes.map(|bytes| bytes as usize), parent);
    let mut report = Held::new(&budget);
    let mut out = Fetched::default();
    if inputs.imports != ImportMode::Fetch {
        if refresh.peek().is_some() {
            push_fetch_warning(
                &mut out,
                &mut report,
                format_args!("imports are fetched only with imports: fetch; nothing was refreshed"),
            )?;
        }
        drop(budget);
        let memory = FetchMemory::new(&out, report);
        return Ok((out, memory));
    }
    let mut opts = opts.clone();
    opts.outbound_budget = Some(sparkles_core::outbound::RequestBudget::new(&opts.outbound));
    let deadline = opts
        .timeout
        .and_then(|timeout| std::time::Instant::now().checked_add(timeout))
        .into_iter()
        .chain(opts.deadline)
        .min();
    opts.deadline = deadline;
    let check_request = || -> anyhow::Result<()> {
        if opts
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(sparkles_core::Error::Cancelled.into());
        }
        if let Some(cancellation) = &opts.cancellation {
            cancellation.check()?;
        }
        if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            return Err(sparkles_core::Error::Timeout.into());
        }
        Ok(())
    };
    let mut check = check_request;
    let mut held = Held::new(&budget);
    let mut attempted: BTreeSet<String> = BTreeSet::new();
    // `Ok(true)`: a new attempt (whatever its outcome)
    let mut load = |iri: &str, location: &str, replace: bool, out: &mut Fetched| {
        if inputs.skip_imports.contains(iri)
            || attempted.contains(iri)
            || attempted.len() >= inputs.max_imports.min(IMPORT_CEILING)
        {
            return Ok(false);
        }
        held.try_grow(iri.len().saturating_mul(3) + 256)
            .map_err(|e| crate::query::memory_error(e, "tracking fetched imports"))?;
        attempted.insert(iri.to_string());
        let _load = Held::try_new_exact(
            &budget,
            location.len().saturating_add(iri.len().saturating_mul(3)) + 256,
        )
        .map_err(|e| crate::query::memory_error(e, "staging an import load"))?;
        if !fetchable(location) || oxrdf::NamedNode::new(location).is_err() {
            push_fetch_warning(
                out,
                &mut report,
                format_args!("owl:imports <{iri}>: <{location}> is not an http, https or file URL"),
            )?;
            return Ok(true);
        }
        // LOAD commits independently. Reserve the successful report entry and
        // its vector growth while failure can still leave the graph untouched.
        let success = Held::try_new_exact(&budget, iri.len().saturating_mul(2) + 128)
            .map_err(|e| crate::query::memory_error(e, "keeping fetched imports"))?;
        let u = if replace {
            format!("DROP SILENT GRAPH <{iri}> ; LOAD <{location}> INTO GRAPH <{iri}>")
        } else {
            format!("LOAD <{location}> INTO GRAPH <{iri}>")
        };
        let load_opts = sparkles_core::sparql::QueryOptions {
            max_memory_bytes: opts.max_memory_bytes.map(|_| budget.available() as u64),
            ..opts.clone()
        };
        let error = match execute(iri, &u, &load_opts) {
            Ok(()) => {
                tracing::info!(import = iri, location, "fetched an import");
                report.absorb(success);
                out.fetched.push(iri.to_string());
                return Ok(true);
            }
            Err(error) => error,
        };
        drop(success);
        match error {
            SparqlLoadError::Store(e) => {
                Err(anyhow::Error::new(e).context(format!("fetching owl:imports <{iri}>")))
            }
            SparqlLoadError::Source(e) => {
                // The HTTP body charges its elapsed time on drop. Check the
                // shared budget here, after LOAD has released the reader.
                check_request()?;
                load_opts.write.check()?;
                if load_opts
                    .outbound_budget
                    .as_ref()
                    .is_some_and(|b| b.remaining_time().is_zero())
                {
                    return Err(
                        anyhow::Error::new(e).context(format!("fetching owl:imports <{iri}>"))
                    );
                }
                push_fetch_warning(
                    out,
                    &mut report,
                    format_args!("owl:imports <{iri}> could not be fetched: {e}"),
                )?;
                Ok(true)
            }
        }
    };
    for iri in refresh {
        let iri = iri.as_ref();
        let ctrl = Control {
            budget: &budget,
            check: std::cell::RefCell::new(&mut check),
        };
        let mapped = inputs
            .location_mapping
            .map_controlled(iri, &ctrl)
            .map_err(import_discovery_error)?;
        load(
            iri,
            mapped.as_ref().map_or(iri, |(name, _)| name),
            true,
            &mut out,
        )?;
    }
    loop {
        let mut missing = MissingImports {
            names: Vec::new(),
            held: Held::new(&budget),
        };
        resolve_inputs_controlled_inner(
            &store.snapshot(),
            inputs,
            &|_| true,
            None,
            Some(&mut missing),
            &budget,
            &mut check,
        )
        .map_err(import_discovery_error)?;
        let mut tried = false;
        for iri in &missing.names {
            let ctrl = Control {
                budget: &budget,
                check: std::cell::RefCell::new(&mut check),
            };
            let mapped = inputs
                .location_mapping
                .map_controlled(iri, &ctrl)
                .map_err(import_discovery_error)?;
            tried |= load(
                iri,
                mapped.as_ref().map_or(iri, |(name, _)| name),
                false,
                &mut out,
            )?;
        }
        if !tried {
            break;
        }
    }
    drop(attempted);
    drop(held);
    drop(budget);
    let memory = FetchMemory::new(&out, report);
    Ok((out, memory))
}

fn import_discovery_error(error: anyhow::Error) -> anyhow::Error {
    match BudgetFailure::from_anyhow(&error) {
        Some(failure) => crate::query::memory_error(failure, "resolving imports").into(),
        None => error,
    }
}

#[cfg(test)]
mod controlled_budget_tests {
    use super::*;
    use crate::budget::{Budget, BudgetFailure, Held, WorkingWarnings, table_bytes};

    #[test]
    fn admitted_fetch_returns_discovery_and_load_scratch_before_report_drop() {
        use sparkles_core::sparql::{QueryOptions, pool::QueryPool};
        let store = Store::in_memory(Default::default());
        let iri = format!("urn:import:{}", "x".repeat(8192));
        let seed = format!(
            "INSERT DATA {{ <urn:source> <http://www.w3.org/2002/07/owl#imports> <{iri}> }}"
        );
        sparkles_core::sparql::update::update(&store, &seed, &QueryOptions::default()).unwrap();
        let mut inputs = Inputs {
            imports: ImportMode::Fetch,
            ..Default::default()
        };
        inputs
            .location_mapping
            .names
            .insert(iri, "x".repeat(32 << 10));
        let pool = QueryPool::with_retained_capacity(16 << 20, 1 << 20).unwrap();
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };

        let (report, memory) = fetch_imports_admitted(&store, &inputs, &[], &opts).unwrap();
        assert_eq!(report.warnings.len(), 1);
        let warning_bytes =
            report.warnings.capacity() * size_of::<String>() + report.warnings[0].capacity();
        assert_eq!(memory.bytes(), warning_bytes);
        assert_eq!(pool.domain_stats().work_reserved, warning_bytes as u64);
        assert_eq!(pool.domain_stats().retained_reserved, 0);
        drop(report);
        drop(memory);
        assert_eq!(pool.domain_stats().work_reserved, 0);
    }

    #[test]
    fn fetched_name_can_refuse_before_load_and_is_available_to_refresh_after_success() {
        use sparkles_core::{sparql::QueryOptions, store::StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let iri = format!("urn:import:{}", "x".repeat(8192));
        let seed = format!(
            "INSERT DATA {{ <urn:source> <http://www.w3.org/2002/07/owl#imports> <{iri}> }}"
        );
        sparkles_core::sparql::update::update(&store, &seed, &QueryOptions::default()).unwrap();
        let start = store.snapshot().commit;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("import.ttl");
        std::fs::write(&path, "<urn:s> <urn:p> <urn:first> .").unwrap();
        let mut inputs = Inputs {
            imports: ImportMode::Fetch,
            ..Default::default()
        };
        inputs
            .location_mapping
            .names
            .insert(iri.clone(), format!("file://{}", path.display()));

        // Find the first allowance reaching the commit-capable call. The callback
        // has no side effects, so all probes operate on exactly the same state.
        let probe = |limit| {
            let mut called = false;
            let error = fetch_imports_with_load(
                &store,
                &inputs,
                [].iter(),
                &QueryOptions {
                    max_memory_bytes: Some(limit),
                    ..Default::default()
                },
                |_, _, _| {
                    called = true;
                    Err(sparkles_core::Error::Cancelled)
                },
            )
            .unwrap_err();
            (called, error)
        };
        let (mut low, mut high) = (0, 1 << 20);
        assert!(probe(high).0);
        while high - low > 1 {
            let mid = (low + high) / 2;
            if probe(mid).0 {
                high = mid;
            } else {
                low = mid;
            }
        }
        let (called, error) = probe(low);
        assert!(!called);
        assert!(
            format!("{error:#}").contains("keeping fetched imports"),
            "{error:#}"
        );
        assert_eq!(store.snapshot().commit, start);
        let (report, _) =
            fetch_imports_admitted(&store, &inputs, &[], &QueryOptions::default()).unwrap();
        assert_eq!(report.fetched, [iri.as_str()]);
        assert!(store.snapshot().commit > start);

        std::fs::write(path, "<urn:s> <urn:p> <urn:refreshed> .").unwrap();
        let (refreshed, _) =
            fetch_imports_admitted(&store, &inputs, &report.fetched, &QueryOptions::default())
                .unwrap();
        assert_eq!(refreshed.fetched, report.fetched);
        let query = format!("SELECT ?o WHERE {{ GRAPH <{iri}> {{ <urn:s> <urn:p> ?o }} }}");
        let result =
            sparkles_core::sparql::query(store.snapshot(), &query, &QueryOptions::default())
                .unwrap();
        let rows = result.rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows.row(0).unwrap().values()[0]
                .as_ref()
                .unwrap()
                .to_string(),
            "<urn:refreshed>"
        );
    }

    #[test]
    fn insert_id_set_controlled_uses_hash_table_allocation_sizes() {
        // First growth (0 -> 3 insertable entries, 4 buckets) requires table_bytes(3, 8) == 52 bytes.
        let mut set = FxHashSet::default();
        let tight = Budget::new(Some(51));
        let mut held = Held::new(&tight);
        let mut check = || Ok(());
        let ctrl = Control {
            budget: &tight,
            check: std::cell::RefCell::new(&mut check),
        };
        let err = insert_id_set_controlled(&mut set, Id(1), &mut held, &ctrl)
            .expect_err("51-byte budget must refuse 52-byte initial hash table");
        assert!(BudgetFailure::from_anyhow(&err).is_some());
        assert_eq!(set.capacity(), 0);

        let exact = Budget::new(Some(52));
        let mut held = Held::new(&exact);
        let mut check = || Ok(());
        let ctrl = Control {
            budget: &exact,
            check: std::cell::RefCell::new(&mut check),
        };
        assert!(insert_id_set_controlled(&mut set, Id(1), &mut held, &ctrl).unwrap());
        assert!(insert_id_set_controlled(&mut set, Id(2), &mut held, &ctrl).unwrap());
        assert!(insert_id_set_controlled(&mut set, Id(3), &mut held, &ctrl).unwrap());
        assert_eq!(
            held.bytes(),
            table_bytes(set.capacity(), std::mem::size_of::<Id>())
        );
        assert_eq!(held.bytes(), 52);

        // Second growth (cap 3 -> cap 7, 8 buckets == 88 bytes) must admit both old (52) and
        // new (88) allocations simultaneously (140 bytes total) before reserving.
        let mut set_tight2 = FxHashSet::default();
        let tight2 = Budget::new(Some(139));
        let mut held2 = Held::new(&tight2);
        let mut check = || Ok(());
        let ctrl = Control {
            budget: &tight2,
            check: std::cell::RefCell::new(&mut check),
        };
        for id in [Id(1), Id(2), Id(3)] {
            assert!(insert_id_set_controlled(&mut set_tight2, id, &mut held2, &ctrl).unwrap());
        }
        let err = insert_id_set_controlled(&mut set_tight2, Id(4), &mut held2, &ctrl)
            .expect_err("139-byte budget must refuse simultaneous 52 + 88 byte rehash");
        assert!(BudgetFailure::from_anyhow(&err).is_some());
        assert_eq!(set_tight2.capacity(), 3);

        let mut set_exact2 = FxHashSet::default();
        let exact2 = Budget::new(Some(140));
        let mut held2 = Held::new(&exact2);
        let mut check = || Ok(());
        let ctrl = Control {
            budget: &exact2,
            check: std::cell::RefCell::new(&mut check),
        };
        for id in [Id(1), Id(2), Id(3), Id(4)] {
            assert!(insert_id_set_controlled(&mut set_exact2, id, &mut held2, &ctrl).unwrap());
        }
        assert_eq!(
            held2.bytes(),
            table_bytes(set_exact2.capacity(), std::mem::size_of::<Id>())
        );
        assert_eq!(held2.bytes(), 88);
    }

    #[test]
    fn resolve_session_inputs_retains_graph_vector_credit() {
        let store = Store::in_memory(Default::default());
        sparkles_core::sparql::update::update(
            &store,
            "INSERT DATA { \
                <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> . \
                GRAPH <http://ex.org/g1> { <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> } \
                GRAPH <http://ex.org/g2> { <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> } \
                GRAPH <http://ex.org/g3> { <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> } \
                GRAPH <http://ex.org/g4> { <http://ex.org/s> <http://ex.org/p> <http://ex.org/o> } \
            }",
            &Default::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let inputs = Inputs {
            data_graphs: vec![
                GraphRef::Default,
                GraphRef::Named("http://ex.org/g1".into()),
                GraphRef::Named("http://ex.org/g2".into()),
                GraphRef::Named("http://ex.org/g3".into()),
                GraphRef::Named("http://ex.org/g4".into()),
            ],
            imports: ImportMode::None,
            ..Default::default()
        };
        let budget = Budget::unlimited();
        let mut warnings = WorkingWarnings::new(&budget);
        let mut check = || Ok(());
        let (resolved, graphs_held) = resolve_session_inputs_controlled(
            &snap,
            &inputs,
            None,
            &mut warnings,
            &budget,
            &mut check,
        )
        .unwrap();
        let expected = resolved.capacity() * std::mem::size_of::<Id>();
        assert!(expected >= 5 * std::mem::size_of::<Id>());
        assert_eq!(graphs_held.bytes(), expected);
        assert_eq!(
            budget.used(),
            expected,
            "resolved graph vector lost its budget credit on return (used={}, expected={expected})",
            budget.used()
        );
        drop(resolved);
        drop(graphs_held);
        assert_eq!(budget.used(), 0);
    }
}
