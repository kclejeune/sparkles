//! An immutable prefix of normalized EL assertions and inclusions for the
//! Horn bounds of one classification. Only expressions with no datatype,
//! fresh-name, chain or per-pass normalization decisions enter the prefix.
//! Each pass gets its own mutable name and expression indexes. It builds
//! the rule tables after adding the pass-specific axioms.
use super::*;
use crate::classify::{Error, Limits, normalize_admitted, numeric, poll};
use std::sync::Arc;

pub(in crate::classify) struct Base {
    it: Interner,
    ax: Axioms,
    pub(in crate::classify) len: usize,
}

fn simple(c: &ClassExpression) -> bool {
    use ClassExpression as C;
    matches!(c, C::Class(_))
        || matches!(c, C::ObjectSomeValuesFrom(ObjectPropertyExpression::Property(_), f)
            if matches!(f.as_ref(), C::Class(_)))
}

fn reusable(k: &AxiomKind) -> bool {
    use AxiomKind as K;
    match k {
        K::Declaration(Entity::Class(_)) => true,
        K::SubClassOf(a, b) => simple(a) && simple(b),
        K::ClassAssertion(c, Individual::Named(_)) => simple(c),
        K::ObjectPropertyAssertion(
            ObjectPropertyExpression::Property(_),
            Individual::Named(_),
            Individual::Named(_),
        ) => true,
        _ => false,
    }
}

impl Base {
    /// The caller has reserved the whole allowance while building the
    /// prefix. A failed attempt leaves the input order unchanged.
    pub(in crate::classify) fn prepare(
        rows: &mut [&AxiomKind],
        allowance: usize,
        limits: &Limits,
    ) -> Result<Option<Arc<Self>>, Error> {
        let local = Limits {
            max_memory: Some(allowance),
            ..limits.clone()
        };
        let mut it = Interner::new();
        let budget = numeric::Budget::new(&local, std::mem::size_of::<Self>() + 64, None);
        it.ranges.begin(budget.clone());
        let mut ax = Axioms::default();
        let mut sets = 0;
        let mut len = 0;
        for (i, &row) in rows.iter().enumerate() {
            if i.is_multiple_of(1024) {
                poll(limits)?;
            }
            if reusable(row) {
                if normalize_admitted(row, &mut it, &mut ax, &mut sets, &local)?.is_some() {
                    return Ok(None);
                }
                len += 1;
            }
        }
        it.ranges.end();
        if len < rows.len().div_ceil(2) || len == 0 {
            return Ok(None);
        }
        let made = Self { it, ax, len };
        if made.bytes() > allowance {
            return Ok(None);
        }
        let mut prefix = 0;
        for i in 0..rows.len() {
            if i.is_multiple_of(1024) {
                poll(limits)?;
            }
            if reusable(rows[i]) {
                rows.swap(i, prefix);
                prefix += 1;
            }
        }
        Ok(Some(Arc::new(made)))
    }

    pub(in crate::classify) fn bytes(&self) -> usize {
        self.it
            .bytes()
            .saturating_add(self.ax.rough_bytes())
            .saturating_add(std::mem::size_of::<Self>() + 64)
    }

    /// Cloning the lookup tables preserves their ids. Leave the run's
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
            assert_eq!(normalize(tail, &mut warm, &mut installed), None);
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
