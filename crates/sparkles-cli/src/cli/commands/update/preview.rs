//! Only send a preview to a server advertising the native preview media type.
//! Check the response status, headers and target before reporting the outcome.
use crate::remote::Remote;
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Method, StatusCode,
    blocking::{RequestBuilder, Response},
};
use serde::Deserialize;
use serde_json::{Value as J, json};
use std::io::{Read, Write};

const PREVIEW: &str = "application/vnd.sparkles.update-preview+json";
const MAX_REPLY: u64 = 16 << 20;

fn document(mut response: Response) -> Result<J> {
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_REPLY + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_REPLY,
        "reply exceeds {MAX_REPLY} bytes"
    );
    serde_json::from_slice(&bytes).context("invalid JSON reply")
}

/// The server's OpenAPI description, `Null` when it serves none.
fn description(remote: &Remote) -> Result<J> {
    let response = remote.req(Method::GET, "/api/v1/openapi.json").send()?;
    if matches!(
        response.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) {
        return Ok(J::Null);
    }
    let doc = document(remote.check(Ok(response), None)?)?;
    ensure!(doc["paths"].is_object(), "invalid OpenAPI description");
    Ok(doc)
}

fn advertises(remote: &Remote, route: &str, media: &str) -> Result<bool> {
    let doc = description(remote)?;
    Ok(doc["paths"][route]["post"]["requestBody"]["content"][media].is_object())
}

#[derive(Deserialize)]
struct Change {
    graph: J,
    inserted: u64,
    deleted: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    dry_run: bool,
    committed: bool,
    would_commit: bool,
    head: u64,
    outcome: String,
    graphs: Vec<Change>,
}

pub fn preview_update(
    target: crate::remote::RemoteTarget,
    update: &str,
    message: Option<&str>,
    aggregate_errors: Option<&str>,
    changes: u32,
    as_json: bool,
) -> Result<bool> {
    let remote = Remote::open_base(target.base)?;
    ensure!(
        advertises(&remote, "/api/v1/datasets/{ds}/update", PREVIEW)?,
        "server does not advertise update previews"
    );
    let ds = &target.dataset;
    let (name, branch) = ds.split_once('@').unwrap_or((ds, "main"));
    let mut path = format!(
        "/api/v1/datasets/{}/update?changes={changes}",
        crate::cli::common::percent_encode(name)
    );
    if branch != "main" {
        path.push_str("&branch=");
        path.push_str(&crate::cli::common::percent_encode(branch));
    }
    if let Some(mode) = aggregate_errors {
        path.push_str(&format!("&aggregate-errors={mode}"));
    }
    let req = remote
        .req(Method::POST, &path)
        .header("content-type", PREVIEW)
        .header("accept", "application/json")
        // A legacy form decoder must never see an update selector in the payload.
        .body(
            json!({"previewUpdate":update})
                .to_string()
                .replace('&', r"\u0026"),
        );
    let req = if let Some(m) = message {
        req.header(
            "sparkles-commit-message",
            crate::remote::client::message_header(m),
        )
    } else {
        req
    };
    let (doc, preview, admitted) = read_preview(&remote, req, ds)?;
    let mut out = std::io::stdout().lock();
    if as_json {
        writeln!(out, "{doc}")?;
    } else {
        writeln!(
            out,
            "{} /{name} @ {branch} · head {} · {} (dry run)",
            remote.base, preview.head, preview.outcome
        )?;
        for change in preview.graphs {
            writeln!(
                out,
                "{} · inserted {} · deleted {}",
                change.graph.as_str().unwrap_or("default graph"),
                change.inserted,
                change.deleted
            )?;
        }
        if let Some(error) = doc["error"].as_str() {
            writeln!(out, "{error}")?;
        }
    }
    out.flush()?;
    Ok(admitted)
}

fn read_preview(remote: &Remote, req: RequestBuilder, ds: &str) -> Result<(J, Preview, bool)> {
    let response = req.send()?;
    if !response
        .headers()
        .get("sparkles-dry-run")
        .is_some_and(|v| v == "true")
    {
        remote.check(Ok(response), Some(ds))?;
        bail!("server did not confirm a dry run");
    }
    let status = response.status();
    let outcome = response.headers().get("sparkles-dry-run-outcome").cloned();
    let json = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"));
    let doc = document(response)?;
    let (name, branch) = ds.split_once('@').unwrap_or((ds, "main"));
    check_target(&doc, name, branch)?;
    let preview: Preview =
        serde_json::from_value(doc.clone()).context("invalid preview summary")?;
    let expected = match preview.outcome.as_str() {
        "commit" if preview.would_commit => StatusCode::OK,
        "no-change" if !preview.would_commit => StatusCode::OK,
        "rejected" => StatusCode::UNPROCESSABLE_ENTITY,
        "precondition-failed" => StatusCode::PRECONDITION_FAILED,
        "storage-refused" => StatusCode::INSUFFICIENT_STORAGE,
        _ => bail!("invalid preview outcome"),
    };
    ensure!(
        preview.dry_run
            && !preview.committed
            && status == expected
            && json
            && outcome.is_some_and(|value| value == preview.outcome.as_str())
            && (status.is_success() || doc["error"].is_string())
            && preview
                .graphs
                .iter()
                .all(|g| g.graph.is_null() || g.graph.is_string()),
        "invalid preview summary"
    );
    Ok((doc, preview, status.is_success()))
}

fn check_target(doc: &J, dataset: &str, branch: &str) -> Result<()> {
    if let Some(name) = doc.get("dataset") {
        ensure!(
            name == dataset
                || name.as_str().and_then(|s| s.split_once('@')) == Some((dataset, branch)),
            "inconsistent dataset"
        );
    }
    if let Some(name) = doc.get("branch") {
        ensure!(name == branch, "inconsistent branch");
    }
    Ok(())
}
