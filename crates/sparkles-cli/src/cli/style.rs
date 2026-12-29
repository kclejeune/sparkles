//! TTY-aware ANSI styling, status badges, tree guides, aligned key-value blocks,
//! and ANSI-aware tables for human-facing CLI output.
//!
//! Machine formats (JSON, JSONL, CSV, TSV, Turtle, N-Quads, etc.) never use this
//! module. When color is disabled, every helper emits plain text with zero ANSI
//! escape sequences.

use std::ffi::OsStr;
use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicU8, Ordering};

/// Global `--color` policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ColorChoice {
    #[default]
    Auto,
    Always,
    Never,
}

impl ColorChoice {
    const fn to_u8(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Always => 1,
            Self::Never => 2,
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Always,
            2 => Self::Never,
            _ => Self::Auto,
        }
    }
}

static COLOR_CHOICE: AtomicU8 = AtomicU8::new(ColorChoice::Auto.to_u8());

/// Store the parsed global `--color` choice once during CLI startup.
pub(crate) fn init(choice: ColorChoice) {
    COLOR_CHOICE.store(choice.to_u8(), Ordering::Relaxed);
}

/// Read the active global `--color` choice.
pub(crate) fn choice() -> ColorChoice {
    ColorChoice::from_u8(COLOR_CHOICE.load(Ordering::Relaxed))
}

/// Resolve whether ANSI styling should be enabled for a stream.
///
/// Precedence:
/// - `never` disables color.
/// - `always` enables color.
/// - `auto`: if `NO_COLOR` is set and non-empty, disabled; else if `CLICOLOR_FORCE`
///   is set, non-empty, and not `"0"`, enabled; else enabled when `is_tty` and
///   `TERM != "dumb"`.
pub(crate) fn resolve_color(
    choice: ColorChoice,
    is_tty: bool,
    no_color: Option<&OsStr>,
    clicolor_force: Option<&OsStr>,
    term: Option<&OsStr>,
) -> bool {
    match choice {
        ColorChoice::Never => false,
        ColorChoice::Always => true,
        ColorChoice::Auto => {
            if no_color.is_some_and(|v| !v.is_empty()) {
                false
            } else if clicolor_force.is_some_and(|v| !v.is_empty() && v != "0") {
                true
            } else {
                is_tty && term != Some(OsStr::new("dumb"))
            }
        }
    }
}

/// Resolved terminal styling handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Style {
    enabled: bool,
}

#[allow(dead_code)]
impl Style {
    /// Create a plain style that emits zero ANSI escape sequences.
    pub(crate) const fn plain() -> Self {
        Self { enabled: false }
    }

    /// Create a styled handle that always emits ANSI SGR escape sequences.
    pub(crate) const fn styled() -> Self {
        Self { enabled: true }
    }

    /// Resolve styling for standard output using the global `--color` setting.
    pub(crate) fn stdout() -> Self {
        Self::for_stream(io::stdout().is_terminal())
    }

    /// Resolve styling for standard error using the global `--color` setting.
    pub(crate) fn stderr() -> Self {
        Self::for_stream(io::stderr().is_terminal())
    }

    fn for_stream(is_tty: bool) -> Self {
        let no_color = std::env::var_os("NO_COLOR");
        let clicolor_force = std::env::var_os("CLICOLOR_FORCE");
        let term = std::env::var_os("TERM");
        Self {
            enabled: resolve_color(
                choice(),
                is_tty,
                no_color.as_deref(),
                clicolor_force.as_deref(),
                term.as_deref(),
            ),
        }
    }

    /// Return whether ANSI escape sequences are active.
    pub(crate) const fn is_enabled(self) -> bool {
        self.enabled
    }

    fn paint(self, sgr: &str, text: impl Display) -> String {
        if self.enabled {
            format!("\x1b[{sgr}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    // --------------------------------------------------------- semantic text

    pub(crate) fn bold(self, text: impl Display) -> String {
        self.paint("1", text)
    }

    pub(crate) fn dim(self, text: impl Display) -> String {
        self.paint("2", text)
    }

    pub(crate) fn ok(self, text: impl Display) -> String {
        self.paint("32", text)
    }

    pub(crate) fn err(self, text: impl Display) -> String {
        self.paint("31", text)
    }

    pub(crate) fn warn(self, text: impl Display) -> String {
        self.paint("33", text)
    }

    pub(crate) fn accent(self, text: impl Display) -> String {
        self.paint("36", text)
    }

    pub(crate) fn rule(self, text: impl Display) -> String {
        self.paint("35", text)
    }

    pub(crate) fn code(self, text: impl Display) -> String {
        self.paint("96", text)
    }

    pub(crate) fn bold_ok(self, text: impl Display) -> String {
        self.paint("1;32", text)
    }

    pub(crate) fn bold_err(self, text: impl Display) -> String {
        self.paint("1;31", text)
    }

    pub(crate) fn bold_warn(self, text: impl Display) -> String {
        self.paint("1;33", text)
    }

    pub(crate) fn bold_accent(self, text: impl Display) -> String {
        self.paint("1;36", text)
    }

    pub(crate) fn bold_rule(self, text: impl Display) -> String {
        self.paint("1;35", text)
    }

    // --------------------------------------------------------- status badges

    pub(crate) fn badge_ok(self, label: &str) -> String {
        self.bold_ok(format_args!("✓ {label}"))
    }

    pub(crate) fn badge_err(self, label: &str) -> String {
        self.bold_err(format_args!("✗ {label}"))
    }

    pub(crate) fn badge_warn(self, label: &str) -> String {
        self.bold_warn(format_args!("⚠ {label}"))
    }

    pub(crate) fn badge_info(self, label: &str) -> String {
        self.bold_accent(format_args!("• {label}"))
    }

    // ----------------------------------------------------------- tree guides

    pub(crate) fn tree_branch(self) -> String {
        self.dim("├─")
    }

    pub(crate) fn tree_last(self) -> String {
        self.dim("└─")
    }

    pub(crate) fn tree_pipe(self) -> String {
        self.dim("│ ")
    }

    pub(crate) fn tree_blank(self) -> String {
        "  ".to_string()
    }

    /// Format a full tree guide prefix from ancestor continuation flags and
    /// whether this node is the last sibling.
    pub(crate) fn tree_prefix(self, ancestors_continue: &[bool], is_last: bool) -> String {
        let mut raw = String::with_capacity((ancestors_continue.len() + 1) * 4);
        for &cont in ancestors_continue {
            raw.push_str(if cont { "│ " } else { "  " });
        }
        raw.push_str(if is_last { "└─ " } else { "├─ " });
        self.dim(raw)
    }

    // -------------------------------------------------------- key-value block

    /// Write an aligned key-value section with dimmed labels and multiline
    /// continuation alignment.
    pub(crate) fn kv_block(self, out: &mut impl Write, pairs: &[(&str, String)]) -> io::Result<()> {
        let width = pairs
            .iter()
            .map(|(label, _)| visible_width(label))
            .max()
            .unwrap_or(0);
        for (label, value) in pairs {
            let mut lines = value.lines();
            let first = lines.next().unwrap_or("");
            let pad = width.saturating_sub(visible_width(label));
            let key = self.dim(label);
            if first.is_empty() {
                writeln!(out, "{key}")?;
            } else {
                writeln!(out, "{key}{}  {first}", " ".repeat(pad))?;
            }
            for line in lines {
                writeln!(out, "{}  {line}", " ".repeat(width))?;
            }
        }
        Ok(())
    }

    /// Render an aligned key-value section into a `String`.
    pub(crate) fn kv_block_string(self, pairs: &[(&str, String)]) -> String {
        let mut buf = Vec::new();
        self.kv_block(&mut buf, pairs)
            .expect("writing to Vec<u8> cannot fail");
        String::from_utf8(buf).expect("UTF-8 input produces UTF-8 output")
    }
}

/// Remove ANSI CSI escape sequences from `s`.
#[allow(dead_code)]
pub(crate) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&next) {
                        break;
                    }
                }
            } else {
                let _ = chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Compute the visible column width of `s`, ignoring ANSI CSI escape sequences.
#[allow(dead_code)]
pub(crate) fn visible_width(s: &str) -> usize {
    let mut width = 0;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&next) {
                        break;
                    }
                }
            } else {
                let _ = chars.next();
            }
        } else {
            width += 1;
        }
    }
    width
}

/// Column alignment in [`Table`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Right,
}

/// Column definition for [`Table`].
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct Column {
    pub(crate) header: String,
    pub(crate) align: Align,
}

#[allow(dead_code)]
impl Column {
    pub(crate) fn left(header: impl Into<String>) -> Self {
        Self {
            header: header.into(),
            align: Align::Left,
        }
    }

    pub(crate) fn right(header: impl Into<String>) -> Self {
        Self {
            header: header.into(),
            align: Align::Right,
        }
    }
}

/// Compact Unicode-underlined table renderer with ANSI-aware column alignment.
#[derive(Clone, Debug)]
pub(crate) struct Table {
    style: Style,
    columns: Vec<Column>,
    rows: Vec<Vec<String>>,
}

#[allow(dead_code)]
impl Table {
    pub(crate) fn new(style: Style, columns: Vec<Column>) -> Self {
        Self {
            style,
            columns,
            rows: Vec::new(),
        }
    }

    pub(crate) fn row(&mut self, cells: impl IntoIterator<Item = impl Into<String>>) -> &mut Self {
        self.rows
            .push(cells.into_iter().map(Into::into).collect::<Vec<_>>());
        self
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Write the formatted table to `out`.
    pub(crate) fn write_to(&self, out: &mut impl Write) -> io::Result<()> {
        if self.columns.is_empty() {
            return Ok(());
        }
        let ncols = self.columns.len();
        let mut widths: Vec<usize> = self
            .columns
            .iter()
            .map(|c| visible_width(&c.header))
            .collect();
        for row in &self.rows {
            for (i, w) in widths.iter_mut().enumerate() {
                if let Some(cell) = row.get(i) {
                    *w = (*w).max(visible_width(cell));
                }
            }
        }

        // Header line
        for (i, col) in self.columns.iter().enumerate() {
            if i > 0 {
                write!(out, "  ")?;
            }
            let last = i + 1 == ncols;
            let text = self.style.bold(&col.header);
            write_cell(out, &text, widths[i], col.align, last)?;
        }
        writeln!(out)?;

        // Dimmed Unicode header underline
        let mut rule = String::new();
        for (i, &w) in widths.iter().enumerate() {
            if i > 0 {
                rule.push_str("  ");
            }
            for _ in 0..w {
                rule.push('─');
            }
        }
        writeln!(out, "{}", self.style.dim(rule))?;

        // Data rows
        for row in &self.rows {
            for (i, col) in self.columns.iter().enumerate() {
                if i > 0 {
                    write!(out, "  ")?;
                }
                let last = i + 1 == ncols;
                let cell = row.get(i).map(String::as_str).unwrap_or("");
                write_cell(out, cell, widths[i], col.align, last)?;
            }
            writeln!(out)?;
        }
        Ok(())
    }

    /// Render the formatted table into a `String`.
    pub(crate) fn render(&self) -> String {
        let mut buf = Vec::new();
        self.write_to(&mut buf)
            .expect("writing to Vec<u8> cannot fail");
        String::from_utf8(buf).expect("UTF-8 input produces UTF-8 output")
    }
}

fn write_cell(
    out: &mut impl Write,
    cell: &str,
    width: usize,
    align: Align,
    is_last: bool,
) -> io::Result<()> {
    let pad = width.saturating_sub(visible_width(cell));
    match align {
        Align::Left => {
            write!(out, "{cell}")?;
            if !is_last && pad > 0 {
                write!(out, "{}", " ".repeat(pad))?;
            }
        }
        Align::Right => {
            if pad > 0 {
                write!(out, "{}", " ".repeat(pad))?;
            }
            write!(out, "{cell}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_resolution_respects_choice_and_environment() {
        fn some(s: &str) -> Option<&OsStr> {
            Some(OsStr::new(s))
        }

        // Explicit overrides always win over env vars and TTY state.
        assert!(!resolve_color(
            ColorChoice::Never,
            true,
            None,
            some("1"),
            some("xterm-256color")
        ));
        assert!(resolve_color(
            ColorChoice::Always,
            false,
            some("1"),
            None,
            some("dumb")
        ));

        // Auto: NO_COLOR (when non-empty) disables color even with TTY + CLICOLOR_FORCE.
        assert!(!resolve_color(
            ColorChoice::Auto,
            true,
            some("1"),
            some("1"),
            some("xterm-256color")
        ));
        // Empty NO_COLOR has no effect per no-color.org.
        assert!(resolve_color(
            ColorChoice::Auto,
            true,
            some(""),
            None,
            some("xterm-256color")
        ));

        // Auto: CLICOLOR_FORCE enables color on non-TTY when non-empty and not "0".
        assert!(resolve_color(
            ColorChoice::Auto,
            false,
            None,
            some("1"),
            None
        ));
        assert!(!resolve_color(
            ColorChoice::Auto,
            false,
            None,
            some("0"),
            None
        ));
        assert!(!resolve_color(
            ColorChoice::Auto,
            false,
            None,
            some(""),
            None
        ));

        // Auto: TTY enables color unless TERM=dumb.
        assert!(resolve_color(
            ColorChoice::Auto,
            true,
            None,
            None,
            some("xterm-256color")
        ));
        assert!(resolve_color(ColorChoice::Auto, true, None, None, None));
        assert!(!resolve_color(
            ColorChoice::Auto,
            true,
            None,
            None,
            some("dumb")
        ));
        assert!(!resolve_color(
            ColorChoice::Auto,
            false,
            None,
            None,
            some("xterm-256color")
        ));
    }

    #[test]
    fn plain_mode_emits_zero_ansi_and_styled_emits_escapes() {
        let plain = Style::plain();
        let styled = Style::styled();

        for (p, s, expected) in [
            (plain.bold("hi"), styled.bold("hi"), "hi"),
            (plain.dim("hi"), styled.dim("hi"), "hi"),
            (plain.ok("ok"), styled.ok("ok"), "ok"),
            (plain.err("no"), styled.err("no"), "no"),
            (plain.warn("careful"), styled.warn("careful"), "careful"),
            (plain.accent("title"), styled.accent("title"), "title"),
            (plain.rule("rdfs9"), styled.rule("rdfs9"), "rdfs9"),
            (plain.code("42"), styled.code("42"), "42"),
            (
                plain.badge_ok("Conforms"),
                styled.badge_ok("Conforms"),
                "✓ Conforms",
            ),
            (
                plain.badge_err("2 violations"),
                styled.badge_err("2 violations"),
                "✗ 2 violations",
            ),
            (
                plain.badge_warn("Warning"),
                styled.badge_warn("Warning"),
                "⚠ Warning",
            ),
            (
                plain.badge_info("Note"),
                styled.badge_info("Note"),
                "• Note",
            ),
        ] {
            assert_eq!(p, expected);
            assert!(!p.contains('\x1b'), "plain output must have no ANSI: {p:?}");
            assert!(s.contains('\x1b'), "styled output must contain ANSI: {s:?}");
            assert_eq!(strip_ansi(&s), expected);
            assert_eq!(visible_width(&s), visible_width(&p));
        }
    }

    #[test]
    fn tree_guides_dim_in_styled_mode_and_stay_plain_otherwise() {
        let plain = Style::plain();
        let styled = Style::styled();

        assert_eq!(plain.tree_branch(), "├─");
        assert_eq!(plain.tree_last(), "└─");
        assert_eq!(plain.tree_pipe(), "│ ");
        assert_eq!(plain.tree_blank(), "  ");

        let p = plain.tree_prefix(&[true, false], false);
        let s = styled.tree_prefix(&[true, false], false);
        assert_eq!(p, "│   ├─ ");
        assert!(!p.contains('\x1b'));
        assert!(s.starts_with("\x1b[2m"));
        assert!(s.ends_with("\x1b[0m"));
        assert_eq!(strip_ansi(&s), p);

        let p_last = plain.tree_prefix(&[false, true], true);
        let s_last = styled.tree_prefix(&[false, true], true);
        assert_eq!(p_last, "  │ └─ ");
        assert_eq!(strip_ansi(&s_last), p_last);
    }

    #[test]
    fn kv_block_aligns_labels_and_multiline_values() {
        let plain = Style::plain();
        let styled = Style::styled();
        let pairs = [
            ("path", "rdfs:label\nfoaf:name".to_string()),
            ("constraint", "sh:MinCountConstraintComponent".to_string()),
        ];

        let p = plain.kv_block_string(&pairs);
        let s = styled.kv_block_string(&pairs);
        assert_eq!(
            p,
            "path        rdfs:label\n            foaf:name\nconstraint  sh:MinCountConstraintComponent\n"
        );
        assert!(!p.contains('\x1b'));
        assert!(s.contains('\x1b'));
        assert_eq!(strip_ansi(&s), p);
    }

    #[test]
    fn table_aligns_columns_identically_with_and_without_ansi() {
        let plain = Style::plain();
        let styled = Style::styled();

        let build = |st: Style| {
            let mut t = Table::new(
                st,
                vec![
                    Column::left("branch"),
                    Column::right("head"),
                    Column::left("status"),
                ],
            );
            t.row([st.bold_accent("main"), st.code("12"), st.badge_ok("clean")]);
            t.row([st.bold("feature"), st.code("3"), st.badge_warn("behind")]);
            t.render()
        };

        let p = build(plain);
        let s = build(styled);

        assert!(!p.contains('\x1b'), "plain table leaked ANSI: {p:?}");
        assert!(s.contains('\x1b'), "styled table missing ANSI: {s:?}");
        assert_eq!(
            strip_ansi(&s),
            p,
            "ANSI codes must never shift column alignment"
        );
        assert_eq!(
            p,
            concat!(
                "branch   head  status\n",
                "───────  ────  ────────\n",
                "main       12  ✓ clean\n",
                "feature     3  ⚠ behind\n",
            )
        );
    }

    #[test]
    fn color_flag_parses_globally_with_cli() {
        use crate::{Cli, THREAD_STACK};
        use clap::Parser;

        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                for (flag, expected) in [
                    ("auto", ColorChoice::Auto),
                    ("always", ColorChoice::Always),
                    ("never", ColorChoice::Never),
                ] {
                    let cli =
                        Cli::try_parse_from(["sparkles", "--color", flag, "version"]).unwrap();
                    assert_eq!(cli.color, expected);
                    let after =
                        Cli::try_parse_from(["sparkles", "version", "--color", flag]).unwrap();
                    assert_eq!(after.color, expected);
                }
                assert!(
                    Cli::try_parse_from(["sparkles", "--color", "invalid", "version"]).is_err()
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
