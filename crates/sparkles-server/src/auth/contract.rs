//! Server authorization bridge for the unified authorized, commit-pinned read/write
//! contract (Wave D item 1; specs C25 §7, C27 §6, C29).
//!
//! Converts an authenticated [`Principal`] into [`sparkles::access::ActiveGrants`] bound
//! to an explicit operation kind (`ReadOnly` vs `ReadWrite`) and resolved
//! `(dataset_id, branch_id)` target identity, and centralizes the shared publication and
//! read authority fence check ([`Auth::verify_principal_authority`]).

use super::{Endpoint, Level, Principal, on_branch};
use sparkles::access::{ActiveGrants, GraphAccess, Graphs};
use sparkles::managed::{ManagedError, ManagedErrorKind};
use std::sync::Arc;
use uuid::Uuid;

/// Why a principal's authority failed verification at read or publication time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorityFailure {
    /// The principal recorded an odd (in-flight) authority epoch.
    UnstableEpoch(u64),
    /// A policy or rights update advanced the authority generation after authentication.
    EpochChanged { expected: u64, current: u64 },
    /// The principal's session or token expired before the check completed.
    CredentialExpired,
    /// The principal's session or token was revoked or evicted before publication.
    CredentialRevoked,
}

impl AuthorityFailure {
    /// Convert into the uniform `authority-changed` managed error returned to callers,
    /// without disclosing internal policy revision numbers or credential state.
    pub fn into_managed_error(self) -> sparkles::Error {
        ManagedError::error(
            ManagedErrorKind::AuthorityChanged,
            "authorization changed before the operation completed; nothing was written",
        )
    }
}

impl Principal {
    /// Build [`ActiveGrants`] for `ds` on `branch` through `endpoint` requiring at least
    /// `min_level`.
    ///
    /// Returns `None` when this principal does not hold `min_level` on the qualified
    /// `ds@branch` target. Read-level calls (`min_level < Level::Write`) always produce
    /// [`sparkles::access::GrantOperation::ReadOnly`] with an empty write graph set, even
    /// when `Principal::view` returns `None` for an all-graphs reader.
    pub fn active_grants(
        &self,
        ds: &str,
        branch: &str,
        endpoint: Endpoint,
        min_level: Level,
        preparation_memory_bytes: Option<u64>,
    ) -> Option<ActiveGrants> {
        let qualified = on_branch(ds, branch);
        if !self.can_at(&qualified, endpoint, min_level) {
            return None;
        }
        let raw = self.view(&qualified, endpoint);
        if min_level >= Level::Write {
            let access = raw.unwrap_or_else(|| Arc::new(GraphAccess::all()));
            Some(ActiveGrants::read_write(
                self.log_name(),
                access,
                self.access_epoch(),
                preparation_memory_bytes,
            ))
        } else {
            let access = match raw {
                Some(v) => v,
                None => Arc::new(GraphAccess::graphs(Graphs::All, Graphs::none())),
            };
            Some(ActiveGrants::read_only(
                self.log_name(),
                access,
                self.access_epoch(),
                preparation_memory_bytes,
            ))
        }
    }

    /// [`active_grants`](Self::active_grants) bound to the exact resolved
    /// `(dataset_id, branch_id)` identity so the resulting grants cannot be replayed
    /// against another dataset or branch sharing the same name.
    #[allow(clippy::too_many_arguments)]
    pub fn active_grants_for_target(
        &self,
        ds: &str,
        branch: &str,
        dataset_id: Uuid,
        branch_id: Uuid,
        endpoint: Endpoint,
        min_level: Level,
        preparation_memory_bytes: Option<u64>,
    ) -> Option<ActiveGrants> {
        self.active_grants(ds, branch, endpoint, min_level, preparation_memory_bytes)
            .map(|grants| grants.bound_to(dataset_id, branch_id))
    }
}

#[cfg(feature = "auth")]
impl super::Auth {
    /// Acquire the shared [`sparkles::access::authority::AuthorityHold`] fence and verify
    /// that `principal`'s authority generation, credential expiry, and credential liveness
    /// all still hold.
    ///
    /// Returns `Ok(None)` when `principal` has no recorded `access_epoch` (for example a
    /// local principal without auth fencing). Call under the dataset writer lock right
    /// before publication, or around authenticated read preparation and result
    /// publication.
    pub fn verify_principal_authority(
        &self,
        principal: &Principal,
    ) -> std::result::Result<Option<sparkles::access::authority::AuthorityHold>, AuthorityFailure>
    {
        let Some(epoch) = principal.access_epoch() else {
            return Ok(None);
        };
        if epoch % 2 != 0 {
            return Err(AuthorityFailure::UnstableEpoch(epoch));
        }
        let hold = self.authority_registry().begin_hold();
        if hold.generation() != epoch {
            return Err(AuthorityFailure::EpochChanged {
                expected: epoch,
                current: hold.generation(),
            });
        }
        if self.credential_expired(principal) {
            return Err(AuthorityFailure::CredentialExpired);
        }
        if !self.credential_live(principal) {
            return Err(AuthorityFailure::CredentialRevoked);
        }
        Ok(Some(hold))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Access, Grants, Kind, Restricted, Scheme, Scope};
    use sparkles::access::GrantOperation;

    #[test]
    fn read_only_all_graphs_caller_never_receives_writable_grants() {
        let grants = Grants {
            datasets: vec![("wiki".into(), Level::Read)],
            ..Default::default()
        };
        let reader = Principal::new(Kind::User, "reader", Scheme::Basic, Access::of(grants));
        // Existing Principal::view returns None for an all-graphs reader.
        assert!(reader.view("wiki@main", Endpoint::Query).is_none());

        let active = reader
            .active_grants("wiki", "main", Endpoint::Query, Level::Read, Some(4 << 20))
            .expect("read grants");
        assert_eq!(active.operation, GrantOperation::ReadOnly);
        assert!(active.access.reads_all());
        assert_eq!(active.access.write, Graphs::none());
        assert!(!active.access.writable_iri("http://ex/any"));
        assert!(matches!(
            active.check_write_operation(),
            Err(sparkles::Error::NotPermitted(_))
        ));
        assert!(
            reader
                .active_grants("wiki", "main", Endpoint::Update, Level::Write, None)
                .is_none()
        );
    }

    #[test]
    fn principal_active_grants_respects_branch_endpoint_graph_and_target_identity() {
        let grants = Grants {
            restricted: vec![Restricted {
                dataset: "wiki".into(),
                level: Level::Write,
                graphs: Some(vec!["http://ex/public/*".into()]),
                endpoints: Some(vec![Endpoint::Query, Endpoint::Update]),
                lifts: Vec::new(),
                branches: Some(vec!["review".into()]),
                server_models: false,
                views: Vec::new(),
            }],
            ..Default::default()
        };
        let principal = Principal::new(Kind::User, "alice", Scheme::Basic, Access::of(grants));

        // Denied on main branch.
        assert!(
            principal
                .active_grants("wiki", "main", Endpoint::Query, Level::Read, None)
                .is_none()
        );
        // Denied on ungranted endpoint.
        assert!(
            principal
                .active_grants("wiki", "review", Endpoint::GspR, Level::Read, None)
                .is_none()
        );
        // Allowed on review branch with graph scope and resolved target UUIDs bound.
        let ds_a = Uuid::new_v4();
        let br_a = Uuid::new_v4();
        let ds_b = Uuid::new_v4();
        let br_b = Uuid::new_v4();
        let active = principal
            .active_grants_for_target(
                "wiki",
                "review",
                ds_a,
                br_a,
                Endpoint::Update,
                Level::Write,
                Some(8 << 20),
            )
            .expect("review branch write grants");
        assert_eq!(active.principal.as_deref(), Some("user:alice"));
        assert_eq!(active.operation, GrantOperation::ReadWrite);
        assert_eq!(active.preparation_memory_bytes, Some(8 << 20));
        assert!(active.access.writable_iri("http://ex/public/a"));
        assert!(!active.access.writable_iri("http://ex/private/a"));
        assert!(active.check_target(ds_a, br_a).is_ok());
        // Cannot reuse grants on a second dataset with an identically named "review" branch.
        assert!(matches!(
            active.check_target(ds_b, br_b),
            Err(sparkles::Error::NotPermitted(_))
        ));

        // Scoped token narrows level to read-only.
        let narrowed = Principal::new(
            Kind::Token,
            "tok_1",
            Scheme::Bearer,
            Access {
                grants: principal.access.grants.clone(),
                scopes: vec![Scope {
                    datasets: [("wiki".into(), Level::Read)].into_iter().collect(),
                    server: Vec::new(),
                }],
            },
        );
        assert!(
            narrowed
                .active_grants("wiki", "review", Endpoint::Update, Level::Write, None)
                .is_none()
        );
        let ro = narrowed
            .active_grants("wiki", "review", Endpoint::Query, Level::Read, None)
            .expect("read grants");
        assert_eq!(ro.operation, GrantOperation::ReadOnly);
        assert_eq!(ro.access.write, Graphs::none());
    }

    #[cfg(feature = "auth")]
    #[test]
    fn verify_principal_authority_enforces_epoch_expiry_and_revocation_without_epoch_bump() {
        use crate::auth::PrincipalInfo;
        use crate::auth::config::FileConfig;

        let dir = tempfile::tempdir().unwrap();
        let cfg: FileConfig = toml::from_str("version = 1").unwrap();
        let auth = crate::auth::Auth::from_config(&cfg, dir.path()).unwrap();
        let epoch = auth.epoch();
        let guard = Arc::new(crate::graphrag::guard::Guard::default());

        let ok_principal = Principal::new(
            Kind::User,
            "alice",
            Scheme::Basic,
            Access::of(Grants::default()),
        )
        .with_guard(guard, epoch);
        let hold = auth
            .verify_principal_authority(&ok_principal)
            .expect("stable epoch")
            .expect("hold returned");
        assert_eq!(hold.generation(), epoch);
        drop(hold);

        // Expired credential is refused even with unchanged epoch.
        let expired = ok_principal.clone().with_info(PrincipalInfo {
            expires: Some(1),
            ..Default::default()
        });
        assert_eq!(auth.epoch(), epoch);
        assert_eq!(
            auth.verify_principal_authority(&expired).err(),
            Some(AuthorityFailure::CredentialExpired)
        );

        // Missing/revoked session is refused WITHOUT advancing the authority epoch.
        let revoked = ok_principal.clone().with_info(PrincipalInfo {
            session: Some([7u8; 32]),
            ..Default::default()
        });
        assert_eq!(auth.epoch(), epoch);
        assert_eq!(
            auth.verify_principal_authority(&revoked).err(),
            Some(AuthorityFailure::CredentialRevoked)
        );

        // Advancing the authority registry invalidates the prior epoch.
        drop(auth.authority_registry().begin_update());
        assert_eq!(
            auth.verify_principal_authority(&ok_principal).err(),
            Some(AuthorityFailure::EpochChanged {
                expected: epoch,
                current: epoch + 2,
            })
        );
        let managed = AuthorityFailure::CredentialRevoked.into_managed_error();
        assert!(matches!(
            managed,
            sparkles::Error::Managed(m) if m.kind == ManagedErrorKind::AuthorityChanged
        ));
    }
}
