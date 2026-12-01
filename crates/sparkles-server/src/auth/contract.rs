//! Server authorization bridge for the unified authorized, commit-pinned read/write
//! contract (Wave D item 1; specs C25 §7, C27 §6, C29).
//!
//! Converts an authenticated [`Principal`] into [`sparkles::access::ActiveGrants`] for a
//! dataset, branch, and endpoint, and centralizes the shared publication authority fence
//! check ([`Auth::verify_principal_authority`]) used before commits publish.

use super::{Endpoint, Level, Principal, on_branch};
use sparkles::access::{ActiveGrants, GraphAccess};
use sparkles::managed::{ManagedError, ManagedErrorKind};
use std::sync::Arc;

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
    /// `ds@branch` target. Captures the principal's current graph and triple view and its
    /// observed [`access_epoch`](Self::access_epoch).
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
        let access = self
            .view(&qualified, endpoint)
            .unwrap_or_else(|| Arc::new(GraphAccess::all()));
        Some(ActiveGrants::new(
            self.log_name(),
            access,
            self.access_epoch(),
            preparation_memory_bytes,
        ))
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
    /// before publication and hold the returned guard until publication finishes.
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

    #[test]
    fn principal_active_grants_respects_branch_endpoint_and_graph_restrictions() {
        let grants = Grants {
            restricted: vec![Restricted {
                dataset: "wiki".into(),
                level: Level::Write,
                graphs: Some(vec!["http://ex/public/*".into()]),
                endpoints: Some(vec![Endpoint::Query, Endpoint::Update]),
                lifts: Vec::new(),
                branches: Some(vec!["review".into()]),
                server_models: false,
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
        // Allowed on review branch with graph scope intact.
        let active = principal
            .active_grants(
                "wiki",
                "review",
                Endpoint::Update,
                Level::Write,
                Some(8 << 20),
            )
            .expect("review branch write grants");
        assert_eq!(active.principal.as_deref(), Some("user:alice"));
        assert_eq!(active.preparation_memory_bytes, Some(8 << 20));
        assert!(active.access.writable_iri("http://ex/public/a"));
        assert!(!active.access.writable_iri("http://ex/private/a"));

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
        assert!(
            narrowed
                .active_grants("wiki", "review", Endpoint::Query, Level::Read, None)
                .is_some()
        );
    }

    #[cfg(feature = "auth")]
    #[test]
    fn verify_principal_authority_enforces_epoch_expiry_and_revocation() {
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
        .with_guard(guard.clone(), epoch);
        let hold = auth
            .verify_principal_authority(&ok_principal)
            .expect("stable epoch")
            .expect("hold returned");
        assert_eq!(hold.generation(), epoch);
        drop(hold);

        // Expired credential is refused.
        let expired = ok_principal.clone().with_info(PrincipalInfo {
            expires: Some(1),
            ..Default::default()
        });
        assert_eq!(
            auth.verify_principal_authority(&expired).err(),
            Some(AuthorityFailure::CredentialExpired)
        );

        // Missing/revoked session is refused.
        let revoked = ok_principal.clone().with_info(PrincipalInfo {
            session: Some([7u8; 32]),
            ..Default::default()
        });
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
