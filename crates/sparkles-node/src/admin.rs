//! Property-handle administration. All engine work stays off the JavaScript thread.
use super::*;
use serde::Serialize;
use sparkles::history::{At, SnapshotOptions};
#[cfg(feature = "failpoints")]
mod algo_stats_probe;
#[cfg(test)]
mod algo_stats_tests;
#[cfg(test)]
mod graph_groups_tests;
fn value<T: Serialize>(v: T) -> sparkles::Result<Value> {
    serde_json::to_value(v).map_err(|e| EngineError::invalid(e.to_string()))
}
fn snapshot(s: sparkles::history::NamedSnapshot) -> Value {
    json!({
        "name": s.name,
        "seq": s.seq,
        "commit": s.commit,
        "createdMs": s.created_ms,
        "note": s.note,
        "expiresMs": s.expires_ms,
        "generation": s.generation,
        "reconstructable": s.reconstructable,
        "warm": s.warm,
    })
}
fn history(h: sparkles::history::HistoryStatus) -> Value {
    json!({
        "head": h.head,
        "reconstructable": h.reconstructable,
        "generations": h.generations.iter().map(|g|json!({
            "name": g.name,
            "baseSeq": g.base_seq,
            "endSeq": g.end_seq,
            "bytes": g.bytes,
            "current": g.current,
            "heldBy": g.held_by.iter().map(ToString::to_string).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "bytes": h.bytes,
        "retention": h.retention,
        "snapshots": h.snapshots,
        "catalog": h.catalog,
        "firstCommit": h.first_commit,
        "cacheEntries": h.cache_entries,
        "cacheBytes": h.cache_bytes,
        "hits": h.hits,
        "misses": h.misses,
        "materializations": h.materializations,
        "materializeSeconds": h.materialize_seconds,
    })
}
#[cfg(any(feature = "shacl", feature = "shex"))]
fn guard_outcome(o: sparkles::handles::GuardOutcome) -> sparkles::Result<Value> {
    use sparkles::handles::GuardOutcome::*;
    match o {
        Installed(s) => Ok(json!({ "installed": true, "validation": s })),
        NotConforming(s) => Ok(json!({ "installed": false, "validation": s })),
        Removed => Ok(json!({ "installed": false, "removed": true })),
        _ => Err(EngineError::unsupported("unknown guard outcome")),
    }
}
fn merge_options(
    a: &Value,
    ctl: &sparkles::task::Control,
) -> sparkles::Result<sparkles::branch::MergeOptions> {
    Ok(sparkles::branch::MergeOptions {
        scope: match a["scope"].as_str().unwrap_or("predicate") {
            "quad" => sparkles::branch::ConflictScope::Quad,
            "predicate" | "cell" => sparkles::branch::ConflictScope::Cell,
            "subject" => sparkles::branch::ConflictScope::Subject,
            _ => return Err(EngineError::invalid("unknown conflict scope")),
        },
        squash: a["squash"].as_bool().unwrap_or(false),
        write: sparkles::guard::WriteOptions {
            message: a["message"].as_str().map(Arc::from),
            cancel: Some(ctl.cancel.flag()),
            deadline: ctl.deadline,
            ..Default::default()
        },
        cancel: Some(ctl.cancel.flag()),
        deadline: ctl.deadline,
        ..Default::default()
    })
}
fn merge_result(o: sparkles::branch::MergeOutcome) -> sparkles::Result<Value> {
    match o {
        sparkles::branch::MergeOutcome::Merged(report) => Ok(json!({
            "merged": true,
            "receipt": report.commit.as_ref().map(receipt),
            "report": report,
        })),
        sparkles::branch::MergeOutcome::UpToDate(report) => {
            Ok(json!({ "merged": false, "upToDate": true, "report": report }))
        }
        sparkles::branch::MergeOutcome::Conflicts(report) => {
            Ok(json!({ "merged": false, "conflicts": report }))
        }
    }
}
fn text<'a>(v: &'a Value, k: &str) -> sparkles::Result<&'a str> {
    v[k].as_str()
        .ok_or_else(|| EngineError::invalid(format!("{k} must be a string")))
}
fn number(v: &Value, k: &str) -> sparkles::Result<u64> {
    if let Some(n) = v[k].as_u64() {
        return Ok(n);
    }
    text(v, k)?
        .parse()
        .map_err(|_| EngineError::invalid(format!("{k} must be an unsigned integer")))
}
fn decode<T: serde::de::DeserializeOwned>(v: &Value) -> sparkles::Result<T> {
    serde_json::from_value(v.clone()).map_err(|e| EngineError::invalid(e.to_string()))
}
// Encode only engine uint64 metadata. Application JSON and typed config
// documents retain their lexical/value types across the transport.
fn meta_with(v: Value, key: &str, extra_u64: bool) -> Value {
    if matches!(
        key,
        "definition" | "config" | "variables" | "data" | "default" | "settings"
    ) || (key == "payload" && !extra_u64)
    {
        // a job's payload is the application's own, unlike the payload of an evidence view
        return v;
    }
    let is_u64 =
        u64_field(key) || (extra_u64 && matches!(key, "revision" | "number" | "start" | "end"));
    match v {
        Value::Number(ref n) if is_u64 => n
            .as_u64()
            .map(|n| Value::String(n.to_string()))
            .unwrap_or(v),
        Value::Array(a) => Value::Array(
            a.into_iter()
                .map(|v| {
                    meta_with(
                        v,
                        if key == "reconstructable" { "seq" } else { key },
                        extra_u64,
                    )
                })
                .collect(),
        ),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| {
                    let v = meta_with(v, &k, extra_u64);
                    (k, v)
                })
                .collect(),
        ),
        _ => v,
    }
}
fn meta(v: Value, key: &str) -> Value {
    meta_with(v, key, false)
}
fn evidence_meta(v: Value) -> Value {
    meta_with(v, "", true)
}
fn evidence_raw_limit(op: &str) -> Option<usize> {
    use sparkles::evidence::binding;
    const ENVELOPE_MAX: usize = 64 << 10;
    match op {
        "evidence.configure" => Some(binding::MAX_SETTINGS_BYTES),
        "evidence.acquireHold" => Some(binding::MAX_HOLD_BYTES),
        "evidence.resolve" => Some(binding::MAX_RESOLVE_BYTES + ENVELOPE_MAX),
        "evidence.propose" => Some(binding::MAX_CLAIMS_BYTES + ENVELOPE_MAX),
        "evidence.projectValidity" | "evidence.review" | "evidence.withdraw" => {
            Some(binding::MAX_REVIEW_BYTES + ENVELOPE_MAX)
        }
        "evidence.claimStates" => Some(binding::MAX_RESOLVE_BYTES),
        "evidence.resolveEntities" | "evidence.findDependents" => Some(binding::MAX_REVIEW_BYTES),
        "evidence.settings" | "evidence.detach" | "evidence.holds" | "evidence.releaseHold" => {
            Some(ENVELOPE_MAX)
        }
        _ => None,
    }
}
fn u64_field(k: &str) -> bool {
    matches!(
        k,
        "seq"
            | "parent"
            | "quads"
            | "rows"
            | "inserted"
            | "deleted"
            | "head"
            | "after"
            | "next"
            | "added"
            | "removed"
            | "commit"
            | "servedBy"
            | "nextCursor"
            | "firstCommit"
            | "classifiedCommit"
            | "producerCommit"
            | "staleCommit"
            | "baseSeq"
            | "endSeq"
            | "bytes"
            | "cacheBytes"
            | "hits"
            | "misses"
            | "materializations"
            | "maxBytes"
            | "usedBytes"
            | "inferred"
            | "minDeltaQuads"
            | "maxDeltaQuads"
            | "maxDeltaMb"
            | "maxWalMb"
            | "idleSeconds"
            | "maxAgeSeconds"
            | "minIntervalSeconds"
            | "keepCommits"
            | "keepAgeMs"
            | "segmentBytes"
            | "defaultMaxBytes"
            | "bulkMaxQuads"
            | "version"
            | "ifVersion"
            | "ifRevision"
    )
}
fn config_numbers(v: Value, key: &str) -> Value {
    match v {
        Value::String(ref s) if u64_field(key) => s
            .parse::<u64>()
            .map(|n| Value::Number(n.into()))
            .unwrap_or(v),
        Value::Array(a) => Value::Array(a.into_iter().map(|v| config_numbers(v, key)).collect()),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| {
                    let v = config_numbers(v, &k);
                    (k, v)
                })
                .collect(),
        ),
        _ => v,
    }
}

#[cfg(test)]
mod kept_metadata_tests {
    use super::*;
    #[test]
    fn immutable_and_stale_commits_keep_all_u64_bits() {
        let encoded = meta(
            json!({"result":{"classifiedCommit":u64::MAX},"staleCommit":u64::MAX,"page":{"offset":2}}),
            "",
        );
        assert_eq!(encoded["result"]["classifiedCommit"], u64::MAX.to_string());
        assert_eq!(encoded["staleCommit"], u64::MAX.to_string());
        assert_eq!(encoded["page"]["offset"], 2);
    }

    #[test]
    fn job_payloads_keep_their_own_types() {
        let payload = json!({"limit": "10", "commit": 5, "page": {"seq": 1}});
        let encoded = meta(json!({"version": 3, "payload": payload}), "");
        assert_eq!(encoded["version"], "3");
        assert_eq!(encoded["payload"], payload);
        // an evidence view's payload is typed metadata
        let encoded = evidence_meta(json!({"payload": {"commit": 5}}));
        assert_eq!(encoded["payload"]["commit"], "5");
    }

    #[test]
    fn evidence_metadata_keeps_all_u64_bits_without_altering_settings_or_iris() {
        let encoded = evidence_meta(json!({
            "revision": u64::MAX,
            "number": u64::MAX,
            "commit": u64::MAX,
            "servedBy": u64::MAX,
            "map": { "revision": "urn:ev:map:1", "number": u64::MAX },
            "span": { "start": u64::MAX, "end": u64::MAX },
            "settings": { "policies": { "main": { "version": 2 } } },
        }));
        assert_eq!(encoded["revision"], u64::MAX.to_string());
        assert_eq!(encoded["number"], u64::MAX.to_string());
        assert_eq!(encoded["commit"], u64::MAX.to_string());
        assert_eq!(encoded["servedBy"], u64::MAX.to_string());
        assert_eq!(encoded["map"]["revision"], "urn:ev:map:1");
        assert_eq!(encoded["map"]["number"], u64::MAX.to_string());
        assert_eq!(encoded["span"]["start"], u64::MAX.to_string());
        assert_eq!(encoded["span"]["end"], u64::MAX.to_string());
        assert_eq!(encoded["settings"]["policies"]["main"]["version"], 2);
    }
}
fn config<T: serde::de::DeserializeOwned>(v: &Value) -> sparkles::Result<T> {
    serde_json::from_value(config_numbers(v.clone(), ""))
        .map_err(|e| EngineError::invalid(e.to_string()))
}
fn mapping_inputs(a: &Value) -> sparkles::Result<sparkles::mapping::Inputs> {
    use sparkles::mapping::{Connection, Inputs, NamedConnection};
    let files: std::collections::BTreeMap<String, std::path::PathBuf> = if a["sources"].is_null() {
        Default::default()
    } else {
        decode(&a["sources"])?
    };
    let connections: std::collections::BTreeMap<String, String> = if a["connections"].is_null() {
        Default::default()
    } else {
        decode(&a["connections"])?
    };
    let connections = connections
        .into_iter()
        .map(|(name, url)| {
            let connection = Connection::from_url(&url)
                .map_err(|e| EngineError::invalid(format!("connection {name}: {e}")))?;
            Ok(NamedConnection {
                name,
                connection,
                jdbc_dsn: None,
            })
        })
        .collect::<sparkles::Result<Vec<_>>>()?;
    Ok(Inputs {
        files: files.into_iter().collect(),
        dir: a["directory"].as_str().map(Into::into),
        connections,
    })
}
fn mapping_kind(a: &Value) -> sparkles::Result<Option<sparkles::mapping::MappingKind>> {
    a["kind"]
        .as_str()
        .map(|kind| {
            sparkles::mapping::MappingKind::parse(kind).ok_or_else(|| {
                EngineError::invalid(format!("kind {kind:?}: use rml, yarrrml, csvw or template"))
            })
        })
        .transpose()
}
/// Conversion options. The write options carry the operation's cancellation and
/// deadline through conversion and the final load.
fn mapping_options(a: &Value) -> sparkles::mapping::RunOptions {
    sparkles::mapping::RunOptions {
        base: a["base"].as_str().map(String::from),
        ..Default::default()
    }
}
/// The write options of a mapping run, with the operation's absolute deadline.
fn mapping_write(
    v: &Value,
    a: &Value,
    ctl: &sparkles::task::Control,
) -> sparkles::Result<sparkles::guard::WriteOptions> {
    let mut write = write_options_until(v, ctl.cancel.flag(), ctl.deadline)?;
    if let Some(author) = a["author"].as_str() {
        write.author = Some(author.into());
    }
    if let Some(message) = a["message"].as_str() {
        write.message = Some(message.into());
    }
    Ok(write)
}
fn optional_number(a: &Value, key: &str) -> sparkles::Result<Option<u64>> {
    if a[key].is_null() {
        Ok(None)
    } else {
        number(a, key).map(Some)
    }
}
fn service(op: &str) -> bool {
    op.starts_with("jobs.")
        || op.starts_with("gate.")
        || op.starts_with("views.")
        || op == "queries.update"
}
fn writes(op: &str) -> bool {
    if service(op) {
        return crate::services::writes(op);
    }
    !matches!(
        op,
        "info"
            | "stats"
            | "explain"
            | "schema.report"
            | "schema.classes"
            | "schema.predicates"
            | "schema.diff"
            | "branches.commitGraph"
            | "branches.exempt.get"
            | "indexes.geo.features"
            | "indexes.vector.recall"
            | "indexes.vector.projection"
            | "reasoning.diagnostics"
            | "reasoning.explain"
            | "reasoning.diff"
            | "reasoning.justify"
            | "history.query"
            | "schema.profiles"
            | "schema.draftShapes"
            | "schema.constraints"
            | "graphql.get"
            | "graphql.versions"
            | "graphql.sdl"
            | "graphql.draft"
            | "prefixes.list"
            | "snapshots.list"
            | "snapshots.get"
            | "history.status"
            | "history.diff"
            | "indexes.vector.list"
            | "indexes.vector.get"
            | "indexes.text.search"
            | "reasoning.query.get"
            | "reasoning.rdfs.get"
            | "validation.shacl"
            | "validation.shex"
            | "history.commits"
            | "history.commit"
            | "history.changes"
            | "settings.describe.get"
            | "settings.aggregateErrors.get"
            | "settings.compaction.get"
            | "settings.quota.get"
            | "settings.retention.get"
            | "settings.changeLog.get"
            | "mappings.list"
            | "mappings.get"
            | "mappings.versions"
            | "mappings.lastRun"
            | "queries.list"
            | "queries.get"
            | "queries.versions"
            | "algo.projections.list"
            | "algo.projections.get"
            | "algo.queryText"
            | "algo.stats"
            | "graph.groups"
            | "branches.list"
            | "branches.get"
            | "indexes.text.status"
            | "indexes.geo.status"
            | "reasoning.status"
            | "validation.guard.get"
            | "ontology.summary"
            | "ontology.axioms"
            | "ontology.entities"
            | "ontology.entity"
            | "ontology.search"
            | "ontology.hierarchy"
            | "ontology.individuals"
            | "ontology.keptClassification"
            | "ontology.term"
            | "ontology.check"
            | "ontology.diff"
            | "ontology.classify"
            | "ontology.parse"
            | "ontology.dlQuery"
            | "memory.recall"
            | "memory.linkEntities"
            | "memory.shapeTemplate"
            | "memory.entityTimeline"
            | "evidence.settings"
            | "evidence.holds"
            | "evidence.projectValidity"
            | "evidence.resolve"
            | "evidence.claimStates"
            | "evidence.resolveEntities"
            | "evidence.findDependents"
    )
}
#[napi]
impl NativeDataset {
    #[napi]
    pub fn context_identity(&self) -> napi::Result<String> {
        let s = self.get(false)?;
        Ok(format!(
            "{}:{}",
            s.ds.dataset_id(),
            s.ds.store().branch_id()
        ))
    }
    #[napi]
    pub async fn run_query(
        &self,
        name: String,
        params: String,
        version: Option<String>,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<NativeResult> {
        let shared = self.get(false)?;
        let params = parse(&params)?;
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        let deadline = operation_deadline(&v).map_err(err)?;
        let _permit = query_permit(&v, &flag, deadline).await?;
        let mode = execution(&v, false)?;
        let first = first_batch_option(&v);
        blocking(move || {
            let (stored, bindings) = shared.ds.queries().bind(
                &name,
                version
                    .map(|n| {
                        n.parse()
                            .map_err(|_| EngineError::invalid("invalid query version"))
                    })
                    .transpose()?,
                &serde_json::from_value(params).map_err(|e| EngineError::invalid(e.to_string()))?,
            )?;
            if stored.definition.kind == sparkles::stored::DefKind::Update {
                return Err(EngineError::invalid(format!(
                    "'{name}' is a stored update: run it with queries.update"
                )));
            }
            let mut opts = read_options(&shared.ds, &v, flag.clone(), false, deadline)?;
            opts.initial_bindings.extend(bindings.initial);
            opts.list_bindings.extend(bindings.lists);
            match open_cursor_with(&shared.ds, &stored.definition.query, &v, opts, mode)? {
                sparkles::sparql::QueryExecution::Eager(result) => {
                    NativeResult::query(result.into_result()).with_first(first)
                }
                cursor => NativeResult::streaming(cursor, flag),
            }
        })
        .await
    }
    #[napi]
    pub fn clone_memory<'env>(
        &self,
        env: &'env napi::Env,
        name: String,
        options: String,
        cancel: &Cancellation,
        on_progress: Option<Function<'env, FnArgs<(f64, String)>, ()>>,
    ) -> napi::Result<PromiseRaw<'env, NativeDataset>> {
        let shared = self.get(false)?;
        let v = parse(&options)?;
        let deadline = operation_deadline(&v).map_err(err)?;
        let flag = cancel.flag.clone();
        let opts = shared.options.clone();
        crate::progress::spawn(env, on_progress, move |progress| async move {
            let _permit = writer_permit(&shared, &v, &flag, deadline).await?;
            let (ds, cloned_jobs) = blocking(move || {
                let ctl = sparkles::task::Control {
                    deadline,
                    progress,
                    ..sparkles::task::Control::with_cancel(flag)
                };
                ctl.progress.report(0.0, "cloning");
                let c = shared.ds.clone_to_memory_with(
                    &name,
                    &sparkles::cloning::Spec {
                        at: v["at"].as_str().map(str::parse).transpose()?,
                        graphs: if v["graphs"].is_null() {
                            None
                        } else {
                            Some(decode(&v["graphs"])?)
                        },
                        ..clone_spec(&v)
                    },
                    &ctl,
                )?;
                ctl.progress.report(1.0, "cloned");
                let ds = sparkles::Dataset::from_store_with(
                    c.store,
                    sparkles::DatasetOptions {
                        name: Some(name),
                        origin: Some(c.origin),
                        ..Default::default()
                    },
                );
                ds.state().set_reasoning(c.reasoning)?;
                Ok((ds, c.report.jobs))
            })
            .await?;
            Ok(NativeDataset {
                shared: Mutex::new(Some(Arc::new(Shared {
                    ds,
                    writers: Arc::new(Semaphore::new(1)),
                    options: opts,
                }))),
                read_only: false,
                handles: Default::default(),
                cloned_jobs,
            })
        })
    }
    #[napi]
    pub async fn branch(&self, name: String) -> napi::Result<NativeDataset> {
        let s = self.get(false)?;
        let read_only = self.read_only;
        let branch = blocking(move || {
            let ds = s.ds.branch(&name)?;
            let key = ds.store() as *const _ as usize;
            let mut branches = BRANCHES.lock();
            branches.retain(|_, v| v.strong_count() > 0);
            if let Some(shared) = branches.get(&key).and_then(Weak::upgrade) {
                return Ok(shared);
            }
            let shared = Arc::new(Shared {
                ds,
                writers: Arc::new(Semaphore::new(1)),
                options: s.options.clone(),
            });
            branches.insert(key, Arc::downgrade(&shared));
            Ok(shared)
        })
        .await?;
        Ok(NativeDataset {
            shared: Mutex::new(Some(branch)),
            read_only,
            handles: Default::default(),
            cloned_jobs: None,
        })
    }
    #[napi]
    pub fn admin<'env>(
        &self,
        env: &'env napi::Env,
        op: String,
        args: String,
        options: String,
        cancel: &Cancellation,
        on_progress: Option<Function<'env, FnArgs<(f64, String)>, ()>>,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        if let Some(limit) = evidence_raw_limit(&op) {
            sparkles::evidence::binding::check_raw_bytes(args.as_bytes(), limit).map_err(err)?;
        }
        use sparkles::agent_memory::Operation;
        let memory = match op.as_str() {
            "memory.recall" => Some(Operation::Recall),
            "memory.linkEntities" => Some(Operation::Link),
            "memory.shapeTemplate" => Some(Operation::Template),
            "memory.entityTimeline" => Some(Operation::Timeline),
            "memory.assertFacts" => Some(Operation::Assert),
            _ => None,
        };
        let is_evidence = op.starts_with("evidence.");
        #[cfg(feature = "ontology")]
        let a = if is_evidence || memory.is_some() {
            Value::Null
        } else if let Some(ontology_op) = op.strip_prefix("ontology.") {
            sparkles::handles::ontology::wire::decode_arguments(ontology_op, args.as_bytes())
                .map_err(err)?
        } else {
            parse(&args)?
        };
        #[cfg(not(feature = "ontology"))]
        let a = if is_evidence || memory.is_some() {
            Value::Null
        } else {
            parse(&args)?
        };
        // a classification writes only when it names a target graph
        let fetch = op.starts_with("ontology.")
            && a.get("imports").and_then(|v| v.as_str()) == Some("fetch");
        let write = writes(&op)
            || fetch
            || (op == "ontology.classify" && a.get("target").is_some_and(|t| !t.is_null()));
        let shared = self.get(write)?;
        if op == "evidence.projectValidity" {
            shared
                .ds
                .store()
                .check_transaction_caller(None)
                .map_err(err)?;
        }
        if let Some(operation) = memory
            && operation.needs_writer_check(&args).map_err(err)?
        {
            shared
                .ds
                .store()
                .check_transaction_caller(None)
                .map_err(err)?;
        }
        let v = parse(&options)?;
        if fetch || (op == "algo.stats" && !v["at"].is_null()) {
            // Both imports and historical snapshots wait on the branch writer.
            // Manual transactions have no JavaScript callback context. Test
            // ownership on the caller thread before waiting for its permit.
            let store = shared.ds.store();
            store
                .check_transaction_caller(Some(store.branch_id()))
                .map_err(err)?;
        }
        if op.starts_with("branches.") || service(&op) && write {
            let store = shared.ds.store();
            // Capture logical ownership on the JS thread, before dispatch
            // changes thread identity or the main writer permit can block.
            match op.as_str() {
                "branches.get" | "branches.note" | "branches.protect" | "branches.rename" => {
                    if write {
                        store
                            .check_transaction_caller(Some(store.branch_id()))
                            .map_err(err)?;
                    }
                    store
                        .check_branch_info_caller(text(&a, "name").map_err(err)?)
                        .map_err(err)?;
                }
                "branches.exempt.get" => {}
                _ => store.check_transaction_caller(None).map_err(err)?,
            }
        }
        let deadline = operation_deadline(&v).map_err(err)?;
        let flag = cancel.flag.clone();
        crate::progress::spawn(env, on_progress, move |progress| async move {
            let _permit = if write {
                Some(writer_permit(&shared, &v, &flag, deadline).await?)
            } else {
                None
            };
            // the overview runs a number of queries, so it waits for a reader's turn like one
            let _reader = if memory.is_some()
                || matches!(
                    op.as_str(),
                    "graph.groups" | "explain" | "evidence.projectValidity"
                ) {
                Some(query_permit(&v, &flag, deadline).await?)
            } else {
                None
            };
            blocking(move || {
                let ctl = sparkles::task::Control {
                    deadline,
                    progress,
                    ..sparkles::task::Control::with_cancel(flag.clone())
                };
                ctl.check()?;
                let (result, _credit) = if let Some(operation) = memory {
                    (operation.run(&shared.ds, &args, &ctl)?, None)
                } else if is_evidence {
                    run_evidence(&shared.ds, &op, &args, &ctl)?
                } else {
                    (run_admin(&shared.ds, &op, &a, &v, flag, &ctl)?, None)
                };
                if op != "compact" {
                    ctl.progress.report(1.0, "complete");
                }
                Ok(if op == "graphql.execute" {
                    result.to_string()
                } else if matches!(op.as_str(), "history.prune" | "reasoning.clear") {
                    Value::String(result.to_string()).to_string()
                } else if op.starts_with("evidence.") {
                    evidence_meta(result).to_string()
                } else {
                    meta(result, "").to_string()
                })
            })
            .await
        })
    }
}
pub(crate) static BRANCHES: LazyLock<Mutex<HashMap<usize, Weak<Shared>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// One administration operation of [`NativeDataset::admin`], on a blocking thread.
fn run_admin(
    ds: &Dataset,
    op: &str,
    a: &Value,
    v: &Value,
    flag: Arc<AtomicBool>,
    ctl: &sparkles::task::Control,
) -> sparkles::Result<Value> {
    Ok(match op {
        op if service(op) => crate::services::run(ds,op,a,ctl)?,
        "info" => json!({
            "id": ds.dataset_id(),
            "branch": ds.store().branch_name(),
            "quads": ds.len().to_string(),
            "head": meta(value(ds.head_commit())?,""),
        }),
        "prefixes.list" => value(ds.prefixes())?,
        "prefixes.set" => {
            ds.set_prefix(text(a, "prefix")?, text(a, "iri")?)?;
            Value::Null
        }
        "prefixes.delete" => value(ds.remove_prefix(text(a, "prefix")?)?)?,
        "snapshots.list" => Value::Array(ds.snapshots().list().into_iter().map(snapshot).collect()),
        "snapshots.get" => ds
            .snapshots()
            .get(text(a, "name")?)
            .map(snapshot)
            .unwrap_or(Value::Null),
        "snapshots.create" => {
            let (snapshot, created) = ds.snapshots().create(
                text(a, "name")?,
                &a["at"].as_str().unwrap_or("head").parse::<At>()?,
                &SnapshotOptions {
                    note: a["note"].as_str().map(String::from),
                    expires_ms: a["expiresMs"].as_i64(),
                    warm: a["warm"].as_bool().unwrap_or(false),
                },
            )?;
            json!({ "snapshot": self::snapshot(snapshot), "created": created })
        }
        "snapshots.delete" => value(ds.snapshots().delete(text(a, "name")?)?)?,
        "history.status" => history(ds.history().status()),
        "history.commit" => value(ds.history().commit(&text(a, "reference")?.parse()?)?)?,
        "history.commits" => {
            let range = if !a["before"].is_null() {
                sparkles::commit::CommitRange::Before(number(a, "before")?)
            } else if !a["after"].is_null() {
                sparkles::commit::CommitRange::After(number(a, "after")?)
            } else {
                sparkles::commit::CommitRange::Latest
            };
            value(ds.history().commits(
                range,
                a["limit"].as_u64().unwrap_or(100).min(10000) as usize,
            ))?
        }
        "history.changes" => {
            let page = ds.history().changes(
                number(a, "after")?,
                &sparkles::store::ChangesOptions {
                    max_commits: a["maxCommits"].as_u64().unwrap_or(100).min(10000) as usize,
                    max_quads: a["maxQuads"].as_u64().unwrap_or(10000),
                    cancel: Some(flag),
                    deadline: ctl.deadline,
                    ..Default::default()
                },
            )?;
            json!({
                "after": page.after.to_string(),
                "next": page.next().to_string(),
                "head": value(page.head)?,
                "commits": page.commits.iter().map(|c|Ok(json!({
                    "commit": value(c.commit)?,
                    "added": c.added.to_string(),
                    "removed": c.removed.to_string(),
                    "complete": c.complete(),
                    "changes": c.iter().map(|(op,q)|json!({
                        "op": if op==sparkles::store::DiffOp::Add{"add"}else{"remove"},
                        "quad": terms::encode_quad(&q),
                    })).collect::<Vec<_>>(),
                }))).collect::<sparkles::Result<Vec<_>>>()?,
            })
        }
        "settings.describe.get" => value(ds.settings().describe().get())?,
        "settings.describe.set" => {
            ds.settings().describe().set(decode(a)?)?;
            value(ds.settings().describe().get())?
        }
        "settings.describe.reset" => {
            ds.settings().describe().reset()?;
            value(ds.settings().describe().get())?
        }
        "settings.aggregateErrors.get" => value(ds.settings().aggregate_errors().status())?,
        "settings.aggregateErrors.set" => {
            let m: sparkles::sparql::AggregateErrors = a["mode"]
                .as_str()
                .ok_or_else(|| EngineError::invalid("the setting needs a mode"))?
                .parse()?;
            ds.settings().aggregate_errors().set(m)?;
            value(ds.settings().aggregate_errors().status())?
        }
        "settings.aggregateErrors.reset" => {
            ds.settings().aggregate_errors().reset()?;
            value(ds.settings().aggregate_errors().status())?
        }
        "settings.compaction.get" => value(ds.settings().compaction().get())?,
        "settings.compaction.set" => {
            ds.settings().compaction().set(config(a)?)?;
            Value::Null
        }
        "settings.compaction.reset" => {
            ds.settings().compaction().reset()?;
            Value::Null
        }
        "settings.quota.get" => value(ds.settings().quota().get())?,
        "settings.quota.set" => value(ds.settings().quota().set(number(a, "maxBytes")?)?)?,
        "settings.quota.reset" => value(ds.settings().quota().reset()?)?,
        "settings.retention.get" => value(ds.settings().retention().get())?,
        "settings.retention.reset" => history(ds.settings().retention().reset()?),
        "settings.changeLog.get" => value(ds.settings().change_log().get())?,
        "settings.changeLog.set" => value(ds.settings().change_log().set(config(a)?)?)?,
        "settings.changeLog.reset" => value(ds.settings().change_log().reset()?)?,
        "algo.projections.list" => value(
            ds.algorithms()
                .projections()
                .list()
                .into_iter()
                .map(|(name, stored)| json!({ "name": name, "stored": stored }))
                .collect::<Vec<_>>(),
        )?,
        "algo.projections.get" => value(ds.algorithms().projections().get(text(a, "name")?))?,
        "algo.projections.put" => {
            let def = sparkles::algo::catalog::ProjectionDef::from_json(a["definition"].clone())?;
            let (stored, created) = ds.algorithms().projections().put(
                text(a, "name")?,
                def,
                a["author"].as_str().map(String::from),
                if a["ifRevision"].is_null() {
                    None
                } else {
                    Some(number(a, "ifRevision")?)
                },
            )?;
            json!({ "stored": value(stored)?, "created": created })
        }
        "algo.projections.delete" => value(ds.algorithms().projections().delete(
            text(a, "name")?,
            if a["ifRevision"].is_null() {
                None
            } else {
                Some(number(a, "ifRevision")?)
            },
        )?)?,
        "algo.queryText" => json!(ds.algorithms().query_text(
            &sparkles::sparql::algorun::AlgoRequest::from_json(a["request"].clone())?,
            a["summary"].as_bool().unwrap_or(false),
        )?),
        "algo.stats" => {
            #[cfg(feature = "failpoints")]
            let probe = algo_stats_probe::Probe::install(ctl)?;
            let mut opts = read_options(ds, v, ctl.cancel.flag(), false, ctl.deadline)?;
            let result = ds.algorithms().stats_of(
                query_snapshot(ds, v, &mut opts)?,
                &sparkles::sparql::algorun::AlgoRequest::from_json(a["request"].clone())?,
                &opts,
            );
            #[cfg(feature = "failpoints")]
            if let Some(probe) = probe {
                probe.finish(&result)?;
            }
            let text = result?;
            serde_json::from_str::<Value>(text.as_str()).map_err(|e| EngineError::invalid(e.to_string()))?
        }
        "algo.runWrite" => value(ds.algorithms().run_write(
            &sparkles::sparql::algorun::AlgoRequest::from_json(a["request"].clone())?,
            &sparkles::sparql::QueryOptions::default(),
            a["author"].as_str().map(Into::into),
            ctl,
        )?)?,
        "graph.groups" => {
            let req = sparkles::overview::GroupsRequest::from_json(&a["request"])?;
            let opts = read_options(ds, v, flag, false, ctl.deadline)?;
            ds.graph().groups(&req, &opts)?
        }
        // the OWL 2 ontology handle, in the JSON forms of its HTTP routes (spec F21)
        #[cfg(feature = "ontology")]
        op if op.starts_with("ontology.") => {
            let opts = query_options(v, flag, ctl.deadline)?;
            sparkles::handles::ontology::wire::call(ds, &op["ontology.".len()..], a, &opts)?
        }
        "mappings.list" => value(ds.mappings().list().into_iter().map(|(name, stored, last)| json!({"name": name, "kind": stored.definition.kind, "description": stored.definition.description, "version": stored.version, "lastRun": last})).collect::<Vec<_>>())?,
        "mappings.get" => value(ds.mappings().get(text(a, "name")?, optional_number(a, "version")?))?,
        "mappings.versions" => value(ds.mappings().versions(text(a, "name")?))?,
        "mappings.lastRun" => value(ds.mappings().last_run(text(a, "name")?))?,
        "mappings.put" => {
            let mapping_text = text(a, "text")?.to_string();
            let kind = mapping_kind(a)?.or_else(|| sparkles::mapping::detect(&mapping_text)).ok_or_else(|| EngineError::invalid("the text is not CSVW metadata, R2RML, RML, YARRRML or a CONSTRUCT template; give kind"))?;
            let def = sparkles::stored_mappings::Definition { kind: kind.name().to_string(), text: mapping_text, description: a["description"].as_str().map(String::from) };
            let change = sparkles::stored_mappings::Change { author: a["author"].as_str().map(String::from), message: a["message"].as_str().map(String::from), if_version: optional_number(a, "ifVersion")?, dataset_commit: Some(ds.head_commit().seq) };
            let saved = ds.mappings().put(text(a, "name")?, def, change)?;
            json!({"stored": saved.stored, "summary": saved.summary, "created": saved.created, "changed": saved.changed})
        }
        "mappings.delete" => value(ds.mappings().delete(text(a, "name")?, optional_number(a, "ifVersion")?)?)?,
        "mappings.run" => {
            let write = mapping_write(v, a, ctl)?;
            let r = ds.mappings().run(text(a, "name")?, optional_number(a, "version")?, &mapping_inputs(a)?, &mapping_options(a), a["replace"].as_bool().unwrap_or(false), &write)?;
            json!({"receipt": r.receipt, "stats": r.stats})
        }
        "runMapping" => {
            let write = mapping_write(v, a, ctl)?;
            let r = ds.run_mapping_with(text(a, "text")?, mapping_kind(a)?, &mapping_inputs(a)?, &mapping_options(a), a["graph"].as_str(), &write)?;
            json!({"receipt": r.receipt, "stats": r.stats})
        }
        "queries.list" => value(ds.queries().list())?,
        "queries.get" => value(ds.queries().get(
            text(a, "name")?,
            if a["version"].is_null() {
                None
            } else {
                Some(number(a, "version")?)
            },
        ))?,
        "queries.versions" => value(ds.queries().versions(text(a, "name")?))?,
        "queries.put" => {
            let change = sparkles::stored::Change {
                author: a["author"].as_str().map(String::from),
                message: a["message"].as_str().map(String::from),
                if_version: if a["ifVersion"].is_null() {
                    None
                } else {
                    Some(number(a, "ifVersion")?)
                },
                ..Default::default()
            };
            let saved = ds
                .queries()
                .put(text(a, "name")?, decode(&a["definition"])?, change)?;
            json!({
                "stored": value(saved.stored)?,
                "created": saved.created,
                "changed": saved.changed,
            })
        }
        "queries.delete" => value(ds.queries().delete(
            text(a, "name")?,
            if a["ifVersion"].is_null() {
                None
            } else {
                Some(number(a, "ifVersion")?)
            },
        )?)?,
        "branches.list" => value(ds.branches()?)?,
        "branches.get" => value(ds.branch_info(text(a, "name")?)?)?,
        "branches.create" => value(ds.create_branch(
            text(a, "name")?,
            &sparkles::branch::BranchOptions {
                from: a["from"].as_str().unwrap_or("main").into(),
                at: a["at"].as_str().unwrap_or("head").parse()?,
                protected: a["protected"].as_bool().unwrap_or(false),
                note: a["note"].as_str().map(String::from),
            },
        )?)?,
        "branches.delete" => {
            ds.delete_branch_with(
                text(a, "name")?,
                &sparkles::branch::DeleteOptions {
                    force: a["force"].as_bool().unwrap_or(false),
                    reparent: a["reparent"].as_bool().unwrap_or(false),
                    release_holds: false,
                },
            )?;
            Value::Null
        }
        "branches.rename" => value(ds.rename_branch(text(a, "name")?, text(a, "to")?)?)?,
        "branches.protect" => value(
            ds.set_branch_protected(text(a, "name")?, a["protected"].as_bool().unwrap_or(true))?,
        )?,
        #[cfg(feature = "text")]
        "indexes.text.status" => value(ds.indexes().text().status())?,
        #[cfg(feature = "text")]
        "indexes.text.enable" => value(ds.indexes().text().enable(decode(a)?)?)?,
        #[cfg(feature = "text")]
        "indexes.text.disable" => {
            ds.indexes().text().disable()?;
            Value::Null
        }
        #[cfg(feature = "text")]
        "indexes.text.rebuild" => value(ds.indexes().text().rebuild()?)?,
        #[cfg(feature = "geo")]
        "indexes.geo.status" => value(ds.indexes().geo().status())?,
        #[cfg(feature = "geo")]
        "indexes.geo.enable" => value(ds.indexes().geo().enable(decode(a)?)?)?,
        #[cfg(feature = "geo")]
        "indexes.geo.disable" => {
            ds.indexes().geo().disable()?;
            Value::Null
        }
        #[cfg(feature = "geo")]
        "indexes.geo.rebuild" => value(ds.indexes().geo().rebuild()?)?,
        "reasoning.status" => ds
            .reasoning()
            .status()
            .map(|s| json!({ "record": s.record, "head": s.head, "freshness": s.freshness }))
            .unwrap_or(Value::Null),
        "validation.guard.get" => ds
            .validation()
            .guard()
            .get()
            .map(|g| g.json())
            .unwrap_or(Value::Null),
        "validation.guard.reset" => {
            ds.validation().guard().reset()?;
            Value::Null
        }
        "stats" => value(ds.stats(&sparkles::stats::StatsOptions {
            at: a["at"].as_str().map(str::parse).transpose()?,
            cancel: Some(flag.clone()),
            deadline: ctl.deadline,
        })?)?,
        "explain" => {
            let (mut opts, effective) = resolved_read_options(ds, v, flag, false, ctl.deadline)?;
            let (text, plan) = sparkles::sparql::explain(query_snapshot(ds, v, &mut opts)?, text(a, "query")?, &opts)?;
            json!({ "text": text, "plan": plan, "inference": effective })
        }
        "clearCache" => {
            ds.clear_cache();
            Value::Null
        }
        "applyPatch" => {
            let result = ds.store().apply_patch(
                text(a, "patch")?.as_bytes(),
                &sparkles::store::PatchOptions {
                    binary: false,
                    write: write_options_until(v, flag.clone(), ctl.deadline)?,
                },
            )?;
            json!({
                "receipt": receipt(&result.receipt),
                "inserted": result.inserted.to_string(),
                "deleted": result.deleted.to_string(),
                "rows": result.rows,
                "aborted": result.aborted,
                "prevChecked": result.prev_checked,
            })
        }
        "history.tick" => {
            let r = ds.history().tick()?;
            json!({
                "created": r.created,
                "expired": r.expired,
                "rotated": r.rotated,
                "warmed": r.warmed,
                "pruned": r.pruned,
            })
        }
        "history.query" => {
            let r = ds.history().query(&sparkles::store::HistoryQuery {
                from: a["from"]
                    .as_str()
                    .map(|s| s.parse().map(sparkles::store::HistoryBound::At))
                    .transpose()?,
                to: a["to"]
                    .as_str()
                    .map(|s| s.parse().map(sparkles::store::HistoryBound::At))
                    .transpose()?,
                limit: a["limit"].as_u64().unwrap_or(10000) as usize,
                cancel: Some(flag.clone()),
                deadline: ctl.deadline,
                ..Default::default()
            })?;
            json!({
                "from": r.from,
                "to": r.to,
                "head": r.head,
                "truncated": r.truncated,
                "changes": r.changes.iter().map(|c|json!({
                    "commit": {
                        "seq": c.commit.seq,
                        "timestampMs": c.commit.timestamp_ms,
                        "kind": c.commit.kind.name(),
                        "bulk": c.commit.bulk,
                        "inserted": c.commit.inserted,
                        "deleted": c.commit.deleted,
                        "message": c.commit.message.as_deref(),
                    },
                    "op": if c.op==sparkles::store::DiffOp::Add{"add"}else{"remove"},
                    "quad": terms::encode_quad(&c.quad),
                })).collect::<Vec<_>>(),
            })
        }
        "schema.report" => {
            let r = ds.schema().report(&sparkles::handles::ReportRequest {
                options: sparkles::schema::SchemaOptions {
                    cancel: Some(flag.clone()),
                    deadline: ctl.deadline,
                    ..Default::default()
                },
                limit: a["limit"].as_u64().unwrap_or(100) as usize,
                ..Default::default()
            })?;
            value(r.report.as_ref())?
        }
        "schema.profiles" => value(ds.schema().profiles(
            &sparkles::schema::profile::ProfileOptions {
                schema: sparkles::schema::SchemaOptions {
                    cancel: Some(flag.clone()),
                    deadline: ctl.deadline,
                    ..Default::default()
                },
                classes: serde_json::from_value(a["classes"].clone()).unwrap_or_default(),
            },
        )?)?,
        "schema.draftShapes" => value(ds.schema().draft_shapes(
            &sparkles::schema::draft::DraftOptions {
                schema: sparkles::schema::SchemaOptions {
                    cancel: Some(flag.clone()),
                    deadline: ctl.deadline,
                    ..Default::default()
                },
                support: a["support"].as_f64().unwrap_or(1.0),
                ..Default::default()
            },
        )?)?,
        "schema.classes" | "schema.predicates" | "schema.diff" => {
            let req = sparkles::handles::ReportRequest {
                options: sparkles::schema::SchemaOptions {
                    cancel: Some(flag.clone()),
                    deadline: ctl.deadline,
                    ..Default::default()
                },
                at: a["at"].as_str().map(str::parse).transpose()?,
                limit: a["limit"].as_u64().unwrap_or(1000) as usize,
                cursor: a["cursor"].as_str().map(String::from),
                ..Default::default()
            };
            if op == "schema.diff" {
                let (diff, computed) = ds.schema().diff(&text(a, "from")?.parse()?, &req)?;
                json!({ "diff": diff, "computed": computed.to_string() })
            } else {
                let r = ds.schema().report(&req)?;
                if op == "schema.classes" {
                    value(r.classes())?
                } else {
                    value(r.predicates())?
                }
            }
        }
        "branches.commitGraph" => {
            let g = ds.commit_graph(&sparkles::store::CommitGraphOptions {
                branches: a["branches"].as_array().map(|v| {
                    v.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                }),
                before: a["before"].as_str().map(str::parse).transpose()?,
                limit: a["limit"].as_u64().unwrap_or(100) as usize,
            })?;
            json!({
                "branches": g.branches.iter().map(|b|json!({
                    "name": b.name,
                    "id": b.id,
                    "ordinal": b.ordinal,
                    "head": b.head,
                    "from": b.from,
                    "upstream": b.upstream,
                    "createdMs": b.created_ms,
                })).collect::<Vec<_>>(),
                "commits": g.commits.iter().map(|c|json!({
                    "commit": c.commit,
                    "branch": c.branch,
                    "branchId": c.branch_id,
                    "parents": c.parents,
                    "mergedFrom": c.merged_from,
                    "replayedFrom": c.replayed_from,
                    "annotation": c.annotation.as_ref().map(|a|json!({ "message": a.message.as_deref(), "digest": a.digest })),
                })).collect::<Vec<_>>(),
                "next": g.next.map(|c|c.to_string()),
            })
        }
        #[cfg(feature = "geo")]
        "indexes.geo.features" => ds.indexes().geo().features(
            &sparkles::geo::map::BoxQuery {
                bbox: decode(&a["bbox"])?,
                graph: a["graph"].as_str().map(String::from),
                predicate: a["predicate"].as_str().map(String::from),
                limit: a["limit"].as_u64().unwrap_or(1000) as usize,
                tolerance: a["tolerance"].as_f64(),
            },
            None,
        )?,
        "indexes.vector.recall" => value(ds.indexes().vector().recall(
            text(a, "name")?,
            &sparkles::handles::RecallOptions {
                samples: a["samples"].as_u64().unwrap_or(100) as usize,
                k: a["k"].as_u64().unwrap_or(10) as usize,
                ef: a["ef"].as_u64().map(|n| n as usize),
            },
        )?)?,
        "indexes.vector.projection" => {
            let method_str = a["method"].as_str().unwrap_or("pca");
            let method = sparkles::vector::ProjectionMethod::parse(method_str).ok_or_else(|| {
                EngineError::invalid(format!(
                    "method must be \"pca\" or \"neighbours\", not {method_str:?}"
                ))
            })?;
            let cfg = sparkles::vector::ProjectionConfig {
                method,
                sample: a["sample"].as_u64().unwrap_or(2000) as usize,
                seed: a["seed"].as_u64().unwrap_or(0),
                iterations: a["iterations"].as_u64().unwrap_or(150) as usize,
            };
            let p = ds.indexes().vector().projection(text(a, "name")?, &cfg, ctl)?;
            let term_text = |id: u64| match p.snapshot.term(sparkles::id::Id(id)) {
                Some(oxrdf::Term::NamedNode(n)) => n.into_string(),
                Some(oxrdf::Term::BlankNode(b)) => format!("_:{}", b.as_str()),
                Some(t) => t.to_string(),
                None => String::new(),
            };
            let points: Vec<Value> = (0..p.len())
                .map(|i| {
                    let mut o = json!({
                        "entity": term_text(p.subjects[i]),
                        "x": p.xy[i][0],
                        "y": p.xy[i][1],
                    });
                    if p.classes[i] != sparkles::vector::projection::NO_CLASS {
                        o["class"] = p.classes[i].into();
                    }
                    o
                })
                .collect();
            json!({
                "index": p.index,
                "method": p.method.name(),
                "commit": p.commit(),
                "vectors": p.vectors,
                "dimension": p.dimension,
                "bounds": p.bounds,
                "explained": p.explained,
                "classes": p.class_ids.iter().zip(&p.class_counts)
                    .map(|(c, n)| json!({ "iri": term_text(*c), "count": n }))
                    .collect::<Vec<_>>(),
                "points": points,
            })
        }
        "indexes.vector.reembed" => {
            ds.indexes().vector().reembed(text(a, "name")?)?;
            Value::Null
        }
        "indexes.vector.embedUntilIdle" => {
            ds.indexes()
                .vector()
                .embed_until_idle(Duration::from_millis(a["waitMs"].as_u64().unwrap_or(30000)))?;
            Value::Null
        }
        #[cfg(feature = "reasoning")]
        "reasoning.diagnostics" => {
            let options = sparkles_reasoner::diagnostics::DiagnoseOptions {
                checks: decode(&a["checks"]).unwrap_or_default(),
                graphs: decode(&a["graphs"]).unwrap_or_default(),
                limit: a["limit"].as_u64().unwrap_or(100) as usize,
                inferences: a["inferences"].as_bool().unwrap_or(false),
                timeout: ctl
                    .deadline
                    .map(|deadline| deadline.saturating_duration_since(Instant::now())),
                ..Default::default()
            };
            let supports = if a["justify"].as_bool().unwrap_or(false) {
                Some(
                    ds.reasoning().diagnostics_justified(
                        &options,
                        &sparkles::reasoning::analysis::AnalysisOptions {
                            timeout: options.timeout,
                            cancel: Some(ctl.cancel.flag()),
                            max_memory: a["maxMemory"]
                                .as_u64()
                                .and_then(|value| usize::try_from(value).ok()),
                            ..Default::default()
                        },
                        a["maxChecks"].as_u64().unwrap_or(500).min(100_000) as usize,
                    )?,
                )
            } else {
                None
            };
            let diagnostics = match &supports {
                Some(supports) => supports.diagnostics.clone(),
                None => ds.reasoning().diagnostics(&options)?,
            };
            let mut report = diagnostics.report.to_json();
            if let Some(supports) = supports {
                supports.attach(&mut report);
            }
            json!({"report":report,"commit":diagnostics.commit,"inferences":diagnostics.inferences})
        }
        #[cfg(feature = "reasoning")]
        "reasoning.diff" => {
            let mut request = sparkles::reasoning::diff::DiffRequest::from_json(a)?;
            request.analysis.timeout = match (
                request.analysis.timeout,
                ctl.deadline
                    .map(|deadline| deadline.saturating_duration_since(Instant::now())),
            ) {
                (Some(asked), Some(limit)) => Some(asked.min(limit)),
                (asked, limit) => asked.or(limit),
            };
            request.analysis.cancel = Some(ctl.cancel.flag());
            ds.reasoning().diff_admitted(&request)?.to_json()
        }
        #[cfg(feature = "reasoning")]
        "reasoning.justify" => {
            let mut request = sparkles::reasoning::justify::JustifyRequest::from_json(a)?;
            request.analysis.timeout = match (
                request.analysis.timeout,
                ctl.deadline
                    .map(|deadline| deadline.saturating_duration_since(Instant::now())),
            ) {
                (Some(asked), Some(limit)) => Some(asked.min(limit)),
                (asked, limit) => asked.or(limit),
            };
            request.analysis.cancel = Some(ctl.cancel.flag());
            ds.reasoning().justify(&request)?.to_json()
        }
        "reasoning.explain" => {
            use sparkles::reasoning::explain as ex;
            let text = a["triple"].as_str().unwrap_or_default();
            let prefixes: Vec<(String, String)> = ds.prefixes().into_iter().collect();
            let triple = ex::triple_from_text(text, &prefixes)?;
            let term = ex::term_json;
            let mut request =
                json!({"triple":{"s":term(&triple[0]),"p":term(&triple[1]),"o":term(&triple[2])}});
            for key in [
                "mode",
                "source",
                "profile",
                "maxTrees",
                "maxDepth",
                "maxMissing",
                "maxHypotheses",
            ] {
                if let Some(value) = a.get(key) {
                    request[key] = value.clone();
                }
            }
            let (mut req, _, _) = ex::request_from_json(&request)?;
            req.timeout = ctl
                .deadline
                .map(|d| d.saturating_duration_since(Instant::now()));
            req.cancel = Some(ctl.cancel.flag());
            ex::explanation_json(&ds.reasoning().explain(&req)?)
        }
        "schema.constraints" => value(ds.schema().constraints(&Default::default())?)?,
        #[cfg(feature = "graphql")]
        "graphql.get" => value(ds.graphql().get(if a["version"].is_null() {
            None
        } else {
            Some(number(a, "version")?)
        }))?,
        #[cfg(feature = "graphql")]
        "graphql.versions" => value(ds.graphql().versions())?,
        #[cfg(feature = "graphql")]
        "graphql.sdl" => value(ds.graphql().sdl()?)?,
        #[cfg(feature = "graphql")]
        "graphql.reset" => value(ds.graphql().reset(if a["ifVersion"].is_null() {
            None
        } else {
            Some(number(a, "ifVersion")?)
        })?)?,
        #[cfg(feature = "graphql")]
        "graphql.put" => {
            let (s, w) = ds.graphql().put(
                decode(&a["config"])?,
                sparkles::handles::graphql::Change::default(),
            )?;
            json!({
                "stored": s.stored,
                "created": s.created,
                "changed": s.changed,
                "warnings": w,
            })
        }
        #[cfg(feature = "graphql")]
        "graphql.execute" => {
            let result = ds.graphql().execute(
                &sparkles::handles::graphql::Request {
                    query: text(a, "query")?.into(),
                    operation_name: a["operationName"].as_str().map(String::from),
                    variables: a["variables"].as_object().cloned().unwrap_or_default(),
                },
                &sparkles::handles::graphql::Options {
                    query: read_options(ds, v, flag.clone(), false, ctl.deadline)?,
                    ..Default::default()
                },
            )?;
            result.body
        }
        #[cfg(feature = "graphql")]
        "graphql.draft" => {
            let (draft, commit) = ds
                .graphql()
                .draft(a["name"].as_str().unwrap_or("dataset"), Default::default())?;
            json!({ "draft": draft, "commit": commit })
        }
        "settings.retention.set" => history(ds.settings().retention().set(
            sparkles::handles::HistoryUpdate {
                retention: if a["retention"].is_null() {
                    None
                } else {
                    Some(config(&a["retention"])?)
                },
                schedules: if a["schedules"].is_null() {
                    None
                } else {
                    Some(decode(&a["schedules"])?)
                },
                catalog: if a["catalog"].is_null() {
                    None
                } else {
                    Some(config(&a["catalog"])?)
                },
            },
        )?),
        "history.prune" => value(ds.history().prune()?)?,
        "history.diff" => {
            let diff = ds.history().diff(
                &text(a, "from")?.parse()?,
                &text(a, "to")?.parse()?,
                &sparkles::store::DiffOptions {
                    cancel: Some(flag.clone()),
                    deadline: ctl.deadline,
                    ..Default::default()
                },
            )?;
            json!({
                "changes": diff.iter().map(|(op,q)|json!({
                    "op": if op==sparkles::store::DiffOp::Add{"add"}else{"remove"},
                    "quad": terms::encode_quad(&q),
                })).collect::<Vec<_>>(),
            })
        }
        "branches.note" => {
            value(ds.set_branch_note(text(a, "name")?, a["note"].as_str().map(String::from))?)?
        }
        "branches.relink" => {
            value(ds.relink_branch_with(text(a, "name")?, &Default::default(), ctl)?)?
        }
        "branches.previewMerge" => value(ds.preview_merge(
            text(a, "source")?,
            text(a, "target")?,
            &merge_options(a, ctl)?,
        )?)?,
        "branches.merge" => merge_result(ds.merge_with(
            text(a, "source")?,
            text(a, "target")?,
            &merge_options(a, ctl)?,
            ctl,
        )?)?,
        "branches.revert" => merge_result(ds.revert(
            text(a, "branch")?,
            number(a, "commit")?,
            &merge_options(a, ctl)?,
        )?)?,
        "branches.previewRevert" => value(ds.preview_revert(
            text(a, "branch")?,
            number(a, "commit")?,
            &merge_options(a, ctl)?,
        )?)?,
        "branches.cherryPick" => merge_result(ds.cherry_pick(
            text(a, "source")?,
            number(a, "commit")?,
            text(a, "target")?,
            &merge_options(a, ctl)?,
        )?)?,
        "branches.previewCherryPick" => value(ds.preview_cherry_pick(
            text(a, "source")?,
            number(a, "commit")?,
            text(a, "target")?,
            &merge_options(a, ctl)?,
        )?)?,
        "branches.exempt.get" => value(
            ds.merge_exempt()?
                .iter()
                .map(|n| n.as_str().to_string())
                .collect::<Vec<_>>(),
        )?,
        "branches.exempt.set" => value(
            ds.set_merge_exempt(
                &decode::<Vec<String>>(&a["predicates"])?
                    .into_iter()
                    .map(oxrdf::NamedNode::new)
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| EngineError::invalid(e.to_string()))?,
            )?
            .iter()
            .map(|n| n.as_str().to_string())
            .collect::<Vec<_>>(),
        )?,
        "indexes.vector.list" => value(ds.indexes().vector().list())?,
        "indexes.vector.get" => value(ds.indexes().vector().get(text(a, "name")?))?,
        "indexes.vector.put" => value(
            ds.indexes()
                .vector()
                .put(text(a, "name")?, decode(&a["config"])?)?,
        )?,
        "indexes.vector.drop" => {
            ds.indexes().vector().drop(text(a, "name")?)?;
            Value::Null
        }
        "indexes.vector.rebuild" => {
            ds.indexes().vector().rebuild(text(a, "name")?)?;
            Value::Null
        }
        "indexes.vector.wait" => {
            let name = text(a, "name")?;
            loop {
                ctl.check()?;
                let status = ds.indexes().vector().get(name);
                if status.as_ref().is_none_or(|s| s.state != "building") {
                    break value(status)?;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        #[cfg(feature = "text")]
        "indexes.text.search" => {
            value(ds.indexes().text().search(&sparkles::handles::TextSearch {
                query: text(a, "query")?.into(),
                limit: a["limit"].as_u64().unwrap_or(20) as usize,
                highlight: a["highlight"].as_bool().unwrap_or(true),
                lang: a["lang"].as_str().map(String::from),
                ..Default::default()
            })?)?
        }
        "reasoning.query.get" => value(ds.query_reasoning().map(sparkles::reasoning::QuerySetting::without_format))?,
        "reasoning.query.set" => {
            let setting = match a.get("setting") {
                Some(Value::Null) => None,
                Some(setting) => Some(inference::setting(setting.clone())?),
                None => return Err(EngineError::invalid("missing query setting")),
            };
            ds.set_query_reasoning(setting)?;
            Value::Null
        }
        "reasoning.rdfs.get" => json!({ "enabled": ds.reasoning().rdfs().get().is_some() }),
        "reasoning.rdfs.set" => {
            ds.reasoning()
                .rdfs()
                .set(sparkles::reasoning::rdfs::NewSchema::Graph(
                    text(a, "graph")?.into(),
                ))?;
            Value::Null
        }
        "reasoning.rdfs.reset" => {
            ds.reasoning().rdfs().reset()?;
            Value::Null
        }
        #[cfg(feature = "reasoning")]
        "reasoning.run" => {
            let profile = text(a, "profile")?
                .parse()
                .map_err(|e| EngineError::invalid(format!("{e}")))?;
            let r = ds.reasoning().run_with(
                &sparkles::reasoning::ReasonRequest {
                    profile,
                    incremental: a["incremental"].as_bool().unwrap_or(true),
                    // 0 sets no limit
                    max_inferred: match &a["maxInferred"] {
                        Value::Null => None,
                        v => Some(
                            v.as_u64()
                                .ok_or_else(|| {
                                    EngineError::invalid(
                                        "maxInferred must be a non-negative integer",
                                    )
                                })
                                .map(|n| {
                                    usize::try_from(n)
                                        .ok()
                                        .filter(|&n| n > 0)
                                        .unwrap_or(usize::MAX)
                                })?,
                        ),
                    },
                    ..Default::default()
                },
                ctl,
            )?;
            json!({
                "report": {
                    "profile": r.report.profile,
                    "inferred": r.report.inferred,
                    "iterations": r.report.iterations,
                    "millis": r.report.millis,
                    "warnings": r.report.warnings,
                },
                "record": r.record,
            })
        }
        #[cfg(feature = "reasoning")]
        "reasoning.clear" => value(ds.reasoning().clear()?)?,
        #[cfg(feature = "shacl")]
        "validation.guard.setShacl" => {
            guard_outcome(ds.validation().guard().set_shacl(decode(a)?)?)?
        }
        #[cfg(feature = "shex")]
        "validation.guard.setShex" => guard_outcome(
            ds.validation()
                .guard()
                .set_shex(decode(a)?, &sparkles_shex::NoImports)?,
        )?,
        #[cfg(feature = "shacl")]
        "validation.shacl" => {
            let syntax = if a["format"].as_str() == Some("shaclc") {
                sparkles_shacl::ShapesSyntax::Compact
            } else {
                streams::format(a)?.into()
            };
            let shapes =
                sparkles_shacl::Shapes::parse(text(a, "shapes")?, syntax, a["baseIri"].as_str())
                    .map_err(|e| EngineError::invalid(e.to_string()))?;
            let report = ds.validation().shacl(
                &shapes,
                &sparkles_shacl::ValidateOptions {
                    cancellation: Some(sparkles::task::Cancellation::from_flags([flag.clone()])),
                    timeout: ctl
                        .deadline
                        .map(|d| d.saturating_duration_since(Instant::now())),
                    ..Default::default()
                },
            )?;
            json!({
                "conforms": report.conforms,
                "turtle": report.to_turtle(),
                "results": report.results.iter().map(|r|json!({
                    "focusNode": r.focus_node.to_string(),
                    "path": r.result_path.as_ref().map(ToString::to_string),
                    "value": r.value.as_ref().map(ToString::to_string),
                    "severity": r.severity.as_str(),
                    "messages": r.messages.iter().map(|m|m.value()).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })
        }
        #[cfg(feature = "shex")]
        "validation.shex" => {
            let parsed = sparkles_shex::parse_schema(text(a, "schema")?, None, None)
                .map_err(|e| EngineError::invalid(e.to_string()))?;
            let compiled = sparkles_shex::compile(&parsed, &sparkles_shex::NoImports)
                .map_err(|e| EngineError::invalid(e.to_string()))?;
            let m = text(a, "shapeMap")?;
            let map = if m.trim_start().starts_with('[') {
                sparkles_shex::ShapeMap::from_json(m)
            } else {
                sparkles_shex::ShapeMap::parse(m, compiled.prefixes(), compiled.base())
            }
            .map_err(|e| EngineError::invalid(e.to_string()))?;
            let report = ds.validation().shex(
                &compiled,
                &map,
                &sparkles_shex::ValidateOptions {
                    cancellation: Some(sparkles::task::Cancellation::from_flags([flag.clone()])),
                    timeout: ctl
                        .deadline
                        .map(|d| d.saturating_duration_since(Instant::now())),
                    ..Default::default()
                },
            )?;
            json!({
                "conforms": report.conforms,
                "warnings": report.warnings,
                "millis": report.millis,
                "results": report.results.iter().map(|r|json!({
                    "node": r.node.to_string(),
                    "shape": format!("{:?}",r.shape),
                    "conformant": r.status==sparkles_shex::Status::Conformant,
                    "reason": r.reason,
                })).collect::<Vec<_>>(),
            })
        }
        "compact" => {
            let opts = sparkles::store::CompactOptions {
                max_memory_bytes: checked_unit(v, "maxMemoryBytes", (1 << 53) - 1)?,
                ..Default::default()
            };
            if let Some(why) = ds.compact_with(&opts, ctl)?.abandoned {
                return Err(EngineError::Conflict(why));
            }
            Value::Null
        }
        "cloneTo" => {
            let report = ds.clone_to_with(text(a, "path")?, &clone_spec(a), ctl)?;
            value(report.jobs)?
        }
        "backup" => value(ds.backup(text(a, "path")?)?.display().to_string())?,
        _ => {
            return Err(EngineError::unsupported(format!(
                "unknown or disabled administration operation {op}"
            )));
        }
    })
}

/// What a clone copies, from the `jobs` option of its call.
pub(crate) fn clone_spec(options: &Value) -> sparkles::cloning::Spec {
    use sparkles::cloning::JobRecords;
    sparkles::cloning::Spec {
        jobs: match options["jobs"].as_bool() {
            Some(true) => JobRecords::Copy,
            _ => JobRecords::Drop,
        },
        ..Default::default()
    }
}

fn parse_evidence_json<'a, T: serde::Deserialize<'a>>(args: &'a str) -> sparkles::Result<T> {
    serde_json::from_str(args).map_err(|e| EngineError::invalid(e.to_string()))
}

fn de_bounded_strings<'de, const MAX: usize, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    struct Visitor<const M: usize>;
    impl<'de, const M: usize> serde::de::Visitor<'de> for Visitor<M> {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "an array of at most {M} strings")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(M));
            loop {
                if out.len() == M {
                    if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                        return Err(serde::de::Error::custom(format!(
                            "array exceeds the maximum of {M} entries"
                        )));
                    }
                    break;
                }
                match seq.next_element::<String>()? {
                    Some(item) => out.push(item),
                    None => break,
                }
            }
            Ok(out)
        }
    }
    deserializer.deserialize_seq(Visitor::<MAX>)
}

fn de_opt_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<usize>, D::Error> {
    struct Visitor;
    impl serde::de::Visitor<'_> for Visitor {
        type Value = Option<usize>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an optional unsigned integer")
        }
        fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
            usize::try_from(v)
                .map(Some)
                .map_err(|_| E::custom("limit is too large"))
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
            let n: u64 = v
                .parse()
                .map_err(|_| E::custom("limit must be an unsigned integer"))?;
            usize::try_from(n)
                .map(Some)
                .map_err(|_| E::custom("limit is too large"))
        }
    }
    deserializer.deserialize_any(Visitor)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceDetachArgs {
    graph: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceHoldsArgs {
    on_branch: Option<String>,
    after: Option<String>,
    #[serde(default, deserialize_with = "de_opt_limit")]
    limit: Option<usize>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceReleaseHoldArgs {
    id: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceResolveEnvelope<'a> {
    branch: Option<String>,
    #[serde(borrow)]
    request: Option<&'a serde_json::value::RawValue>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceWriteEnvelope<'a> {
    branch: Option<String>,
    principal: Option<String>,
    author: Option<String>,
    #[serde(borrow)]
    request: Option<&'a serde_json::value::RawValue>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceClaimStatesArgs {
    branch: Option<String>,
    at: Option<String>,
    policy: String,
    #[serde(deserialize_with = "de_bounded_strings::<{ sparkles::evidence::MAX_CLAIMS }, _>")]
    claims: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceResolveEntitiesArgs {
    branch: Option<String>,
    policy: String,
    #[serde(deserialize_with = "de_bounded_strings::<{ sparkles::evidence::MAX_RESOLVE }, _>")]
    entities: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceFindDependentsArgs {
    branch: Option<String>,
    #[serde(deserialize_with = "de_bounded_strings::<{ sparkles::evidence::MAX_CHANGED }, _>")]
    changed: Vec<String>,
    #[serde(default)]
    transitive: bool,
}

/// Evidence administration operations, reading raw JSON slices and bounded lists directly
/// without building intermediate `serde_json::Value` trees.
fn run_evidence(
    ds: &Dataset,
    op: &str,
    args: &str,
    ctl: &sparkles::task::Control,
) -> sparkles::Result<(Value, Option<sparkles::access::Reservation>)> {
    let result = match op {
        "evidence.settings" => sparkles::evidence::binding::settings(ds)?,
        "evidence.configure" => sparkles::evidence::binding::configure(ds, args.as_bytes(), ctl)?,
        "evidence.detach" => {
            let req: EvidenceDetachArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::detach(ds, &req.graph)?
        }
        "evidence.holds" => {
            let req: EvidenceHoldsArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::holds(
                ds,
                req.on_branch.as_deref(),
                req.after.as_deref(),
                req.limit,
            )?
        }
        "evidence.acquireHold" => {
            sparkles::evidence::binding::acquire_hold_bytes(ds, args.as_bytes())?
        }
        "evidence.releaseHold" => {
            let req: EvidenceReleaseHoldArgs = parse_evidence_json(args)?;
            Value::Bool(sparkles::evidence::binding::release_hold(ds, &req.id)?)
        }
        "evidence.resolve" | "evidence.projectValidity" => {
            let env: EvidenceResolveEnvelope<'_> = parse_evidence_json(args)?;
            let req = env
                .request
                .ok_or_else(|| EngineError::invalid("request is required"))?;
            let bytes = req.get().as_bytes();
            if op == "evidence.projectValidity" {
                let (value, credit) = sparkles::evidence::binding::project_validity_bytes(
                    ds,
                    env.branch.as_deref(),
                    bytes,
                    ctl,
                )?;
                return Ok((value, Some(credit)));
            }
            sparkles::evidence::binding::resolve_bytes(ds, env.branch.as_deref(), bytes, ctl)?
        }
        "evidence.propose" => {
            let env: EvidenceWriteEnvelope<'_> = parse_evidence_json(args)?;
            let req = env
                .request
                .ok_or_else(|| EngineError::invalid("request is required"))?;
            sparkles::evidence::binding::propose_bytes(
                ds,
                env.branch.as_deref(),
                env.principal.as_deref(),
                env.author.as_deref(),
                req.get().as_bytes(),
                ctl,
            )?
        }
        "evidence.review" => {
            let env: EvidenceWriteEnvelope<'_> = parse_evidence_json(args)?;
            let req = env
                .request
                .ok_or_else(|| EngineError::invalid("request is required"))?;
            sparkles::evidence::binding::review_bytes(
                ds,
                env.branch.as_deref(),
                env.principal.as_deref(),
                env.author.as_deref(),
                req.get().as_bytes(),
                ctl,
            )?
        }
        "evidence.withdraw" => {
            let env: EvidenceWriteEnvelope<'_> = parse_evidence_json(args)?;
            let req = env
                .request
                .ok_or_else(|| EngineError::invalid("request is required"))?;
            sparkles::evidence::binding::withdraw_bytes(
                ds,
                env.branch.as_deref(),
                env.principal.as_deref(),
                env.author.as_deref(),
                req.get().as_bytes(),
                ctl,
            )?
        }
        "evidence.claimStates" => {
            let req: EvidenceClaimStatesArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::claim_states(
                ds,
                req.branch.as_deref(),
                req.at.as_deref(),
                &req.policy,
                &req.claims,
                ctl,
            )?
        }
        "evidence.resolveEntities" => {
            let req: EvidenceResolveEntitiesArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::resolve_entities(
                ds,
                req.branch.as_deref(),
                &req.policy,
                &req.entities,
                ctl,
            )?
        }
        "evidence.findDependents" => {
            let req: EvidenceFindDependentsArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::find_dependents(
                ds,
                req.branch.as_deref(),
                &req.changed,
                req.transitive,
                ctl,
            )?
        }
        _ => {
            return Err(EngineError::unsupported(format!(
                "unknown or disabled administration operation {op}"
            )));
        }
    };
    Ok((result, None))
}

#[napi]
pub struct NativeLive {
    live: Mutex<Option<Arc<sparkles::incr::LiveQuery>>>,
}
#[napi]
impl NativeLive {
    #[napi]
    pub async fn next_event(&self) -> napi::Result<Option<String>> {
        // An idle watcher must not occupy a blocking worker needed by the next write.
        let Some(live) = self.live.lock().clone() else {
            return Ok(None);
        };
        let Some(queued) = live.recv_leased().await else {
            return Ok(None);
        };
        blocking(move || {
            let mut result = crate::live_wire::event(queued.event);
            if let Some(from) = result.get_mut("from") {
                *from = Value::String(from.to_string());
            }
            Ok(Some(meta(result, "").to_string()))
        })
        .await
    }
    #[napi]
    pub fn close(&self) {
        if let Some(live) = self.live.lock().take() {
            live.close();
        }
    }
}
#[napi]
impl NativeDataset {
    #[napi]
    pub async fn live(&self, query: String, after: Option<String>) -> napi::Result<NativeLive> {
        let shared = self.get(false)?;
        let after = after
            .map(|v| {
                v.parse::<u64>()
                    .map_err(|_| invalid("invalid resume commit"))
            })
            .transpose()?;
        blocking(move || {
            Ok(NativeLive {
                live: Mutex::new(Some(Arc::new(shared.ds.live(
                    &query,
                    &sparkles::incr::LiveOptions {
                        after,
                        ..Default::default()
                    },
                )?))),
            })
        })
        .await
    }
}
