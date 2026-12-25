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
        "jobs.get" => json!(jobs.get(decode(&a["run"])?, &caller)?),
        "jobs.cancel" => json!(jobs.cancel(decode(&a["run"])?, &caller)?),
        "jobs.retry" => json!(jobs.retry(decode(&a["run"])?, text("idempotencyKey")?, &caller)?),
        "jobs.deliveries" => json!(jobs.deliveries(
            decode(&a["after"])?,
            decode::<Option<usize>>(&a["limit"])?.unwrap_or(100),
            &caller
        )?),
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
        "views.delete" => json!(ds.views().delete(name()?)?),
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
}
