//! Client certificates as principals (`[tls]` in the auth configuration): which name of
//! a verified certificate is the principal's, and what the certificate must assert.

use super::config::TlsCfg;
use anyhow::{Result, bail};
use sparkles_tls::client_auth::VerifiedCert;
use sparkles_tls::x509::{self, Selector};
use std::collections::HashMap;

/// The resolved `[tls]` table.
#[derive(Clone, Debug)]
pub struct CertPolicy {
    /// the names tried in order; the first the certificate has is the principal's
    pub principal: Vec<Selector>,
    /// object identifiers of the extended key usages that must all be listed
    pub required_ekus: Vec<String>,
    /// object identifiers of certificate policies, one of which must be asserted
    pub required_policies: Vec<String>,
    /// the configured user whose grants each named certificate has
    pub users: HashMap<String, String>,
}

impl CertPolicy {
    pub fn from_config(c: &TlsCfg) -> Result<CertPolicy> {
        if c.principal.is_empty() {
            bail!("tls.principal names no part of the certificate");
        }
        let mut principal = Vec::new();
        for s in &c.principal {
            let s: Selector = s
                .parse()
                .map_err(|e| anyhow::anyhow!("tls.principal: {e}"))?;
            if principal.contains(&s) {
                bail!("tls.principal: '{s}' is listed twice");
            }
            principal.push(s);
        }
        let mut required_ekus = vec![x509::CLIENT_AUTH.to_string()];
        for e in &c.required_ekus {
            let Some(oid) = x509::extended_key_usage(e) else {
                bail!(
                    "tls.required_ekus: '{e}' is neither an object identifier nor one of \
                     client-auth, smartcard-logon, pkinit-client-auth, piv-card-auth"
                );
            };
            required_ekus.push(oid);
        }
        for p in &c.required_policies {
            if !x509::is_oid(p) {
                bail!("tls.required_policies: '{p}' is not an object identifier");
            }
        }
        let mut users = HashMap::new();
        for u in &c.client_users {
            if users.insert(u.name.clone(), u.user.clone()).is_some() {
                bail!("tls.client_users: '{}' is listed twice", u.name);
            }
        }
        Ok(CertPolicy {
            principal,
            required_ekus,
            required_policies: c.required_policies.clone(),
            users,
        })
    }

    /// The principal that `cert` names, or why it names none.
    pub fn name(&self, cert: &VerifiedCert) -> Result<String> {
        for eku in &self.required_ekus {
            if !cert.cert.has_extended_key_usage(eku) {
                bail!("it lacks the extended key usage {eku}");
            }
        }
        if !self.required_policies.is_empty()
            && !cert
                .cert
                .asserts_policy(&cert.presented, &self.required_policies)
        {
            bail!("it asserts none of the required certificate policies");
        }
        Ok(cert.cert.identity(&self.principal)?.1)
    }
}
