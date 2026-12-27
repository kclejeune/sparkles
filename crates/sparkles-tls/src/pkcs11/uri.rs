//! PKCS#11 URIs (RFC 7512), which name a token and the key pair on it.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::str::FromStr;
use zeroize::Zeroizing;

/// A parsed `pkcs11:` URI. An attribute that is `None` matches everything.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Uri {
    pub token: Option<String>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub slot_id: Option<u64>,
    pub(super) private: bool,
    /// The certificate label, or the private key label for `type=private`.
    pub object: Option<String>,
    /// the identifier the certificate shares with its key (`CKA_ID`)
    pub id: Option<Vec<u8>>,
    pub module_path: Option<PathBuf>,
    pin_value: Option<Zeroizing<String>>,
    pin_source: Option<PathBuf>,
}

/// Says whether the URI holds a PIN, and not which.
impl fmt::Debug for Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Uri")
            .field("token", &self.token)
            .field("manufacturer", &self.manufacturer)
            .field("model", &self.model)
            .field("serial", &self.serial)
            .field("slot_id", &self.slot_id)
            .field("private", &self.private)
            .field("object", &self.object)
            .field("id", &self.id)
            .field("module_path", &self.module_path)
            .field("pin_value", &self.pin_value.as_ref().map(|_| "[redacted]"))
            .field("pin_source", &self.pin_source)
            .finish()
    }
}

impl Uri {
    /// The PIN the URI gives, itself or in the file its `pin-source` names.
    pub fn pin(&self) -> io::Result<Option<Zeroizing<String>>> {
        if self.pin_value.is_some() {
            return Ok(self.pin_value.clone());
        }
        let Some(path) = &self.pin_source else {
            return Ok(None);
        };
        let bytes = std::fs::read(path).map(Zeroizing::new).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("reading the PIN of {}: {e}", path.display()),
            )
        })?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the PIN is not UTF-8"))?;
        let pin = text.trim_end_matches(['\r', '\n']);
        Ok(Some(Zeroizing::new(pin.to_string())))
    }
}

/// Errors name the attribute and never repeat its value, which can be a PIN.
impl FromStr for Uri {
    type Err = String;

    fn from_str(s: &str) -> Result<Uri, String> {
        let rest = s
            .get(..7)
            .filter(|p| p.eq_ignore_ascii_case("pkcs11:"))
            .map(|_| &s[7..])
            .ok_or("it does not start with pkcs11:")?;
        if rest.contains('#') {
            return Err("it has a fragment".into());
        }
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let mut uri = Uri::default();
        let mut kind = None;
        for part in path.split(';').filter(|p| !p.is_empty()) {
            let (name, value) = attribute(part)?;
            let twice = match name {
                "token" => set(&mut uri.token, text(name, &value)?),
                "manufacturer" => set(&mut uri.manufacturer, text(name, &value)?),
                "model" => set(&mut uri.model, text(name, &value)?),
                "serial" => set(&mut uri.serial, text(name, &value)?),
                "object" => set(&mut uri.object, text(name, &value)?),
                "id" => set(&mut uri.id, value.to_vec()),
                "slot-id" => {
                    let id = text(name, &value)?;
                    if !id.bytes().all(|b| b.is_ascii_digit()) {
                        return Err("its slot-id is not a number".into());
                    }
                    let id = id.parse().map_err(|_| "its slot-id is not a number")?;
                    set(&mut uri.slot_id, id)
                }
                // the certificate and its private key are used together
                "type" => match &value[..] {
                    b"cert" => set(&mut kind, false),
                    b"private" => set(&mut kind, true),
                    _ => return Err("its type is neither cert nor private".into()),
                },
                _ => return Err(format!("the attribute {name:?} is not supported")),
            };
            if twice {
                return Err(format!("it has more than one {name}"));
            }
        }
        uri.private = kind.unwrap_or(false);
        for part in query.split('&').filter(|p| !p.is_empty()) {
            let (name, value) = attribute(part)?;
            let twice = match name {
                "module-path" => {
                    let path = PathBuf::from(text(name, &value)?);
                    if !path.is_absolute() {
                        return Err("its module-path is not absolute".into());
                    }
                    set(&mut uri.module_path, path)
                }
                "pin-value" => set(&mut uri.pin_value, Zeroizing::new(text(name, &value)?)),
                "pin-source" => {
                    let source = text(name, &value)?;
                    let path = source
                        .strip_prefix("file://")
                        .unwrap_or(source.strip_prefix("file:").unwrap_or(&source));
                    if !path.starts_with('/') {
                        return Err("its pin-source is not an absolute path of a file".into());
                    }
                    set(&mut uri.pin_source, PathBuf::from(path))
                }
                _ => return Err(format!("the attribute {name:?} is not supported")),
            };
            if twice {
                return Err(format!("it has more than one {name}"));
            }
        }
        if uri.pin_value.is_some() && uri.pin_source.is_some() {
            return Err("it has both a pin-value and a pin-source".into());
        }
        Ok(uri)
    }
}

/// Fill `slot`, and say whether it was full.
fn set<T>(slot: &mut Option<T>, value: T) -> bool {
    slot.replace(value).is_some()
}

fn attribute(part: &str) -> Result<(&str, Zeroizing<Vec<u8>>), String> {
    let (name, value) = part
        .split_once('=')
        .ok_or("it has an attribute without a value")?;
    let bad = || format!("its {name} has an invalid percent escape");
    let mut out = Zeroizing::new(Vec::with_capacity(value.len()));
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let mut digit = || {
            bytes
                .next()
                .and_then(|h| char::from(h).to_digit(16))
                .ok_or_else(bad)
        };
        let byte = digit()? << 4 | digit()?;
        out.push(byte as u8);
    }
    Ok((name, out))
}

fn text(name: &str, value: &[u8]) -> Result<String, String> {
    std::str::from_utf8(value)
        .map(str::to_string)
        .map_err(|_| format!("its {name} is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Uri {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn refuse(s: &str) -> String {
        s.parse::<Uri>().expect_err(s)
    }

    #[test]
    fn reads_the_attributes() {
        let u = parse(
            "pkcs11:token=YubiKey%20PIV%20%2312345;manufacturer=Yubico%20%28www.yubico.com%29;\
             model=YubiKey%20YK5;serial=12345;slot-id=3;id=%01%aF;\
             object=X.509%20Certificate%20for%20PIV%20Authentication;type=private\
             ?module-path=/usr/lib/libykcs11.so&pin-value=12%3b456",
        );
        assert_eq!(u.token.as_deref(), Some("YubiKey PIV #12345"));
        assert_eq!(u.manufacturer.as_deref(), Some("Yubico (www.yubico.com)"));
        assert_eq!(u.model.as_deref(), Some("YubiKey YK5"));
        assert_eq!(u.serial.as_deref(), Some("12345"));
        assert_eq!(u.slot_id, Some(3));
        assert_eq!(u.id.as_deref(), Some(&[0x01, 0xaf][..]));
        assert_eq!(
            u.object.as_deref(),
            Some("X.509 Certificate for PIV Authentication")
        );
        assert_eq!(u.module_path, Some("/usr/lib/libykcs11.so".into()));
        assert_eq!(u.pin().unwrap().unwrap().as_str(), "12;456");
    }

    #[test]
    fn an_empty_uri_matches_everything() {
        assert_eq!(parse("pkcs11:"), Uri::default());
        assert_eq!(parse("PKCS11:"), Uri::default());
        assert!(parse("pkcs11:id=%01").pin().unwrap().is_none());
    }

    #[test]
    fn refuses_what_it_does_not_understand() {
        for s in [
            "",
            "token=x",
            "pkcs11",
            "pkcs11:token",
            "pkcs11:token=a;token=b",
            "pkcs11:token=%4",
            "pkcs11:token=%zz",
            "pkcs11:token=%ff",
            "pkcs11:slot-id=one",
            "pkcs11:slot-id=+1",
            "pkcs11:type=public",
            "pkcs11:type=cert;type=cert",
            "pkcs11:type=cert;type=private",
            "pkcs11:library-version=2",
            "pkcs11:x-vendor=1",
            "pkcs11:token=a#b",
            "pkcs11:?module-name=ykcs11",
            "pkcs11:?module-path=libykcs11.so",
            "pkcs11:?pin-source=%7ccat%20pin",
            "pkcs11:?pin-value=1&pin-source=/pin",
            "pkcs11:?pin-value=1&pin-value=2",
        ] {
            refuse(s);
        }
        // multibyte text at the prefix boundary is refused without a panic
        refuse("pkcs11é:");
    }

    #[test]
    fn a_pin_is_never_shown() {
        let u = parse("pkcs11:?pin-value=314159");
        assert!(!format!("{u:?}").contains("314159"));
        for s in [
            "pkcs11:?pin-value=314159%z",
            "pkcs11:?pin-value=314159&pin-value=1",
            "pkcs11:?pin-value=314159%ff",
        ] {
            assert!(!refuse(s).contains("314159"));
        }
    }

    #[test]
    fn a_pin_file_loses_its_line_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pin");
        std::fs::write(&path, "123456\r\n").unwrap();
        for prefix in ["", "file:", "file://"] {
            let u = parse(&format!("pkcs11:?pin-source={prefix}{}", path.display()));
            assert_eq!(u.pin().unwrap().unwrap().as_str(), "123456");
        }
        assert!(parse("pkcs11:?pin-source=/nonexistent/pin").pin().is_err());
    }
}
