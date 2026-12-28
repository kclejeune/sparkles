//! Native HTTP variants for commands whose original handlers open a local database.
//! Each route consumes only the operands it can represent on the wire.
use super::dispatch::{Args, switch, take};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn supports(path: &str) -> bool {
    matches!(
        path,
        "dataset stats"
            | "dataset compact"
            | "dataset archive import"
            | "graph schema"
            | "ai ask"
            | "ai ingest"
            | "backup repo add"
            | "backup repo remove"
            | "backup repo locks"
    ) || path.starts_with("branch snapshot ") && path != "branch snapshot gc"
        || path.starts_with("backup policy ")
        || path.starts_with("backup protected ")
        || path.starts_with("graph graphql ")
        || path.starts_with("graph algo ")
        || path.starts_with("index geo ")
        || matches!(
            path,
            "index text build" | "index text rebuild" | "index text disable" | "index text status"
        )
}

#[derive(clap::Args)]
pub(crate) struct Native {
    operation: String,
    #[arg(long)]
    server: String,
    #[arg(long)]
    dataset: Option<String>,
    #[arg(long)]
    insecure_http: bool,
    #[arg(last = true)]
    operands: Vec<std::ffi::OsString>,
}

fn argument(args: &mut Args, name: &str) -> Result<String> {
    ensure!(
        args.first()
            .is_some_and(|v| !v.as_encoded_bytes().starts_with(b"--")),
        "missing {name}"
    );
    args.remove(0)
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid {name}"))
}

fn segment(value: &str) -> Result<String> {
    ensure!(!matches!(value, "" | "." | ".."), "invalid resource name");
    Ok(super::common::percent_encode(value))
}

fn option(args: &mut Args, name: &str) -> Result<Option<String>> {
    take(args, name)?
        .map(|v| {
            v.into_string()
                .map_err(|_| anyhow::anyhow!("invalid {name}"))
        })
        .transpose()
}

fn document(path: &str) -> Result<Value> {
    Ok(serde_json::from_str(&super::common::read_text(
        Path::new(path),
    )?)?)
}

impl Native {
    pub(crate) fn run(self) -> Result<()> {
        let op = self.operation.as_str();
        let mut args = self.operands;
        let mut body = None;
        let mut archive = None;
        let mut output = None;
        let mut query = Vec::new();
        if let Some(format) = option(&mut args, "--format")? {
            ensure!(format == "json", "remote {op} requires JSON");
        }
        let base = if op.starts_with("backup ") {
            ensure!(
                self.dataset.is_none(),
                "server operation does not take --dataset"
            );
            "/api/v1/server/backups".to_string()
        } else {
            let ds = self
                .dataset
                .as_deref()
                .context("remote operation requires --dataset NAME")?;
            ensure!(sparkles::catalog::valid_name(ds), "invalid dataset name");
            format!("/api/v1/datasets/{ds}")
        };
        let (method, path) = match op {
            "dataset stats" => ("GET", "stats".into()),
            "dataset compact" => ("POST", "compact".into()),
            "dataset archive import" => {
                archive = Some(take(&mut args, "--file")?.context("missing --file FILE|-")?);
                let name = option(&mut args, "--to")?.context("missing --to NAME")?;
                ensure!(
                    sparkles::catalog::valid_name(&name),
                    "invalid destination dataset name"
                );
                sparkles::catalog::check_new_name(&name)?;
                query.push(("name".into(), name));
                ("POST", "clone".into())
            }
            "graph schema" => {
                let action = if switch(&mut args, "--profiles") {
                    "schema/profiles"
                } else if switch(&mut args, "--draft-shapes") {
                    "schema/shapes"
                } else if switch(&mut args, "--constraints") {
                    "schema/constraints"
                } else if let Some(range) = option(&mut args, "--diff")? {
                    let (from, to) = range.split_once("..").context("expected FROM..TO")?;
                    query.extend([("from".into(), from.into()), ("to".into(), to.into())]);
                    "schema/diff"
                } else {
                    "schema"
                };
                if let Some(graph) = option(&mut args, "--graph")? {
                    query.push(("graph".into(), graph));
                }
                ("GET", action.into())
            }
            "branch snapshot list" => ("GET", "snapshots".into()),
            "branch snapshot history" => ("GET", "settings/retention".into()),
            "branch snapshot create" => {
                let mut request = json!({"warm":switch(&mut args,"--warm")});
                for field in ["note", "at", "expires"] {
                    if let Some(v) = option(&mut args, &format!("--{field}"))? {
                        request[field] = v.into();
                    }
                }
                request["name"] = argument(&mut args, "snapshot name")?.into();
                body = Some(request);
                ("POST", "snapshots".into())
            }
            "branch snapshot delete" | "branch snapshot show" | "branch snapshot rebase" => {
                let name = segment(&argument(&mut args, "snapshot name")?)?;
                match op {
                    "branch snapshot delete" => ("DELETE", format!("snapshots/{name}")),
                    "branch snapshot rebase" => ("POST", format!("snapshots/{name}/rebase")),
                    _ => ("GET", format!("snapshots/{name}")),
                }
            }
            "graph graphql run" => {
                let file = option(&mut args, "--query")?.unwrap_or_else(|| "-".into());
                let mut request = json!({"query":super::common::read_text(Path::new(&file))?});
                if let Some(v) = option(&mut args, "--variables")? {
                    request["variables"] = serde_json::from_str(&v)?;
                }
                if let Some(v) = option(&mut args, "--operation")? {
                    request["operationName"] = v.into();
                }
                body = Some(request);
                ("POST", "graphql".into())
            }
            "graph graphql schema get" => (
                "GET",
                if switch(&mut args, "--api") {
                    "graphql/schema"
                } else {
                    "graphql/config"
                }
                .into(),
            ),
            "graph graphql schema versions" => ("GET", "graphql/config/versions".into()),
            "graph graphql schema draft" => ("GET", "graphql/config/draft".into()),
            "graph graphql schema delete" => ("DELETE", "graphql/config".into()),
            "graph graphql schema put" => {
                let file = argument(&mut args, "schema file")?;
                body = Some(if file.ends_with(".json") {
                    document(&file)?
                } else {
                    json!({"sdl":super::common::read_text(Path::new(&file))?})
                });
                ("PUT", "graphql/config".into())
            }
            "graph algo run" => {
                body = Some(if let Some(file) = option(&mut args, "--request")? {
                    document(&file)?
                } else {
                    json!({"algorithm":argument(&mut args,"algorithm")?})
                });
                ("POST", "algorithms/runs".into())
            }
            "graph algo export" => {
                output = take(&mut args, "--output")?;
                let mut request = json!({});
                if let Some(v) = option(&mut args, "--projection")? {
                    request["projection"] = v.into();
                }
                body = Some(request);
                ("POST", "algorithms/export".into())
            }
            "graph algo projections list" => ("GET", "algorithms/projections".into()),
            "graph algo projections get"
            | "graph algo projections put"
            | "graph algo projections delete" => {
                let name = segment(&argument(&mut args, "projection")?)?;
                let method = match op {
                    "graph algo projections put" => {
                        body = Some(document(
                            &option(&mut args, "--definition")?
                                .context("missing --definition FILE")?,
                        )?);
                        "PUT"
                    }
                    "graph algo projections delete" => "DELETE",
                    _ => "GET",
                };
                (method, format!("algorithms/projections/{name}"))
            }
            "ai ask" => {
                body = Some(json!({"question":argument(&mut args,"question")?}));
                ("POST", "ai/asks".into())
            }
            "ai ingest" => {
                let mode = option(&mut args, "--mode")?.unwrap_or_else(|| "branch".into());
                let file = argument(&mut args, "document")?;
                body = Some(
                    json!({"mode":mode,"text":super::common::read_text(Path::new(&file))?,"extract":!switch(&mut args,"--no-extract")}),
                );
                ("POST", "ai/ingestions".into())
            }
            "backup policy list" => ("GET", "policies".into()),
            "backup policy preview" => {
                let tz = option(&mut args, "--tz")?.unwrap_or_else(|| "UTC".into());
                let count = option(&mut args, "--count")?
                    .map(|s| s.parse::<usize>())
                    .transpose()?
                    .unwrap_or(5);
                body = Some(
                    json!({"schedule":argument(&mut args,"schedule")?,"timezone":tz,"count":count}),
                );
                ("POST", "policies/preview".into())
            }
            "backup policy show" | "backup policy history" | "backup policy run" => {
                let name = segment(&argument(&mut args, "policy")?)?;
                match op {
                    "backup policy run" => ("POST", format!("policies/{name}/run")),
                    "backup policy history" => ("GET", format!("policies/{name}/runs")),
                    _ => ("GET", format!("policies/{name}")),
                }
            }
            "backup repo add" => {
                let path = option(&mut args, "--path")?.context("missing --path")?;
                body = Some(
                    json!({"name":argument(&mut args,"repository")?,"type":"local","path":path}),
                );
                ("POST", "repositories".into())
            }
            "backup repo remove" => {
                let name = segment(&argument(&mut args, "repository")?)?;
                ("DELETE", format!("repositories/{name}"))
            }
            "backup repo locks" => {
                let lock = option(&mut args, "--break")?;
                let name = segment(&argument(&mut args, "repository")?)?;
                match lock {
                    Some(id) => (
                        "DELETE",
                        format!("repositories/{name}/locks/{}", segment(&id)?),
                    ),
                    None => ("GET", format!("repositories/{name}/locks")),
                }
            }
            "backup protected export" | "backup protected check" | "backup protected restore" => {
                let repo = segment(&option(&mut args, "--repo")?.context("missing --repo")?)?;
                let name = segment(&option(&mut args, "--name")?.context("missing --name")?)?;
                let path = format!("repositories/{repo}/protected/{name}");
                if op == "backup protected export" {
                    ("GET", path)
                } else {
                    let inventory = document(
                        &option(&mut args, "--inventory")?.context("missing --inventory")?,
                    )?;
                    if op == "backup protected restore" {
                        let target = option(&mut args, "--to")?.context("missing --to")?;
                        body = Some(json!({"inventory":inventory,"target":target}));
                        ("POST", format!("{path}/restore"))
                    } else {
                        body = Some(inventory);
                        ("POST", format!("{path}/check"))
                    }
                }
            }
            _ if op.starts_with("index ") => {
                let (_, rest) = op.split_once(' ').unwrap();
                let (kind, action) = rest.split_once(' ').unwrap();
                let path = format!("indexes/{kind}");
                match action {
                    "status" => ("GET", path),
                    "build" => ("PUT", path),
                    "rebuild" => ("POST", format!("{path}/rebuild")),
                    "disable" => ("DELETE", path),
                    _ => bail!("unsupported index operation"),
                }
            }
            _ => bail!("unsupported remote operation"),
        };
        ensure!(args.is_empty(), "unsupported arguments for remote {op}");
        let mut url = format!("{base}/{path}");
        if !query.is_empty() {
            url.push('?');
            url.push_str(&super::common::encode_query_pairs(&query));
        }
        #[cfg(feature = "auth")]
        {
            let remote = crate::remote::Remote::open(Some(&self.server), self.insecure_http)?;
            let mut req = remote.req(reqwest::Method::from_bytes(method.as_bytes())?, &url);
            if let Some(file) = archive {
                let payload = if file == "-" {
                    reqwest::blocking::Body::new(std::io::stdin())
                } else {
                    std::fs::File::open(file)?.into()
                };
                req = req
                    .header("content-type", sparkles::cloning::ARCHIVE_MEDIA_TYPE)
                    .body(payload);
            } else if let Some(json) = body {
                req = req
                    .header("content-type", "application/json")
                    .body(json.to_string());
            }
            let mut response = remote.check(req.send(), self.dataset.as_deref())?;
            if let Some(file) = output.filter(|f| f != "-") {
                let stage =
                    crate::tools::out_file::OutFile::create(Path::new(&file), std::iter::empty())?;
                std::io::copy(&mut response, &mut stage.file()?)?;
                stage.commit()?;
            } else if response.status() == reqwest::StatusCode::NO_CONTENT {
                let mut receipt = json!({});
                super::report::envelope(&mut receipt, op, "ok");
                super::report::line(&mut std::io::stdout().lock(), &receipt)?;
            } else {
                std::io::copy(&mut response, &mut std::io::stdout().lock())?;
            }
            Ok(())
        }
        #[cfg(not(feature = "auth"))]
        {
            let _ = (method, url, body, archive, output);
            super::common::remote_unavailable()
        }
    }
}
