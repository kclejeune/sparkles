//! Prepared SPARQL query metadata inspection and graph-binding helpers.
//!
//! Shared by the language bindings (`sparkles-py`, `sparkles-node`, `sparkles-ffi`) to
//! derive query form, outer projection variables, and parameter variables from a parsed
//! query's SSE algebra serialization without duplicating tokenizer or ordering logic.

use crate::sparql::{QueryKind, QueryOptions};
use oxrdf::Term;
use std::collections::HashSet;

/// Metadata extracted from a parsed SPARQL query's algebra (SSE).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryMetadata {
    pub kind: QueryKind,
    pub variables: Vec<String>,
    pub parameters: Vec<String>,
}

impl QueryMetadata {
    /// Lowercase SPARQL query form name (`"select"`, `"ask"`, `"construct"`, `"describe"`).
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            QueryKind::Select => "select",
            QueryKind::Ask => "ask",
            QueryKind::Construct => "construct",
            QueryKind::Describe => "describe",
        }
    }
}

/// Inspect a parsed SPARQL query via its SSE algebra serialization (`spargebra::Query::to_sse`).
///
/// Using SSE guarantees UTF-8 safety for Unicode variable names, exact query-form detection,
/// and exact outer projection scope (excluding subquery-local variables and avoiding
/// false clause-boundary matches on variables such as `?where` or `?from`).
pub fn inspect_sse(sse: &str, original: &str) -> QueryMetadata {
    inspect_sse_indexed(sse, original).0
}

/// Keep the set used for deduplication when the query will be bound repeatedly.
pub(crate) fn inspect_sse_indexed(sse: &str, original: &str) -> (QueryMetadata, HashSet<String>) {
    let tokens = tokenize_sse(sse);
    let mut parameters = Vec::new();
    let mut seen_params = HashSet::new();
    for tok in &tokens {
        if let SseTok::Var(name) = tok
            && seen_params.insert(name.clone())
        {
            parameters.push(name.clone());
        }
    }

    let (kind, mut variables) = inspect_outer_form(&tokens);
    if kind == QueryKind::Select && is_outer_select_star(original) && variables.len() > 1 {
        reorder_select_star(original, &mut variables);
    }

    (
        QueryMetadata {
            kind,
            variables,
            parameters,
        },
        seen_params,
    )
}

/// Promote scalar `NamedNode` and `Literal` entries in `opts.initial_bindings` to
/// single-element `opts.list_bindings` entries for `CONSTRUCT`/`DESCRIBE` queries,
/// keeping blank-node bindings in `initial_bindings`.
pub fn promote_graph_bindings(opts: &mut QueryOptions) {
    let mut kept = Vec::new();
    for (name, term) in std::mem::take(&mut opts.initial_bindings) {
        if matches!(term, Term::NamedNode(_) | Term::Literal(_)) {
            opts.list_bindings.push((name, vec![term]));
        } else {
            kept.push((name, term));
        }
    }
    opts.initial_bindings = kept;
}

#[derive(Debug, PartialEq, Eq)]
enum SseTok {
    LParen,
    RParen,
    Var(String),
    Atom(String),
}

/// UTF-8 safe tokenizer for spargebra SSE output.
///
/// Skips `<...>` IRIs and `"..."` string literals (with backslash escapes) as opaque atoms
/// so variable names inside IRIs or string literals are never treated as variables.
fn tokenize_sse(sse: &str) -> Vec<SseTok> {
    let mut out = Vec::new();
    let mut chars = sse.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        match ch {
            '(' => out.push(SseTok::LParen),
            ')' => out.push(SseTok::RParen),
            '<' => {
                // Distinguish SSE comparison operators `(< ...)` / `(<= ...)` (always in
                // operator position immediately after `(` and followed by ASCII space or a
                // delimiter) from `<iri>` tokens. Valid IRIs may contain non-ASCII Unicode
                // whitespace such as U+00A0 and must be consumed opaquely through `>`.
                let rest = &sse[idx..];
                let op_len = if out.last() == Some(&SseTok::LParen) {
                    if rest.starts_with("<=")
                        && rest[2..]
                            .starts_with(|c: char| c.is_ascii_whitespace() || c == '(' || c == ')')
                    {
                        Some(2)
                    } else if rest[1..]
                        .starts_with(|c: char| c.is_ascii_whitespace() || c == '(' || c == ')')
                    {
                        Some(1)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(len) = op_len {
                    if len == 2 {
                        chars.next();
                    }
                    out.push(SseTok::Atom(sse[idx..idx + len].to_owned()));
                } else {
                    let mut end = idx + ch.len_utf8();
                    for (j, c) in chars.by_ref() {
                        end = j + c.len_utf8();
                        if c == '>' {
                            break;
                        }
                    }
                    out.push(SseTok::Atom(sse[idx..end].to_owned()));
                }
            }
            '"' => {
                let mut end = idx + ch.len_utf8();
                let mut escaped = false;
                for (j, c) in chars.by_ref() {
                    end = j + c.len_utf8();
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    if c == '\\' {
                        escaped = true;
                        continue;
                    }
                    if c == '"' {
                        break;
                    }
                }
                // Consume optional language tag (@en) or datatype (^^<...>)
                while let Some(&(_, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    if next == '<' {
                        for (j, c) in chars.by_ref() {
                            end = j + c.len_utf8();
                            if c == '>' {
                                break;
                            }
                        }
                    } else if let Some((j, c)) = chars.next() {
                        end = j + c.len_utf8();
                    }
                }
                out.push(SseTok::Atom(sse[idx..end].to_owned()));
            }
            '?' => {
                let start = idx + ch.len_utf8();
                let mut end = start;
                while let Some(&(j, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    end = j + next.len_utf8();
                    chars.next();
                }
                if end > start {
                    out.push(SseTok::Var(sse[start..end].to_owned()));
                } else {
                    out.push(SseTok::Atom("?".to_owned()));
                }
            }
            _ => {
                let mut end = idx + ch.len_utf8();
                while let Some(&(j, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    end = j + next.len_utf8();
                    chars.next();
                }
                out.push(SseTok::Atom(sse[idx..end].to_owned()));
            }
        }
    }
    out
}

/// Skip one complete S-expression (atom or balanced `(...)`) starting at `pos`.
fn skip_sexp(tokens: &[SseTok], pos: usize) -> usize {
    match tokens.get(pos) {
        None => pos,
        Some(SseTok::LParen) => {
            let mut depth = 1usize;
            let mut i = pos + 1;
            while i < tokens.len() && depth > 0 {
                match tokens[i] {
                    SseTok::LParen => depth += 1,
                    SseTok::RParen => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            i
        }
        Some(_) => pos + 1,
    }
}

fn inspect_outer_form(tokens: &[SseTok]) -> (QueryKind, Vec<String>) {
    let mut pos = 0usize;
    // Unwrap optional `(base <iri> <form>)` and `(dataset (...) <form>)`.
    loop {
        if tokens.get(pos) != Some(&SseTok::LParen) {
            break;
        }
        match tokens.get(pos + 1) {
            Some(SseTok::Atom(head)) if head == "base" => {
                pos = skip_sexp(tokens, pos + 2);
            }
            Some(SseTok::Atom(head)) if head == "dataset" => {
                pos = skip_sexp(tokens, pos + 2);
            }
            _ => break,
        }
    }

    if tokens.get(pos) != Some(&SseTok::LParen) {
        return (QueryKind::Select, Vec::new());
    }
    match tokens.get(pos + 1) {
        Some(SseTok::Atom(head)) if head == "construct" => {
            return (QueryKind::Construct, Vec::new());
        }
        Some(SseTok::Atom(head)) if head == "describe" => return (QueryKind::Describe, Vec::new()),
        Some(SseTok::Atom(head)) if head == "ask" => return (QueryKind::Ask, Vec::new()),
        _ => {}
    }

    // SELECT query: unwrap outer solution modifiers (slice, distinct, reduced, order)
    // to locate the outermost `(project (?v1 ?v2 ...) <inner>)`.
    loop {
        if tokens.get(pos) != Some(&SseTok::LParen) {
            return (QueryKind::Select, Vec::new());
        }
        match tokens.get(pos + 1) {
            Some(SseTok::Atom(head)) if head == "project" => {
                let mut vars = Vec::new();
                if tokens.get(pos + 2) == Some(&SseTok::LParen) {
                    let mut i = pos + 3;
                    while i < tokens.len() && tokens[i] != SseTok::RParen {
                        if let SseTok::Var(name) = &tokens[i] {
                            vars.push(name.clone());
                        }
                        i += 1;
                    }
                }
                return (QueryKind::Select, vars);
            }
            Some(SseTok::Atom(head)) if head == "distinct" || head == "reduced" => {
                pos += 2;
            }
            Some(SseTok::Atom(head)) if head == "slice" => {
                // `(slice <start> <len> <inner>)`
                let after_start = skip_sexp(tokens, pos + 2);
                pos = skip_sexp(tokens, after_start);
            }
            Some(SseTok::Atom(head)) if head == "order" => {
                // `(order (<cond>...) <inner>)`
                pos = skip_sexp(tokens, pos + 2);
            }
            _ => return (QueryKind::Select, Vec::new()),
        }
    }
}

/// Check whether the outermost query clause (ignoring comments, BASE, PREFIX) is `SELECT *`.
pub(crate) fn is_outer_select_star(original: &str) -> bool {
    let mut rest = skip_ws_and_comments(original);
    loop {
        if let Some(after) = strip_keyword(rest, "BASE") {
            let after = skip_ws_and_comments(after);
            rest = skip_ws_and_comments(skip_iri(after));
        } else if let Some(after) = strip_keyword(rest, "PREFIX") {
            let after = skip_ws_and_comments(after);
            // Skip prefix name up to ':' then IRI
            let Some(colon) = after.find(':') else {
                return false;
            };
            let after_colon = skip_ws_and_comments(&after[colon + 1..]);
            rest = skip_ws_and_comments(skip_iri(after_colon));
        } else {
            break;
        }
    }
    let Some(after_select) = strip_keyword(rest, "SELECT") else {
        return false;
    };
    let mut after = skip_ws_and_comments(after_select);
    if let Some(a) = strip_keyword(after, "DISTINCT") {
        after = skip_ws_and_comments(a);
    } else if let Some(a) = strip_keyword(after, "REDUCED") {
        after = skip_ws_and_comments(a);
    }
    after.starts_with('*')
}

fn skip_ws_and_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with('#') {
            match s.find(['\n', '\r']) {
                Some(nl) => s = &s[nl + 1..],
                None => return "",
            }
        } else {
            return s;
        }
    }
}

fn skip_iri(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix('<')
        && let Some(end) = rest.find('>')
    {
        return &rest[end + 1..];
    }
    s
}

fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let head = s.get(..kw.len())?;
    if !head.eq_ignore_ascii_case(kw) {
        return None;
    }
    let rest = &s[kw.len()..];
    if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    Some(rest)
}

/// Reorder the already-projected outer variables of `SELECT *` by first appearance in `original`,
/// matching `sparkles_core::sparql::select_star_order` without introducing subquery-local vars.
fn reorder_select_star(original: &str, vars: &mut [String]) {
    // A name in a comment, string or IRI cannot establish projection order.
    // Consume escapes as a unit so an escaped quote or '#' cannot start a token.
    static OPAQUE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r####"(?sx)
            \\. | \#[^\r\n]* | <[^<>\x00-\x20"{}|^`\\]*>
            | """(?:\\.|[^\\])*?""" | '''(?:\\.|[^\\])*?'''
            | "(?:\\.|[^"\\])*" | '(?:\\.|[^'\\])*'
        "####,
        )
        .unwrap()
    });
    let original = OPAQUE.replace_all(original, " ");
    let pos = |v: &str| {
        [format!("?{v}"), format!("${v}")]
            .iter()
            .filter_map(|pat| {
                original
                    .match_indices(pat.as_str())
                    .find(|(i, _)| {
                        !original[i + pat.len()..]
                            .starts_with(|c: char| c.is_alphanumeric() || c == '_')
                    })
                    .map(|(i, _)| i)
            })
            .min()
            .unwrap_or(usize::MAX)
    };
    vars.sort_by_cached_key(|v| pos(v));
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxrdf::{BlankNode, Literal, NamedNode};

    #[test]
    fn inspects_select_ask_construct_describe_unicode_keywords_and_subqueries() {
        let q = "SELECT ?s ?name WHERE { ?s <http://ex.org/name> ?name . FILTER(?name != \"?ignored\") }";
        let parsed = crate::sparql::parse_query(q, None, &[]).unwrap();
        let meta = inspect_sse(&parsed.to_sse(), q);
        assert_eq!(meta.kind, QueryKind::Select);
        assert_eq!(meta.kind_name(), "select");
        assert_eq!(meta.variables, vec!["s", "name"]);
        assert!(meta.parameters.contains(&"s".to_string()));
        assert!(meta.parameters.contains(&"name".to_string()));
        assert!(!meta.parameters.contains(&"ignored".to_string()));

        // Unicode variable names must never panic
        let uni = "SELECT ?é WHERE { ?é <urn:p> ?o . }";
        let parsed_uni = crate::sparql::parse_query(uni, None, &[]).unwrap();
        let meta_uni = inspect_sse(&parsed_uni.to_sse(), uni);
        assert_eq!(meta_uni.kind, QueryKind::Select);
        assert_eq!(meta_uni.variables, vec!["é"]);
        assert!(meta_uni.parameters.contains(&"é".to_string()));
        assert!(meta_uni.parameters.contains(&"o".to_string()));

        // Variables named ?where and ?from must not truncate the projection
        let kw = "SELECT ?where ?from WHERE { ?where <urn:p> ?from }";
        let parsed_kw = crate::sparql::parse_query(kw, None, &[]).unwrap();
        let meta_kw = inspect_sse(&parsed_kw.to_sse(), kw);
        assert_eq!(meta_kw.variables, vec!["where", "from"]);

        // Subquery-local variables must not leak into outer SELECT * projection
        let sub = "SELECT * WHERE { { SELECT ?x WHERE { ?x <urn:p> ?hidden } } }";
        let parsed_sub = crate::sparql::parse_query(sub, None, &[]).unwrap();
        let meta_sub = inspect_sse(&parsed_sub.to_sse(), sub);
        assert_eq!(meta_sub.kind, QueryKind::Select);
        assert_eq!(meta_sub.variables, vec!["x"]);

        // Outer SELECT * preserves original variable order of projected variables
        let star = "# leading comment\nPREFIX ex: <http://ex.org/>\nSELECT DISTINCT * WHERE { ?b ex:p $a } ORDER BY ?a LIMIT 5";
        let parsed_star = crate::sparql::parse_query(star, None, &[]).unwrap();
        let meta_star = inspect_sse(&parsed_star.to_sse(), star);
        assert_eq!(meta_star.variables, vec!["b", "a"]);

        // ASK, CONSTRUCT, and DESCRIBE
        let ask = "ASK { ?s <http://ex.org/p> ?o }";
        let parsed_ask = crate::sparql::parse_query(ask, None, &[]).unwrap();
        let meta_ask = inspect_sse(&parsed_ask.to_sse(), ask);
        assert_eq!(meta_ask.kind, QueryKind::Ask);
        assert_eq!(meta_ask.kind_name(), "ask");
        assert!(meta_ask.variables.is_empty());
        assert_eq!(meta_ask.parameters, vec!["o", "s"]);

        let con = "CONSTRUCT { ?s <urn:p> ?o } WHERE { ?s <urn:q> ?o }";
        let parsed_con = crate::sparql::parse_query(con, None, &[]).unwrap();
        let meta_con = inspect_sse(&parsed_con.to_sse(), con);
        assert_eq!(meta_con.kind, QueryKind::Construct);
        assert_eq!(meta_con.kind_name(), "construct");
        assert!(meta_con.variables.is_empty());

        let desc = "DESCRIBE ?s WHERE { ?s <urn:p> ?o }";
        let parsed_desc = crate::sparql::parse_query(desc, None, &[]).unwrap();
        let meta_desc = inspect_sse(&parsed_desc.to_sse(), desc);
        assert_eq!(meta_desc.kind, QueryKind::Describe);
        assert_eq!(meta_desc.kind_name(), "describe");
        assert!(meta_desc.variables.is_empty());
        let mut desc_params = meta_desc.parameters.clone();
        desc_params.sort();
        assert_eq!(desc_params, vec!["o", "s"]);

        // Less-than and less-than-or-equal comparison parameters must not be swallowed as IRIs
        for cmp in ["<", "<="] {
            let q = format!("SELECT ?s WHERE {{ ?s <urn:p> ?v FILTER(?v {cmp} ?ceiling) }}");
            let parsed_cmp = crate::sparql::parse_query(&q, None, &[]).unwrap();
            let meta_cmp = inspect_sse(&parsed_cmp.to_sse(), &q);
            assert_eq!(meta_cmp.kind, QueryKind::Select);
            assert_eq!(meta_cmp.variables, vec!["s"]);
            assert!(
                meta_cmp.parameters.contains(&"ceiling".to_string()),
                "missing ?ceiling for operator {cmp}: {:?}",
                meta_cmp.parameters
            );
        }

        // Valid IRIs containing Unicode whitespace (U+00A0) stay opaque through `>`
        let nbsp_ask = "BASE <http://example.org/a\u{00a0}b/> ASK { ?s <p> ?v }";
        let parsed_nbsp_ask = crate::sparql::parse_query(nbsp_ask, None, &[]).unwrap();
        let meta_nbsp_ask = inspect_sse(&parsed_nbsp_ask.to_sse(), nbsp_ask);
        assert_eq!(meta_nbsp_ask.kind, QueryKind::Ask);
        assert!(meta_nbsp_ask.variables.is_empty());
        assert_eq!(meta_nbsp_ask.parameters, vec!["s", "v"]);

        let nbsp_sel = "SELECT ?s WHERE { ?s <http://example.org/p\u{00a0}?ghost)> ?v }";
        let parsed_nbsp_sel = crate::sparql::parse_query(nbsp_sel, None, &[]).unwrap();
        let meta_nbsp_sel = inspect_sse(&parsed_nbsp_sel.to_sse(), nbsp_sel);
        assert_eq!(meta_nbsp_sel.kind, QueryKind::Select);
        assert_eq!(meta_nbsp_sel.variables, vec!["s"]);
        assert_eq!(meta_nbsp_sel.parameters, vec!["s", "v"]);
        assert!(!meta_nbsp_sel.parameters.contains(&"ghost".to_string()));
    }

    #[test]
    fn promotes_named_node_and_literal_graph_bindings_only() {
        let iri = Term::NamedNode(NamedNode::new_unchecked("http://ex.org/a"));
        let lit = Term::Literal(Literal::new_simple_literal("hello"));
        let bnode = Term::BlankNode(BlankNode::new_unchecked("b1"));
        let mut opts = QueryOptions {
            initial_bindings: vec![
                ("s".to_string(), iri.clone()),
                ("o".to_string(), lit.clone()),
                ("b".to_string(), bnode.clone()),
            ],
            ..Default::default()
        };
        promote_graph_bindings(&mut opts);
        assert_eq!(opts.initial_bindings, vec![("b".to_string(), bnode)]);
        assert_eq!(
            opts.list_bindings,
            vec![("s".to_string(), vec![iri]), ("o".to_string(), vec![lit])]
        );
    }
}
