//! With the `fault-injection` feature (enabled for the crate's tests through its
//! dev-dependency on itself), `SPARKLES_FMT_FAULT=drop-token` makes the printer drop a
//! token, and the safety checks refuse the output. The variable is process-wide, so the
//! test sets it for a child process that runs the test again.

use sparkles_fmt::{Check, FormatError, Language, Options, format};

#[test]
fn a_dropped_token_is_refused() {
    const FAULT: (&str, &str) = ("SPARKLES_FMT_FAULT", "drop-token");
    if std::env::var(FAULT.0).as_deref() != Ok(FAULT.1) {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_dropped_token_is_refused", "--nocapture"])
            .env(FAULT.0, FAULT.1)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let e = format(
        "SELECT ?s WHERE { ?s ?p ?o }",
        Language::Sparql,
        &Options::default(),
    )
    .unwrap_err();
    assert_eq!(
        e,
        FormatError::Unsafe {
            check: Check::Algebra
        }
    );
    assert_eq!(e.code(), "unsafe-format");
}
