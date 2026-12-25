//! What `sparkles running` and `sparkles tasks` share: how they reach the server, their
//! tables, the refresh loop of `--watch` and the progress line of a task.

use anyhow::Result;
use clap::{Args, ValueEnum};
use std::time::Duration;

/// The options of every subcommand of `running` and `tasks`.
#[derive(Args, Debug)]
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
pub(crate) struct LiveArgs {
    /// The server (else SPARKLES_SERVER, or the saved default of `sparkles auth login`)
    #[arg(long, global = true, env = "SPARKLES_SERVER")]
    pub(crate) server: Option<String>,
    /// Allow plain http to a server other than localhost
    #[arg(long, global = true)]
    pub(crate) insecure_http: bool,
    /// Print a table or JSON
    #[arg(long, global = true, value_enum, default_value_t = Format::Table)]
    pub(crate) format: Format,
    /// Do not draw progress on stderr while watching
    #[arg(long, short, global = true)]
    pub(crate) quiet: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Format {
    Table,
    Json,
}

/// How often `--watch` asks the server again.
#[derive(Args, Clone, Debug)]
#[cfg_attr(not(feature = "auth"), allow(dead_code))]
pub(crate) struct WatchArgs {
    /// Ask the server again until interrupted
    #[arg(long)]
    pub(crate) watch: bool,
    /// Seconds between two requests of --watch
    #[arg(long, value_name = "SECS", default_value = "2", value_parser = interval, requires = "watch")]
    pub(crate) interval: Duration,
}

/// A refresh interval of a tenth of a second to an hour.
fn interval(s: &str) -> Result<Duration, String> {
    match s.parse::<f64>() {
        Ok(v) if (0.1..=3600.0).contains(&v) => Ok(Duration::from_secs_f64(v)),
        _ => Err(format!("expected 0.1 to 3600 seconds, not {s:?}")),
    }
}

#[cfg(feature = "auth")]
pub(crate) use remote::*;

#[cfg(feature = "auth")]
mod remote {
    use super::{Format, LiveArgs, WatchArgs};
    use crate::remote::Remote;
    use anyhow::{Context, Result, anyhow};
    use reqwest::Method;
    use serde_json::Value as J;
    use std::io::{IsTerminal, Write};

    /// An answer of the server: its status, its JSON (null when the body is not JSON)
    /// and the message of an error.
    pub(crate) struct Answer {
        pub(crate) status: u16,
        pub(crate) json: J,
        base: String,
    }

    impl Answer {
        pub(crate) fn ok(&self) -> bool {
            (200..300).contains(&self.status)
        }

        /// The server's own words for an error.
        pub(crate) fn message(&self) -> String {
            clean(self.json["error"].as_str().unwrap_or(""))
        }

        /// The refusals that every request shares, in words.
        pub(crate) fn refused(&self) -> anyhow::Error {
            let base = &self.base;
            match (self.status, self.message()) {
                (401, _) => {
                    anyhow!("not logged in to {base} (run: sparkles auth login --server {base})")
                }
                (s, m) if m.is_empty() => anyhow!("{base} answered HTTP {s}"),
                (s, m) => anyhow!("{m} ({s})"),
            }
        }
    }

    pub(crate) fn open(args: &LiveArgs) -> Result<Remote> {
        Remote::open(args.server.as_deref(), args.insecure_http)
    }

    pub(crate) fn call(r: &Remote, method: Method, path: &str) -> Result<Answer> {
        let resp = r
            .req(method, path)
            .header("accept", "application/json")
            .send()
            .with_context(|| format!("cannot reach {}", r.base))?;
        let status = resp.status().as_u16();
        let body = resp.text()?;
        Ok(Answer {
            status,
            json: serde_json::from_str(&body).unwrap_or(J::Null),
            base: r.base.clone(),
        })
    }

    /// The rows of a list.
    pub(crate) fn rows(r: &Remote, path: &str) -> Result<Vec<J>> {
        let answer = call(r, Method::GET, path)?;
        if !answer.ok() {
            return Err(answer.refused());
        }
        match answer.json {
            J::Array(rows) => Ok(rows),
            _ => Err(anyhow!("{} did not answer with a list", r.base)),
        }
    }

    /// Print the list that `fetch` reads, once or at every interval of `--watch`. A
    /// terminal shows the newest table in place of the one before, and another output
    /// gets the tables one after another. JSON is one document, or one line per refresh.
    pub(crate) fn list(
        args: &LiveArgs,
        watch: &WatchArgs,
        mut fetch: impl FnMut() -> Result<Vec<J>>,
        render: impl Fn(&[J]) -> String,
    ) -> Result<()> {
        let tty = std::io::stdout().is_terminal();
        let note = tty && !args.quiet && std::io::stderr().is_terminal();
        crate::cli::report::read_stdout(|out| {
            let mut first = true;
            loop {
                let rows = fetch()?;
                match args.format {
                    Format::Json if watch.watch => {
                        writeln!(out, "{}", serde_json::to_string(&rows)?)?
                    }
                    Format::Json => writeln!(out, "{}", serde_json::to_string_pretty(&rows)?)?,
                    Format::Table => {
                        let lead = match (watch.watch && tty, first) {
                            // the cursor to the top left, and the screen erased
                            (true, _) => "\x1b[H\x1b[2J",
                            (false, true) => "",
                            (false, false) => "\n",
                        };
                        write!(out, "{lead}{}", render(&rows))?;
                    }
                }
                out.flush()?;
                if !watch.watch {
                    return Ok(());
                }
                if note && args.format == Format::Table {
                    eprintln!(
                        "\nupdated {}, every {} s until Ctrl-C",
                        chrono::Local::now().format("%H:%M:%S"),
                        watch.interval.as_secs_f64()
                    );
                }
                first = false;
                std::thread::sleep(watch.interval);
            }
        })
    }

    /// Print one JSON document.
    pub(crate) fn print_json(v: &J) -> Result<()> {
        crate::cli::report::read_stdout(|out| {
            writeln!(out, "{}", serde_json::to_string_pretty(v)?)?;
            Ok(())
        })
    }

    pub(crate) fn print(text: &str) -> Result<()> {
        crate::cli::report::read_stdout(|out| Ok(out.write_all(text.as_bytes())?))
    }

    /// `s` on one line and without the control characters that could drive a terminal.
    pub(crate) fn clean(s: &str) -> String {
        s.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .trim()
            .to_string()
    }

    /// At most `max` characters of `s`, with an ellipsis for the rest.
    pub(crate) fn shorten(s: &str, max: usize) -> String {
        if s.chars().count() <= max {
            return s.to_string();
        }
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }

    /// A member's text for a table, or a dash.
    pub(crate) fn text(v: &J) -> String {
        match v.as_str().map(clean) {
            Some(s) if !s.is_empty() => s,
            _ => "-".into(),
        }
    }

    /// A duration as `42 ms`, `1.2 s`, `3m05s` or `2h03m`.
    pub(crate) fn duration(ms: u64) -> String {
        let secs = ms / 1000;
        match ms {
            0..1000 => format!("{ms} ms"),
            1000..60_000 => format!("{}.{} s", secs, ms % 1000 / 100),
            60_000..3_600_000 => format!("{}m{:02}s", secs / 60, secs % 60),
            _ => format!("{}h{:02}m", secs / 3600, secs / 60 % 60),
        }
    }

    /// `value`, with its limit when it has one.
    pub(crate) fn of_limit(
        value: Option<u64>,
        limit: Option<u64>,
        show: impl Fn(u64) -> String,
    ) -> String {
        match (value, limit) {
            (None, _) => "-".into(),
            (Some(v), None) => show(v),
            (Some(v), Some(l)) => format!("{} / {}", show(v), show(l)),
        }
    }

    /// Rows as aligned columns under `header`, two spaces apart.
    pub(crate) fn table(header: &[&str], rows: &[Vec<String>]) -> String {
        let header: Vec<String> = header.iter().map(|h| h.to_string()).collect();
        let mut width = vec![0; header.len()];
        let all = || std::iter::once(&header).chain(rows);
        for row in all() {
            for (w, cell) in width.iter_mut().zip(row) {
                *w = (*w).max(cell.chars().count());
            }
        }
        let mut out = String::new();
        for row in all() {
            let mut line = String::new();
            for (cell, w) in row.iter().zip(width.iter().copied()) {
                line.push_str(&format!("{cell:<w$}  "));
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }

    /// One line on stderr that each update replaces and that the drop erases, so that
    /// what follows starts on a clean line. Without a terminal, or with `--quiet`, it
    /// writes nothing.
    pub(crate) struct StatusLine {
        on: bool,
        drawn: bool,
    }

    impl StatusLine {
        pub(crate) fn new(quiet: bool) -> Self {
            Self {
                on: !quiet && std::io::stderr().is_terminal(),
                drawn: false,
            }
        }

        pub(crate) fn draw(&mut self, line: &str) {
            if self.on {
                // a line that wraps could not be erased, so it keeps to 79 columns
                eprint!("\r\x1b[2K{}", shorten(line, 79));
                self.drawn = true;
            }
        }
    }

    impl Drop for StatusLine {
        fn drop(&mut self) {
            if self.drawn {
                eprint!("\r\x1b[2K");
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn durations_and_limits() {
            for (ms, want) in [
                (0, "0 ms"),
                (999, "999 ms"),
                (1250, "1.2 s"),
                (59_999, "59.9 s"),
                (185_000, "3m05s"),
                (7_380_000, "2h03m"),
            ] {
                assert_eq!(duration(ms), want);
            }
            assert_eq!(of_limit(None, Some(5), duration), "-");
            assert_eq!(of_limit(Some(5), None, duration), "5 ms");
            assert_eq!(of_limit(Some(5), Some(2000), duration), "5 ms / 2.0 s");
        }

        #[test]
        fn cells_align_and_carry_no_control_characters() {
            assert_eq!(clean("a\x1b[2Jb\nc\n"), "a [2Jb c");
            assert_eq!(text(&J::Null), "-");
            assert_eq!(text(&"\n".into()), "-");
            assert_eq!(shorten("abcdef", 4), "abc…");
            assert_eq!(shorten("abcd", 4), "abcd");
            let rows = [vec!["é".into(), "x".into()], vec!["long".into(), "".into()]];
            assert_eq!(table(&["A", "B"], &rows), "A     B\né     x\nlong\n");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_are_bounded() {
        assert_eq!(interval("0.5"), Ok(Duration::from_millis(500)));
        assert_eq!(interval("3600"), Ok(Duration::from_secs(3600)));
        for bad in ["0", "0.05", "-1", "3601", "NaN", "inf", "soon", ""] {
            assert!(interval(bad).is_err(), "{bad}");
        }
    }
}
