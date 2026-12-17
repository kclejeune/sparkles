//! Typed retrieval over a pinned state. The same property functions implement
//! ranking, graph visibility, index selection and cancellation for SPARQL.
use crate::handles::{TextHits, TextSearch};
use crate::vector::{self, Metric, config::SearchMode};
use crate::{Error, QueryRequest, ReadSnapshot, Result};
use oxrdf::{Literal, NamedNode, Term};

#[derive(Clone, Debug)]
pub enum VectorQuery {
    Coordinates(Vec<f32>),
    Entity(NamedNode),
    /// Text for an index with a configured embedding provider.
    Text(String),
}

#[derive(Clone, Debug)]
pub struct VectorSearch {
    pub predicate: NamedNode,
    pub query: VectorQuery,
    pub limit: usize,
    pub graph: Option<NamedNode>,
    pub metric: Option<Metric>,
    pub mode: SearchMode,
}

impl VectorSearch {
    pub fn new(predicate: NamedNode, query: VectorQuery, limit: usize) -> Self {
        Self {
            predicate,
            query,
            limit,
            graph: None,
            metric: None,
            mode: Default::default(),
        }
    }

    fn arguments(&self) -> Result<String> {
        check_limit(self.limit)?;
        let target = match &self.query {
            VectorQuery::Coordinates(v) => {
                if !(1..=vector::MAX_DIM).contains(&v.len()) || !v.iter().all(|x| x.is_finite()) {
                    return Err(Error::invalid(
                        "invalid vector dimension or non-finite coordinate",
                    ));
                }
                vector::literal(v).to_string()
            }
            VectorQuery::Entity(n) => n.to_string(),
            VectorQuery::Text(t) => Literal::new_simple_literal(t.as_str()).to_string(),
        };
        let mut args = format!("{} {target} {}", self.predicate, self.limit);
        if let Some(metric) = self.metric {
            args.push_str(&format!(" \"metric:{}\"", metric.name()));
        }
        if self.mode.exact {
            args.push_str(" \"exact:true\"");
        }
        if let Some(ef) = self.mode.ef {
            SearchMode::validate_ef(ef)?;
            args.push_str(&format!(" \"ef:{ef}\""));
        }
        Ok(args)
    }
}

fn check_limit(n: usize) -> Result<()> {
    if !(1..=vector::MAX_K).contains(&n) {
        return Err(Error::invalid(format!(
            "search limit must be 1..={}",
            vector::MAX_K
        )));
    }
    Ok(())
}

/// The vector graph applies to both rankings. Candidate depths are independent
/// of the number of subjects returned after reciprocal rank fusion.
#[derive(Clone, Debug)]
pub struct HybridSearch {
    pub vector: VectorSearch,
    pub text: String,
    pub predicates: Vec<NamedNode>,
    pub text_limit: usize,
    pub limit: usize,
}

#[derive(Clone, Debug)]
pub struct SearchHits {
    pub commit: u64,
    pub hits: Vec<SearchHit>,
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub subject: Term,
    pub score: f64,
    /// A missing rank means the corresponding list did not include this subject.
    pub text_rank: Option<u64>,
    pub vector_rank: Option<u64>,
}

impl ReadSnapshot {
    pub fn search_text(&self, search: &TextSearch) -> Result<TextHits> {
        self.ds.indexes().text().hits(self.snap.clone(), search)
    }

    pub fn search_vector(
        &self,
        search: &VectorSearch,
        request: &QueryRequest,
    ) -> Result<SearchHits> {
        let call = format!(
            "(?s ?score) <urn:x-sparkles:vectorSearch> ({})",
            search.arguments()?
        );
        self.ranked(call, search.graph.as_ref(), false, request)
    }

    pub fn search_hybrid(
        &self,
        search: &HybridSearch,
        request: &QueryRequest,
    ) -> Result<SearchHits> {
        check_limit(search.limit)?;
        check_limit(search.text_limit)?;
        let predicates = search
            .predicates
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        let text = Literal::new_simple_literal(search.text.as_str());
        let call = format!(
            "(?s ?score ?tr ?vr) <urn:x-sparkles:hybridSearch> (({predicates} {text} {}) ({}) {})",
            search.text_limit,
            search.vector.arguments()?,
            search.limit
        );
        self.ranked(call, search.vector.graph.as_ref(), true, request)
    }

    fn ranked(
        &self,
        call: String,
        graph: Option<&NamedNode>,
        hybrid: bool,
        request: &QueryRequest,
    ) -> Result<SearchHits> {
        if !request.options().initial_bindings.is_empty()
            || !request.options().list_bindings.is_empty()
        {
            return Err(Error::invalid(
                "snapshot search does not accept SPARQL variable bindings",
            ));
        }
        let pattern = match graph {
            Some(g) => format!("GRAPH {g} {{ {call} }}"),
            None => call,
        };
        // Preserve the engine's native ranking, including ascending L2 distance.
        let ranks = if hybrid { "?tr ?vr" } else { "" };
        let query = format!("SELECT ?s ?score {ranks} WHERE {{ {pattern} }}");
        let mut cursor = self.select_cursor(&query, request, &Default::default())?;
        let mut hits = Vec::new();
        while let Some(batch) = cursor.next_batch()? {
            for i in 0..batch.len() {
                let row = batch.row(i)?;
                let values = row.values();
                let literal = |i| match values.get(i) {
                    Some(Some(Term::Literal(value))) => Ok(Some(value.value())),
                    None | Some(None) => Ok(None),
                    _ => Err(Error::invalid("expected a numeric search result")),
                };
                let rank = |i| {
                    literal(i)?
                        .map(|s| s.parse().map_err(|_| Error::invalid("invalid search rank")))
                        .transpose()
                };
                hits.push(SearchHit {
                    subject: values[0]
                        .clone()
                        .ok_or_else(|| Error::invalid("missing search subject"))?,
                    score: literal(1)?
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| Error::invalid("missing search score"))?,
                    text_rank: rank(2)?,
                    vector_rank: rank(3)?,
                });
            }
        }
        Ok(SearchHits {
            commit: self.commit(),
            hits,
        })
    }
}
