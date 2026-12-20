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
        let Some(snap) = &self.snap else {
            return Ok(());
        };
        let mut keys = Vec::new();
        for (row, _) in self.result.iter() {
            control.check()?;
            let mut scratch = credit.sibling();
            let a = self.annotation_charged(row, &mut scratch)?;
            for atom in atoms(&a) {
                if let Atom::Fact(k) = atom {
                    credit.try_reserve(64)?;
                    keys.push(*k);
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
        let bucket = std::mem::size_of::<(FactKey, Fact)>() + 1;
        credit.try_reserve((keys.len() as u64).saturating_mul(4 * bucket as u64))?;
        let mut facts = FxHashMap::default();
        if !keys.is_empty() {
            facts.reserve(keys.len());
            for (key, fact) in self.resolve_scan(&keys, control, &mut 0, &mut credit)? {
                let fact = fact.ok_or_else(|| {
                    crate::error("view-failed", "support is unavailable at this snapshot")
                })?;
                facts.insert(key, fact);
            }
        }
        for (row, weight) in self.result.iter() {
            control.check()?;
            let mut scratch = credit.sibling();
            let annotation = self.annotation_charged(row, &mut scratch)?;
            let terms = self.decode_row_budgeted(snap, None, row, &mut scratch)?;
            visit(&terms, weight.unsigned_abs(), &annotation, &facts)?;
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
        let mut output = self.scratch_lease();
        output.try_reserve(1024)?;
        let mut columns = self.columns_charged(&mut output)?;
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
        admit(output.bytes())?;
        let mut witness = 0i64;
        self.visit_support(control, |row, _, a, facts| {
            check()?;
            if let Some(t) = triple
                && !matches!(row, [Some(s),Some(p),Some(o)] if s.as_ref() == t.subject.as_ref().into() && p.as_ref() == t.predicate.as_ref().into() && o == &t.object)
            {
                return Ok(());
            }
            // The named relation exposes positive quads only. Mark the
            // report incomplete when an absence premise cannot be expressed.
            let incomplete = a.truncated || atoms(a).any(|atom| matches!(atom,Atom::Absent(_)));
            let mut emit = |number: Option<i64>, fact: Option<&Fact>| -> Result<()> {
                check()?;
                // The support triple owns a second copy of its three terms.
                let mut bytes = crate::circuit::decoded_row_bytes(row)
                    .saturating_add(8 * std::mem::size_of::<Option<Term>>() as u64 + 512);
                if let Some((terms, graph)) = fact {
                    for t in terms.iter().chain(graph) {
                        bytes = bytes.saturating_add((sparkles_core::explain::term_bytes(t) as u64).saturating_mul(2));
                    }
                }
                output.try_reserve(bytes)?;
                admit(output.bytes())?;
                let mut values = Vec::with_capacity(row.len()+8);
                values.extend_from_slice(row);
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
                values.push(Some(Literal::from(incomplete).into()));
                values.push(Some(Literal::from(a.count).into()));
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
