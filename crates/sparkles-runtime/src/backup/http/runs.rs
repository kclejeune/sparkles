//! Server-admin tasks for atomic repository runs and repository transfer.
use super::*;
use sparkles_backup::{CopyOptions, CreateOptions, Ctl};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    repository: Option<String>,
    name: Option<String>,
    #[serde(alias = "message")]
    note: Option<String>,
    datasets: Option<J>,
    #[serde(default)]
    include_history: bool,
}

fn invalid(message: &str) -> Fail {
    BackupError::new(Code::InvalidRequest, message).into()
}

pub(super) async fn server(State(st): St, body: Bytes) -> Res {
    let request: Request = parse(&body)?;
    let repo = request
        .repository
        .clone()
        .ok_or_else(|| invalid("missing repository"))?;
    start(st, repo, request, true).await
}

pub(super) async fn datasets(State(st): St, Path(repo): Path<String>, body: Bytes) -> Res {
    let request: Request = parse(&body)?;
    if request.repository.as_ref().is_some_and(|r| r != &repo) || request.datasets.is_none() {
        return Err(invalid(
            "expected datasets and the repository named in the path",
        ));
    }
    start(st, repo, request, false).await
}

async fn start(st: Arc<AppState>, repo: String, request: Request, server: bool) -> Res {
    let b = backups(&st)?;
    writable_repo(&b.registry.config(&repo)?)?;
    let name = request.name.unwrap_or_else(|| {
        layout::default_backup_name(if server { "server" } else { "run" }, chrono::Utc::now())
    });
    if !layout::valid_backup_name(&name) {
        return Err(invalid("invalid run name"));
    }
    let names = match request.datasets.unwrap_or_else(|| json!("*")) {
        J::String(s) if s == "*" => {
            if !st.unavailable_datasets().is_empty() {
                return Err(invalid("some datasets are unavailable"));
            }
            st.datasets().into_keys().collect::<Vec<_>>()
        }
        J::Array(a) => a
            .into_iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("expected dataset names"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(invalid("datasets must be '*' or an array of names")),
    };
    if (!server && names.is_empty())
        || names.iter().collect::<std::collections::HashSet<_>>().len() != names.len()
    {
        return Err(invalid("empty or duplicate dataset selection"));
    }
    let members = names
        .iter()
        .map(|n| st.get(n).ok_or_else(|| no_such_dataset(n)))
        .collect::<Result<Vec<_>, _>>()?;
    let r = b.open_repo(&repo).await?;
    let admission = b.admit()?;
    let id = st.next_task_id();
    let mut claims = vec![b.claim(
        &id,
        ClaimSpec {
            repo: Some(repo.clone()),
            ..Default::default()
        },
    )?];
    for n in names {
        claims.push(b.claim(
            &id,
            ClaimSpec {
                create: Some((n, repo.clone())),
                ..Default::default()
            },
        )?);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let app = st.clone();
    let task = st.start_task_opts(
        id,
        "backup-create",
        "",
        Some(&name.clone()),
        true,
        move |h| {
            let _held = (admission, claims);
            let _slot = b.slots.acquire(h, Some(tx)).map_err(ops::task_error)?;
            let opts = CreateOptions {
                name,
                note: request.note,
                min_free_disk_bytes: app.limits.min_free_disk_bytes,
                ctl: Ctl::from(h.control()),
                ..Default::default()
            };
            let create = || {
                let mut sources = Vec::with_capacity(members.len());
                for ds in &members {
                    let source = ops::capture_member(&app, &b, ds, &opts, request.include_history)?;
                    sources.push(source);
                }
                let root = server.then_some(app.data_dir.as_path());
                b.block_on(r.create_run_with_config(sources, root, &opts, || {
                    app.settings.backup_config(&app)
                }))?
            };
            let report = create();
            // whether it succeeded or not, as after a backup of one dataset
            b.refresh_later(&repo);
            let report = report.map_err(ops::task_error)?;
            h.set_detail(serde_json::to_value(&report)?);
            Ok(format!(
                "backed up {} datasets into {repo}/{}",
                members.len(),
                report.name
            ))
        },
    );
    Ok(accepted(started_task(&st, task, rx).await, None))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CopyRequest {
    destination: String,
    #[serde(default)]
    names: Vec<String>,
    dataset: Option<String>,
    since: Option<String>,
    #[serde(default)]
    allow_plaintext_destination: bool,
}

pub(super) async fn copy(State(st): St, Path(repo): Path<String>, body: Bytes) -> Res {
    let b = backups(&st)?;
    let req: CopyRequest = parse(&body)?;
    writable_repo(&b.registry.config(&req.destination)?)?;
    let src = b.open_repo(&repo).await?;
    let dst = b.open_repo(&req.destination).await?;
    if src.id() == dst.id() {
        return Err(invalid("source and destination must differ"));
    }
    src.check_read_capability().await?;
    let admission = b.admit()?;
    let id = st.next_task_id();
    let claims = [&repo, &req.destination]
        .into_iter()
        .map(|r| {
            b.claim(
                &id,
                ClaimSpec {
                    repo: Some(r.clone()),
                    ..Default::default()
                },
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = st.start_task_opts(id, "backup-copy", "", Some(&repo), true, move |h| {
        let _held = (admission, claims);
        let _slot = b.slots.acquire(h, Some(tx)).map_err(ops::task_error)?;
        let options = CopyOptions {
            names: req.names,
            dataset: req.dataset,
            since: req.since,
            allow_plaintext_destination: req.allow_plaintext_destination,
            ctl: Ctl::from(h.control()),
        };
        let report = b.block_on(src.copy_to(&dst, &options)).and_then(|r| r);
        // a copy that fails may have written some of the backups
        b.refresh_later(&req.destination);
        let report = report.map_err(ops::task_error)?;
        h.set_detail(serde_json::to_value(&report)?);
        Ok(format!("copied {} backups", report.copied.len()))
    });
    Ok(accepted(started_task(&st, task, rx).await, None))
}
