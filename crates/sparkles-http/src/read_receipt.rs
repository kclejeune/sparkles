//! Read receipts of the SPARQL query and Graph Store routes (spec C35).
//!
//! A read asks for a receipt with `receipt=true`. The Sparkles JSON format carries it as
//! `meta.readReceipt`, written after the rows, when the end of the answer is known. Every
//! other answer carries it as the `Sparkles-Read-Receipt` header. The header of an answer
//! that starts before its end is known is left out when that end could still change the
//! completion status.

use super::sparql::parse_cache;
use super::*;
use axum::http::HeaderValue;
use sparkles::access::GraphAccess;
use sparkles::read_receipt::{
    CompletionStatus, EffectiveReasoning, EvidenceSource, MAX_INTEGER, ReadReceiptV1,
    ReasoningFreshness,
};
use sparkles::reasoning::ReasoningRecord;
use sparkles::sparql::CursorStats;
use sparkles::sparql::evidence::{Reading, Sources, holds_inferences, sources};
use sparkles::sparql::reasoning::{Applied, EmptyRun, Materialization, ReadWarning};
use sparkles::store::{INFERRED_GRAPH, Snapshot};

/// The receipt of an answer whose format has no member for it, as JSON in ASCII.
pub(super) const SPARKLES_READ_RECEIPT: &str = "sparkles-read-receipt";

/// The profile of inferences whose materialization has no record.
const UNRECORDED: &str = "unknown";

/// Whether the request asked for a read receipt.
pub(super) fn wanted(params: &Params) -> bool {
    params.get("receipt").is_some_and(truthy)
}

/// The dataset's reasoning revision before a query with `opts` runs, when they add the
/// inferred graph. A changed record cannot describe the inferences of an earlier read.
pub(super) fn revision(ds: &Dataset, opts: &QueryOptions) -> Option<u64> {
    (!opts.default_graph_extra.is_empty()).then(|| ds.dataset.query_config_revision())
}

/// An opened query, of which the headers and the receipt tell the same. The export of a
/// projection is the query that it was planned with.
pub(super) struct Read<'a> {
    pub ds: &'a Dataset,
    pub query: &'a str,
    pub opts: &'a QueryOptions,
    pub execution: Reading<'a>,
    pub commit: u64,
    pub historical: bool,
    pub applied: Option<&'a Applied>,
    /// [`revision`] before the query ran
    pub revision: Option<u64>,
}

/// The materialized inferences that a query read. The receipt and the
/// `Sparkles-Inferences` header both state this one decision.
pub(super) struct Inferences(Option<Stored>);

impl Inferences {
    /// The `Sparkles-Inferences` header: absent for fresh inferences, and for those of a
    /// past state unless `reasoning=auto` read them although it found them stale.
    pub(super) fn header(&self) -> Option<HeaderValue> {
        let stored = self.0.as_ref().filter(|s| s.reported)?;
        match (stored.freshness, stored.commits_since) {
            (ReasoningFreshness::Stale, Some(n)) => {
                HeaderValue::from_str(&format!("stale; commits-since={n}")).ok()
            }
            (ReasoningFreshness::Stale, None) => Some(HeaderValue::from_static("stale")),
            (ReasoningFreshness::Unknown, _) => Some(HeaderValue::from_static("unknown")),
            _ => None,
        }
    }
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

impl Read<'_> {
    /// What the query can reach. The query has been parsed, so the parse cache answers for
    /// most, and one whose text names no graph needs no walk unless a receipt is `wanted`.
    pub(super) fn sources(&self, wanted: bool) -> Sources {
        let opts = self.opts;
        let protocol = !opts.default_graph_uris.is_empty() || !opts.named_graph_uris.is_empty();
        let walked = (wanted || protocol || may_name_graphs(self.query))
            .then(|| query_sources(self.ds, self.query, opts))
            .flatten();
        walked.unwrap_or_else(|| {
            let union = opts
                .union_default_graph
                .unwrap_or(self.ds.store.options().union_default_graph);
            Sources {
                inferred_graph: union && !opts.exclude_inferred_from_union,
                store_default: true,
                ..Default::default()
            }
        })
    }

    /// The materialized inferences that the query read. Unless a receipt is `wanted`,
    /// those that no header mentions are left out, which saves the search for them.
    pub(super) fn inferences(&self, sources: Sources, wanted: bool) -> Inferences {
        let access = self.opts.graphs.as_deref();
        // the query-time reasoner decides whether the query reads the overlay, which joins
        // no other default graph than the store's
        let overlay = sources.store_default
            && self.applied.map_or(
                !self.opts.default_graph_extra.is_empty(),
                Applied::reads_inferred,
            );
        if !(overlay || sources.inferred_graph) || !self.execution.may_read_inferences() {
            return Inferences(None);
        }
        // The executor's decision needs no lookup of the record, which could wait for a
        // publisher.
        let executed = self.applied.filter(|a| a.reads_inferred());
        if !wanted && (executed.is_some() || self.historical) && self.stale_read().is_none() {
            return Inferences(None);
        }
        let record = match executed {
            Some(_) => None,
            None => self.record(),
        };
        let mut stored = if self.historical {
            self.past()
        } else if let Some(applied) = executed {
            self.executed(applied)
        } else {
            Stored::recorded(self.ds, record.as_ref(), self.commit)
        };
        if !wanted && stored.freshness == ReasoningFreshness::Fresh {
            return Inferences(None);
        }
        // An index that cannot be read counts as having inferences, since the receipt then
        // claims less.
        if !self.execution.holds_inferences().unwrap_or(true) {
            // An overlay of a run that inferred nothing still counts, since a later run
            // could infer more. A caller whose protections hide triples is not told of such
            // a run, which would set it apart from a run whose inferences are all hidden.
            let empty_run = match executed {
                Some(_) => match self.execution.read_empty_run() {
                    Some(EmptyRun::Placed) => true,
                    Some(EmptyRun::Unplaced) => !self.historical,
                    None => false,
                },
                None => record.is_some_and(|r| r.inferred == 0 && self.wrote(&r)),
            };
            if !overlay || !empty_run || access.is_some_and(GraphAccess::hides_triples) {
                return Inferences(None);
            }
        }
        // the count would tell a restricted caller of commits that its grants hide
        if restricted(access) {
            stored.commits_since = None;
        }
        Inferences(Some(stored))
    }

    /// Whether the run of `record`, the dataset's last, can have written the inferences of
    /// the read's commit. A record without a position in this dataset is older than the live
    /// state, and its place among past states is unknown.
    fn wrote(&self, record: &ReasoningRecord) -> bool {
        record
            .ended_by(&self.ds.store, self.commit)
            .unwrap_or(!self.historical)
    }

    /// The dataset's record, for inferences on which the executor decided nothing. A query
    /// with a reasoner does not wait for a publisher, and a record that one holds counts as
    /// none, so the freshness is unknown.
    fn record(&self) -> Option<ReasoningRecord> {
        if self.opts.reasoning.is_some() {
            self.ds.try_with_reasoning(|r| r.cloned()).flatten()
        } else {
            self.ds.dataset.reasoning().record()
        }
    }

    /// The executor's finding when it read a materialization that is not known to be fresh.
    fn stale_read(&self) -> Option<ReadWarning> {
        self.applied
            .filter(|a| matches!(a.materialization, Materialization::StaleRead { .. }))
            .map(|_| self.execution.read_warning().unwrap_or(ReadWarning::Stale))
    }

    /// The inferences of a past state. The record describes the head's, and the executor
    /// decides by that record, so neither tells which run wrote the inferences of a past
    /// state. A stale read is known to be one only when no later run replaced them.
    fn past(&self) -> Stored {
        let warning = self.stale_read();
        let stale = warning == Some(ReadWarning::Stale)
            && self
                .ds
                .try_with_reasoning(|r| r.is_some_and(|r| self.wrote(r)))
                .unwrap_or(false);
        Stored {
            freshness: if stale {
                ReasoningFreshness::Stale
            } else {
                ReasoningFreshness::Unknown
            },
            reported: warning.is_some(),
            ..Stored::unknown()
        }
    }

    /// The live inferences that the executor read. Only it saw the pinned generation, and
    /// a lookup by commit can describe a replacement at the same position.
    fn executed(&self, applied: &Applied) -> Stored {
        let (freshness, commits_since) = match self.stale_read() {
            Some(ReadWarning::Unknown) => (ReasoningFreshness::Unknown, None),
            // the unchanged record adds the count if its UUID still matches in one guarded
            // read
            Some(ReadWarning::Stale) => (
                ReasoningFreshness::Stale,
                self.revision
                    .and_then(|rev| self.ds.try_reasoning_commits_since(rev, self.commit)),
            ),
            None => (ReasoningFreshness::Fresh, None),
        };
        // The executor's profile is that of the record it found. A run that replaced the
        // record after the snapshot was pinned did not write what the read saw.
        let unchanged = self.revision == Some(self.ds.dataset.query_config_revision())
            || self
                .ds
                .try_with_reasoning(|r| r.is_none_or(|r| self.wrote(r)))
                .unwrap_or(false);
        let profile = applied.profile.clone().filter(|_| unchanged);
        Stored {
            profile: profile.unwrap_or_else(|| UNRECORDED.to_string()),
            freshness,
            commits_since,
            reported: true,
        }
    }

    /// The receipt of the answer in the Sparkles JSON format when it is `native`, of at
    /// most `send` rows and `bytes` bytes.
    pub(super) fn receipt(
        &self,
        sources: Sources,
        inferences: &Inferences,
        kind: QueryKind,
        native: bool,
        send: Option<usize>,
        bytes: Option<u64>,
    ) -> Open {
        let derived = match self.applied {
            Some(a) => {
                // a DESCRIBE derives while it is written, after this
                a.derives()
                    .then(|| a.profile.clone().unwrap_or_else(|| UNRECORDED.into()))
            }
            None => self.opts.rdfs.is_some().then(|| "rdfs".to_string()),
        };
        let mut receipt = receipt(
            self.ds,
            self.commit,
            sources.outside,
            inferences.0.clone(),
            derived,
            restricted(self.opts.graphs.as_deref()),
        );
        // `send` shortens a SELECT in every format and a graph in the Sparkles format
        let send = match kind {
            QueryKind::Select => send,
            QueryKind::Ask => None,
            _ => send.filter(|_| native),
        };
        let described = self
            .opts
            .describe
            .max_triples
            .filter(|_| kind == QueryKind::Describe);
        receipt.caps.rows = [send.map(|n| n as u64), described]
            .into_iter()
            .flatten()
            .min()
            .map(clamp);
        receipt.caps.bytes = bytes.map(clamp);
        receipt.caps.time_ms = self.opts.timeout.map(millis);
        Open {
            unsettled: sources.silent || receipt.caps.rows.is_some(),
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
    // an index that cannot be read counts as having inferences
    let present =
        inferred && may_read_inferences(access) && holds_inferences(snapshot).unwrap_or(true);
    let stored = present.then(|| {
        if resolved.is_some_and(|r| r.historical) {
            Stored::unknown()
        } else {
            let record = ds.dataset.reasoning().record();
            Stored::recorded(ds, record.as_ref(), snapshot.commit)
        }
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
#[derive(Clone)]
struct Stored {
    profile: String,
    freshness: ReasoningFreshness,
    commits_since: Option<u64>,
    /// `Sparkles-Inferences` states the freshness, unless it is fresh
    reported: bool,
}

impl Stored {
    /// Inferences of which no record tells. The record describes the head's, so those of a
    /// past state are of an unknown run.
    fn unknown() -> Stored {
        Stored {
            profile: UNRECORDED.to_string(),
            freshness: ReasoningFreshness::Unknown,
            commits_since: None,
            reported: true,
        }
    }

    /// The dataset's inferences at `commit` of the live state as `record` describes them.
    /// One read of the record answers for the profile and the freshness.
    fn recorded(ds: &Dataset, record: Option<&ReasoningRecord>, commit: u64) -> Stored {
        let mut stored = Stored::unknown();
        let Some(record) = record else {
            return stored;
        };
        // a run that finished after the read's commit did not write what the read saw
        if record.commit.is_none_or(|c| c <= commit) {
            stored.profile.clone_from(&record.profile);
        }
        let known = sparkles::reasoning::freshness(record, &ds.store, commit);
        (stored.freshness, stored.commits_since) = match known.stale {
            Some(false) => (ReasoningFreshness::Fresh, None),
            Some(true) => (ReasoningFreshness::Stale, known.commits_since),
            None => (ReasoningFreshness::Unknown, None),
        };
        stored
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

/// What the text of `query` can reach, or `None` when it does not parse.
fn query_sources(ds: &Dataset, query: &str, opts: &QueryOptions) -> Option<Sources> {
    let parsed = parse_cache::parsed(query, opts).ok()?;
    let union = ds.store.options().union_default_graph;
    Some(sparkles::sparql::depth::with_stack(parsed.depth(), || {
        sources(&parsed, opts, union)
    }))
}

/// Whether the caller's grants hide part of the dataset.
fn restricted(access: Option<&GraphAccess>) -> bool {
    access.is_some_and(|a| !a.reads_everything())
}

fn may_read_inferences(access: Option<&GraphAccess>) -> bool {
    access.is_none_or(|a| a.read.allows_named_iri(INFERRED_GRAPH))
}

/// Whether the text of a query can name a graph, which takes the keyword FROM or GRAPH in
/// any case. An escape could spell either.
fn may_name_graphs(query: &str) -> bool {
    let text = query.as_bytes();
    let at = |i: usize, word: &[u8]| {
        text[i..]
            .get(..word.len())
            .is_some_and(|w| w.eq_ignore_ascii_case(word))
    };
    text.iter().enumerate().any(|(i, b)| match b {
        b'f' | b'F' => at(i, b"from"),
        b'g' | b'G' => at(i, b"graph"),
        b'\\' => at(i, b"\\u"),
        _ => false,
    })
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
    fn a_text_can_name_a_graph() {
        for q in [
            "ASK FROM <urn:g> {}",
            "ask { graph ?g {} }",
            r"ASK { \u0047RAPH ?g {} }",
        ] {
            assert!(may_name_graphs(q), "{q}");
        }
        for q in ["", "ASK { ?s ?p ?o }", r#"ASK { ?s ?p "a\tf" } #gr"#] {
            assert!(!may_name_graphs(q), "{q}");
        }
    }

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
