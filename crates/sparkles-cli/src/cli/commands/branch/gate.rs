//! `sparkles branch gate`: the gate suites a protected branch requires on its merges and
//! the run records of its gated merges (spec C31). Each command prints the document of
//! the matching `/api/v1/datasets/{ds}/branches/{name}/gate` route, on a local directory as on a server.

use super::{MAIN, Target};
use anyhow::Result;
use clap::Subcommand;
use serde_json::{Value as J, json};
use sparkles::gate::merge::{MAX_RUNS_PAGE, Staleness, require_with, runs_page};
use sparkles::store::{Store, StoreOptions};

#[derive(Subcommand, Debug)]
pub enum GateCmd {
    /// List the gate suites that merges into a branch must pass, each with its state now
    Get {
        #[command(flatten)]
        target: Target,
        /// The branch
        #[arg(default_value = MAIN)]
        name: String,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// Require gate suites on merges into a protected branch, each pinned at the revision
    /// the branch holds now (replaces the list)
    Set {
        #[command(flatten)]
        target: Target,
        /// The branch
        name: String,
        /// Suite IRIs
        #[arg(value_name = "SUITE", required_unless_present = "clear")]
        suites: Vec<String>,
        /// Remove the requirement
        #[arg(long, conflicts_with = "suites")]
        clear: bool,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// List the run records of the gated merges into a branch, oldest first
    Runs {
        #[command(flatten)]
        target: Target,
        /// The branch
        #[arg(default_value = MAIN)]
        name: String,
        /// Start after this commit, the `next` of the previous page
        #[arg(long, value_name = "COMMIT")]
        after: Option<u64>,
        /// The records of a page, which ends with a whole merge
        #[arg(
            long,
            default_value_t = 100,
            value_parser = clap::value_parser!(u64).range(1..=MAX_RUNS_PAGE as u64)
        )]
        limit: u64,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
}

pub(super) fn run(cmd: GateCmd, opts: StoreOptions, actor: &crate::audit::Actor) -> Result<()> {
    match cmd {
        GateCmd::Get {
            target,
            name,
            format,
        } => {
            let j = match &target.loc {
                Some(loc) => {
                    let s = Store::open_existing(loc, opts, None)?;
                    let required = s.required_suites(&name).map_err(coded)?;
                    crate::http::branches::gate_json_of(&name, &s, &required, None, None)
                        .map_err(coded)?
                }
                None => remote(&target, "GET", &name, "", None)?,
            };
            print(&j, &format, print_suites)
        }
        GateCmd::Set {
            target,
            name,
            suites,
            clear: _,
            format,
        } => {
            let suites: Vec<String> = suites.iter().map(|s| super::plain_iri(s)).collect();
            let j = match &target.loc {
                Some(loc) => {
                    let s = Store::open_existing(loc, opts, None)?;
                    let saved =
                        require_with(&s, &name, &suites, &Default::default()).map_err(coded)?;
                    audit_requirement(&s, &name, &saved, actor);
                    crate::http::branches::gate_json_of(&name, &s, &saved, None, None)
                        .map_err(coded)?
                }
                None => remote(
                    &target,
                    "PUT",
                    &name,
                    "",
                    Some(&json!({ "suites": suites })),
                )?,
            };
            print(&j, &format, print_suites)
        }
        GateCmd::Runs {
            target,
            name,
            after,
            limit,
            format,
        } => {
            let j = match &target.loc {
                Some(loc) => {
                    let s = Store::open_existing(loc, opts, None)?;
                    local_runs(&s, &name, after, limit as usize).map_err(coded)?
                }
                None => {
                    let after = after.map(|a| format!("&after={a}")).unwrap_or_default();
                    remote(
                        &target,
                        "GET",
                        &name,
                        &format!("/runs?limit={limit}{after}"),
                        None,
                    )?
                }
            };
            print(&j, &format, print_runs)
        }
    }
}

/// A local refusal with its stable code, as a server's answer gives it. A rejected write
/// stays as it is, since its findings are printed from the error.
pub(super) fn coded(e: sparkles::Error) -> anyhow::Error {
    if matches!(e, sparkles::Error::Rejected(_)) {
        return e.into();
    }
    anyhow::anyhow!("{}: {e}", e.code())
}

/// The `gate_requirement` audit event, as the server writes it for `PUT /api/v1/datasets/{ds}/branches/{name}/gate`.
fn audit_requirement(
    s: &Store,
    branch: &str,
    saved: &[sparkles::store::RequiredSuite],
    actor: &crate::audit::Actor,
) {
    let listed: Vec<J> = saved
        .iter()
        .map(|r| json!({ "suite": r.iri, "revision": r.revision }))
        .collect();
    actor.in_scope(|| {
        tracing::info!(
            target: "sparkles::audit",
            event = "gate_requirement",
            principal = %actor.principal(),
            dataset = %s.dataset_id(),
            branch = %branch,
            suites = %J::Array(listed),
            "required gate suites changed"
        );
    });
}

/// A page of run history in the form of `GET /api/v1/datasets/{ds}/branches/{branch}/gate/runs`.
fn local_runs(s: &Store, name: &str, after: Option<u64>, limit: usize) -> sparkles::Result<J> {
    let b = s.branch(name)?;
    let snap = b.snapshot();
    let page = runs_page(&snap, &b.branch_id().to_string(), after, limit, None, None)?;
    // the stored queries of every branch live at the owner's root
    let queries = sparkles::stored::Catalog::open_or_broken(s.root());
    let mut stale = Staleness::new(&snap, Some(&queries), None, None);
    let runs = page
        .runs
        .into_iter()
        .map(|r| {
            let changed = stale.of(&r)?;
            Ok(r.into_json(Some(&changed)))
        })
        .collect::<sparkles::Result<Vec<J>>>()?;
    Ok(json!({ "branch": name, "runs": runs, "next": page.next }))
}

/// Call a `/api/v1/datasets/{ds}/branches/{name}/gate` route. A refusal keeps the server's code, which tells a missing
/// branch, an unprotected one and a caller without `admin` apart.
#[cfg(feature = "auth")]
fn remote(target: &Target, method: &str, name: &str, rest: &str, body: Option<&J>) -> Result<J> {
    use crate::remote::JsonBody;
    use anyhow::{Context, bail};
    use std::io::Read;
    if !sparkles::branch::valid_name(name) {
        bail!("invalid branch name");
    }
    let (r, ds) = crate::cli::common::open_remote_dataset(
        target.server.as_deref(),
        target.dataset.as_deref(),
        target.insecure_http,
    )?;
    let mut request = r.req(
        reqwest::Method::from_bytes(method.as_bytes())?,
        &format!(
            "/api/v1/datasets/{ds}/branches/{}/gate{rest}",
            name.replace('/', "%2F")
        ),
    );
    if let Some(b) = body {
        request = request
            .header("content-type", "application/json")
            .body(b.to_string());
    }
    let answer = request
        .send()
        .with_context(|| format!("cannot reach {}", r.base))?;
    let status = answer.status();
    if status.is_success() || status == reqwest::StatusCode::UNAUTHORIZED {
        return r.check(Ok(answer), Some(ds))?.json_value();
    }
    let mut text = String::new();
    let _ = answer.take(64 << 10).read_to_string(&mut text);
    Err(refusal(status, &text))
}

/// The error of a refused request, with the server's code when its body gives one.
#[cfg(feature = "auth")]
pub(super) fn refusal(status: reqwest::StatusCode, body: &str) -> anyhow::Error {
    let j: J = serde_json::from_str(body).unwrap_or_default();
    match (j["code"].as_str(), j["error"].as_str()) {
        (Some(code), Some(error)) => anyhow::anyhow!("{status}: {code}: {error}"),
        (None, Some(error)) => anyhow::anyhow!("{status}: {error}"),
        _ => anyhow::anyhow!(
            "{status}: {}",
            body.trim().chars().take(300).collect::<String>()
        ),
    }
}

#[cfg(not(feature = "auth"))]
fn remote(_: &Target, _: &str, _: &str, _: &str, _: Option<&J>) -> Result<J> {
    crate::cli::common::remote_unavailable()
}

fn print(j: &J, format: &str, text: fn(&J)) -> Result<()> {
    if format == "json" {
        println!("{}", serde_json::to_string_pretty(j)?);
    } else {
        text(j);
    }
    Ok(())
}

fn str_of(j: &J) -> &str {
    j.as_str().unwrap_or_default()
}

fn print_suites(j: &J) {
    let _ = write_suites(&mut std::io::stdout().lock(), j);
}

fn write_suites(w: &mut impl std::io::Write, j: &J) -> std::io::Result<()> {
    use crate::cli::style::sanitize_inline;

    let suites = j["suites"].as_array().map_or(&[][..], Vec::as_slice);
    if suites.is_empty() {
        writeln!(
            w,
            "branch {} requires no gate suites",
            sanitize_inline(str_of(&j["branch"]))
        )?;
    }
    for s in suites {
        writeln!(
            w,
            "{:<8} <{}>  {}",
            sanitize_inline(str_of(&s["state"])),
            sanitize_inline(str_of(&s["suite"])),
            sanitize_inline(str_of(&s["revision"]))
        )?;
    }
    Ok(())
}

fn print_runs(j: &J) {
    let _ = write_runs(&mut std::io::stdout().lock(), j);
}

fn write_runs(w: &mut impl std::io::Write, j: &J) -> std::io::Result<()> {
    use crate::cli::style::sanitize_inline;

    let runs = j["runs"].as_array().map_or(&[][..], Vec::as_slice);
    if runs.is_empty() {
        writeln!(w, "no gate runs")?;
    }
    for r in runs {
        let overridden = &r["overridden"];
        let verdict = if r["passed"] == true {
            "passed"
        } else if overridden.is_object() {
            "overridden"
        } else {
            "failed"
        };
        writeln!(
            w,
            "{}  {verdict:<10}  <{}>  source commit {} onto commit {}{}",
            sanitize_inline(r["created"].as_str().unwrap_or("-")),
            sanitize_inline(str_of(&r["suite"])),
            sanitize_inline(&r["source"]["seq"].to_string()),
            sanitize_inline(&r["target"]["parent"].to_string()),
            if r["stale"] == true { "  (stale)" } else { "" }
        )?;
        if overridden.is_object() {
            writeln!(
                w,
                "  by {}: {:?}",
                sanitize_inline(str_of(&overridden["principal"])),
                str_of(&overridden["reason"])
            )?;
        }
    }
    if let Some(next) = j["next"].as_u64() {
        writeln!(w, "more runs with --after {next}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_suites_and_runs_sanitize_control_sequences() {
        let mut suites_buf = Vec::new();
        write_suites(
            &mut suites_buf,
            &json!({
                "branch": "main\x1b[31m",
                "suites": [{
                    "state": "ok\x1b[31m",
                    "suite": "urn:s\x1b]0;pwn\x07",
                    "revision": "r1\u{9b}1m"
                }]
            }),
        )
        .unwrap();
        let suites_text = String::from_utf8(suites_buf).unwrap();
        assert!(!suites_text.contains('\x1b'));
        assert!(!suites_text.contains('\x07'));
        assert!(!suites_text.contains('\u{9b}'));

        let mut runs_buf = Vec::new();
        write_runs(
            &mut runs_buf,
            &json!({
                "runs": [{
                    "created": "2026-01-01\x1b[31m",
                    "passed": false,
                    "suite": "urn:s\x1b]0;pwn\x07",
                    "source": { "seq": 3 },
                    "target": { "parent": 2 },
                    "overridden": {
                        "principal": "alice\u{9b}31m",
                        "reason": "urgent\x1b[31m"
                    }
                }]
            }),
        )
        .unwrap();
        let runs_text = String::from_utf8(runs_buf).unwrap();
        assert!(!runs_text.contains('\x1b'));
        assert!(!runs_text.contains('\x07'));
        assert!(!runs_text.contains('\u{9b}'));
    }
}
