//! Bounded, caller-visible C27 metadata join for a single SELECT row.
//! All lookups use the prepared mask and the same admission as the candidate.
use super::{
    BoundaryInput, NormalizationInput, NormalizationStatus, ValidityInput,
    write::{EV, RDF_TYPE, Reads, ev},
};
use crate::access::{
    PreparedView, Reservation,
    contract::{TemporalVerdict, ValidTimeSelection, evaluate_validity},
};
use crate::{Error, Result, history::Resolved, store::Store};
use oxrdf::{NamedNode, Term, vocab::xsd};
use uuid::Uuid;

const VT: &str = "urn:x-sparkles:valid-time:";

pub struct Projection {
    pub verdict: TemporalVerdict,
    pub revision: Option<NamedNode>,
    pub interval: Option<NamedNode>,
    pub reason: Option<&'static str>,
    _held: Reservation,
}

struct Lookup<'a> {
    reads: Reads<'a>,
    held: Reservation,
    graph: &'a str,
    conflicting: bool,
    remaining: &'a mut u64,
}

impl Lookup<'_> {
    fn step(&mut self) -> Result<()> {
        self.reads.preparation().check()?;
        *self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or_else(|| Error::invalid("temporal metadata lookup limit exceeded"))?;
        Ok(())
    }

    fn typed(&mut self, subject: &NamedNode, kind: &str) -> Result<bool> {
        self.step()?;
        self.reads
            .contains(subject.as_str(), RDF_TYPE, &ev(kind).into(), self.graph)
    }

    fn one(&mut self, subject: &NamedNode, predicate: &str) -> Result<Option<Term>> {
        self.step()?;
        let (mut terms, more) = self.reads.objects_up_to_held(
            subject.as_str(),
            predicate,
            self.graph,
            1,
            &mut self.held,
        )?;
        self.conflicting |= more;
        Ok(terms.pop())
    }

    fn coordinate(&mut self, op: &NamedNode, field: &str) -> Result<Option<Uuid>> {
        Ok(match self.one(op, &format!("{EV}{field}"))? {
            Some(Term::Literal(value)) if value.datatype() == xsd::STRING => {
                value.value().parse().ok()
            }
            _ => None,
        })
    }

    // A receipt and its operation description must be visible together in
    // the revision graph. A date on its own is never evidence of availability.
    fn available_in_graph(
        &mut self,
        revision: &NamedNode,
        view: &PreparedView,
        store: &Store,
        resolved: &Resolved,
    ) -> Result<bool> {
        if !self.typed(revision, "SourceRevision")? {
            return Ok(false);
        }
        let Some(Term::NamedNode(op)) =
            self.one(revision, "urn:x-sparkles:evidence:availabilityReceipt")?
        else {
            return Ok(false);
        };
        if !self.typed(&op, "Operation")? {
            return Ok(false);
        }
        let Some(Term::Literal(time)) =
            self.one(revision, "urn:x-sparkles:evidence:firstAvailableAt")?
        else {
            return Ok(false);
        };
        let Some(available_ms) = crate::access::contract::parse_rfc3339_ms(time.value()) else {
            return Ok(false);
        };
        if time.datatype() != xsd::DATE_TIME
            || available_ms > resolved.commit.timestamp_ms
            || self.one(&op, "http://www.w3.org/ns/prov#endedAtTime")? != Some(time.into())
        {
            return Ok(false);
        }
        let (Some(dataset), Some(branch), Some(Term::Literal(commit))) = (
            self.coordinate(&op, "datasetId")?,
            self.coordinate(&op, "branchId")?,
            self.one(&op, "urn:x-sparkles:evidence:commit")?,
        ) else {
            return Ok(false);
        };
        let Ok(seq) = commit.value().parse::<u64>() else {
            return Ok(false);
        };
        // A revision inherited from another local branch still names its
        // publishing branch. Foreign or unknown origins cannot prove availability.
        Ok(commit.datatype() == xsd::INTEGER
            && seq > 0
            && dataset == store.owner_dataset_id()
            && seq <= view.commit()
            && (branch == view.snapshot().branch_id
                || store.branch_known_prepared(branch, self.reads.preparation())?))
    }

    fn iri(&mut self, subject: &NamedNode, field: &str) -> Result<Option<NamedNode>> {
        Ok(match self.one(subject, &format!("{VT}{field}"))? {
            Some(Term::NamedNode(n)) => Some(n),
            _ => None,
        })
    }

    fn boundary(&mut self, subject: &NamedNode) -> Result<Option<BoundaryInput>> {
        let Some(kind) = self.iri(subject, "kind")? else {
            return Ok(None);
        };
        let earliest = self.one(subject, "urn:x-sparkles:valid-time:earliest")?;
        let latest = self.one(subject, "urn:x-sparkles:valid-time:latest")?;
        Ok(match (kind.as_str().strip_prefix(VT), earliest, latest) {
            (Some("Unbounded"), None, None) => {
                Some(BoundaryInput::Unbounded { source_value: None })
            }
            (Some("Unknown"), None, None) => Some(BoundaryInput::Unknown { source_value: None }),
            (Some("Known"), Some(Term::Literal(earliest)), Some(Term::Literal(latest))) => {
                let Some(precision) = self.iri(subject, "precision")? else {
                    return Ok(None);
                };
                // The matching contract only consumes endpoints. Never copy the
                // original source expression into a projection.
                Some(BoundaryInput::Known {
                    earliest,
                    latest,
                    precision,
                    source_value: String::new(),
                })
            }
            _ => None,
        })
    }

    fn validity(&mut self, interval: &NamedNode) -> Result<Option<ValidityInput>> {
        let (Some(start), Some(end), Some(norm)) = (
            self.iri(interval, "start")?,
            self.iri(interval, "end")?,
            self.iri(interval, "normalization")?,
        ) else {
            return Ok(None);
        };
        if !self
            .iri(&norm, "status")?
            .is_some_and(|s| s.as_str() == "urn:x-sparkles:valid-time:Normalized")
        {
            return Ok(None);
        }
        let (Some(calendar), Some(method), Some(Term::Literal(version))) = (
            self.iri(&norm, "calendar")?,
            self.iri(&norm, "method")?,
            self.one(&norm, "urn:x-sparkles:valid-time:methodVersion")?,
        ) else {
            return Ok(None);
        };
        let (Some(start), Some(end)) = (self.boundary(&start)?, self.boundary(&end)?) else {
            return Ok(None);
        };
        Ok(Some(ValidityInput {
            start,
            end,
            normalization: NormalizationInput {
                status: NormalizationStatus::Normalized,
                calendar,
                method,
                method_version: version.destruct().0,
                timezone_policy: None,
                tzdb_version: None,
                fold_choice: None,
            },
        }))
    }
}

impl PreparedView {
    /// Project only visible validity metadata. Absence and masking both yield
    /// unknown without a reason. Distinct visible definitions are ambiguous.
    pub fn project_validity(
        &self,
        store: &Store,
        resolved: &Resolved,
        candidate: Option<&Term>,
        graphs: &[String],
        selection: &ValidTimeSelection,
        remaining: &mut u64,
    ) -> Result<Projection> {
        self.validate_instance(store)?;
        if self.commit() != resolved.commit.seq {
            return Err(Error::invalid(
                "temporal metadata and candidate commits differ",
            ));
        }
        let (_, _, prep) = self.query_input();
        prep.check()?;
        let mut result = Projection {
            verdict: TemporalVerdict::Unknown,
            revision: None,
            interval: None,
            reason: None,
            _held: prep.reserve(0)?,
        };
        let Some(Term::NamedNode(claim)) = candidate else {
            result.reason = Some("claim-not-iri");
            return Ok(result);
        };
        let mut lookup = Lookup {
            reads: Reads::from_prepared(prep, self),
            graph: "",
            held: prep.reserve(0)?,
            conflicting: false,
            remaining,
        };
        for graph in graphs {
            if !self.allows_read_iri(graph) {
                continue;
            }
            lookup.graph = graph;
            if !lookup.typed(claim, "Claim")? {
                continue;
            }
            let Some(Term::NamedNode(revision)) =
                lookup.one(claim, "http://www.w3.org/ns/prov#wasDerivedFrom")?
            else {
                continue;
            };
            // Source records may occupy a different configured graph from
            // proposals. Never follow the IRI outside this caller's view.
            let mut available = false;
            for source in graphs {
                if self.allows_read_iri(source) {
                    lookup.graph = source;
                    if lookup.available_in_graph(&revision, self, store, resolved)? {
                        available = true;
                        break;
                    }
                }
            }
            if !available {
                continue;
            }
            lookup.graph = graph;
            if result.revision.as_ref().is_some_and(|r| r != &revision) {
                lookup.conflicting = true;
            }
            result.revision = Some(revision);
            if let Some(interval) = lookup.iri(claim, "validDuring")? {
                if result.interval.is_some() {
                    lookup.conflicting = true;
                    break;
                }
                let validity = lookup.validity(&interval)?;
                result.verdict = evaluate_validity(validity.as_ref(), selection)?
                    .unwrap_or(TemporalVerdict::Unknown);
                result.interval = Some(interval);
            }
        }
        if lookup.conflicting {
            result.verdict = TemporalVerdict::Unknown;
            result.reason = Some("conflicting-metadata");
            result.revision = None;
            result.interval = None;
        }
        result._held = lookup.held;
        Ok(result)
    }
}

/// Earliest C27 review boundary after the evaluation clock in the declared
/// analysis footprint. Past deadlines have already been crossed by this run.
/// The caller pins this same snapshot when it stages the durable job.
pub fn next_expiry(
    snap: &crate::store::Snapshot,
    graphs: &[String],
    clock_ms: i64,
    prep: &crate::access::Preparation,
) -> Result<Option<i64>> {
    let Some(predicate) = prep.lookup_iri(snap, "urn:x-sparkles:valid-time:expiresAt")? else {
        return Ok(None);
    };
    let _held = prep.reserve(16 * graphs.len() as u64)?;
    let mut ids = Vec::with_capacity(graphs.len());
    for graph in graphs {
        if let Some(id) = prep.lookup_iri(snap, graph)? {
            ids.push(id);
        }
    }
    let mut next = None;
    prep.scan(snap, crate::index::Perm::Pso, &[predicate.0], |quad| {
        if ids.contains(&quad[3]) {
            let deadline = prep.with_term(snap, quad[2], |term| {
                match term {
                    Some(Term::Literal(t)) if t.datatype() == xsd::DATE_TIME => {
                        crate::access::contract::parse_rfc3339_ms(t.value())
                    }
                    _ => None,
                }
                .ok_or_else(|| {
                    Error::invalid("vt:expiresAt requires an exact xsd:dateTime with offset")
                })
            })?;
            if deadline > clock_ms && next.is_none_or(|n| deadline < n) {
                next = Some(deadline);
            }
        }
        Ok(true)
    })?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{
        Caller, GraphAccess, Graphs, Limits, Preparation, Protection, Rule, TripleRules,
    };
    use crate::history::At;
    use crate::task::Control;
    use std::sync::Arc;

    #[test]
    fn revision_and_receipt_must_be_visible_at_the_selected_commit() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        let insert = |data: &str| {
            let text = format!(
                r#"PREFIX ev: <urn:x-sparkles:evidence:>
                PREFIX prov: <http://www.w3.org/ns/prov#>
                PREFIX vt: <urn:x-sparkles:valid-time:>
                PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
                INSERT DATA {{ GRAPH <urn:g> {{ {data} }} }}"#
            );
            crate::sparql::update::update(&store, &text, &Default::default()).unwrap();
            store.head_commit().seq
        };
        let dangling = insert(
            r#"<urn:c> a ev:Claim ; prov:wasDerivedFrom <urn:r> ; vt:validDuring <urn:i> .
            <urn:i> vt:start <urn:b> ; vt:end <urn:b> ; vt:normalization <urn:n> .
            <urn:b> vt:kind vt:Unbounded .
            <urn:n> vt:status vt:Normalized ; vt:calendar vt:Gregorian ; vt:method <urn:m> ; vt:methodVersion "1" ."#,
        );
        let missing = insert(
            r#"<urn:r> a ev:SourceRevision ; ev:firstAvailableAt "2024-03-01T00:00:00Z"^^xsd:dateTime ."#,
        );
        let unrecorded = insert("<urn:r> ev:availabilityReceipt <urn:op> .");
        insert(&format!(
            r#"<urn:op> a ev:Operation ; ev:datasetId "{}" ; ev:branchId "{}" ; ev:commit {} ;
            prov:endedAtTime "2024-03-01T00:00:00Z"^^xsd:dateTime ."#,
            store.owner_dataset_id(),
            store.branch_id(),
            unrecorded + 1
        ));

        let claim = Term::NamedNode(NamedNode::new_unchecked("urn:c"));
        let project = |at, policy| {
            let prep = Preparation::new(Control::none(), 16 << 20).unwrap();
            let (view, resolved, _) =
                crate::access::prepare_bounded_view(&store, &store, &at, Arc::new(policy), &prep)
                    .unwrap();
            view.project_validity(
                &store,
                &resolved,
                Some(&claim),
                &["urn:g".into()],
                &ValidTimeSelection::At { instant_ms: 0 },
                &mut 100,
            )
            .unwrap()
        };
        let unknown = |result: Projection| {
            assert_eq!(result.verdict, TemporalVerdict::Unknown);
            assert!(
                result.revision.is_none() && result.interval.is_none() && result.reason.is_none()
            );
        };
        for seq in [dangling, missing, unrecorded] {
            unknown(project(At::Commit(seq), GraphAccess::all()));
        }
        assert_eq!(
            project(At::Head, GraphAccess::all()).verdict,
            TemporalVerdict::Definite
        );
        for predicate in [
            "urn:x-sparkles:evidence:availabilityReceipt",
            "urn:x-sparkles:evidence:commit",
            "http://www.w3.org/ns/prov#endedAtTime",
        ] {
            let policy = GraphAccess::with_triples(
                Graphs::All,
                Graphs::none(),
                TripleRules {
                    rules: vec![Rule {
                        protection: Arc::new(Protection {
                            name: "receipt".into(),
                            predicates: Some(vec![predicate.into()]),
                            classes: None,
                            subclasses: false,
                            graphs: None,
                            pattern: None,
                            prefixes: Default::default(),
                            hide_inferences: false,
                        }),
                        read: Graphs::none(),
                        write: Graphs::none(),
                    }],
                    caller: Caller::default(),
                    limits: Limits::default(),
                },
            );
            unknown(project(At::Head, policy));
        }
        // Matching dates on a revision and operation cannot put a later
        // publication into this earlier recorded state.
        crate::sparql::update::update(
            &store,
            r#"PREFIX ev: <urn:x-sparkles:evidence:>
            PREFIX prov: <http://www.w3.org/ns/prov#>
            PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
            WITH <urn:g>
            DELETE { <urn:r> ev:firstAvailableAt ?t . <urn:op> prov:endedAtTime ?t }
            INSERT { <urn:r> ev:firstAvailableAt "2999-01-01T00:00:00Z"^^xsd:dateTime .
                     <urn:op> prov:endedAtTime "2999-01-01T00:00:00Z"^^xsd:dateTime }
            WHERE { <urn:r> ev:firstAvailableAt ?t }"#,
            &Default::default(),
        )
        .unwrap();
        unknown(project(At::Head, GraphAccess::all()));
    }
}
