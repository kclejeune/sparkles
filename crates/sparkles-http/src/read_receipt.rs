//! Read receipts of the SPARQL query and Graph Store routes (spec C35).
//!
//! A read asks for a receipt with `receipt=true`. The Sparkles JSON format carries it as
//! `meta.readReceipt`, written after the rows, when the end of the answer is known. Every
//! other answer carries it as the `Sparkles-Read-Receipt` header. The header of an answer
//! that starts before its end is known is left out when that end could still change the
//! completion status.

use super::sparql::{QueryInferences, parse_cache};
use super::*;
use axum::http::HeaderValue;
use sparkles::access::GraphAccess;
use sparkles::read_receipt::{
    CompletionStatus, EffectiveReasoning, EvidenceSource, MAX_INTEGER, ReadReceiptV1,
    ReasoningFreshness,
};
use sparkles::sparql::CursorStats;
use sparkles::sparql::evidence::{Sources, sources};
use sparkles::sparql::reasoning::{Applied, Materialization, ReadWarning};
use sparkles::store::{INFERRED_GRAPH, Snapshot};

/// The receipt of an answer whose format has no member for it, as JSON in ASCII.
pub(super) const SPARKLES_READ_RECEIPT: &str = "sparkles-read-receipt";

/// The profile of inferences whose materialization has no record.
const UNRECORDED: &str = "unknown";

/// Whether the request asked for a read receipt.
pub(super) fn wanted(params: &Params) -> bool {
    params.get("receipt").is_some_and(truthy)
}

/// What is known of a query's receipt before the query is planned.
pub(super) struct Draft {
    commit: u64,
    historical: bool,
    restricted: bool,
    sources: Sources,
    /// the caller reads the inferred graph as part of the default graph
    overlay: bool,
    rdfs: bool,
    describe_triples: Option<u64>,
    bytes: Option<u64>,
    time_ms: Option<u64>,
}

/// The receipt of a query whose answer has not ended.
#[derive(Clone)]
pub(super) struct Open {
    receipt: Arc<ReadReceiptV1>,
    /// the format has a member for the receipt, so no header carries it
    native: bool,
    /// the answer can still end truncated or partial
    unsettled: bool,
}

/// How an opened query is answered.
pub(super) struct Opened<'a> {
    pub kind: QueryKind,
    /// the answer is in the Sparkles JSON format
    pub native: bool,
    pub send: Option<usize>,
    pub applied: Option<&'a Applied>,
    pub warning: Option<ReadWarning>,
}

impl Draft {
    /// The draft for `query` on `snapshot`, or `None` when the request did not ask for a
    /// receipt or the query does not parse, which planning reports.
    pub(super) fn of_query(
        wanted: bool,
        ds: &Dataset,
        snapshot: &Snapshot,
        resolved: Option<&sparkles::history::Resolved>,
        query: &str,
        opts: &QueryOptions,
        bytes: Option<u64>,
    ) -> Option<Draft> {
        if !wanted {
            return None;
        }
        let parsed = parse_cache::parsed(query, opts).ok()?;
        let union = ds.store.options().union_default_graph;
        let mut sources =
            sparkles::sparql::depth::with_stack(parsed.depth(), || sources(&parsed, opts, union));
        let access = opts.graphs.as_deref();
        sources.inferred_graph &= holds_inferences(snapshot, access);
        Some(Draft {
            commit: snapshot.commit,
            historical: resolved.is_some_and(|r| r.historical),
            restricted: restricted(access),
            sources,
            overlay: !opts.default_graph_extra.is_empty() && may_read_inferences(access),
            rdfs: opts.rdfs.is_some(),
            describe_triples: opts.describe.max_triples,
            bytes,
            time_ms: opts.timeout.map(millis),
        })
    }

    pub(super) fn open(
        self,
        ds: &Dataset,
        inferences: QueryInferences,
        opened: Opened<'_>,
    ) -> Open {
        let Opened {
            kind,
            native,
            send,
            applied,
            warning,
        } = opened;
        // the query-time reasoner decides whether the query reads the overlay
        let overlay = applied.map_or(self.overlay, Applied::reads_inferred);
        let stored = (overlay || self.sources.inferred_graph).then(|| {
            let mut stored = Stored::at(ds, self.commit, self.historical);
            if let Some(a) = applied
                && a.reads_inferred()
            {
                (stored.freshness, stored.commits_since) = match (&a.materialization, warning) {
                    (Materialization::StaleRead { .. }, Some(ReadWarning::Unknown)) => {
                        (ReasoningFreshness::Unknown, None)
                    }
                    (Materialization::StaleRead { .. }, _) => (
                        ReasoningFreshness::Stale,
                        inferences
                            .revision()
                            .filter(|_| !self.historical)
                            .and_then(|rev| ds.try_reasoning_commits_since(rev, self.commit)),
                    ),
                    _ => (ReasoningFreshness::Fresh, None),
                };
                if let Some(profile) = &a.profile {
                    stored.profile.clone_from(profile);
                }
            }
            stored
        });
        let derived = match applied {
            Some(a) => {
                let derives = a.report.tables > 0 || (!a.reads_inferred() && !a.nodes.is_empty());
                derives.then(|| a.profile.clone().unwrap_or_else(|| UNRECORDED.into()))
            }
            None => self.rdfs.then(|| "rdfs".to_string()),
        };
        let mut receipt = receipt(
            ds,
            self.commit,
            self.sources.outside,
            stored,
            derived,
            self.restricted,
        );
        // `send` shortens a SELECT in every format and a graph in the Sparkles format
        let send = match kind {
            QueryKind::Select => send,
            QueryKind::Ask => None,
            _ => send.filter(|_| native),
        };
        let described = self
            .describe_triples
            .filter(|_| kind == QueryKind::Describe);
        receipt.caps.rows = [send.map(|n| n as u64), described]
            .into_iter()
            .flatten()
            .min()
            .map(clamp);
        receipt.caps.bytes = self.bytes.map(clamp);
        receipt.caps.time_ms = self.time_ms;
        Open {
            unsettled: self.sources.silent || receipt.caps.rows.is_some(),
            receipt: Arc::new(receipt),
            native,
        }
    }
}

impl Open {
    pub(super) fn receipt(&self) -> &Arc<ReadReceiptV1> {
        &self.receipt
    }

    /// The header of the response. `ended` holds the statistics of an answer that has
    /// ended, and is `None` for one whose body is still being written.
    pub(super) fn header(&self, ended: Option<&CursorStats>) -> Option<HeaderValue> {
        if self.native {
            return None;
        }
        match ended {
            Some(stats) => {
                let receipt = ReadReceiptV1::clone(&self.receipt);
                header_value(&receipt.settled(stats.truncated(), stats.partial))
            }
            // a body that fails after this is aborted, so one that arrives whole is whole
            None if !self.unsettled => header_value(&self.receipt),
            None => None,
        }
    }
}

/// The receipt of a Graph Store read, whose answer is whole or an error. `inferred` says
/// whether the target includes the inferred graph where the dataset has one.
pub(super) fn of_export(
    ds: &Dataset,
    snapshot: &Snapshot,
    resolved: Option<&sparkles::history::Resolved>,
    inferred: bool,
    opts: &QueryOptions,
    access: Option<&GraphAccess>,
    bytes: Option<u64>,
) -> ReadReceiptV1 {
    let stored = (inferred && holds_inferences(snapshot, access)).then(|| {
        let historical = resolved.is_some_and(|r| r.historical);
        Stored::at(ds, snapshot.commit, historical)
    });
    let derived = opts.rdfs.is_some().then(|| "rdfs".to_string());
    let mut receipt = receipt(
        ds,
        snapshot.commit,
        false,
        stored,
        derived,
        restricted(access),
    );
    receipt.caps.bytes = bytes.map(clamp);
    receipt.caps.time_ms = opts.timeout.map(millis);
    receipt
}

/// `receipt` as a header value. A header holds ASCII, so other characters are escaped.
pub(super) fn header_value(receipt: &ReadReceiptV1) -> Option<HeaderValue> {
    use std::fmt::Write;
    let json = serde_json::to_string(receipt).ok()?;
    let mut ascii = String::with_capacity(json.len());
    for c in json.chars() {
        if matches!(c, ' '..='~') {
            ascii.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(ascii, "\\u{unit:04x}").ok()?;
            }
        }
    }
    HeaderValue::from_str(&ascii).ok()
}

/// The materialized inferences that a read used.
struct Stored {
    profile: String,
    freshness: ReasoningFreshness,
    commits_since: Option<u64>,
}

impl Stored {
    /// The dataset's inferences as `Sparkles-Inferences` describes them at `commit`. The
    /// record describes the head's inferences, so those of a past state are unknown.
    fn at(ds: &Dataset, commit: u64, historical: bool) -> Stored {
        let reasoning = ds.dataset.reasoning();
        let profile = reasoning
            .record()
            .map_or_else(|| UNRECORDED.to_string(), |record| record.profile);
        let known = (!historical)
            .then(|| reasoning.freshness_at(commit))
            .flatten();
        let (freshness, commits_since) = match known.map(|f| (f.stale, f.commits_since)) {
            Some((Some(false), _)) => (ReasoningFreshness::Fresh, None),
            Some((Some(true), since)) => (ReasoningFreshness::Stale, since),
            _ => (ReasoningFreshness::Unknown, None),
        };
        Stored {
            profile,
            freshness,
            commits_since,
        }
    }
}

fn receipt(
    ds: &Dataset,
    commit: u64,
    outside: bool,
    stored: Option<Stored>,
    derived: Option<String>,
    restricted: bool,
) -> ReadReceiptV1 {
    let evidence = match (outside, &stored, &derived) {
        (true, _, _) => EvidenceSource::External,
        (_, Some(_), Some(_)) => EvidenceSource::Mixed,
        (_, Some(_), None) => EvidenceSource::Materialized,
        (_, None, Some(_)) => EvidenceSource::Derived,
        (_, None, None) => EvidenceSource::Asserted,
    };
    let reasoning = match (stored, derived) {
        (Some(stored), _) => {
            let mut reasoning = EffectiveReasoning::new(stored.profile, stored.freshness);
            // the count would tell a restricted caller of commits that its grants hide
            reasoning.commits_since = stored
                .commits_since
                .filter(|n| !restricted && *n <= MAX_INTEGER);
            reasoning
        }
        (None, Some(profile)) => EffectiveReasoning::new(profile, ReasoningFreshness::Fresh),
        (None, None) => EffectiveReasoning::none(),
    };
    let source = branches::ServingSource::of(ds);
    let mut receipt = ReadReceiptV1::new(
        ds.name.clone(),
        source.name,
        commit,
        evidence,
        reasoning,
        CompletionStatus::Complete,
    );
    receipt.dataset_id = Some(source.owner);
    receipt.branch_id = Some(source.branch);
    receipt
}

fn restricted(access: Option<&GraphAccess>) -> bool {
    access.is_some_and(|a| !a.reads_everything())
}

fn may_read_inferences(access: Option<&GraphAccess>) -> bool {
    access.is_none_or(|a| a.read.allows_named_iri(INFERRED_GRAPH))
}

/// Whether `snapshot` has a graph of materialized inferences that the caller may read.
fn holds_inferences(snapshot: &Snapshot, access: Option<&GraphAccess>) -> bool {
    may_read_inferences(access) && snapshot.lookup_iri(INFERRED_GRAPH).is_some()
}

fn clamp(n: u64) -> u64 {
    n.min(MAX_INTEGER)
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).map_or(MAX_INTEGER, clamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_holds_ascii_that_reads_back() {
        let receipt = ReadReceiptV1::new(
            "caf\u{e9}\u{1f600}\u{7f}",
            "main",
            7,
            EvidenceSource::Asserted,
            EffectiveReasoning::none(),
            CompletionStatus::Complete,
        );
        let header = header_value(&receipt).unwrap();
        let text = header.to_str().unwrap();
        assert!(text.contains(r"caf\u00e9\ud83d\ude00\u007f"), "{text}");
        assert_eq!(
            serde_json::from_str::<ReadReceiptV1>(text).unwrap(),
            receipt
        );
    }
}
