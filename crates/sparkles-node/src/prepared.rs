//! Prepared SPARQL queries with parsed-AST reuse and parameter validation.
//!
//! `NativeDataset::prepare` parses and validates the query once off the JavaScript thread,
//! derives query form, outer projection variables, and parameter variables from the parsed
//! algebra (SSE), and retains the parsed AST so eager executions skip SPARQL parsing
//! (`parseMs === 0`) while planning per execution against the target snapshot.

use super::*;
use sparkles::store::Snapshot;
use std::collections::HashSet;

type ParsedExecutor =
    Arc<dyn Fn(Arc<Snapshot>, &QueryOptions) -> sparkles::Result<QueryResult> + Send + Sync>;

/// Metadata extracted from a parsed SPARQL query's algebra (SSE).
pub(crate) struct QueryMetadata {
    pub(crate) kind: &'static str,
    pub(crate) variables: Vec<String>,
    pub(crate) parameters: Vec<String>,
}

/// Inspect a parsed SPARQL query via its SSE algebra serialization (`spargebra::Query::to_sse`).
///
/// Using SSE guarantees UTF-8 safety for Unicode variable names, exact query-form detection,
/// and exact outer projection scope (excluding subquery-local variables and avoiding
/// false clause-boundary matches on variables such as `?where` or `?from`).
pub(crate) fn inspect_sse(sse: &str, original: &str) -> QueryMetadata {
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
    if kind == "select" && is_outer_select_star(original) && variables.len() > 1 {
        reorder_select_star(original, &mut variables);
    }

    QueryMetadata {
        kind,
        variables,
        parameters,
    }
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

fn inspect_outer_form(tokens: &[SseTok]) -> (&'static str, Vec<String>) {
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
        return ("select", Vec::new());
    }
    match tokens.get(pos + 1) {
        Some(SseTok::Atom(head)) if head == "construct" => return ("construct", Vec::new()),
        Some(SseTok::Atom(head)) if head == "describe" => return ("describe", Vec::new()),
        Some(SseTok::Atom(head)) if head == "ask" => return ("ask", Vec::new()),
        _ => {}
    }

    // SELECT query: unwrap outer solution modifiers (slice, distinct, reduced, order)
    // to locate the outermost `(project (?v1 ?v2 ...) <inner>)`.
    loop {
        if tokens.get(pos) != Some(&SseTok::LParen) {
            return ("select", Vec::new());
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
                return ("select", vars);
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
            _ => return ("select", Vec::new()),
        }
    }
}

/// Check whether the outermost query clause (ignoring comments, BASE, PREFIX) is `SELECT *`.
fn is_outer_select_star(original: &str) -> bool {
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
            match s.find('\n') {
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

fn promote_graph_bindings(opts: &mut QueryOptions) {
    let mut kept = Vec::new();
    for (name, term) in std::mem::take(&mut opts.initial_bindings) {
        if matches!(term, oxrdf::Term::NamedNode(_) | oxrdf::Term::Literal(_)) {
            opts.list_bindings.push((name, vec![term]));
        } else {
            kept.push((name, term));
        }
    }
    opts.initial_bindings = kept;
}

fn execute_prepared_on(
    snap: Arc<Snapshot>,
    text: &str,
    kind: &str,
    executor: &ParsedExecutor,
    mut applied: QueryOptions,
) -> sparkles::Result<QueryResult> {
    if matches!(kind, "construct" | "describe") && !applied.initial_bindings.is_empty() {
        promote_graph_bindings(&mut applied);
        return sparkles::sparql::query(snap, text, &applied);
    }
    let mut result = executor(snap, &applied)?;
    if result.kind == QueryKind::Select {
        sparkles::sparql::select_star_order(text, &mut result)?;
    }
    Ok(result)
}

fn open_prepared_cursor(
    ds: &Dataset,
    text: &str,
    kind: &str,
    v: &Value,
    flag: Arc<AtomicBool>,
    mode: sparkles::sparql::ExecutionMode,
) -> sparkles::Result<sparkles::sparql::QueryExecution> {
    let mut opts = query_options(v, flag)?;
    if matches!(kind, "construct" | "describe") && !opts.initial_bindings.is_empty() {
        promote_graph_bindings(&mut opts);
    }
    let cursor_opts = sparkles::sparql::CursorOptions {
        batch_rows: v["batchSize"]
            .as_u64()
            .unwrap_or(4096)
            .try_into()
            .map_err(|_| EngineError::invalid("batchSize is too large"))?,
        batch_bytes: v["batchBytes"]
            .as_u64()
            .unwrap_or(1 << 20)
            .try_into()
            .map_err(|_| EngineError::invalid("batchBytes is too large"))?,
        fallback: if v["allowMaterialization"].as_bool() == Some(false) {
            sparkles::sparql::FallbackPolicy::RejectMaterialization
        } else {
            sparkles::sparql::FallbackPolicy::AllowMaterialization
        },
    };
    if let Some(at) = v["at"].as_str() {
        let history = sparkles::history::HistoryOptions {
            cancel: opts.cancel.clone(),
            deadline: opts.timeout.and_then(|t| Instant::now().checked_add(t)),
        };
        let snapshot = ds.store().snapshot_at(&at.parse()?, &history)?.0;
        sparkles::sparql::query_execution(
            snapshot,
            text,
            &ds.with_query_defaults(&opts),
            &cursor_opts,
            mode,
        )
    } else {
        ds.query_execution_with(text, &opts, &cursor_opts, mode)
    }
}

#[napi]
pub struct NativePreparedQuery {
    /// Weak reference so an unclosed prepared handle never keeps a closed persistent store
    /// or its directory lock alive.
    shared: Mutex<Option<Weak<Shared>>>,
    text: String,
    base_iri: Option<String>,
    prefixes: Vec<(String, String)>,
    kind: &'static str,
    variables: Vec<String>,
    parameters: Vec<String>,
    parameter_set: HashSet<String>,
    executor: ParsedExecutor,
}

#[napi]
impl NativePreparedQuery {
    #[napi]
    pub fn info(&self) -> String {
        json!({
            "kind": self.kind,
            "variables": self.variables,
            "parameters": self.parameters,
            "text": self.text,
        })
        .to_string()
    }

    #[napi]
    pub fn close(&self) {
        self.shared.lock().take();
    }

    #[napi]
    pub async fn execute(
        &self,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<NativeResult> {
        let shared = self
            .shared
            .lock()
            .as_ref()
            .ok_or_else(|| invalid("prepared query is closed"))?
            .upgrade()
            .ok_or_else(|| invalid("the dataset is closed"))?;
        let mut v = parse(&options)?;
        // Parse-affecting options are fixed at prepare() time so every execution mode
        // evaluates identical resolved IRIs.
        if !v["baseIri"].is_null() {
            return Err(invalid(
                "baseIri is fixed when the query is prepared and cannot be overridden per execution",
            ));
        }
        if !v["prefixes"].is_null() {
            return Err(invalid(
                "prefixes are fixed when the query is prepared and cannot be overridden per execution",
            ));
        }
        // Validate every binding key is mentioned in the prepared query.
        let mut has_bindings = false;
        if let Some(bindings) = v.get("bindings").and_then(Value::as_object) {
            has_bindings = !bindings.is_empty();
            for k in bindings.keys() {
                let name = k.trim_start_matches(['?', '$']);
                if !self.parameter_set.contains(name) {
                    return Err(invalid(format!(
                        "binding variable '?{name}' is not mentioned in the prepared query"
                    )));
                }
            }
        }
        // Apply preparation-time baseIri and prefixes uniformly across all modes.
        if let Some(base) = &self.base_iri {
            v["baseIri"] = Value::String(base.clone());
        }
        if !self.prefixes.is_empty() {
            let mut map = serde_json::Map::new();
            for (k, uri) in &self.prefixes {
                map.insert(k.clone(), Value::String(uri.clone()));
            }
            v["prefixes"] = Value::Object(map);
        }

        let flag = cancel.flag.clone();
        let mode = execution(&v, false)?;
        let strict = v["allowMaterialization"].as_bool() == Some(false);
        let text = self.text.clone();
        let kind = self.kind;
        let executor = self.executor.clone();

        // Preserve ordinary automatic streaming and strict materialization refusal:
        // - Explicit Streaming always opens a cursor.
        // - Auto with `allowMaterialization: false` routes through strict cursor admission.
        // - Auto without bindings routes through `query_execution` so large scans stream
        //   and OOM-retryable queries fall back to a cursor.
        // - Eager (and Auto with bindings when materialization is allowed, where core
        //   never auto-streams) executes the retained parsed AST directly (`parseMs == 0`).
        let use_policy_cursor = mode == sparkles::sparql::ExecutionMode::Streaming
            || (mode == sparkles::sparql::ExecutionMode::Auto && (strict || !has_bindings));

        if use_policy_cursor {
            let permit = query_permit(&v, &flag).await?;
            let first = first_batch_option(&v);
            let cancellation = flag.clone();
            let result = blocking(move || {
                match open_prepared_cursor(&shared.ds, &text, kind, &v, flag, mode)? {
                    sparkles::sparql::QueryExecution::Eager(result) => {
                        NativeResult::query(result.into_result()).with_first(first)
                    }
                    cursor => NativeResult::streaming(cursor, cancellation),
                }
            })
            .await?;
            drop(permit);
            Ok(result)
        } else {
            let _permit = query_permit(&v, &flag).await?;
            let first = first_batch_option(&v);
            blocking(move || {
                let opts = query_options(&v, flag)?;
                let snap = if let Some(at) = v["at"].as_str() {
                    shared
                        .ds
                        .store()
                        .snapshot_at(
                            &at.parse()?,
                            &sparkles::history::HistoryOptions {
                                cancel: opts.cancel.clone(),
                                deadline: opts.timeout.and_then(|t| Instant::now().checked_add(t)),
                            },
                        )?
                        .0
                } else {
                    shared.ds.snapshot()
                };
                let applied = shared.ds.with_query_defaults(&opts).into_owned();
                let result = execute_prepared_on(snap, &text, kind, &executor, applied)?;
                NativeResult::query(result).with_first(first)
            })
            .await
        }
    }
}

#[napi]
impl NativeDataset {
    #[napi]
    pub async fn prepare(
        &self,
        text: String,
        options: String,
    ) -> napi::Result<NativePreparedQuery> {
        let shared = self.get(false)?;
        let weak_shared = Arc::downgrade(&shared);
        let v = parse(&options)?;
        let base_iri = v["baseIri"].as_str().map(str::to_owned);
        let mut prefixes = Vec::new();
        if let Some(map) = v.get("prefixes").and_then(Value::as_object) {
            for (k, val) in map {
                prefixes.push((
                    k.clone(),
                    val.as_str()
                        .ok_or_else(|| invalid("prefix must be a string"))?
                        .to_owned(),
                ));
            }
        }
        blocking(move || {
            let parsed = sparkles::sparql::parse_query(&text, base_iri.as_deref(), &prefixes)?;
            let sse = parsed.to_sse();
            let meta = inspect_sse(&sse, &text);
            let parameter_set: HashSet<String> = meta.parameters.iter().cloned().collect();
            let executor: ParsedExecutor = Arc::new(move |snap, opts| {
                sparkles::sparql::execute_query(snap, &parsed, opts, 0.0)
            });
            Ok(NativePreparedQuery {
                shared: Mutex::new(Some(weak_shared)),
                text,
                base_iri,
                prefixes,
                kind: meta.kind,
                variables: meta.variables,
                parameters: meta.parameters,
                parameter_set,
                executor,
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_select_ask_construct_unicode_keywords_and_subqueries() {
        let q = "SELECT ?s ?name WHERE { ?s <http://ex.org/name> ?name . FILTER(?name != \"?ignored\") }";
        let parsed = sparkles::sparql::parse_query(q, None, &[]).unwrap();
        let meta = inspect_sse(&parsed.to_sse(), q);
        assert_eq!(meta.kind, "select");
        assert_eq!(meta.variables, vec!["s", "name"]);
        assert!(meta.parameters.contains(&"s".to_string()));
        assert!(meta.parameters.contains(&"name".to_string()));
        assert!(!meta.parameters.contains(&"ignored".to_string()));

        // Unicode variable names must never panic
        let uni = "SELECT ?é WHERE { ?é <urn:p> ?o . }";
        let parsed_uni = sparkles::sparql::parse_query(uni, None, &[]).unwrap();
        let meta_uni = inspect_sse(&parsed_uni.to_sse(), uni);
        assert_eq!(meta_uni.kind, "select");
        assert_eq!(meta_uni.variables, vec!["é"]);
        assert!(meta_uni.parameters.contains(&"é".to_string()));
        assert!(meta_uni.parameters.contains(&"o".to_string()));

        // Variables named ?where and ?from must not truncate the projection
        let kw = "SELECT ?where ?from WHERE { ?where <urn:p> ?from }";
        let parsed_kw = sparkles::sparql::parse_query(kw, None, &[]).unwrap();
        let meta_kw = inspect_sse(&parsed_kw.to_sse(), kw);
        assert_eq!(meta_kw.variables, vec!["where", "from"]);

        // Subquery-local variables must not leak into outer SELECT * projection
        let sub = "SELECT * WHERE { { SELECT ?x WHERE { ?x <urn:p> ?hidden } } }";
        let parsed_sub = sparkles::sparql::parse_query(sub, None, &[]).unwrap();
        let meta_sub = inspect_sse(&parsed_sub.to_sse(), sub);
        assert_eq!(meta_sub.kind, "select");
        assert_eq!(meta_sub.variables, vec!["x"]);

        // Outer SELECT * preserves original variable order of projected variables
        let star = "SELECT * WHERE { ?b <urn:p> ?a }";
        let parsed_star = sparkles::sparql::parse_query(star, None, &[]).unwrap();
        let meta_star = inspect_sse(&parsed_star.to_sse(), star);
        assert_eq!(meta_star.variables, vec!["b", "a"]);

        // ASK & CONSTRUCT
        let ask = "ASK { ?s <http://ex.org/p> ?o }";
        let parsed_ask = sparkles::sparql::parse_query(ask, None, &[]).unwrap();
        let meta_ask = inspect_sse(&parsed_ask.to_sse(), ask);
        assert_eq!(meta_ask.kind, "ask");
        assert!(meta_ask.variables.is_empty());
        assert_eq!(meta_ask.parameters, vec!["s", "o"]);

        let con = "CONSTRUCT { ?s <urn:p> ?o } WHERE { ?s <urn:q> ?o }";
        let parsed_con = sparkles::sparql::parse_query(con, None, &[]).unwrap();
        let meta_con = inspect_sse(&parsed_con.to_sse(), con);
        assert_eq!(meta_con.kind, "construct");
        assert!(meta_con.variables.is_empty());

        // Less-than and less-than-or-equal comparison parameters must not be swallowed as IRIs
        for cmp in ["<", "<="] {
            let q = format!("SELECT ?s WHERE {{ ?s <urn:p> ?v FILTER(?v {cmp} ?ceiling) }}");
            let parsed_cmp = sparkles::sparql::parse_query(&q, None, &[]).unwrap();
            let meta_cmp = inspect_sse(&parsed_cmp.to_sse(), &q);
            assert_eq!(meta_cmp.kind, "select");
            assert_eq!(meta_cmp.variables, vec!["s"]);
            assert!(
                meta_cmp.parameters.contains(&"ceiling".to_string()),
                "missing ?ceiling for operator {cmp}: {:?}",
                meta_cmp.parameters
            );
        }

        // Valid IRIs containing Unicode whitespace (U+00A0) stay opaque through `>`
        let nbsp_ask = "BASE <http://example.org/a\u{00a0}b/> ASK { ?s <p> ?v }";
        let parsed_nbsp_ask = sparkles::sparql::parse_query(nbsp_ask, None, &[]).unwrap();
        let meta_nbsp_ask = inspect_sse(&parsed_nbsp_ask.to_sse(), nbsp_ask);
        assert_eq!(meta_nbsp_ask.kind, "ask");
        assert!(meta_nbsp_ask.variables.is_empty());
        assert_eq!(meta_nbsp_ask.parameters, vec!["s", "v"]);

        let nbsp_sel = "SELECT ?s WHERE { ?s <http://example.org/p\u{00a0}?ghost)> ?v }";
        let parsed_nbsp_sel = sparkles::sparql::parse_query(nbsp_sel, None, &[]).unwrap();
        let meta_nbsp_sel = inspect_sse(&parsed_nbsp_sel.to_sse(), nbsp_sel);
        assert_eq!(meta_nbsp_sel.kind, "select");
        assert_eq!(meta_nbsp_sel.variables, vec!["s"]);
        assert_eq!(meta_nbsp_sel.parameters, vec!["s", "v"]);
        assert!(!meta_nbsp_sel.parameters.contains(&"ghost".to_string()));
    }
}
