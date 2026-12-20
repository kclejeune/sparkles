//! Paged named individuals, grouped by asserted named class membership.
use super::*;
use sparkles_owl::{AxiomKind, EntityKind};

/// A page of type buckets, members of a type, or the memberships of one individual.
#[derive(Clone, Debug)]
pub struct IndividualsRequest {
    pub source_id: Option<String>,
    pub class: Option<String>,
    pub untyped: bool,
    pub iri: Option<String>,
    /// Exclusive lexical IRI continuation. The empty key identifies the Untyped bucket.
    pub after: Option<String>,
    pub limit: usize,
    pub languages: Vec<String>,
}

impl IndividualsRequest {
    pub(in crate::handles::ontology) fn validate(&self) -> Result<()> {
        if self.limit == 0 || self.limit > MAX_LIMIT {
            return Err(Error::invalid(format!(
                "limit must be an integer from 1 to {MAX_LIMIT}"
            )));
        }
        if usize::from(self.class.is_some())
            + usize::from(self.untyped)
            + usize::from(self.iri.is_some())
            > 1
        {
            return Err(Error::invalid(
                "type, untyped and iri are mutually exclusive",
            ));
        }
        if self.class.as_deref() == Some("") {
            return Err(Error::invalid("type requires a nonempty class IRI"));
        }
        Ok(())
    }
}

impl Default for IndividualsRequest {
    fn default() -> Self {
        Self {
            source_id: None,
            class: None,
            untyped: false,
            iri: None,
            after: None,
            limit: DEFAULT_LIMIT,
            languages: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct IndividualGroup {
    pub class: Option<Name>,
    /// Not counted for a direct membership lookup.
    pub total: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct IndividualNode {
    pub name: Name,
    pub types: Vec<Name>,
}

#[derive(Clone, Debug)]
pub struct Individuals {
    pub inference_source: Option<MaterializationSource>,
    pub commit: u64,
    pub groups: Vec<IndividualGroup>,
    pub individuals: Vec<IndividualNode>,
    pub total: usize,
    pub next: Option<String>,
    pub warnings: Vec<String>,
}

// Discovery and returned type lists fail visibly rather than silently dropping
// buckets or types. Typed pages apply MAX_TYPES only to the rows they return.
const MAX_GROUPS: usize = 100_000;
const MAX_TYPES: usize = 1000;

// Diagnostic accounting for the explicit large-fixture test. This counts only this
// module's visitor, not mapper reads, bounded name reads or Scope::quads probes.
#[cfg(test)]
thread_local! {
    static SCAN_ROWS: std::cell::RefCell<BTreeMap<String, usize>> = const { std::cell::RefCell::new(BTreeMap::new()) };
}

#[cfg(test)]
pub(super) fn take_scan_rows() -> BTreeMap<String, usize> {
    SCAN_ROWS.with(|rows| std::mem::take(&mut *rows.borrow_mut()))
}

// One bounded set of lexical postings per exact ontology cache entry.
// A new commit always starts empty, even when its terminology was reused.
// Typed-only requests populate just their POS range. Discovery already sees
// every membership and can retain all ranges, including the empty key.
type Postings = BTreeMap<String, Id>;
pub(in crate::handles::ontology) struct Memberships {
    only: Option<String>,
    buckets: BTreeMap<String, (Option<Id>, Postings)>,
    memory: crate::reasoning::memory::Memory,
}

impl Memberships {
    fn new(s: &Scope, q: &IndividualsRequest) -> Option<Self> {
        let mut memory = crate::reasoning::memory::Memory::query(&s.opts);
        let initial = 512 + q.class.as_ref().map_or(0, |c| c.len() as u64);
        if initial > 64 << 20 {
            return None;
        }
        memory.grow(initial).ok()?;
        Some(Self {
            only: q.class.clone(),
            buckets: BTreeMap::new(),
            memory,
        })
    }

    fn record(
        index: &mut Option<Self>,
        s: &Scope,
        key: &str,
        class: Option<Id>,
        id: Id,
        scratch: u64,
    ) {
        let Some(m) = index else {
            return;
        };
        let name = s.iri(id);
        // Conservative B-tree node allowance, including mostly empty buckets.
        let cost = 192
            + name.len()
            + if m.buckets.contains_key(key) {
                0
            } else {
                1536 + key.len()
            };
        if m.memory.bytes().saturating_add(cost as u64) > 64 << 20
            || m.memory.grow_with_overlap(cost as u64, scratch).is_err()
        {
            *index = None;
            return;
        }
        let bucket = match m.buckets.get_mut(key) {
            Some(b) => b,
            None => m
                .buckets
                .entry(key.to_owned())
                .or_insert_with(|| (class, BTreeMap::new())),
        };
        bucket.1.insert(name, id);
    }

    fn page(
        &self,
        s: &mut Scope,
        o: &read::Ontology,
        q: &IndividualsRequest,
        result: &mut Individuals,
    ) -> Result<()> {
        use std::ops::Bound::{Excluded, Unbounded};
        let range = (q.after.as_deref().map_or(Unbounded, Excluded), Unbounded);
        if q.class.is_some() || q.untyped {
            let Some((_, bucket)) = self.buckets.get(q.class.as_deref().unwrap_or("")) else {
                return Ok(());
            };
            result.total = bucket.len();
            for (key, &id) in bucket.range::<str, _>(range).take(q.limit + 1) {
                check(&s.opts)?;
                if result.individuals.len() == q.limit {
                    result.next = result.individuals.last().map(|i| i.name.iri.clone());
                    break;
                }
                let types = s.individual_types(o, id)?;
                debug_assert_eq!(*key, s.iri(id));
                result.individuals.push(s.individual_node(id, &types)?);
            }
        } else {
            result.total = self.buckets.len();
            let mut prev = None;
            for (key, (class, bucket)) in self.buckets.range::<str, _>(range).take(q.limit + 1) {
                check(&s.opts)?;
                if result.groups.len() == q.limit {
                    result.next = prev;
                    break;
                }
                prev = Some(key.clone());
                result.groups.push(IndividualGroup {
                    class: class.map(|c| s.name(c)).transpose()?,
                    total: Some(bucket.len()),
                });
            }
        }
        Ok(())
    }
}

fn keep_member(
    s: &Scope,
    id: Id,
    q: &IndividualsRequest,
    total: &mut usize,
    page: &mut BTreeMap<String, Id>,
) {
    *total += 1;
    let iri = s.iri(id);
    if q.after.as_ref().is_none_or(|after| iri > *after) {
        page.insert(iri, id);
        if page.len() > q.limit + 1 {
            page.pop_last();
        }
    }
}

impl Ontologies {
    pub fn individuals(
        &self,
        req: &OntologyRequest,
        q: &IndividualsRequest,
        opts: &QueryOptions,
    ) -> Result<Individuals> {
        q.validate()?;
        if req.imports == sparkles_reasoner::inputs::ImportMode::Fetch {
            validate_fetch(req, q.source_id.as_deref())?;
            return self.with_fetched(req, opts, |effective, controls, _| {
                self.individuals(effective, q, controls)
            });
        }
        let mut s = self.browse_scope(
            req,
            &q.languages,
            opts,
            q.source_id.as_deref(),
            q.after.is_some(),
        )?;
        // Reuse the owning F21 mapper, including declarations, punning, complex
        // assertions and individuals used inside class expressions. This deliberately
        // retains the existing cold terminology-mapping cost, not a bounded store read.
        // Strict inferred reads already proved this complete graph scope and
        // producer. Map those exact immutable graphs, including inferred facts,
        // without re-entering generic freshness's uncontrolled historical diff.
        let verified = s.inference_source.as_ref().map(|_| OntologyRequest {
            graphs: s.refs.clone(),
            imports: sparkles_reasoner::inputs::ImportMode::None,
            inferences: false,
            ..req.clone()
        });
        // the scope's view derives from the state the handle's pin gave it
        let o = self.open_unchecked(&s.snap, verified.as_ref().unwrap_or(req), &s.opts)?;
        let mut result = Individuals {
            inference_source: s.inference_source.clone(),
            commit: s.snap.commit,
            groups: Vec::new(),
            individuals: Vec::new(),
            total: 0,
            next: None,
            warnings: s.warnings.clone(),
        };
        if let Some(iri) = &q.iri {
            let id = s
                .lookup(iri)
                .ok_or_else(|| Error::NotFound(format!("no named individual <{iri}>")))?;
            if !s.is_individual(&o.ontology, id)? {
                return Err(Error::NotFound(format!("no named individual <{iri}>")));
            }
            let types = s.individual_types(&o.ontology, id)?;
            result.groups = types
                .iter()
                .map(|id| {
                    Ok(IndividualGroup {
                        class: Some(s.name(*id)?),
                        total: None,
                    })
                })
                .collect::<Result<_>>()?;
            if types.is_empty() {
                result.groups.push(IndividualGroup {
                    class: None,
                    total: None,
                });
            }
            result.individuals.push(s.individual_node(id, &types)?);
            result.total = 1;
            self.verify_browse_source(&s)?;
            return Ok(result);
        }
        // An uncached mapping already uses part of the request budget and
        // cannot own a postings index. Never stage one in that case.
        let cacheable =
            o.request_bytes == 0 && s._prepared.is_none() && !s.opts.no_cache && s.snap.cacheable;
        let matches = |entry: &super::super::CacheEntry| {
            entry.commit == o.snapshot.commit
                && entry.generation == o.snapshot.generation.name
                && Arc::ptr_eq(&entry.inner, &o.inner)
                && entry.graphs == o.graphs
        };
        if cacheable {
            let cached = self
                .lock_cache(&s.opts)?
                .iter()
                .find(|e| matches(e))
                .and_then(|e| e.individuals.clone());
            if let Some(index) = cached
                && (index.only.is_none() || index.only == q.class)
            {
                index.page(&mut s, &o.ontology, q, &mut result)?;
                self.verify_browse_source(&s)?;
                return Ok(result);
            }
        }
        let mut building = if cacheable {
            Memberships::new(&s, q)
        } else {
            None
        };
        let members = q.class.is_some() || q.untyped;
        let mut page = BTreeMap::<String, Id>::new();
        let mut groups = BTreeMap::<String, (Option<Id>, usize)>::new();
        if let Some(class) = &q.class {
            if let (Some(p), Some(t)) = (s.id(RDF_TYPE), s.lookup(class)) {
                // The mapper's named-class eligibility is constant for this POS
                // range. Use a real visible triple to preserve its strict/lenient
                // and reserved-vocabulary rules without duplicating that predicate.
                let mut class_eligible = None;
                let mut last = None;
                s.visit(Perm::Pos, &[p.0, t.0], |s, quad| {
                    if last == Some(quad[0]) {
                        return Ok(());
                    }
                    last = Some(quad[0]);
                    if s.snap.term_kind(quad[0]) != TermKind::Iri {
                        return Ok(());
                    }
                    let eligible = if let Some(eligible) = class_eligible {
                        eligible
                    } else {
                        let Some(triple) = triple_of(&s.snap, &quad) else {
                            return Ok(());
                        };
                        let eligible = matches!(
                            o.ontology.map_assertion(&triple),
                            Some(Axiom {
                                kind: AxiomKind::ClassAssertion(
                                    sparkles_owl::ClassExpression::Class(_),
                                    _
                                ),
                                ..
                            })
                        );
                        class_eligible = Some(eligible);
                        eligible
                    };
                    // The visible class assertion itself proves membership.
                    if eligible {
                        Memberships::record(&mut building, s, class, Some(t), quad[0], 0);
                        keep_member(s, quad[0], q, &mut result.total, &mut page);
                    }
                    Ok(())
                })?;
            }
        } else {
            let mut visit = |s: &mut Scope,
                             id: Id,
                             building: &mut Option<Memberships>,
                             scratch: u64|
             -> Result<()> {
                let types = s.individual_types(&o.ontology, id)?;
                let mut add = |key: String, class| -> Result<()> {
                    Memberships::record(building, s, &key, class, id, scratch);
                    if !q.untyped {
                        groups.entry(key).or_insert((class, 0)).1 += 1;
                        if groups.len() > MAX_GROUPS {
                            return Err(Error::invalid(format!(
                                "individual type buckets exceed {MAX_GROUPS}"
                            )));
                        }
                    }
                    Ok(())
                };
                if types.is_empty() {
                    add(String::new(), None)?;
                    if q.untyped {
                        keep_member(s, id, q, &mut result.total, &mut page);
                    }
                } else {
                    for t in types {
                        add(s.iri(t), Some(t))?;
                    }
                }
                Ok(())
            };
            // Most objects here are labels and a small vocabulary of types. Keep
            // distinct named objects while enumerating subjects, so discovery needs
            // only one full scan. Fall back to ordered OSP if scratch runs out.
            // Credits have different lifetimes. Charge the live overlap in
            // both directions without charging the parent a second time.
            let mut scratch =
                crate::reasoning::memory::Memory::query_after(&s.opts, o.request_bytes);
            let mut objects = Some(BTreeSet::new());
            let mut last = None;
            s.visit(Perm::Spo, &[], |s, quad| {
                let id = quad[2];
                if let Some(set) = &mut objects
                    && s.snap.term_kind(id) == TermKind::Iri
                    && !set.contains(&id)
                {
                    let postings = building.as_ref().map_or(0, |m| m.memory.bytes());
                    if set.len() >= 65_536 || scratch.grow_with_overlap(64, postings).is_err() {
                        objects = None;
                        scratch.shrink_to(0);
                    } else {
                        set.insert(id);
                    }
                }
                let id = quad[0];
                if last != Some(id) {
                    last = Some(id);
                    if s.snap.term_kind(id) == TermKind::Iri && s.is_individual(&o.ontology, id)? {
                        visit(s, id, &mut building, scratch.bytes())?;
                    }
                }
                Ok(())
            })?;
            let mut object_only = |s: &mut Scope, id: Id| -> Result<()> {
                check(&s.opts)?;
                if s.quads(Perm::Spo, &[id.0], 1)?.is_empty() && s.is_individual(&o.ontology, id)? {
                    visit(s, id, &mut building, scratch.bytes())?;
                }
                Ok(())
            };
            if let Some(objects) = objects {
                for id in objects {
                    object_only(&mut s, id)?;
                }
            } else {
                let mut last = None;
                s.visit(Perm::Osp, &[], |s, quad| {
                    let id = quad[2];
                    if last != Some(id) && s.snap.term_kind(id) == TermKind::Iri {
                        object_only(s, id)?;
                    }
                    last = Some(id);
                    Ok(())
                })?;
            }
        }
        if members {
            if page.len() > q.limit {
                page.pop_last();
                result.next = page.last_key_value().map(|(iri, _)| iri.clone());
            }
            // The typed-page type cap applies to returned lists. Discarded
            // candidates contribute to the exact total without collecting their type lists.
            for (_, id) in page {
                let types = s.individual_types(&o.ontology, id)?;
                result.individuals.push(s.individual_node(id, &types)?);
            }
        } else {
            result.total = groups.len();
            let mut remaining = groups
                .into_iter()
                .filter(|(key, _)| q.after.as_ref().is_none_or(|after| key > after));
            let mut last = None;
            for (key, (id, total)) in remaining.by_ref().take(q.limit) {
                last = Some(key);
                result.groups.push(IndividualGroup {
                    class: id.map(|id| s.name(id)).transpose()?,
                    total: Some(total),
                });
            }
            if remaining.next().is_some() {
                result.next = last;
            }
        }
        self.verify_browse_source(&s)?;
        if let Some(mut index) = building
            && index.buckets.len() <= MAX_GROUPS
            && (self.ds.pool().is_some_and(|pool| {
                super::super::kept::admit_cached_memory(&s.opts, pool, &mut index.memory)
            }) || (self.ds.pool().is_none() && s.opts.grant.is_none() && s.opts.pool.is_none()))
        {
            let mut cache = self.lock_cache(&s.opts)?;
            if let Some(entry) = cache.iter_mut().find(|e| matches(e))
                && entry.individuals.as_ref().is_none_or(|m| m.only.is_some())
            {
                let previous = entry.individuals.replace(Arc::new(index));
                drop(cache);
                drop(previous);
            }
        }
        Ok(result)
    }
}

impl Scope {
    /// Visit visible quads without collecting the scanned range.
    pub(super) fn visit(
        &mut self,
        perm: Perm,
        prefix: &[u64],
        mut f: impl FnMut(&mut Self, [Id; 4]) -> Result<()>,
    ) -> Result<()> {
        self.visit_until(perm, prefix, |s, q| {
            f(s, q)?;
            Ok(true)
        })
    }

    fn visit_until(
        &mut self,
        perm: Perm,
        prefix: &[u64],
        mut f: impl FnMut(&mut Self, [Id; 4]) -> Result<bool>,
    ) -> Result<()> {
        let snap = self.snap.clone();
        let mut n = 0usize;
        check(&self.opts)?;
        snap.scan(perm, prefix, |chunk| {
            let mut each = |quad: [Id; 4]| -> Result<bool> {
                n += 1;
                if n.is_multiple_of(1024) {
                    check(&self.opts)?;
                }
                if self.graphs.contains_key(&quad[3]) {
                    return f(self, quad);
                }
                Ok(true)
            };
            match chunk {
                Chunk::Block(b, start, end) => {
                    for i in start..end {
                        if !each(perm.to_quad(&b.key(i)))? {
                            return Ok(false);
                        }
                    }
                }
                Chunk::Row(key) => return each(perm.to_quad(&key)),
            }
            Ok(true)
        })?;
        #[cfg(test)]
        SCAN_ROWS.with(|rows| {
            *rows
                .borrow_mut()
                .entry(format!("{perm:?}/{}", prefix.len()))
                .or_default() += n;
        });
        check(&self.opts)
    }

    fn is_individual(&mut self, o: &read::Ontology, id: Id) -> Result<bool> {
        let iri = self.iri(id);
        if o.typing.is(&iri, EntityKind::NamedIndividual) {
            return Ok(true);
        }
        // An individual used only in a streamed assertion need not be in the mapped
        // terminology's signature. Check both ends of property/equality assertions.
        let mut found = false;
        for perm in [Perm::Spo, Perm::Osp] {
            self.visit_until(perm, &[id.0], |s, quad| {
                let Some(triple) = triple_of(&s.snap, &quad) else {
                    return Ok(true);
                };
                if let Some(ax) = o.map_assertion(&triple) {
                    found = ax.signature().iter().any(|e| {
                        e.kind() == EntityKind::NamedIndividual && e.iri().as_str() == iri
                    });
                }
                Ok(!found)
            })?;
            if found {
                break;
            }
        }
        Ok(found)
    }

    fn individual_types(&mut self, o: &read::Ontology, id: Id) -> Result<Vec<Id>> {
        let mut types = BTreeSet::new();
        if let Some(p) = self.id(RDF_TYPE) {
            self.visit(Perm::Spo, &[id.0, p.0], |s, quad| {
                if let Some(triple) = triple_of(&s.snap, &quad)
                    && let Some(Axiom {
                        kind: AxiomKind::ClassAssertion(sparkles_owl::ClassExpression::Class(_), _),
                        ..
                    }) = o.map_assertion(&triple)
                {
                    types.insert(quad[2]);
                    if types.len() > MAX_TYPES {
                        return Err(Error::invalid(format!(
                            "individual has more than {MAX_TYPES} named types"
                        )));
                    }
                }
                Ok(())
            })?;
        }
        Ok(types.into_iter().collect())
    }

    fn individual_node(&mut self, id: Id, types: &[Id]) -> Result<IndividualNode> {
        Ok(IndividualNode {
            name: self.name(id)?,
            types: types
                .iter()
                .map(|id| self.name(*id))
                .collect::<Result<_>>()?,
        })
    }
}
