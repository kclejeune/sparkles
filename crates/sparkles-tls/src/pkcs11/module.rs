//! A PKCS#11 module and the key on one of its tokens, as a rustls signing key.

use super::Uri;
use super::sys::{self, *};
use crate::client::PinPrompt;
use crate::x509::Certificate;
use rustls::pki_types::CertificateDer;
use rustls::sign::{CertifiedKey, Signer, SigningKey};
use rustls::{SignatureAlgorithm, SignatureScheme};
use sha2::{Digest, Sha256, Sha384, Sha512};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fmt;
use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, PoisonError};
use zeroize::Zeroizing;

/// More slots or objects than this are taken for a broken module.
const MAX_ITEMS: usize = 1024;
/// The largest certificate or identifier read from a token.
const MAX_VALUE: usize = 1 << 20;

const P256: &str = "1.2.840.10045.3.1.7";
const P384: &str = "1.3.132.0.34";

/// Load `path`, log in to the token that `uri` names and find the key.
pub fn open(
    path: &Path,
    uri: &Uri,
    pin: Option<Zeroizing<String>>,
    prompt: Option<PinPrompt>,
) -> io::Result<CertifiedKey> {
    let module = Module::load(path)?;
    let mut tokens = Vec::new();
    for slot in module.slots()? {
        // CK_ULONG has 32 bits on some systems
        if uri
            .slot_id
            .is_some_and(|id| u128::from(id) != u128::from(slot))
        {
            continue;
        }
        // a reader can hold a card that the module does not know
        let Ok(info) = module.token(slot) else {
            continue;
        };
        if info.flags & CKF_TOKEN_INITIALIZED != 0 && matches(uri, &info) {
            tokens.push((slot, info));
        }
    }
    let (slot, info) = match tokens.len() {
        0 => return Err(error("no token matches the PKCS#11 URI")),
        1 => tokens.remove(0),
        _ => {
            let names: Vec<String> = tokens
                .iter()
                .map(|(slot, t)| {
                    format!(
                        "{} (serial {}, slot {slot})",
                        field(&t.label),
                        field(&t.serial)
                    )
                })
                .collect();
            return Err(error(format!(
                "several tokens match the PKCS#11 URI, so it must name one by its token, \
                 serial or slot-id: {}",
                names.join(", ")
            )));
        }
    };
    let session = module.session(slot, &info)?;
    // A private key and its certificate can have different labels. Only their
    // CKA_ID is shared. Even without a label, type=private selects a key
    // first so unrelated certificates cannot make the choice ambiguous.
    let (cert, key, pin) = if uri.private {
        let pin = session.login(&info, pin, prompt)?;
        let key = session.private_key(uri.id.as_deref(), uri.object.as_deref())?;
        let id = session.object_id(key)?;
        let cert = session.certificate(Some(&id), None)?;
        (cert, key, pin)
    } else {
        let cert = session.certificate(uri.id.as_deref(), uri.object.as_deref())?;
        let id = session.object_id(cert)?;
        let pin = session.login(&info, pin, prompt)?;
        (cert, session.private_key(Some(&id), None)?, pin)
    };
    let cert = session.attribute(cert, CKA_VALUE)?;
    let parsed = Certificate::parse(&cert)
        .map_err(|e| error(format!("the certificate on the token is unusable: {e}")))?;
    let kind = match (&parsed.rsa_bits, parsed.curve.as_deref()) {
        (Some(_), _) => KeyKind::Rsa,
        (_, Some(P256)) => KeyKind::P256,
        (_, Some(P384)) => KeyKind::P384,
        _ => {
            return Err(error(
                "the certificate on the token has neither an RSA, a P-256 nor a P-384 key",
            ));
        }
    };
    let always_authenticate = session.always_authenticate(key)?;
    if always_authenticate && pin.is_none() && info.flags & CKF_PROTECTED_AUTHENTICATION_PATH == 0 {
        return Err(error("the key needs its PIN for every signature"));
    }
    let key = TokenKey {
        token: Arc::new(Mutex::new(Some(Token {
            session,
            key,
            // kept only when the token asks for it again
            pin: pin.filter(|_| always_authenticate),
            always_authenticate,
        }))),
        kind,
    };
    Ok(CertifiedKey::new(
        vec![CertificateDer::from(cert)],
        Arc::new(key),
    ))
}

fn matches(uri: &Uri, info: &TokenInfo) -> bool {
    let is = |want: &Option<String>, have: &[u8]| want.as_ref().is_none_or(|w| *w == field(have));
    is(&uri.token, &info.label)
        && is(&uri.manufacturer, &info.manufacturer)
        && is(&uri.model, &info.model)
        && is(&uri.serial, &info.serial)
}

/// A text field, padded with blanks.
fn field(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .trim_end_matches([' ', '\0'])
        .to_string()
}

/// A loaded module. It is neither finalized nor unloaded, since other code of the
/// process may use the same library, and unloading some modules crashes at exit.
#[derive(Clone, Copy)]
struct Module(&'static FunctionList);

/// The addresses of the function lists that this process initialized for use from several
/// threads. The lock also keeps two threads from initializing one module together.
static INITIALIZED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Refuse a module initialized elsewhere, since its locking mode is unknown.
fn initialize(list: &FunctionList) -> io::Result<bool> {
    let f = function(list.initialize)?;
    let address = std::ptr::from_ref(list).addr();
    let mut initialized = INITIALIZED.lock().unwrap_or_else(PoisonError::into_inner);
    if initialized.contains(&address) {
        return Ok(false);
    }
    let mut args = InitializeArgs {
        mutex: [null_mut(); 4],
        flags: CKF_OS_LOCKING_OK,
        reserved: null_mut(),
    };
    // SAFETY: `args` is a valid CK_C_INITIALIZE_ARGS for the call.
    check(unsafe { f((&raw mut args).cast()) }, "C_Initialize")?;
    initialized.push(address);
    Ok(true)
}

impl Module {
    fn load(path: &Path) -> io::Result<Module> {
        let shown = path.display();
        if !path.is_absolute() {
            // dlopen would search the library path for a bare name
            return Err(error(format!(
                "the path of the PKCS#11 module must be absolute: {shown}"
            )));
        }
        // SAFETY: loading runs the library's initializers. It is code the operator chose.
        let library = unsafe { libloading::Library::new(path) }
            .map_err(|e| error(format!("loading the PKCS#11 module {shown}: {e}")))?;
        // SAFETY: the specification gives this symbol this type.
        let get = unsafe { library.get::<GetFunctionList>(b"C_GetFunctionList\0") }
            .map_err(|_| error(format!("{shown} is not a PKCS#11 module")))?;
        let mut list: *const FunctionList = null();
        // SAFETY: `list` is valid for the write of one pointer.
        check(unsafe { get(&mut list) }, "C_GetFunctionList")?;
        if list.is_null() {
            return Err(error(format!("{shown} has no PKCS#11 functions")));
        }
        // SAFETY: the first member is CK_VERSION. Read only that until the
        // version is known to provide the common 2.x/3.x prefix through C_Sign.
        let version = unsafe { list.cast::<Version>().read() };
        if !matches!(version.major, 2 | 3) {
            return Err(error(format!(
                "{shown} has unsupported PKCS#11 version {}.{}",
                version.major, version.minor
            )));
        }
        // SAFETY: the module owns this immutable table. Keep exactly one library
        // handle alive per initialized table, including across concurrent loads.
        if initialize(unsafe { &*list })? {
            std::mem::forget(library);
        }
        // SAFETY: either this load or an earlier one retained the module for life.
        Ok(Module(unsafe { &*list }))
    }

    /// The slots that hold a token.
    fn slots(self) -> io::Result<Vec<Slot>> {
        let f = function(self.0.get_slot_list)?;
        let mut n: Ulong = 0;
        // SAFETY: a null list asks for the count alone.
        check(unsafe { f(TRUE, null_mut(), &mut n) }, "C_GetSlotList")?;
        let mut slots = vec![0; size(n, MAX_ITEMS)?];
        n = slots.len() as Ulong;
        check(
            // SAFETY: `slots` has room for `n` slots.
            unsafe { f(TRUE, slots.as_mut_ptr(), &mut n) },
            "C_GetSlotList",
        )?;
        slots.truncate(size(n, slots.len())?);
        Ok(slots)
    }

    fn token(self, slot: Slot) -> io::Result<TokenInfo> {
        let mut info = TokenInfo::default();
        check(
            // SAFETY: `info` is a valid CK_TOKEN_INFO to write.
            unsafe { function(self.0.get_token_info)?(slot, &mut info) },
            "C_GetTokenInfo",
        )?;
        Ok(info)
    }

    fn session(self, slot: Slot, info: &TokenInfo) -> io::Result<OpenSession> {
        function(self.0.close_session)?;
        let mut handle = 0;
        check(
            // SAFETY: no callback is given, and `handle` is valid for the write.
            unsafe {
                function(self.0.open_session)?(
                    slot,
                    CKF_SERIAL_SESSION,
                    null_mut(),
                    None,
                    &mut handle,
                )
            },
            "C_OpenSession",
        )?;
        Ok(OpenSession {
            module: self,
            handle,
            slot,
            token: TokenId::new(self, slot, info),
        })
    }
}

/// A card can move between readers. Only a token with no identifying
/// metadata needs the slot to distinguish it from other anonymous tokens.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TokenId {
    module: usize,
    fallback_slot: Option<Slot>,
    manufacturer: [u8; 32],
    model: [u8; 16],
    serial: [u8; 16],
    label: [u8; 32],
}

impl TokenId {
    fn new(module: Module, slot: Slot, info: &TokenInfo) -> Self {
        // Treat blank and NUL padding alike, as for the URI fields.
        fn normalized<const N: usize>(mut bytes: [u8; N]) -> [u8; N] {
            for b in bytes.iter_mut().rev() {
                if !matches!(*b, b' ' | 0) {
                    break;
                }
                *b = 0;
            }
            bytes
        }
        let manufacturer = normalized(info.manufacturer);
        let model = normalized(info.model);
        let serial = normalized(info.serial);
        let label = normalized(info.label);
        let anonymous =
            manufacturer == [0; 32] && model == [0; 16] && serial == [0; 16] && label == [0; 32];
        Self {
            module: std::ptr::from_ref(module.0).addr(),
            fallback_slot: anonymous.then_some(slot),
            manufacturer,
            model,
            serial,
            label,
        }
    }

    /// Keep the rejection across session closes without retaining the failed
    /// PIN or its hash. Never hold the registry lock across a module call.
    fn pin_failed(self) -> Arc<Mutex<bool>> {
        static FAILURES: Mutex<BTreeMap<TokenId, Arc<Mutex<bool>>>> = Mutex::new(BTreeMap::new());
        FAILURES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(self)
            .or_default()
            .clone()
    }
}

struct OpenSession {
    module: Module,
    handle: Session,
    slot: Slot,
    token: TokenId,
}

impl Drop for OpenSession {
    fn drop(&mut self) {
        if let Some(f) = self.module.0.close_session {
            // SAFETY: the handle came from C_OpenSession and is not used again.
            unsafe { f(self.handle) };
        }
    }
}

impl OpenSession {
    fn certificate(&self, id: Option<&[u8]>, label: Option<&str>) -> io::Result<Object> {
        let mut class = CKO_CERTIFICATE;
        let mut kind = CKC_X_509;
        let mut label = label.map(|l| l.as_bytes().to_vec());
        let mut id = id.map(<[u8]>::to_vec);
        let mut template = vec![
            number(CKA_CLASS, &mut class),
            number(CKA_CERTIFICATE_TYPE, &mut kind),
        ];
        template.extend(label.as_mut().map(|l| bytes(CKA_LABEL, l)));
        template.extend(id.as_mut().map(|i| bytes(CKA_ID, i)));
        let found = self.find(&mut template)?;
        let object = match found[..] {
            [] => {
                return Err(error(
                    "the token has no certificate that the PKCS#11 URI matches",
                ));
            }
            [one] => one,
            _ => {
                let names: Vec<String> = found
                    .iter()
                    .map(|&o| {
                        let label = self.attribute(o, CKA_LABEL).unwrap_or_default();
                        let id = self.attribute(o, CKA_ID).unwrap_or_default();
                        let id: String = id.iter().map(|b| format!("%{b:02x}")).collect();
                        format!("{} (id={id})", String::from_utf8_lossy(&label))
                    })
                    .collect();
                return Err(error(format!(
                    "the token has several certificates, so the PKCS#11 URI must name one by \
                     its id or object: {}",
                    names.join(", ")
                )));
            }
        };
        Ok(object)
    }

    fn object_id(&self, object: Object) -> io::Result<Vec<u8>> {
        let id = self.attribute(object, CKA_ID)?;
        if id.is_empty() {
            return Err(error(
                "the object on the token has no id to match its key and certificate",
            ));
        }
        Ok(id)
    }

    fn private_key(&self, id: Option<&[u8]>, label: Option<&str>) -> io::Result<Object> {
        let mut class = CKO_PRIVATE_KEY;
        let mut label = label.map(|l| l.as_bytes().to_vec());
        let mut id = id.map(<[u8]>::to_vec);
        let mut template = vec![number(CKA_CLASS, &mut class)];
        template.extend(label.as_mut().map(|l| bytes(CKA_LABEL, l)));
        template.extend(id.as_mut().map(|i| bytes(CKA_ID, i)));
        match self.find(&mut template)?[..] {
            [] => Err(error("the token has no private key matching the selection")),
            [one] => Ok(one),
            _ => Err(error(
                "the token has several private keys matching the selection, so the URI must name one by its id or object",
            )),
        }
    }

    fn find(&self, template: &mut [sys::Attribute]) -> io::Result<Vec<Object>> {
        let next = function(self.module.0.find_objects)?;
        let end = function(self.module.0.find_objects_final)?;
        check(
            // SAFETY: the template's values are borrowed by the caller for the whole call.
            unsafe {
                function(self.module.0.find_objects_init)?(
                    self.handle,
                    template.as_mut_ptr(),
                    template.len() as Ulong,
                )
            },
            "C_FindObjectsInit",
        )?;
        let mut found = Vec::new();
        let result = loop {
            let mut some = [0; 16];
            let mut n = 0;
            // SAFETY: `some` has room for the number of objects given.
            let rv = unsafe { next(self.handle, some.as_mut_ptr(), some.len() as Ulong, &mut n) };
            if let Err(e) = check(rv, "C_FindObjects") {
                break Err(e);
            }
            let Ok(n) = size(n, some.len().min(MAX_ITEMS - found.len())) else {
                break Err(error("the module returned too many objects"));
            };
            if n == 0 {
                break Ok(());
            }
            found.extend(&some[..n]);
        };
        // SAFETY: a search is active on the session.
        let ended = check(unsafe { end(self.handle) }, "C_FindObjectsFinal");
        result.and(ended).map(|()| found)
    }

    fn attribute(&self, object: Object, kind: Ulong) -> io::Result<Vec<u8>> {
        let f = function(self.module.0.get_attribute_value)?;
        let mut a = sys::Attribute {
            kind,
            value: null_mut(),
            len: 0,
        };
        check(
            // SAFETY: a null value asks for the length alone.
            unsafe { f(self.handle, object, &mut a, 1) },
            "C_GetAttributeValue",
        )?;
        let mut value = vec![0u8; size(a.len, MAX_VALUE)?];
        a.value = value.as_mut_ptr().cast();
        check(
            // SAFETY: `value` has room for the length that `a` gives.
            unsafe { f(self.handle, object, &mut a, 1) },
            "C_GetAttributeValue",
        )?;
        value.truncate(size(a.len, value.len())?);
        Ok(value)
    }

    fn always_authenticate(&self, key: Object) -> io::Result<bool> {
        let mut flag = [0u8];
        let mut a = bytes(CKA_ALWAYS_AUTHENTICATE, &mut flag);
        let get = function(self.module.0.get_attribute_value)?;
        // SAFETY: the one attribute points to one writable CK_BBOOL.
        let rv = unsafe { get(self.handle, key, &mut a, 1) };
        if rv == CKR_ATTRIBUTE_TYPE_INVALID {
            return Ok(false);
        }
        check(rv, "C_GetAttributeValue")?;
        match (a.len, flag[0]) {
            (1, TRUE) => Ok(true),
            (1, 0) => Ok(false),
            _ => Err(error("invalid CKA_ALWAYS_AUTHENTICATE on the private key")),
        }
    }

    /// Log in with the configured PIN, or else one that `prompt` asks for. A PIN is
    /// tried once, and a configured one never as the last try before the token locks.
    fn login(
        &self,
        info: &TokenInfo,
        pin: Option<Zeroizing<String>>,
        prompt: Option<PinPrompt>,
    ) -> io::Result<Option<Zeroizing<String>>> {
        let name = field(&info.label);
        if info.flags & CKF_USER_PIN_LOCKED != 0 {
            return Err(error(format!("the PIN of the token {name} is locked")));
        }
        let required = info.flags & CKF_LOGIN_REQUIRED != 0;
        if info.flags & CKF_PROTECTED_AUTHENTICATION_PATH != 0 {
            // The reader has its own keypad, including for per-signature logins.
            if required {
                self.authenticate(CKU_USER, None, false)?;
            }
            return Ok(None);
        }
        let last = info.flags & CKF_USER_PIN_FINAL_TRY != 0;
        if !required && pin.is_none() {
            return Ok(None);
        }
        let pin = match (pin, prompt) {
            (Some(_), _) if last => {
                return Err(error(format!(
                    "one wrong PIN would lock the token {name}, so the configured PIN is not \
                     tried; it must be entered at the prompt"
                )));
            }
            (Some(pin), _) => pin,
            (None, Some(prompt)) if last => {
                prompt(&format!("{name} (the last try before it locks)"))?
            }
            (None, Some(prompt)) => prompt(&name)?,
            (None, None) => {
                return Err(error(format!(
                    "the token {name} needs a PIN, from SPARKLES_TLS_PKCS11_PIN or the URI"
                )));
            }
        };
        if pin.is_empty() {
            return Err(error("the PIN is empty"));
        }
        if required {
            // Only a prompt with the explicit last-try warning may use that try.
            self.authenticate(CKU_USER, Some(&pin), last)?;
        }
        Ok(Some(pin))
    }

    fn authenticate(&self, user: Ulong, pin: Option<&str>, warned: bool) -> io::Result<()> {
        // Independent clients and context-specific logins share the token's
        // retry counter. Serialize the flag refresh, login and failure record.
        let failed = self.token.pin_failed();
        let mut failed = failed.lock().unwrap_or_else(PoisonError::into_inner);
        if *failed {
            return Err(error(
                "a previous PIN failure disabled logins to this token in this process",
            ));
        }
        let info = self.module.token(self.slot)?;
        if TokenId::new(self.module, self.slot, &info) != self.token
            || info.flags & CKF_TOKEN_INITIALIZED == 0
            || (info.flags & CKF_PROTECTED_AUTHENTICATION_PATH != 0) != pin.is_none()
        {
            return Err(error(
                "the token or its authentication path changed before login",
            ));
        }
        if info.flags & CKF_USER_PIN_LOCKED != 0 {
            return Err(error("the PIN is locked"));
        }
        if pin.is_some() && !warned && info.flags & CKF_USER_PIN_FINAL_TRY != 0 {
            return Err(error(
                "one wrong PIN would lock the token, so automatic login stopped",
            ));
        }
        let (p, len) = pin.map_or((null(), 0), |p| (p.as_ptr(), p.len() as Ulong));
        // SAFETY: `p` is valid for `len` bytes, or null for a token with its own keypad.
        let rv = unsafe { function(self.module.0.login)?(self.handle, user, p, len) };
        if matches!(
            rv,
            CKR_PIN_INCORRECT | CKR_PIN_INVALID | CKR_PIN_LEN_RANGE | CKR_PIN_LOCKED
        ) {
            *failed = true;
        }
        if user == CKU_USER && rv == CKR_USER_ALREADY_LOGGED_IN {
            return Ok(());
        }
        check(rv, "C_Login")
    }

    fn sign(&self, key: &Token, data: &[u8]) -> io::Result<Vec<u8>> {
        if key.always_authenticate {
            self.authenticate(
                CKU_CONTEXT_SPECIFIC,
                key.pin.as_deref().map(String::as_str),
                false,
            )?;
        }
        // enough for RSA keys of 8192 bits
        let mut signature = vec![0u8; 1024];
        let mut len = signature.len() as Ulong;
        check(
            // SAFETY: `data` is valid for its length and `signature` for `len` bytes.
            unsafe {
                function(self.module.0.sign)?(
                    self.handle,
                    data.as_ptr(),
                    data.len() as Ulong,
                    signature.as_mut_ptr(),
                    &mut len,
                )
            },
            "C_Sign",
        )?;
        signature.truncate(size(len, signature.len())?);
        Ok(signature)
    }
}

fn number(kind: Ulong, value: &mut Ulong) -> sys::Attribute {
    sys::Attribute {
        kind,
        value: (value as *mut Ulong).cast::<c_void>(),
        len: size_of::<Ulong>() as Ulong,
    }
}

fn bytes(kind: Ulong, value: &mut [u8]) -> sys::Attribute {
    sys::Attribute {
        kind,
        value: value.as_mut_ptr().cast(),
        len: value.len() as Ulong,
    }
}

struct Token {
    session: OpenSession,
    key: Object,
    pin: Option<Zeroizing<String>>,
    always_authenticate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyKind {
    Rsa,
    P256,
    P384,
}

impl KeyKind {
    /// Prefer PSS. rustls filters out PKCS#1 v1.5 for TLS 1.3.
    fn schemes(self) -> &'static [SignatureScheme] {
        match self {
            KeyKind::Rsa => &[
                SignatureScheme::RSA_PSS_SHA384,
                SignatureScheme::RSA_PSS_SHA512,
                SignatureScheme::RSA_PSS_SHA256,
                SignatureScheme::RSA_PKCS1_SHA384,
                SignatureScheme::RSA_PKCS1_SHA512,
                SignatureScheme::RSA_PKCS1_SHA256,
            ],
            KeyKind::P256 => &[SignatureScheme::ECDSA_NISTP256_SHA256],
            KeyKind::P384 => &[SignatureScheme::ECDSA_NISTP384_SHA384],
        }
    }
}

struct TokenKey {
    token: Arc<Mutex<Option<Token>>>,
    kind: KeyKind,
}

impl fmt::Debug for TokenKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenKey")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl SigningKey for TokenKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        let scheme = *self.kind.schemes().iter().find(|s| offered.contains(s))?;
        Some(Box::new(TokenSigner {
            token: self.token.clone(),
            scheme,
        }))
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        match self.kind {
            KeyKind::Rsa => SignatureAlgorithm::RSA,
            KeyKind::P256 | KeyKind::P384 => SignatureAlgorithm::ECDSA,
        }
    }
}

struct TokenSigner {
    token: Arc<Mutex<Option<Token>>>,
    scheme: SignatureScheme,
}

impl fmt::Debug for TokenSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSigner")
            .field("scheme", &self.scheme)
            .finish_non_exhaustive()
    }
}

impl TokenSigner {
    fn sign_with(&self, mechanism: &mut Mechanism, data: &[u8]) -> io::Result<Vec<u8>> {
        let mut state = self.token.lock().unwrap_or_else(PoisonError::into_inner);
        let key = state
            .as_ref()
            .ok_or_else(|| error("the signing session was closed after a failure"))?;
        let session = &key.session;
        let init = function(session.module.0.sign_init)?;
        check(
            // SAFETY: the session is locked for the entire operation. The mechanism
            // and its parameter live through C_SignInit.
            unsafe { init(session.handle, mechanism, key.key) },
            "C_SignInit",
        )?;
        let result = session.sign(key, data);
        if result.is_err() {
            // A failed context login can leave an operation active. Close the
            // session and erase the saved PIN so another handshake cannot retry it.
            *state = None;
        }
        result
    }

    fn signature(&self, message: &[u8]) -> io::Result<Vec<u8>> {
        // For legacy TLS 1.2 let the token encode DigestInfo and the padding.
        let pkcs1 = match self.scheme {
            SignatureScheme::RSA_PKCS1_SHA256 => Some(CKM_SHA256_RSA_PKCS),
            SignatureScheme::RSA_PKCS1_SHA384 => Some(CKM_SHA384_RSA_PKCS),
            SignatureScheme::RSA_PKCS1_SHA512 => Some(CKM_SHA512_RSA_PKCS),
            _ => None,
        };
        if let Some(mechanism) = pkcs1 {
            return self.sign_with(
                &mut Mechanism {
                    mechanism,
                    parameter: null_mut(),
                    len: 0,
                },
                message,
            );
        }
        // PSS and ECDSA take a precomputed digest.
        let (digest, hash, mgf) = match self.scheme {
            SignatureScheme::RSA_PSS_SHA512 => (
                Sha512::digest(message).to_vec(),
                CKM_SHA512,
                CKG_MGF1_SHA512,
            ),
            SignatureScheme::RSA_PSS_SHA384 | SignatureScheme::ECDSA_NISTP384_SHA384 => (
                Sha384::digest(message).to_vec(),
                CKM_SHA384,
                CKG_MGF1_SHA384,
            ),
            _ => (
                Sha256::digest(message).to_vec(),
                CKM_SHA256,
                CKG_MGF1_SHA256,
            ),
        };
        if matches!(
            self.scheme,
            SignatureScheme::ECDSA_NISTP256_SHA256 | SignatureScheme::ECDSA_NISTP384_SHA384
        ) {
            let mut mechanism = Mechanism {
                mechanism: CKM_ECDSA,
                parameter: null_mut(),
                len: 0,
            };
            let raw = self.sign_with(&mut mechanism, &digest)?;
            // r and s of the curve's size, which is the digest's for both curves
            return ecdsa_der(&raw, digest.len())
                .ok_or_else(|| error("the token returned a malformed ECDSA signature"));
        }
        let mut pss = PssParams {
            hash,
            mgf,
            salt_len: digest.len() as Ulong,
        };
        let mut mechanism = Mechanism {
            mechanism: CKM_RSA_PKCS_PSS,
            parameter: (&raw mut pss).cast(),
            len: size_of::<PssParams>() as Ulong,
        };
        self.sign_with(&mut mechanism, &digest)
    }
}

impl Signer for TokenSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        self.signature(message)
            .map_err(|e| rustls::Error::General(format!("signing with the PKCS#11 key: {e}")))
    }

    fn scheme(&self) -> SignatureScheme {
        self.scheme
    }
}

/// `Ecdsa-Sig-Value` of the raw `r || s` that PKCS#11 returns.
fn ecdsa_der(raw: &[u8], half: usize) -> Option<Vec<u8>> {
    if raw.len() != 2 * half {
        return None;
    }
    let mut body = Vec::with_capacity(raw.len() + 8);
    for n in raw.chunks(half) {
        let n = &n[n.iter().position(|b| *b != 0)?..];
        // a leading one bit would make the integer negative
        let pad = n[0] >> 7;
        body.extend([0x02, n.len() as u8 + pad]);
        body.extend(std::iter::repeat_n(0, pad.into()));
        body.extend(n);
    }
    // at most 2 * (2 + 49) bytes, so the length has the short form
    let mut out = vec![0x30, body.len() as u8];
    out.extend(body);
    Some(out)
}

fn function<F>(f: Option<F>) -> io::Result<F> {
    f.ok_or_else(|| error("the PKCS#11 module lacks a function"))
}

fn size(n: Ulong, max: usize) -> io::Result<usize> {
    usize::try_from(n)
        .ok()
        .filter(|n| *n <= max)
        .ok_or_else(|| error("the PKCS#11 module returned an impossible size"))
}

fn check(rv: Rv, call: &str) -> io::Result<()> {
    let known = match rv {
        CKR_OK => return Ok(()),
        CKR_PIN_INCORRECT | CKR_PIN_INVALID | CKR_PIN_LEN_RANGE => "the PIN is wrong",
        CKR_PIN_LOCKED => "the PIN is locked",
        CKR_CANT_LOCK => "the PKCS#11 module cannot be used from several threads",
        CKR_CRYPTOKI_ALREADY_INITIALIZED => {
            "other code of this process uses the PKCS#11 module, maybe without support for \
             several threads"
        }
        CKR_TOKEN_NOT_PRESENT | CKR_DEVICE_REMOVED | CKR_SESSION_HANDLE_INVALID => {
            "the token was removed"
        }
        CKR_MECHANISM_INVALID | CKR_MECHANISM_PARAM_INVALID => {
            "the token cannot make this kind of signature"
        }
        _ => {
            return Err(error(format!(
                "{call} failed with the PKCS#11 error {rv:#x}"
            )));
        }
    };
    Err(error(format!("{known} ({call})")))
}

fn error(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn ecdsa_signatures_become_minimal_der() {
        let mut raw = [0u8; 64];
        raw[31] = 5;
        raw[32] = 0x80;
        let der = ecdsa_der(&raw, 32).unwrap();
        assert_eq!(der[..7], [0x30, 38, 0x02, 1, 5, 0x02, 33]);
        assert_eq!(der[7..9], [0, 0x80]);
        assert_eq!(der.len(), 40);
        assert!(ecdsa_der(&raw[1..], 32).is_none());
        assert!(ecdsa_der(&[0; 64], 32).is_none());
        assert_eq!(ecdsa_der(&[0xff; 96], 48).unwrap().len(), 2 + 2 * 51);
    }

    #[test]
    fn text_fields_lose_their_padding() {
        let mut label = [b' '; 32];
        label[..8].copy_from_slice(b"PIV_test");
        let info = TokenInfo {
            label,
            ..TokenInfo::default()
        };
        assert!(matches(&"pkcs11:token=PIV_test".parse().unwrap(), &info));
        assert!(matches(&Uri::default(), &info));
        assert!(!matches(&"pkcs11:token=PIV".parse().unwrap(), &info));
    }

    fn functions() -> &'static mut FunctionList {
        // SAFETY: zeros are a version and absent functions.
        Box::leak(Box::new(unsafe { std::mem::zeroed() }))
    }

    fn session(module: Module, handle: Session) -> OpenSession {
        OpenSession {
            module,
            handle,
            slot: 0,
            token: TokenId::new(module, 0, &TokenInfo::default()),
        }
    }

    fn module(initialize: unsafe extern "C" fn(*mut c_void) -> Rv) -> Module {
        let list = functions();
        list.initialize = Some(initialize);
        Module(list)
    }

    #[test]
    fn a_configured_pin_never_uses_the_last_try() {
        let session = session(Module(functions()), 1);
        for (flags, reason) in [
            (CKF_USER_PIN_LOCKED, "locked"),
            (CKF_USER_PIN_FINAL_TRY, "one wrong PIN"),
        ] {
            let info = TokenInfo {
                flags: CKF_LOGIN_REQUIRED | flags,
                ..TokenInfo::default()
            };
            let e = session
                .login(&info, Some(Zeroizing::new("123456".into())), None)
                .unwrap_err();
            assert!(e.to_string().contains(reason), "{e}");
            assert!(!e.to_string().contains("123456"));
        }
        assert!(
            check(CKR_PIN_LOCKED, "C_Login")
                .unwrap_err()
                .to_string()
                .contains("locked")
        );
    }

    #[test]
    fn automatic_logins_refresh_retry_flags_even_for_a_cached_pin() {
        unsafe extern "C" fn final_try(_: Slot, info: *mut TokenInfo) -> Rv {
            // SAFETY: C_GetTokenInfo receives one writable token info structure.
            unsafe {
                (*info).flags = CKF_TOKEN_INITIALIZED | CKF_LOGIN_REQUIRED | CKF_USER_PIN_FINAL_TRY
            };
            CKR_OK
        }
        let list = functions();
        list.get_token_info = Some(final_try);
        let session = session(Module(list), 1);
        // Discovery reported no retry warning. Another login consumed a try.
        let initial = TokenInfo {
            flags: CKF_TOKEN_INITIALIZED | CKF_LOGIN_REQUIRED,
            ..TokenInfo::default()
        };
        let e = session
            .login(&initial, Some(Zeroizing::new("123456".into())), None)
            .unwrap_err();
        assert!(e.to_string().contains("one wrong PIN"), "{e}");
        let key = Token {
            session,
            key: 2,
            pin: Some(Zeroizing::new("123456".into())),
            always_authenticate: true,
        };
        let e = key.session.sign(&key, b"message").unwrap_err();
        assert!(e.to_string().contains("one wrong PIN"), "{e}");
    }

    #[test]
    fn a_module_cannot_increase_the_attribute_length_on_success() {
        unsafe extern "C" fn grow(_: Session, _: Object, a: *mut sys::Attribute, _: Ulong) -> Rv {
            // SAFETY: attribute supplies a single initialized attribute on each call.
            unsafe { (*a).len += 1 };
            CKR_OK
        }
        let list = functions();
        list.get_attribute_value = Some(grow);
        let session = session(Module(list), 1);
        assert!(session.attribute(1, CKA_ID).is_err());
        assert!(session.always_authenticate(1).is_err());
        assert!(size(Ulong::MAX, MAX_VALUE).is_err());
    }

    #[test]
    fn a_session_needs_a_close_function_and_closes_once_on_error() {
        static CLOSED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn open(
            _: Slot,
            _: Ulong,
            _: *mut c_void,
            _: Option<unsafe extern "C" fn(Session, Ulong, *mut c_void) -> Rv>,
            handle: *mut Session,
        ) -> Rv {
            // SAFETY: session passes a writable CK_SESSION_HANDLE.
            unsafe { *handle = 7 };
            CKR_OK
        }
        unsafe extern "C" fn close(handle: Session) -> Rv {
            CLOSED.fetch_add(usize::from(handle == 7), Ordering::Relaxed);
            CKR_OK
        }
        let incomplete = functions();
        incomplete.open_session = Some(open);
        assert!(
            Module(incomplete)
                .session(0, &TokenInfo::default())
                .is_err()
        );
        let list = functions();
        list.open_session = Some(open);
        list.close_session = Some(close);
        assert!(
            Module(list)
                .session(0, &TokenInfo::default())
                .unwrap()
                .certificate(None, None)
                .is_err()
        );
        assert_eq!(CLOSED.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_failed_per_signature_login_blocks_other_sessions_on_the_same_token() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn init(_: Session, _: *mut Mechanism, _: Object) -> Rv {
            CKR_OK
        }
        unsafe extern "C" fn login(_: Session, user: Ulong, _: *const u8, _: Ulong) -> Rv {
            if user == CKU_CONTEXT_SPECIFIC {
                CALLS.fetch_add(1, Ordering::Relaxed);
            }
            CKR_PIN_INCORRECT
        }
        unsafe extern "C" fn token(_: Slot, info: *mut TokenInfo) -> Rv {
            // SAFETY: C_GetTokenInfo receives a writable token info structure.
            unsafe { (*info).flags = CKF_TOKEN_INITIALIZED | CKF_LOGIN_REQUIRED };
            CKR_OK
        }
        let list = functions();
        list.get_token_info = Some(token);
        list.sign_init = Some(init);
        list.login = Some(login);
        let signer = |handle| TokenSigner {
            scheme: SignatureScheme::ECDSA_NISTP256_SHA256,
            token: Arc::new(Mutex::new(Some(Token {
                session: session(Module(list), handle),
                key: 2,
                pin: Some(Zeroizing::new("123456".into())),
                always_authenticate: true,
            }))),
        };
        let other = signer(2);
        let signer = signer(1);
        assert!(
            signer
                .sign(b"first")
                .unwrap_err()
                .to_string()
                .contains("PIN is wrong")
        );
        assert!(
            signer
                .sign(b"second")
                .unwrap_err()
                .to_string()
                .contains("closed")
        );
        let e = other.sign(b"independent session").unwrap_err();
        assert!(e.to_string().contains("previous PIN failure"), "{e}");
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_rejected_pin_follows_the_card_to_another_reader() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn token(_: Slot, info: *mut TokenInfo) -> Rv {
            // The card identifies itself but withholds the retry flags.
            // SAFETY: C_GetTokenInfo receives one writable token info structure.
            unsafe {
                (*info).serial = *b"1234567890      ";
                (*info).flags = CKF_TOKEN_INITIALIZED | CKF_LOGIN_REQUIRED;
            }
            CKR_OK
        }
        unsafe extern "C" fn login(_: Session, _: Ulong, _: *const u8, _: Ulong) -> Rv {
            CALLS.fetch_add(1, Ordering::Relaxed);
            CKR_PIN_INCORRECT
        }
        let list = functions();
        list.get_token_info = Some(token);
        list.login = Some(login);
        let module = Module(list);
        let attempt = |slot| {
            let info = module.token(slot).unwrap();
            let session = OpenSession {
                module,
                handle: slot,
                slot,
                token: TokenId::new(module, slot, &info),
            };
            session
                .login(&info, Some(Zeroizing::new("123456".into())), None)
                .unwrap_err()
        };
        let first = attempt(1);
        assert!(first.to_string().contains("PIN is wrong"), "{first}");
        let second = attempt(2);
        assert_eq!(CALLS.load(Ordering::Relaxed), 1, "{second}");
        assert!(
            second.to_string().contains("previous PIN failure"),
            "{second}"
        );
    }

    #[test]
    fn only_anonymous_tokens_use_the_slot_for_pin_failures() {
        let module = Module(functions());
        let mut info = TokenInfo {
            manufacturer: [b' '; 32],
            model: [b' '; 16],
            ..TokenInfo::default()
        };
        let id = |slot, info: &TokenInfo| TokenId::new(module, slot, info);
        assert!(id(1, &info) != id(2, &info));
        info.label[0] = b'A';
        let first = id(1, &info);
        info.label[1..].fill(b' ');
        assert!(first == id(2, &info));
        info.label[0] = b'B';
        assert!(first != id(1, &info));
    }

    #[test]
    fn a_module_must_lock_for_several_threads() {
        unsafe extern "C" fn one_thread(args: *mut c_void) -> Rv {
            if args.is_null() {
                CKR_OK
            } else {
                CKR_CANT_LOCK
            }
        }
        let refused = initialize(module(one_thread).0).unwrap_err().to_string();
        assert!(refused.contains("several threads"), "{refused}");

        unsafe extern "C" fn taken(_: *mut c_void) -> Rv {
            CKR_CRYPTOKI_ALREADY_INITIALIZED
        }
        let refused = initialize(module(taken).0).unwrap_err().to_string();
        assert!(refused.contains("other code"), "{refused}");
    }

    #[test]
    fn a_module_is_initialized_once() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn once(_: *mut c_void) -> Rv {
            match CALLS.fetch_add(1, Ordering::Relaxed) {
                0 => CKR_OK,
                _ => CKR_CRYPTOKI_ALREADY_INITIALIZED,
            }
        }
        let module = module(once);
        initialize(module.0).unwrap();
        initialize(module.0).unwrap();
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_missing_or_relative_module_is_an_error() {
        let none = |p: &str| open(Path::new(p), &Uri::default(), None, None).unwrap_err();
        assert!(none("opensc-pkcs11.so").to_string().contains("absolute"));
        assert!(none("/nonexistent/p11.so").to_string().contains("loading"));
    }
}
