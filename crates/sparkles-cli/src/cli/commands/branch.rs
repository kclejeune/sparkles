//! `sparkles branch` and `sparkles merge`: the branches of a database, on a local
//! directory or on a server, and the global `--branch` option of the commands that
//! open a database.

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value as J, json};
use sparkles::branch::{
    BranchInfo, BranchOptions, ConflictReport, ConflictScope, MAIN, MergeOptions, MergeOutcome,
    MergeReport, NamedCommitRef, Take,
};
use sparkles::store::{Store, StoreOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

mod gate;

/// The explicit global `--branch` spelling, including `main`.
static BRANCH: OnceLock<Option<String>> = OnceLock::new();

/// Record the global `--branch` (once, at start).
pub fn set_branch(b: Option<String>) {
    let _ = BRANCH.set(b);
}

/// The global `--branch`, unless it is `main`.
pub fn branch() -> Option<&'static str> {
    explicit_branch().filter(|b| *b != MAIN)
}

/// Preserve an explicit main selector when comparing it with a dataset suffix.
pub(crate) fn explicit_branch() -> Option<&'static str> {
    BRANCH.get().and_then(|b| b.as_deref())
}

/// A database opened for the global `--branch`: the branch's store, which the
/// dataset's own store keeps open.
pub struct Db {
    main: Store,
    branch: Option<Arc<Store>>,
}

impl std::ops::Deref for Db {
    type Target = Store;
    fn deref(&self) -> &Store {
        self.branch.as_deref().unwrap_or(&self.main)
    }
}

impl From<Store> for Db {
    fn from(main: Store) -> Db {
        Db { main, branch: None }
    }
}

impl Db {
    pub(crate) fn main_store(&self) -> &Store {
        &self.main
    }

    /// The library's dataset of the chosen branch, with the state its directory
    /// configures, and the database's main store, which a branch's dataset needs open
    /// while it is used.
    pub fn into_dataset(self) -> (sparkles::Dataset, Option<Store>) {
        match self.branch {
            Some(b) => (
                sparkles::Dataset::from_store_with(b, Default::default()),
                Some(self.main),
            ),
            None => (sparkles::Dataset::from_store(self.main), None),
        }
    }
}

/// Open the database `loc` and choose the global `--branch` in it.
pub fn open_db(loc: &Path, opts: StoreOptions) -> Result<Db> {
    open_existing_db(loc, opts)
}

/// Open the database `loc` and select any named global `--branch` without
/// creating missing branch storage.
pub(crate) fn open_query_db(loc: &Path, opts: StoreOptions) -> Result<Db> {
    open_existing_db(loc, opts)
}

/// Recover an existing family and the selected member under their writer locks.
pub(crate) fn open_existing_db(loc: &Path, opts: StoreOptions) -> Result<Db> {
    let main = Store::open_existing(loc, opts, None)?;
    let branch = match branch() {
        Some(name) => {
            let selected = main.branch_existing(name)?;
            Some(selected.shared().expect("a named branch has its own store"))
        }
        None => None,
    };
    Ok(Db { main, branch })
}

/// The directory of branch `name` of database `loc`, from its branch table (for the
/// commands that read files without opening the database).
pub fn branch_dir(loc: &Path, name: &str) -> Result<PathBuf> {
    let t = sparkles::store::read_branch_table(loc)?
        .with_context(|| format!("{} has no branches", loc.display()))?;
    let id = t["branches"]
        .as_array()
        .and_then(|bs| bs.iter().find(|b| b["name"] == name))
        .and_then(|b| b["id"].as_str())
        .with_context(|| format!("no such branch: {name}"))?;
    Ok(loc.join(sparkles::store::BRANCHES_DIR).join(id))
}

// ------------------------------------------------------------------ branch ------

#[derive(Args, Debug)]
pub struct Target {
    /// Database directory
    #[arg(long, required_unless_present = "server")]
    pub loc: Option<PathBuf>,
    /// A server to ask instead of a local database (with --dataset)
    #[arg(long, env = "SPARKLES_SERVER")]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long, requires = "server")]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    pub insecure_http: bool,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
pub enum RelinkFormat {
    #[default]
    Text,
    Json,
}

#[derive(Subcommand, Debug)]
pub enum BranchCmd {
    /// Relink a persistent linked branch to main's current index, preserving its state
    Relink {
        #[command(flatten)]
        target: Target,
        name: String,
        #[arg(long, value_enum, default_value_t = RelinkFormat::Text)]
        format: RelinkFormat,
    },
    /// List the branches (reads the files when a server holds the database)
    List {
        #[command(flatten)]
        target: Target,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// Create a branch from a commit of another branch
    Create {
        #[command(flatten)]
        target: Target,
        name: String,
        /// The branch to start from (default: main)
        #[arg(long)]
        from: Option<String>,
        /// The commit of --from to start at: N, commit:N, time:<RFC 3339>,
        /// snapshot:NAME (default: its head)
        #[arg(long)]
        at: Option<String>,
        /// Refuse writes other than merges
        #[arg(long)]
        protected: bool,
        #[arg(long)]
        note: Option<String>,
    },
    /// Show one branch
    Show {
        #[command(flatten)]
        target: Target,
        name: String,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// Delete a branch: its commits, snapshots and storage
    Delete {
        #[command(flatten)]
        target: Target,
        name: String,
        /// Delete it even with commits its upstream does not have
        #[arg(long)]
        force: bool,
        /// Delete it also when other branches were created from it: they take its
        /// upstream, and its storage stays while their history needs it
        #[arg(long)]
        reparent: bool,
        /// Delete it also when evidence holds name it, releasing those holds first
        #[arg(long)]
        release_holds: bool,
    },
    /// Show or set the predicates whose cells never conflict in the dataset's merges
    Exempt {
        #[command(flatten)]
        target: Target,
        /// Predicate IRIs (replace the list)
        predicates: Vec<String>,
        /// Empty the list
        #[arg(long, conflicts_with = "predicates")]
        clear: bool,
    },
    /// Rename a branch; it keeps its id, commits and storage
    Rename {
        #[command(flatten)]
        target: Target,
        name: String,
        new_name: String,
    },
    /// Protect a branch (it takes changes through merges only), or stop (--off)
    Protect {
        #[command(flatten)]
        target: Target,
        name: String,
        #[arg(long)]
        off: bool,
    },
    /// The gate suites that merges into a protected branch must pass, and their runs
    Gate {
        #[command(subcommand)]
        cmd: gate::GateCmd,
    },
}

pub fn run_branch(cmd: BranchCmd, opts: StoreOptions) -> Result<()> {
    let attempted = match &cmd {
        BranchCmd::Create { target, name, .. } if target.loc.is_some() => {
            Some(("branch_created", name.clone()))
        }
        BranchCmd::Delete { target, name, .. } if target.loc.is_some() => {
            Some(("branch_deleted", name.clone()))
        }
        _ => None,
    };
    let actor = crate::audit::Actor::local();
    let result = run_branch_inner(cmd, opts, &actor);
    if let (Some((operation, name)), Err(error)) = (attempted, &result) {
        actor.failed_branch(
            operation,
            None,
            &name,
            error
                .downcast_ref::<sparkles::Error>()
                .map_or("operation-failed", |e| e.code()),
        );
    }
    result
}

fn run_branch_inner(cmd: BranchCmd, opts: StoreOptions, actor: &crate::audit::Actor) -> Result<()> {
    match cmd {
        BranchCmd::Gate { cmd } => gate::run(cmd, opts, actor),
        BranchCmd::Relink {
            target,
            name,
            format,
        } => {
            if name == MAIN {
                bail!("relinking requires a persistent linked branch; main cannot be relinked");
            }
            let Some(loc) = target.loc.as_ref() else {
                return remote_relink(&target, &name, format);
            };
            if !loc.join("CURRENT").is_file() {
                bail!("{} is not a Sparkles database (no CURRENT)", loc.display());
            }
            let report = relink_local(loc.clone(), name.clone(), opts)?;
            match format {
                RelinkFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
                RelinkFormat::Text => println!(
                    "relinked branch {} into {} ({} quads, base commit {})",
                    crate::cli::style::sanitize_inline(&name),
                    crate::cli::style::sanitize_inline(&report.generation),
                    report.quads,
                    report.base_commit
                ),
            }
            Ok(())
        }
        BranchCmd::List { target, format } => {
            let list = match &target.loc {
                Some(loc) => match Store::open_existing(loc, opts, None) {
                    Ok(s) => s.branches()?.iter().map(branch_json).collect(),
                    // held by a server: read the files
                    Err(sparkles::Error::Locked { .. }) => offline_list(loc)?,
                    Err(e) => return Err(e.into()),
                },
                None => {
                    let j = remote_get(&target, "")?;
                    j["branches"].as_array().cloned().unwrap_or_default()
                }
            };
            print_list(&list, &format)
        }
        BranchCmd::Create {
            target,
            name,
            from,
            at,
            protected,
            note,
        } => {
            let b = match &target.loc {
                Some(loc) => {
                    let s = Store::open_existing(loc, opts, None)?;
                    let o = BranchOptions {
                        from: from.unwrap_or_else(|| MAIN.to_string()),
                        at: at.as_deref().unwrap_or("head").parse()?,
                        protected,
                        note,
                    };
                    let info = s.create_branch(&name, &o)?;
                    crate::audit::dataset(
                        "branch_created",
                        None,
                        Some(s.dataset_id()),
                        actor,
                        crate::audit::Fields {
                            branch: Some(&info.name),
                            branch_id: Some(info.id),
                            source: info.from.as_ref().and_then(|from| from.branch.as_deref()),
                            source_commit: info.from.as_ref().map(|from| from.seq),
                            ..Default::default()
                        },
                    );
                    branch_json(&info)
                }
                None => {
                    let mut body = json!({ "name": name, "protected": protected });
                    if let Some(f) = from {
                        body["from"] = f.into();
                    }
                    if let Some(a) = at {
                        body["at"] = a.into();
                    }
                    if let Some(n) = note {
                        body["note"] = n.into();
                    }
                    remote_send(&target, "POST", "", Some(body))?
                }
            };
            eprintln!("{}", format_created_branch_notice(&b));
            Ok(())
        }
        BranchCmd::Show {
            target,
            name,
            format,
        } => {
            let b = match &target.loc {
                Some(loc) => {
                    let s = Store::open_existing(loc, opts, None)?;
                    branch_json(&s.branch_info(&name)?)
                }
                None => remote_get(&target, &format!("/{name}"))?,
            };
            if format == "json" {
                println!("{}", serde_json::to_string_pretty(&b)?);
            } else {
                print_list(&[b], "text")?;
            }
            Ok(())
        }
        BranchCmd::Delete {
            target,
            name,
            force,
            reparent,
            release_holds,
        } => {
            match &target.loc {
                Some(loc) => {
                    let store = Store::open_existing(loc, opts, None)?;
                    store.delete_branch_with(
                        &name,
                        &sparkles::branch::DeleteOptions {
                            force,
                            reparent,
                            release_holds,
                        },
                    )?;
                    crate::audit::dataset(
                        "branch_deleted",
                        None,
                        Some(store.dataset_id()),
                        actor,
                        crate::audit::Fields {
                            branch: Some(&name),
                            ..Default::default()
                        },
                    );
                }
                None => {
                    let flags: Vec<&str> = [
                        (force, "force=true"),
                        (reparent, "reparent=true"),
                        (release_holds, "releaseHolds=true"),
                    ]
                    .into_iter()
                    .filter_map(|(on, f)| on.then_some(f))
                    .collect();
                    let q = if flags.is_empty() {
                        String::new()
                    } else {
                        format!("?{}", flags.join("&"))
                    };
                    remote_send(&target, "DELETE", &format!("/{name}{q}"), None)?;
                }
            }
            eprintln!(
                "deleted branch {}",
                crate::cli::style::sanitize_inline(&name)
            );
            Ok(())
        }
        BranchCmd::Exempt {
            target,
            predicates,
            clear,
        } => {
            let set = clear || !predicates.is_empty();
            let list: Vec<String> = match &target.loc {
                Some(loc) => {
                    let s = Store::open_existing(loc, opts, None)?;
                    let ps = if set {
                        let ps = predicates
                            .iter()
                            .map(|p| {
                                let p = p.trim_start_matches('<').trim_end_matches('>');
                                oxrdf::NamedNode::new(p).with_context(|| format!("not an IRI: {p}"))
                            })
                            .collect::<Result<Vec<_>>>()?;
                        s.set_merge_exempt(&ps)?
                    } else {
                        s.merge_exempt()?
                    };
                    ps.into_iter().map(|p| p.into_string()).collect()
                }
                None => {
                    let j = if set {
                        remote_send(
                            &target,
                            "PATCH",
                            "",
                            Some(json!({ "exemptPredicates": predicates })),
                        )?
                    } else {
                        remote_get(&target, "")?
                    };
                    j["exemptPredicates"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| p.as_str().map(str::to_string))
                        .collect()
                }
            };
            if list.is_empty() {
                println!("no predicates are exempt from conflicts");
            }
            for p in list {
                println!("<{}>", crate::cli::style::sanitize_inline(&p));
            }
            Ok(())
        }
        BranchCmd::Rename {
            target,
            name,
            new_name,
        } => {
            match &target.loc {
                Some(loc) => {
                    Store::open_existing(loc, opts, None)?.rename_branch(&name, &new_name)?;
                }
                None => {
                    let j = remote_send(
                        &target,
                        "PATCH",
                        &format!("/{name}"),
                        Some(json!({ "name": new_name })),
                    )?;
                    if let Some(n) = j["grantsChanged"].as_u64().filter(|n| *n > 0) {
                        eprintln!(
                            "note: {n} configured grant{} cover only one of the two names; the server log lists them",
                            if n == 1 { "" } else { "s" }
                        );
                    }
                }
            }
            eprintln!(
                "renamed branch {} to {}",
                crate::cli::style::sanitize_inline(&name),
                crate::cli::style::sanitize_inline(&new_name)
            );
            Ok(())
        }
        BranchCmd::Protect { target, name, off } => {
            match &target.loc {
                Some(loc) => {
                    Store::open_existing(loc, opts, None)?.set_branch_protected(&name, !off)?;
                }
                None => {
                    remote_send(
                        &target,
                        "PATCH",
                        &format!("/{name}"),
                        Some(json!({ "protected": !off })),
                    )?;
                }
            }
            eprintln!(
                "branch {} is {}",
                crate::cli::style::sanitize_inline(&name),
                if off { "not protected" } else { "protected" }
            );
            Ok(())
        }
    }
}

#[cfg(feature = "auth")]
fn remote_relink(target: &Target, name: &str, format: RelinkFormat) -> Result<()> {
    use crate::remote::JsonBody;
    if !sparkles::branch::valid_name(name) {
        bail!("invalid branch name");
    }
    let (remote, ds) = crate::cli::common::open_remote_dataset(
        target.server.as_deref(),
        target.dataset.as_deref(),
        target.insecure_http,
    )?;
    let response = remote.check(
        remote
            .req(
                reqwest::Method::POST,
                &format!(
                    "/api/v1/datasets/{ds}/branches/{}/relink",
                    name.replace('/', "%2F")
                ),
            )
            .header("Prefer", "respond-async")
            .send(),
        Some(ds),
    )?;
    let pending = response.status() == reqwest::StatusCode::ACCEPTED;
    let mut report = response.json_value()?;
    if pending {
        let id = report["id"].as_str().context("missing relink task id")?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            bail!("invalid relink task id");
        }
        let mut message = String::new();
        report = loop {
            let task = remote.get_json(&format!("/api/v1/server/tasks/{id}"))?;
            if let Some(next) = task["message"].as_str().filter(|m| *m != message) {
                eprintln!("{}", format_task_message(next));
                message = next.to_owned();
            }
            match task["state"].as_str() {
                Some("done") => break task["detail"].clone(),
                Some("running" | "queued" | "pending") => {
                    std::thread::sleep(std::time::Duration::from_millis(200))
                }
                _ => bail!(
                    "relink task {id}: {}",
                    crate::cli::style::sanitize_inline(&task["message"].to_string())
                ),
            }
        };
    }
    if let Some(why) = report["abandoned"].as_str() {
        bail!(
            "relink of {} abandoned: {}",
            crate::cli::style::sanitize_inline(name),
            crate::cli::style::sanitize_inline(why)
        );
    }
    let generation = report["generation"]
        .as_str()
        .context("missing relink generation")?;
    let quads = report["quads"].as_u64().context("missing relink count")?;
    let base = report["baseCommit"]
        .as_u64()
        .context("missing relink base")?;
    match format {
        RelinkFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        RelinkFormat::Text => {
            println!(
                "relinked branch {} into {} ({quads} quads, base commit {base})",
                crate::cli::style::sanitize_inline(name),
                crate::cli::style::sanitize_inline(generation)
            )
        }
    }
    Ok(())
}

#[cfg(not(feature = "auth"))]
fn remote_relink(_: &Target, _: &str, _: RelinkFormat) -> Result<()> {
    crate::cli::common::remote_unavailable()
}

/// Keep signal handling active while the blocking facade waits for writer admission.
fn relink_local(
    loc: PathBuf,
    name: String,
    opts: StoreOptions,
) -> Result<sparkles::store::CompactReport> {
    relink_controlled(move |control| {
        control.check()?;
        let dataset = sparkles::Dataset::from_store(Store::open_existing(&loc, opts, None)?);
        Ok(dataset.relink_branch_with(&name, &Default::default(), &control)?)
    })
}

fn relink_controlled(
    work: impl FnOnce(sparkles::task::Control) -> Result<sparkles::store::CompactReport>
    + Send
    + 'static,
) -> Result<sparkles::store::CompactReport> {
    use sparkles::task::{Control, Progress};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let control = Control {
        progress: Progress::new(|_, message| eprintln!("{}", format_task_message(message))),
        ..Control::none()
    };
    let cancel = control.cancel.clone();
    // Unix registration happens before work starts, including before its first report.
    #[cfg(unix)]
    let mut interrupts = {
        let _entered = rt.enter();
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?
    };
    let signals = async move {
        loop {
            #[cfg(unix)]
            let received = interrupts.recv().await.is_some();
            #[cfg(not(unix))]
            let received = tokio::signal::ctrl_c().await.is_ok();
            if !received {
                break;
            }
            if cancel.is_cancelled() {
                std::process::exit(130);
            }
            cancel.cancel();
            eprintln!("cancelling (Ctrl-C again to quit)");
        }
    };
    relink_job(rt, control, signals, work)
}

fn relink_job(
    rt: tokio::runtime::Runtime,
    control: sparkles::task::Control,
    signals: impl std::future::Future<Output = ()> + Send + 'static,
    work: impl FnOnce(sparkles::task::Control) -> Result<sparkles::store::CompactReport>
    + Send
    + 'static,
) -> Result<sparkles::store::CompactReport> {
    rt.block_on(async move {
        let listener = tokio::spawn(signals);
        let (send, receive) = tokio::sync::oneshot::channel();
        // A plain worker avoids entering the blocking facade from a Tokio context.
        let worker = std::thread::Builder::new()
            .name("branch-relink".into())
            .stack_size(crate::THREAD_STACK)
            .spawn(move || {
                let result = work(control);
                let _ = send.send(result);
            })?;
        let result = receive.await;
        listener.abort();
        let _ = listener.await;
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("branch relink worker panicked"))?;
        result.context("branch relink worker stopped without a result")?
    })
}

/// A branch as the server's API gives it.
fn branch_json(b: &BranchInfo) -> J {
    json!({
        "name": b.name,
        "id": b.id,
        "ordinal": b.ordinal,
        "head": b.head.map(|h| h.seq),
        "modified": b.head.map(|h| h.timestamp()),
        "from": b.from.as_ref().map(|f| json!({ "branch": f.branch, "branchId": f.branch_id, "seq": f.seq })),
        "upstream": b.upstream,
        "mergeBase": b.merge_base.as_ref().map(|m| json!({ "branch": m.branch, "seq": m.seq })),
        "ahead": b.ahead,
        "behind": b.behind,
        "protected": b.protected,
        "note": b.note,
        "created": sparkles::commit::rfc3339_ms(b.created_ms),
        "storage": {
            "linked": b.storage.linked,
            "ownBytes": b.storage.own_bytes,
            "heldBytes": b.storage.held_bytes,
            "generation": b.storage.generation,
        },
    })
}

/// The branches of a database held by another process, from its files: names, heads
/// and starting points (ahead and behind need the database open).
fn offline_list(loc: &Path) -> Result<Vec<J>> {
    let head_of = |dir: &Path| -> Option<u64> {
        sparkles::commit::read_catalog(&dir.join("commits.bin"))
            .ok()
            .flatten()
            .and_then(|(_, r)| r.last().map(|c| c.seq))
    };
    let current = |dir: &Path| {
        std::fs::read_to_string(dir.join("CURRENT"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let t = sparkles::store::read_branch_table(loc)?.unwrap_or(json!({}));
    let mut out = vec![json!({
        "name": MAIN,
        "head": head_of(loc),
        "from": null,
        "protected": t["main"]["protected"].as_bool().unwrap_or(false),
        "note": t["main"]["note"],
        "storage": { "linked": false, "generation": current(loc) },
    })];
    let ids: std::collections::HashMap<String, String> = t["branches"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            Some((
                b["id"].as_str()?.to_string(),
                b["name"].as_str()?.to_string(),
            ))
        })
        .collect();
    let main_id = t["datasetId"].as_str().unwrap_or_default().to_string();
    let mut bs: Vec<J> = t["branches"].as_array().cloned().unwrap_or_default();
    bs.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    for b in bs {
        let id = b["id"].as_str().unwrap_or_default();
        let dir = loc.join(sparkles::store::BRANCHES_DIR).join(id);
        let from_id = b["from"]["branchId"].as_str().unwrap_or_default();
        let from_name = if from_id == main_id {
            Some(MAIN.to_string())
        } else {
            ids.get(from_id).cloned()
        };
        let own = |d: &Path| -> u64 {
            fn size(p: &Path) -> u64 {
                std::fs::read_dir(p)
                    .map(|rd| {
                        rd.flatten()
                            .map(|e| match e.metadata() {
                                Ok(m) if m.is_dir() => size(&e.path()),
                                Ok(m) => m.len(),
                                Err(_) => 0,
                            })
                            .sum()
                    })
                    .unwrap_or(0)
            }
            size(d)
        };
        out.push(json!({
            "name": b["name"],
            "id": id,
            "head": head_of(&dir),
            "from": { "branch": from_name, "branchId": from_id, "seq": b["from"]["seq"] },
            "upstream": from_name,
            "protected": b["protected"],
            "note": b["note"],
            "created": b["created"],
            "storage": {
                "linked": b["holds"].as_array().is_some_and(|h| !h.is_empty()),
                "ownBytes": own(&dir),
                "generation": current(&dir),
            },
        }));
    }
    Ok(out)
}

fn format_created_branch_notice(b: &J) -> String {
    use crate::cli::style::sanitize_inline;

    format!(
        "created branch {} from {}@{}{}",
        sanitize_inline(b["name"].as_str().unwrap_or_default()),
        sanitize_inline(b["from"]["branch"].as_str().unwrap_or("?")),
        sanitize_inline(&b["from"]["seq"].to_string()),
        if b["storage"]["linked"] == true {
            " (linked: it shares its upstream's index)"
        } else {
            ""
        }
    )
}

fn format_task_message(message: &str) -> String {
    crate::cli::style::sanitize_terminal_text(message)
}

fn human(b: &J) -> String {
    b.as_u64()
        .map(sparkles::error::human_bytes)
        .unwrap_or_default()
}

fn print_list(list: &[J], format: &str) -> Result<()> {
    if format == "json" {
        println!("{}", serde_json::to_string_pretty(list)?);
        return Ok(());
    }
    if format != "text" {
        bail!("--format: text or json, not {format}");
    }
    write_branch_table(
        &mut std::io::stdout().lock(),
        list,
        crate::cli::style::Style::stdout(),
    )?;
    Ok(())
}

fn write_branch_table(
    out: &mut impl std::io::Write,
    list: &[J],
    style: crate::cli::style::Style,
) -> std::io::Result<()> {
    use crate::cli::style::{Column, Table, sanitize_inline};

    let mut table = Table::new(
        style,
        vec![
            Column::left("branch"),
            Column::right("head"),
            Column::left("from"),
            Column::right("ahead"),
            Column::right("behind"),
            Column::left("storage"),
            Column::left("note"),
        ],
    );
    let num = |v: &J| v.as_u64().map_or("-".to_string(), |n| n.to_string());
    for b in list {
        let raw_name = b["name"].as_str().unwrap_or_default();
        let main = raw_name == MAIN;
        let name = sanitize_inline(raw_name);
        let head = num(&b["head"]);
        let from = match b["from"]["branch"].as_str() {
            Some(f) => format!(
                "{}@{}",
                sanitize_inline(f),
                sanitize_inline(&b["from"]["seq"].to_string())
            ),
            None if b["from"].is_object() => {
                format!(
                    "(deleted)@{}",
                    sanitize_inline(&b["from"]["seq"].to_string())
                )
            }
            None => "-".into(),
        };
        let ahead = if main { "-".into() } else { num(&b["ahead"]) };
        let behind = if main { "-".into() } else { num(&b["behind"]) };
        let storage = if b["storage"]["linked"] == true {
            format!("linked ({})", human(&b["storage"]["ownBytes"]))
        } else {
            sanitize_inline(b["storage"]["generation"].as_str().unwrap_or_default())
        };
        let raw_note = sanitize_inline(b["note"].as_str().unwrap_or_default());
        let note_cell = if b["protected"] == true {
            if raw_note.is_empty() {
                style.warn("[protected]")
            } else {
                format!("{} {raw_note}", style.warn("[protected]"))
            }
        } else {
            raw_note
        };
        table.row([
            if main {
                style.bold_accent(&name)
            } else {
                style.bold(&name)
            },
            if head == "-" {
                style.dim("-")
            } else {
                style.code(&head)
            },
            if from == "-" { style.dim("-") } else { from },
            if ahead == "-" || ahead == "0" {
                style.dim(&ahead)
            } else {
                style.ok(&ahead)
            },
            if behind == "-" || behind == "0" {
                style.dim(&behind)
            } else {
                style.warn(&behind)
            },
            style.dim(&storage),
            note_cell,
        ]);
    }
    table.write_to(out)
}

fn remote_get(t: &Target, rest: &str) -> Result<J> {
    remote_send(t, "GET", rest, None)
}

fn remote_send(t: &Target, method: &str, rest: &str, body: Option<J>) -> Result<J> {
    if method == "DELETE" {
        crate::cli::common::remote_dataset_empty(
            t.server.as_deref(),
            t.dataset.as_deref(),
            t.insecure_http,
            method,
            |ds| format!("/api/v1/datasets/{ds}/branches{rest}"),
            body.as_ref(),
        )?;
        return Ok(J::Null);
    }
    crate::cli::common::remote_dataset_json(
        t.server.as_deref(),
        t.dataset.as_deref(),
        t.insecure_http,
        method,
        |ds| format!("/api/v1/datasets/{ds}/branches{rest}"),
        body.as_ref(),
    )
}

// ------------------------------------------------------------------- merge ------

#[derive(Args, Debug)]
pub struct MergeArgs {
    #[command(flatten)]
    pub target: Target,
    /// The branch to merge
    pub source: String,
    /// The branch to merge into (default: main)
    #[arg(long, default_value = "main")]
    pub into: String,
    /// Refuse anything but a fast-forward
    #[arg(long)]
    pub ff_only: bool,
    /// Apply the changes as one commit that records no second parent
    #[arg(long)]
    pub squash: bool,
    /// Replay the source's commits one by one, each with its kind, message and author
    /// (the target must hold the merge base's state)
    #[arg(long, conflicts_with_all = ["squash", "ff_only"])]
    pub replay: bool,
    /// What counts as one value when both sides changed it: cell, subject or quad
    #[arg(long, default_value = "cell")]
    pub conflicts: String,
    /// The rule for conflicts --resolve does not cover: fail, ours, theirs or union
    #[arg(long, default_value = "fail")]
    pub on_conflict: String,
    /// A JSON array of resolutions ({graph, subject?, predicate?, take, objects?})
    #[arg(long, value_name = "FILE.json")]
    pub resolve: Option<PathBuf>,
    /// A predicate whose cells never conflict in this merge (repeatable)
    #[arg(long, value_name = "IRI")]
    pub exempt: Vec<String>,
    /// The source head the conflicts were read at
    #[arg(long)]
    pub expect_source: Option<u64>,
    /// The target head the conflicts were read at
    #[arg(long)]
    pub expect_target: Option<u64>,
    /// The id of the source branch the merge was reviewed for
    #[arg(long, value_name = "UUID", conflicts_with = "dry_run")]
    pub expect_source_id: Option<uuid::Uuid>,
    /// The id of the target branch the merge was reviewed for
    #[arg(long, value_name = "UUID", conflicts_with = "dry_run")]
    pub expect_target_id: Option<uuid::Uuid>,
    /// Merge although a required gate suite fails, and record this reason. It needs
    /// admin on the target, every blocking check and both heads and branch ids, which
    /// the refusal and --dry-run give
    #[arg(
        long,
        value_name = "REASON",
        conflicts_with = "dry_run",
        requires_all = [
            "gate_override_check",
            "expect_source",
            "expect_target",
            "expect_source_id",
            "expect_target_id",
        ]
    )]
    pub gate_override_reason: Option<String>,
    /// A blocking check that --gate-override-reason accepts (repeatable)
    #[arg(long, value_name = "IRI", requires = "gate_override_reason")]
    pub gate_override_check: Vec<String>,
    /// Merge the inferred graph too
    #[arg(long)]
    pub include_inferences: bool,
    /// The merge commit's message
    #[arg(long)]
    pub message: Option<String>,
    /// Show what the merge would do, and write nothing
    #[arg(long)]
    pub dry_run: bool,
    /// text or json
    #[arg(long, default_value = "text")]
    pub format: String,
}

/// The exit status of a merge stopped by conflicts.
pub const CONFLICT_EXIT: i32 = 2;

/// `sparkles merge`: 0 after a merge or when up to date, 2 when conflicts stopped it, 1
/// when a required gate suite refused it or would refuse the dry run.
pub fn run_merge_exit(a: MergeArgs, opts: StoreOptions) -> Result<()> {
    let code = run_merge(a, opts)?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

pub fn run_revert(a: RevertArgs, opts: StoreOptions) -> Result<()> {
    let pick = Pick::Revert { commit: a.commit };
    let code = run_pick(pick, a.pick, opts)?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

pub fn run_cherry_pick(a: CherryPickArgs, opts: StoreOptions) -> Result<()> {
    let pick = Pick::CherryPick {
        source: a.source,
        commit: a.commit,
    };
    let code = run_pick(pick, a.pick, opts)?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

pub fn run_merge(a: MergeArgs, opts: StoreOptions) -> Result<i32> {
    if !matches!(a.format.as_str(), "text" | "json") {
        bail!("--format: text or json, not {}", a.format);
    }
    let resolutions: Option<J> = match &a.resolve {
        Some(f) => Some(
            serde_json::from_slice(
                &std::fs::read(f).with_context(|| format!("reading {}", f.display()))?,
            )
            .with_context(|| format!("{}: not JSON", f.display()))?,
        ),
        None => None,
    };
    let out = match &a.target.loc {
        Some(loc) => local_merge(loc, &a, resolutions.as_ref(), opts)?,
        None => remote_merge(&a, resolutions)?,
    };
    print_merge(&out, &a)?;
    Ok(out.code())
}

enum Out {
    Done(J),
    Conflicts(J),
    /// a merge its gate refused, as the `gate-failed` answer of the API, or the preview
    /// of a commit that the server would refuse
    Refused(J),
}

impl Out {
    fn json(&self) -> &J {
        match self {
            Out::Done(j) | Out::Conflicts(j) | Out::Refused(j) => j,
        }
    }

    fn code(&self) -> i32 {
        match self {
            Out::Conflicts(_) => CONFLICT_EXIT,
            Out::Refused(_) => 1,
            Out::Done(j) => i32::from(gate_blocks(&j["gate"])),
        }
    }
}

/// Whether a gate verdict stops the merge: it failed and nothing overrode it.
fn gate_blocks(gate: &J) -> bool {
    gate["passed"] == false && gate["overridden"].is_null()
}

fn report_json(r: &MergeReport) -> J {
    let side = |c: &NamedCommitRef| json!({ "branch": c.branch, "seq": c.seq });
    let mut j = json!({
        "merged": r.merged,
        "upToDate": r.up_to_date,
        "fastForward": r.fast_forward,
        "squashed": r.squashed,
        "source": side(&r.source),
        "target": side(&r.target),
        "base": r.base.as_ref().map(side),
        "changes": { "inserted": r.inserted, "deleted": r.deleted },
        "conflicts": { "found": r.conflicts_found, "resolved": r.conflicts_resolved },
        "commit": r.commit.as_ref().filter(|c| c.committed).map(|c| c.commit.seq),
        "replayed": (!r.replayed.is_empty()).then(|| {
            r.replayed
                .iter()
                .map(|c| json!({
                    "from": { "branch": c.from.branch, "seq": c.from.seq },
                    "commit": c.receipt.as_ref().map(|rc| rc.commit.seq),
                }))
                .collect::<Vec<J>>()
        }),
        "inferences": r.inferences_excluded.map(|n| json!({ "excluded": n })),
    });
    if let Some(g) = &r.gate {
        j["gate"] = g.to_json();
    }
    j
}

fn conflicts_json(c: &ConflictReport) -> J {
    serde_json::to_value(c).unwrap_or_default()
}

fn local_merge(loc: &Path, a: &MergeArgs, res: Option<&J>, opts: StoreOptions) -> Result<Out> {
    let s = Store::open_existing(loc, opts, None)?;
    // The merge gate reads the dataset's stored queries, which live at the owner's root
    // whatever the target, as on a server. Core prefers the gate of the store the merge
    // runs on, so the gate goes there, with the catalog opened before the merge takes a
    // writer. It goes first, so that the write validation of main keeps it and opens
    // the catalog no second time.
    sparkles::gate::merge::install_with_catalog(
        &s,
        std::sync::Arc::new(sparkles::stored::Catalog::open_or_broken(s.root())),
    );
    // the target's write-time validation, as for any write
    if a.into == MAIN {
        crate::write_validation::install(&s)?;
    } else {
        let b = s.branch(&a.into).map_err(gate::coded)?;
        crate::write_validation::install(&b)?;
    }
    let mut o = MergeOptions {
        ff_only: a.ff_only,
        squash: a.squash,
        replay: a.replay,
        scope: ConflictScope::parse(&a.conflicts)
            .with_context(|| format!("--conflicts: cell, subject or quad, not {}", a.conflicts))?,
        on_conflict: match a.on_conflict.as_str() {
            "fail" => None,
            t => Some(
                Take::parse(t)
                    .filter(|t| *t != Take::Base)
                    .with_context(|| {
                        format!("--on-conflict: fail, ours, theirs or union, not {t}")
                    })?,
            ),
        },
        expect_source: a.expect_source,
        expect_target: a.expect_target,
        expect_source_id: a.expect_source_id,
        expect_target_id: a.expect_target_id,
        // whoever holds the directory administers it, and the record names the user
        gate_override: a.gate_override_reason.as_ref().map(|reason| {
            sparkles::guard::GateOverride {
                principal: crate::audit::Actor::local().principal().to_string(),
                reason: reason.clone(),
                checks: a.gate_override_check.iter().map(|c| plain_iri(c)).collect(),
            }
        }),
        include_inferences: a.include_inferences,
        exempt: exempt_predicates(&a.exempt)?,
        ..Default::default()
    };
    if let Some(m) = &a.message {
        o.write.message = sparkles::annotations::validate_user_message(m)?;
    }
    if let Some(rs) = res {
        for r in rs
            .as_array()
            .context("--resolve: a JSON array of resolutions")?
        {
            o.resolutions.push(parse_resolution(r)?);
        }
    }
    if a.dry_run {
        let r = s
            .preview_merge(&a.source, &a.into, &o)
            .map_err(gate::coded)?;
        return Ok(match &r.conflicts {
            Some(c) => Out::Conflicts(conflicts_json(c)),
            None => Out::Done(report_json(&r)),
        });
    }
    let merged = s.merge(&a.source, &a.into, &o);
    if let Some(g) = &o.gate_override {
        audit_override(&s, &a.into, g, &merged);
    }
    Ok(match merged {
        Ok(MergeOutcome::UpToDate(r) | MergeOutcome::Merged(r)) => Out::Done(report_json(&r)),
        Ok(MergeOutcome::Conflicts(c)) => Out::Conflicts(conflicts_json(&c)),
        Err(e) => match &e {
            sparkles::Error::GateFailed(v) => Out::Refused(json!({
                "error": e.to_string(),
                "code": e.code(),
                "gate": v.to_json(),
            })),
            _ => return Err(gate::coded(e)),
        },
    })
}

/// The audit event of a local merge that asked for a gate override, as the server
/// writes it. A local database has no server name, so its dataset id stands for it.
fn audit_override(
    s: &Store,
    target: &str,
    g: &sparkles::guard::GateOverride,
    merged: &sparkles::Result<MergeOutcome>,
) {
    use crate::http::branches::{MERGE_CONFLICT, audit_gate_override, audit_override_refused};
    let dataset = s.dataset_id().to_string();
    match merged {
        Ok(MergeOutcome::Merged(r)) => audit_gate_override(&dataset, r),
        Ok(MergeOutcome::UpToDate(_)) => {}
        Ok(MergeOutcome::Conflicts(_)) => {
            audit_override_refused(&dataset, target, g, MERGE_CONFLICT);
        }
        Err(e) => audit_override_refused(&dataset, target, g, e.code()),
    }
}

/// An IRI argument, as `<iri>` or plain.
fn plain_iri(s: &str) -> String {
    s.strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(s)
        .to_string()
}

/// A resolution of `--resolve`, in the API's form.
fn parse_resolution(v: &J) -> Result<sparkles::branch::Resolution> {
    let term = |s: &str| -> Result<oxrdf::Term> {
        let doc = format!("<urn:x-s> <urn:x-p> {s} .");
        let q = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::Turtle)
            .for_slice(doc.as_bytes())
            .next()
            .with_context(|| format!("not a term: {s}"))?
            .with_context(|| format!("not a term: {s}"))?;
        Ok(q.object)
    };
    let graph = match v.get("graph") {
        None | Some(J::Null) => oxrdf::GraphName::DefaultGraph,
        Some(J::String(s)) => match term(s)? {
            oxrdf::Term::NamedNode(n) => oxrdf::GraphName::NamedNode(n),
            oxrdf::Term::BlankNode(b) => oxrdf::GraphName::BlankNode(b),
            _ => bail!("graph: an IRI or blank node"),
        },
        _ => bail!("graph: a string or null"),
    };
    let subject = v.get("subject").and_then(J::as_str).map(term).transpose()?;
    let predicate = match v
        .get("predicate")
        .and_then(J::as_str)
        .map(term)
        .transpose()?
    {
        Some(oxrdf::Term::NamedNode(n)) => Some(n),
        Some(_) => bail!("predicate: an IRI"),
        None => None,
    };
    let take = match v.get("take").and_then(J::as_str) {
        Some("objects") => Take::Objects(
            v.get("objects")
                .and_then(J::as_array)
                .context("take objects needs objects")?
                .iter()
                .map(|o| term(o.as_str().context("objects: strings")?))
                .collect::<Result<_>>()?,
        ),
        Some(t) => Take::parse(t)
            .with_context(|| format!("take: ours, theirs, base, union or objects, not {t}"))?,
        None => bail!("a resolution needs take"),
    };
    Ok(sparkles::branch::Resolution {
        graph,
        subject,
        predicate,
        take,
    })
}

/// Run a merge, revert or cherry-pick on a server, or preview it. `path` is the route
/// with the query its POST takes, and `body` holds every option.
///
/// Native previews submit the same options with an explicit dryRun flag.
#[cfg(feature = "auth")]
fn remote_conflict_outcome(
    r: &crate::remote::Remote,
    ds: &str,
    dry_run: bool,
    path: &str,
    mut body: J,
) -> Result<Out> {
    use crate::remote::JsonBody;
    prepare_merge(&mut body, dry_run)?;
    let resp = r
        .req(reqwest::Method::POST, path)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .with_context(|| format!("cannot reach {}", r.base))?;
    let status = resp.status();
    if !status.is_success() && status != reqwest::StatusCode::UNAUTHORIZED {
        let text = resp.text()?;
        let j: J = serde_json::from_str(&text).unwrap_or_default();
        let code = j["code"].as_str().map(str::to_string);
        return match code.as_deref() {
            Some("merge-conflict") => Ok(Out::Conflicts(j)),
            Some("gate-failed") => Ok(Out::Refused(j)),
            // a missing dataset, or one the caller may not know of
            None | Some("no-such-dataset") if status == reqwest::StatusCode::NOT_FOUND => {
                bail!("no such dataset: /{ds} (or no access)")
            }
            _ => Err(gate::refusal(status, &text)),
        };
    }
    let mut j = r.check(Ok(resp), Some(ds))?.json_value()?;
    // a POST's dry run nests the merge's report in the preview of its commit
    if dry_run && j["merge"].is_object() {
        if let Some(refused) = refused_preview(&j) {
            return Ok(Out::Refused(refused));
        }
        j = j["merge"].take();
    }
    if dry_run && j["conflictCount"].as_u64().unwrap_or(0) > 0 {
        return Ok(Out::Conflicts(j));
    }
    Ok(Out::Done(j))
}

/// The preview of a commit when the write would be refused, which the server answers with
/// status 200 and an `outcome`. The whole preview is kept, since its `validation`,
/// `storage` or `precondition` says why. The server gives a rejection by the write guard
/// no code, so its outcome, `rejected`, stands for it, which is also the engine's code.
#[cfg(feature = "auth")]
fn refused_preview(j: &J) -> Option<J> {
    let outcome = j["outcome"].as_str()?;
    if matches!(outcome, "commit" | "no-change") {
        return None;
    }
    let mut j = j.clone();
    if j["code"].is_null() {
        j["code"] = outcome.into();
    }
    Some(j)
}

#[cfg(feature = "auth")]
fn prepare_merge(body: &mut J, dry_run: bool) -> Result<()> {
    if let Some(message) = body["message"].as_str() {
        sparkles::annotations::validate_user_message(message)?;
    }
    if dry_run {
        body["dryRun"] = true.into();
    }
    Ok(())
}

#[cfg(feature = "auth")]
fn remote_merge(a: &MergeArgs, res: Option<J>) -> Result<Out> {
    let (r, ds) = crate::cli::common::open_remote_dataset(
        a.target.server.as_deref(),
        a.target.dataset.as_deref(),
        a.target.insecure_http,
    )?;
    let mut body = json!({
        "source": a.source,
        "target": a.into,
        "ff": if a.replay { "replay" } else if a.ff_only { "only" } else { "auto" },
        "squash": a.squash,
        "exempt": a.exempt,
        "conflicts": a.conflicts,
        "onConflict": a.on_conflict,
        "inferences": if a.include_inferences { "include" } else { "exclude" },
    });
    if let Some(res) = res {
        body["resolutions"] = res;
    }
    // the server refuses a null head or id, so only those given are sent
    let expect: serde_json::Map<String, J> = [
        ("source", a.expect_source.map(J::from)),
        ("target", a.expect_target.map(J::from)),
        (
            "sourceId",
            a.expect_source_id.map(|id| id.to_string().into()),
        ),
        (
            "targetId",
            a.expect_target_id.map(|id| id.to_string().into()),
        ),
    ]
    .into_iter()
    .filter_map(|(k, v)| Some((k.to_string(), v?)))
    .collect();
    if !expect.is_empty() {
        body["expect"] = expect.into();
    }
    // the server records the caller it authenticated and requires admin on the target
    if let Some(reason) = &a.gate_override_reason {
        let checks: Vec<String> = a.gate_override_check.iter().map(|c| plain_iri(c)).collect();
        body["gateOverride"] = json!({ "reason": reason, "checks": checks });
    }
    if let Some(m) = &a.message {
        body["message"] = m.clone().into();
    }
    remote_conflict_outcome(
        &r,
        ds,
        a.dry_run,
        &format!("/api/v1/datasets/{ds}/merge"),
        body,
    )
}

#[cfg(not(feature = "auth"))]
fn remote_merge(_: &MergeArgs, _: Option<J>) -> Result<Out> {
    crate::cli::common::remote_unavailable()
}

/// A term as text: a number or string literal's lexical form, else N-Triples.
fn short(t: &J) -> String {
    let s = t.as_str().unwrap_or_default();
    if let Some(rest) = s.strip_prefix('"')
        && let Some((lex, dt)) = rest.split_once("\"^^<")
        && dt.starts_with("http://www.w3.org/2001/XMLSchema#")
    {
        return lex.to_string();
    }
    s.to_string()
}

/// The code and message of a refusal's JSON.
fn refusal_text(j: &J) -> String {
    let error = j["error"].as_str().unwrap_or("the write would be refused");
    match j["code"].as_str() {
        Some(code) => format!("{code}: {error}"),
        None => error.to_string(),
    }
}

/// The human-facing error line for a refusal, with terminal controls neutralized.
fn refusal_human_line(j: &J) -> String {
    format!(
        "Error: {}",
        crate::cli::style::sanitize_terminal_text(&refusal_text(j))
    )
}

fn print_merge(out: &Out, a: &MergeArgs) -> Result<()> {
    let j = out.json();
    if let Out::Refused(j) = out {
        if crate::cli::report::structured() {
            eprintln!(
                "{}",
                json!({"code":j["code"],"error":refusal_text(j),"hint":"Review the conflicting changes and validation findings."})
            );
        } else {
            eprintln!("{}", refusal_human_line(j));
        }
    }
    if a.format == "json" {
        let mut doc = j.clone();
        crate::cli::report::envelope(
            &mut doc,
            "branch merge",
            if a.dry_run {
                "preview"
            } else if out.code() == 0 {
                "ok"
            } else {
                "partial"
            },
        );
        return crate::cli::report::line(&mut std::io::stdout().lock(), &doc);
    }
    write_merge_text(
        &mut std::io::stdout().lock(),
        out,
        &a.source,
        &a.into,
        a.dry_run,
    )?;
    Ok(())
}

fn write_merge_text(
    w: &mut impl std::io::Write,
    out: &Out,
    source: &str,
    into: &str,
    dry_run: bool,
) -> std::io::Result<()> {
    use crate::cli::style::sanitize_inline;

    let j = out.json();
    if let Out::Refused(j) = out {
        write_gate(w, &j["gate"])?;
        if dry_run && !j["gate"].is_null() {
            writeln!(w, "the merge would be refused")?;
        } else {
            writeln!(w, "nothing merged")?;
        }
        return Ok(());
    }
    let base = match j["base"]["branch"].as_str() {
        Some(b) => format!(
            ", base {}@{}",
            sanitize_inline(b),
            sanitize_inline(&j["base"]["seq"].to_string())
        ),
        None => String::new(),
    };
    writeln!(
        w,
        "merge {} (commit {}) into {} (commit {}){base}",
        sanitize_inline(source),
        sanitize_inline(&j["source"]["seq"].to_string()),
        sanitize_inline(into),
        sanitize_inline(&j["target"]["seq"].to_string())
    )?;
    match out {
        Out::Done(j) if j["upToDate"] == true => writeln!(w, "already up to date, nothing merged")?,
        Out::Done(j) if gate_blocks(&j["gate"]) => {
            write_gate(w, &j["gate"])?;
            writeln!(w, "the merge would be refused")?;
        }
        Out::Done(j) => {
            let replayed = j["replayed"].as_array().map_or(0, Vec::len);
            let what = if replayed > 0 {
                "replay"
            } else if j["squashed"] == true {
                "squash"
            } else if j["fastForward"] == true {
                "fast-forward"
            } else {
                "three-way merge"
            };
            let verb = if dry_run { "would merge" } else { "merged" };
            let commit = match j["commit"].as_u64().or(j["commit"]["seq"].as_u64()) {
                Some(c) => format!(" as commit {c}"),
                None => String::new(),
            };
            writeln!(
                w,
                "{verb} ({what}): +{} -{}{commit}; {} conflicts, {} resolved",
                sanitize_inline(&j["changes"]["inserted"].to_string()),
                sanitize_inline(&j["changes"]["deleted"].to_string()),
                j["conflicts"]["found"].as_u64().unwrap_or(0),
                j["conflicts"]["resolved"].as_u64().unwrap_or(0)
            )?;
            if let Some(by) = j["gate"]["overridden"]["principal"].as_str() {
                writeln!(
                    w,
                    "the merge gate was overridden by {}",
                    sanitize_inline(by)
                )?;
            }
        }
        Out::Conflicts(j) => write_conflicts(w, j, into, source)?,
        Out::Refused(_) => {}
    }
    Ok(())
}

/// The suites a gate verdict failed and, when an administrator can override it, the
/// options that do, bound to the branches and heads the verdict is about.
fn write_gate(w: &mut impl std::io::Write, gate: &J) -> std::io::Result<()> {
    use crate::cli::style::sanitize_inline;

    let mut checks: Vec<&str> = Vec::new();
    let mut judged = true;
    for s in gate["suites"].as_array().into_iter().flatten() {
        if s["passed"] == true {
            continue;
        }
        writeln!(
            w,
            "GATE  <{}> failed",
            sanitize_inline(s["suite"].as_str().unwrap_or_default())
        )?;
        let blocked: Vec<&str> = s["blocked"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(J::as_str)
            .collect();
        for c in &blocked {
            writeln!(w, "  blocked by <{}>", sanitize_inline(c))?;
        }
        if let Some(code) = s["error"].as_str() {
            writeln!(
                w,
                "  not judged ({}), which no override covers",
                sanitize_inline(code)
            )?;
        }
        judged &= s["error"].is_null() && !blocked.is_empty();
        checks.extend(blocked);
    }
    let (source, target) = (&gate["source"], &gate["target"]);
    if let (true, Some(sid), Some(tid)) = (
        judged,
        source["branchId"].as_str(),
        target["branchId"].as_str(),
    ) {
        let mut options = vec![
            "--gate-override-reason REASON".to_string(),
            format!(
                "--expect-source {} --expect-source-id {}",
                sanitize_inline(&source["seq"].to_string()),
                sanitize_inline(sid)
            ),
            format!(
                "--expect-target {} --expect-target-id {}",
                sanitize_inline(&target["seq"].to_string()),
                sanitize_inline(tid)
            ),
        ];
        options.extend(checks.iter().map(|c| {
            format!(
                "--gate-override-check {}",
                sanitize_inline(&shell_quoted(c))
            )
        }));
        writeln!(w, "An administrator of the target can override it with:")?;
        writeln!(w, "  {}", options.join(" \\\n  "))?;
    }
    Ok(())
}

/// `s` as one word of a POSIX shell. An IRI may hold an apostrophe, which ends a quoted
/// string and is written between two of them.
fn shell_quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The cells of a conflict report, and how to resolve them.
fn print_conflicts(j: &J, ours: &str, theirs: &str) {
    let _ = write_conflicts(&mut std::io::stdout().lock(), j, ours, theirs);
}

fn write_conflicts(
    w: &mut impl std::io::Write,
    j: &J,
    ours: &str,
    theirs: &str,
) -> std::io::Result<()> {
    use crate::cli::style::sanitize_inline;

    let ours = sanitize_inline(j["target"]["branch"].as_str().unwrap_or(ours));
    let theirs = sanitize_inline(j["source"]["branch"].as_str().unwrap_or(theirs));
    for c in j["cells"].as_array().into_iter().flatten() {
        let graph = sanitize_inline(c["graph"].as_str().unwrap_or("(default graph)"));
        writeln!(
            w,
            "CONFLICT  {} {}  {graph}",
            sanitize_inline(c["subject"].as_str().unwrap_or_default()),
            sanitize_inline(c["predicate"].as_str().unwrap_or(""))
        )?;
        let vals = |v: &J| {
            v.as_array()
                .into_iter()
                .flatten()
                .map(|item| sanitize_inline(&short(item)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        writeln!(w, "  base    {}", vals(&c["base"]))?;
        writeln!(w, "  ours    {}   ({ours})", vals(&c["ours"]))?;
        writeln!(w, "  theirs  {}   ({theirs})", vals(&c["theirs"]))?;
    }
    let n = j["conflicts"]
        .as_u64()
        .or(j["conflictCount"].as_u64())
        .unwrap_or(0);
    writeln!(
        w,
        "{n} conflict{}, nothing merged. Resolve with --on-conflict or --resolve FILE.",
        if n == 1 { "" } else { "s" }
    )
}

// ------------------------------------------------------ revert and cherry-pick ------

/// The options of `sparkles revert` and `sparkles cherry-pick`, which write to the
/// branch of the global `--branch` (main by default).
#[derive(Args, Debug)]
pub struct PickArgs {
    #[command(flatten)]
    pub target: Target,
    /// What counts as one value when both sides changed it: cell, subject or quad
    #[arg(long, default_value = "cell")]
    pub conflicts: String,
    /// The rule for conflicts --resolve does not cover: fail, ours, theirs or union
    #[arg(long, default_value = "fail")]
    pub on_conflict: String,
    /// A JSON array of resolutions ({graph, subject?, predicate?, take, objects?})
    #[arg(long, value_name = "FILE.json")]
    pub resolve: Option<PathBuf>,
    /// A predicate whose cells never conflict here (repeatable)
    #[arg(long, value_name = "IRI")]
    pub exempt: Vec<String>,
    /// The head of the branch the conflicts were read at
    #[arg(long)]
    pub expect_target: Option<u64>,
    /// Include the inferred graph
    #[arg(long)]
    pub include_inferences: bool,
    /// The commit's message
    #[arg(long)]
    pub message: Option<String>,
    /// Show what it would do, and write nothing
    #[arg(long)]
    pub dry_run: bool,
    /// text or json
    #[arg(long, default_value = "text")]
    pub format: String,
}

#[derive(Args, Debug)]
pub struct RevertArgs {
    /// The commit to revert, in the history of the --branch branch
    pub commit: u64,
    #[command(flatten)]
    pub pick: PickArgs,
}

#[derive(Args, Debug)]
pub struct CherryPickArgs {
    /// The branch whose history holds the commit
    pub source: String,
    /// The commit to apply to the --branch branch
    pub commit: u64,
    #[command(flatten)]
    pub pick: PickArgs,
}

/// What a commit-level merge does.
pub enum Pick {
    Revert { commit: u64 },
    CherryPick { source: String, commit: u64 },
}

/// `sparkles revert`: 0 after the commit or when there is nothing to undo, 2 when
/// conflicts stopped it.
pub fn run_pick(pick: Pick, a: PickArgs, opts: StoreOptions) -> Result<i32> {
    if !matches!(a.format.as_str(), "text" | "json") {
        bail!("--format: text or json, not {}", a.format);
    }
    let branch = branch().unwrap_or(MAIN).to_string();
    let resolutions: Option<J> = match &a.resolve {
        Some(f) => Some(
            serde_json::from_slice(
                &std::fs::read(f).with_context(|| format!("reading {}", f.display()))?,
            )
            .with_context(|| format!("{}: not JSON", f.display()))?,
        ),
        None => None,
    };
    let out = match &a.target.loc {
        Some(loc) => local_pick(loc, &pick, &branch, &a, resolutions.as_ref(), opts)?,
        None => remote_pick(&pick, &branch, &a, resolutions)?,
    };
    let code = out.code();
    let j = out.json();
    if let Out::Refused(j) = &out {
        if crate::cli::report::structured() {
            eprintln!(
                "{}",
                json!({"code":j["code"],"error":refusal_text(j),"hint":"Review the conflicting changes and validation findings."})
            );
        } else {
            eprintln!("{}", refusal_human_line(j));
        }
    }
    if a.format == "json" {
        println!("{}", serde_json::to_string_pretty(j)?);
        return Ok(code);
    }
    if matches!(out, Out::Refused(_)) {
        println!("nothing changed");
        return Ok(code);
    }
    let what = match &pick {
        Pick::Revert { commit } => format!(
            "revert commit {commit} on {}",
            crate::cli::style::sanitize_inline(&branch)
        ),
        Pick::CherryPick { source, commit } => {
            format!(
                "cherry-pick commit {commit} of {} into {}",
                crate::cli::style::sanitize_inline(source),
                crate::cli::style::sanitize_inline(&branch)
            )
        }
    };
    println!(
        "{what} (commit {})",
        crate::cli::style::sanitize_inline(&j["target"]["seq"].to_string())
    );
    match &out {
        Out::Done(j) if j["upToDate"] == true => println!("nothing to change"),
        Out::Done(j) => {
            let verb = if a.dry_run { "would change" } else { "changed" };
            let commit = match j["commit"].as_u64().or(j["commit"]["seq"].as_u64()) {
                Some(c) => format!(" as commit {c}"),
                None => String::new(),
            };
            println!(
                "{verb}: +{} -{}{commit}; {} conflicts, {} resolved",
                crate::cli::style::sanitize_inline(&j["changes"]["inserted"].to_string()),
                crate::cli::style::sanitize_inline(&j["changes"]["deleted"].to_string()),
                j["conflicts"]["found"].as_u64().unwrap_or(0),
                j["conflicts"]["resolved"].as_u64().unwrap_or(0)
            );
        }
        Out::Conflicts(j) => {
            let theirs = match &pick {
                Pick::Revert { .. } => branch.clone(),
                Pick::CherryPick { source, .. } => source.clone(),
            };
            print_conflicts(j, &branch, &theirs)
        }
        Out::Refused(_) => {}
    }
    Ok(code)
}

fn pick_options(a: &PickArgs, res: Option<&J>) -> Result<MergeOptions> {
    let mut o = MergeOptions {
        scope: ConflictScope::parse(&a.conflicts)
            .with_context(|| format!("--conflicts: cell, subject or quad, not {}", a.conflicts))?,
        on_conflict: match a.on_conflict.as_str() {
            "fail" => None,
            t => Some(
                Take::parse(t)
                    .filter(|t| *t != Take::Base)
                    .with_context(|| {
                        format!("--on-conflict: fail, ours, theirs or union, not {t}")
                    })?,
            ),
        },
        expect_target: a.expect_target,
        include_inferences: a.include_inferences,
        exempt: exempt_predicates(&a.exempt)?,
        ..Default::default()
    };
    if let Some(m) = &a.message {
        o.write.message = sparkles::annotations::validate_user_message(m)?;
    }
    if let Some(rs) = res {
        for r in rs
            .as_array()
            .context("--resolve: a JSON array of resolutions")?
        {
            o.resolutions.push(parse_resolution(r)?);
        }
    }
    Ok(o)
}

fn local_pick(
    loc: &Path,
    pick: &Pick,
    branch: &str,
    a: &PickArgs,
    res: Option<&J>,
    opts: StoreOptions,
) -> Result<Out> {
    let s = Store::open_existing(loc, opts, None)?;
    // the branch's write-time validation, as for any write
    if branch == MAIN {
        crate::write_validation::install(&s)?;
    } else {
        let b = s.branch(branch)?;
        crate::write_validation::install(&b)?;
    }
    let o = pick_options(a, res)?;
    if a.dry_run {
        let r = match pick {
            Pick::Revert { commit } => s.preview_revert(branch, *commit, &o)?,
            Pick::CherryPick { source, commit } => {
                s.preview_cherry_pick(source, *commit, branch, &o)?
            }
        };
        return Ok(match &r.conflicts {
            Some(c) => Out::Conflicts(conflicts_json(c)),
            None => Out::Done(report_json(&r)),
        });
    }
    let out = match pick {
        Pick::Revert { commit } => s.revert(branch, *commit, &o)?,
        Pick::CherryPick { source, commit } => s.cherry_pick(source, *commit, branch, &o)?,
    };
    Ok(match out {
        MergeOutcome::UpToDate(r) | MergeOutcome::Merged(r) => Out::Done(report_json(&r)),
        MergeOutcome::Conflicts(c) => Out::Conflicts(conflicts_json(&c)),
    })
}

#[cfg(feature = "auth")]
fn remote_pick(pick: &Pick, branch: &str, a: &PickArgs, res: Option<J>) -> Result<Out> {
    let (r, ds) = crate::cli::common::open_remote_dataset(
        a.target.server.as_deref(),
        a.target.dataset.as_deref(),
        a.target.insecure_http,
    )?;
    let mut q = form_urlencoded::Serializer::new(String::new());
    q.append_pair("branch", branch);
    let route = match pick {
        Pick::Revert { commit } => {
            q.append_pair("commit", &commit.to_string());
            "revert"
        }
        Pick::CherryPick { source, commit } => {
            q.append_pair("source", source);
            q.append_pair("commit", &commit.to_string());
            "cherry-pick"
        }
    };
    let mut body = json!({
        "exempt": a.exempt,
        "conflicts": a.conflicts,
        "onConflict": a.on_conflict,
        "inferences": if a.include_inferences { "include" } else { "exclude" },
    });
    if let Some(res) = res {
        body["resolutions"] = res;
    }
    if let Some(t) = a.expect_target {
        body["expect"] = json!({ "target": t });
    }
    if let Some(m) = &a.message {
        body["message"] = m.clone().into();
    }
    let path = format!("/api/v1/datasets/{ds}/{route}?{}", q.finish());
    remote_conflict_outcome(&r, ds, a.dry_run, &path, body)
}

#[cfg(not(feature = "auth"))]
fn remote_pick(_: &Pick, _: &str, _: &PickArgs, _: Option<J>) -> Result<Out> {
    crate::cli::common::remote_unavailable()
}

/// The IRIs of `--exempt`, as `<iri>` or plain.
fn exempt_predicates(ps: &[String]) -> Result<Vec<oxrdf::NamedNode>> {
    ps.iter()
        .map(|p| {
            let p = p.trim_start_matches('<').trim_end_matches('>');
            oxrdf::NamedNode::new(p).with_context(|| format!("--exempt: not an IRI: {p}"))
        })
        .collect()
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    #[test]
    fn suggested_checks_are_one_shell_word() {
        assert_eq!(shell_quoted("urn:a#b"), "'urn:a#b'");
        assert_eq!(shell_quoted("urn:it's"), r"'urn:it'\''s'");
        #[cfg(unix)]
        for iri in ["urn:it's", "urn:'';$(id)'", "''"] {
            let o = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("printf %s {}", shell_quoted(iri)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(o.stdout).unwrap(), iri);
        }
    }

    #[cfg(feature = "auth")]
    #[test]
    fn a_preview_carries_every_option_or_is_refused() {
        let body = json!({
            "source": "a b", "ff": "only", "squash": true, "message": "m",
            "exempt": ["urn:p", "urn:q"], "inferences": "include",
        });
        let mut preview = body.clone();
        prepare_merge(&mut preview, true).unwrap();
        assert_eq!(
            preview.as_object_mut().unwrap().remove("dryRun"),
            Some(json!(true))
        );
        assert_eq!(preview, body);
        let e = prepare_merge(&mut json!({ "message": "a\u{7}b" }), true).unwrap_err();
        assert!(e.to_string().contains("U+0007"), "{e}");
    }

    #[cfg(feature = "auth")]
    #[test]
    fn a_preview_of_a_refused_commit_is_a_refusal() {
        for outcome in ["commit", "no-change"] {
            assert!(refused_preview(&json!({ "outcome": outcome, "merge": {} })).is_none());
        }
        for (outcome, sent, code) in [
            ("rejected", J::Null, "rejected"),
            ("storage-refused", "storage-full".into(), "storage-full"),
            ("storage-refused", J::Null, "storage-refused"),
            (
                "precondition-failed",
                "precondition-failed".into(),
                "precondition-failed",
            ),
        ] {
            let mut doc = json!({ "outcome": outcome, "error": "why", "merge": {} });
            if !sent.is_null() {
                doc["code"] = sent;
            }
            let j = refused_preview(&doc).unwrap();
            assert_eq!(j["code"], code);
            assert_eq!(refusal_text(&j), format!("{code}: why"));
            assert_eq!(Out::Refused(j).code(), 1);
        }
    }
}

#[cfg(test)]
mod relink_tests {
    use super::*;

    #[test]
    fn memory_branches_stay_unsupported() {
        let dataset = sparkles::Dataset::from_store(Store::in_memory(Default::default()));
        dataset.create_branch("dev", &Default::default()).unwrap();
        let branch = dataset.branch("dev").unwrap();
        let before = (branch.dataset_id(), branch.head_commit().seq);
        let result = relink_controlled(move |control| {
            Ok(dataset.relink_branch_with("dev", &Default::default(), &control)?)
        });
        assert!(matches!(
            result.unwrap_err().downcast_ref::<sparkles::Error>(),
            Some(sparkles::Error::Unsupported(_))
        ));
        assert_eq!((branch.dataset_id(), branch.head_commit().seq), before);
    }

    /// Exercise the actual terminal signal pump in an isolated test process: a writer
    /// retained in another process would prevent the CLI from opening the directory.
    #[cfg(unix)]
    #[test]
    fn ctrl_c_reaps_relink_worker_before_retained_writer_release() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        const CHILD: &str = "SPARKLES_TEST_RELINK_SIGNAL_CHILD";
        if let Ok(held) = std::env::var(CHILD) {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(&dir.path().join("db"), Default::default()).unwrap();
            store.compact().unwrap();
            let dataset = sparkles::Dataset::from_store(store);
            dataset.create_branch("dev", &Default::default()).unwrap();
            let branch = dataset.branch("dev").unwrap();
            let before = (branch.dataset_id(), branch.head_commit().seq);
            let current = branch.snapshot().generation.name.clone();
            let writer = if held == "main" {
                dataset.store().write()
            } else {
                branch.store().write()
            };
            let worker_dataset = dataset.clone();
            let error = relink_controlled(move |control| {
                Ok(worker_dataset.relink_branch_with("dev", &Default::default(), &control)?)
            })
            .unwrap_err();
            assert!(matches!(
                error.downcast_ref::<sparkles::Error>(),
                Some(sparkles::Error::Cancelled)
            ));
            assert_eq!(branch.snapshot().generation.name, current);
            // Reading the guarded head would itself wait for this retained writer.
            assert_eq!((branch.dataset_id(), branch.snapshot().commit), before);
            drop(writer);
            dataset
                .relink_branch_with("dev", &Default::default(), &sparkles::task::Control::none())
                .unwrap();
            branch
                .update("INSERT DATA { <urn:after-cancel> <urn:p> 1 }")
                .unwrap();
            return;
        }
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        for held in ["main", "branch"] {
            let mut child = Child(
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "cli::commands::branch::relink_tests::ctrl_c_reaps_relink_worker_before_retained_writer_release",
                        "--exact",
                        "--nocapture",
                    ])
                    .env(CHILD, held)
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            let stderr = child.0.stderr.take().unwrap();
            let (send, receive) = std::sync::mpsc::channel();
            let reader = std::thread::spawn(move || {
                let mut log = String::new();
                for line in BufReader::new(stderr).lines() {
                    let line = line.unwrap();
                    if line == "relinking branch" {
                        let _ = send.send(());
                    }
                    log.push_str(&line);
                    log.push('\n');
                }
                log
            });
            receive
                .recv_timeout(Duration::from_secs(10))
                .expect("relink worker must report after signal registration");
            // Give the worker time to reach the writer wait; the retained lock also
            // prevents an early successful publication if scheduling is delayed.
            std::thread::sleep(Duration::from_millis(50));
            use rustix::process::{Pid, Signal, kill_process};
            kill_process(Pid::from_child(&child.0), Signal::INT).unwrap();
            let start = Instant::now();
            let status = loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    break status;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "{held} writer cancellation blocked"
                );
                std::thread::sleep(Duration::from_millis(10));
            };
            let log = reader.join().unwrap();
            assert!(status.success(), "{held}: {log}");
            assert!(log.contains("cancelling (Ctrl-C again to quit)"), "{log}");
        }
    }

    #[test]
    fn branch_table_aligns_plain_and_styled() {
        use crate::cli::style::{Style, strip_ansi};

        let rows = vec![
            json!({
                "name": "main",
                "head": 12,
                "protected": true,
                "storage": { "linked": false, "generation": "gen-0001" },
                "note": "default"
            }),
            json!({
                "name": "dev",
                "head": 3,
                "from": { "branch": "main", "seq": 10 },
                "ahead": 2,
                "behind": 1,
                "protected": false,
                "storage": { "linked": true, "ownBytes": 1024 },
                "note": ""
            }),
        ];
        let mut plain_buf = Vec::new();
        write_branch_table(&mut plain_buf, &rows, Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(plain.starts_with("branch"));
        assert!(plain.contains("[protected] default"));
        assert!(plain.contains("main@10"));

        let mut styled_buf = Vec::new();
        write_branch_table(&mut styled_buf, &rows, Style::styled()).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(styled.contains('\x1b'));
        assert_eq!(strip_ansi(&styled), plain);
    }

    #[test]
    fn branch_table_sanitizes_untrusted_notes_and_names() {
        use crate::cli::style::{Style, strip_ansi};

        let rows = vec![json!({
            "name": "feat\x1b[31m",
            "head": 5,
            "from": { "branch": "main\x07", "seq": 1 },
            "ahead": 1,
            "behind": 0,
            "protected": true,
            "storage": { "linked": false, "generation": "gen\u{9b}1m" },
            "note": "hello\x1b]0;pwn\x07\nsecond\rline\u{9b}31m"
        })];
        let mut plain_buf = Vec::new();
        write_branch_table(&mut plain_buf, &rows, Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(!plain.contains('\x07'));
        assert!(!plain.contains('\r'));
        assert!(!plain.contains('\u{9b}'));
        // Header + underline + 1 single-line data row.
        assert_eq!(plain.lines().count(), 3);

        let mut styled_buf = Vec::new();
        write_branch_table(&mut styled_buf, &rows, Style::styled()).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(!styled.contains('\x07'));
        assert!(!styled.contains('\r'));
        assert!(!styled.contains('\u{9b}'));
        assert_eq!(strip_ansi(&styled), plain);
    }

    #[test]
    fn branch_human_outputs_sanitize_control_sequences() {
        let assert_clean = |label: &str, text: &str| {
            assert!(!text.contains('\x1b'), "{label} leaked ESC: {text:?}");
            assert!(!text.contains('\x07'), "{label} leaked BEL: {text:?}");
            assert!(!text.contains('\u{9b}'), "{label} leaked C1 CSI: {text:?}");
        };

        // Branch creation notice (remote branch names).
        let created = format_created_branch_notice(&json!({
            "name": "feat\x1b[31m\x1b]0;pwn\x07",
            "from": { "branch": "main\u{9b}31m", "seq": 7 },
            "storage": { "linked": true }
        }));
        assert_clean("created notice", &created);
        assert!(created.contains("\\u{1b}[31m"));
        assert!(created.contains("\\u{9b}31m"));

        // Remote relink / progress task message.
        let task_msg = format_task_message("step 1\x1b[31m\x1b]0;title\x07\nstep 2\u{9b}2J");
        assert_clean("task message", &task_msg);
        assert!(task_msg.contains('\n'));
        assert!(task_msg.contains("\\u{1b}[31m"));

        // Merge refusal line (leaving refusal_text untouched for structured JSON).
        let refusal_doc = json!({
            "code": "gate-failed\x1b[31m",
            "error": "blocked\x1b]0;pwn\x07\u{9b}31m"
        });
        assert!(refusal_text(&refusal_doc).contains('\x1b'));
        let refusal_line = refusal_human_line(&refusal_doc);
        assert_clean("refusal line", &refusal_line);
        assert!(refusal_line.contains("\\u{1b}[31m"));

        // Merge report with gate override and refused gate report.
        let mut merge_buf = Vec::new();
        let done = Out::Done(json!({
            "source": { "seq": 2 },
            "target": { "seq": 1 },
            "base": { "branch": "base\x1b[31m", "seq": 1 },
            "changes": { "inserted": 3, "deleted": 1 },
            "conflicts": { "found": 0, "resolved": 0 },
            "gate": { "overridden": { "principal": "admin\x1b]0;pwn\x07" } }
        }));
        write_merge_text(&mut merge_buf, &done, "src\x1b[31m", "dst\u{9b}1m", false).unwrap();
        let merge_text = String::from_utf8(merge_buf).unwrap();
        assert_clean("merge text", &merge_text);

        let mut gate_buf = Vec::new();
        write_gate(
            &mut gate_buf,
            &json!({
                "suites": [{
                    "suite": "urn:suite\x1b[31m",
                    "passed": false,
                    "blocked": ["urn:check\x1b]0;pwn\x07"],
                    "error": null
                }, {
                    "suite": "urn:err\u{9b}31m",
                    "passed": false,
                    "blocked": [],
                    "error": "boom\x1b[31m"
                }],
                "source": { "seq": 4, "branchId": "sid\x1b[31m" },
                "target": { "seq": 2, "branchId": "tid\u{9b}31m" }
            }),
        )
        .unwrap();
        let gate_text = String::from_utf8(gate_buf).unwrap();
        assert_clean("gate report", &gate_text);
        assert!(gate_text.contains("\\u{1b}[31m"));
        assert!(gate_text.contains("\\u{9b}31m"));
    }
}
