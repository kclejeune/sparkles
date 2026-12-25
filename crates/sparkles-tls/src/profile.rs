//! The cryptography a TLS endpoint offers: protocol versions, key exchange groups,
//! cipher suites and certificate signatures, chosen together by one name.
//!
//! What can be offered is what rustls and aws-lc-rs implement: the hybrids
//! X25519MLKEM768 and SecP256r1MLKEM768, ML-KEM-768 and ML-KEM-1024 alone (FIPS 203),
//! and ML-DSA certificates (FIPS 204). Neither has SecP384r1MLKEM1024 or SLH-DSA
//! (FIPS 205).

use rustls::SignatureScheme;
use rustls::SupportedProtocolVersion;
use rustls::crypto::aws_lc_rs::{ALL_KX_GROUPS, cipher_suite, default_provider, kx_group};
use rustls::crypto::{CryptoProvider, SupportedKxGroup, WebPkiSupportedAlgorithms};
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, LazyLock};

static TLS13_ONLY: &[&SupportedProtocolVersion] = &[&rustls::version::TLS13];

/// A named set of TLS parameters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Profile {
    /// TLS 1.3 with a hybrid or ML-KEM-1024 key exchange, and P-384 for a peer without
    /// post-quantum support
    #[default]
    Hybrid,
    /// [`Profile::Hybrid`] without the classical fallback
    HybridOnly,
    /// TLS 1.3 with ML-KEM-1024 or ML-KEM-768 alone
    PostQuantum,
    /// the CNSA 2.0 suite: ML-KEM-1024, and ML-DSA-87 certificates on both sides
    Cnsa2,
    /// TLS 1.3 with elliptic-curve key exchange only
    Classical,
    /// TLS 1.2 and 1.3 with every group and suite of the library, for old peers
    Legacy,
}

impl Profile {
    pub const ALL: [Profile; 6] = [
        Profile::Hybrid,
        Profile::HybridOnly,
        Profile::PostQuantum,
        Profile::Cnsa2,
        Profile::Classical,
        Profile::Legacy,
    ];

    pub const NAMES: [&'static str; 6] = [
        "hybrid",
        "hybrid-only",
        "post-quantum",
        "cnsa2",
        "classical",
        "legacy",
    ];

    pub fn as_str(self) -> &'static str {
        Self::NAMES[self as usize]
    }

    /// Key exchange groups, the most preferred first.
    pub fn groups(self) -> Vec<&'static dyn SupportedKxGroup> {
        match self {
            Profile::Hybrid => vec![
                kx_group::X25519MLKEM768,
                kx_group::SECP256R1MLKEM768,
                kx_group::MLKEM1024,
                kx_group::SECP384R1,
            ],
            Profile::HybridOnly => vec![
                kx_group::X25519MLKEM768,
                kx_group::SECP256R1MLKEM768,
                kx_group::MLKEM1024,
            ],
            Profile::PostQuantum => vec![kx_group::MLKEM1024, kx_group::MLKEM768],
            Profile::Cnsa2 => vec![kx_group::MLKEM1024],
            Profile::Classical => vec![kx_group::SECP384R1, kx_group::X25519, kx_group::SECP256R1],
            Profile::Legacy => ALL_KX_GROUPS.to_vec(),
        }
    }

    pub fn versions(self) -> &'static [&'static SupportedProtocolVersion] {
        match self {
            Profile::Legacy => rustls::ALL_VERSIONS,
            _ => TLS13_ONLY,
        }
    }

    /// Whether the profile refuses TLS 1.2.
    pub fn tls13_only(self) -> bool {
        self != Profile::Legacy
    }

    /// The signature a certificate must use, when the profile fixes one.
    pub fn required_signature(self) -> Option<SignatureScheme> {
        (self == Profile::Cnsa2).then_some(SignatureScheme::ML_DSA_87)
    }

    pub fn provider(self) -> Arc<CryptoProvider> {
        let mut p = default_provider();
        p.kx_groups = self.groups();
        if self.tls13_only() {
            p.cipher_suites = vec![cipher_suite::TLS13_AES_256_GCM_SHA384];
        }
        if let Some(scheme) = self.required_signature() {
            debug_assert_eq!(scheme, SignatureScheme::ML_DSA_87);
            p.signature_verification_algorithms = *ML_DSA_87;
        }
        Arc::new(p)
    }
}

/// The library's verification algorithms cut down to ML-DSA-87. rustls wants them in
/// `'static` slices, so they are leaked, once.
static ML_DSA_87: LazyLock<WebPkiSupportedAlgorithms> = LazyLock::new(|| {
    let all = default_provider().signature_verification_algorithms.mapping;
    let kept: Vec<_> = all
        .iter()
        .filter(|(s, _)| *s == SignatureScheme::ML_DSA_87)
        .copied()
        .collect();
    let mapping: &'static [_] = Box::leak(kept.into_boxed_slice());
    WebPkiSupportedAlgorithms {
        all: mapping.first().map_or(&[], |(_, algs)| algs),
        mapping,
    }
});

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Profile {
    type Err = String;

    fn from_str(s: &str) -> Result<Profile, String> {
        Profile::ALL
            .into_iter()
            .find(|p| p.as_str() == s)
            .ok_or_else(|| format!("'{s}' is not one of {}", Profile::NAMES.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{CipherSuite, NamedGroup, ProtocolVersion};

    fn groups(p: Profile) -> Vec<NamedGroup> {
        p.provider().kx_groups.iter().map(|g| g.name()).collect()
    }

    #[test]
    fn names_round_trip() {
        for p in Profile::ALL {
            assert_eq!(p.as_str().parse(), Ok(p));
        }
        assert!("tls12".parse::<Profile>().is_err());
        assert_eq!(Profile::default().as_str(), "hybrid");
    }

    #[test]
    fn only_legacy_offers_tls12_or_aes128() {
        for p in Profile::ALL {
            let suites: Vec<_> = p
                .provider()
                .cipher_suites
                .iter()
                .map(|s| s.suite())
                .collect();
            let versions: Vec<_> = p.versions().iter().map(|v| v.version).collect();
            if p == Profile::Legacy {
                assert!(versions.contains(&ProtocolVersion::TLSv1_2));
                continue;
            }
            assert_eq!(suites, [CipherSuite::TLS13_AES_256_GCM_SHA384], "{p}");
            assert_eq!(versions, [ProtocolVersion::TLSv1_3], "{p}");
        }
    }

    #[test]
    fn groups_of_each_profile() {
        use NamedGroup::*;
        assert_eq!(
            groups(Profile::Hybrid),
            [X25519MLKEM768, secp256r1MLKEM768, MLKEM1024, secp384r1]
        );
        assert_eq!(
            groups(Profile::HybridOnly),
            [X25519MLKEM768, secp256r1MLKEM768, MLKEM1024]
        );
        assert_eq!(groups(Profile::PostQuantum), [MLKEM1024, MLKEM768]);
        assert_eq!(groups(Profile::Cnsa2), [MLKEM1024]);
        assert_eq!(groups(Profile::Classical), [secp384r1, X25519, secp256r1]);
    }

    #[test]
    fn cnsa2_verifies_ml_dsa_87_alone() {
        let a = Profile::Cnsa2.provider().signature_verification_algorithms;
        assert_eq!(a.supported_schemes(), [SignatureScheme::ML_DSA_87]);
        assert_eq!(a.all.len(), 1);
        let hybrid = Profile::Hybrid.provider().signature_verification_algorithms;
        for s in [
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ML_DSA_65,
            SignatureScheme::ML_DSA_87,
        ] {
            assert!(hybrid.supported_schemes().contains(&s));
        }
    }
}
