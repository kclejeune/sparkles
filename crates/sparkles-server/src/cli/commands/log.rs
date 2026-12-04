//! `sparkles log`: read `dataset.json` and `commits.bin` without taking the database lock.

use super::branch;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct LogArgs {
    #[arg(long)]
    pub loc: PathBuf,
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
    /// text or json
    #[arg(long, default_value = "text")]
    pub format: String,
}

pub fn run(args: LogArgs) -> Result<()> {
    let LogArgs {
        loc,
        limit,
        before,
        after,
        at,
        format,
    } = args;
    // a branch's own commits, from its directory's files
    let loc = match branch::branch() {
        Some(b) => branch::branch_dir(&loc, b)?,
        None => loc,
    };
    print_log(&loc, limit, before, after, at.as_deref(), &format)
}

/// `sparkles log`: read `dataset.json` and `commits.bin` without taking the database lock.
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
    let readable = sparkles::history::reconstructable_offline(loc, id).unwrap_or_default();
    let readable_at = |s: u64| readable.iter().any(|&(a, b)| a <= s && s <= b);
    let pick: Vec<_> = if let Some(at) = at {
        let seq = match at {
            "head" => head,
            s => s
                .strip_prefix("commit:")
                .unwrap_or(s)
                .parse()
                .with_context(|| format!("invalid commit reference '{s}'"))?,
        };
        all.iter().filter(|c| c.seq == seq).copied().collect()
    } else if let Some(a) = after {
        all.iter()
            .filter(|c| c.seq > a)
            .take(limit)
            .copied()
            .collect()
    } else {
        let b = before.unwrap_or(u64::MAX);
        all.iter()
            .rev()
            .filter(|c| c.seq < b)
            .take(limit)
            .copied()
            .collect()
    };
    if format == "json" {
        let doc = serde_json::json!({
            "datasetId": id,
            "head": head,
            "firstRetained": first,
            "complete": true,
            "reconstructable": readable
                .iter()
                .map(|(a, b)| serde_json::json!({ "from": a, "to": b }))
                .collect::<Vec<_>>(),
            "commits": pick
                .iter()
                .map(|c| sparkles::commit::AnnotatedCommit {
                    commit: c,
                    annotation: notes.get(&c.seq),
                })
                .collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    println!("dataset {id}  head {head}  (* readable with --at)");
    println!(
        "{:>7}  {:<24}  {:<12} {:>10} {:>10} {:>12}  generation  message",
        "seq", "timestamp", "kind", "+inserted", "-deleted", "quads"
    );
    for c in pick {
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
        println!("{}", line.trim_end());
    }
    Ok(())
}
