//! `sparkles tasks`: the background tasks of a server, through `GET /api/v1/server/tasks`,
//! `GET /api/v1/server/tasks/{id}` and `POST /api/v1/server/tasks/{id}/cancel`.

use super::live::{LiveArgs, WatchArgs};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};

#[derive(Args, Debug)]
pub struct TasksArgs {
    #[command(flatten)]
    live: LiveArgs,
    #[command(flatten)]
    list: ListArgs,
    #[command(subcommand)]
    cmd: Option<TasksCmd>,
}

#[derive(Args, Clone, Debug)]
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
struct ListArgs {
    /// Only the tasks on this dataset, or that create it
    #[arg(long, value_name = "DS")]
    dataset: Option<String>,
    /// Only the queued and running tasks
    #[arg(long)]
    active: bool,
    #[command(flatten)]
    watch: WatchArgs,
}

#[derive(Subcommand, Debug)]
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
enum TasksCmd {
    /// List the tasks that the caller may see, with their progress (the default)
    List(ListArgs),
    /// Print one task. With --watch, follow it until it ends, with its progress on
    /// stderr, and exit with status 1 when it failed or was cancelled
    Show {
        /// The task's id
        id: String,
        #[command(flatten)]
        watch: WatchArgs,
    },
    /// Ask a task to stop. A task that does not accept cancellation, or that has ended,
    /// is an error
    Cancel {
        /// The task's id
        id: String,
    },
}

pub fn run(args: TasksArgs) -> Result<()> {
    let TasksArgs { live, list, cmd } = args;
    let outer = list.dataset.is_some() || list.active || list.watch.watch;
    let cmd = match cmd {
        None => TasksCmd::List(list),
        Some(_) if outer => bail!(
            "--dataset, --active and --watch belong after the subcommand, as in \
             `tasks list --active`"
        ),
        Some(cmd) => cmd,
    };
    remote::run(cmd, &live)
}

#[cfg(not(feature = "auth"))]
mod remote {
    pub fn run(_: super::TasksCmd, _: &super::LiveArgs) -> anyhow::Result<()> {
        anyhow::bail!("built without the remote client (cargo feature \"auth\")")
    }
}

#[cfg(feature = "auth")]
mod remote {
    use super::{LiveArgs, TasksCmd};
    use crate::cli::commands::live::{
        self, Format, StatusLine, clean, duration, print, print_json, shorten, table, text,
    };
    use crate::cli::commands::settings::enc;
    use crate::remote::Remote;
    use anyhow::{Result, bail};
    use chrono::{DateTime, Utc};
    use reqwest::Method;
    use serde_json::Value as J;

    /// The states of a task.
    const STATES: [&str; 5] = ["queued", "running", "done", "failed", "cancelled"];

    pub fn run(cmd: TasksCmd, args: &LiveArgs) -> Result<()> {
        let r = live::open(args)?;
        match cmd {
            TasksCmd::List(list) => {
                let dataset = list.dataset.as_deref().map(|d| d.trim_matches('/'));
                live::list(
                    args,
                    &list.watch,
                    || {
                        let mut rows = live::rows(&r, "/api/v1/server/tasks", "tasks", &STATES)?;
                        rows.retain(|t| {
                            (!list.active || active(t)) && dataset.is_none_or(|d| concerns(t, d))
                        });
                        Ok(rows)
                    },
                    |rows| render(rows, Utc::now()),
                )
            }
            TasksCmd::Show { id, watch } => {
                let mut task = fetch(&r, &id)?;
                if watch.watch {
                    let mut status = StatusLine::new(args.quiet)?;
                    while active(&task) {
                        status.draw(&progress_line(&task, Utc::now()));
                        std::thread::sleep(watch.interval);
                        task = fetch(&r, &id)?;
                    }
                }
                match args.format {
                    Format::Json => print_json(&task)?,
                    Format::Table => print(&details(&task, Utc::now()))?,
                }
                // The outcome belongs to a caller that waited for it.
                match task["state"].as_str() {
                    Some(state @ ("failed" | "cancelled")) if watch.watch => {
                        bail!("task {} {}", clean(&id), outcome(state))
                    }
                    _ => Ok(()),
                }
            }
            TasksCmd::Cancel { id } => cancel(&r, &id, args.format),
        }
    }

    fn outcome(state: &str) -> &'static str {
        if state == "failed" {
            "failed"
        } else {
            "was cancelled"
        }
    }

    fn path(id: &str) -> String {
        format!("/api/v1/server/tasks/{}", enc(id))
    }

    fn fetch(r: &Remote, id: &str) -> Result<J> {
        let answer = live::call(r, Method::GET, &path(id))?;
        match answer.status {
            200 => answer.one("task", &[("id", id)], &STATES),
            404 => bail!("no task {id:?} that this caller may see (404)"),
            _ => Err(answer.refused()),
        }
    }

    fn cancel(r: &Remote, id: &str, format: Format) -> Result<()> {
        let answer = live::call(r, Method::POST, &format!("{}/cancel", path(id)))?;
        match answer.status {
            202 => {
                // A task that waited for its turn has ended by the time of the answer.
                let task = answer.one(
                    "cancelled task",
                    &[("id", id)],
                    &["queued", "running", "cancelled"],
                )?;
                let done = if active(&task) {
                    "cancelling"
                } else {
                    "cancelled"
                };
                match format {
                    Format::Json => print_json(&task),
                    Format::Table => print(&format!("{done} task {}\n", clean(id))),
                }
            }
            404 => bail!("no task {id:?} that this caller may see (404)"),
            // the server says whether the task has ended or never accepts one
            409 if answer.json["code"] == "not-cancellable" => {
                bail!("{} (409)", answer.message())
            }
            _ => Err(answer.refused()),
        }
    }

    fn active(t: &J) -> bool {
        matches!(t["state"].as_str(), Some("queued" | "running"))
    }

    fn concerns(t: &J, dataset: &str) -> bool {
        t["dataset"] == dataset || t["target"] == dataset
    }

    /// The dataset, and the one that the task creates from it.
    fn dataset(t: &J) -> String {
        match (text(&t["dataset"]), text(&t["target"])) {
            (from, to) if to == "-" => from,
            (from, to) => format!("{from} -> {to}"),
        }
    }

    /// The step that the task names, or else its message.
    fn phase(t: &J) -> String {
        [&t["phase"], &t["detail"]["phase"], &t["message"]]
            .into_iter()
            .map(text)
            .find(|s| s != "-")
            .unwrap_or_else(|| "-".into())
    }

    /// The progress as a fraction.
    fn progress(t: &J) -> Option<f64> {
        t["progress"].as_f64().map(|p| p.clamp(0.0, 1.0))
    }

    /// Whole percents, rounded down so that only a finished task shows 100%. The server
    /// keeps an `f32`, whose 0.29 is a little less than that.
    fn percent(p: f64) -> String {
        format!("{:.0}%", (p * 100.0 + 1e-4).floor())
    }

    /// The remaining time, from a server that estimates it.
    fn eta(t: &J) -> Option<String> {
        [&t["etaSeconds"], &t["detail"]["etaSeconds"]]
            .into_iter()
            .find_map(J::as_f64)
            .filter(|s| *s >= 0.0)
            .map(|s| duration((s * 1000.0) as u64))
    }

    /// The time from the task's start to its end, or to `now` while it is active.
    fn elapsed(t: &J, now: DateTime<Utc>) -> Option<u64> {
        let at = |k: &str| {
            let s = t[k].as_str()?;
            Some(DateTime::parse_from_rfc3339(s).ok()?.with_timezone(&Utc))
        };
        let end = at("finishedAt").unwrap_or(now);
        // the two clocks may differ
        Some((end - at("startedAt")?).num_milliseconds().max(0) as u64)
    }

    fn or_dash(s: Option<String>) -> String {
        s.unwrap_or_else(|| "-".into())
    }

    fn render(rows: &[J], now: DateTime<Utc>) -> String {
        if rows.is_empty() {
            return "no tasks\n".into();
        }
        let rows: Vec<Vec<String>> = rows
            .iter()
            .map(|t| {
                vec![
                    text(&t["id"]),
                    text(&t["kind"]),
                    dataset(t),
                    text(&t["state"]),
                    shorten(&phase(t), 40),
                    or_dash(progress(t).map(percent)),
                    or_dash(eta(t)),
                    or_dash(elapsed(t, now).map(duration)),
                    if t["cancellable"] == true {
                        "yes"
                    } else {
                        "no"
                    }
                    .into(),
                ]
            })
            .collect();
        table(
            &[
                "ID",
                "KIND",
                "DATASET",
                "STATE",
                "PHASE",
                "PROGRESS",
                "ETA",
                "ELAPSED",
                "CANCELLABLE",
            ],
            &rows,
        )
    }

    /// One task, a member per line. The message is whole here.
    fn details(t: &J, now: DateTime<Utc>) -> String {
        let named = |v: String| Some(v).filter(|s| s != "-");
        let mut out = String::new();
        for (name, value) in [
            ("id", named(text(&t["id"]))),
            ("kind", named(text(&t["kind"]))),
            ("dataset", named(dataset(t))),
            ("state", named(text(&t["state"]))),
            (
                "phase",
                named(text(&t["phase"])).or_else(|| named(text(&t["detail"]["phase"]))),
            ),
            ("progress", progress(t).map(percent)),
            ("eta", eta(t).filter(|_| active(t))),
            ("started", named(text(&t["startedAt"]))),
            ("finished", named(text(&t["finishedAt"]))),
            ("elapsed", elapsed(t, now).map(duration)),
            (
                "cancellable",
                t["cancellable"]
                    .as_bool()
                    .map(|c| if c { "yes" } else { "no" }.into()),
            ),
            ("message", named(text(&t["message"]))),
        ] {
            if let Some(value) = value {
                out.push_str(&format!("{name:<11}  {value}\n"));
            }
        }
        out
    }

    /// The line that `show --watch` keeps on stderr: a bar when the task reports its
    /// progress, then what else it reports.
    fn progress_line(t: &J, now: DateTime<Utc>) -> String {
        const WIDTH: usize = 24;
        let mut parts = Vec::new();
        if let Some(p) = progress(t) {
            let full = (p * WIDTH as f64) as usize;
            parts.push(format!(
                "[{}{}] {:>4}",
                "#".repeat(full),
                "-".repeat(WIDTH - full),
                percent(p)
            ));
        }
        if let Some(elapsed) = elapsed(t, now) {
            parts.push(duration(elapsed));
        }
        if let Some(eta) = eta(t) {
            parts.push(format!("ETA {eta}"));
        }
        parts.push(match phase(t) {
            p if p == "-" => text(&t["state"]),
            p => p,
        });
        parts.join("  ")
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;

        fn now() -> DateTime<Utc> {
            "2026-01-01T00:01:30Z".parse().unwrap()
        }

        fn task() -> J {
            json!({
                "id": "7", "kind": "backup", "dataset": "wiki", "state": "running",
                "startedAt": "2026-01-01T00:00:00Z", "progress": 0.5,
                "message": "writing N-Quads", "cancellable": true,
            })
        }

        fn cells(line: &str) -> Vec<&str> {
            line.split("  ")
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect()
        }

        #[test]
        fn a_list_shows_progress_and_the_estimate_when_present() {
            let mut estimated = task();
            estimated["detail"] = json!({ "phase": "sort", "etaSeconds": 65 });
            estimated["target"] = "copy".into();
            let ended = json!({
                "id": "8", "kind": "compact", "dataset": "", "state": "failed",
                "startedAt": "2026-01-01T00:00:00Z", "finishedAt": "2026-01-01T00:00:02.5Z",
                "message": "x".repeat(100), "cancellable": false,
            });
            let out = render(&[task(), estimated, ended], now());
            let lines: Vec<&str> = out.lines().collect();
            assert_eq!(
                cells(lines[1]),
                [
                    "7",
                    "backup",
                    "wiki",
                    "running",
                    "writing N-Quads",
                    "50%",
                    "-",
                    "1m30s",
                    "yes"
                ]
            );
            assert_eq!(
                cells(lines[2]),
                [
                    "7",
                    "backup",
                    "wiki -> copy",
                    "running",
                    "sort",
                    "50%",
                    "1m05s",
                    "1m30s",
                    "yes"
                ]
            );
            let ended = cells(lines[3]);
            assert_eq!(ended[2], "-");
            assert_eq!(ended[4].chars().count(), 40);
            assert_eq!(ended[5..], ["-", "-", "2.5 s", "no"]);
            assert_eq!(render(&[], now()), "no tasks\n");
        }

        #[test]
        fn the_progress_line_draws_what_the_task_reports() {
            let mut t = task();
            assert_eq!(
                progress_line(&t, now()),
                "[############------------]  50%  1m30s  writing N-Quads"
            );
            t["etaSeconds"] = 90.into();
            t["progress"] = 1.5.into();
            t["phase"] = "seal\r\nfiles".into();
            assert_eq!(
                progress_line(&t, now()),
                "[########################] 100%  1m30s  ETA 1m30s  seal  files"
            );
            assert_eq!(
                progress_line(&json!({ "state": "queued" }), now()),
                "queued"
            );
        }

        #[test]
        fn filters_and_clocks() {
            assert!(active(&task()) && !active(&json!({ "state": "done" })));
            assert!(concerns(&task(), "wiki") && !concerns(&task(), "copy"));
            assert!(concerns(
                &json!({ "dataset": "wiki", "target": "copy" }),
                "copy"
            ));
            let early = "2025-12-31T23:59:00Z".parse().unwrap();
            assert_eq!(elapsed(&task(), early), Some(0));
            assert_eq!(elapsed(&json!({}), now()), None);
            assert_eq!(percent(0.999), "99%");
            assert_eq!(percent(f64::from(0.29f32)), "29%");
        }

        #[test]
        fn details_keep_the_whole_message() {
            let mut t = task();
            t["message"] = "m".repeat(200).into();
            let out = details(&t, now());
            assert!(out.contains(&"m".repeat(200)), "{out}");
            assert!(out.contains("progress     50%\n"), "{out}");
            assert!(!out.contains("eta") && !out.contains("finished"), "{out}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: TasksArgs,
    }

    fn parse(args: &[&str]) -> TasksArgs {
        Cli::try_parse_from(std::iter::once(&"tasks").chain(args))
            .unwrap()
            .args
    }

    #[test]
    fn list_is_the_default_and_quiet_reaches_every_subcommand() {
        let a = parse(&["--active", "--dataset", "wiki"]);
        assert!(a.cmd.is_none() && a.list.active && !a.live.quiet);
        for quiet in ["-q", "--quiet"] {
            for args in [
                vec![quiet],
                vec![quiet, "list"],
                vec!["list", "--watch", quiet],
                vec!["show", "7", "--watch", quiet],
                vec!["cancel", "7", quiet],
            ] {
                assert!(parse(&args).live.quiet, "{args:?}");
            }
        }
        let a = parse(&["show", "7", "--watch", "--interval", "0.5"]);
        assert!(matches!(&a.cmd, Some(TasksCmd::Show { id, watch })
            if id == "7" && watch.watch && watch.interval.as_millis() == 500));
    }

    #[test]
    fn list_options_before_another_subcommand_are_refused() {
        for flag in ["--active", "--watch"] {
            let e = run(parse(&[flag, "show", "7"])).unwrap_err();
            assert!(e.to_string().contains("after the subcommand"), "{e}");
        }
    }
}
