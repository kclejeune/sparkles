//! Reconcile durable F22 targets independently of delivery and schedule ticks.
//! A single bounded worker processes one generation per definition per pass.

use super::{
    AppState, Caller, Endpoint, Failure, Level, Uuid, authority_hold, caller, durable_principal,
    ready, ticker,
};
use sparkles::jobs::{Jobs, KIND_ANALYSIS, analysis::LOST_PIN};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn principal(st: &AppState, dataset: &str, id: &str) -> Option<Caller> {
    let p = durable_principal(st, id)?;
    let c = caller(st, dataset, &p);
    (c.admin
        && c.read.is_none()
        && c.write.is_none()
        && p.can_at(dataset, Endpoint::Update, Level::Write)
        && p.can_at(dataset, Endpoint::Query, Level::Read))
    .then_some(c)
}

fn tick(st: &AppState, dataset: &str, open_id: u64, jobs: &Jobs) -> sparkles::Result<()> {
    let settings = jobs.settings()?;
    if !settings.settings.enabled {
        return Ok(());
    }
    for (name, def) in &settings.settings.definitions {
        if !ready(st) {
            break;
        }
        if !def.enabled || def.kind != KIND_ANALYSIS {
            continue;
        }
        if let Err(error) = dispatch(st, dataset, open_id, jobs, name, def) {
            tracing::warn!(target: "sparkles::jobs", %dataset, definition = %name, %error, "analysis dispatch failed");
        }
    }
    Ok(())
}

fn dispatch(
    st: &AppState,
    dataset: &str,
    open_id: u64,
    jobs: &Jobs,
    name: &String,
    def: &sparkles::jobs::Definition,
) -> sparkles::Result<()> {
    let id = &def.submitters[0];
    let Some(owner) = principal(st, dataset, id) else {
        return Ok(());
    };
    let fence = || {
        let hold = authority_hold(st);
        if !ready(st) || !st.is_live_opening(dataset, open_id) {
            return Err(sparkles::Error::Cancelled);
        }
        if principal(st, dataset, id).is_none() {
            return Err(sparkles::Error::NotPermitted(
                "analysis authority changed".into(),
            ));
        }
        Ok(hold)
    };
    jobs.reconcile_analysis_with_fence(name, &owner, fence)?;
    if !jobs.waiting_at_revision(name, &def.revision())? {
        return Ok(());
    }
    let Some(c) = jobs.claim_kind_with_fence(
        std::slice::from_ref(name),
        &owner,
        KIND_ANALYSIS,
        |submitter, _| {
            if submitter.as_str() != id {
                return Ok(None);
            }
            fence().map(Some)
        },
    )?
    else {
        return Ok(());
    };
    let mut control = sparkles::task::Control::none();
    control.deadline = Some(Instant::now() + Duration::from_millis((def.lease_ms / 2).min(30_000)));
    let outcome = jobs
        .compute_analysis(&c, &owner, &control)
        .and_then(|candidate| {
            jobs.publish_analysis_with_fence(&c, Uuid::new_v4(), &candidate, &owner, fence)
        });
    if let Err(error) = outcome {
        // A committed operation survives a lost acknowledgement. The
        // now-fenced attempt cannot fail or overwrite that publication.
        let failure = Failure {
            transient: matches!(
                error,
                sparkles::Error::WriterBusy
                    | sparkles::Error::Cancelled
                    | sparkles::Error::Timeout
                    | sparkles::Error::Io(_)
            ),
            reason: match &error {
                sparkles::Error::Conflict(message) if message == LOST_PIN => LOST_PIN,
                _ => "analysis recomputation or publication refused",
            }
            .into(),
            retry_after_ms: None,
        };
        jobs.fail(c.run, &c.token, &failure, None, &owner)?;
    }
    Ok(())
}

pub(super) fn spawn(st: &Arc<AppState>) {
    let weak = Arc::downgrade(st);
    tokio::spawn(async move {
        let mut interval = ticker();
        loop {
            interval.tick().await;
            let Some(st) = weak.upgrade() else { break };
            if st.phase() == crate::obs::Phase::Draining {
                break;
            }
            if !ready(&st)
                || !st
                    .datasets()
                    .values()
                    .any(|ds| ds.dataset.jobs().has_analyses())
            {
                continue;
            }
            let Some(permit) = st.workers.enter() else {
                break;
            };
            if let Err(error) = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                for (name, ds) in st.datasets() {
                    if !ready(&st) { break; }
                    let jobs = ds.dataset.jobs();
                    if jobs.has_analyses() && let Err(error) = tick(&st, &name, ds.open_id, &jobs) {
                        tracing::warn!(target: "sparkles::jobs", dataset = %name, %error, "analysis tick failed");
                    }
                }
            }).await {
                tracing::warn!(target: "sparkles::jobs", %error, "analysis worker failed");
            }
        }
    });
}
