//! The part of the PKCS#11 2.40 C interface that a client key needs, written from the
//! OASIS specification. Unix only: Windows modules pack their structures.

use std::ffi::{c_ulong, c_void};

pub type Ulong = c_ulong;
pub type Rv = Ulong;
pub type Session = Ulong;
pub type Object = Ulong;
pub type Slot = Ulong;

pub const TRUE: u8 = 1;

pub const CKF_OS_LOCKING_OK: Ulong = 0x2;
pub const CKF_SERIAL_SESSION: Ulong = 0x4;
pub const CKF_LOGIN_REQUIRED: Ulong = 0x4;
pub const CKF_TOKEN_INITIALIZED: Ulong = 0x400;
pub const CKF_PROTECTED_AUTHENTICATION_PATH: Ulong = 0x100;
pub const CKF_USER_PIN_FINAL_TRY: Ulong = 0x2_0000;
pub const CKF_USER_PIN_LOCKED: Ulong = 0x4_0000;

pub const CKU_USER: Ulong = 1;
pub const CKU_CONTEXT_SPECIFIC: Ulong = 2;

pub const CKO_CERTIFICATE: Ulong = 1;
pub const CKO_PRIVATE_KEY: Ulong = 3;
pub const CKC_X_509: Ulong = 0;

pub const CKA_CLASS: Ulong = 0;
pub const CKA_LABEL: Ulong = 0x3;
pub const CKA_VALUE: Ulong = 0x11;
pub const CKA_CERTIFICATE_TYPE: Ulong = 0x80;
pub const CKA_ID: Ulong = 0x102;
pub const CKA_ALWAYS_AUTHENTICATE: Ulong = 0x202;

pub const CKM_RSA_PKCS_PSS: Ulong = 0xd;
pub const CKM_SHA256_RSA_PKCS: Ulong = 0x40;
pub const CKM_SHA384_RSA_PKCS: Ulong = 0x41;
pub const CKM_SHA512_RSA_PKCS: Ulong = 0x42;
pub const CKM_SHA256: Ulong = 0x250;
pub const CKM_SHA384: Ulong = 0x260;
pub const CKM_SHA512: Ulong = 0x270;
pub const CKM_ECDSA: Ulong = 0x1041;
pub const CKG_MGF1_SHA256: Ulong = 2;
pub const CKG_MGF1_SHA384: Ulong = 3;
pub const CKG_MGF1_SHA512: Ulong = 4;

pub const CKR_OK: Rv = 0;
pub const CKR_ATTRIBUTE_TYPE_INVALID: Rv = 0x12;
pub const CKR_CANT_LOCK: Rv = 0xa;
pub const CKR_DEVICE_REMOVED: Rv = 0x32;
pub const CKR_MECHANISM_INVALID: Rv = 0x70;
pub const CKR_MECHANISM_PARAM_INVALID: Rv = 0x71;
pub const CKR_PIN_INCORRECT: Rv = 0xa0;
pub const CKR_PIN_INVALID: Rv = 0xa1;
pub const CKR_PIN_LEN_RANGE: Rv = 0xa2;
pub const CKR_PIN_LOCKED: Rv = 0xa4;
pub const CKR_SESSION_HANDLE_INVALID: Rv = 0xb3;
pub const CKR_TOKEN_NOT_PRESENT: Rv = 0xe0;
pub const CKR_USER_ALREADY_LOGGED_IN: Rv = 0x100;
pub const CKR_CRYPTOKI_ALREADY_INITIALIZED: Rv = 0x191;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Version {
    pub major: u8,
    pub minor: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TokenInfo {
    pub label: [u8; 32],
    pub manufacturer: [u8; 32],
    pub model: [u8; 16],
    pub serial: [u8; 16],
    pub flags: Ulong,
    /// session counts, PIN lengths and memory sizes
    pub sizes: [Ulong; 10],
    pub hardware: Version,
    pub firmware: Version,
    pub utc_time: [u8; 16],
}

#[repr(C)]
pub struct InitializeArgs {
    /// the functions that create, destroy, lock and unlock a mutex
    pub mutex: [*mut c_void; 4],
    pub flags: Ulong,
    pub reserved: *mut c_void,
}

#[repr(C)]
pub struct Attribute {
    pub kind: Ulong,
    pub value: *mut c_void,
    pub len: Ulong,
}

#[repr(C)]
pub struct Mechanism {
    pub mechanism: Ulong,
    pub parameter: *mut c_void,
    pub len: Ulong,
}

#[repr(C)]
pub struct PssParams {
    pub hash: Ulong,
    pub mgf: Ulong,
    pub salt_len: Ulong,
}

type Unused<const N: usize> = [Option<unsafe extern "C" fn()>; N];
type Notify = unsafe extern "C" fn(Session, Ulong, *mut c_void) -> Rv;

/// `CK_FUNCTION_LIST` up to `C_Sign`. The order and the gaps are the specification's.
#[repr(C)]
pub struct FunctionList {
    pub version: Version,
    pub initialize: Option<unsafe extern "C" fn(*mut c_void) -> Rv>,
    _finalize_to_get_function_list: Unused<3>,
    pub get_slot_list: Option<unsafe extern "C" fn(u8, *mut Slot, *mut Ulong) -> Rv>,
    _get_slot_info: Unused<1>,
    pub get_token_info: Option<unsafe extern "C" fn(Slot, *mut TokenInfo) -> Rv>,
    _get_mechanism_list_to_set_pin: Unused<5>,
    pub open_session:
        Option<unsafe extern "C" fn(Slot, Ulong, *mut c_void, Option<Notify>, *mut Session) -> Rv>,
    pub close_session: Option<unsafe extern "C" fn(Session) -> Rv>,
    _close_all_sessions_to_set_operation_state: Unused<4>,
    pub login: Option<unsafe extern "C" fn(Session, Ulong, *const u8, Ulong) -> Rv>,
    _logout_to_get_object_size: Unused<5>,
    pub get_attribute_value:
        Option<unsafe extern "C" fn(Session, Object, *mut Attribute, Ulong) -> Rv>,
    _set_attribute_value: Unused<1>,
    pub find_objects_init: Option<unsafe extern "C" fn(Session, *mut Attribute, Ulong) -> Rv>,
    pub find_objects: Option<unsafe extern "C" fn(Session, *mut Object, Ulong, *mut Ulong) -> Rv>,
    pub find_objects_final: Option<unsafe extern "C" fn(Session) -> Rv>,
    _encrypt_init_to_digest_final: Unused<13>,
    pub sign_init: Option<unsafe extern "C" fn(Session, *mut Mechanism, Object) -> Rv>,
    pub sign: Option<unsafe extern "C" fn(Session, *const u8, Ulong, *mut u8, *mut Ulong) -> Rv>,
}

/// `C_GetFunctionList`, the one symbol looked up by name.
pub type GetFunctionList = unsafe extern "C" fn(*mut *const FunctionList) -> Rv;

// the position of each function, counted from 1 as in the specification
const _: () = {
    const P: usize = size_of::<*const c_void>();
    assert!(std::mem::offset_of!(FunctionList, initialize) == P);
    assert!(std::mem::offset_of!(FunctionList, get_slot_list) == 5 * P);
    assert!(std::mem::offset_of!(FunctionList, get_token_info) == 7 * P);
    assert!(std::mem::offset_of!(FunctionList, open_session) == 13 * P);
    assert!(std::mem::offset_of!(FunctionList, login) == 19 * P);
    assert!(std::mem::offset_of!(FunctionList, get_attribute_value) == 25 * P);
    assert!(std::mem::offset_of!(FunctionList, find_objects_init) == 27 * P);
    assert!(std::mem::offset_of!(FunctionList, sign_init) == 43 * P);
    assert!(std::mem::offset_of!(FunctionList, sign) == 44 * P);
};
