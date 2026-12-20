//! A CONSTRUCT template: each solution row gives the template's triples (spec F13 §4.1).
//! It is a projection to triples, followed by a distinct in the circuit.
//!
//! A template's blank node becomes a node per solution. It is minted from a hash of the
//! template's label and the solution's terms (spec F13 §4.6), so a solution that
//! disappears and returns gives the same node, and a diff never churns it. A solution
//! that occurs more than once gives one node per occurrence, as a one-off evaluation
//! does: the template keeps each solution's count and hashes the occurrence's number
//! after the first.

use super::super::pass::Pass;
use super::super::persist::{Reader, Writer};
use super::super::prov::{AChanges, Ann};
use super::super::zset::{Changes, Row, ZSet};
use super::Node;
use oxrdf::Term;
use sparkles_core::error::Result;
use sparkles_core::id::{Id, Tag};
use sparkles_core::store::TermKind;

/// A position of a template triple.
#[derive(Clone, Debug)]
pub enum TSlot {
    /// this input column (`None`: never bound)
    Var(Option<usize>),
    Const(Term),
    Blank(String),
}

#[derive(Clone, Debug)]
pub struct Template {
    pub inner: Node,
    pub triples: Vec<[TSlot; 3]>,
    /// what blank node hashes start from, so that two views mint different nodes
    pub seed: String,
    pub graph_name: Option<String>,
    /// each solution's count, when the template has blank nodes
    pub counts: ZSet,
}

pub(crate) use sparkles_core::view_contract::skolem;

impl Template {
    pub(crate) fn has_blanks(&self) -> bool {
        self.triples
            .iter()
            .any(|t| t.iter().any(|s| matches!(s, TSlot::Blank(_))))
    }

    fn kind(p: &Pass, i: Id) -> TermKind {
        match i.tag() {
            Tag::Local => match p.terms.term(&p.new, i) {
                Some(Term::NamedNode(_)) => TermKind::Iri,
                Some(Term::BlankNode(_)) => TermKind::BNode,
                Some(Term::Literal(_)) => TermKind::Literal,
                Some(Term::Triple(_)) => TermKind::Triple,
                None => TermKind::Other,
            },
            _ => p.new.term_kind(i),
        }
    }

    fn apply(&mut self, p: &mut Pass, c: Changes) -> Result<Changes> {
        let mut out = Changes::new();
        let blanks = self.has_blanks();
        let mut tracked = self.bytes();
        for (i, (row, w)) in c.into_iter().enumerate() {
            p.tick()?;
            if !blanks {
                self.emit(p, &row, &[], None, w, &mut out);
                continue;
            }
            // the solution's terms, which blank nodes hash
            let keys: Vec<Vec<u8>> = row
                .iter()
                .map(|&i| p.terms.key(&p.new, i).unwrap_or_default())
                .collect();
            // the occurrences added or removed, the newest removed first
            let before = self.counts.get(&row);
            self.counts.add(row.clone(), w);
            if i % 1024 == 1023 {
                p.sync_op_state(&mut tracked, self.bytes())?;
            }
            let (range, sign) = if w > 0 {
                (before..before + w, 1)
            } else {
                (before + w..before, -1)
            };
            for k in range {
                p.tick()?;
                let k = (k > 0).then_some(k);
                self.emit(p, &row, &keys, k, sign, &mut out);
            }
        }
        p.sync_op_state(&mut tracked, self.bytes())?;
        Ok(out)
    }

    /// The triples of occurrence `k` of a solution (`None`: the first), with weight `w`.
    fn emit(
        &self,
        p: &mut Pass,
        row: &Row,
        keys: &[Vec<u8>],
        occurrence: Option<i64>,
        w: i64,
        out: &mut Changes,
    ) {
        {
            let mut minted: Vec<(String, Id)> = Vec::new();
            for t in &self.triples {
                let mut ids = [Id::UNDEF; 3];
                let mut ok = true;
                for (k, s) in t.iter().enumerate() {
                    ids[k] = match s {
                        TSlot::Var(c) => c.map_or(Id::UNDEF, |c| row[c]),
                        TSlot::Const(t) => p.intern(t),
                        TSlot::Blank(label) => match minted.iter().find(|m| &m.0 == label) {
                            Some(m) => m.1,
                            None => {
                                let b = if let Some(name) = &self.graph_name {
                                    let hash = skolem(name, label, keys, None);
                                    Term::NamedNode(oxrdf::NamedNode::new_unchecked(format!(
                                        "urn:x-sparkles:view:{name}:{}",
                                        hash.as_str()
                                    )))
                                } else {
                                    Term::BlankNode(skolem(&self.seed, label, keys, occurrence))
                                };
                                let i = p.intern(&b);
                                minted.push((label.clone(), i));
                                i
                            }
                        },
                    };
                    if ids[k].is_undef() {
                        ok = false;
                    }
                }
                if !ok {
                    continue;
                }
                let s_ok = matches!(Self::kind(p, ids[0]), TermKind::Iri | TermKind::BNode);
                let p_ok = Self::kind(p, ids[1]) == TermKind::Iri;
                if s_ok && p_ok {
                    let r: Row = ids.to_vec().into();
                    out.push((r, w));
                }
            }
        }
    }

    /// [`apply`](Self::apply) with annotations. A template without blank nodes gives
    /// each triple its solution's annotation. A template with blank nodes mints a node
    /// per occurrence of a solution, and no derivation belongs to one occurrence, so
    /// such triples have unknown atoms.
    fn apply_a(&mut self, p: &mut Pass, c: AChanges) -> Result<AChanges> {
        let mode = p.prov;
        let blanks = self.has_blanks();
        let mut out = AChanges::new();
        for (row, w, a) in c {
            p.tick()?;
            if blanks && self.graph_name.is_some() {
                let keys: Vec<_> = row
                    .iter()
                    .map(|&i| p.terms.key(&p.new, i).unwrap_or_default())
                    .collect();
                let mut triples = Vec::new();
                self.emit(p, &row, &keys, None, w, &mut triples);
                out.extend(triples.into_iter().map(|(row, w)| (row, w, a.clone())));
                continue;
            }
            if blanks {
                // each occurrence's triples count one derivation, and the first
                // occurrence's carry the solution's other derivations, so the triples of
                // a solution count `count − weight + 1` there and 1 elsewhere
                let extra = a.count() - w;
                if extra != 0 {
                    let keys: Vec<Vec<u8>> = row
                        .iter()
                        .map(|&i| p.terms.key(&p.new, i).unwrap_or_default())
                        .collect();
                    let mut first = Changes::new();
                    self.emit(p, &row, &keys, None, 0, &mut first);
                    for (t, _) in first {
                        out.push((t, 0, Ann::unknown(mode, extra)));
                    }
                }
                if w != 0 {
                    for (t, tw) in self.apply(p, vec![(row, w)])? {
                        out.push((t, tw, Ann::unknown(mode, tw)));
                    }
                }
                continue;
            }
            let mut tmp = Changes::new();
            self.emit(p, &row, &[], None, w, &mut tmp);
            for (t, tw) in tmp {
                out.push((t, tw, a.clone()));
            }
        }
        Ok(out)
    }

    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        self.counts = ZSet::new();
        let c = self.inner.init_a(p)?;
        self.apply_a(p, c)
    }

    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        let c = self.inner.delta_a(p)?;
        self.apply_a(p, c)
    }

    pub fn bytes(&self) -> u64 {
        self.counts.bytes(self.inner.schema.len())
    }

    pub fn clear(&mut self) {
        self.counts = ZSet::new();
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        w.zset(&self.counts)
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        self.counts = r.zset()?;
        Ok(())
    }

    pub fn init(&mut self, p: &mut Pass) -> Result<Changes> {
        self.counts = ZSet::new();
        let mark = p.output_lease_mark();
        let c = self.inner.init(p)?;
        let leases = p.take_output_leases_since(mark);
        let out = self.apply(p, c)?;
        drop(leases);
        Ok(out)
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        let mark = p.output_lease_mark();
        let c = self.inner.delta(p)?;
        let leases = p.take_output_leases_since(mark);
        let out = self.apply(p, c)?;
        drop(leases);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::Op;
    use crate::ops::linear::Values;
    use crate::pass::Vis;
    use crate::terms::Terms;
    use oxrdf::NamedNode;
    use sparkles_core::store::{Store, StoreOptions};
    use sparkles_core::task::Control;

    /// Minting the occurrences of one solution with a large count checks the deadline.
    #[test]
    fn minting_occurrences_meets_the_deadline() {
        let s = Store::in_memory(StoreOptions::default());
        let snap = s.snapshot();
        let mut t = Template {
            inner: Node {
                op: Op::Values(Box::new(Values { rows: Vec::new() })),
                schema: vec![0],
                certain: vec![0],
            },
            triples: vec![[
                TSlot::Blank("b".into()),
                TSlot::Const(Term::NamedNode(NamedNode::new_unchecked("urn:p"))),
                TSlot::Var(Some(0)),
            ]],
            seed: String::new(),
            graph_name: None,
            counts: ZSet::new(),
        };
        let mut terms = Terms::default();
        let vis = Vis::new(None, &snap);
        let control = Control {
            deadline: Some(std::time::Instant::now()),
            ..Control::none()
        };
        let vars = vec!["o".to_string()];
        let mut p = Pass::new(
            snap,
            None,
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &control,
            &vars,
        );
        let row: Row = vec![Id::from_i64(1).expect("inline")].into();
        assert!(t.apply(&mut p, vec![(row, 100_000)]).is_err());
    }
}
