//! Shared Turtle store construction and short-form SPARQL result helpers for
//! integration tests using the `ex:` (`http://ex/`) prefix.

#![allow(dead_code)]

use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use std::collections::BTreeMap;

/// Build an in-memory store from Turtle text with `@prefix ex: <http://ex/> .` prepended.
pub fn store_of(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        format!("@prefix ex: <http://ex/> .\n{ttl}").into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

/// The local name of an `ex:` IRI, a literal's lexical value, `-` for unbound, or the term as text.
pub fn short(t: &Option<oxrdf::Term>) -> String {
    match t {
        None => "-".into(),
        Some(oxrdf::Term::NamedNode(n)) => n
            .as_str()
            .strip_prefix("http://ex/")
            .unwrap_or(n.as_str())
            .to_string(),
        Some(oxrdf::Term::Literal(l)) => l.value().to_string(),
        Some(t) => t.to_string(),
    }
}

/// Run a SELECT query prefixed with `prefixes` under `opts`, returning shortened rows.
pub fn rows_with(
    s: &Store,
    prefixes: &str,
    q: &str,
    opts: &QueryOptions,
) -> Vec<BTreeMap<String, String>> {
    let r =
        query(s.snapshot(), &format!("{prefixes}{q}"), opts).unwrap_or_else(|e| panic!("{q}: {e}"));
    r.rows()
        .unwrap()
        .iter()
        .map(|row| {
            r.variables()
                .iter()
                .zip(row.values())
                .map(|(v, t)| (v.clone(), short(t)))
                .collect()
        })
        .collect()
}

/// Run a SELECT query prefixed with `prefixes` with default options, returning shortened rows.
pub fn rows(s: &Store, prefixes: &str, q: &str) -> Vec<BTreeMap<String, String>> {
    rows_with(s, prefixes, q, &QueryOptions::default())
}

/// Run a query prefixed with `prefixes` expecting an error, returning its display text.
pub fn error(s: &Store, prefixes: &str, q: &str) -> String {
    match query(
        s.snapshot(),
        &format!("{prefixes}{q}"),
        &QueryOptions::default(),
    ) {
        Ok(_) => panic!("{q}: expected an error"),
        Err(e) => e.to_string(),
    }
}
