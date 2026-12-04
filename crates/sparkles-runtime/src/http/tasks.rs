//! Background task inspection/cancellation, N-Quads backup, and path redaction.

use super::*;

/// Refuse to start a task: `503` when [`MAX_QUEUED_TASKS`](crate::state::MAX_QUEUED_TASKS)
/// tasks already wait for a slot, `409` when a task of `kind` is queued or running for
/// `dataset`.
pub fn task_start_check(st: &AppState, kind: Option<&str>, dataset: &str) -> ApiResult<()> {
    if let Some(kind) = kind
        && let Some(id) = st.active_task(kind, dataset)
    {
        return Err(err(
            StatusCode::CONFLICT,
            format!("a {kind} task of /{dataset} is already queued or running (task {id})"),
        ));
    }
    st.task_room()
        .map_err(|m| err(StatusCode::SERVICE_UNAVAILABLE, m))
}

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
/// less than `reserve` free (checked every [`DISK_CHECK_EVERY`] bytes) or the task is
/// cancelled.
struct GuardedFile<W> {
    inner: W,
    dir: std::path::PathBuf,
    reserve: Option<u64>,
    unchecked: u64,
    cancel: Arc<AtomicBool>,
}

impl<W: std::io::Write> std::io::Write for GuardedFile<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.unchecked += buf.len() as u64;
        if self.unchecked >= DISK_CHECK_EVERY {
            self.unchecked = 0;
            if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(std::io::Error::other("cancelled"));
            }
            if let Some(reserve) = self.reserve {
                let free = free_disk_bytes(&self.dir)?;
                if free < reserve.saturating_add(DISK_CHECK_EVERY) {
                    return Err(std::io::Error::other(format!(
                        "not enough free disk space ({} free, {} kept free by --min-free-disk-mb)",
                        sparkles::error::human_bytes(free),
                        sparkles::error::human_bytes(reserve)
                    )));
                }
            }
        }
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
pub async fn backup(State(st): St, Path(name): Path<String>, uri: Uri) -> ApiResult {
    use crate::resources::export::{self, DatasetCut, Versions};
    use sparkles::codec::{Codec, Level};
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
    let dir = st.data_dir.join("backups");
    let reserve = st.limits.min_free_disk_bytes;
    if let Some(reserve) = reserve {
        let free = free_disk_bytes(&st.data_dir)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if free < reserve {
            return Err(err(
                StatusCode::INSUFFICIENT_STORAGE,
                format!(
                    "not enough free disk space for a backup ({} free, {} kept free by --min-free-disk-mb)",
                    sparkles::error::human_bytes(free),
                    sparkles::error::human_bytes(reserve)
                ),
            ));
        }
    }
    // a quarter of the cores (zstd only), at most 4: backups never take the machine
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get() / 4)
        .clamp(1, 4);
    let id = st.next_task_id();
    let task = st.start_task_opts(id, "backup", &name, None, true, move |h| {
        let ctl = h.control();
        ctl.progress.report(0.1, "writing N-Quads");
        let t = std::time::Instant::now();
        std::fs::create_dir_all(&dir)?;
        let ts = sparkles::builder::now_rfc3339().replace(':', "-");
        let at_part = if historical {
            format!("_commit-{}", snap.commit)
        } else {
            String::new()
        };
        let path = dir.join(format!("{}_{ts}{at_part}.nq{}", ds.name, codec.extension()));
        // written under a temporary name, so a failed backup leaves no partial file
        let tmp = tempfile::Builder::new()
            .prefix(".backup-")
            .tempfile_in(&dir)?;
        let out = GuardedFile {
            inner: std::io::BufWriter::new(tmp.as_file()),
            dir: dir.clone(),
            reserve,
            unchecked: DISK_CHECK_EVERY,
            cancel: ctl.cancel.flag(),
        };
        let written = (|| -> sparkles::Result<()> {
            let mut w = codec.writer(out, level, threads)?;
            sparkles::store::dump_snapshot(&snap.without_cache_fill(), &mut w)?;
            w.finish()?;
            Ok(())
        })();
        ctl.cancel.check()?;
        written?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path)?;
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        Ok(format!(
            "backup written to {} ({}, {codec}, {:.1} s)",
            path.display(),
            sparkles::error::human_bytes(size),
            t.elapsed().as_secs_f64()
        ))
    });
    Ok(warning.response((StatusCode::ACCEPTED, Json(task)).into_response()))
}

/// Whether `p` may see task `t`: read on its dataset or the dataset it creates;
/// `server-admin` for a server-scoped task (no dataset).
/// The figures of the cache of view-only algorithm runs, for `/metrics`.
pub fn algo_view_metrics(out: &mut String) {
    algo::view::metrics(out);
}

fn task_visible(st: &AppState, p: &Principal, t: &crate::state::Task) -> bool {
    // a background view-only run is followed by the callers that started or joined it,
    // whose view may be restricted
    if t.kind == algo::view::TASK && algo::view::follows(st, &t.id, &t.dataset, p) {
        return true;
    }
    if t.dataset.is_empty() {
        return p.has(crate::auth::ServerPerm::ServerAdmin);
    }
    // a task acts on a whole dataset: hidden from callers who see only some of its graphs
    let sees = |ds: &str| p.can(ds, Level::Read) && !p.restricted(ds);
    // A task whose detail shows branches, such as a merge's gate verdict and conflicts,
    // is visible only to callers who may read each of those branches whole. A grant on
    // a name follows the branch listed under it now, so once the dataset or a branch
    // was replaced or renamed, only server admins see the task.
    if !t.branches.is_empty() {
        let same = st.get(&t.dataset).is_some_and(|ds| {
            Some(ds.store.owner_dataset_id()) == t.dataset_id
                && t.branches
                    .iter()
                    .all(|(b, id)| ds.store.branch_id_of(b).is_ok_and(|now| now == *id))
        });
        if !same {
            return p.has(crate::auth::ServerPerm::ServerAdmin);
        }
        return t.branches.iter().all(|(b, _)| {
            let q = crate::auth::on_branch(&t.dataset, b);
            p.level(&q).is_some_and(|l| l >= Level::Read) && !p.restricted(&q)
        });
    }
    sees(&t.dataset) || t.target.as_deref().is_some_and(sees)
}

/// A task as `p` sees it: without `server-admin`, absolute paths in its message and in
/// the strings of its `detail` are cut to their last component (`backup written to
/// …/wiki_2026-01-01.nq.zst`).
fn task_for(p: &Principal, t: &crate::state::Task) -> crate::state::Task {
    let mut t = t.clone();
    if !p.has(crate::auth::ServerPerm::ServerAdmin) {
        if let Some(m) = &t.message {
            t.message = Some(redact_paths(m));
        }
        if let Some(d) = &mut t.detail {
            redact_json_paths(d);
        }
    }
    t
}

/// [`redact_paths`] on every string of a JSON value.
pub fn redact_json_paths(v: &mut J) {
    match v {
        J::String(s) => *s = redact_paths(s),
        J::Array(a) => a.iter_mut().for_each(redact_json_paths),
        J::Object(o) => o.values_mut().for_each(redact_json_paths),
        _ => {}
    }
}

/// `msg` with every absolute path (a word starting with `/` and holding another `/`)
/// cut to `…/` and its last component.
pub fn redact_paths(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(i) = rest.find('/') {
        let at_word = i == 0 || rest[..i].ends_with([' ', '\'', '"', '(', '[', '=', '`']);
        let end = rest[i..]
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ')' | ']' | ',' | '`'))
            .map_or(rest.len(), |e| i + e);
        let word = &rest[i..end];
        // trailing punctuation of the sentence
        let core = word.trim_end_matches([':', ';', '.', ',']);
        // a path, not a dataset (`/ds`) or a URL (`http://…`)
        let path = at_word
            && core
                .trim_end_matches('/')
                .get(1..)
                .is_some_and(|w| w.contains('/'));
        out.push_str(&rest[..i]);
        if path {
            let last = core.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            out.push_str("…/");
            out.push_str(last);
            out.push_str(&word[core.len()..]);
        } else {
            out.push_str(word);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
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

/// `DELETE /$/tasks/{id}`: cancel a task. Needs `admin` on the task's dataset
/// (`server-admin` for a server-scoped task), or for a background view-only algorithm
/// run, to be the caller that started it. `202` with the task when it accepted,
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
    let allowed = if t.dataset.is_empty() {
        p.has(crate::auth::ServerPerm::ServerAdmin)
    } else {
        // a projection may be cancelled by anyone who could have started it: `read` on
        // the whole dataset
        p.can(&t.dataset, Level::Admin)
            // the caller that started a background view-only run may cancel it
            || (t.kind == algo::view::TASK && algo::view::started(&st, &t.id, &t.dataset, &p))
            || (t.kind == crate::projection::TASK
                && p.can(&t.dataset, Level::Read)
                && !p.restricted(&t.dataset))
    };
    if !allowed {
        let msg = if t.dataset.is_empty() {
            "server-admin permission required".to_string()
        } else {
            format!("admin access to /{} required", t.dataset)
        };
        return Ok(crate::auth::forbidden(&p, &msg));
    }
    match st.cancel_task(&id) {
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
