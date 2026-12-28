//! Background task inspection/cancellation, N-Quads backup, and path redaction.

use super::*;

pub use sparkles_runtime::http::tasks_ctx::{redact_json_paths, redact_paths, task_start_check};

/// The compression level a `/$/backup` may ask for: gzip 0-9, zstd 1-19 (the levels
/// above need far more memory per thread), brotli 0-11; LZ4 and uncompressed have none.
fn backup_level(codec: sparkles::codec::Codec, level: Option<&str>) -> ApiResult<Option<i32>> {
    use sparkles::codec::Codec;
    let Some(l) = level else {
        return Ok(None);
    };
    let range = match codec {
        Codec::Gzip | Codec::Xz => 0..=9,
        Codec::Bzip2 => 1..=9,
        Codec::Zstd => 1..=19,
        Codec::Brotli => 0..=11,
        Codec::Lz4 | Codec::None => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("compression {codec} takes no level"),
            ));
        }
    };
    match l.trim().parse::<i32>() {
        Ok(n) if range.contains(&n) => Ok(Some(n)),
        _ => Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "level must be an integer from {} to {} for {codec}",
                range.start(),
                range.end()
            ),
        )),
    }
}

/// A backup file being written: stops (an I/O error) once the file system would keep
/// less than `reserve` free (reserved in 64 MiB windows) or the task is
/// cancelled.
struct GuardedFile<W> {
    inner: W,
    dir: std::path::PathBuf,
    reserve: Option<u64>,
    window: body::DiskWindow,
    cancel: Arc<AtomicBool>,
}

impl<W: std::io::Write> std::io::Write for GuardedFile<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::other("cancelled"));
        }
        self.window
            .admit_buffered(&self.dir, self.reserve, buf.len(), &mut self.inner)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// `POST /$/backup/{ds}[?compression=gzip|zstd|brotli|lz4|none&level=N]`: an N-Quads
/// backup in `backups/`, zstd by default (`compression=gzip` writes Fuseki's `.nq.gz`).
/// One per dataset at a time; `507` when the data directory's file system keeps less
/// than `--min-free-disk-mb` free, and the task fails once writing would go below it.
pub async fn backup(
    State(st): St,
    Path(name): Path<String>,
    uri: Uri,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if !body.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "a dump request requires an empty body",
        ));
    }
    use sparkles::codec::{Codec, Level};
    use sparkles_runtime::resources::export::{self, DatasetCut, Versions};
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let codec = match params.get("compression") {
        Some(c) => Codec::parse(c)?,
        None => Codec::dump_default(),
    };
    let level = backup_level(codec, params.get("level"))?.map(Level);
    let at = history::at_param(&params)?;
    let (cancel, _cancel_guard) = cancel_on_drop();
    let (snap, historical, warning) = blocking({
        let st = st.clone();
        let ds = ds.clone();
        move || {
            let opts = query_options(&st, &ds, &params);
            let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
            let main = ds.main();
            let cut = DatasetCut {
                name: &ds.name,
                main: &main.as_deref().unwrap_or(&ds).store,
                selected: &ds.store,
                commit: snap.commit,
                versions: if resolved.as_ref().is_some_and(|r| r.historical) {
                    Versions::Historical
                } else {
                    Versions::Current
                },
            };
            let control = export::CheckControl {
                cancel: Some(&cancel),
                deadline: opts
                    .deadline
                    .or_else(|| opts.timeout.map(|t| std::time::Instant::now() + t)),
            };
            let catalog = export::read(&st.resources);
            let blocked = cut.blocked_with(
                &st.resources,
                catalog.as_deref(),
                &mut export::snapshot_coverage(&snap, None, export::GraphSelection::All),
                None,
                control,
            )?;
            Ok((
                snap,
                at.is_some(),
                export::http(st.license_policy, blocked, "backup-nquads")?,
            ))
        }
    })
    .await?;
    task_start_check(&st, Some("backup"), &name)?;
    let data_dir = st.data_dir.clone();
    let dir = data_dir.join("backups");
    let reserve = st.limits.min_free_disk_bytes;
    // The backup directory can be a separate mount. Keep the first
    // reservation from the HTTP preflight through the first task write.
    std::fs::create_dir_all(&dir).map_err(sparkles::Error::Io)?;
    let mut window = body::DiskWindow::default();
    window.admit(&dir, reserve, 0)?;
    // a quarter of the cores (zstd only), at most 4: backups never take the machine
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get() / 4)
        .clamp(1, 4);
    let id = st.next_task_id();
    let scope = sparkles_runtime::state::BranchScope::of(&ds);
    let task = st.start_task_on(id, "backup", &name, scope, None, true, move |h| {
        let ctl = h.control();
        let t = std::time::Instant::now();
        let ts = sparkles::builder::now_rfc3339().replace(':', "-");
        let at_part = if historical {
            format!("_commit-{}", snap.commit)
        } else {
            String::new()
        };
        let path = dir.join(format!("{}_{ts}{at_part}.nq{}", ds.name, codec.extension()));
        // written under a temporary name, so a failed backup leaves no partial file
        let tmp = sparkles_runtime::http::tasks_ctx::stage_backup(&data_dir)?;
        let out = GuardedFile {
            inner: std::io::BufWriter::new(tmp.as_file()),
            dir: dir.clone(),
            reserve,
            window,
            cancel: ctl.cancel.flag(),
        };
        let written = (|| -> sparkles::Result<()> {
            let mut w = codec.writer(out, level, threads)?;
            sparkles::store::dump_snapshot_with(&snap.without_cache_fill(), &mut w, &ctl)?;
            w.finish()?;
            Ok(())
        })();
        ctl.check()?;
        written?;
        tmp.as_file().sync_all()?;
        ctl.check()?;
        ds.store.failpoint("http-backup-publish");
        h.begin_publication()?;
        tmp.persist(&path)?;
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        Ok(format!(
            "backup written to {} ({}, {codec}, {:.1} s)",
            path.display(),
            sparkles::error::human_bytes(size),
            t.elapsed().as_secs_f64()
        ))
    });
    let prefix = if uri.path().starts_with("/api/v1/") {
        "/api/v1/server/tasks"
    } else {
        "/$/tasks"
    };
    Ok(warning.response(
        (
            StatusCode::ACCEPTED,
            [(header::LOCATION, format!("{prefix}/{}", task.id))],
            Json(task),
        )
            .into_response(),
    ))
}

/// The figures of the cache of view-only algorithm runs, for `/metrics`.
pub fn algo_view_metrics(out: &mut String) {
    algo::view::metrics(out);
}

/// Whether the branches that task `t` started on are still listed under their names, in
/// the same dataset. `false` once the dataset or a branch was removed, replaced or
/// renamed: a grant on the name then covers other data. `true` for a task without
/// recorded branches.
fn branches_current(st: &AppState, t: &sparkles_runtime::state::Task) -> bool {
    t.branches.is_empty()
        || st.get(&t.dataset).is_some_and(|ds| {
            Some(ds.store.owner_dataset_id()) == t.dataset_id
                && t.branches.iter().all(|(b, id)| {
                    ds.store.branch_incarnation(b).is_ok_and(|(now, epoch)| {
                        now == *id && t.branch_epoch.is_none_or(|started| started == epoch)
                    })
                })
        })
}

/// Whether `p` may see task `t`: read on its dataset or the dataset it creates;
/// `server-admin` for a server-scoped task (no dataset).
fn task_visible(st: &AppState, p: &Principal, t: &sparkles_runtime::state::Task) -> bool {
    // a background view-only run is followed by the callers that started or joined it,
    // whose view may be restricted
    if t.kind == algo::view::TASK && algo::view::follows(st, &t.id, &t.dataset, p) {
        return true;
    }
    if let Some(follows) = sparkles_runtime::resources::task::follows(st, p, t) {
        return follows;
    }
    if t.dataset.is_empty() {
        return p.has(sparkles_runtime::auth::ServerPerm::ServerAdmin);
    }
    // a task acts on a whole dataset: hidden from callers who see only some of its graphs
    let sees = |ds: &str| p.can(ds, Level::Read) && !p.restricted(ds);
    // Readers of the dataset that a clone or a restore creates follow it from there. The
    // target of any other task is no dataset, such as the name of a backup or a branch.
    let creates_seen = matches!(t.kind.as_str(), "clone" | "backup-restore")
        && t.target.as_deref().is_some_and(sees);
    // A task whose detail shows branches, such as a merge's gate verdict and conflicts,
    // is visible only to callers who may read each of those branches whole. A grant on
    // a name follows the branch listed under it now, so once the dataset or a branch
    // was replaced or renamed, only server admins see the task.
    if !t.branches.is_empty() {
        if creates_seen {
            return true;
        }
        if !branches_current(st, t) {
            return p.has(sparkles_runtime::auth::ServerPerm::ServerAdmin);
        }
        // the caller that started a mapping run follows it with the grants it ran with,
        // whose detail holds only what the run's response tells that caller
        if mappings::started_task(p, t) {
            return true;
        }
        return t.branches.iter().all(|(b, _)| {
            let q = sparkles_runtime::auth::on_branch(&t.dataset, b);
            p.level(&q).is_some_and(|l| l >= Level::Read) && !p.restricted(&q)
        });
    }
    sees(&t.dataset) || creates_seen
}

/// A task as `p` sees it: without `server-admin`, absolute paths in its message and in
/// the strings of its `detail` are cut to their last component (`backup written to
/// …/wiki_2026-01-01.nq.zst`).
fn task_for(p: &Principal, t: &sparkles_runtime::state::Task) -> sparkles_runtime::state::Task {
    let mut t = t.clone();
    if !p.has(sparkles_runtime::auth::ServerPerm::ServerAdmin) {
        if let Some(m) = &t.message {
            t.message = Some(redact_paths(m));
        }
        if let Some(d) = &mut t.detail {
            redact_json_paths(d);
        }
    }
    t
}

pub(super) async fn list_tasks(State(st): St, Extension(p): Extension<Principal>) -> Json<J> {
    let tasks: Vec<_> = st
        .tasks
        .lock()
        .iter()
        .filter(|t| task_visible(&st, &p, t))
        .map(|t| task_for(&p, t))
        .collect();
    Json(serde_json::to_value(tasks).unwrap())
}

pub(super) async fn get_task(
    State(st): St,
    Path(id): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    st.tasks
        .lock()
        .iter()
        .find(|t| t.id == id && task_visible(&st, &p, t))
        .map(|t| Json(serde_json::to_value(task_for(&p, t)).unwrap()))
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such task"))
}

/// `DELETE /$/tasks/{id}`: cancel a task. Needs `admin` on the task's dataset, or on its
/// branch for one that works on a single branch (`server-admin`
/// for a server-scoped task or one whose branch was replaced or renamed), or for a background view-only algorithm run or a stored
/// mapping run, to be the caller that started it. The caller that started a source load,
/// check, fetch or mirror may also cancel it. `202` with the task when it accepted,
/// `409 not-cancellable` when it does not accept cancellation or has finished.
pub(super) async fn cancel_task(
    State(st): St,
    Path(id): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let Some(t) = st
        .tasks
        .lock()
        .iter()
        .find(|t| t.id == id && task_visible(&st, &p, t))
        .cloned()
    else {
        return Err(err(StatusCode::NOT_FOUND, "no such task"));
    };
    // A task on a single branch, such as an index build, is managed by the branch's
    // administrators.
    let on_one_branch = t.branches.len() == 1
        || t.kind == sparkles_runtime::state::EXPORT_TASK
        || t.kind == "backfill";
    // Readers of the dataset that a clone or a restore creates see its task whatever became
    // of the source branch, so being visible does not say that the names of the branches
    // still stand for the branches the task started on.
    let server_only = t.dataset.is_empty() || !branches_current(&st, &t);
    let allowed = if let Some(follows) = sparkles_runtime::resources::task::follows(&st, &p, &t) {
        follows
    } else if server_only {
        p.has(sparkles_runtime::auth::ServerPerm::ServerAdmin)
    } else if matches!(
        t.kind.as_str(),
        "introduced" | sparkles_runtime::projection::TASK
    ) && t.branches.len() == 1
    {
        // a search for introducing commits and a projection may be cancelled by anyone
        // who could have started them: `read` on the whole branch, which is what makes
        // them visible
        true
    } else if t.kind == mappings::TASK {
        // Fail closed if a mapping task does not identify exactly one branch.
        mappings::started_task(&p, &t)
            || matches!(t.branches.as_slice(), [(branch, _)]
                if p.can(&sparkles_runtime::auth::on_branch(&t.dataset, branch), Level::Admin))
    } else if on_one_branch {
        // Fail closed if such a task does not identify exactly one branch.
        matches!(t.branches.as_slice(), [(branch, _)]
            if p.can(&sparkles_runtime::auth::on_branch(&t.dataset, branch), Level::Admin))
    } else {
        // a projection may be cancelled by anyone who could have started it: `read` on
        // the whole dataset
        p.can(&t.dataset, Level::Admin)
            // the caller that started a background view-only run may cancel it
            || (t.kind == algo::view::TASK && algo::view::started(&st, &t.id, &t.dataset, &p))
            || (t.kind == sparkles_runtime::projection::TASK
                && p.can(&t.dataset, Level::Read)
                && !p.restricted(&t.dataset))
    };
    if !allowed {
        let msg = if server_only {
            "server-admin permission required".to_string()
        } else {
            match t.branches.as_slice() {
                [(branch, _)] if on_one_branch => {
                    format!("admin access to branch {branch} of /{} required", t.dataset)
                }
                _ => format!("admin access to /{} required", t.dataset),
            }
        };
        return Ok(sparkles_runtime::auth::forbidden(&p, &msg));
    }
    // cancelling the task of a view can wait for the commit that writes its graph
    let (state, task) = (st.clone(), id.clone());
    match blocking(move || Ok(state.cancel_task(&task))).await? {
        Some(Ok(t)) => Ok((StatusCode::ACCEPTED, Json(task_for(&p, &t))).into_response()),
        Some(Err(t)) => {
            let why = if t.active() {
                "does not accept cancellation"
            } else {
                "has finished"
            };
            Err(ApiError(
                StatusCode::CONFLICT,
                json!({ "error": format!("task {id} {why}"), "code": "not-cancellable" }),
            ))
        }
        None => Err(err(StatusCode::NOT_FOUND, "no such task")),
    }
}
