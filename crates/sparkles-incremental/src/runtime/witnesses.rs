//! Resolve the bounded annotations against the same snapshot as the answers.
//! Only a reader with underlying read access may ask for support.
use super::*;
use crate::{Annotation, Atom, FactKey, Provenance};
use oxrdf::{Literal, Triple};

impl From<views::Provenance> for Provenance {
    fn from(mode: views::Provenance) -> Self {
        match mode {
            views::Provenance::None => Self::None,
            views::Provenance::Count => Self::Count,
            views::Provenance::Why => Self::why(),
            views::Provenance::Lineage => Self::Lineage,
        }
    }
}

type Fact = ([Term; 3], Option<Term>);

fn atoms(a: &Annotation) -> impl Iterator<Item = &Atom> {
    a.lineage
        .iter()
        .chain(a.witnesses.iter().flat_map(|w| w.atoms()))
}

impl Circuit {
    /// Visit each annotated row with the dictionary of its input quads.
    /// Resolve all keys in a single scan of the producing snapshot.
    pub fn visit_support(
        &self,
        control: &Control,
        mut visit: impl FnMut(
            &[Option<Term>],
            u64,
            &Annotation,
            &FxHashMap<FactKey, Fact>,
        ) -> Result<()>,
    ) -> Result<()> {
        if self.provenance().is_none() {
            return Err(crate::error(
                "unsupported-option",
                "this view does not keep provenance",
            ));
        }
        let mut credit = self.scratch_lease();
        let rows = self.annotated_rows_charged(&mut credit)?;
        let mut keys = Vec::new();
        for (_, _, a) in &rows {
            control.check()?;
            for atom in atoms(a) {
                if let Atom::Fact(k) = atom {
                    credit.try_reserve(64)?;
                    keys.push(*k);
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
        credit.try_reserve(keys.len() as u64 * 1024)?;
        let mut facts = FxHashMap::default();
        if !keys.is_empty() {
            for (key, fact) in self.resolve_facts(&keys, control)? {
                let fact = fact.ok_or_else(|| {
                    crate::error("view-failed", "support is unavailable at this snapshot")
                })?;
                facts.insert(key, fact);
            }
        }
        for (row, weight, annotation) in rows {
            control.check()?;
            visit(&row, weight, &annotation, &facts)?;
        }
        Ok(())
    }

    pub(super) fn support_rows(
        &self,
        triple: Option<&Triple>,
        control: &Control,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<ViewRows> {
        if triple.is_some() && self.kind != Kind::Construct {
            return Err(crate::error(
                "invalid-view",
                "view:why requires a CONSTRUCT view",
            ));
        }
        let mut columns = self.columns();
        columns.extend(
            [
                "@witness",
                "@supportSubject",
                "@supportPredicate",
                "@supportObject",
                "@supportGraph",
                "@support",
                "@witnessesTruncated",
                "@count",
            ]
            .map(str::to_owned),
        );
        let mut rows = Vec::new();
        let mut charged = 0u64;
        let mut witness = 0i64;
        self.visit_support(control, |row, _, a, facts| {
            check()?;
            if let Some(t) = triple
                && row
                    != [
                        Some(t.subject.clone().into()),
                        Some(t.predicate.clone().into()),
                        Some(t.object.clone()),
                    ]
            {
                return Ok(());
            }
            let mut emit = |number: Option<i64>, fact: Option<&Fact>| -> Result<()> {
                check()?;
                let mut values = row.to_vec();
                values.push(number.map(|w| Literal::from(w).into()));
                if let Some(([s, p, o], g)) = fact {
                    let t = Triple::new(
                        oxrdf::NamedOrBlankNode::try_from(s.clone())
                            .map_err(|_| Error::invalid("invalid support subject"))?,
                        oxrdf::NamedNode::try_from(p.clone())
                            .map_err(|_| Error::invalid("invalid support predicate"))?,
                        o.clone(),
                    );
                    values.extend([
                        Some(s.clone()),
                        Some(p.clone()),
                        Some(o.clone()),
                        g.clone(),
                        Some(Term::Triple(Box::new(t))),
                    ]);
                } else {
                    values.extend([None, None, None, None, None]);
                }
                values.push(Some(Literal::from(a.truncated).into()));
                values.push(Some(Literal::from(a.count).into()));
                charged = charged.saturating_add(row_retained_bytes(&values) + 96);
                admit(charged)?;
                rows.push((values, 1));
                Ok(())
            };
            if a.witnesses.is_empty() && a.lineage.is_empty() {
                return emit(None, None);
            }
            for group in a
                .witnesses
                .iter()
                .map(|w| w.atoms())
                .chain((!a.lineage.is_empty()).then_some(a.lineage.as_slice()))
            {
                witness += 1;
                let mut empty = true;
                for atom in group {
                    if let Atom::Fact(key) = atom {
                        emit(Some(witness), facts.get(key))?;
                        empty = false;
                    }
                }
                if empty {
                    emit(Some(witness), None)?;
                }
            }
            Ok(())
        })?;
        Ok(ViewRows {
            columns,
            rows,
            commit: self.applied,
            evaluated_under: None,
            lease: None,
        })
    }
}
