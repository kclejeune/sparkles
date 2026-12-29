//! The progress of a long-running command: one line redrawn in place on a terminal's
//! stderr.
//!
//! A [`Bar`] draws the reports of an operation other than a load, whose own reporter in
//! `commands::load` shares the lines and their parts. Nothing is drawn when stderr is not a
//! terminal or with `--quiet`, and stdout is never written to.

use sparkles::task::{Control, OperationProgress, OperationTracker, Progress};
use std::io::{IsTerminal, Stderr, Write};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The characters inside the bar's brackets.
const BAR_WIDTH: usize = 20;

/// The least time between two drawings of one phase.
const DRAW_EVERY: Duration = Duration::from_millis(100);

// The `--quiet` flag of a command that draws a [`Bar`]. This is no doc comment, since clap
// would take one as the description of the command.
#[derive(clap::Args, Clone, Copy, Debug, Default)]
#[group(skip)]
pub struct QuietArg {
    /// Do not draw a progress bar on stderr
    #[arg(long, short)]
    pub quiet: bool,
}

/// Whether progress is drawn in place, which log lines on stderr would break.
pub fn in_place() -> bool {
    std::io::stderr().is_terminal()
}

/// The size of a terminal in characters.
#[derive(Clone, Copy)]
pub(in crate::cli) struct Size {
    pub(in crate::cli) columns: usize,
    pub(in crate::cli) rows: usize,
}

/// The size of the terminal of stderr, or `None` when it is not known.
#[cfg(unix)]
pub(in crate::cli) fn terminal_size() -> Option<Size> {
    // SAFETY: all zeroes is a valid value of `winsize`.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `TIOCGWINSZ` writes one `winsize` to the pointer, which is valid for it.
    let answer = unsafe {
        libc::ioctl(
            libc::STDERR_FILENO,
            libc::TIOCGWINSZ,
            std::ptr::from_mut(&mut size),
        )
    };
    (answer == 0).then_some(Size {
        columns: size.ws_col.into(),
        rows: size.ws_row.into(),
    })
}

#[cfg(not(unix))]
pub(in crate::cli) fn terminal_size() -> Option<Size> {
    None
}

/// The most lines drawn at once.
pub(in crate::cli) const MAX_ROWS: usize = 10;

/// The lines on the terminal that no newline has ended. The cursor is at the start of the
/// first one.
static OPEN_ROWS: AtomicUsize = AtomicUsize::new(0);

/// Moves below the open lines when Ctrl-C or SIGTERM stops the process, so that the shell's
/// prompt starts on its own line.
///
/// A command draws the progress of its one operation and exits, so the handler belongs to
/// it for the rest of the process and is never taken back. Nothing else in such a command
/// handles the two signals, and other code must not do so once the handler is installed. A
/// command with its own handler uses [`Bar::beside_handler`]. A signal that is already
/// ignored or handled at the installation stays so.
#[cfg(unix)]
pub(in crate::cli) mod interrupt {
    use super::{MAX_ROWS, OPEN_ROWS};
    use nix::errno::Errno;
    use std::ffi::{CStr, OsStr};
    use std::fs::{File, OpenOptions};
    use std::os::fd::IntoRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::Once;
    use std::sync::atomic::{AtomicI32, Ordering};

    static NEWLINES: [u8; MAX_ROWS] = [b'\n'; MAX_ROWS];

    /// A descriptor of the terminal that never blocks. It stays open with the handler.
    static TERMINAL: AtomicI32 = AtomicI32::new(-1);

    /// Open the terminal of stderr again. `O_NONBLOCK` belongs to the open file, which
    /// stderr can share with the shell, so it is not set on stderr itself.
    fn open_terminal() -> Option<File> {
        let mut name: [libc::c_char; 256] = [0; 256];
        // SAFETY: the buffer is valid for its length.
        if unsafe { libc::ttyname_r(libc::STDERR_FILENO, name.as_mut_ptr(), name.len()) } != 0 {
            return None;
        }
        // SAFETY: a successful `ttyname_r` has ended the name with a NUL byte.
        let name = unsafe { CStr::from_ptr(name.as_ptr()) };
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(OsStr::from_bytes(name.to_bytes()))
            .ok()
    }

    extern "C" fn end_line(signal: libc::c_int) {
        let errno = Errno::last_raw();
        let rows = OPEN_ROWS.swap(0, Ordering::Relaxed).min(MAX_ROWS);
        if rows > 0 {
            // SAFETY: `write` is async-signal-safe, and the bytes are static and at least
            // `rows` long. The descriptor does not block, so a suspended or full terminal,
            // or one that another thread is writing to, only loses the newlines.
            let _ = unsafe {
                libc::write(
                    TERMINAL.load(Ordering::Relaxed),
                    NEWLINES.as_ptr().cast(),
                    rows,
                )
            };
        }
        // SAFETY: `raise` is async-signal-safe. `SA_RESETHAND` has restored the default
        // action, which stops the process here, or when the handler returns if the system
        // blocks the signal until then.
        unsafe { libc::raise(signal) };
        // The interrupted code goes on when the default action does not stop the process,
        // as for the first process of a container.
        Errno::set_raw(errno);
    }

    /// Install the handler, once. Without a terminal to write to, the signals keep their
    /// default action.
    pub(in crate::cli) fn install() {
        static INSTALLED: Once = Once::new();
        INSTALLED.call_once(|| {
            let Some(terminal) = open_terminal() else {
                return;
            };
            TERMINAL.store(terminal.into_raw_fd(), Ordering::Relaxed);
            let handler: extern "C" fn(libc::c_int) = end_line;
            for signal in [libc::SIGINT, libc::SIGTERM] {
                // SAFETY: both structs are valid for the calls, all zeroes is a valid
                // value of `sigaction`, and the handler has the signature that a handler
                // without `SA_SIGINFO` needs.
                unsafe {
                    let mut old: libc::sigaction = std::mem::zeroed();
                    if libc::sigaction(signal, std::ptr::null(), &mut old) != 0
                        || old.sa_sigaction != libc::SIG_DFL
                    {
                        continue;
                    }
                    let mut new: libc::sigaction = std::mem::zeroed();
                    new.sa_sigaction = handler as *const () as libc::sighandler_t;
                    new.sa_flags = libc::SA_RESETHAND;
                    libc::sigemptyset(&mut new.sa_mask);
                    // A write from the background would stop the process on a terminal
                    // with `tostop` set.
                    libc::sigaddset(&mut new.sa_mask, libc::SIGTTOU);
                    libc::sigaction(signal, &new, std::ptr::null_mut());
                }
            }
        });
    }
}

/// End the lines that are still open, before a message that must start its own.
#[cfg(feature = "backup")]
pub(crate) fn end_line() {
    let rows = OPEN_ROWS.swap(0, Ordering::Relaxed);
    if rows > 0 {
        eprint!("{}", "\n".repeat(rows));
    }
}

/// A line on a terminal that is redrawn in place, or a few of them.
pub(in crate::cli) struct Line<W> {
    pub(in crate::cli) out: W,
    /// the lines on the terminal, until newlines end them
    rows: usize,
    /// the width of the line on the terminal, when there is one
    drawn: usize,
}

// Progress is a courtesy, so a closed stderr does not stop the work.
impl<W: Write> Line<W> {
    pub(in crate::cli) fn new(out: W) -> Line<W> {
        Line {
            out,
            rows: 0,
            drawn: 0,
        }
    }

    /// Replace the line. Spaces cover the rest of a longer one. The cursor goes back to the
    /// start, so that a warning is written over the line and not after it.
    pub(in crate::cli) fn draw(&mut self, line: &str) {
        if self.rows > 1 {
            // The terminal became too small for more lines.
            let _ = write!(self.out, "\x1b[J");
        }
        let width = line.chars().count();
        let pad = self.drawn.saturating_sub(width);
        OPEN_ROWS.store(1, Ordering::Relaxed);
        let _ = write!(self.out, "\r{line}{:pad$}\r", "");
        self.rows = 1;
        self.drawn = width;
        let _ = self.out.flush();
    }

    /// Replace the lines with `lines`, at most [`MAX_ROWS`] that each fit the terminal,
    /// which must know the sequences that move its cursor. They are written in one piece
    /// over the last ones, and nothing is cleared before it is replaced, so they do not
    /// flicker. The cursor goes back to the first line. A warning then replaces that line,
    /// and the next redraw starts below the warning and keeps it.
    pub(in crate::cli) fn draw_rows(&mut self, lines: &[String]) {
        let mut out = String::from("\r");
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                out.push_str("\x1b[K\r\n");
            }
            out.push_str(line);
        }
        // Clear the rest of this line and what is left of more lines below.
        out.push_str("\x1b[J\r");
        if lines.len() > 1 {
            out += &format!("\x1b[{}A", lines.len() - 1);
        }
        self.rows = lines.len();
        self.drawn = 0;
        OPEN_ROWS.store(self.rows, Ordering::Relaxed);
        let _ = self.out.write_all(out.as_bytes());
        let _ = self.out.flush();
    }

    /// Replace the line, and leave it on the screen.
    pub(in crate::cli) fn finish(&mut self, line: &str) {
        self.draw(line);
        // Draw it again without the padding.
        let _ = write!(self.out, "{line}");
        self.close();
    }

    /// End the lines, if there are any.
    pub(in crate::cli) fn close(&mut self) {
        if self.rows > 0 {
            let _ = write!(self.out, "{}", "\n".repeat(self.rows));
            self.rows = 0;
            self.drawn = 0;
            OPEN_ROWS.store(0, Ordering::Relaxed);
            let _ = self.out.flush();
        }
    }
}

/// `[========>           ] ` for the fraction done.
pub(in crate::cli) fn brackets(fraction: f32) -> String {
    let done = ((fraction.clamp(0.0, 1.0) * BAR_WIDTH as f32) as usize).min(BAR_WIDTH);
    let mut bar = "=".repeat(done);
    if done < BAR_WIDTH {
        bar.push('>');
    }
    format!("[{bar:<BAR_WIDTH$}] ")
}

/// ` · eta 14s`, or nothing without an estimate.
pub(in crate::cli) fn eta(remaining: Option<Duration>) -> String {
    remaining
        .map(|d| format!(" · eta {}", duration(d)))
        .unwrap_or_default()
}

/// `14s`, `2m 05s` or `1h 03m`, rounded up to whole seconds.
fn duration(d: Duration) -> String {
    let secs = d.as_millis().div_ceil(1000);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// Draws the progress of one operation. Dropping it ends its line, so that an error
/// message starts its own.
pub(crate) struct Bar(Option<Arc<Mutex<Painter<Stderr>>>>);

impl Bar {
    /// A bar on stderr, or one that draws nothing when `quiet` is set or stderr is not a
    /// terminal.
    pub(crate) fn new(quiet: bool) -> Bar {
        let bar = Bar::beside_handler(quiet);
        #[cfg(unix)]
        if bar.0.is_some() {
            interrupt::install();
        }
        bar
    }

    /// [`Bar::new`] for a command that handles Ctrl-C itself.
    pub(crate) fn beside_handler(quiet: bool) -> Bar {
        let draws = !quiet && in_place();
        Bar(draws.then(|| Arc::new(Mutex::new(Painter::new(std::io::stderr(), columns)))))
    }

    /// Receives the reports of the operation.
    pub(crate) fn progress(&self) -> Progress {
        match &self.0 {
            None => Progress::default(),
            Some(painter) => {
                let painter = painter.clone();
                Progress::new(move |fraction, message| lock(&painter).report(fraction, message))
            }
        }
    }

    /// A control that reports here and never cancels.
    pub(crate) fn control(&self) -> Control {
        Control {
            progress: self.progress(),
            ..Control::none()
        }
    }

    /// Whether reports are drawn. A caller that makes many messages asks this first.
    pub(crate) fn draws(&self) -> bool {
        self.0.is_some()
    }

    /// Report the fraction done and a message.
    pub(crate) fn report(&self, fraction: f32, message: &str) {
        if let Some(painter) = &self.0 {
            lock(painter).report(fraction, message);
        }
    }

    /// Report a fraction that follows the work done within `counted`, so that it gets an
    /// estimate.
    pub(crate) fn measured(&self, fraction: f32, counted: Range<f32>, message: &str) {
        if let Some(painter) = &self.0 {
            lock(painter).measured(fraction, counted, message);
        }
    }

    /// Show the progress of a server's task as `/api/v1/server/tasks/{id}` describes it.
    #[cfg(any(feature = "backup", feature = "auth"))]
    pub(crate) fn show_task(&self, task: &serde_json::Value) {
        if let Some(painter) = &self.0 {
            lock(painter).show(Instant::now(), &task_progress(task));
        }
    }

    /// The operation did not succeed. This ends the line and ignores every later report,
    /// as dropping the bar does.
    #[cfg(feature = "backup")]
    pub(crate) fn end(&self) {
        if let Some(painter) = &self.0 {
            lock(painter).end();
        }
    }

    /// The operation has succeeded. This leaves a full bar on the screen and ignores every
    /// later report. Call it before the command prints its result.
    pub(crate) fn finish(&self) {
        if let Some(painter) = &self.0 {
            lock(painter).finish();
        }
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        if let Some(painter) = &self.0 {
            lock(painter).end();
        }
    }
}

fn lock<W>(painter: &Mutex<Painter<W>>) -> MutexGuard<'_, Painter<W>> {
    painter.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The progress of a server's task, whose estimate the server makes. A task without a
/// message shows its state.
#[cfg(any(feature = "backup", feature = "auth"))]
fn task_progress(task: &serde_json::Value) -> OperationProgress {
    let text = |key: &str| task[key].as_str().map(str::to_owned);
    let mut p = OperationProgress::default();
    p.phase = text("phase");
    p.message = text("message")
        .or_else(|| p.phase.clone())
        .or_else(|| text("state"))
        .unwrap_or_default();
    p.fraction = task["progress"].as_f64().unwrap_or_default() as f32;
    p.estimated_remaining = task["estimatedRemainingMs"]
        .as_u64()
        .map(Duration::from_millis);
    p
}

struct Painter<W> {
    line: Line<W>,
    columns: fn() -> usize,
    tracker: OperationTracker,
    /// when the line was last drawn, and the phase it showed
    last: Option<(Instant, String)>,
    ended: bool,
}

impl<W: Write> Painter<W> {
    fn new(out: W, columns: fn() -> usize) -> Painter<W> {
        Painter {
            line: Line::new(out),
            columns,
            tracker: OperationTracker::new(),
            last: None,
            ended: false,
        }
    }

    fn report(&mut self, fraction: f32, message: &str) {
        let p = self.tracker.report(fraction, message);
        self.show(Instant::now(), &p);
    }

    fn measured(&mut self, fraction: f32, counted: Range<f32>, message: &str) {
        let p = self.tracker.measured(fraction, counted, message);
        self.show(Instant::now(), &p);
    }

    fn show(&mut self, now: Instant, p: &OperationProgress) {
        let phase = p.phase.as_ref().unwrap_or(&p.message);
        let shown = self.last.as_ref().is_some_and(|(at, last)| {
            last == phase && now.saturating_duration_since(*at) < DRAW_EVERY
        });
        if self.ended || shown {
            return;
        }
        self.last = Some((now, phase.clone()));
        let line = fit(&bar_line(p), (self.columns)());
        self.line.draw(&line);
    }

    fn finish(&mut self) {
        // An operation that has reported nothing has nothing to finish.
        if !self.ended && self.last.is_some() {
            self.line.finish(&format!("{}100% · done", brackets(1.0)));
        }
        self.end();
    }

    fn end(&mut self) {
        self.line.close();
        self.ended = true;
    }
}

/// `[========>           ] 42% · merging permutations · 1.2M of 8.4M rows · eta 14s`. The
/// percentage is left out while nothing is known to be done.
fn bar_line(p: &OperationProgress) -> String {
    let mut line = brackets(p.fraction);
    let percent = (p.fraction.clamp(0.0, 1.0) * 100.0) as u32;
    if percent > 0 {
        line += &format!("{percent}% · ");
    }
    match (&p.phase, p.message.split_once(" · ")) {
        (Some(phase), Some((_, detail))) => line += &format!("{phase} · {detail}"),
        (Some(phase), None) => line += phase,
        (None, _) => line += &p.message,
    }
    line + &eta(p.estimated_remaining)
}

/// `line` in less than `columns`, since a wrapped line cannot be redrawn in place, and
/// without control characters.
fn fit(line: &str, columns: usize) -> String {
    let most = columns.saturating_sub(1).max(1);
    let cut = line.chars().count() > most;
    let mut fitted: String = line
        .chars()
        .take(if cut { most - 1 } else { most })
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if cut {
        fitted.push('…');
    }
    fitted
}

/// The columns of the terminal of stderr, or 80 when it does not say.
fn columns() -> usize {
    terminal_size()
        .map(|size| size.columns)
        .filter(|n| *n > 0)
        .unwrap_or(80)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::task::counted;

    fn painter() -> Painter<Vec<u8>> {
        Painter::new(Vec::new(), || 80)
    }

    fn text(painter: Painter<Vec<u8>>) -> String {
        String::from_utf8(painter.line.out).unwrap()
    }

    #[test]
    fn a_bar_shows_the_phase_the_count_and_the_estimate() {
        let mut p = OperationTracker::new().report(0.425, &counted("uploading", 3, 8, "blobs"));
        assert_eq!(
            bar_line(&p),
            "[========>           ] 42% · uploading · 3 of 8 blobs"
        );
        p.estimated_remaining = Some(Duration::from_millis(13_400));
        assert_eq!(
            bar_line(&p),
            "[========>           ] 42% · uploading · 3 of 8 blobs · eta 14s"
        );
        // a prefix that names the operation is left out
        let p =
            OperationTracker::new().report(0.1, "streaming full compaction: counting node sets");
        assert_eq!(
            bar_line(&p),
            "[==>                 ] 10% · counting node sets"
        );
        // an unknown fraction shows no percentage, and a message without a phase is kept
        let p = OperationTracker::new().report(0.0, "round 2 (17 derived)");
        assert_eq!(bar_line(&p), "[>                   ] round 2 (17 derived)");
    }

    #[test]
    fn a_bar_is_redrawn_in_place_and_finishes_once() {
        let mut bar = painter();
        bar.report(0.0, "planning the whole of the operation");
        bar.report(0.5, "writing");
        // drawn a moment ago in the same phase
        bar.report(0.6, "writing");
        bar.finish();
        bar.report(0.7, "late");
        bar.finish();
        bar.end();
        let out = text(bar);
        assert_eq!(out.matches('\n').count(), 1);
        assert!(
            out.ends_with("[====================] 100% · done\n"),
            "{out:?}"
        );
        assert!(out.contains("50% · writing"));
        assert!(!out.contains("60%") && !out.contains("late"), "{out:?}");
        // the shorter second line covers the whole first one
        let widths: Vec<_> = out
            .split('\r')
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().count())
            .collect();
        assert!(widths[1] >= widths[0], "{widths:?}");
    }

    #[test]
    fn a_failed_operation_ends_its_line_and_a_silent_one_draws_nothing() {
        let mut bar = painter();
        bar.measured(0.5, 0.0..1.0, "building");
        bar.end();
        let out = text(bar);
        assert!(out.ends_with("\r\n") && !out.contains("done"), "{out:?}");

        let mut silent = painter();
        silent.finish();
        assert_eq!(text(silent), "");
    }

    #[cfg(any(feature = "backup", feature = "auth"))]
    #[test]
    fn a_task_of_a_server_shows_its_own_estimate() {
        let line = |task: serde_json::Value| bar_line(&task_progress(&task));
        assert_eq!(
            line(serde_json::json!({
                "state": "running",
                "progress": 0.5,
                "phase": "uploading",
                "message": "uploading · 1.2 of 2.4 MB",
                "estimatedRemainingMs": 61_000,
            })),
            "[==========>         ] 50% · uploading · 1.2 of 2.4 MB · eta 1m 01s"
        );
        assert_eq!(
            line(serde_json::json!({ "state": "queued" })),
            "[>                   ] queued"
        );
        assert_eq!(
            line(serde_json::json!({ "state": "running", "phase": "checking" })),
            "[>                   ] checking"
        );
    }

    #[test]
    fn a_line_fits_the_terminal() {
        assert_eq!(fit("12345", 6), "12345");
        assert_eq!(fit("123456", 6), "1234…");
        assert_eq!(fit("a\u{1b}[2Jb\nc", 80), "a [2Jb c");
        assert_eq!(fit("12", 0), "…");
    }

    /// The commands that draw a bar, with the arguments they need.
    fn drawing_commands() -> Vec<&'static str> {
        let mut commands = vec![
            "catalog fetch example --data-dir data",
            "catalog install example --dataset ds --data-dir data",
            "load --loc db data.nt",
            "dump --loc db",
            "backup --loc db",
            "compact --loc db",
            "clone --loc db --to copy",
            "dataset clone --data-dir data a b",
            "snapshot rebase --loc db pin",
            "index text build --loc db",
            "index text rebuild --loc db",
            "index geo build --loc db",
            "index geo rebuild --loc db",
            "index geo status --loc db",
            "index vector create --loc db --name v --predicate urn:p",
            "index vector rebuild --loc db --name v",
            "views --loc db put v ASK{}",
            "views --loc db rebuild v",
            "algo run --loc db wcc",
        ];
        if cfg!(feature = "reasoning") {
            commands.extend([
                "infer --loc db",
                "infer run --loc db",
                "infer export --loc db --count-only",
                "reason run --loc db",
                "reason export --loc db --count-only",
            ]);
        }
        if cfg!(feature = "ontology") {
            commands.extend(["ontology check --loc db", "ontology classify --loc db"]);
        }
        if cfg!(all(feature = "reasoning", feature = "ontology")) {
            commands.extend([
                "reason classify --loc db",
                "reason run --profile owl-el --loc db",
            ]);
        }
        if cfg!(feature = "backup") {
            commands.extend([
                "backup create --loc db --repo r",
                "backup restore --repo r --to dir b",
                "backup restore-server --repo r --data dir b",
                "backup restore-protected --repo r --inventory f --to dir",
                "backup verify --repo r b",
                "backup policy run p --data dir",
                "backup repo gc r",
                "repo verify r",
                "repo gc r",
                "repo copy a b",
            ]);
        }
        commands
    }

    #[test]
    fn every_command_that_draws_a_bar_takes_quiet() {
        use clap::CommandFactory;
        let check = || {
            for command in drawing_commands() {
                for (flag, quiet) in [(None, false), (Some("-q"), true), (Some("--quiet"), true)] {
                    let args = ["sparkles"]
                        .into_iter()
                        .chain(command.split(' '))
                        .chain(flag);
                    let matches = crate::Cli::command()
                        .try_get_matches_from(args)
                        .unwrap_or_else(|e| panic!("{command} {flag:?}: {e}"));
                    let mut matches = &matches;
                    while let Some((_, inner)) = matches.subcommand() {
                        matches = inner;
                    }
                    assert_eq!(matches.get_flag("quiet"), quiet, "{command} {flag:?}");
                }
            }
        };
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(check)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn a_quiet_bar_reports_nowhere() {
        let bar = Bar::new(true);
        assert!(!bar.control().progress.is_some());
        bar.measured(0.5, 0.0..1.0, "building");
        bar.finish();
    }

    #[test]
    fn durations_are_short() {
        for (ms, text) in [
            (0, "0s"),
            (1, "1s"),
            (59_000, "59s"),
            (59_001, "1m 00s"),
            (125_000, "2m 05s"),
            (3_780_000, "1h 03m"),
        ] {
            assert_eq!(duration(Duration::from_millis(ms)), text);
        }
    }
}
