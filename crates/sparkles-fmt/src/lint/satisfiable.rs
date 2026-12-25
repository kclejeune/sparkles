//! `unsatisfiable-pattern`: the patterns of a query or update that the ontology of
//! [`LintOptions::terminology`](super::LintOptions::terminology) leaves without a match.
//! The rule reads the algebra of the reference parser and points at a class or property
//! of the text.

use super::{Cst, LintError, Out};
use crate::check::Algebra;
use crate::terminology::conflicts;
use crate::tree::TokenId;
use spargebra::algebra::GraphPattern;
use spargebra::{GraphUpdateOperation, Query};
use std::collections::HashMap;

const RULE: &str = "unsatisfiable-pattern";

pub(super) fn run(c: &Cst<'_, '_>, algebra: &Algebra, out: &mut Out<'_>) -> Result<(), LintError> {
    let Some(terminology) = out.opts.terminology.clone() else {
        return Ok(());
    };
    if !out.on(RULE) || !out.prebound.is_empty() {
        return Ok(());
    }
    let patterns: Vec<&GraphPattern> = match algebra {
        Algebra::Query(q) => match q.as_ref() {
            Query::Select { pattern, .. }
            | Query::Construct { pattern, .. }
            | Query::Describe { pattern, .. }
            | Query::Ask { pattern, .. } => vec![pattern],
        },
        Algebra::Update(u) => u
            .operations
            .iter()
            .filter_map(|o| match o {
                GraphUpdateOperation::DeleteInsert { pattern, .. } => Some(pattern.as_ref()),
                _ => None,
            })
            .collect(),
    };
    let opts = out.opts;
    let mut found = Vec::new();
    for pattern in patterns {
        let more = conflicts(pattern, terminology.as_ref(), &|| opts.check().is_err());
        found.extend(more.map_err(|_| LintError::Timeout)?);
    }
    if found.is_empty() {
        return Ok(());
    }
    // where the document first writes each IRI, and its text there
    let mut written: HashMap<String, TokenId> = HashMap::new();
    for i in 0..c.tree.tokens.len() {
        out.tick()?;
        let t = TokenId(i as u32);
        if let Some(iri) = c.iri(t) {
            written.entry(iri).or_insert(t);
        }
    }
    for f in found {
        // a relative IRI is not found as it is written, and the finding is then about
        // the document
        let (start, end) = f
            .term()
            .and_then(|iri| written.get(iri))
            .map_or((0, 0), |t| c.span(*t));
        let message = f.message(&mut |iri| match written.get(iri) {
            Some(t) => c.text(*t).to_string(),
            None => format!("<{iri}>"),
        });
        out.report(RULE, start, end, message);
    }
    Ok(())
}
