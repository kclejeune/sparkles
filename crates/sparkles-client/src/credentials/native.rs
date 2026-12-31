//! Only a known absence permits plaintext storage. Never classify by error text.
use super::{Error, Result};

pub(super) enum Operation<'a> {
    Put(&'a str),
    Get,
    Delete,
}

pub(super) trait Provider {
    /// None means unavailable. A missing record fails Get but confirms Delete,
    /// since a crash may have interrupted journal retirement after deletion.
    fn access(&self, account: &str, op: Operation<'_>) -> Result<Option<String>>;
}

pub(super) struct Native;

fn denied() -> Error {
    Error::config("keychain locked, access denied or login missing")
}

impl Provider for Native {
    #[cfg(all(feature = "native-credentials", target_os = "linux"))]
    fn access(&self, account: &str, op: Operation<'_>) -> Result<Option<String>> {
        use secret_service::{EncryptionType, Error as ServiceError, blocking::SecretService};
        let service = match SecretService::connect(EncryptionType::Dh) {
            Ok(s) => s,
            Err(ServiceError::Unavailable) => return Ok(None),
            // Current zbus attaches the attempted address to connection failures.
            // A missing session socket is normal on headless hosts.
            Err(ServiceError::Zbus(zbus::Error::Connection(e, _)))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(ServiceError::Zbus(zbus::Error::MethodError(name, ..)))
                if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" =>
            {
                return Ok(None);
            }
            Err(_) => return Err(denied()),
        };
        let collection = service.get_default_collection().map_err(|_| denied())?;
        collection.ensure_unlocked().map_err(|_| denied())?;
        let attrs = std::collections::HashMap::from([
            ("service", "io.github.kclejeune.sparkles"),
            ("account", account),
        ]);
        if let Operation::Put(token) = op {
            collection
                .create_item(
                    "Sparkles login",
                    attrs,
                    token.as_bytes(),
                    false,
                    "text/plain",
                )
                .map_err(|_| denied())?;
            return Ok(Some(String::new()));
        }
        let items = collection.search_items(attrs).map_err(|_| denied())?;
        if items.is_empty() && matches!(op, Operation::Delete) {
            return Ok(Some(String::new()));
        }
        let [item] = items.as_slice() else {
            return Err(denied());
        };
        item.ensure_unlocked().map_err(|_| denied())?;
        if matches!(op, Operation::Delete) {
            item.delete().map_err(|_| denied())?;
            return Ok(Some(String::new()));
        }
        Ok(Some(
            String::from_utf8(item.get_secret().map_err(|_| denied())?).map_err(|_| denied())?,
        ))
    }

    #[cfg(all(feature = "native-credentials", any(target_os = "macos", windows)))]
    fn access(&self, account: &str, op: Operation<'_>) -> Result<Option<String>> {
        let entry =
            keyring::Entry::new("io.github.kclejeune.sparkles", account).map_err(|_| denied())?;
        match op {
            Operation::Put(token) => match entry.set_password(token) {
                // Credential Manager maps only ERROR_NO_SUCH_LOGON_SESSION
                // to this variant. macOS uses it for several distinct errors.
                #[cfg(windows)]
                Err(keyring::Error::NoStorageAccess(_)) => return Ok(None),
                #[cfg(target_os = "macos")]
                Err(keyring::Error::NoStorageAccess(error))
                    if error
                        .downcast_ref::<security_framework::base::Error>()
                        .is_some_and(|e| matches!(e.code(), -25291 | -25294)) =>
                {
                    return Ok(None);
                }
                result => result,
            },
            Operation::Get => return entry.get_password().map(Some).map_err(|_| denied()),
            Operation::Delete => match entry.delete_credential() {
                Err(keyring::Error::NoEntry) => Ok(()),
                result => result,
            },
        }
        .map_err(|_| denied())?;
        Ok(Some(String::new()))
    }

    #[cfg(not(all(
        feature = "native-credentials",
        any(target_os = "linux", target_os = "macos", windows)
    )))]
    fn access(&self, _: &str, op: Operation<'_>) -> Result<Option<String>> {
        if let Operation::Put(token) = op {
            let _ = token;
            Ok(None)
        } else {
            Err(denied())
        }
    }
}
