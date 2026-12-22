//! An immutable prefix of normalized EL assertions and inclusions for the
//! Horn bounds of one classification. Only expressions with no datatype,
//! fresh-name, chain or per-pass normalization decisions enter the prefix.
//! Each pass gets its own mutable name and expression indexes. It builds
//! the rule tables after adding the pass-specific axioms.
use super::*;
use crate::classify::dl_clause::{hash_table_bytes, hash_table_grow_bound};
use crate::classify::{Error, Limits, poll, retained_norm::push_peak, vec_bytes};
use std::sync::Arc;

pub(in crate::classify) struct Base {
    it: Interner,
    ax: Axioms,
    pub(in crate::classify) len: usize,
}

/// Count every occurrence as new, including repeated names within a row.
/// Each role occurrence can also create one existential. Classes and
/// nominals have dense ids because this prefix never interns a bare id.
#[derive(Default)]
struct Growth {
    classes: usize,
    individuals: usize,
    roles: usize,
    iris: usize,
    declarations: usize,
    subs: usize,
}

impl Growth {
    fn simple(&mut self, c: &ClassExpression) -> Option<()> {
        use ClassExpression as C;
        let class = match c {
            C::ObjectSomeValuesFrom(ObjectPropertyExpression::Property(p), f) => {
                self.roles += 1;
                self.iris = self.iris.saturating_add(p.as_str().len());
                f.as_ref()
            }
            _ => c,
        };
        let C::Class(c) = class else { return None };
        self.classes += 1;
        self.iris = self.iris.saturating_add(c.as_str().len());
        Some(())
    }

    fn reusable(k: &AxiomKind) -> Option<Self> {
        use AxiomKind as K;
        let mut g = Self::default();
        match k {
            K::Declaration(Entity::Class(c)) => {
                g.declarations = 1;
                g.classes = 1;
                g.iris = c.as_str().len();
            }
            K::SubClassOf(a, b) => {
                g.simple(a)?;
                g.simple(b)?;
            }
            K::ClassAssertion(c, Individual::Named(i)) => {
                g.simple(c)?;
                g.individuals = 1;
                g.iris = g.iris.saturating_add(i.as_str().len());
            }
            K::ObjectPropertyAssertion(
                ObjectPropertyExpression::Property(p),
                Individual::Named(a),
                Individual::Named(b),
            ) => {
                g.roles = 1;
                g.individuals = 2;
                g.iris = p
                    .as_str()
                    .len()
                    .saturating_add(a.as_str().len())
                    .saturating_add(b.as_str().len());
            }
            _ => return None,
        }
        g.subs = 1 - g.declarations;
        Some(g)
    }
}

impl Base {
    /// The prefix owns only these buffers. Include old and new allocations
    /// together on resize, even when the second insertion causes the resize.
    /// No entry is removed, so the hash tables have no tombstones.
    fn peak(&self, g: Growth) -> usize {
        fn vector<T>(v: &Vec<T>, add: usize) -> usize {
            vec_bytes(v).max(push_peak(v.len(), v.capacity(), add, size_of::<T>()))
        }
        fn table<T>(len: usize, cap: usize, add: usize) -> usize {
            hash_table_bytes(cap, size_of::<T>()).saturating_add(
                hash_table_grow_bound(len, cap, add, size_of::<T>()).unwrap_or(usize::MAX),
            )
        }
        fn names<T>(n: &Names<T>, add: usize) -> usize {
            let n = n.storage();
            n.name_bytes
                .saturating_add(Names::<T>::HEADER)
                .saturating_add(16 * add)
                .saturating_add(vector(&n.items, add))
                .saturating_add(vector(&n.hashes, add))
                .saturating_add(table::<u32>(n.table.len(), n.table.capacity(), add))
        }
        let it = &self.it;
        [
            size_of::<Self>() + 64,
            g.iris,
            names(&it.classes, g.classes),
            vector(&it.met, g.classes),
            vector(&it.class_nodes, g.classes),
            names(&it.individuals, g.individuals),
            vector(&it.met_individuals, g.individuals),
            vector(&it.individual_nodes, g.individuals),
            it.role_name_bytes,
            vector(&it.roles, g.roles),
            table::<Role>(it.role_ids.len(), it.role_ids.capacity(), g.roles),
            vector(&it.nodes, g.classes + g.individuals + g.roles),
            table::<(Node, Ex)>(it.map.len(), it.map.capacity(), g.roles),
            vector(&self.ax.subs, g.subs),
            vector(&self.ax.classes, g.declarations),
            vector(&self.ax.individuals, g.individuals),
        ]
        .into_iter()
        .fold(0, usize::saturating_add)
    }

    /// The caller has reserved the whole allowance while building the
    /// prefix. A failed attempt leaves the input order unchanged.
    pub(in crate::classify) fn prepare(
        rows: &mut [&AxiomKind],
        allowance: usize,
        limits: &Limits,
    ) -> Result<Option<Arc<Self>>, Error> {
        if allowance < size_of::<Self>() + 64 + Interner::EMPTY_INIT_BYTES {
            return Ok(None);
        }
        let mut made = Self {
            it: Interner::new(),
            ax: Axioms::default(),
            len: 0,
        };
        for (i, &row) in rows.iter().enumerate() {
            if i.is_multiple_of(1024) {
                poll(limits)?;
            }
            if let Some(growth) = Growth::reusable(row) {
                if made.peak(growth) > allowance
                    || normalize(row, &mut made.it, &mut made.ax).is_some()
                {
                    return Ok(None);
                }
                made.len += 1;
            }
        }
        if made.len < rows.len().div_ceil(2) || made.len == 0 {
            return Ok(None);
        }
        debug_assert!(made.bytes() <= allowance);
        let mut prefix = 0;
        for i in 0..rows.len() {
            if i.is_multiple_of(1024) {
                poll(limits)?;
            }
            if Growth::reusable(rows[i]).is_some() {
                rows.swap(i, prefix);
                prefix += 1;
            }
        }
        made.it.classes.freeze();
        made.it.individuals.freeze();
        Ok(Some(Arc::new(made)))
    }

    pub(in crate::classify) fn bytes(&self) -> usize {
        self.peak(Growth::default())
    }

    /// Share immutable name buffers until the first new name. Reserve
    /// a full detached copy even for a pass that never writes. Leave the run's
    /// numeric ledger, datatype definitions and fresh scopes in place.
    /// This path is disabled for timed or cancellable calls because a
    /// hash table clone does not have intermediate poll points.
    pub(in crate::classify) fn install(&self, it: &mut Interner) -> Result<Axioms, Error> {
        let budget = it.ranges.budget.as_ref().expect("build budget");
        budget.baseline(it.bytes().saturating_add(self.bytes()))?;
        let src = &self.it;
        it.nodes.clone_from(&src.nodes);
        it.map.clone_from(&src.map);
        it.class_nodes.clone_from(&src.class_nodes);
        it.individual_nodes.clone_from(&src.individual_nodes);
        it.has_mapped_nominals = src.has_mapped_nominals;
        it.classes.clone_from(&src.classes);
        it.met.clone_from(&src.met);
        it.individuals.clone_from(&src.individuals);
        it.met_individuals.clone_from(&src.met_individuals);
        it.roles.clone_from(&src.roles);
        it.role_ids.clone_from(&src.role_ids);
        it.role_name_bytes = src.role_name_bytes;
        Ok(Axioms {
            subs: self.ax.subs.clone(),
            individuals: self.ax.individuals.clone(),
            classes: self.ax.classes.clone(),
            ..Axioms::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::numeric::{self, tests::measure};

    #[test]
    fn prefix_declines_before_copying_an_oversized_iri() {
        let iri = format!("urn:{}", "x".repeat(1 << 20));
        let ax = AxiomKind::Declaration(Entity::Class(Class::new(iri)));
        let limits = Limits::default();
        let allowance = 32 << 10;
        let (result, heap) = measure(|| Base::prepare(&mut [&ax], allowance, &limits));
        assert!(result.unwrap().is_none());
        assert!(heap.peak <= allowance, "{heap:?}");
    }

    #[test]
    fn prefix_checks_both_insertions_across_a_table_boundary() {
        // Top and bottom occupy two slots. Only the second existential in
        // the last inclusion forces the expression table to rehash.
        let some = |i| {
            ClassExpression::ObjectSomeValuesFrom(
                ObjectPropertyExpression::Property(ObjectProperty::new(format!("urn:r{i}"))),
                Box::new(ClassExpression::Class(Class::new("urn:A"))),
            )
        };
        let mut axioms: Vec<_> = (0..893)
            .map(|i| AxiomKind::SubClassOf(ClassExpression::Class(Class::new("urn:A")), some(i)))
            .collect();
        axioms.push(AxiomKind::SubClassOf(some(893), some(894)));
        let mut rows: Vec<_> = axioms.iter().collect();
        let limits = Limits::default();
        let (last, before) = rows.split_last_mut().unwrap();
        let prior = Base::prepare(before, 1 << 20, &limits).unwrap().unwrap();
        assert_eq!(prior.it.map.capacity() - prior.it.map.len(), 1);
        let peak = prior.peak(Growth::reusable(last).unwrap());
        assert!(Base::prepare(before, peak - 1, &limits).unwrap().is_some());

        let (result, heap) = measure(|| Base::prepare(&mut rows, peak, &limits));
        let seed = result.unwrap().unwrap();
        assert_eq!(seed.it.map.len(), 897);
        assert!(heap.peak <= peak, "{heap:?}");
        // The retained prefix fits, but the overlapping tables do not.
        assert!(seed.bytes() < peak);
        let (result, denied) = measure(|| Base::prepare(&mut rows, peak - 1, &limits));
        assert!(result.unwrap().is_none());
        assert!(denied.peak < heap.peak, "{denied:?} vs {heap:?}");
    }

    #[test]
    fn prefix_preserves_expression_ids_and_isolates_each_tail() {
        let doc = crate::ofn_read::parse(
            "Prefix(:=<urn:seed:>) Ontology(
                Declaration(Class(:A))
                SubClassOf(:A ObjectSomeValuesFrom(:r :B))
                DisjointClasses(:A :C)
                ClassAssertion(:B :x)
                ObjectPropertyAssertion(:r :x :y)
                SubClassOf(ObjectSomeValuesFrom(:r :B) :D)
                EquivalentClasses(:E :D)
            )",
        )
        .unwrap();
        let mut rows: Vec<_> = doc.axioms.iter().map(|ax| &ax.kind).collect();
        let limits = Limits::default();
        let seed = Base::prepare(&mut rows, 1 << 20, &limits).unwrap().unwrap();
        assert_eq!(seed.len, 5);
        for &tail in &rows[seed.len..] {
            let mut cold = Interner::new();
            let mut expected = Axioms::default();
            for &row in rows[..seed.len].iter().chain([&tail]) {
                assert_eq!(normalize(row, &mut cold, &mut expected), None);
            }
            let mut warm = Interner::new();
            warm.ranges.begin(numeric::Budget::new(&limits, 0, None));
            let mut installed = seed.install(&mut warm).unwrap();
            assert!(std::ptr::eq(
                warm.classes.as_ptr(),
                seed.it.classes.as_ptr()
            ));
            assert!(std::ptr::eq(
                warm.individuals.as_ptr(),
                seed.it.individuals.as_ptr()
            ));
            assert_eq!(normalize(tail, &mut warm, &mut installed), None);
            assert_ne!(warm.classes.as_ptr(), seed.it.classes.as_ptr());
            assert_eq!(warm.individuals.as_ptr(), seed.it.individuals.as_ptr());
            assert_eq!(warm.nodes, cold.nodes);
            assert_eq!(warm.met, cold.met);
            assert_eq!(warm.met_individuals, cold.met_individuals);
            assert_eq!(warm.roles, cold.roles);
            assert_eq!(installed.subs, expected.subs);
            assert_eq!(installed.disjoint, expected.disjoint);
            assert_eq!(installed.individuals, expected.individuals);
            assert_eq!(installed.classes, expected.classes);
        }

        let tiny = Limits {
            max_memory: Some(1),
            ..limits
        };
        let mut denied = Interner::new();
        denied.ranges.begin(numeric::Budget::new(&tiny, 0, None));
        assert!(matches!(
            seed.install(&mut denied),
            Err(Error::Memory { .. })
        ));
        assert_eq!(denied.nodes.len(), 2);
        assert!(denied.classes.is_empty());
    }
}
