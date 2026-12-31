//! The TLS options of connections to a Sparkles server, shared by every command.

use clap::builder::TypedValueParser;
use sparkles_tls::client::Zeroizing;
use sparkles_tls::{ClientOptions, Profile};
use std::path::PathBuf;

/// The flags of a client's own certificate, which `serve` does not read.
pub(super) const IDENTITY_FLAGS: &[&str] = &["tls_identity", "tls_pkcs11_module", "tls_pkcs11_uri"];
pub(super) const PROFILE_FLAG: &str = "tls_profile";

#[derive(clap::Args)]
#[group(skip)]
pub(crate) struct TlsArgs {
    /// Versions and key exchange of TLS. All but `legacy` use TLS 1.3 with AES-256-GCM:
    /// `hybrid` prefers post-quantum hybrids and falls back to P-384, `hybrid-only` has
    /// no fallback, `post-quantum` uses ML-KEM alone, `cnsa2` uses ML-KEM-1024 with
    /// ML-DSA-87 certificates, `classical` uses elliptic curves. `legacy` adds TLS 1.2
    #[arg(long, global = true, env = "SPARKLES_TLS_PROFILE", value_name = "PROFILE",
        default_value_t, value_parser = profile_parser())]
    tls_profile: Profile,
    /// PEM file with a client certificate and its private key, for a server that asks
    /// for one
    #[arg(long, global = true, env = "SPARKLES_TLS_IDENTITY", value_name = "FILE",
        conflicts_with_all = ["tls_pkcs11_module", "tls_pkcs11_uri"])]
    tls_identity: Option<PathBuf>,
    /// PKCS#11 module that holds the client certificate's key, such as
    /// /usr/lib/opensc-pkcs11.so. The PIN is asked for, or read from
    /// SPARKLES_TLS_PKCS11_PIN
    #[arg(
        long,
        global = true,
        env = "SPARKLES_TLS_PKCS11_MODULE",
        value_name = "FILE"
    )]
    tls_pkcs11_module: Option<PathBuf>,
    /// RFC 7512 URI of the token and certificate, such as `pkcs11:token=NAME;id=%01`.
    /// It can be left out when there is one of each
    #[arg(
        long,
        global = true,
        env = "SPARKLES_TLS_PKCS11_URI",
        value_name = "URI",
        hide_env_values = true
    )]
    tls_pkcs11_uri: Option<String>,
}

fn profile_parser() -> impl TypedValueParser<Value = Profile> {
    clap::builder::PossibleValuesParser::new(Profile::NAMES).try_map(|s| s.parse::<Profile>())
}

impl TlsArgs {
    /// Use these options for the process. Nothing is read until a command connects.
    pub(crate) fn install(&mut self, non_interactive: bool, saved: Option<&clap::ArgMatches>) {
        let explicit = |id| {
            saved.is_none_or(|m| m.value_source(id) == Some(clap::parser::ValueSource::CommandLine))
        };
        let pin = std::env::var("SPARKLES_TLS_PKCS11_PIN")
            .ok()
            .filter(|p| !p.is_empty())
            .map(Zeroizing::new);
        sparkles_tls::client::set_ambient(ClientOptions {
            profile: self.tls_profile,
            identity: self
                .tls_identity
                .clone()
                .filter(|_| explicit("tls_identity")),
            pkcs11_module: self
                .tls_pkcs11_module
                .clone()
                .filter(|_| explicit("tls_pkcs11_module")),
            pkcs11_uri: self
                .tls_pkcs11_uri
                .take()
                .filter(|_| explicit("tls_pkcs11_uri")),
            pin: pin.filter(|_| saved.is_none()),
            prompt: (!non_interactive).then_some(prompt),
            ..Default::default()
        });
    }
}

#[cfg(feature = "auth")]
fn prompt(token: &str) -> std::io::Result<Zeroizing<String>> {
    rpassword::prompt_password(format!("PIN of {token}: ")).map(Zeroizing::new)
}

#[cfg(not(feature = "auth"))]
fn prompt(_: &str) -> std::io::Result<Zeroizing<String>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "this build cannot ask for a PIN: set SPARKLES_TLS_PKCS11_PIN",
    ))
}
