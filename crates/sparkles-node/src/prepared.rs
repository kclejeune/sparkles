//! Prepared SPARQL queries with parsed-AST reuse and parameter validation.
//!
//! `NativeDataset::prepare` parses and validates the query once off the JavaScript thread,
//! derives query form, outer projection variables, and parameter variables from the parsed
//! algebra (SSE), and retains the parsed AST so eager executions skip SPARQL parsing
//! (`parseMs === 0`) while planning per execution against the target snapshot.

use super::*;
use sparkles::prepared::{inspect_sse, promote_graph_bindings};
use sparkles::store::Snapshot;
use std::collections::HashSet;

type ParsedExecutor =
    Arc<dyn Fn(Arc<Snapshot>, &QueryOptions) -> sparkles::Result<QueryResult> + Send + Sync>;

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
            let kind = meta.kind_name();
            let parameter_set: HashSet<String> = meta.parameters.iter().cloned().collect();
            let executor: ParsedExecutor = Arc::new(move |snap, opts| {
                sparkles::sparql::execute_query(snap, &parsed, opts, 0.0)
            });
            Ok(NativePreparedQuery {
                shared: Mutex::new(Some(weak_shared)),
                text,
                base_iri,
                prefixes,
                kind,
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
    fn maps_shared_inspector_kind_names() {
        for (q, want) in [
            ("SELECT ?s WHERE { ?s <urn:p> ?o }", "select"),
            ("ASK { ?s <urn:p> ?o }", "ask"),
            (
                "CONSTRUCT { ?s <urn:p> ?o } WHERE { ?s <urn:q> ?o }",
                "construct",
            ),
            ("DESCRIBE ?s WHERE { ?s <urn:p> ?o }", "describe"),
        ] {
            let parsed = sparkles::sparql::parse_query(q, None, &[]).unwrap();
            let meta = inspect_sse(&parsed.to_sse(), q);
            assert_eq!(meta.kind_name(), want);
        }
    }
}
