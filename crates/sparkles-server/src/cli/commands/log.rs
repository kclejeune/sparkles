//! `sparkles log`: read `dataset.json` and `commits.bin` without taking the database lock.

use super::branch;
use crate::cli::report;
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::Path;

#[derive(clap::Args)]
pub struct LogArgs {
    #[command(flatten)]
    target: crate::cli::target::ReadTarget,
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    /// only commits before this seq (newest first)
    #[arg(long, conflicts_with = "after")]
    pub before: Option<u64>,
    /// only commits after this seq (oldest first)
    #[arg(long)]
    pub after: Option<u64>,
    /// one commit: N, commit:N or head
    #[arg(long, conflicts_with_all = ["before", "after"])]
    pub at: Option<String>,
    /// JSON and JSON Lines include the next exclusive --before or --after boundary.
    #[arg(long, default_value = "text", value_parser = report::with_lines)]
    pub format: String,
}

pub fn run(args: LogArgs) -> Result<()> {
    let LogArgs {
        target,
        limit,
        before,
        after,
        at,
        format,
    } = args;
    let loc = match target.resolve("log")? {
        crate::cli::target::Target::Local(loc) => loc,
        #[cfg(feature = "auth")]
        crate::cli::target::Target::Remote(target) => {
            anyhow::ensure!(format != "jsonl", "remote commits use --format json");
            let mut params = Vec::new();
            let route = if let Some(at) = at {
                anyhow::ensure!(
                    !at.is_empty() && !matches!(at.as_str(), "." | ".."),
                    "invalid commit reference"
                );
                format!("commits/{}", crate::cli::common::percent_encode(&at))
            } else {
                params.push(("limit", limit.to_string()));
                if let Some(n) = before {
                    params.push(("before", n.to_string()));
                }
                if let Some(n) = after {
                    params.push(("after", n.to_string()));
                }
                "commits".into()
            };
            return crate::cli::target::read_remote(target, &route, &params, "application/json");
        }
    };
    // a branch's own commits, from its directory's files
    let loc = match branch::branch() {
        Some(b) => branch::branch_dir(&loc, b)?,
        None => loc,
    };
    print_log(&loc, limit, before, after, at.as_deref(), &format)
}

fn print_log(
    loc: &Path,
    limit: usize,
    before: Option<u64>,
    after: Option<u64>,
    at: Option<&str>,
    format: &str,
) -> Result<()> {
    let Some((id, all)) = sparkles::commit::read_catalog(&loc.join("commits.bin"))? else {
        bail!(
            "{} has no commit catalog (not a database, or not opened by this version yet)",
            loc.display()
        );
    };
    let head = all.last().map_or(0, |c| c.seq);
    let first = all.first().map_or(0, |c| c.seq);
    let notes = sparkles::annotations::read(loc)?;
    // commits a point-in-time read can still see
    let readable = sparkles::history::reconstructable_offline(loc, id)
        .with_context(|| format!("finding the readable commits of {}", loc.display()))?;
    let readable_at = |s: u64| readable.iter().any(|&(a, b)| a <= s && s <= b);
    let eligible = if let Some(at) = at {
        let seq = match at {
            "head" => head,
            s => s
                .strip_prefix("commit:")
                .unwrap_or(s)
                .parse()
                .with_context(|| format!("invalid commit reference '{s}'"))?,
        };
        let start = all.partition_point(|c| c.seq < seq);
        &all[start..all.partition_point(|c| c.seq <= seq)]
    } else if let Some(a) = after {
        &all[all.partition_point(|c| c.seq <= a)..]
    } else {
        &all[..all.partition_point(|c| before.is_none_or(|b| c.seq < b))]
    };
    let take = if at.is_some() { 1 } else { limit };
    let page = || {
        (0..take.min(eligible.len())).map(|i| {
            if after.is_some() {
                &eligible[i]
            } else {
                &eligible[eligible.len() - 1 - i]
            }
        })
    };
    let more = take > 0 && eligible.len() > take;
    let next = if more {
        Some(if after.is_some() {
            serde_json::json!({"after": eligible[take - 1].seq})
        } else {
            serde_json::json!({"before": eligible[eligible.len() - take].seq})
        })
    } else {
        None
    };
    report::read_stdout(|out| {
        if format == "jsonl" {
            for c in page() {
                report::line(
                    out,
                    &serde_json::json!({"type": "commit", "version": report::VERSION,
                        "commit": sparkles::commit::AnnotatedCommit {commit:c, annotation: notes.get(&c.seq)}
                    }),
                )?;
            }
            return report::line(
                out,
                &serde_json::json!({"type":"summary","version":report::VERSION,
            "datasetId":id,"head":head,"firstRetained":first,"more":more,"next":next}),
            );
        }
        if format == "json" {
            let doc = serde_json::json!({
                "version": report::VERSION, "more": more, "next": next,
                "datasetId": id,
                "head": head,
                "firstRetained": first,
                "complete": true,
                "reconstructable": readable
                    .iter()
                    .map(|(a, b)| serde_json::json!({ "from": a, "to": b }))
                    .collect::<Vec<_>>(),
                "commits": page()
                    .map(|c| sparkles::commit::AnnotatedCommit {
                        commit: c,
                        annotation: notes.get(&c.seq),
                    })
                    .collect::<Vec<_>>(),
            });
            serde_json::to_writer_pretty(&mut *out, &doc)?;
            writeln!(out)?;
            return Ok(());
        }
        writeln!(out, "dataset {id}  head {head}  (* readable with --at)")?;
        writeln!(
            out,
            "{:>7}  {:<24}  {:<12} {:>10} {:>10} {:>12}  generation  message",
            "seq", "timestamp", "kind", "+inserted", "-deleted", "quads"
        )?;
        for c in page() {
            let approx = if c.exact { "" } else { "~" };
            let message = notes
                .get(&c.seq)
                .and_then(|a| a.message.as_deref())
                .map(|m| format!("  {m}"))
                .unwrap_or_default();
            // a write that bypassed the dataset's write-time validation
            let message = if c.unvalidated {
                format!("  [unvalidated]{message}")
            } else {
                message
            };
            let line = format!(
                "{:>6}{}  {:<24}  {:<12} {:>10} {:>10} {:>12}  {:<10}{message}",
                c.seq,
                if readable_at(c.seq) { "*" } else { " " },
                c.timestamp(),
                c.kind.name(),
                format!("{}{approx}", c.inserted),
                format!("{}{approx}", c.deleted),
                c.quads,
                c.generation_name()
            );
            writeln!(out, "{}", line.trim_end())?;
        }
        Ok(())
    })
}
