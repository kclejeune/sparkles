//! Opt-in CLI reports. Standard SPARQL and RDF payloads keep their wire formats.
use anyhow::{Context, Result};
use serde_json::json;
use sparkles::commit::Receipt;
use std::io::{self, Write};
use std::path::Path;

pub(super) const VERSION: u8 = 1;
pub(super) const REFUSED: i32 = 3;
pub(super) const PARTIAL: i32 = 4;

/// Existing string flags keep their spelling and arity. Validate before a
/// mutating command opens a store or sends a request.
pub(super) fn text_or_json(s: &str) -> Result<String, String> {
    match s {
        "json" | "text" => Ok(s.to_owned()),
        _ => Err(format!(
            "unknown report format {s:?}, expected text or json"
        )),
    }
}

pub(super) fn with_lines(s: &str) -> Result<String, String> {
    match s {
        "json" | "text" | "jsonl" => Ok(s.to_owned()),
        _ => Err(format!(
            "unknown report format {s:?}, expected text, json or jsonl"
        )),
    }
}

pub(super) fn line(out: &mut impl Write, value: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

pub(super) fn envelope(doc: &mut serde_json::Value, command: &str, status: &str) {
    doc["version"] = VERSION.into();
    doc["command"] = command.into();
    doc["status"] = status.into();
}

pub(super) fn patch_batch(
    target: &str,
    receipts: &[serde_json::Value],
    partial: bool,
) -> Result<()> {
    let mut doc = json!({"target": target, "receipts": receipts});
    envelope(&mut doc, "patch", if partial { "partial" } else { "ok" });
    line(&mut io::stdout().lock(), &doc)
}

pub(super) fn receipt(
    loc: &Path,
    branch: &str,
    command: &str,
    receipt: &Receipt,
    aborted: bool,
) -> Result<()> {
    write_receipt(
        &loc.to_string_lossy(),
        branch,
        command,
        receipt,
        receipt.committed,
        aborted,
    )
}

pub(super) fn write_receipt(
    target: &str,
    branch: &str,
    command: &str,
    receipt: &impl serde::Serialize,
    committed: bool,
    aborted: bool,
) -> Result<()> {
    let outcome = if aborted {
        "aborted"
    } else if committed {
        "committed"
    } else {
        "noChange"
    };
    let mut out = io::stdout().lock();
    line(
        &mut out,
        &json!({
            "version": VERSION, "type": "receipt", "command": command,
            "target": target, "branch": branch, "outcome": outcome, "status":"ok",
            "receipt": receipt,
        }),
    )
    .and_then(|()| Ok(out.flush()?))
    .context("could not deliver write receipt, check the commit log before retrying")
}

/// Only an output pipe closing is a normal early stop. Do not turn a failed
/// input, network request, disk write or delivery of a write receipt into success.
pub(super) fn read_stdout(
    f: impl FnOnce(&mut Output<io::StdoutLock<'_>>) -> Result<()>,
) -> Result<()> {
    let mut out = Output {
        inner: io::stdout().lock(),
        closed: false,
    };
    let result = f(&mut out).and_then(|()| Ok(out.flush()?));
    if out.closed { Ok(()) } else { result }
}

pub(super) struct Output<W> {
    inner: W,
    closed: bool,
}

impl<W: Write> Write for Output<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.inner
            .write(bytes)
            .inspect_err(|e| self.closed |= e.kind() == io::ErrorKind::BrokenPipe)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner
            .flush()
            .inspect_err(|e| self.closed |= e.kind() == io::ErrorKind::BrokenPipe)
    }
}

#[derive(Debug)]
pub(super) struct Partial(pub String);

impl std::fmt::Display for Partial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Partial {}

/// Determine the error channel before parsing. A trailing payload following `--`
/// must never change how the CLI reports errors.
pub(crate) fn structured() -> bool {
    let mut format = false;
    let mut catalog = false;
    for word in std::env::args_os().skip(1).take_while(|word| word != "--") {
        catalog |= word == "catalog";
        if (catalog && word == "--json")
            || word == "--non-interactive"
            || word == "--format=json"
            || (format && word == "json")
        {
            return true;
        }
        format = word == "--format";
    }
    false
}

/// Emit a diagnostic without changing a command-specific exit status.
pub(crate) fn diagnostic(code: &str, message: impl std::fmt::Display, hint: &str) {
    if !structured() {
        eprintln!("{message}");
        return;
    }
    structured_error(code, message, hint);
}

pub(crate) fn invalid(message: impl std::fmt::Display) -> ! {
    diagnostic("usage", message, "Check the schema and command arguments.");
    std::process::exit(2)
}

pub(crate) fn fail(code: &str, message: impl std::fmt::Display, hint: &str, exit: i32) -> ! {
    structured_error(code, message, hint);
    std::process::exit(exit)
}

fn structured_error(code: &str, message: impl std::fmt::Display, hint: &str) {
    let mut error = message.to_string();
    if let Ok(token) = std::env::var("SPARKLES_TOKEN")
        && !token.is_empty()
    {
        error = error.replace(&token, "[redacted]");
    }
    // Some parsers already supply a structured diagnostic, including source spans.
    let diagnostic = match serde_json::from_str::<serde_json::Value>(&error) {
        Ok(mut doc) if doc["code"].is_string() && doc["error"].is_string() => {
            if doc["hint"].is_null() {
                doc["hint"] = hint.into();
            }
            doc
        }
        _ => json!({"code":code,"error":error,"hint":hint}),
    };
    eprintln!("{diagnostic}");
}

pub(crate) fn usage(error: clap::Error) -> ! {
    use clap::error::ErrorKind;
    if error.use_stderr() && structured() {
        let code = if error.kind() == ErrorKind::ArgumentConflict {
            "target-conflict"
        } else {
            "usage"
        };
        fail(
            code,
            error,
            "Run sparkles help COMMAND for the accepted arguments.",
            2,
        )
    }
    error.exit()
}
