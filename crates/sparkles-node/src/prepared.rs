//! Reusable prepared SPARQL queries (spec X10 §7.4 / P05 item 32).
//!
//! `NativeDataset::prepare` parses and validates the query once off the JavaScript thread,
//! retaining the parsed AST inside an executor closure so repeated executions skip SPARQL
//! parsing (`parse_ms == 0.0`) while validating bound parameter names against the query.

use super::*;
use sparkles::store::Snapshot;
use std::collections::HashSet;

type ParsedExecutor =
    Arc<dyn Fn(Arc<Snapshot>, &QueryOptions) -> sparkles::Result<QueryResult> + Send + Sync>;

/// Extracted metadata of a parsed SPARQL query from its canonical `Display` form.
pub(crate) struct QueryMetadata {
    pub(crate) kind: &'static str,
    pub(crate) variables: Vec<String>,
    pub(crate) parameters: Vec<String>,
}

/// Inspect the canonical SPARQL serialization produced by `spargebra::Query::fmt`.
pub(crate) fn inspect_canonical(canonical: &str, original: &str) -> QueryMetadata {
    let body = strip_leading_base(canonical);
    let kind = if starts_keyword(body, "SELECT") {
        "select"
    } else if starts_keyword(body, "ASK") {
        "ask"
    } else if starts_keyword(body, "CONSTRUCT") {
        "construct"
    } else if starts_keyword(body, "DESCRIBE") {
        "describe"
    } else {
        "select"
    };
    let parameters = extract_variables(canonical);
    let variables = if kind == "select" {
        extract_select_variables(body, original, &parameters)
    } else {
        Vec::new()
    };
    QueryMetadata {
        kind,
        variables,
        parameters,
    }
}

fn strip_leading_base(s: &str) -> &str {
    let mut rest = s.trim_start();
    while starts_keyword(rest, "BASE") || starts_keyword(rest, "PREFIX") {
        if let Some(pos) = rest.find('\n') {
            rest = rest[pos + 1..].trim_start();
        } else {
            break;
        }
    }
    rest
}

fn starts_keyword(s: &str, kw: &str) -> bool {
    s.len() >= kw.len()
        && s[..kw.len()].eq_ignore_ascii_case(kw)
        && s.as_bytes()
            .get(kw.len())
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
}

/// Scan all SPARQL `?var` / `$var` tokens outside IRIs (`<...>`) and string literals.
fn extract_variables(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'<' => {
                // Skip IRI reference (note: `<` can also be less-than, so only skip if closed on same token without whitespace)
                let mut j = i + 1;
                let mut closed = false;
                while j < bytes.len() {
                    let b = bytes[j];
                    if b == b'>' {
                        closed = true;
                        j += 1;
                        break;
                    }
                    if b.is_ascii_whitespace() || b == b'<' || b == b'"' {
                        break;
                    }
                    j += 1;
                }
                i = if closed { j } else { i + 1 };
            }
            b'"' | b'\'' => {
                let q = bytes[i];
                let triple = bytes.get(i..i + 3) == Some(&[q, q, q]);
                i += if triple { 3 } else { 1 };
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if triple {
                        if bytes.get(i..i + 3) == Some(&[q, q, q]) {
                            i += 3;
                            break;
                        }
                    } else if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'?' | b'$' => {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && is_var_char(bytes[end]) {
                    end += 1;
                }
                if end > start {
                    let name = &text[start..end];
                    if seen.insert(name.to_owned()) {
                        out.push(name.to_owned());
                    }
                    i = end;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

fn is_var_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn is_select_star(original: &str) -> bool {
    let body = strip_leading_base(original);
    if !starts_keyword(body, "SELECT") {
        return false;
    }
    let mut rest = body["SELECT".len()..].trim_start();
    if starts_keyword(rest, "DISTINCT") {
        rest = rest["DISTINCT".len()..].trim_start();
    } else if starts_keyword(rest, "REDUCED") {
        rest = rest["REDUCED".len()..].trim_start();
    }
    rest.starts_with('*')
}

fn extract_select_variables(body: &str, original: &str, all_vars: &[String]) -> Vec<String> {
    if is_select_star(original) {
        let orig = extract_variables(original);
        return if orig.is_empty() {
            all_vars.to_vec()
        } else {
            orig
        };
    }
    // Find header slice between SELECT [DISTINCT|REDUCED] and WHERE / FROM / {
    let mut rest = body["SELECT".len()..].trim_start();
    if starts_keyword(rest, "DISTINCT") {
        rest = rest["DISTINCT".len()..].trim_start();
    } else if starts_keyword(rest, "REDUCED") {
        rest = rest["REDUCED".len()..].trim_start();
    }
    let mut header_end = rest.len();
    let mut depth = 0usize;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'{' if depth == 0 => {
                header_end = i;
                break;
            }
            _ if depth == 0 => {
                let tail = &rest[i..];
                if (i == 0 || !is_var_char(bytes[i - 1]))
                    && (starts_keyword(tail, "WHERE") || starts_keyword(tail, "FROM"))
                {
                    header_end = i;
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let header = rest[..header_end].trim();
    if header == "*" {
        // Preserve original text order for SELECT *
        let orig = extract_variables(original);
        return if orig.is_empty() {
            all_vars.to_vec()
        } else {
            orig
        };
    }
    // Extract top-level projected variables: bare `?v` or `(... AS ?v)`
    let mut vars = Vec::new();
    let mut seen = HashSet::new();
    let mut pos = 0;
    let hbytes = header.as_bytes();
    while pos < hbytes.len() {
        if hbytes[pos] == b'(' {
            let start = pos;
            let mut d = 1usize;
            pos += 1;
            while pos < hbytes.len() && d > 0 {
                if hbytes[pos] == b'(' {
                    d += 1;
                } else if hbytes[pos] == b')' {
                    d -= 1;
                }
                pos += 1;
            }
            let expr = &header[start..pos];
            // Last variable in `(... AS ?alias)` is the projected variable
            if let Some(last) = extract_variables(expr).into_iter().last()
                && seen.insert(last.clone())
            {
                vars.push(last);
            }
        } else if matches!(hbytes[pos], b'?' | b'$') {
            let start = pos + 1;
            let mut end = start;
            while end < hbytes.len() && is_var_char(hbytes[end]) {
                end += 1;
            }
            if end > start {
                let name = header[start..end].to_owned();
                if seen.insert(name.clone()) {
                    vars.push(name);
                }
            }
            pos = end;
        } else {
            pos += 1;
        }
    }
    vars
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

#[napi]
pub struct NativePreparedQuery {
    shared: Mutex<Option<Arc<Shared>>>,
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
            .clone()
            .ok_or_else(|| invalid("prepared query is closed"))?;
        let mut v = parse(&options)?;
        // Validate every binding key is mentioned in the prepared query (X10 §2.2).
        if let Some(bindings) = v.get("bindings").and_then(Value::as_object) {
            for k in bindings.keys() {
                let name = k.trim_start_matches(['?', '$']);
                if !self.parameter_set.contains(name) {
                    return Err(invalid(format!(
                        "binding variable '?{name}' is not mentioned in the prepared query"
                    )));
                }
            }
        }
        // Merge prepared baseIri and prefixes as defaults unless overridden per execution.
        if v["baseIri"].is_null()
            && let Some(base) = &self.base_iri
        {
            v["baseIri"] = Value::String(base.clone());
        }
        if !self.prefixes.is_empty() {
            let mut merged = serde_json::Map::new();
            for (k, uri) in &self.prefixes {
                merged.insert(k.clone(), Value::String(uri.clone()));
            }
            if let Some(extra) = v.get("prefixes").and_then(Value::as_object) {
                for (k, val) in extra {
                    merged.insert(k.clone(), val.clone());
                }
            }
            v["prefixes"] = Value::Object(merged);
        }

        let flag = cancel.flag.clone();
        let mode = execution(&v, false)?;
        let text = self.text.clone();
        let kind = self.kind;
        let executor = self.executor.clone();
        match mode {
            sparkles::sparql::ExecutionMode::Streaming => {
                let permit = query_permit(&v, &flag).await?;
                let cancellation = flag.clone();
                let cursor =
                    blocking(move || open_query_cursor(&shared.ds, &text, &v, flag, mode)).await?;
                drop(permit);
                NativeResult::streaming(cursor, cancellation).map_err(err)
            }
            sparkles::sparql::ExecutionMode::Auto if v["at"].is_null() => {
                // In auto mode, execute via the pre-parsed AST for eager queries, avoiding
                // re-parsing on every execution.
                let _permit = query_permit(&v, &flag).await?;
                let first = first_batch_option(&v);
                blocking(move || {
                    let opts = query_options(&v, flag)?;
                    let applied = shared.ds.with_query_defaults(&opts).into_owned();
                    let result =
                        execute_prepared_on(shared.ds.snapshot(), &text, kind, &executor, applied)?;
                    NativeResult::query(result).with_first(first)
                })
                .await
            }
            _ => {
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
                                    deadline: opts
                                        .timeout
                                        .and_then(|t| Instant::now().checked_add(t)),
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
            let canonical = parsed.to_string();
            let meta = inspect_canonical(&canonical, &text);
            let parameter_set: HashSet<String> = meta.parameters.iter().cloned().collect();
            let executor: ParsedExecutor = Arc::new(move |snap, opts| {
                sparkles::sparql::execute_query(snap, &parsed, opts, 0.0)
            });
            Ok(NativePreparedQuery {
                shared: Mutex::new(Some(shared)),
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
    fn inspects_select_ask_construct_describe() {
        let q = "SELECT ?s ?name WHERE { ?s <http://ex.org/name> ?name . FILTER(?name != \"?ignored\") }";
        let parsed = sparkles::sparql::parse_query(q, None, &[]).unwrap();
        let meta = inspect_canonical(&parsed.to_string(), q);
        assert_eq!(meta.kind, "select");
        assert_eq!(meta.variables, vec!["s", "name"]);
        assert!(meta.parameters.contains(&"s".to_string()));
        assert!(meta.parameters.contains(&"name".to_string()));
        assert!(!meta.parameters.contains(&"ignored".to_string()));

        let ask = "ASK { ?s <http://ex.org/p> ?o }";
        let parsed_ask = sparkles::sparql::parse_query(ask, None, &[]).unwrap();
        let meta_ask = inspect_canonical(&parsed_ask.to_string(), ask);
        assert_eq!(meta_ask.kind, "ask");
        assert!(meta_ask.variables.is_empty());
        assert_eq!(meta_ask.parameters, vec!["s", "o"]);
    }
}
