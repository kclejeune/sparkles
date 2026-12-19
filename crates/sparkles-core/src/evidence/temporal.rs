//! Bounded, caller-visible C27 metadata join for a single SELECT row.
//! All lookups use the prepared mask and the same admission as the candidate.
use super::{BoundaryInput, NormalizationInput, NormalizationStatus, ValidityInput, write::Reads};
use crate::access::{
    PreparedView, Reservation,
    contract::{TemporalVerdict, ValidTimeSelection, evaluate_validity},
};
use crate::{Error, Result};
use oxrdf::{NamedNode, Term};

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
    fn one(&mut self, subject: &NamedNode, predicate: &str) -> Result<Option<Term>> {
        self.reads.preparation().check()?;
        *self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or_else(|| Error::invalid("temporal metadata lookup limit exceeded"))?;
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
        candidate: Option<&Term>,
        graphs: &[String],
        selection: &ValidTimeSelection,
        remaining: &mut u64,
    ) -> Result<Projection> {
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
            *lookup.remaining = lookup
                .remaining
                .checked_sub(1)
                .ok_or_else(|| Error::invalid("temporal metadata lookup limit exceeded"))?;
            if !lookup.reads.contains(
                claim.as_str(),
                oxrdf::vocab::rdf::TYPE.as_str(),
                &NamedNode::new_unchecked("urn:x-sparkles:evidence:Claim").into(),
                graph,
            )? {
                continue;
            }
            let Some(Term::NamedNode(revision)) =
                lookup.one(claim, "http://www.w3.org/ns/prov#wasDerivedFrom")?
            else {
                continue;
            };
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
