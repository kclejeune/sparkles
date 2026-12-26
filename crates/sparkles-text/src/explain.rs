//! Score explanations of queries with clauses that a document does not match.
//!
//! Tantivy explains every optional clause of a boolean query that matches, and most of its
//! weights seek a new scorer to the document wherever that scorer stands. A clause without
//! a match has a scorer that starts past the document, and a scorer must not seek
//! backwards.

use tantivy::query::{EnableScoring, Explanation, Query, QueryClone, Scorer, Weight};
use tantivy::{DocId, DocSet, Score, SegmentReader, TantivyError, Term};

/// Whether `weight` matches `doc`, without a seek backwards.
pub(crate) fn matches(
    weight: &dyn Weight,
    reader: &SegmentReader,
    doc: DocId,
) -> tantivy::Result<bool> {
    let mut scorer = weight.scorer(reader, 1.0)?;
    Ok(scorer.doc() <= doc && scorer.seek(doc) == doc)
}

/// An optional clause of a boolean query, which is explained only for a document that it
/// matches. It has the scorer of the query that it holds, so a search does not change.
#[derive(Debug)]
pub(crate) struct Optional(pub Box<dyn Query>);

impl Clone for Optional {
    fn clone(&self) -> Self {
        Self(self.0.box_clone())
    }
}

impl Query for Optional {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(OptionalWeight(self.0.weight(scoring)?)))
    }

    fn query_terms<'a>(&'a self, visitor: &mut dyn FnMut(&'a Term, bool)) {
        self.0.query_terms(visitor);
    }
}

struct OptionalWeight(Box<dyn Weight>);

impl Weight for OptionalWeight {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        self.0.scorer(reader, boost)
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        if !matches(self.0.as_ref(), reader, doc)? {
            return Err(TantivyError::InvalidArgument(format!(
                "doc {doc} does not match"
            )));
        }
        self.0.explain(reader, doc)
    }
}
