//! `sparkles running`: the queries that a server is running, with their live progress,
//! through `GET /api/v1/server/queries` and `DELETE /api/v1/server/queries/{id}`.

use super::live::{LiveArgs, WatchArgs};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};

#[derive(Args, Debug)]
pub struct RunningArgs {
    #[command(flatten)]
    live: LiveArgs,
    #[command(flatten)]
    list: ListArgs,
    #[command(subcommand)]
    cmd: Option<RunningCmd>,
}

#[derive(Args, Clone, Debug)]
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
struct ListArgs {
    /// Only the queries on this dataset
    #[arg(long, value_name = "DS")]
    dataset: Option<String>,
    #[command(flatten)]
    watch: WatchArgs,
}

#[derive(Subcommand, Debug)]
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
enum RunningCmd {
    /// List the running queries that the caller may see, with their phase, rows, and
    /// time and memory against their limits (the default)
    List(ListArgs),
    /// Cancel one query, which ends at its next resource check
    Cancel {
        /// The query's id, which its response names in Sparkles-Query-Id
        id: String,
        /// The registration, when several queries use the id
        #[arg(long, value_name = "KEY")]
        registration: Option<String>,
        /// Only a query of this principal, such as user:bob
        #[arg(long)]
        principal: Option<String>,
    },
}

pub fn run(args: RunningArgs) -> Result<()> {
    let RunningArgs { live, list, cmd } = args;
    let outer = list.dataset.is_some() || list.watch.watch;
    let cmd = match cmd {
        None => RunningCmd::List(list),
        Some(_) if outer => {
            bail!("--dataset and --watch belong after the subcommand, as in `running list --watch`")
        }
        Some(cmd) => cmd,
    };
    remote::run(cmd, &live)
}

#[cfg(not(feature = "auth"))]
mod remote {
    pub fn run(_: super::RunningCmd, _: &super::LiveArgs) -> anyhow::Result<()> {
        anyhow::bail!("built without the remote client (cargo feature \"auth\")")
    }
}

#[cfg(feature = "auth")]
mod remote {
    use super::{LiveArgs, RunningCmd};
    use crate::cli::commands::live::{
        self, Format, clean, duration, of_limit, print, print_json, table, text,
    };
    use crate::cli::commands::settings::enc;
    use anyhow::{Result, bail};
    use reqwest::Method;
    use serde_json::Value as J;

    const CANCELLING: &str = "cancelling";
    /// The states of a running query.
    const STATES: [&str; 2] = ["running", CANCELLING];

    pub fn run(cmd: RunningCmd, args: &LiveArgs) -> Result<()> {
        let r = live::open(args)?;
        match cmd {
            RunningCmd::List(list) => {
                let mut path = "/api/v1/server/queries".to_string();
                if let Some(ds) = &list.dataset {
                    path = format!("{path}?dataset={}", enc(ds.trim_matches('/')));
                }
                live::list(
                    args,
                    &list.watch,
                    || live::rows(&r, &path, "running queries", &STATES),
                    render,
                )
            }
            RunningCmd::Cancel {
                id,
                registration,
                principal,
            } => {
                let path = cancel_path(&id, registration.as_deref(), principal.as_deref());
                let answer = live::call(&r, Method::DELETE, &path)?;
                match answer.status {
                    202 => {
                        let selected = [
                            ("id", Some(&id)),
                            ("registration", registration.as_ref()),
                            ("principal", principal.as_ref()),
                        ];
                        let selected: Vec<(&str, &str)> = selected
                            .into_iter()
                            .filter_map(|(k, v)| Some((k, v?.as_str())))
                            .collect();
                        let query = answer.one("cancelled query", &selected, &[CANCELLING])?;
                        match args.format {
                            Format::Json => print_json(&query),
                            Format::Table => print(&format!("cancelling query {}\n", clean(&id))),
                        }
                    }
                    404 => bail!("no running query {id:?} that this caller may see (404)"),
                    409 => bail!(
                        "several running queries use the id {id:?} (409): select one with \
                         --registration, which `sparkles running list --format json` shows"
                    ),
                    _ => Err(answer.refused()),
                }
            }
        }
    }

    fn cancel_path(id: &str, registration: Option<&str>, principal: Option<&str>) -> String {
        let query: Vec<String> = [("registration", registration), ("principal", principal)]
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| format!("{k}={}", enc(v))))
            .collect();
        let sep = if query.is_empty() { "" } else { "?" };
        format!("/api/v1/server/queries/{}{sep}{}", enc(id), query.join("&"))
    }

    fn render(rows: &[J]) -> String {
        if rows.is_empty() {
            return "no running queries\n".into();
        }
        let rows: Vec<Vec<String>> = rows.iter().map(row).collect();
        table(
            &[
                "ID",
                "DATASET",
                "BRANCH",
                "PRINCIPAL",
                "STATE",
                "ELAPSED",
                "PHASE",
                "ROWS",
                "MEMORY",
            ],
            &rows,
        )
    }

    /// A server without the live progress of a query shows dashes for it.
    fn row(q: &J) -> Vec<String> {
        let n = |k: &str| q[k].as_u64();
        vec![
            text(&q["id"]),
            text(&q["dataset"]),
            text(&q["branch"]),
            text(&q["principal"]),
            text(&q["state"]),
            of_limit(n("elapsedMs"), n("timeoutMs"), duration),
            text(&q["phase"]),
            n("rowsEmitted").map_or_else(|| "-".into(), |n| n.to_string()),
            of_limit(
                n("memoryBytes"),
                n("memoryLimitBytes"),
                sparkles::error::human_bytes,
            ),
        ]
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;

        #[test]
        fn rows_show_progress_against_the_limits() {
            let out = render(&[
                json!({
                    "id": "q-1", "registration": "r", "dataset": "wiki", "branch": "main",
                    "principal": "user:bob", "state": "running", "elapsedMs": 1250,
                    "timeoutMs": 30000, "phase": "sorting", "rowsEmitted": 0,
                    "memoryBytes": 1536, "memoryLimitBytes": 1 << 30,
                }),
                json!({
                    "id": "q\x1b[2J", "dataset": "wiki", "branch": "main",
                    "principal": "anonymous", "state": "cancelling", "elapsedMs": 5,
                }),
            ]);
            let lines: Vec<Vec<&str>> = out
                .lines()
                .map(|l| {
                    l.split("  ")
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                        .collect()
                })
                .collect();
            assert_eq!(
                lines[1],
                [
                    "q-1",
                    "wiki",
                    "main",
                    "user:bob",
                    "running",
                    "1.2 s / 30.0 s",
                    "sorting",
                    "0",
                    "1.5 KiB / 1.0 GiB"
                ]
            );
            assert_eq!(
                lines[2],
                [
                    "q [2J",
                    "wiki",
                    "main",
                    "anonymous",
                    "cancelling",
                    "5 ms",
                    "-",
                    "-",
                    "-"
                ]
            );
            assert_eq!(render(&[]), "no running queries\n");
        }

        #[test]
        fn a_cancellation_encodes_its_selectors() {
            assert_eq!(
                cancel_path("a/b", None, None),
                "/api/v1/server/queries/a%2Fb"
            );
            assert_eq!(
                cancel_path("q", Some("r:1"), Some("user:bob")),
                "/api/v1/server/queries/q?registration=r%3A1&principal=user%3Abob"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::commands::live::Format;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: RunningArgs,
    }

    fn parse(args: &[&str]) -> RunningArgs {
        Cli::try_parse_from(std::iter::once(&"running").chain(args))
            .unwrap()
            .args
    }

    #[test]
    fn list_is_the_default_and_takes_the_same_options() {
        let a = parse(&["--dataset", "wiki", "--watch", "-q", "--format", "json"]);
        assert!(a.cmd.is_none() && a.list.watch.watch && a.live.quiet);
        assert_eq!(a.list.dataset.as_deref(), Some("wiki"));
        assert_eq!(a.live.format, Format::Json);
        let a = parse(&["list", "--dataset", "wiki", "--quiet"]);
        assert!(a.live.quiet);
        assert!(
            matches!(&a.cmd, Some(RunningCmd::List(l)) if l.dataset.as_deref() == Some("wiki"))
        );
        let a = parse(&["cancel", "q-1", "--registration", "r", "--format", "json"]);
        assert_eq!(a.live.format, Format::Json);
        assert!(matches!(a.cmd, Some(RunningCmd::Cancel { .. })));
    }

    #[test]
    fn list_options_before_another_subcommand_are_refused() {
        let e = run(parse(&["--dataset", "wiki", "cancel", "q-1"])).unwrap_err();
        assert!(e.to_string().contains("after the subcommand"), "{e}");
        assert!(Cli::try_parse_from(["running", "--interval", "1"]).is_err());
        assert!(Cli::try_parse_from(["running", "--format", "text"]).is_err());
    }
}
