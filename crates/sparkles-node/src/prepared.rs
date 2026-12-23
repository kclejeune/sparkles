//! Prepared SPARQL queries with parsed-AST reuse and parameter validation.
//!
//! `NativeDataset::prepare` parses and validates the query once off the JavaScript thread,
//! derives query form, outer projection variables, and parameter variables from the parsed
//! algebra (SSE), and retains the parsed AST so scalar SELECT executions skip SPARQL parsing
//! (`parseMs === 0`) while planning per execution against the target snapshot.

use super::*;
use sparkles::PreparedQuery;
use sparkles_binding_support::prepared;

#[napi]
pub struct NativePreparedQuery {
    /// Weak reference so an unclosed prepared handle never keeps a closed persistent store
    /// or its directory lock alive.
    shared: Mutex<Option<Weak<Shared>>>,
    query: PreparedQuery,
}

#[napi]
impl NativePreparedQuery {
    #[napi]
    pub fn info(&self) -> String {
        json!({
            "kind": self.query.metadata().kind_name(),
            "variables": self.query.metadata().variables,
            "parameters": self.query.metadata().parameters,
            "text": self.query.text(),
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
        let v = parse(&options)?;
        let deadline = operation_deadline(&v).map_err(err)?;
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
                prepared::validate_parameter(&self.query, name).map_err(invalid)?;
            }
        }

        let flag = cancel.flag.clone();
        let mode = execution(&v, false)?;
        let strict = v["allowMaterialization"].as_bool() == Some(false);
        let query = self.query.clone();
        // Bound Auto reads retain the addon’s eager delivery unless strict
        // admission was requested. Unbound Auto reads stream.
        let use_policy_cursor = mode == sparkles::sparql::ExecutionMode::Streaming
            || (mode == sparkles::sparql::ExecutionMode::Auto && (strict || !has_bindings));

        let _permit = query_permit(&v, &flag, deadline).await?;
        let first = first_batch_option(&v);
        blocking(move || {
            let mut opts = read_options(&shared.ds, &v, flag.clone(), false, deadline)?;
            // The engine accepts sigils on scalar names. VALUES insertion and
            // the prepared metadata both use the bare variable name.
            for (name, _) in &mut opts.initial_bindings {
                let bare = name.trim_start_matches(['?', '$']);
                name.drain(..name.len() - bare.len());
            }
            let cursor = use_policy_cursor.then(|| cursor_options(&v)).transpose()?;
            let snap = query_snapshot(&shared.ds, &v, &mut opts)?;
            if let Some(cursor) = cursor {
                let execution = prepared::execute(&query, snap, &opts, &cursor, mode)?;
                NativeResult::streaming(execution, flag)
            } else {
                NativeResult::query(prepared::eager(&query, snap, &opts)?).with_first(first)
            }
        })
        .await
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
            Ok(NativePreparedQuery {
                shared: Mutex::new(Some(weak_shared)),
                query: PreparedQuery::parse(&text, base_iri.as_deref(), &prefixes)?,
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
            let parsed = PreparedQuery::parse(q, None, &[]).unwrap();
            assert_eq!(parsed.metadata().kind_name(), want);
        }
    }
}
