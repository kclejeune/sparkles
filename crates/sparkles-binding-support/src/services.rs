//! Shared document operations for trusted embedded datasets. The native bindings
//! enforce writability before dispatch. Remote callers must use server authorization.
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sparkles::{Dataset, Error, Result, jobs, task::Control};

/// Mirrors `primary` and `extra` cancellation sources onto a fresh primary flag so
/// engine APIs that inspect only `WriteOptions::cancel` (such as `gate::merge::require_with`
/// and publication checks) observe combined async caller cancellation immediately without
/// mutating either source token.
struct CancelBridge {
    merged: std::sync::Arc<std::sync::atomic::AtomicBool>,
    stop: Option<std::sync::mpsc::Sender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl CancelBridge {
    fn new(
        primary: std::sync::Arc<std::sync::atomic::AtomicBool>,
        extra: sparkles::task::Cancellation,
    ) -> Result<Self> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let initial = primary.load(Ordering::Relaxed) || extra.check().is_err();
        let merged = std::sync::Arc::new(AtomicBool::new(initial));
        if initial {
            return Ok(Self {
                merged,
                stop: None,
                worker: None,
            });
        }
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let out = merged.clone();
        let worker = std::thread::Builder::new()
            .name("sparkles-cancel-bridge".into())
            .spawn(move || {
                loop {
                    if primary.load(Ordering::Relaxed) || extra.check().is_err() {
                        out.store(true, Ordering::Relaxed);
                        return;
                    }
                    match stop_rx.recv_timeout(std::time::Duration::from_millis(2)) {
                        Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            })
            .map_err(Error::Io)?;
        Ok(Self {
            merged,
            stop: Some(stop_tx),
            worker: Some(worker),
        })
    }
}

impl Drop for CancelBridge {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub fn writes(op: &str) -> bool {
    !matches!(
        op,
        "jobs.settings"
            | "jobs.list"
            | "jobs.get"
            | "jobs.deliveries"
            | "jobs.recurring"
            | "gate.get"
            | "gate.runs"
            | "views.list"
            | "views.get"
            | "views.read"
            | "views.waitBuilt"
            | "views.explain"
            | "views.graphs"
    )
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|e| Error::invalid(e.to_string()))
}

fn number(a: &Value, key: &str) -> Result<Option<u64>> {
    match &a[key] {
        Value::Null => Ok(None),
        Value::String(s) => s
            .parse()
            .map(Some)
            .map_err(|_| Error::invalid(format!("invalid {key}"))),
        n => decode(n).map(Some),
    }
}

/// A list argument that may be absent.
fn list<T: DeserializeOwned>(a: &Value, key: &str) -> Result<Vec<T>> {
    Ok(decode::<Option<Vec<T>>>(&a[key])?.unwrap_or_default())
}

/// Parse the N-Quads lines of a publication, one quad each, as the HTTP route does.
/// `check` stops a long list.
fn quads(a: &Value, field: &str, check: &dyn Fn() -> Result<()>) -> Result<Vec<oxrdf::Quad>> {
    list::<String>(a, field)?
        .iter()
        .enumerate()
        .map(|(i, line)| {
            if i % 256 == 0 {
                check()?;
            }
            let text = format!("{line}\n");
            let mut quads = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NQuads)
                .for_slice(text.as_bytes());
            match (quads.next(), quads.next()) {
                (Some(Ok(quad)), None) => Ok(quad),
                (Some(Err(e)), _) => Err(Error::invalid(format!("{field}[{i}]: {e}"))),
                _ => Err(Error::invalid(format!("{field}[{i}]: expected one quad"))),
            }
        })
        .collect()
}

/// Lease one run of a `quads` definition. The other kinds publish typed results through
/// workers of their own, so a claim that names a reserved definition is refused, as the
/// HTTP route refuses it, and a claim that names none passes over them.
fn claim(
    jobs: &jobs::Jobs,
    definitions: &[String],
    caller: &jobs::Caller,
) -> Result<Option<jobs::Claimed>> {
    let settings = jobs.settings()?.settings;
    for name in definitions {
        if settings
            .definitions
            .get(name)
            .is_some_and(|d| matches!(d.kind.as_str(), jobs::KIND_GIT_IMPORT | jobs::KIND_ANALYSIS))
        {
            return Err(Error::NotPermitted(format!(
                "definition {name:?} is reserved for a dedicated worker"
            )));
        }
    }
    jobs.claim_kind_with_fence(definitions, caller, jobs::KIND_QUADS, |_, _| Ok(Some(())))
}

pub fn run(ds: &Dataset, op: &str, a: &Value, ctl: &Control) -> Result<Value> {
    run_with_cancellation(ds, op, a, ctl, None)
}

fn combine_cancellation(
    primary: std::sync::Arc<std::sync::atomic::AtomicBool>,
    extra: Option<&sparkles::task::Cancellation>,
) -> Option<sparkles::task::Cancellation> {
    extra.map(|e| sparkles::task::Cancellation::from_flags([primary]).combine(e))
}

pub fn run_with_cancellation(
    ds: &Dataset,
    op: &str,
    a: &Value,
    ctl: &Control,
    cancellation: Option<sparkles::task::Cancellation>,
) -> Result<Value> {
    ctl.check()?;
    if let Some(c) = &cancellation {
        c.check()?;
    }
    let primary_flag = ctl.cancel.flag();
    let cancellation = combine_cancellation(primary_flag.clone(), cancellation.as_ref());
    let _bridge = match &cancellation {
        Some(extra) => Some(CancelBridge::new(primary_flag, extra.clone())?),
        None => None,
    };
    let bridged_ctl = match &_bridge {
        Some(b) => Control {
            cancel: sparkles::task::Cancel::from_flag(b.merged.clone()),
            ..ctl.clone()
        },
        None => ctl.clone(),
    };
    let ctl = &bridged_ctl;
    let text = |key: &str| {
        a[key]
            .as_str()
            .ok_or_else(|| Error::invalid(format!("missing {key}")))
    };
    let name = || text("name");
    let branch = || text("branch");
    let write = sparkles::guard::WriteOptions {
        cancel: Some(ctl.cancel.flag()),
        cancellation: cancellation.clone(),
        deadline: ctl.deadline,
        ..Default::default()
    };
    let caller = jobs::Caller::admin(oxrdf::NamedNode::new_unchecked(
        "urn:x-sparkles:principal:embedded",
    ));
    let jobs = ds.jobs();
    Ok(match op {
        "jobs.settings" => json!(jobs.settings()?),
        "jobs.configure" => json!(jobs.configure(&decode(&a["settings"])?)?),
        "jobs.submit" => {
            let mut s = jobs::Submission::new(
                text("definition")?,
                a["payload"].clone(),
                text("idempotencyKey")?,
            );
            s.checkpoint = decode(&a["checkpoint"])?;
            s.message = decode(&a["message"])?;
            if !a["inputs"].is_null() {
                s.inputs = decode(&a["inputs"])?;
            }
            json!(jobs.submit(&s, &caller)?)
        }
        "jobs.list" => json!(jobs.list_page(
            &jobs::ListFilter {
                state: decode(&a["state"])?,
                definition: decode(&a["definition"])?,
                limit: decode(&a["limit"])?,
            },
            &caller,
            number(a, "cursor")?
        )?),
        "jobs.get" => {
            let id = decode(&a["run"])?;
            let Some(view) = jobs.get(id, &caller)? else {
                return Ok(Value::Null);
            };
            let mut run = json!(view);
            if view.kind == jobs::KIND_ANALYSIS {
                // access can change between the two reads, so the run is hidden as over HTTP
                let Some(status) = jobs.analysis_status(id, &caller)? else {
                    return Ok(Value::Null);
                };
                run["analysis"] = json!(status);
            }
            run
        }
        "jobs.claim" => json!(claim(&jobs, &list(a, "definitions")?, &caller)?),
        "jobs.renew" => json!(jobs.renew(
            decode(&a["run"])?,
            text("token")?,
            number(a, "extendMs")?,
            number(a, "expectedVersion")?,
            &caller
        )?),
        "jobs.publish" => {
            let check = || -> Result<()> {
                ctl.check()?;
                cancellation.as_ref().map_or(Ok(()), |c| c.check())
            };
            let mut p = jobs::Publication::new(decode(&a["operation"])?);
            p.set_control(ctl);
            p.expected_version = number(a, "expectedVersion")?;
            p.insert = quads(a, "insert", &check)?;
            p.delete = quads(a, "delete", &check)?;
            p.checkpoint = decode(&a["checkpoint"])?;
            p.message = decode(&a["message"])?;
            p.deliveries = list(a, "deliveries")?;
            // The last check runs under the writer. A committed publication and a replay
            // return their receipt even if the caller stops them afterwards.
            json!(jobs.publish_with_delivery_fence(
                decode(&a["run"])?,
                text("token")?,
                &p,
                &caller,
                &jobs::DeliveryReadAccess::All,
                |new| if new.is_some() { check() } else { Ok(()) },
            )?)
        }
        "jobs.fail" => {
            let failure = jobs::Failure {
                transient: decode::<Option<bool>>(&a["transient"])?.unwrap_or(false),
                reason: decode::<Option<String>>(&a["reason"])?.unwrap_or_default(),
                retry_after_ms: number(a, "retryAfterMs")?,
            };
            json!(jobs.fail(
                decode(&a["run"])?,
                text("token")?,
                &failure,
                number(a, "expectedVersion")?,
                &caller
            )?)
        }
        "jobs.resume" => json!(jobs.resume(&list(a, "runs")?, &caller)?),
        "jobs.cancel" => json!(jobs.cancel(decode(&a["run"])?, &caller)?),
        "jobs.retry" => json!(jobs.retry(decode(&a["run"])?, text("idempotencyKey")?, &caller)?),
        "jobs.deliveries" => json!(jobs.deliveries(
            decode(&a["after"])?,
            decode::<Option<usize>>(&a["limit"])?.unwrap_or(100),
            &caller
        )?),
        "jobs.resolveDelivery" => {
            json!(jobs.resolve_delivery(decode(&a["id"])?, decode(&a["discard"])?, &caller)?)
        }
        "jobs.recurring" => json!(jobs.recurring(&caller)?),
        "jobs.putRecurring" => {
            json!(jobs.put_recurring(name()?, &decode(&a["definition"])?, &caller)?)
        }
        "jobs.pauseRecurring" => {
            json!(jobs.pause_recurring(name()?, decode(&a["paused"])?, &caller)?)
        }
        "jobs.deleteRecurring" => {
            jobs.delete_recurring(name()?, &caller)?;
            Value::Null
        }
        "gate.get" => json!(ds.store().required_suites(branch()?)?),
        "gate.set" => json!(sparkles::gate::merge::require_with(
            ds.store(),
            branch()?,
            &decode::<Vec<String>>(&a["suites"])?,
            &write
        )?),
        "gate.runs" => {
            use sparkles::gate::merge::{MAX_RUNS_PAGE, Staleness, runs_page};
            let b = ds.store().branch(branch()?)?;
            let snap = b.snapshot();
            let limit = decode::<Option<usize>>(&a["limit"])?.unwrap_or(50);
            if !(1..=MAX_RUNS_PAGE).contains(&limit) {
                return Err(Error::invalid("invalid gate page size"));
            }
            let cancel = write.cancel.as_deref();
            let page = runs_page(
                &snap,
                &b.branch_id().to_string(),
                number(a, "after")?,
                limit,
                ctl.deadline,
                cancel,
            )?;
            let mut stale = Staleness::new(&snap, Some(&ds.state().queries), ctl.deadline, cancel);
            let runs = page
                .runs
                .into_iter()
                .map(|r| {
                    ctl.check()?;
                    if let Some(c) = &cancellation {
                        c.check()?;
                    }
                    let changed = stale.of(&r)?;
                    Ok(r.into_json(Some(&changed)))
                })
                .collect::<Result<Vec<_>>>()?;
            json!({"branch":branch()?, "runs":runs, "next":page.next})
        }
        "gate.merge" => {
            let checks: Vec<String> = decode(&a["checks"])?;
            let reason = text("reason")?.trim();
            if reason.is_empty() || checks.is_empty() {
                return Err(Error::invalid(
                    "a gate override requires a reason and blocking checks",
                ));
            }
            let opts = sparkles::branch::MergeOptions {
                expect_source: number(a, "expectSource")?,
                expect_target: number(a, "expectTarget")?,
                expect_source_id: Some(decode(&a["expectSourceId"])?),
                expect_target_id: Some(decode(&a["expectTargetId"])?),
                gate_override: Some(sparkles::guard::GateOverride {
                    principal: caller.principal.as_str().to_string(),
                    reason: reason.into(),
                    checks,
                }),
                deadline: ctl.deadline,
                cancel: write.cancel.clone(),
                write,
                ..Default::default()
            };
            if opts.expect_source.is_none() || opts.expect_target.is_none() {
                return Err(Error::invalid(
                    "a gate override requires both expected heads",
                ));
            }
            match ds.merge_with(text("source")?, text("target")?, &opts, ctl)? {
                sparkles::branch::MergeOutcome::Merged(r)
                | sparkles::branch::MergeOutcome::UpToDate(r) => json!(r),
                sparkles::branch::MergeOutcome::Conflicts(r) => json!({"conflicts":r}),
            }
        }
        "views.list" => json!(ds.views().list()),
        "views.get" => json!(ds.views().get(name()?)),
        "views.put" => json!(ds.views().put(name()?, decode(&a["definition"])?)?),
        "views.delete" => json!(
            ds.views()
                .delete_with(name()?, a["dropGraph"].as_bool().unwrap_or(false))?
        ),
        "views.graphs" => json!(ds.views().graphs()?),
        "views.declassifyGraph" => json!(ds.views().declassify_graph(text("graph")?)?),
        "views.rebuild" => {
            ds.views().rebuild(name()?)?;
            Value::Null
        }
        "views.explain" => {
            let (kind, plan) = ds.views().explain(text("query")?)?;
            json!({"kind":kind,"plan":plan})
        }
        "views.waitBuilt" => {
            let timeout =
                std::time::Duration::from_millis(number(a, "timeoutMs")?.unwrap_or(60000));
            json!(ds.views().wait_built(
                name()?,
                ctl.deadline.map_or(timeout, |d| {
                    timeout.min(d.saturating_duration_since(std::time::Instant::now()))
                })
            )?)
        }
        "views.read" => {
            let r = ds.views().read(name()?)?;
            let rows = r.rows.iter().map(|(terms, count)| json!({"terms":terms.iter().map(|t| t.as_ref().map(ToString::to_string)).collect::<Vec<_>>(), "count":count})).collect::<Vec<_>>();
            json!({"columns":r.columns,"commit":r.commit,"rows":rows})
        }
        "queries.update" => {
            let opts = sparkles::sparql::QueryOptions {
                cancel: write.cancel,
                deadline: ctl.deadline,
                ..Default::default()
            };
            let stats = ds.queries().update_version(
                name()?,
                number(a, "version")?,
                &decode(&a["params"])?,
                &opts,
            )?;
            json!({"inserted":stats.inserted,"deleted":stats.deleted,"commit":stats.commit})
        }
        _ => return Err(Error::invalid("unknown dataset operation")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn cancel_bridge_mirrors_extra_source_without_mutating_primary() {
        let primary = std::sync::Arc::new(AtomicBool::new(false));
        let caller = std::sync::Arc::new(AtomicBool::new(false));
        let extra = sparkles::task::Cancellation::from_flags([caller.clone()]);
        let bridge = CancelBridge::new(primary.clone(), extra).unwrap();
        assert!(!bridge.merged.load(Ordering::Relaxed));
        caller.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(15));
        assert!(bridge.merged.load(Ordering::Relaxed));
        assert!(!primary.load(Ordering::Relaxed));
        drop(bridge);
    }

    #[test]
    fn combined_cancellation_observes_primary_immediately_without_bridge_poll() {
        let primary = std::sync::Arc::new(AtomicBool::new(false));
        let caller = std::sync::Arc::new(AtomicBool::new(false));
        let extra = sparkles::task::Cancellation::from_flags([caller.clone()]);
        let combined = combine_cancellation(primary.clone(), Some(&extra));
        let bridge = CancelBridge::new(primary.clone(), extra).unwrap();
        let write = sparkles::guard::WriteOptions {
            cancel: Some(bridge.merged.clone()),
            cancellation: combined,
            ..Default::default()
        };
        assert!(write.check().is_ok());
        // Setting the original primary flag must fail write.check() synchronously
        // even before the 2 ms bridge poll thread updates bridge.merged.
        primary.store(true, Ordering::Relaxed);
        assert!(matches!(write.check(), Err(Error::Cancelled)));
        drop(bridge);
    }

    fn call(ds: &Dataset, op: &str, a: Value) -> Result<Value> {
        run(ds, op, &a, &Control::none())
    }

    #[track_caller]
    fn code(result: Result<Value>) -> String {
        result.unwrap_err().code().to_string()
    }

    const OP: &str = "7b0c8f0e-4d0f-4a57-9f3e-0d6f0f4f8a01";
    const OTHER: &str = "7b0c8f0e-4d0f-4a57-9f3e-0d6f0f4f8a02";

    fn configured(ds: &Dataset) {
        call(
            ds,
            "jobs.configure",
            json!({"settings": {
                "format": 1, "profile": 2, "enabled": true,
                "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"], "concurrency": 4}},
                "destinations": {"sink": {
                    "channel": "webhook",
                    "recipient": "urn:x-sparkles:principal:recipient",
                    "definitions": ["collect"]
                }}
            }}),
        )
        .unwrap();
    }

    fn submitted(ds: &Dataset, key: &str) -> Value {
        call(
            ds,
            "jobs.submit",
            json!({"definition": "collect", "payload": {"page": 1}, "idempotencyKey": key}),
        )
        .unwrap()["run"]
            .clone()
    }

    #[test]
    fn job_operations_that_change_state_need_a_writable_dataset() {
        for op in [
            "jobs.claim",
            "jobs.renew",
            "jobs.publish",
            "jobs.fail",
            "jobs.resume",
            "jobs.resolveDelivery",
        ] {
            assert!(writes(op), "{op}");
        }
        assert!(!writes("jobs.get"));
    }

    #[test]
    fn a_worker_claims_renews_publishes_and_replays() {
        let ds = Dataset::memory();
        configured(&ds);
        assert!(call(&ds, "jobs.claim", json!({})).unwrap().is_null());
        let id = submitted(&ds, "k");
        let c = call(&ds, "jobs.claim", json!({"definitions": ["collect"]})).unwrap();
        assert_eq!(c["run"], id);
        assert_eq!(c["payload"], json!({"page": 1}));
        let (run, token) = (&c["run"], &c["token"]);
        // a 64-bit argument may arrive as a decimal string
        let renewed = call(
            &ds,
            "jobs.renew",
            json!({"run": run, "token": token, "extendMs": 5000,
                   "expectedVersion": c["version"].to_string()}),
        )
        .unwrap();
        assert_eq!(
            renewed["version"].as_u64().unwrap(),
            c["version"].as_u64().unwrap() + 1
        );
        assert!(matches!(
            call(
                &ds,
                "jobs.renew",
                json!({"run": run, "token": token, "expectedVersion": c["version"]}),
            ),
            Err(Error::PreconditionFailed(_))
        ));
        assert_eq!(
            code(call(
                &ds,
                "jobs.renew",
                json!({"run": run, "token": "wrong"})
            )),
            "lease-lost"
        );
        let publication = |op: &str, value: &str| {
            json!({"run": run, "token": token, "operation": op, "checkpoint": "page=2",
                   "insert": [format!("<urn:s> <urn:p> \"{value}\" <urn:g> .")]})
        };
        let first = call(&ds, "jobs.publish", publication(OP, "v")).unwrap();
        assert_eq!(first["replayed"], false);
        assert!(
            ds.ask("ASK { GRAPH <urn:g> { <urn:s> <urn:p> 'v' } }")
                .unwrap()
        );
        let again = call(&ds, "jobs.publish", publication(OP, "v")).unwrap();
        assert_eq!(again["replayed"], true);
        assert_eq!(again["commit"], first["commit"]);
        assert_eq!(
            code(call(&ds, "jobs.publish", publication(OP, "other"))),
            "publication-conflict"
        );
        assert_eq!(
            code(call(&ds, "jobs.publish", publication(OTHER, "late"))),
            "lease-lost"
        );
        let view = call(&ds, "jobs.get", json!({"run": run})).unwrap();
        assert_eq!(view["state"], "succeeded");
        assert_eq!(view["checkpoint"], "page=2");
        assert!(view.get("analysis").is_none());
        assert!(!view.to_string().contains(token.as_str().unwrap()));
    }

    #[test]
    fn a_refused_publication_writes_nothing_and_keeps_the_lease() {
        let ds = Dataset::memory();
        configured(&ds);
        submitted(&ds, "k");
        let c = call(&ds, "jobs.claim", json!({})).unwrap();
        let publish = |insert: Value| {
            call(
                &ds,
                "jobs.publish",
                json!({"run": c["run"], "token": c["token"], "operation": OP, "insert": insert}),
            )
        };
        let good = "<urn:s> <urn:p> <urn:o> <urn:g> .";
        for (insert, message) in [
            (json!([good, "not a quad"]), "insert[1]"),
            (json!([""]), "insert[0]: expected one quad"),
            (
                json!([format!("{good}\n{good}")]),
                "insert[0]: expected one quad",
            ),
        ] {
            let e = publish(insert).unwrap_err();
            assert_eq!(e.code(), "invalid");
            assert!(e.to_string().contains(message), "{e}");
        }
        // a quad outside the definition's graphs
        assert!(publish(json!(["<urn:s> <urn:p> <urn:o> <urn:other> ."])).is_err());
        assert_eq!(ds.len(), 0);
        publish(json!([good])).unwrap();
        assert_eq!(ds.len(), 1);
    }

    #[test]
    fn a_stopped_publication_writes_nothing_and_keeps_the_lease() {
        use std::time::{Duration, Instant};
        let ds = Dataset::memory();
        configured(&ds);
        submitted(&ds, "k");
        let c = call(&ds, "jobs.claim", json!({})).unwrap();
        let args = json!({"run": c["run"], "token": c["token"], "operation": OP,
                          "insert": ["<urn:s> <urn:p> <urn:o> <urn:g> ."]});
        let writer = ds
            .store()
            .try_write_with(
                sparkles::commit::CommitKind::Transaction,
                sparkles::guard::WriteOptions::default(),
            )
            .unwrap();
        // both stops arrive while the publication waits for the writer
        let timed = Control {
            deadline: Some(Instant::now() + Duration::from_millis(50)),
            ..Control::none()
        };
        let cancelled = Control::none();
        let flag = cancelled.cancel.flag();
        std::thread::scope(|s| {
            let publish = |ctl: Control| {
                let (ds, args) = (&ds, &args);
                s.spawn(move || run(ds, "jobs.publish", args, &ctl))
            };
            let result = publish(timed).join().unwrap();
            assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
            let waiting = publish(cancelled);
            std::thread::sleep(Duration::from_millis(50));
            flag.store(true, std::sync::atomic::Ordering::Release);
            let result = waiting.join().unwrap();
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        });
        drop(writer);
        assert_eq!(ds.len(), 0);
        let view = call(&ds, "jobs.get", json!({"run": c["run"]})).unwrap();
        assert_eq!(view["state"], "leased");
        let receipt = call(&ds, "jobs.publish", args).unwrap();
        assert_eq!(receipt["replayed"], false);
        assert_eq!(ds.len(), 1);
    }

    #[test]
    fn a_publication_stops_while_a_reopened_dataset_recovers() {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let args = {
            let ds = Dataset::open(dir.path()).unwrap();
            configured(&ds);
            submitted(&ds, "k");
            let c = call(&ds, "jobs.claim", json!({})).unwrap();
            let args = json!({"run": c["run"], "token": c["token"], "operation": OP,
                              "insert": ["<urn:s> <urn:p> <urn:o> <urn:g> ."]});
            call(&ds, "jobs.publish", args.clone()).unwrap();
            args
        };
        let ds = Dataset::open(dir.path()).unwrap();
        let writer = ds
            .store()
            .try_write_with(
                sparkles::commit::CommitKind::Transaction,
                sparkles::guard::WriteOptions::default(),
            )
            .unwrap();
        let timed = || Control {
            deadline: Some(Instant::now() + Duration::from_millis(50)),
            ..Control::none()
        };
        std::thread::scope(|s| {
            let publish = |ctl: Control| {
                let (ds, args) = (&ds, &args);
                s.spawn(move || run(ds, "jobs.publish", args, &ctl))
            };
            // the recovery waits for the writer before the publication does
            let result = publish(timed()).join().unwrap();
            assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
            let cancelled = Control::none();
            let flag = cancelled.cancel.flag();
            let waiting = publish(cancelled);
            std::thread::sleep(Duration::from_millis(50));
            // this one waits for the recovery of the other
            let result = publish(timed()).join().unwrap();
            assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
            flag.store(true, Ordering::Release);
            let result = waiting.join().unwrap();
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        });
        drop(writer);
        let receipt = call(&ds, "jobs.publish", args).unwrap();
        assert_eq!(receipt["replayed"], true);
        assert_eq!(ds.len(), 1);
    }

    #[test]
    fn a_failure_is_typed_and_ends_the_lease() {
        let ds = Dataset::memory();
        configured(&ds);
        submitted(&ds, "transient");
        let c = call(&ds, "jobs.claim", json!({})).unwrap();
        let args = json!({"run": c["run"], "token": c["token"], "transient": true,
                          "reason": "source unavailable", "retryAfterMs": 60_000});
        let view = call(&ds, "jobs.fail", args.clone()).unwrap();
        assert_eq!(view["state"], "retry-wait");
        assert_eq!(code(call(&ds, "jobs.fail", args)), "lease-lost");
        assert!(call(&ds, "jobs.claim", json!({})).unwrap().is_null());

        submitted(&ds, "permanent");
        let c = call(&ds, "jobs.claim", json!({})).unwrap();
        let view = call(
            &ds,
            "jobs.fail",
            json!({"run": c["run"], "token": c["token"], "reason": "bad input"}),
        )
        .unwrap();
        assert_eq!(view["state"], "failed");
    }

    #[test]
    fn dead_lettered_deliveries_are_resolved_once() {
        let ds = Dataset::memory();
        configured(&ds);
        submitted(&ds, "k");
        let c = call(&ds, "jobs.claim", json!({})).unwrap();
        let event = json!({"destination": "sink", "eventType": "collector.changed",
                           "schemaVersion": 1, "payload": {"page": 1}});
        call(
            &ds,
            "jobs.publish",
            json!({"run": c["run"], "token": c["token"], "operation": OP,
                   "deliveries": [event.clone(), event]}),
        )
        .unwrap();
        let admin = jobs::Caller::admin(oxrdf::NamedNode::new_unchecked(
            "urn:x-sparkles:principal:embedded",
        ));
        let dead_letter = || {
            let claim = ds.jobs().claim_delivery(&admin).unwrap().unwrap();
            ds.jobs()
                .finish_delivery(&claim, &admin, jobs::DeliveryOutcome::PermanentFailure)
                .unwrap()
                .id
        };
        let resolve = |id: &dyn std::fmt::Display, discard: Value| {
            call(
                &ds,
                "jobs.resolveDelivery",
                json!({"id": id.to_string(), "discard": discard}),
            )
        };
        let (first, second) = (dead_letter(), dead_letter());
        assert_eq!(resolve(&first, json!(true)).unwrap()["state"], "discarded");
        assert_eq!(resolve(&second, json!(false)).unwrap()["state"], "pending");
        // neither is paused or dead-lettered any more
        assert_eq!(code(resolve(&first, json!(true))), "conflict");
        assert_eq!(code(resolve(&second, json!(true))), "conflict");
        assert_eq!(code(resolve(&OTHER, json!(true))), "not-found");
        // the decision is required, so an omitted one never sends or discards
        assert_eq!(code(resolve(&second, Value::Null)), "invalid");
    }

    #[test]
    fn restored_work_is_resumed_by_selection() {
        use sparkles::backup::{CreateOptions, RepoConfig, RepoType, RestoreRequest};
        let dir = tempfile::tempdir().unwrap();
        let cat = sparkles::Catalog::open(dir.path().join("data"), Default::default()).unwrap();
        let repos = cat.repositories().unwrap();
        repos
            .add(RepoConfig {
                name: "local".into(),
                kind: RepoType::Fs,
                path: Some(dir.path().join("repo").display().to_string()),
                ..Default::default()
            })
            .unwrap();
        let repo = repos.open("local").unwrap();
        let ds = cat.create("src", &Default::default()).unwrap();
        configured(&ds);
        let none = call(&ds, "jobs.resume", json!({})).unwrap();
        assert_eq!(none, json!({"recovery": null, "resumed": []}));
        let runs = [submitted(&ds, "a"), submitted(&ds, "b")];
        assert_eq!(
            code(call(&ds, "jobs.resume", json!({"runs": [runs[0]]}))),
            "conflict"
        );
        ds.backups(&repo)
            .create_with(
                &CreateOptions {
                    name: "b".into(),
                    ..Default::default()
                },
                &Default::default(),
            )
            .unwrap();
        let request = RestoreRequest {
            target: Some("copy".into()),
            ..Default::default()
        };
        let copy = cat
            .restore(&repo, "b", &request, &Default::default())
            .unwrap();
        copy.jobs().recover().unwrap();
        assert!(call(&copy, "jobs.claim", json!({})).unwrap().is_null());
        let status = call(&copy, "jobs.resume", json!({"runs": [runs[1]]})).unwrap();
        assert_eq!(status["resumed"], json!([runs[1]]));
        assert_eq!(status["recovery"]["paused"], 1);
        assert_eq!(
            call(&copy, "jobs.claim", json!({})).unwrap()["run"],
            runs[1]
        );
        assert!(call(&copy, "jobs.claim", json!({})).unwrap().is_null());
    }

    #[test]
    fn analyses_are_inspected_but_not_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }")
            .unwrap();
        let owner = "urn:x-sparkles:principal:embedded";
        let mut settings = jobs::Settings {
            enabled: true,
            ..Default::default()
        };
        settings.definitions.insert(
            "facts".into(),
            jobs::Definition::analysis(owner.into(), vec!["urn:g".into()]),
        );
        ds.jobs().configure(&settings).unwrap();
        let run = call(
            &ds,
            "jobs.submit",
            json!({"definition": "facts", "payload": {"executor": {"kind": "count"}},
                   "idempotencyKey": "k"}),
        )
        .unwrap()["run"]
            .clone();
        assert_eq!(
            code(call(&ds, "jobs.claim", json!({"definitions": ["facts"]}))),
            "not-permitted"
        );
        assert!(call(&ds, "jobs.claim", json!({})).unwrap().is_null());
        let view = call(&ds, "jobs.get", json!({"run": run})).unwrap();
        assert_eq!(view["state"], "queued");
        assert_eq!(view["analysis"]["manifest"]["run"], run);
        assert!(view["analysis"]["assessment"].is_null());
    }
}
