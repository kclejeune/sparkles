//! The progress of a local load on stderr: one line redrawn in place on a terminal, and a
//! line now and then in a log.

use sparkles::task::{LoadObserver, LoadPhase, LoadProgress, human_count};
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The characters inside the bar's brackets.
const BAR_WIDTH: usize = 20;

/// In a log, a line is due after this time or this fraction.
const LINE_EVERY: Duration = Duration::from_secs(2);
const LINE_STEP: f32 = 0.05;

/// Whether progress is drawn in place, which log lines on stderr would break.
pub fn in_place() -> bool {
    std::io::stderr().is_terminal()
}

/// Whether the terminal shows a line that no newline has ended.
static LINE_OPEN: AtomicBool = AtomicBool::new(false);

/// Ends an open line when Ctrl-C or SIGTERM stops the process, so that the shell's prompt
/// starts on its own line.
///
/// `sparkles load` runs one local load and exits, so the handler belongs to it for the rest
/// of the process and is never taken back. Nothing else in that command handles the two
/// signals, and other code must not do so while a [`Reporter`] exists. A signal that is
/// already ignored or handled when the first reporter is made stays so.
#[cfg(unix)]
mod interrupt {
    use super::LINE_OPEN;
    use nix::errno::Errno;
    use std::ffi::{CStr, OsStr};
    use std::fs::{File, OpenOptions};
    use std::os::fd::IntoRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::Once;
    use std::sync::atomic::{AtomicI32, Ordering};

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
        if LINE_OPEN.swap(false, Ordering::Relaxed) {
            // SAFETY: `write` is async-signal-safe and the byte is static. The descriptor
            // does not block, so a suspended or full terminal, or one that another thread
            // is writing to, only loses the newline.
            let _ =
                unsafe { libc::write(TERMINAL.load(Ordering::Relaxed), c"\n".as_ptr().cast(), 1) };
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
        ))))
    }

    pub(super) fn observer(&self) -> LoadObserver {
        let printer = self.0.clone();
        LoadObserver::new(move |p| {
            printer.lock().unwrap_or_else(|e| e.into_inner()).show(p);
        })
    }

    /// End the line of a load that stopped early, so that the next message starts its own.
    pub(super) fn close(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).close();
    }
}

struct Printer<W> {
    out: W,
    in_place: bool,
    /// the fraction and the time of the last line
    last: Option<(f32, Duration)>,
    /// the width of the line on the terminal, until a newline ends it
    drawn: usize,
}

impl<W: Write> Printer<W> {
    fn new(out: W, in_place: bool) -> Printer<W> {
        Printer {
            out,
            in_place,
            last: None,
            drawn: 0,
        }
    }

    // Progress is a courtesy, so a closed stderr does not stop the load.
    fn show(&mut self, p: &LoadProgress) {
        if self.in_place {
            // Spaces cover the rest of a longer line. The cursor goes back to the start,
            // so that a warning is written over the bar and not after it.
            let line = bar_line(p);
            let width = line.chars().count();
            let pad = self.drawn.saturating_sub(width);
            LINE_OPEN.store(true, Ordering::Relaxed);
            let _ = write!(self.out, "\r{line}{:pad$}\r", "");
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

    fn due(&self, p: &LoadProgress) -> bool {
        self.last.is_none_or(|(fraction, at)| {
            p.phase == LoadPhase::Done
                || p.fraction - fraction >= LINE_STEP
                || p.elapsed.saturating_sub(at) >= LINE_EVERY
        })
    }

    fn close(&mut self) {
        if self.drawn > 0 {
            let _ = writeln!(self.out);
            self.drawn = 0;
            LINE_OPEN.store(false, Ordering::Relaxed);
        }
    }
}

/// The percentage done, unless the input is a stream whose end is not known.
fn percent(p: &LoadProgress) -> Option<u32> {
    (p.total_bytes.is_some() || p.phase > LoadPhase::Parsing)
        .then(|| (p.fraction.clamp(0.0, 1.0) * 100.0) as u32)
}

/// `[========>           ] 42% · indexing · 1.2M quads · eta 14s`
fn bar_line(p: &LoadProgress) -> String {
    let done = ((p.fraction.clamp(0.0, 1.0) * BAR_WIDTH as f32) as usize).min(BAR_WIDTH);
    let mut bar = "=".repeat(done);
    if done < BAR_WIDTH {
        bar.push('>');
    }
    let mut line = format!("[{bar:<BAR_WIDTH$}] ");
    if let Some(percent) = percent(p) {
        line += &format!("{percent}% · ");
    }
    line + &p.message() + &eta(p)
}

/// ` 42% parsing · 1.2M quads (350.0k/s) · eta 14s`
fn log_line(p: &LoadProgress) -> String {
    let percent = percent(p).map_or("  --".into(), |n| format!("{n:>3}%"));
    let secs = p.elapsed.as_secs_f64();
    let rate = if p.phase == LoadPhase::Parsing && p.quads > 0 && secs >= 1.0 {
        format!(" ({}/s)", human_count((p.quads as f64 / secs) as u64))
    } else {
        String::new()
    };
    format!("{percent} {}{rate}{}", p.message(), eta(p))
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
        let mut printer = Printer::new(Vec::new(), in_place);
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
