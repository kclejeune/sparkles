use super::*;
use std::path::Path;

const HEADER: &str = include_str!("../../include/sparkles.h");
const SUITE: &str = "urn:example:release";
const CHECK: &str = "urn:example:release#no-bad";

const INVALID: i32 = 1;
const NOT_FOUND: i32 = 2;
const NOT_PERMITTED: i32 = 3;
const CONFLICT: i32 = 4;
const PRECONDITION_FAILED: i32 = 5;
const REJECTED: i32 = 6;
const TIMEOUT: i32 = 8;
const CANCELLED: i32 = 9;

/// A failure as C reads it.
#[derive(Debug)]
struct Failure {
    status: i32,
    code: String,
    message: String,
    details: Value,
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

/// Call an entry point with output parameters that hold garbage, and take over what it
/// returns: exactly one of the value and the error is set.
fn call<T>(f: impl FnOnce(*mut *mut T, *mut *mut CError) -> i32) -> Result<*mut T, Failure> {
    let mut out: *mut T = std::ptr::dangling_mut();
    let mut error: *mut CError = std::ptr::dangling_mut();
    let status = f(&mut out, &mut error);
    if status == OK {
        assert!(error.is_null());
        assert!(!out.is_null());
        return Ok(out);
    }
    assert!(out.is_null());
    assert!(!error.is_null());
    // SAFETY: `error` is the live error the call returned, read and then freed once.
    unsafe {
        let read = |p: *const c_char| CStr::from_ptr(p).to_str().unwrap().to_string();
        let details = sparkles_error_details(error);
        let failure = Failure {
            status: sparkles_error_status(error),
            code: read(sparkles_error_code(error)),
            message: read(sparkles_error_message(error)),
            details: if details.is_null() {
                Value::Null
            } else {
                serde_json::from_str(&read(details)).unwrap()
            },
        };
        assert_eq!(failure.status, status);
        sparkles_error_free(error);
        Err(failure)
    }
}

/// [`call`] for the functions that return JSON.
fn call_json(
    f: impl FnOnce(*mut *const c_char, *mut *mut CError) -> i32,
) -> Result<Value, Failure> {
    let s = call(|out: *mut *mut c_char, e| f(out.cast(), e))?;
    // SAFETY: `s` is the live string the call returned, read and then freed once.
    unsafe {
        let v = serde_json::from_str(CStr::from_ptr(s).to_str().unwrap()).unwrap();
        sparkles_string_free(s);
        Ok(v)
    }
}

/// An open dataset, closed on drop.
struct Db(*mut CDataset);

impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: the handle is live and closed once.
        unsafe { sparkles_dataset_close(self.0) };
    }
}

impl Db {
    fn open(dir: &Path, flags: u32) -> Result<Db, Failure> {
        let path = c(dir.to_str().unwrap());
        // SAFETY: a live string and output parameters.
        call(|out, e| unsafe { sparkles_dataset_open(path.as_ptr(), flags, out, e) }).map(Db)
    }

    fn get(&self, branch: &str) -> Result<Value, Failure> {
        let branch = c(branch);
        // SAFETY: a live handle, string and output parameters.
        call_json(|out, e| unsafe { sparkles_gate_get(self.0, branch.as_ptr(), null(), out, e) })
    }

    fn set(&self, branch: &str, suites: &[&str]) -> Result<Value, Failure> {
        let branch = c(branch);
        let suites: Vec<CString> = suites.iter().map(|s| c(s)).collect();
        let list: Vec<*const c_char> = suites.iter().map(|s| s.as_ptr()).collect();
        // SAFETY: a live handle, strings, an array of `list.len()` and output parameters.
        call_json(|out, e| unsafe {
            sparkles_gate_set(
                self.0,
                branch.as_ptr(),
                list.as_ptr(),
                list.len(),
                null(),
                out,
                e,
            )
        })
    }

    fn runs(&self, after: Option<u64>, limit: u32) -> Result<Value, Failure> {
        let after = after.as_ref().map_or(null(), std::ptr::from_ref);
        // SAFETY: a live handle, string, cursor and output parameters.
        call_json(|out, e| unsafe {
            sparkles_gate_runs(self.0, c"main".as_ptr(), after, limit, null(), out, e)
        })
    }

    fn merge(&self, request: &Value) -> Result<Value, Failure> {
        let request = c(&request.to_string());
        // SAFETY: a live handle, string and output parameters.
        call_json(|out, e| unsafe { sparkles_gate_merge(self.0, request.as_ptr(), null(), out, e) })
    }
}

/// A database whose `main` holds the suite and whose branch `dev` fails it.
fn fixture(protected: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    ds.update(&format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         INSERT DATA {{ <urn:a> <urn:p> <urn:o> . GRAPH <{SUITE}> {{
           <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
           <{CHECK}> a chk:QueryCheck ; chk:query \"SELECT ?s WHERE {{ ?s a <urn:Bad> }}\" .
         }} }}"
    ))
    .unwrap();
    ds.create_branch("dev", &Default::default()).unwrap();
    ds.branch("dev")
        .unwrap()
        .update("INSERT DATA { <urn:x> a <urn:Bad> }")
        .unwrap();
    ds.set_branch_protected("main", protected).unwrap();
    dir
}

#[test]
fn a_gate_is_required_refuses_and_is_overridden() {
    let dir = fixture(true);
    let db = Db::open(&dir.path().join("db"), 0).unwrap();
    assert_eq!(db.get("main").unwrap(), json!([]));
    let set = db.set("main", &[SUITE]).unwrap();
    assert_eq!(set[0]["iri"], SUITE);
    assert!(set[0]["revision"].is_string());
    assert_eq!(db.get("main").unwrap(), set);
    assert_eq!(db.runs(None, 0).unwrap()["runs"], json!([]));

    // an override that names no blocking check gives back what a right one must name
    let ids = "00000000-0000-4000-8000-000000000000";
    // SAFETY: the handle is live.
    let ds = unsafe { &(*db.0).ds };
    let head = |b: &str| ds.store().branch(b).unwrap().head_commit().seq;
    let id = |b: &str| ds.store().branch_id_of(b).unwrap().to_string();
    let mut request = json!({
        "source": "dev", "target": "main",
        "expectSource": head("dev"), "expectTarget": head("main"),
        "expectSourceId": id("dev"), "expectTargetId": id("main"),
        "reason": "known exception", "checks": ["urn:example:release#other"],
    });
    let e = db.merge(&request).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (REJECTED, "gate-failed"));
    let gate = &e.details["gate"];
    assert_eq!(gate["suites"][0]["blocked"], json!([CHECK]));
    assert_eq!(gate["source"]["branchId"], request["expectSourceId"]);
    assert_eq!(gate["source"]["seq"], request["expectSource"]);
    assert_eq!(gate["target"]["branchId"], request["expectTargetId"]);
    assert_eq!(gate["target"]["seq"], request["expectTarget"]);
    request["checks"] = json!([CHECK]);

    // another branch incarnation, and a head that moved
    for key in ["expectSourceId", "expectTargetId"] {
        let mut other = request.clone();
        other[key] = ids.into();
        let e = db.merge(&other).unwrap_err();
        assert_eq!(
            (e.status, e.code.as_str()),
            (PRECONDITION_FAILED, "precondition-failed"),
            "{key}"
        );
        assert_eq!(e.details, Value::Null);
    }
    for key in ["expectSource", "expectTarget"] {
        let mut moved = request.clone();
        moved[key] = 1_000.into();
        let e = db.merge(&moved).unwrap_err();
        assert_eq!(
            (e.status, e.code.as_str()),
            (CONFLICT, "head-moved"),
            "{key}"
        );
    }
    // a request without any one of its parts
    for key in [
        "source",
        "target",
        "expectSource",
        "expectTarget",
        "expectSourceId",
        "expectTargetId",
        "reason",
        "checks",
    ] {
        let mut part = request.clone();
        part.as_object_mut().unwrap().remove(key);
        assert_eq!(db.merge(&part).unwrap_err().status, INVALID, "{key}");
    }
    for (key, empty) in [("reason", json!(" ")), ("checks", json!([]))] {
        let mut part = request.clone();
        part[key] = empty;
        assert_eq!(db.merge(&part).unwrap_err().status, INVALID, "{key}");
    }
    assert_eq!(db.runs(None, 0).unwrap()["runs"], json!([]));

    let parent = request["expectTarget"].as_u64().unwrap();
    let merged = db.merge(&request).unwrap();
    assert!(
        merged.get("conflicts").is_none_or(|c| c.is_null()),
        "{merged}"
    );
    assert!(head("main") > parent);
    let page = db.runs(None, 1000).unwrap();
    assert_eq!(page["branch"], "main");
    assert_eq!(page["runs"].as_array().unwrap().len(), 1);
    let run = &page["runs"][0];
    assert_eq!(run["suite"], SUITE);
    assert_eq!(run["passed"], false);
    assert_eq!(run["overridden"]["reason"], "known exception");
    assert_eq!(
        run["overridden"]["principal"],
        "urn:x-sparkles:principal:embedded"
    );
    assert_eq!(db.runs(Some(parent), 0).unwrap()["runs"], json!([]));

    // null suites and a count of zero remove the requirement
    // SAFETY: a live handle, string and output parameters.
    let cleared = call_json(|out, e| unsafe {
        sparkles_gate_set(db.0, c"main".as_ptr(), null(), 0, null(), out, e)
    });
    assert_eq!(cleared.unwrap(), json!([]));
}

#[test]
fn refusals_keep_their_codes() {
    let dir = fixture(false);
    let path = dir.path().join("db");
    {
        let db = Db::open(&path, 0).unwrap();
        let e = db.set("main", &[SUITE]).unwrap_err();
        assert_eq!(
            (e.status, e.code.as_str()),
            (CONFLICT, "branch-not-protected")
        );
        assert!(e.message.contains("main"), "{}", e.message);
        let e = db.get("nope").unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (NOT_FOUND, "no-such-branch"));
        assert_eq!(db.runs(None, 1001).unwrap_err().status, INVALID);
    }
    // a read-only handle reads, and refuses both writes before it looks at them
    let db = Db::open(&path, OPEN_READ_ONLY).unwrap();
    assert_eq!(db.get("main").unwrap(), json!([]));
    for r in [db.set("main", &[]), db.merge(&json!({}))] {
        let e = r.unwrap_err();
        assert_eq!(
            (e.status, e.code.as_str()),
            (NOT_PERMITTED, "not-permitted")
        );
    }
}

#[test]
fn invalid_arguments_are_refused() {
    let dir = fixture(true);
    let path = dir.path().join("db");
    // open creates nothing and takes only the flags it knows
    let missing = dir.path().join("missing");
    assert!(Db::open(&missing, 0).is_err());
    assert!(!missing.exists());
    assert_eq!(Db::open(&path, 2).err().unwrap().status, INVALID);
    // SAFETY: null is an argument these functions refuse.
    let e = call(|out, e| unsafe { sparkles_dataset_open(null(), 0, out, e) }).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (INVALID, "invalid"));

    let db = Db::open(&path, 0).unwrap();
    let main = c"main".as_ptr();
    let latin1 = c"\xe9".as_ptr();
    for branch in [null(), latin1] {
        // SAFETY: a live handle, and a null or NUL-terminated branch, for each call.
        let results = unsafe {
            [
                call_json(|out, e| sparkles_gate_get(db.0, branch, null(), out, e)),
                call_json(|out, e| sparkles_gate_set(db.0, branch, null(), 0, null(), out, e)),
                call_json(|out, e| sparkles_gate_runs(db.0, branch, null(), 0, null(), out, e)),
                call_json(|out, e| sparkles_gate_merge(db.0, branch, null(), out, e)),
            ]
        };
        for r in results {
            assert_eq!(r.unwrap_err().status, INVALID);
        }
    }
    // SAFETY: null handles are refused, and the arrays hold as many entries as are read.
    unsafe {
        let r = call_json(|out, e| sparkles_gate_get(null(), main, null(), out, e));
        assert!(r.unwrap_err().message.contains("dataset is null"));
        let r = call_json(|out, e| sparkles_gate_set(db.0, main, null(), 1, null(), out, e));
        assert_eq!(r.unwrap_err().status, INVALID);
        for suite in [null(), latin1] {
            let list = [suite];
            let r =
                call_json(|out, e| sparkles_gate_set(db.0, main, list.as_ptr(), 1, null(), out, e));
            assert_eq!(r.unwrap_err().status, INVALID);
        }
        // a count past the bound is refused before the array is read
        let list = [main];
        let r = call_json(|out, e| {
            sparkles_gate_set(db.0, main, list.as_ptr(), usize::MAX, null(), out, e)
        });
        assert_eq!(r.unwrap_err().status, INVALID);
        for request in [c"{", c"[]", c"null"] {
            let r = call_json(|out, e| sparkles_gate_merge(db.0, request.as_ptr(), null(), out, e));
            assert_eq!(r.unwrap_err().status, INVALID);
        }

        // a null result parameter is refused before anything is written, and the caller
        // may pass no error parameter
        let list = [c"urn:example:release".as_ptr()];
        let set =
            |json, error| sparkles_gate_set(db.0, main, list.as_ptr(), 1, null(), json, error);
        assert_eq!(set(null_mut(), null_mut()), INVALID);
        assert_eq!(db.get("main").unwrap(), json!([]));
        let mut json = null();
        assert_eq!(set(&mut json, null_mut()), OK);
        sparkles_string_free(json);
        assert_eq!(
            sparkles_gate_get(db.0, c"nope".as_ptr(), null(), &mut json, null_mut()),
            NOT_FOUND
        );
        assert!(json.is_null());
    }
}

#[test]
fn operations_cancel_and_expire() {
    let dir = fixture(true);
    let db = Db::open(&dir.path().join("db"), 0).unwrap();
    let get = |operation: *const COperation| {
        // SAFETY: a live handle, operation, string and output parameters.
        call_json(|out, e| unsafe { sparkles_gate_get(db.0, c"main".as_ptr(), operation, out, e) })
    };
    let operation = sparkles_operation_new(0);
    assert_eq!(get(operation).unwrap(), json!([]));
    // SAFETY: the operation is live, and freed once after its last use.
    unsafe { sparkles_operation_cancel(operation) };
    let e = get(operation).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (CANCELLED, "cancelled"));
    // SAFETY: as above.
    unsafe { sparkles_operation_free(operation) };

    let operation = sparkles_operation_new(1);
    std::thread::sleep(Duration::from_millis(5));
    let e = get(operation).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (TIMEOUT, "timeout"));
    // SAFETY: as above.
    unsafe { sparkles_operation_free(operation) };
}

#[test]
fn null_handles_are_accepted_where_the_header_says_so() {
    // SAFETY: each function documents null as a value it accepts.
    unsafe {
        sparkles_error_free(null_mut());
        sparkles_string_free(null_mut());
        sparkles_operation_cancel(null());
        sparkles_operation_free(null_mut());
        sparkles_dataset_close(null_mut());
        assert_eq!(sparkles_error_status(null()), OK);
        assert!(sparkles_error_code(null()).is_null());
        assert!(sparkles_error_message(null()).is_null());
        assert!(sparkles_error_details(null()).is_null());
    }
}

/// A payload whose destructor panics too.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's destructor");
    }
}

#[test]
fn a_panic_becomes_an_error() {
    // SAFETY: live output parameters.
    let e = call::<CDataset>(|out, e| unsafe { guard(out, e, || panic!("a\0defect")) });
    let e = e.err().unwrap();
    assert_eq!((e.status, e.code.as_str()), (PANIC, "panic"));
    assert_eq!(e.message, "a\u{fffd}defect");
    // SAFETY: live output parameters.
    let e = call::<CDataset>(|out, e| unsafe { guard(out, e, || std::panic::panic_any(Bomb)) });
    assert_eq!(e.err().unwrap().status, PANIC);
    contain(|| std::panic::panic_any(Bomb));
    assert!(create::<COperation>(|| std::panic::panic_any(Bomb)).is_null());
}

/// An I/O error's source whose text cannot be made.
#[derive(Debug)]
struct Unprintable;

impl std::fmt::Display for Unprintable {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("no text")
    }
}

impl std::error::Error for Unprintable {}

/// The conversion of an error runs inside the panic boundary, as the call itself does.
#[test]
fn an_error_that_panics_in_display_becomes_a_panic_error() {
    // SAFETY: live output parameters.
    let e = call::<CDataset>(|out, e| unsafe {
        guard(out, e, || {
            Err(Error::Io(std::io::Error::other(Unprintable)))
        })
    });
    let e = e.err().unwrap();
    assert_eq!((e.status, e.code.as_str()), (PANIC, "panic"));
    assert_eq!(e.message, "no text");
}

/// The names of the functions the header declares: `name(` after a type.
fn declared() -> Vec<String> {
    let mut code = String::new();
    let mut rest = HEADER;
    while let Some((before, comment)) = rest.split_once("/*") {
        code.push_str(before);
        rest = comment.split_once("*/").unwrap().1;
    }
    code.push_str(rest);
    let mut names: Vec<String> = code
        .split('(')
        .filter_map(|s| {
            let name = s
                .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()?;
            name.starts_with("sparkles_").then(|| name.to_string())
        })
        .collect();
    names.sort();
    names
}

/// The integer a `#define` of the header gives.
fn defined(name: &str) -> i64 {
    HEADER
        .lines()
        .find_map(|l| l.strip_prefix(&format!("#define {name} ")))
        .unwrap_or_else(|| panic!("{name} is not defined"))
        .trim_end_matches('u')
        .parse()
        .unwrap()
}

/// The header and the library agree on the functions, the version and the constants.
#[test]
fn the_header_matches_the_library() {
    let source = include_str!("../c_api.rs");
    let mut exported: Vec<String> = source
        .split("extern \"C\" fn ")
        .skip(1)
        .map(|s| s.split_once('(').unwrap().0.to_string())
        .collect();
    exported.sort();
    assert_eq!(exported.len(), 16);
    assert_eq!(declared(), exported);
    assert_eq!(
        source.matches("#[unsafe(no_mangle)]").count(),
        exported.len()
    );

    assert_eq!(
        defined("SPARKLES_C_ABI_VERSION"),
        i64::from(sparkles_abi_version())
    );
    assert_eq!(
        defined("SPARKLES_OPEN_READ_ONLY"),
        i64::from(OPEN_READ_ONLY)
    );
    assert_eq!(defined("SPARKLES_OK"), i64::from(OK));
    assert_eq!(defined("SPARKLES_PANIC"), i64::from(PANIC));
    use ErrorKind as K;
    let statuses: [(&str, &[K]); 13] = [
        (
            "INVALID",
            &[K::Invalid, K::Malformed, K::SparqlSyntax, K::RdfParse],
        ),
        ("NOT_FOUND", &[K::NotFound, K::HistoryGone]),
        ("NOT_PERMITTED", &[K::NotPermitted]),
        ("CONFLICT", &[K::Conflict]),
        ("PRECONDITION_FAILED", &[K::PreconditionFailed]),
        ("REJECTED", &[K::Rejected, K::GuardMissing]),
        ("UNSUPPORTED", &[K::Unsupported, K::HistoryUnsupported]),
        ("TIMEOUT", &[K::Timeout]),
        ("CANCELLED", &[K::Cancelled]),
        ("BUDGET_EXCEEDED", &[K::BudgetExceeded]),
        ("LOCKED", &[K::Locked, K::WriterBusy]),
        ("IO", &[K::Io, K::StorageFull]),
        (
            "OTHER",
            &[
                K::Service,
                K::Corrupt,
                K::Poisoned,
                K::TransactionEnded,
                K::Backup,
                K::Other,
            ],
        ),
    ];
    for (name, kinds) in statuses {
        for kind in kinds {
            assert_eq!(
                i64::from(status(*kind)),
                defined(&format!("SPARKLES_{name}")),
                "{kind:?}"
            );
        }
    }
}

/// The C type that a Rust type of the interface stands for.
trait CType {
    fn c() -> String;
}

macro_rules! c_types {
    ($($rust:ty => $c:literal),* $(,)?) => {$(
        impl CType for $rust {
            fn c() -> String {
                $c.into()
            }
        }
    )*};
}

c_types! {
    () => "void",
    c_char => "char",
    i32 => "int32_t",
    u32 => "uint32_t",
    u64 => "uint64_t",
    usize => "size_t",
    CDataset => "sparkles_dataset",
    COperation => "sparkles_operation",
    CError => "sparkles_error",
}

impl<T: CType> CType for *const T {
    fn c() -> String {
        format!("{} const *", T::c())
    }
}

impl<T: CType> CType for *mut T {
    fn c() -> String {
        format!("{} *", T::c())
    }
}

macro_rules! c_functions {
    ($(($($a:ident),*))*) => {$(
        impl<R: CType, $($a: CType),*> CType for unsafe extern "C" fn($($a),*) -> R {
            fn c() -> String {
                let parameters: Vec<String> = vec![$($a::c()),*];
                let parameters = if parameters.is_empty() {
                    "void".to_string()
                } else {
                    parameters.join(", ")
                };
                format!("{} (*)({parameters})", R::c())
            }
        }
    )*};
}

c_functions! { () (A) (A, B, C, D) (A, B, C, D, E) (A, B, C, D, E, F, G) }

fn c_type_of<F: CType>(_: F) -> String {
    F::c()
}

/// The name of each function with the C type of its Rust definition.
macro_rules! definitions {
    ($($name:ident($($a:tt)*)),* $(,)?) => {
        vec![$((
            stringify!($name),
            c_type_of($name as unsafe extern "C" fn($($a)*) -> _),
        )),*]
    };
}

/// Compile C against the header as strict C11, where a C compiler is installed.
#[cfg(unix)]
fn compiles_as_strict_c(source: &Path) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = tempfile::tempdir().unwrap();
    let o = match std::process::Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-pedantic", "-c"])
        .arg("-I")
        .arg(root.join("include"))
        .arg(source)
        .arg("-o")
        .arg(out.path().join("out.o"))
        .output()
    {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipped: no C compiler");
            return;
        }
        o => o.unwrap(),
    };
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[cfg(unix)]
#[test]
fn the_example_compiles_as_strict_c() {
    compiles_as_strict_c(&Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/gate.c"));
}

/// The C compiler checks each declaration of the header against the parameter and return
/// types of the Rust definition.
#[cfg(unix)]
#[test]
fn the_header_declares_the_types_of_the_library() {
    let mut definitions = definitions![
        sparkles_abi_version(),
        sparkles_error_status(_),
        sparkles_error_code(_),
        sparkles_error_message(_),
        sparkles_error_details(_),
        sparkles_error_free(_),
        sparkles_string_free(_),
        sparkles_operation_new(_),
        sparkles_operation_cancel(_),
        sparkles_operation_free(_),
        sparkles_dataset_open(_, _, _, _),
        sparkles_dataset_close(_),
        sparkles_gate_get(_, _, _, _, _),
        sparkles_gate_set(_, _, _, _, _, _, _),
        sparkles_gate_runs(_, _, _, _, _, _, _),
        sparkles_gate_merge(_, _, _, _, _),
    ];
    definitions.sort();
    let names: Vec<&str> = definitions.iter().map(|(name, _)| *name).collect();
    assert_eq!(declared(), names);
    let mut source = String::from("#include \"sparkles.h\"\n");
    for (name, c) in &definitions {
        source.push_str(&format!(
            "_Static_assert(_Generic(&{name}, {c}: 1, default: 0), \"{name}\");\n"
        ));
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("types.c");
    std::fs::write(&path, source).unwrap();
    compiles_as_strict_c(&path);
}
