//! Commit and head preconditions for guarded writes (specs C25 §5, C27 §4.3, F06).
//!
//! [`HeadPrecondition`] captures an optional or required expected branch head commit and
//! turns it into a [`Precondition`] evaluated under the store writer lock, so no other
//! commit can land between the check and publication. [`WriteGuardContract`] applies the
//! precondition, graph access view, cancellation/deadline controls and publish hook onto
//! [`WriteOptions`] conservatively without weakening an existing graph/triple policy or
//! dropping an existing cancellation flag, precondition, or hook.

use super::{Precondition, PublishHook, WriteOptions};
use crate::access::{GraphAccess, compose_graph_access};
use crate::error::{Error, Result};
use crate::managed::{ManagedError, ManagedErrorKind};
use crate::preview::DryRun;
use crate::task::{Cancellation, Control};
use std::sync::Arc;

/// An expected head commit checked under the store writer lock before a write publishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeadPrecondition {
    /// The commit sequence number the branch head must equal when the write commits.
    pub expected_head: Option<u64>,
    /// When true, [`expected_head`](Self::expected_head) must be present.
    pub require_head: bool,
}

impl HeadPrecondition {
    /// No head precondition: any current head is accepted.
    pub const fn any() -> Self {
        Self {
            expected_head: None,
            require_head: false,
        }
    }

    /// Require the branch head to equal `seq`.
    pub const fn at(seq: u64) -> Self {
        Self {
            expected_head: Some(seq),
            require_head: true,
        }
    }

    /// Check `seq` when present, without requiring a caller to supply one.
    pub const fn optional(seq: Option<u64>) -> Self {
        Self {
            expected_head: seq,
            require_head: false,
        }
    }

    /// Require a caller-supplied head sequence number.
    pub const fn required(seq: Option<u64>) -> Self {
        Self {
            expected_head: seq,
            require_head: true,
        }
    }

    /// Verify that a required head sequence number was supplied.
    pub fn validate(&self) -> Result<()> {
        if self.require_head && self.expected_head.is_none() {
            return Err(Error::invalid(
                "ifHead: expected head commit is required for this write",
            ));
        }
        Ok(())
    }

    /// Check `actual_head` against this precondition, returning
    /// [`Error::PreconditionFailed`] on mismatch.
    pub fn check_head(&self, actual_head: u64) -> Result<()> {
        self.validate()?;
        if let Some(expected) = self.expected_head
            && actual_head != expected
        {
            return Err(Error::PreconditionFailed(format!(
                "ifHead: the head of the branch is commit {actual_head}, not {expected}"
            )));
        }
        Ok(())
    }

    /// Check `actual_head` against this precondition, returning
    /// [`ManagedErrorKind::HeadChanged`] on mismatch (for typed evidence and managed
    /// profile writers).
    pub fn check_head_managed(&self, actual_head: u64) -> Result<()> {
        self.validate()?;
        if let Some(expected) = self.expected_head
            && actual_head != expected
        {
            return Err(ManagedError::error(
                ManagedErrorKind::HeadChanged,
                format!("ifHead: the head of the branch is commit {actual_head}, not {expected}"),
            ));
        }
        Ok(())
    }

    /// Convert into a store [`Precondition`] evaluated under the writer lock, returning
    /// [`Error::PreconditionFailed`] on mismatch.
    pub fn into_guard_precondition(self) -> Result<Option<Precondition>> {
        self.validate()?;
        Ok(self.expected_head.map(|expected| {
            Precondition::new(move |snap| {
                if snap.commit != expected {
                    return Err(Error::PreconditionFailed(format!(
                        "ifHead: the head of the branch is commit {}, not {expected}",
                        snap.commit
                    )));
                }
                Ok(())
            })
        }))
    }

    /// Convert into a store [`Precondition`] evaluated under the writer lock, returning
    /// [`ManagedErrorKind::HeadChanged`] on mismatch.
    pub fn into_managed_precondition(self) -> Result<Option<Precondition>> {
        self.validate()?;
        Ok(self.expected_head.map(|expected| {
            Precondition::new(move |snap| {
                if snap.commit != expected {
                    return Err(ManagedError::error(
                        ManagedErrorKind::HeadChanged,
                        format!(
                            "ifHead: the head of the branch is commit {}, not {expected}",
                            snap.commit
                        ),
                    ));
                }
                Ok(())
            })
        }))
    }
}

/// Shared write-guard contract fields applied to a store [`WriteOptions`].
#[derive(Clone, Debug, Default)]
pub struct WriteGuardContract {
    pub head: HeadPrecondition,
    pub graphs: Option<Arc<GraphAccess>>,
    pub author: Option<Arc<str>>,
    pub message: Option<Arc<str>>,
    pub dry_run: Option<DryRun>,
    pub no_wait: bool,
    pub before_publish: Option<PublishHook>,
}

impl WriteGuardContract {
    /// Apply this contract and `control` to `opts`.
    ///
    /// Existing preconditions, `before_publish` hooks, graph/triple access policies, and
    /// cancellation sources on `opts` are composed conservatively rather than replaced:
    /// - Existing `opts.graphs` and `self.graphs` are intersected through
    ///   [`compose_graph_access`], failing closed if the combination cannot be
    ///   represented.
    /// - Existing `opts.cancel` and `opts.cancellation` are combined with
    ///   `control.cancel` through [`Cancellation`], so triggering either source cancels
    ///   the write.
    /// - When `managed_errors` is true, head mismatches produce
    ///   [`ManagedErrorKind::HeadChanged`] instead of [`Error::PreconditionFailed`].
    pub fn apply_to(
        &self,
        opts: &mut WriteOptions,
        control: &Control,
        managed_errors: bool,
    ) -> Result<()> {
        control.check()?;
        opts.check()?;
        let next_pre = if managed_errors {
            self.head.into_managed_precondition()?
        } else {
            self.head.into_guard_precondition()?
        };
        let composed_graphs = match (&opts.graphs, &self.graphs) {
            (Some(existing), Some(next)) => Some(Arc::new(compose_graph_access(existing, next)?)),
            (Some(existing), None) => Some(existing.clone()),
            (None, Some(next)) => Some(next.clone()),
            (None, None) => None,
        };
        if let Some(next) = next_pre {
            opts.precondition = Some(match opts.precondition.take() {
                Some(prev) => Precondition::new(move |snap| {
                    prev.check(snap)?;
                    next.check(snap)
                }),
                None => next,
            });
        }
        opts.graphs = composed_graphs;
        if let Some(author) = &self.author {
            opts.author = Some(author.clone());
        }
        if let Some(message) = &self.message {
            opts.message = Some(message.clone());
        }
        if let Some(dry_run) = &self.dry_run {
            opts.dry_run = Some(dry_run.clone());
        }
        opts.no_wait |= self.no_wait;
        let new_flag = control.cancel.flag();
        let combined = Cancellation::from_flags(
            opts.cancel
                .iter()
                .cloned()
                .chain(std::iter::once(new_flag.clone())),
        );
        opts.cancellation = Some(match opts.cancellation.take() {
            Some(existing) => existing.combine(&combined),
            None => combined,
        });
        if opts.cancel.is_none() {
            opts.cancel = Some(new_flag);
        }
        opts.deadline = match (opts.deadline, control.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(next) = self.before_publish.clone() {
            opts.before_publish = Some(match opts.before_publish.take() {
                Some(prev) => PublishHook::new(move || {
                    (prev.0)()?;
                    (next.0)()
                }),
                None => next,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
    use crate::access::{GraphRule, Graphs};
    use crate::store::{Store, StoreOptions};
    use crate::task::Cancel;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn head_precondition_validates_required_and_checks_commits() {
        let missing = HeadPrecondition::required(None);
        assert!(matches!(missing.validate(), Err(Error::Invalid(_))));
        assert!(matches!(
            missing.into_guard_precondition(),
            Err(Error::Invalid(_))
        ));

        let opt_none = HeadPrecondition::optional(None);
        assert!(opt_none.check_head(0).is_ok());
        assert!(opt_none.into_guard_precondition().unwrap().is_none());

        let exact = HeadPrecondition::at(3);
        assert!(exact.check_head(3).is_ok());
        assert!(matches!(
            exact.check_head(4),
            Err(Error::PreconditionFailed(_))
        ));
        assert!(matches!(
            exact.check_head_managed(4),
            Err(Error::Managed(m)) if m.kind == ManagedErrorKind::HeadChanged
        ));
    }

    #[test]
    fn guard_precondition_checks_snapshot_and_composes_hooks() {
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        assert_eq!(snap.commit, 0);

        let seen = Arc::new(AtomicUsize::new(0));
        let s1 = seen.clone();
        let s2 = seen.clone();
        let mut opts = WriteOptions {
            precondition: Some(Precondition::new(move |_| {
                s1.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })),
            before_publish: Some(PublishHook::new(move || {
                s2.fetch_add(10, Ordering::SeqCst);
                Ok(())
            })),
            ..Default::default()
        };

        let s3 = seen.clone();
        let contract = WriteGuardContract {
            head: HeadPrecondition::at(0),
            before_publish: Some(PublishHook::new(move || {
                s3.fetch_add(100, Ordering::SeqCst);
                Ok(())
            })),
            ..Default::default()
        };
        contract
            .apply_to(&mut opts, &Control::none(), true)
            .expect("apply contract");

        opts.precondition.as_ref().unwrap().check(&snap).unwrap();
        opts.check_publish().unwrap();
        assert_eq!(seen.load(Ordering::SeqCst), 111);

        let wrong_head = WriteGuardContract {
            head: HeadPrecondition::at(9),
            ..Default::default()
        };
        let mut wrong_opts = WriteOptions::default();
        wrong_head
            .apply_to(&mut wrong_opts, &Control::none(), true)
            .unwrap();
        let err = wrong_opts
            .precondition
            .as_ref()
            .unwrap()
            .check(&snap)
            .unwrap_err();
        assert!(matches!(
            err,
            Error::Managed(m) if m.kind == ManagedErrorKind::HeadChanged
        ));
    }

    #[test]
    fn apply_to_composes_graph_and_triple_policies_conservatively_and_preserves_both_cancel_flags()
    {
        let protection = Arc::new(Protection {
            name: "pii".into(),
            predicates: Some(vec!["http://ex/ssn".into()]),
            classes: None,
            subclasses: false,
            graphs: None,
            pattern: None,
            prefixes: BTreeMap::new(),
            hide_inferences: true,
        });
        let narrower = Arc::new(GraphAccess::with_triples(
            Graphs::Only(GraphRule::new(["http://ex/public/*"], &[])),
            Graphs::Only(GraphRule::new(["http://ex/public/1"], &[])),
            TripleRules {
                rules: vec![Rule {
                    protection,
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller {
                    user: Some("alice".into()),
                    roles: vec![],
                    groups: vec![],
                },
                limits: Limits::default(),
            },
        ));

        // 1. Triggering the original cancellation flag cancels after composition.
        let orig_flag = Arc::new(AtomicBool::new(false));
        let ctrl_cancel = Cancel::new();
        let mut opts = WriteOptions {
            graphs: Some(narrower.clone()),
            cancel: Some(orig_flag.clone()),
            ..Default::default()
        };
        let broader = WriteGuardContract {
            graphs: Some(Arc::new(GraphAccess::all())),
            ..Default::default()
        };
        broader
            .apply_to(&mut opts, &Control::with_cancel(ctrl_cancel.flag()), false)
            .expect("conservative composition");

        // Narrower graph and triple restrictions survive composition with GraphAccess::all().
        let composed = opts.graphs.as_ref().expect("composed graphs");
        assert!(composed.writable_iri("http://ex/public/1"));
        assert!(!composed.writable_iri("http://ex/public/2"));
        assert!(!composed.writable_iri("http://ex/private/1"));
        assert!(composed.triples.is_some());
        assert!(opts.check().is_ok());
        orig_flag.store(true, Ordering::SeqCst);
        assert!(matches!(opts.check(), Err(Error::Cancelled)));

        // 2. Triggering the newly composed control cancellation flag also cancels.
        let orig_flag_2 = Arc::new(AtomicBool::new(false));
        let ctrl_cancel_2 = Cancel::new();
        let mut opts_2 = WriteOptions {
            graphs: Some(narrower),
            cancel: Some(orig_flag_2),
            ..Default::default()
        };
        broader
            .apply_to(
                &mut opts_2,
                &Control::with_cancel(ctrl_cancel_2.flag()),
                false,
            )
            .unwrap();
        assert!(opts_2.check().is_ok());
        ctrl_cancel_2.cancel();
        assert!(matches!(opts_2.check(), Err(Error::Cancelled)));
    }
}
