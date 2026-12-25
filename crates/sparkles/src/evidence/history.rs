//! The claim occurrences recorded about one entity, whatever a policy decided about them
//! (specs C25 and C27), for the entity timeline of agent memory.
//!
//! A [`RecordedClaims`] reads the claims with the evidence settings and the protection
//! nonces of the state it reads, and with the caller's current access. A claim is
//! reported only when it authenticates in its proposal graph and the caller's view hides
//! none of its triples, as for [`super::claims::PolicyClaims`]. What its source says, and
//! the author, who is often the source itself, are reported only when the source revision
//! authenticates too and none of its triples is hidden.

use super::claims::{MAX_CLAIM_SCAN, beyond_record_bound};
use super::{G, RDF_REIFIES, State, caller_view, caller_view_evidence, claim_facts, ev, managed};
use crate::access::{GraphAccess, Preparation, PreparedView};
use crate::evidence::contract;
use crate::evidence::propose::READS_BYTES;
use crate::managed::{ManagedErrorKind, OwnerKind};
use crate::store::{BoundEvidenceView, Snapshot};
use crate::task::Control;
use crate::{Dataset, Result};
use oxrdf::{Literal, NamedNode, Term, Triple};
use sparkles_core::evidence::write::Reads;
use sparkles_core::evidence::{ClaimKind, Polarity, RecordKind, Settings, ValidityInput};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use uuid::Uuid;

const PROV: &str = "http://www.w3.org/ns/prov#";
/// Claims read before the identities that the readers resolved are dropped, so that a
/// long history is read in bounded memory.
const READER_CLAIMS: usize = 256;

enum Base<'a> {
    View(&'a BoundEvidenceView),
    /// the head of a store that keeps no configuration history
    Head(&'a Arc<Snapshot>),
}

/// The claims of the proposal graphs of one recorded state, as one caller may see them.
pub(crate) struct RecordedClaims<'a> {
    base: Base<'a>,
    settings: Settings,
    nonces: BTreeMap<String, Uuid>,
    access: Option<Arc<GraphAccess>>,
    control: &'a Control,
}

/// One claim occurrence of an entity's history.
pub(crate) struct RecordedClaim {
    pub claim: NamedNode,
    pub graph: NamedNode,
    pub proposition: Triple,
    pub kind: ClaimKind,
    pub polarity: Polarity,
    /// when the claim entered the dataset, when its receipt authenticates and is visible
    pub recorded: Option<Literal>,
    /// whether it was withdrawn, and when
    pub withdrawn: Option<Option<Literal>>,
    /// what the claim's source says, when the caller may see it
    pub source: Option<ClaimSource>,
}

/// What a claim takes from its authenticated and visible source revision.
pub(crate) struct ClaimSource {
    pub source: Option<NamedNode>,
    pub published: Option<Literal>,
    pub by: Option<NamedNode>,
    pub validity: Option<ValidityInput>,
}

fn literal(t: Option<Term>) -> Option<Literal> {
    match t {
        Some(Term::Literal(l)) => Some(l),
        _ => None,
    }
}

impl<'a> RecordedClaims<'a> {
    /// The claims at `view`, under the configuration that is bound to it.
    pub(crate) fn at_view(
        view: &'a BoundEvidenceView,
        access: Option<Arc<GraphAccess>>,
        control: &'a Control,
    ) -> Result<Self> {
        if let Some(a) = access.as_deref() {
            view.validate_access(a)?;
        }
        Ok(Self {
            settings: super::claims::view_settings(view)?,
            nonces: view
                .owner(OwnerKind::Evidence)
                .map(|o| o.protections.clone())
                .unwrap_or_default(),
            base: Base::View(view),
            access,
            control,
        })
    }

    /// The claims at `head`, the current state of a store whose configuration history is
    /// not activated, under the current configuration of its dataset `main`.
    pub(crate) fn at_head(
        main: &Dataset,
        head: &'a Arc<Snapshot>,
        access: Option<Arc<GraphAccess>>,
        control: &'a Control,
    ) -> Result<Self> {
        if let Some(a) = access.as_deref() {
            a.validate_bound_snapshot(head)?;
        }
        let registry = main.store().managed_snapshot()?;
        if let Some(reason) = registry.as_ref().and_then(|r| r.unavailable.clone()) {
            return Err(managed(ManagedErrorKind::Unavailable, reason));
        }
        let settings = match registry
            .as_ref()
            .and_then(|r| r.settings.get(&OwnerKind::Evidence))
        {
            Some(bytes) => crate::evidence::recorded(bytes)?,
            None => Settings::default(),
        };
        Ok(Self {
            base: Base::Head(head),
            settings,
            nonces: registry
                .and_then(|mut r| r.graphs.owners.remove(&OwnerKind::Evidence))
                .map(|o| o.protections)
                .unwrap_or_default(),
            access,
            control,
        })
    }

    /// Every configured proposal graph, whose reifiers are claims and not memory facts.
    pub(crate) fn proposals(&self) -> &[String] {
        if self.settings.enabled {
            &self.settings.proposals
        } else {
            &[]
        }
    }

    fn readable(&self, g: &str) -> bool {
        let term = Term::NamedNode(NamedNode::new_unchecked(g));
        self.access.as_ref().is_none_or(|a| a.readable(Some(&term)))
    }

    /// The protected proposal graphs the caller reads, among `only` unless it is empty.
    pub(crate) fn readable_proposals(&self, only: &[NamedNode]) -> Vec<NamedNode> {
        self.proposals()
            .iter()
            .filter(|g| only.is_empty() || only.iter().any(|o| o.as_str() == g.as_str()))
            .filter(|g| self.nonces.contains_key(g.as_str()) && self.readable(g))
            .map(NamedNode::new_unchecked)
            .collect()
    }

    fn state<'s>(
        &'s self,
        preparation: &'s Preparation,
        seen: Option<&'s PreparedView>,
    ) -> State<'s> {
        State {
            reads: match self.base {
                Base::View(view) => Reads::from_evidence(preparation, view),
                Base::Head(head) => Reads::new(preparation, head),
            },
            seen: seen.map(|v| Reads::from_prepared(preparation, v)),
            claim_graphs: self
                .proposals()
                .iter()
                .map(|g| {
                    (
                        NamedNode::new_unchecked(g),
                        self.nonces.get(g.as_str()).copied(),
                    )
                })
                .collect(),
            superseded: BTreeSet::new(),
            withdrawn: BTreeSet::new(),
        }
    }

    /// Give `each` the claims in `graphs` whose proposition has `entity` as its subject or
    /// object and one of `predicates`, unless that is empty, as its predicate. They come in
    /// no useful order, one at a time.
    pub(crate) fn about(
        &self,
        entity: &NamedNode,
        predicates: &[NamedNode],
        graphs: &[NamedNode],
        mut each: impl FnMut(RecordedClaim) -> Result<()>,
    ) -> Result<()> {
        if graphs.is_empty() {
            return Ok(());
        }
        let preparation = Preparation::new(self.control.clone(), READS_BYTES)?;
        let seen = match self.base {
            Base::View(view) => caller_view_evidence(self.access.as_ref(), view, &preparation)?,
            Base::Head(head) => caller_view(self.access.as_ref(), head, &preparation)?,
        };
        let wanted = BTreeSet::from([entity.as_str().to_string()]);
        for g in graphs {
            let home: G = (g.clone(), self.nonces.get(g.as_str()).copied());
            let mut held = preparation.reserve(0)?;
            let (found, more) = self.state(&preparation, None).reads.reifiers_about(
                RDF_REIFIES,
                g.as_str(),
                &wanted,
                MAX_CLAIM_SCAN,
                &mut held,
            )?;
            if more {
                return Err(managed(
                    ManagedErrorKind::IncompleteEvidence,
                    format!(
                        "a proposal graph holds more than {MAX_CLAIM_SCAN} quads, so its claims were not all read"
                    ),
                ));
            }
            for chunk in found.chunks(READER_CLAIMS) {
                let mut state = self.state(&preparation, seen.as_ref());
                for claim in chunk {
                    self.control.check()?;
                    match self.read(&mut state, claim, &home, predicates) {
                        // read as hidden, as the states of a policy's claims are
                        Err(e) if beyond_record_bound(&e) => {}
                        r => {
                            if let Some(c) = r? {
                                each(c)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn read(
        &self,
        state: &mut State<'_>,
        claim: &NamedNode,
        g: &G,
        predicates: &[NamedNode],
    ) -> Result<Option<RecordedClaim>> {
        if !state.typed(claim, g, RecordKind::Claim)? || state.masked(claim, &g.0)? {
            return Ok(None);
        }
        let facts = claim_facts(state, claim, g)?;
        let (Some(proposition), Some(kind)) = (facts.proposition, facts.kind) else {
            return Ok(None);
        };
        if !predicates.is_empty() && !predicates.contains(&proposition.predicate) {
            return Ok(None);
        }
        // a withdrawal in any configured proposal graph ends the claim, and a hidden one
        // hides it, since the claim alone would read as standing
        let mut withdrawn: Option<Option<Literal>> = None;
        for wg in state.claim_graphs.clone() {
            for w in state.subjects(
                &ev("withdraws"),
                &Term::NamedNode(claim.clone()),
                &wg,
                "withdrawals",
            )? {
                if !state.typed(&w, &wg, RecordKind::Withdrawal)? {
                    continue;
                }
                if !self.readable(wg.0.as_str()) || state.masked(&w, &wg.0)? {
                    return Ok(None);
                }
                let at = literal(state.reads.single(
                    w.as_str(),
                    &format!("{PROV}invalidatedAtTime"),
                    wg.0.as_str(),
                )?);
                let ms = |l: &Option<Literal>| {
                    l.as_ref()
                        .and_then(|l| contract::parse_rfc3339_ms(l.value()))
                };
                // the first withdrawal ends the claim
                withdrawn = Some(match withdrawn {
                    Some(old) if ms(&old).is_some_and(|o| ms(&at).is_none_or(|n| o <= n)) => old,
                    _ => at,
                });
            }
        }
        let by = state.iri(claim, &format!("{PROV}wasAttributedTo"), g)?;
        let revision = state.iri(claim, &format!("{PROV}wasDerivedFrom"), g)?;
        let State { reads, seen, .. } = state;
        let visible = seen.as_mut().unwrap_or(reads);
        let recorded = match contract::verify_authenticated_receipt_time(
            visible,
            claim.as_str(),
            &ev("Claim"),
            g.0.as_str(),
            g.1,
        )? {
            None => None,
            Some(_) => {
                match visible.single(claim.as_str(), &ev("availabilityReceipt"), g.0.as_str())? {
                    Some(Term::NamedNode(op)) => literal(visible.single(
                        op.as_str(),
                        &format!("{PROV}endedAtTime"),
                        g.0.as_str(),
                    )?),
                    _ => None,
                }
            }
        };
        let source = match revision {
            Some(rev) => self.source(visible, &rev, by, claim, &g.0)?,
            None => None,
        };
        Ok(Some(RecordedClaim {
            claim: claim.clone(),
            graph: g.0.clone(),
            proposition,
            kind,
            polarity: if facts.positive {
                Polarity::Positive
            } else if facts.negative {
                Polarity::Negative
            } else {
                Polarity::Uncertain
            },
            recorded,
            withdrawn,
            source,
        }))
    }

    /// What `claim` takes from its source revision `rev`, read through `visible`, the
    /// caller's view. `None` unless the revision's receipt authenticates in that view and
    /// the view hides none of the revision's triples: a revision without its source would
    /// otherwise leave the claim's author, which defaults to that source, in the answer.
    fn source(
        &self,
        visible: &mut Reads<'_>,
        rev: &NamedNode,
        by: Option<NamedNode>,
        claim: &NamedNode,
        graph: &NamedNode,
    ) -> Result<Option<ClaimSource>> {
        let Some((sg, _)) = contract::authenticated_revision(
            visible,
            &self.settings.source_records,
            &|g| self.readable(g),
            &|g| self.nonces.get(g).copied(),
            rev,
        )?
        else {
            return Ok(None);
        };
        if visible.hides_subject_in_graph(rev.as_str(), sg)? {
            return Ok(None);
        }
        Ok(Some(ClaimSource {
            source: match visible.single(rev.as_str(), &format!("{PROV}specializationOf"), sg)? {
                Some(Term::NamedNode(n)) => Some(n),
                _ => None,
            },
            published: literal(visible.single(rev.as_str(), &ev("publishedAt"), sg)?),
            by,
            validity: contract::read_claim_validity(visible, claim, graph)?,
        }))
    }
}
