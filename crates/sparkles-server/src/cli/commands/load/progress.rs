//! The progress of a local load on stderr: one line redrawn in place on a terminal, and a
//! line now and then in a log. A load of several files has a line for each file above the
//! line of the load, up to a number of files that leaves room on the terminal.

use sparkles::error::human_bytes;
use sparkles::task::{LoadFile, LoadFileState, LoadObserver, LoadPhase, LoadProgress, human_count};
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The characters inside the bar's brackets.
const BAR_WIDTH: usize = 20;

/// The most files with a line of their own.
const FILE_ROWS: usize = 8;

/// The most lines drawn at once: the files, their count and the load.
#[cfg(any(unix, test))]
const MAX_ROWS: usize = FILE_ROWS + 2;

/// The widest column of file names.
const NAME_WIDTH: usize = 32;

/// A smaller terminal shows one line for the load alone.
const LEAST_SIZE: Size = Size {
    columns: 50,
    rows: 6,
};

/// In a log, a line is due after this time or this fraction.
const LINE_EVERY: Duration = Duration::from_secs(2);
const LINE_STEP: f32 = 0.05;

/// Whether progress is drawn in place, which log lines on stderr would break.
pub fn in_place() -> bool {
    std::io::stderr().is_terminal()
}

/// The size of a terminal in characters.
#[derive(Clone, Copy)]
struct Size {
    columns: usize,
    rows: usize,
}

/// The size of the terminal of stderr, or `None` when it is not known or when the terminal
/// cannot move its cursor.
#[cfg(unix)]
fn terminal_size() -> Option<Size> {
    if std::env::var_os("TERM").is_none_or(|term| term.is_empty() || term == "dumb") {
        return None;
    }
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
fn terminal_size() -> Option<Size> {
    None
}

/// The lines on the terminal that no newline has ended. The cursor is at the start of the
/// first one.
static OPEN_ROWS: AtomicUsize = AtomicUsize::new(0);

/// Moves below the open lines when Ctrl-C or SIGTERM stops the process, so that the shell's prompt
/// starts on its own line.
///
/// `sparkles load` runs one local load and exits, so the handler belongs to it for the rest
/// of the process and is never taken back. Nothing else in that command handles the two
/// signals, and other code must not do so while a [`Reporter`] exists. A signal that is
/// already ignored or handled when the first reporter is made stays so.
#[cfg(unix)]
mod interrupt {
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
    pub(super) fn install() {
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

/// Prints the progress of one load to stderr.
pub(super) struct Reporter(Arc<Mutex<Printer<std::io::Stderr>>>);

impl Reporter {
    pub(super) fn stderr() -> Reporter {
        let in_place = in_place();
        #[cfg(unix)]
        if in_place {
            interrupt::install();
        }
        Reporter(Arc::new(Mutex::new(Printer::new(
            std::io::stderr(),
            in_place,
            terminal_size,
        ))))
    }

    pub(super) fn observer(&self) -> LoadObserver {
        let printer = self.0.clone();
        LoadObserver::new(move |p| {
            printer.lock().unwrap_or_else(|e| e.into_inner()).show(p);
        })
    }

    /// End the lines of a load that stopped early, so that the next message starts its own.
    pub(super) fn close(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).close();
    }
}

struct Printer<W> {
    out: W,
    in_place: bool,
    /// asked before each redraw, since a terminal can be resized
    size: fn() -> Option<Size>,
    /// the fraction and the time of the last line
    last: Option<(f32, Duration)>,
    /// the lines on the terminal, until newlines end them
    rows: usize,
    /// the width of the line on the terminal, when there is one
    drawn: usize,
}

impl<W: Write> Printer<W> {
    fn new(out: W, in_place: bool, size: fn() -> Option<Size>) -> Printer<W> {
        Printer {
            out,
            in_place,
            size,
            last: None,
            rows: 0,
            drawn: 0,
        }
    }

    // Progress is a courtesy, so a closed stderr does not stop the load.
    fn show(&mut self, p: &LoadProgress) {
        if self.in_place
            && p.files.len() > 1
            && let Some(size) = (self.size)()
            && size.columns >= LEAST_SIZE.columns
            && size.rows >= LEAST_SIZE.rows
        {
            self.draw(p, size);
        } else if self.in_place {
            if self.rows > 1 {
                // The terminal became too small for the lines of the files.
                let _ = write!(self.out, "\x1b[J");
            }
            // Spaces cover the rest of a longer line. The cursor goes back to the start,
            // so that a warning is written over the bar and not after it.
            let line = bar_line(p);
            let width = line.chars().count();
            let pad = self.drawn.saturating_sub(width);
            OPEN_ROWS.store(1, Ordering::Relaxed);
            let _ = write!(self.out, "\r{line}{:pad$}\r", "");
            self.rows = 1;
            self.drawn = width;
            if p.phase == LoadPhase::Done {
                // Draw it again without the padding, and leave it on the screen.
                let _ = write!(self.out, "{line}");
                self.close();
            }
            let _ = self.out.flush();
        } else if self.due(p) {
            self.last = Some((p.fraction, p.elapsed));
            let _ = writeln!(self.out, "{}", log_line(p));
        }
    }

    /// Draw a line for each shown file and one for the load. They are written in one piece
    /// over the last ones, and nothing is cleared before it is replaced, so they do not
    /// flicker. The cursor goes back to the first line. A warning then replaces that line,
    /// and the next redraw starts below the warning and keeps it.
    fn draw(&mut self, p: &LoadProgress, size: Size) {
        let done = p.phase == LoadPhase::Done;
        let lines = if done {
            // One line is enough to say that every file was loaded.
            vec![format!("{} · {} files", bar_line(p), p.files.len())]
        } else {
            file_lines(p, size)
        };
        let mut out = String::from("\r");
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                out.push_str("\x1b[K\r\n");
            }
            // A full line would wrap on some terminals.
            out.push_str(&cut(line, size.columns - 1));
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
        if done {
            self.close();
        }
        let _ = self.out.flush();
    }

    fn due(&self, p: &LoadProgress) -> bool {
        self.last.is_none_or(|(fraction, at)| {
            p.phase == LoadPhase::Done
                || p.fraction - fraction >= LINE_STEP
                || p.elapsed.saturating_sub(at) >= LINE_EVERY
        })
    }

    fn close(&mut self) {
        if self.rows > 0 {
            let _ = write!(self.out, "{}", "\n".repeat(self.rows));
            self.rows = 0;
            self.drawn = 0;
            OPEN_ROWS.store(0, Ordering::Relaxed);
        }
    }
}

/// The percentage done, unless the input is a stream whose end is not known.
fn percent(p: &LoadProgress) -> Option<u32> {
    (p.total_bytes.is_some() || p.phase > LoadPhase::Parsing)
        .then(|| (p.fraction.clamp(0.0, 1.0) * 100.0) as u32)
}

/// `[========>           ]`
fn bar(fraction: f32) -> String {
    let done = ((fraction.clamp(0.0, 1.0) * BAR_WIDTH as f32) as usize).min(BAR_WIDTH);
    let mut bar = "=".repeat(done);
    if done < BAR_WIDTH {
        bar.push('>');
    }
    format!("[{bar:<BAR_WIDTH$}]")
}

/// The lines of a load of several files: the shown files, how many files are done when
/// some are not shown, and the load itself.
fn file_lines(p: &LoadProgress, size: Size) -> Vec<String> {
    // Keep a line for the count, one for the load and two for what was printed before.
    let shown = p.shown_files(FILE_ROWS.min(size.rows.saturating_sub(4)));
    // The width follows all the files, so that it stays the same while others are shown.
    let names = p.files.iter().map(|f| width(&printable(&f.name))).max();
    let columns = names.unwrap_or(0).min(NAME_WIDTH).min(size.columns / 3);
    let mut lines: Vec<_> = shown.iter().map(|f| file_line(f, columns)).collect();
    if shown.len() < p.files.len() {
        lines.push(format!(
            "{} of {} files done · {} waiting",
            p.count_files(LoadFileState::Done),
            p.files.len(),
            p.count_files(LoadFileState::Pending),
        ));
    }
    lines.push(bar_line(p));
    lines
}

/// `authors.nt.gz [========>           ] 42% · 1.2M quads · eta 14s`
fn file_line(f: &LoadFile, columns: usize) -> String {
    let name = fit_name(&f.name, columns);
    let mut parts = Vec::new();
    match f.state {
        LoadFileState::Pending => return format!("{name} waiting"),
        LoadFileState::Failed => return format!("{name} failed"),
        LoadFileState::Done => parts.push("done".to_owned()),
        _ => parts.push(match f.fraction() {
            Some(fraction) => format!("{}%", (fraction * 100.0) as u32),
            None => human_bytes(f.bytes),
        }),
    }
    if f.quads > 0 {
        parts.push(format!("{} quads", human_count(f.quads)));
    }
    if let Some(left) = f.estimated_remaining {
        parts.push(format!("eta {}", duration(left)));
    }
    let bar = bar(f.fraction().unwrap_or(0.0));
    format!("{name} {bar} {}", parts.join(" · "))
}

/// `name` in exactly `columns` columns. A long name keeps its end, where paths differ.
fn fit_name(name: &str, columns: usize) -> String {
    let mut name = printable(name);
    if width(&name) > columns {
        let mut left = columns.saturating_sub(1);
        let mut kept: Vec<char> = name
            .chars()
            .rev()
            .take_while(|&c| match left.checked_sub(cells(c)) {
                Some(n) => {
                    left = n;
                    true
                }
                None => false,
            })
            .collect();
        kept.push('…');
        name = kept.into_iter().rev().collect();
    }
    let pad = columns.saturating_sub(width(&name));
    name + &" ".repeat(pad)
}

/// `name` without characters that would move the cursor or reorder the line.
fn printable(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' => '?',
            c if c.is_control() => '?',
            c => c,
        })
        .collect()
}

/// The start of `line` that fits in `columns`.
fn cut(line: &str, columns: usize) -> String {
    let mut used = 0;
    line.chars()
        .take_while(|&c| {
            used += cells(c);
            used <= columns
        })
        .collect()
}

fn width(text: &str) -> usize {
    text.chars().map(cells).sum()
}

/// The columns that `c` takes on a terminal, or more. A line that is too long would wrap
/// and move the lines below it, while a line that is cut too early does no harm.
fn cells(c: char) -> usize {
    match c {
        '\u{2000}'..='\u{22ff}' => 1,
        '\u{1100}'.. => 2,
        _ => 1,
    }
}

/// `[========>           ] 42% · indexing · 1.2M quads · eta 14s`
fn bar_line(p: &LoadProgress) -> String {
    let mut line = bar(p.fraction) + " ";
    if let Some(percent) = percent(p) {
        line += &format!("{percent}% · ");
    }
    line + &p.message() + &eta(p)
}

/// ` 42% parsing · 1.2M quads (350.0k/s) · 3 of 12 files · eta 14s`
fn log_line(p: &LoadProgress) -> String {
    let percent = percent(p).map_or("  --".into(), |n| format!("{n:>3}%"));
    let secs = p.elapsed.as_secs_f64();
    let rate = if p.phase == LoadPhase::Parsing && p.quads > 0 && secs >= 1.0 {
        format!(" ({}/s)", human_count((p.quads as f64 / secs) as u64))
    } else {
        String::new()
    };
    let files = if p.phase == LoadPhase::Parsing && p.files.len() > 1 {
        let done = p.count_files(LoadFileState::Done);
        format!(" · {done} of {} files", p.files.len())
    } else {
        String::new()
    };
    format!("{percent} {}{rate}{files}{}", p.message(), eta(p))
}

fn eta(p: &LoadProgress) -> String {
    p.estimated_remaining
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

#[cfg(test)]
mod tests {
    use super::*;

    fn at(phase: LoadPhase, fraction: f32, secs: u64) -> LoadProgress {
        let mut p = LoadProgress::default();
        p.phase = phase;
        p.fraction = fraction;
        p.total_bytes = Some(1000);
        p.quads = 1_200_000;
        p.elapsed = Duration::from_secs(secs);
        p
    }

    fn printed(in_place: bool, reports: &[LoadProgress]) -> String {
        printed_on(|| None, in_place, reports)
    }

    fn printed_on(size: fn() -> Option<Size>, in_place: bool, reports: &[LoadProgress]) -> String {
        let mut printer = Printer::new(Vec::new(), in_place, size);
        for p in reports {
            printer.show(p);
        }
        printer.close();
        String::from_utf8(printer.out).unwrap()
    }

    #[test]
    fn a_bar_shows_the_phase_and_the_estimate() {
        let mut p = at(LoadPhase::Indexing, 0.425, 10);
        assert_eq!(
            bar_line(&p),
            "[========>           ] 42% · indexing · 1.2M quads"
        );
        p.estimated_remaining = Some(Duration::from_millis(13_400));
        assert_eq!(
            bar_line(&p),
            "[========>           ] 42% · indexing · 1.2M quads · eta 14s"
        );
        assert_eq!(
            bar_line(&at(LoadPhase::Done, 1.0, 10)),
            "[====================] 100% · done · 1.2M quads"
        );
        let mut stream = at(LoadPhase::Parsing, 0.0, 10);
        stream.total_bytes = None;
        assert_eq!(
            bar_line(&stream),
            "[>                   ] parsing · 1.2M quads"
        );
    }

    fn file(name: &str, state: LoadFileState, bytes: u64) -> LoadFile {
        let mut f = LoadFile::default();
        f.name = name.into();
        f.state = state;
        f.bytes = bytes;
        f.total_bytes = Some(100);
        f.quads = bytes * 100;
        f
    }

    /// A load of `n` files, of which the first `done` are parsed and the next two are not.
    fn many(n: usize, done: usize) -> LoadProgress {
        let mut p = at(LoadPhase::Parsing, 0.2, 5);
        p.files = (0..n)
            .map(|i| {
                let (state, bytes) = match i {
                    _ if i < done => (LoadFileState::Done, 100),
                    _ if i < done + 2 => (LoadFileState::Parsing, 50),
                    _ => (LoadFileState::Pending, 0),
                };
                file(&format!("part-{i:02}.nt"), state, bytes)
            })
            .collect();
        p
    }

    fn wide() -> Option<Size> {
        Some(Size {
            columns: 80,
            rows: 24,
        })
    }

    /// What a terminal shows after `out`, for the sequences that the printer uses.
    fn screen(out: &str) -> Vec<String> {
        let mut lines: Vec<Vec<char>> = vec![Vec::new()];
        let (mut row, mut column) = (0, 0);
        let mut chars = out.chars();
        while let Some(c) = chars.next() {
            match c {
                '\r' => column = 0,
                // The terminal driver adds the carriage return.
                '\n' => {
                    (row, column) = (row + 1, 0);
                    if row == lines.len() {
                        lines.push(Vec::new());
                    }
                }
                '\x1b' => {
                    assert_eq!(chars.next(), Some('['));
                    let mut n = 0;
                    let command = loop {
                        let c = chars.next().unwrap();
                        match c.to_digit(10) {
                            Some(digit) => n = n * 10 + digit as usize,
                            None => break c,
                        }
                    };
                    match command {
                        'A' => row -= n,
                        'K' => lines[row].truncate(column),
                        'J' => {
                            lines[row].truncate(column);
                            lines.truncate(row + 1);
                        }
                        other => panic!("{other:?}"),
                    }
                }
                c => {
                    let line = &mut lines[row];
                    if line.len() <= column {
                        line.resize(column + 1, ' ');
                    }
                    line[column] = c;
                    column += 1;
                }
            }
        }
        lines
            .iter()
            .map(|line| line.iter().collect::<String>().trim_end().to_owned())
            .collect()
    }

    #[test]
    fn a_few_files_have_a_line_each_and_end_as_one_line() {
        let mut p = many(4, 1);
        p.files[1].estimated_remaining = Some(Duration::from_secs(9));
        p.files[2].total_bytes = None;
        p.files[2].bytes = 2048;
        assert_eq!(
            screen(&printed_on(wide, true, &[many(4, 0), p.clone()])),
            [
                "part-00.nt [====================] done · 10.0k quads",
                "part-01.nt [==========>         ] 50% · 5.0k quads · eta 9s",
                "part-02.nt [>                   ] 2.0 KiB · 5.0k quads",
                "part-03.nt waiting",
                "[====>               ] 20% · parsing · 1.2M quads",
                "",
            ]
        );
        let mut done = at(LoadPhase::Done, 1.0, 9);
        done.files = many(4, 4).files;
        assert_eq!(
            screen(&printed_on(wide, true, &[p, done])),
            [
                "[====================] 100% · done · 1.2M quads · 4 files",
                "",
            ]
        );
    }

    #[test]
    fn many_files_are_capped_and_counted() {
        let shown = screen(&printed_on(wide, true, &[many(40, 3), many(40, 30)]));
        assert_eq!(shown.len(), MAX_ROWS + 1, "{shown:#?}");
        assert!(shown[0].starts_with("part-30.nt ["), "{shown:#?}");
        assert!(shown[7].starts_with("part-37.nt waiting"), "{shown:#?}");
        assert_eq!(shown[8], "30 of 40 files done · 8 waiting");
        assert!(shown[9].contains("20% · parsing"), "{shown:#?}");

        // A low terminal has room for fewer files, and a tiny one for the load alone.
        let low = || {
            Some(Size {
                columns: 50,
                rows: 6,
            })
        };
        let shown = screen(&printed_on(low, true, &[many(40, 3)]));
        assert_eq!(shown.len(), 5, "{shown:#?}");
        assert!(shown.iter().all(|line| line.chars().count() < 50));
        let tiny = || {
            Some(Size {
                columns: 40,
                rows: 24,
            })
        };
        let sizes: [fn() -> Option<Size>; 2] = [tiny, || None];
        for size in sizes {
            let out = printed_on(size, true, &[many(40, 3)]);
            assert!(!out.contains('\x1b'), "{out:?}");
            assert_eq!(out.matches('\n').count(), 1, "{out:?}");
        }
    }

    #[test]
    fn a_warning_stays_above_the_lines() {
        let mut printer = Printer::new(Vec::new(), true, wide);
        printer.show(&many(3, 0));
        printer.out.extend_from_slice(b"WARN careful\n");
        printer.show(&many(3, 1));
        printer.close();
        let shown = screen(std::str::from_utf8(&printer.out).unwrap());
        assert!(shown[0].starts_with("WARN careful"), "{shown:#?}");
        assert!(shown[1].starts_with("part-00.nt ["), "{shown:#?}");
        assert_eq!(shown.len(), 1 + 4 + 1, "{shown:#?}");
    }

    #[test]
    fn a_failed_file_stays_on_the_screen() {
        let mut p = many(20, 5);
        p.files[6].state = LoadFileState::Failed;
        let shown = screen(&printed_on(wide, true, &[many(20, 5), p]));
        assert!(
            shown.contains(&"part-06.nt failed".to_owned()),
            "{shown:#?}"
        );
        assert_eq!(shown.last().unwrap(), "");
    }

    #[test]
    fn a_log_counts_the_files_without_control_characters() {
        let out = printed_on(wide, false, &[many(12, 3)]);
        assert_eq!(
            out,
            " 20% parsing · 1.2M quads (240.0k/s) · 3 of 12 files\n"
        );
    }

    #[test]
    fn names_fit_their_column_and_cannot_move_the_cursor() {
        assert_eq!(fit_name("a.nt", 6), "a.nt  ");
        assert_eq!(fit_name("dir/long/a.nt", 7), "…g/a.nt");
        // A wide character does not leave half of itself.
        assert_eq!(fit_name("漢字漢字", 6), "…漢字 ");
        assert_eq!(fit_name("a\x1b[2J\n\u{202e}b", 9), "a?[2J??b ");
        assert_eq!(cut("漢字ab", 5), "漢字a");
    }

    #[test]
    fn a_terminal_line_is_redrawn_and_ends_once() {
        let mut long = at(LoadPhase::Indexing, 0.5, 5);
        long.estimated_remaining = Some(Duration::from_secs(5));
        let out = printed(
            true,
            &[
                long,
                at(LoadPhase::Writing, 0.9, 9),
                at(LoadPhase::Done, 1.0, 10),
            ],
        );
        assert_eq!(out.matches('\n').count(), 1);
        assert!(out.ends_with("100% · done · 1.2M quads\n"), "{out:?}");
        // The shorter second line covers the whole first one.
        let widths: Vec<_> = out
            .split('\r')
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().count())
            .collect();
        assert!(widths[1] >= widths[0], "{widths:?}");

        // A load that stops early still ends its line.
        let out = printed(true, &[at(LoadPhase::Parsing, 0.1, 1)]);
        assert!(out.ends_with("\r\n"), "{out:?}");
        assert_eq!(printed(true, &[]), "");
    }

    #[test]
    fn log_lines_are_throttled_and_have_no_control_characters() {
        let reports: Vec<_> = (0..100)
            .map(|i| {
                let mut p = at(LoadPhase::Parsing, 0.0, 0);
                p.elapsed = Duration::from_millis(i * 100);
                p
            })
            .chain([
                at(LoadPhase::Indexing, 0.65, 10),
                at(LoadPhase::Indexing, 0.66, 10),
                at(LoadPhase::Done, 1.0, 10),
            ])
            .collect();
        let out = printed(false, &reports);
        // One at the start and one each 2 s, then the two jumps.
        assert_eq!(out.lines().count(), 5 + 2, "{out}");
        assert!(!out.contains('\r'));
        assert!(
            out.contains("  0% parsing · 1.2M quads (600.0k/s)\n"),
            "{out}"
        );
        assert!(out.ends_with(" 65% indexing · 1.2M quads\n100% done · 1.2M quads\n"));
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
