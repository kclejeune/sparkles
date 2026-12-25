//! An open result (spec F29 §7). It pauses between two calls with its snapshot, its
//! memory and its place in the inventory of running queries.

use super::refusal::{Refusal, Request};
use super::{Target, plan, values};
use sparkles::sparql::depth;
use sparkles::sparql::pool::PoolGrant;
use sparkles::{Budget, BudgetKind, Error};
use sparkles_bolt::backend::{Deadline, End, Fetch, Fetched, Rows};
use sparkles_bolt::message::Mode;
use sparkles_bolt::status::{Note, Notice, Status};
use sparkles_cypher::run::PAGE;
use sparkles_cypher::{Cursor as Engine, Explained};
use sparkles_runtime::obs::{Observation, Op, Outcome, RequestReport};
use sparkles_runtime::ratelimit::Held;
use sparkles_runtime::state::running::Registration;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tracing::Span;

/// The most bytes of one row without a limit of the server.
const MAX_ROW: u64 = 4 << 30;

pub(super) enum Answer {
    Rows { engine: Box<Engine>, profile: bool },
    Plan(Box<Explained>),
}

/// What a query is, for its errors and its end.
pub(super) struct About {
    pub id: String,
    pub text: Arc<str>,
    pub mode: Mode,
    pub deadline: Deadline,
    pub cancel: Arc<AtomicBool>,
}

impl About {
    pub fn request(&self) -> Request<'_> {
        Request {
            id: &self.id,
            text: &self.text,
            mode: self.mode,
            deadline: self.deadline,
        }
    }
}

/// The fields drop in their order: the query before its memory, and both before the
/// lease of the dataset.
pub struct Cursor {
    pub(super) answer: Option<Answer>,
    pub(super) grant: Option<Arc<PoolGrant>>,
    pub(super) about: About,
    pub(super) fields: Vec<Arc<str>>,
    /// the columns with a value that went as a string
    pub(super) inexact: Vec<bool>,
    /// the most bytes of `RECORD` messages, and those sent
    pub(super) limit: Option<u64>,
    pub(super) sent: u64,
    pub(super) _running: Registration,
    pub(super) _held: Held,
    pub(super) observation: Option<Observation>,
    pub(super) _target: Arc<Target>,
}

impl Cursor {
    pub(super) fn span(&self) -> Span {
        self.observation
            .as_ref()
            .map_or_else(Span::none, |o| o.span().clone())
    }

    /// Take rows, on a thread that may block.
    pub(super) fn fetch(mut self, fetch: Fetch) -> Result<(Option<Cursor>, Fetched), Refusal> {
        match self.pull(fetch) {
            Ok(fetched) if fetched.end.is_none() => {
                if let Some(grant) = &self.grant {
                    grant.trim_to_used();
                }
                Ok((Some(self), fetched))
            }
            Ok(fetched) => {
                self.finish(None);
                Ok((None, fetched))
            }
            Err(refusal) => {
                self.finish(Some(&refusal));
                Err(refusal)
            }
        }
    }

    fn pull(&mut self, fetch: Fetch) -> Result<Fetched, Refusal> {
        let Cursor {
            answer,
            about,
            fields,
            inexact,
            limit,
            sent,
            ..
        } = self;
        let request = about.request();
        let end = |rows, end| Fetched {
            rows,
            end: Some(end),
        };
        let (engine, profile) = match answer {
            Some(Answer::Rows { engine, profile }) => (engine, *profile),
            Some(Answer::Plan(_)) => {
                let Some(Answer::Plan(explained)) = answer.take() else {
                    unreachable!("the answer is a plan");
                };
                let Explained {
                    sparql,
                    algebra,
                    plan,
                    notifications,
                    ..
                } = *explained;
                let value = plan::plan(&plan, false, sparql, algebra);
                // a plan is dropped by recursion
                depth::with_stack(plan.depth(), move || drop(plan));
                return Ok(end(
                    0,
                    End {
                        notes: notifications.iter().map(|n| request.note(n)).collect(),
                        plan: Some(("plan", value)),
                        complete: false,
                    },
                ));
            }
            None => return Err(request.engine(Error::Cancelled)),
        };
        // the client wants no more. A profile counts the whole run, which goes on.
        let closed = fetch.rows.is_none() && fetch.rows_out.is_none() && !profile;
        let mut out = fetch.rows_out;
        let mut rows = 0;
        while !closed && fetch.rows.is_none_or(|n| rows < n) {
            let left = fetch.rows.map_or(PAGE as u64, |n| n - rows);
            let page = usize::try_from(left).map_or(PAGE, |n| n.min(PAGE));
            let Some(batch) = engine.next_batch(page).map_err(|e| request.cypher(e))? else {
                break;
            };
            rows += batch.len() as u64;
            let Some(out) = &mut out else { continue };
            let before = *sent;
            for row in batch.rows() {
                let used = before + out.sent();
                let room = limit.unwrap_or(MAX_ROW).saturating_sub(used).min(MAX_ROW);
                if !values::fits(row, room) {
                    return Err(request.engine(too_large(*limit, used)));
                }
                out.row(row.len(), |to| {
                    for (v, inexact) in row.iter().zip(&mut *inexact) {
                        values::write(to, v, inexact);
                    }
                })
                .map_err(|_| request.engine(Error::Cancelled))?;
            }
            out.flush().map_err(|_| request.engine(Error::Cancelled))?;
            if limit.is_some_and(|l| before + out.sent() > l) {
                return Err(request.engine(too_large(*limit, before + out.sent())));
            }
        }
        *sent += out.as_ref().map_or(0, Rows::sent);
        if !closed && engine.has_more().map_err(|e| request.cypher(e))? {
            return Ok(Fetched { rows, end: None });
        }
        let mut notes: Vec<Note> = engine
            .notifications()
            .iter()
            .map(|n| request.note(n))
            .collect();
        notes.extend(
            fields
                .iter()
                .zip(&*inexact)
                .filter(|(_, inexact)| **inexact)
                .map(|(name, _)| Note {
                    notice: Notice::ValueAsString,
                    message: format!(
                        "The column {name} has values without an exact Bolt form, which are sent as strings."
                    ),
                    position: None,
                }),
        );
        let mut plan = None;
        if profile {
            let info = engine.finish_plan().map_err(|e| request.cypher(e))?;
            let (sparql, algebra) = engine.texts().map_err(|e| request.cypher(e))?;
            plan = Some(("profile", plan::plan(&info, true, sparql, algebra)));
            depth::with_stack(info.depth(), move || drop(info));
        }
        engine.close();
        Ok(end(
            rows,
            End {
                notes,
                plan,
                complete: !closed,
            },
        ))
    }

    /// Release the query, and record how it ended.
    fn finish(mut self, refusal: Option<&Refusal>) {
        let mut report = refusal.map(Refusal::report).unwrap_or_default();
        report.operation = Some(Op::Cypher);
        report.response_bytes = Some(self.sent);
        if let Some(Answer::Rows { engine, .. }) = &self.answer {
            let stats = engine.stats();
            report.rows = Some(stats.emitted_rows);
            report.timing = Some(stats.timing);
            report.mem_peak_bytes = Some(stats.mem_peak_bytes);
            report.rows_produced = Some(stats.rows_produced);
        }
        self.answer = None;
        if let Some(o) = self.observation.take() {
            let status = refusal.map_or(axum::http::StatusCode::OK, Refusal::http);
            o.complete(status, &report);
        }
    }

    /// End a paused result that the client reads no further.
    pub(super) fn release(self) {
        let span = self.span();
        let _in = span.enter();
        let request = self.about.request();
        let refusal = if self.about.cancel.load(Ordering::Acquire) {
            Some((Status::Terminated, Outcome::Cancelled))
        } else if self
            .about
            .deadline
            .at
            .is_some_and(|at| Instant::now() >= at)
        {
            Some((self.about.deadline.status(), Outcome::Timeout))
        } else {
            None
        };
        let refusal = refusal.map(|(status, outcome)| Refusal {
            outcome: Some(outcome),
            ..request.refuse(status, "closed", "the result was closed")
        });
        self.finish(refusal.as_ref());
    }
}

/// A report for a query that ended before it had a cursor.
pub(super) fn report(refusal: &Refusal) -> RequestReport {
    RequestReport {
        operation: Some(Op::Cypher),
        ..refusal.report()
    }
}

fn too_large(limit: Option<u64>, used: u64) -> Error {
    let limit = limit.unwrap_or(MAX_ROW);
    Error::BudgetExceeded(Budget {
        kind: BudgetKind::ResultBytes,
        limit,
        requested: used.max(limit.saturating_add(1)),
    })
}
