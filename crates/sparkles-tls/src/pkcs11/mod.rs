//! Client keys that stay on a PKCS#11 token, such as a CAC, a PIV card or a YubiKey.
//! The token signs the TLS handshake, and its key is never read.
//!
//! The module, such as OpenSC's `opensc-pkcs11.so` or Yubico's `libykcs11.so`, is loaded
//! at run time, so a build needs no PKCS#11 headers or libraries.

#[cfg(all(unix, feature = "pkcs11"))]
mod module;
#[cfg(all(unix, feature = "pkcs11"))]
mod sys;
mod uri;

pub use uri::Uri;

use crate::ClientOptions;
use rustls::sign::CertifiedKey;
use std::io;

/// Whether this build can use PKCS#11 keys.
pub const SUPPORTED: bool = cfg!(all(unix, feature = "pkcs11"));

#[cfg(all(unix, feature = "pkcs11"))]
pub(crate) fn load(options: &ClientOptions) -> io::Result<CertifiedKey> {
    use crate::client::invalid;
    let uri: Uri = match &options.pkcs11_uri {
        Some(uri) => uri
            .parse()
            .map_err(|e| invalid(format!("invalid PKCS#11 URI: {e}")))?,
        None => Uri::default(),
    };
    if let (Some(explicit), Some(path)) = (&options.pkcs11_module, &uri.module_path)
        && explicit != path
    {
        return Err(invalid(
            "the PKCS#11 module conflicts with the URI module-path".into(),
        ));
    }
    let module = options
        .pkcs11_module
        .as_ref()
        .or(uri.module_path.as_ref())
        .ok_or_else(|| {
            invalid(
                "a PKCS#11 key needs its module: give --tls-pkcs11-module, \
                 SPARKLES_TLS_PKCS11_MODULE or a module-path in the URI"
                    .into(),
            )
        })?;
    let pin = match &options.pin {
        Some(pin) => Some(pin.clone()),
        None => uri.pin()?,
    };
    module::open(module, &uri, pin, options.prompt)
}

#[cfg(not(all(unix, feature = "pkcs11")))]
pub(crate) fn load(_: &ClientOptions) -> io::Result<CertifiedKey> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this build has no PKCS#11 support",
    ))
}
