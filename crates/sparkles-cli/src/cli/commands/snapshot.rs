//! `sparkles snapshot`: named snapshots and history retention.

use super::branch;
use crate::cli::progress::{Bar, QuietArg};
use crate::{http, parse_duration_ms};
use anyhow::{Context, Result, bail};
use clap::Subcommand;
use sparkles::store::StoreOptions;
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum SnapshotCmd {
    /// Pin a commit under a name (default: the head)
    Create {
        #[arg(long)]
        loc: PathBuf,
        name: String,
        /// N, commit:N, time:<RFC 3339>, snapshot:NAME
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        note: Option<String>,
        /// Remove the pin after this duration (90s, 30m, 12h, 7d, 2w) or at this RFC 3339
        /// time (a running server's history upkeep, or the next `snapshot gc`)
        #[arg(long)]
        expires: Option<String>,
        /// keep the pinned state materialized in a server's history cache
        #[arg(long)]
        warm: bool,
    },
    /// Inspect one named snapshot
    Show {
        #[arg(long)]
        loc: PathBuf,
        name: String,
        #[arg(long, default_value = "text", value_parser=["text","json"])]
        format: String,
    },
    /// List named snapshots
    List {
        #[arg(long)]
        loc: PathBuf,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// Rebuild the pinned state as its own generation
    Rebase {
        #[arg(long)]
        loc: PathBuf,
        name: String,
        #[command(flatten)]
        quiet: QuietArg,
    },
    /// Remove a named snapshot (and the history only it kept)
    Delete {
        #[arg(long)]
        loc: PathBuf,
        name: String,
    },
    /// Retained generations and readable commits
    History {
        #[arg(long)]
        loc: PathBuf,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// Keep the recent past readable: the last N commits and/or a duration (90s, 30m, 12h, 7d)
    Retain {
        #[arg(long)]
        loc: PathBuf,
        #[arg(long)]
        keep_commits: Option<u64>,
        #[arg(long)]
        keep_age: Option<String>,
        /// At most this much disk for generations only the window keeps (512MiB, 10GiB)
        #[arg(long)]
        max_bytes: Option<String>,
        /// turn retention off
        #[arg(long, conflicts_with_all = ["keep_commits", "keep_age", "max_bytes"])]
        off: bool,
    },
    /// Pin the head on a schedule as PREFIX<UTC time> and keep the newest few; without
    /// --every, list the schedules (or remove one with --remove)
    Schedule {
        #[arg(long)]
        loc: PathBuf,
        /// the names' prefix, such as daily-
        #[arg(long, required_unless_present = "remove", conflicts_with = "remove")]
        prefix: Option<String>,
        /// how often (30m, 12h, 1d, 1w)
        #[arg(long, requires = "prefix")]
        every: Option<String>,
        /// how many of the schedule's snapshots to keep
        #[arg(long, default_value_t = 7)]
        keep_last: u32,
        /// remove the schedule with this prefix (its snapshots stay)
        #[arg(long)]
        remove: Option<String>,
    },
    /// Drop expired pins, make the pins schedules call for, collect the history nothing
    /// keeps any more and prune the commit catalog (a running server does this every
    /// minute)
    Gc {
        #[arg(long)]
        loc: PathBuf,
    },
    /// Prune the metadata of commits that can no longer be read: keep the last N
    /// commits and/or those of a duration (90s, 30m, 12h, 7d), beyond the readable ones
    Catalog {
        #[arg(long)]
        loc: PathBuf,
        #[arg(long)]
        keep_commits: Option<u64>,
        #[arg(long)]
        keep_age: Option<String>,
        /// keep every commit's metadata (the default)
        #[arg(long, conflicts_with_all = ["keep_commits", "keep_age"])]
        off: bool,
    },
}

pub fn run(cmd: SnapshotCmd, opts: StoreOptions) -> Result<()> {
    use sparkles::history::{At, Retention};
    match cmd {
        SnapshotCmd::Create {
            loc,
            name,
            at,
            note,
            expires,
            warm,
        } => {
            let store = branch::open_db(&loc, opts)?;
            let at: At = at.as_deref().unwrap_or("head").parse()?;
            let expires = match expires {
                None => None,
                Some(e) => Some(match format!("time:{e}").parse::<At>() {
                    Ok(At::Time(ms)) => ms,
                    _ => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)?
                            .as_millis() as i64;
                        now + parse_duration_ms(&e)? as i64
                    }
                }),
            };
            let (s, created) = store.create_snapshot_opts(
                &name,
                &at,
                &sparkles::history::SnapshotOptions {
                    note,
                    expires_ms: expires,
                    warm,
                },
            )?;
            println!(
                "{} → commit {}{}",
                s.name,
                s.seq,
                if created { "" } else { " (already pinned)" }
            );
        }
        SnapshotCmd::Show { loc, name, format } => {
            let store = branch::open_db(&loc, opts)?;
            let snap = store
                .snapshots()
                .into_iter()
                .find(|s| s.name == name)
                .with_context(|| format!("no snapshot {name:?}"))?;
            if format == "json" {
                println!(
                    "{}",
                    serde_json::json!({"name":snap.name,"seq":snap.seq,"commit":snap.commit,"created":sparkles::commit::rfc3339_ms(snap.created_ms),"note":snap.note,"generation":snap.generation,"reconstructable":snap.reconstructable})
                );
            } else {
                println!(
                    "{} @ commit {}  {}",
                    snap.name,
                    snap.seq,
                    snap.note.unwrap_or_default()
                );
            }
        }
        SnapshotCmd::List { loc, format } => {
            let store = branch::open_db(&loc, opts)?;
            let snaps = store.snapshots();
            if format == "json" {
                let j: Vec<serde_json::Value> = snaps
                    .iter()
                    .map(|s| {
                        serde_json::json!({
                            "name": s.name, "seq": s.seq, "commit": s.commit,
                            "created": sparkles::commit::rfc3339_ms(s.created_ms),
                            "note": s.note, "generation": s.generation,
                            "reconstructable": s.reconstructable,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&j)?);
            } else {
                println!(
                    "{:<16} {:>8}  {:<24}  {:<10}  note",
                    "snapshot", "commit", "timestamp", "generation"
                );
                for s in snaps {
                    println!(
                        "{:<16} {:>8}  {:<24}  {:<10}  {}{}",
                        s.name,
                        s.seq,
                        s.commit.map(|c| c.timestamp()).unwrap_or_default(),
                        s.generation.unwrap_or_else(|| "-".into()),
                        s.note.unwrap_or_default(),
                        if s.reconstructable {
                            ""
                        } else {
                            "  (not reconstructable)"
                        }
                    );
                }
            }
        }
        SnapshotCmd::Rebase { loc, name, quiet } => {
            let store = branch::open_db(&loc, opts)?;
            let bar = Bar::new(quiet.quiet);
            let pin = store.rebase_snapshot(&name, &bar.control())?;
            bar.finish();
            println!("rebased {name} at commit {}", pin.seq);
        }
        SnapshotCmd::Delete { loc, name } => {
            let store = branch::open_db(&loc, opts)?;
            if !store.delete_snapshot(&name)? {
                bail!("no snapshot '{name}'");
            }
            println!("deleted {name}");
        }
        SnapshotCmd::History { loc, format } => {
            let store = branch::open_db(&loc, opts)?;
            print_history(&store, &store.history(), &format)?;
        }
        SnapshotCmd::Retain {
            loc,
            keep_commits,
            keep_age,
            max_bytes,
            off,
        } => {
            let store = branch::open_db(&loc, opts)?;
            let r = if off {
                Retention::default()
            } else {
                Retention {
                    keep_commits,
                    keep_age_ms: keep_age.as_deref().map(parse_duration_ms).transpose()?,
                    max_bytes: max_bytes
                        .map(|b| {
                            http::history::parse_size(&serde_json::Value::String(b.clone()))
                                .with_context(|| format!("invalid size {b:?}: use 512MiB, 10GiB"))
                        })
                        .transpose()?,
                }
            };
            print_history(&store, &store.set_retention(r)?, "text")?;
        }
        SnapshotCmd::Schedule {
            loc,
            prefix,
            every,
            keep_last,
            remove,
        } => {
            let store = branch::open_db(&loc, opts)?;
            let mut all = store.schedules();
            if let Some(p) = remove {
                let before = all.len();
                all.retain(|s| s.prefix != p);
                if all.len() == before {
                    bail!("no schedule with the prefix {p:?}");
                }
                store.set_schedules(all.clone())?;
            } else if let (Some(prefix), Some(every)) = (prefix, every) {
                all.retain(|s| s.prefix != prefix);
                all.push(sparkles::history::Schedule {
                    prefix,
                    every_ms: parse_duration_ms(&every)?,
                    keep_last,
                });
                store.set_schedules(all.clone())?;
            }
            for s in &all {
                println!(
                    "{}<time>  every {}s  keep {}",
                    s.prefix,
                    s.every_ms / 1000,
                    s.keep_last
                );
            }
        }
        SnapshotCmd::Gc { loc } => {
            let store = branch::open_db(&loc, opts)?;
            let t = store.history_tick()?;
            for n in &t.created {
                println!("created {n}");
            }
            for n in t.expired.iter().chain(&t.rotated) {
                println!("removed {n}");
            }
            let pruned = t.pruned + store.prune_commits()?;
            if pruned > 0 {
                println!("pruned {pruned} commit records");
            }
            print_history(&store, &store.history(), "text")?;
        }
        SnapshotCmd::Catalog {
            loc,
            keep_commits,
            keep_age,
            off,
        } => {
            let store = branch::open_db(&loc, opts)?;
            let c = if off {
                sparkles::history::CatalogHorizon::default()
            } else {
                sparkles::history::CatalogHorizon {
                    keep_commits,
                    keep_age_ms: keep_age.as_deref().map(parse_duration_ms).transpose()?,
                }
            };
            print_history(&store, &store.set_catalog_horizon(c)?, "text")?;
        }
    }
    Ok(())
}

fn print_history(
    store: &sparkles::store::Store,
    h: &sparkles::history::HistoryStatus,
    format: &str,
) -> Result<()> {
    let from_log = store.reconstructable_from_log()?;
    if format == "json" {
        let j = serde_json::json!({
            "head": h.head,
            "reconstructable": h.reconstructable.iter().map(|(a, b)| serde_json::json!({"from": a, "to": b})).collect::<Vec<_>>(),
            "reconstructableFromLog": from_log.iter().map(|(a, b)| serde_json::json!({"from": a, "to": b})).collect::<Vec<_>>(),
            "bytes": h.bytes,
            "generations": h.generations.iter().map(|g| serde_json::json!({
                "name": g.name, "baseSeq": g.base_seq, "endSeq": g.end_seq, "bytes": g.bytes,
                "current": g.current, "heldBy": g.held_by.iter().map(|x| x.to_string()).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "retention": h.retention,
            "catalog": h.catalog,
            "firstRetained": h.first_commit,
            "snapshots": h.snapshots,
        });
        println!("{}", serde_json::to_string_pretty(&j)?);
        return Ok(());
    }
    let list = |ranges: &[(u64, u64)]| {
        let ranges: Vec<String> = ranges
            .iter()
            .map(|(a, b)| {
                if a == b {
                    a.to_string()
                } else {
                    format!("{a}..{b}")
                }
            })
            .collect();
        ranges.join(", ")
    };
    println!(
        "head {}   readable commits: {}",
        h.head,
        list(&h.reconstructable)
    );
    if !from_log.is_empty() {
        println!("readable from the change log: {}", list(&from_log));
    }
    for g in &h.generations {
        let held: Vec<String> = g.held_by.iter().map(|x| x.to_string()).collect();
        println!(
            "  {}  commits {}..{}  {}  {}",
            g.name,
            g.base_seq,
            g.end_seq,
            if g.current {
                "current".to_string()
            } else {
                format!("{} MiB", g.bytes >> 20)
            },
            held.join(", ")
        );
    }
    let r = &h.retention;
    println!(
        "retention: {}",
        match (r.keep_commits, r.keep_age_ms) {
            (None, None) => "off".to_string(),
            (c, a) => format!(
                "{}{}{}",
                c.map(|c| format!("last {c} commits ")).unwrap_or_default(),
                a.map(|a| format!("last {}s ", a / 1000))
                    .unwrap_or_default(),
                r.max_bytes
                    .map(|b| format!("at most {} MiB", b >> 20))
                    .unwrap_or_default()
            )
            .trim_end()
            .to_string(),
        }
    );
    let c = &h.catalog;
    println!(
        "commit catalog: from commit {}, {}",
        h.first_commit,
        match (c.keep_commits, c.keep_age_ms) {
            (None, None) => "keeps every commit".to_string(),
            (n, a) => format!(
                "keeps the readable commits{}{}",
                n.map(|n| format!(" and the last {n}")).unwrap_or_default(),
                a.map(|a| format!(" and those of the last {}s", a / 1000))
                    .unwrap_or_default()
            ),
        }
    );
    Ok(())
}
