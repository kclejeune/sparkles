//! Remote writes with explicit capability discovery and bounded replies.
use super::{Remote, ds_path, with_message};
use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::{Body, RequestBuilder, Response, multipart};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value as J, json};
use sparkles::codec::Codec;
use sparkles::io::{RdfSyntax, Source, SourceData};
use std::fs::File;
use std::io::{Read, Seek, Write};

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

/// Whether `doc` has a `POST` operation of `route` with `dryRun` among its query
/// parameters, its own or those of its path. A header of that name, or a reference that
/// leads nowhere, is no preview.
fn advertises_dry_run(doc: &J, route: &str) -> bool {
    let path = &doc["paths"][route];
    let operation = &path["post"];
    let shared = &doc["components"]["parameters"];
    operation.is_object()
        && [&operation["parameters"], &path["parameters"]]
            .into_iter()
            .filter_map(J::as_array)
            .flatten()
            .any(|p| {
                let p = p["$ref"]
                    .as_str()
                    .and_then(|r| r.strip_prefix("#/components/parameters/"))
                    .map_or(p, |name| &shared[name]);
                p["name"] == "dryRun" && p["in"] == "query"
            })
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
        advertises(&remote, "/{ds}/update", PREVIEW)?,
        "server does not advertise update previews"
    );
    let ds = &target.dataset;
    let mut path = format!("/{}/update?changes={changes}", ds_path(ds));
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
    let (doc, preview, admitted) = read_preview(&remote, with_message(req, message), ds)?;
    let (name, branch) = ds.split_once('@').unwrap_or((ds, "main"));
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

/// Preview `POST /api/v1/datasets/{ds}/reasoning` with `request` as its body, and return the server's
/// preview document. A server that does not advertise the dry run would materialize the
/// inferences, so nothing is sent to one.
pub fn preview_reasoning(server: &str, insecure: bool, dataset: &str, request: &J) -> Result<J> {
    let remote = Remote::open(Some(server), insecure)?;
    ensure!(
        advertises_dry_run(&description(&remote)?, "/api/v1/datasets/{ds}/reasoning"),
        "server does not advertise reasoning previews"
    );
    let (name, branch) = dataset.split_once('@').unwrap_or((dataset, "main"));
    let mut path = format!("/api/v1/datasets/{}/reasoning?dryRun=true", ds_path(name));
    if branch != "main" {
        path.push_str(&format!("&branch={}", ds_path(branch)));
    }
    let req = remote
        .req(Method::POST, &path)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("sparkles-dry-run", "true")
        .body(request.to_string());
    Ok(read_preview(&remote, req, dataset)?.0)
}

/// Send a dry run and check that its answer is one: the marker, the target, and an
/// outcome that agrees with the status. The flag tells whether the write was admitted.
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

struct Input<'a> {
    source: &'a Source,
    file: File,
    codec: Codec,
}

impl<'a> Input<'a> {
    fn open(source: &'a Source) -> Result<Self> {
        let SourceData::File(path) = &source.data else {
            bail!("remote load requires a file");
        };
        let file = File::open(path)?;
        ensure!(file.metadata()?.is_file(), "expected a regular file");
        let codec = source.codec()?;
        ensure!(codec.supported(), "built without {codec}");
        Ok(Self {
            source,
            file,
            codec,
        })
    }

    fn part(self, bases: &mut std::collections::HashSet<url::Url>) -> Result<multipart::Part> {
        let extension = match self.source.format {
            RdfSyntax::Rdf(f) => f.file_extension(),
            RdfSyntax::Jena(f) => f.file_extension(),
            RdfSyntax::OwlFunctional => "ofn",
        };
        // Supply only the original basename. The server uses it as the
        // document IRI, independently of the suffix used for decoding.
        let original = std::path::Path::new(&self.source.name)
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid upload filename")?;
        let mut location = url::Url::parse("file:///")?;
        location
            .path_segments_mut()
            .expect("file URL")
            .push(original);
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_LOCATION,
            location.as_str().parse()?,
        );
        ensure!(
            bases.insert(location),
            "duplicate multipart document base for {original:?}. Use distinct filenames"
        );
        let name = if RdfSyntax::from_path(original.as_ref()) == Some(self.source.format) {
            format!(
                "{}{}",
                Codec::strip_extension(original),
                self.codec.extension()
            )
        } else {
            // Converted tables are already RDF, whatever their original suffix.
            format!("input.{extension}{}", self.codec.extension())
        };
        let length = self.file.metadata()?.len();
        Ok(multipart::Part::reader_with_length(self.file, length)
            .headers(headers)
            .file_name(name)
            .mime_str(self.source.format.media_type())?)
    }

    fn single(self, remote: &Remote, ds: &str) -> Result<RequestBuilder> {
        let mut path = format!("/{}/data?receipt=true", ds_path(ds));
        if let Some(graph) = &self.source.graph {
            path.push_str(&format!("&graph={}", ds_path(graph.as_str())));
        } else if !self.source.format.supports_datasets() {
            path.push_str("&default");
        }
        let mut req = remote
            .req(Method::POST, &path)
            .header("content-type", self.source.format.media_type());
        let mut file = self.file;
        if let Some(encoding) = self.codec.content_encoding() {
            req = req.header("content-encoding", encoding);
        } else if self.codec != Codec::None {
            let mut tmp = tempfile::tempfile()?;
            std::io::copy(&mut self.codec.reader(file, None)?, &mut tmp)?;
            tmp.rewind()?;
            file = tmp;
        }
        Ok(req.body(Body::from(file)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    dataset_id: uuid::Uuid,
    branch_id: Option<uuid::Uuid>,
    committed: bool,
    commit: Commit,
    count: Option<u64>,
    input_count: Option<u64>,
}

#[derive(Deserialize)]
struct Commit {
    seq: u64,
}

impl Receipt {
    /// Concurrent commits can move the head between uploads. Only a no-op
    /// can report the same head as the preceding confirmed write.
    fn check_after(&self, previous: &Self) -> Result<()> {
        ensure!(
            self.dataset_id == previous.dataset_id,
            "dataset identity changed during load"
        );
        ensure!(
            self.branch_id == previous.branch_id,
            "branch identity changed during load"
        );
        ensure!(
            self.commit.seq > previous.commit.seq
                || (!self.committed && self.commit.seq == previous.commit.seq),
            "inconsistent commit sequence during load"
        );
        Ok(())
    }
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

fn receipt(response: Response, dataset: &str, branch: &str) -> Result<Receipt> {
    let headers = response.headers().clone();
    let doc = document(response)?;
    check_target(&doc, dataset, branch)?;
    ensure!(
        headers
            .get_all("sparkles-dry-run")
            .iter()
            .all(|v| v == "false")
            && doc.get("dryRun").is_none_or(|v| v == false),
        "unexpected dry run"
    );
    if let Some(reference) = doc["commit"].get("ref") {
        let seq = doc["commit"]["seq"]
            .as_u64()
            .context("missing commit sequence")?;
        ensure!(
            reference.as_str() == Some(format!("commit:{seq}").as_str()),
            "inconsistent commit reference"
        );
    }
    let mut r: Receipt = serde_json::from_value(doc)?;
    for value in headers.get_all("sparkles-branch-id") {
        let id = uuid::Uuid::parse_str(value.to_str()?)?;
        ensure!(
            *r.branch_id.get_or_insert(id) == id,
            "inconsistent sparkles-branch-id"
        );
    }
    for (key, expected) in [
        ("sparkles-commit", r.commit.seq.to_string()),
        ("sparkles-branch", branch.to_string()),
        ("sparkles-dataset-id", r.dataset_id.to_string()),
    ] {
        for value in headers.get_all(key) {
            ensure!(value == expected.as_str(), "inconsistent {key}");
        }
    }
    Ok(r)
}

/// Open all inputs and construct every request before sending the first
/// write. Never downgrade or replay after attempting an atomic upload.
pub fn load_sources(
    server: Option<&str>,
    insecure: bool,
    dataset: &str,
    sources: &[Source],
    message: Option<&str>,
) -> Result<()> {
    let first = sources.first().context("no files given")?;
    ensure!(
        sources.iter().all(|s| s.graph == first.graph),
        "a load must target one graph or dataset"
    );
    let inputs = sources
        .iter()
        .map(|s| Input::open(s).with_context(|| s.name.clone()))
        .collect::<Result<Vec<_>>>()?;
    let remote = Remote::open(server, insecure)?;
    let atomic = sources.len() > 1 && advertises(&remote, "/{ds}/upload", "multipart/form-data")?;
    let requests = if atomic {
        let mut form = multipart::Form::new();
        let mut bases = std::collections::HashSet::new();
        for input in inputs {
            form = form.part("file", input.part(&mut bases)?);
        }
        let mut path = format!("/{}/upload?receipt=true", ds_path(dataset));
        if let Some(graph) = &first.graph {
            path.push_str(&format!("&graph={}", ds_path(graph.as_str())));
        }
        vec![remote.req(Method::POST, &path).multipart(form)]
    } else {
        // A legacy server commits files separately. Detect malformed files
        // and broken compressed streams before it can commit a prefix.
        if sources.len() > 1 {
            for source in sources {
                sparkles::io::parse_source_into(source, |_| Ok(()))
                    .with_context(|| source.name.clone())?;
            }
        }
        inputs
            .into_iter()
            .map(|input| input.single(&remote, dataset))
            .collect::<Result<Vec<_>>>()?
    };
    let names: Vec<_> = sources.iter().map(|s| s.name.as_str()).collect();
    let (ds, branch) = dataset.split_once('@').unwrap_or((dataset, "main"));
    let graph = first.graph.as_ref().map_or("dataset", |g| g.as_str());
    let target = format!("{} /{ds} @ {branch} · {graph}", remote.base);
    let mut previous = None;
    for (i, req) in requests.into_iter().enumerate() {
        let end = if atomic { names.len() } else { i + 1 };
        let current = &names[i..end];
        let unknown = || {
            format!(
                "{target} · receipt unknown for {current:?} · completed {:?} · pending {:?} · check the server before retrying",
                &names[..i],
                &names[end..]
            )
        };
        let response = with_message(req, message)
            .header("accept", "application/json")
            .send()
            .with_context(unknown)?;
        let client_error = response.status().is_client_error();
        let response = remote.check(Ok(response), Some(dataset)).with_context(|| {
            if client_error {
                format!(
                    "{target} · failed {current:?} · completed {:?} · pending {:?}",
                    &names[..i],
                    &names[i..]
                )
            } else {
                unknown()
            }
        })?;
        let receipt = receipt(response, ds, branch).with_context(unknown)?;
        if let Some(last) = &previous {
            receipt.check_after(last).with_context(unknown)?;
        }
        let added = receipt
            .count
            .map(|n| format!(" {n} quads"))
            .unwrap_or_default();
        let input = receipt
            .input_count
            .map(|n| format!(" from {n} input quads"))
            .unwrap_or_default();
        let kind = if receipt.committed {
            "commit"
        } else {
            "unchanged head"
        };
        eprintln!(
            "{target} · loaded{added}{input} · {current:?} · {kind} {}:{}",
            receipt.dataset_id, receipt.commit.seq
        );
        previous = Some(receipt);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_load_receipts_follow_one_branch_and_allow_intervening_commits() {
        let receipt = |seq, committed, branch_id| Receipt {
            dataset_id: uuid::Uuid::nil(),
            branch_id,
            committed,
            commit: Commit { seq },
            count: None,
            input_count: None,
        };
        let branch = Some(uuid::Uuid::from_u128(1));
        let last = receipt(7, true, branch);
        for committed in [true, false] {
            assert!(receipt(6, committed, branch).check_after(&last).is_err());
            assert_eq!(
                receipt(7, committed, branch).check_after(&last).is_ok(),
                !committed
            );
            assert!(receipt(11, committed, branch).check_after(&last).is_ok());
            assert!(
                receipt(8, committed, Some(uuid::Uuid::from_u128(2)))
                    .check_after(&last)
                    .is_err()
            );
        }
        let max = receipt(u64::MAX, true, None);
        assert!(max.check_after(&max).is_err());
        assert!(receipt(u64::MAX, false, None).check_after(&max).is_ok());
    }
}
