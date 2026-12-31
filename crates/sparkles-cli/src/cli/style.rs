//! TTY-aware ANSI styling, status badges, tree guides, aligned key-value blocks,
//! and ANSI-aware tables for human-facing CLI output.
//!
//! Machine formats (JSON, JSONL, CSV, TSV, Turtle, N-Quads, etc.) never use this
//! module. When color is disabled, every helper emits plain text with zero ANSI
//! escape sequences.

use std::ffi::{OsStr, OsString};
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

    fn parse_value(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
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

/// Return whether ANSI styling is enabled for standard error.
pub(crate) fn stderr_enabled() -> bool {
    Style::stderr().is_enabled()
}

/// Pre-scan raw argv (skipping argv[0] and stopping at `--`) for `--color <val>`
/// or `--color=<val>`, falling back to `SPARKLES_COLOR` and then `Auto`.
pub(crate) fn prescan_color_choice(
    args: &[OsString],
    sparkles_color_env: Option<&OsStr>,
) -> ColorChoice {
    let mut cli_choice = None;
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        let Some(text) = arg.to_str() else {
            continue;
        };
        if text == "--color" {
            if let Some(next) = iter.next() {
                if next == "--" {
                    break;
                }
                if let Some(parsed) = next.to_str().and_then(ColorChoice::parse_value) {
                    cli_choice = Some(parsed);
                }
            }
        } else if let Some(val) = text.strip_prefix("--color=")
            && let Some(parsed) = ColorChoice::parse_value(val)
        {
            cli_choice = Some(parsed);
        }
    }
    cli_choice
        .or_else(|| {
            sparkles_color_env
                .and_then(OsStr::to_str)
                .and_then(ColorChoice::parse_value)
        })
        .unwrap_or(ColorChoice::Auto)
}

/// Map a resolved [`ColorChoice`] plus environment variables to [`clap::ColorChoice`].
///
/// Explicit `never` / `always` and `NO_COLOR` / `CLICOLOR_FORCE` / `TERM=dumb`
/// resolve directly to `Never` or `Always`; otherwise `Auto` lets Clap inspect
/// the target stream's TTY state (stdout for help, stderr for errors).
pub(crate) fn clap_color_choice(
    choice: ColorChoice,
    no_color: Option<&OsStr>,
    clicolor_force: Option<&OsStr>,
    term: Option<&OsStr>,
) -> clap::ColorChoice {
    match choice {
        ColorChoice::Never => clap::ColorChoice::Never,
        ColorChoice::Always => clap::ColorChoice::Always,
        ColorChoice::Auto => {
            if no_color.is_some_and(|v| !v.is_empty()) {
                clap::ColorChoice::Never
            } else if clicolor_force.is_some_and(|v| !v.is_empty() && v != "0") {
                clap::ColorChoice::Always
            } else if term == Some(OsStr::new("dumb")) {
                clap::ColorChoice::Never
            } else {
                clap::ColorChoice::Auto
            }
        }
    }
}

/// Resolve [`clap::ColorChoice`] using the process environment.
pub(crate) fn clap_color_choice_from_env(choice: ColorChoice) -> clap::ColorChoice {
    let no_color = std::env::var_os("NO_COLOR");
    let clicolor_force = std::env::var_os("CLICOLOR_FORCE");
    let term = std::env::var_os("TERM");
    clap_color_choice(
        choice,
        no_color.as_deref(),
        clicolor_force.as_deref(),
        term.as_deref(),
    )
}

/// Apply `color` recursively to a Clap command and every subcommand.
pub(crate) fn apply_clap_color(cmd: clap::Command, color: clap::ColorChoice) -> clap::Command {
    let cmd = cmd.color(color);
    let cmd = if color == clap::ColorChoice::Never {
        cmd.styles(clap::builder::Styles::plain())
    } else {
        cmd
    };
    cmd.mut_subcommands(|sub| apply_clap_color(sub, color))
}

/// Escape untrusted terminal control characters while preserving `\n` and `\t`.
///
/// Neutralizes C0 controls (including `\x1b` ESC, `\r` CR, and BEL), DEL (`\x7f`),
/// and C1 controls (`U+0080..=U+009F`) so untrusted RDF literals, IRIs, notes, or
/// messages cannot inject ANSI, CSI, or OSC escape sequences into a terminal.
pub(crate) fn sanitize_terminal_text(s: &str) -> String {
    let needs_escape = |c: char| c.is_control() && !matches!(c, '\n' | '\t');
    if !s.chars().any(needs_escape) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if needs_escape(c) {
            for escaped in c.escape_default() {
                out.push(escaped);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Escape all terminal control characters and line separators for single-line output.
///
/// Neutralizes `\n`, `\r`, `\t`, C0 controls (including `\x1b` ESC), DEL (`\x7f`),
/// C1 controls (`U+0080..=U+009F`), and Unicode line/paragraph separators
/// (`U+2028`, `U+2029`) so untrusted values stay on a single table cell or line.
pub(crate) fn sanitize_inline(s: &str) -> String {
    let needs_escape = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if !s.chars().any(needs_escape) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if needs_escape(c) {
            for escaped in c.escape_default() {
                out.push(escaped);
            }
        } else {
            out.push(c);
        }
    }
    out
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

/// Return the terminal column display width of a single Unicode scalar value.
///
/// Returns 0 for control characters, combining marks, zero-width joiners/format
/// controls, variation selectors, and Hangul medial/final jamo; 2 for East Asian
/// wide/fullwidth, CJK, Hangul syllables, and wide emoji blocks; and 1 otherwise.
pub(crate) fn char_display_width(c: char) -> usize {
    if c.is_ascii() {
        return usize::from(!c.is_control());
    }
    let cp = c as u32;
    if c.is_control()
        || matches!(
            cp,
            0x0300..=0x036F // Combining Diacritical Marks
                | 0x0483..=0x0489 // Cyrillic combining
                | 0x0591..=0x05BD
                | 0x05BF
                | 0x05C1..=0x05C2
                | 0x05C4..=0x05C5
                | 0x05C7
                | 0x0610..=0x061A
                | 0x064B..=0x065F
                | 0x0670
                | 0x06D6..=0x06DC
                | 0x06DF..=0x06E4
                | 0x06E7..=0x06E8
                | 0x06EA..=0x06ED
                | 0x0711
                | 0x0730..=0x074A
                | 0x0900..=0x0902
                | 0x093A
                | 0x093C
                | 0x0941..=0x0948
                | 0x094D
                | 0x0951..=0x0957
                | 0x0962..=0x0963
                | 0x1160..=0x11FF // Hangul Jamo medial vowels & final consonants
                | 0x1AB0..=0x1AFF // Combining Diacritical Marks Extended
                | 0x1DC0..=0x1DFF // Combining Diacritical Marks Supplement
                | 0x200B..=0x200F // ZWSP, ZWNJ, ZWJ, LRM, RLM
                | 0x202A..=0x202E // Bidi embedding/override
                | 0x2060..=0x206F // Word Joiner & invisible format controls
                | 0x20D0..=0x20FF // Combining Diacritical Marks for Symbols
                | 0x3099..=0x309A // Combining Katakana-Hiragana Voiced Sound Marks
                | 0xD7B0..=0xD7FF // Hangul Jamo Extended-B
                | 0xFE00..=0xFE0F // Variation Selectors
                | 0xFE20..=0xFE2F // Combining Half Marks
                | 0xFEFF // BOM / ZWNBSP
                | 0x1F3FB..=0x1F3FF // Emoji skin-tone modifiers
                | 0xE0100..=0xE01EF // Variation Selectors Supplement
        )
    {
        return 0;
    }
    if matches!(
        cp,
        0x1100..=0x115F // Hangul Jamo init consonants
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x303E // CJK Radicals, Kangxi, Symbols & Punctuation
            | 0x3041..=0x33FF // Hiragana, Katakana, Bopomofo, Enclosed/Compat CJK
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0xA4CF // CJK Unified Ideographs & Yi
            | 0xA960..=0xA97F // Hangul Jamo Extended-A
            | 0xAC00..=0xD7A3 // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFE10..=0xFE19 // Vertical Forms
            | 0xFE30..=0xFE6F // CJK Compatibility Forms & Small Form Variants
            | 0xFF00..=0xFF60 // Fullwidth ASCII & Punctuation
            | 0xFFE0..=0xFFE6 // Fullwidth Signs
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F1E6..=0x1F1FF // Regional Indicators
            | 0x1F200..=0x1F2FF // Enclosed Ideographic Supplement
            | 0x1F300..=0x1F64F // Misc Symbols & Pictographs, Emoticons
            | 0x1F680..=0x1F6FF // Transport & Map Symbols
            | 0x1F900..=0x1FAFF // Supplemental Symbols & Pictographs, Extended-A
            | 0x20000..=0x2FFFD // CJK Extensions B-F
            | 0x30000..=0x3FFFD // CJK Extensions G+
    ) {
        return 2;
    }
    1
}

fn is_emoji_zwj_component(c: char) -> bool {
    matches!(
        c as u32,
        0x2300..=0x23FF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x1F000..=0x1FAFF
    )
}

/// Compute the visible column width of `s`, ignoring ANSI CSI escape sequences
/// and accounting for Unicode character display widths, ZWJ emoji sequences,
/// emoji skin-tone modifiers, variation selectors, and regional indicator flag pairs.
#[allow(dead_code)]
pub(crate) fn visible_width(s: &str) -> usize {
    let mut width = 0;
    let mut chars = s.chars().peekable();
    let mut prev_is_emoji = false;
    let mut after_zwj = false;
    let mut in_regional_pair = false;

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
            continue;
        }

        let cp = c as u32;
        if (0x1F1E6..=0x1F1FF).contains(&cp) {
            after_zwj = false;
            prev_is_emoji = false;
            if in_regional_pair {
                in_regional_pair = false;
            } else {
                width += 2;
                in_regional_pair = true;
            }
            continue;
        }
        in_regional_pair = false;

        if c == '\u{200D}' {
            if prev_is_emoji {
                after_zwj = true;
            }
            continue;
        }

        if after_zwj && is_emoji_zwj_component(c) {
            after_zwj = false;
            prev_is_emoji = true;
            continue;
        }

        if c.is_control() {
            after_zwj = false;
            prev_is_emoji = false;
            continue;
        }

        let w = char_display_width(c);
        if w > 0 {
            after_zwj = false;
            prev_is_emoji = is_emoji_zwj_component(c);
            width += w;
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
///
/// Callers should sanitize untrusted text with [`sanitize_inline`] before styling.
/// Cells that still contain embedded `\n` (or `\r\n`) are split cleanly across
/// aligned continuation lines while closing and reopening active ANSI SGR
/// sequences so styles never bleed across columns; stray `\r` and `\t` are escaped.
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
        let split_rows: Vec<Vec<Vec<String>>> = self
            .rows
            .iter()
            .map(|row| {
                (0..ncols)
                    .map(|i| {
                        row.get(i)
                            .map(|cell| split_cell_lines(cell))
                            .unwrap_or_else(|| vec![String::new()])
                    })
                    .collect()
            })
            .collect();

        let mut widths: Vec<usize> = self
            .columns
            .iter()
            .map(|c| visible_width(&c.header))
            .collect();
        for row in &split_rows {
            for (i, w) in widths.iter_mut().enumerate() {
                for line in &row[i] {
                    *w = (*w).max(visible_width(line));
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

        // Data rows (with aligned continuation lines for multiline cells)
        for row in &split_rows {
            let height = row.iter().map(Vec::len).max().unwrap_or(1).max(1);
            for line_idx in 0..height {
                for (i, col) in self.columns.iter().enumerate() {
                    if i > 0 {
                        write!(out, "  ")?;
                    }
                    let last = i + 1 == ncols;
                    let cell = row[i].get(line_idx).map(String::as_str).unwrap_or("");
                    write_cell(out, cell, widths[i], col.align, last)?;
                }
                writeln!(out)?;
            }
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

/// Split a table cell on `\n` (normalizing `\r\n` and escaping stray `\r` / `\t`),
/// closing and reopening active ANSI SGR sequences across line breaks.
fn split_cell_lines(cell: &str) -> Vec<String> {
    if !cell.contains(['\n', '\r', '\t']) {
        return vec![cell.to_owned()];
    }
    let mut lines = Vec::new();
    let mut current = String::with_capacity(cell.len());
    let mut active_sgr = String::new();
    let mut chars = cell.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.peek() == Some(&'[') {
                    let mut seq = String::from("\x1b[");
                    chars.next();
                    for next in chars.by_ref() {
                        seq.push(next);
                        if ('\x40'..='\x7e').contains(&next) {
                            break;
                        }
                    }
                    if seq.ends_with('m') {
                        if seq == "\x1b[0m" || seq == "\x1b[m" {
                            active_sgr.clear();
                        } else {
                            active_sgr.push_str(&seq);
                        }
                    }
                    current.push_str(&seq);
                } else {
                    current.push(c);
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
            }
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    current.push_str("\\r");
                }
            }
            '\t' => {
                current.push_str("\\t");
            }
            '\n' => {
                if !active_sgr.is_empty() {
                    current.push_str("\x1b[0m");
                }
                lines.push(std::mem::take(&mut current));
                if !active_sgr.is_empty() {
                    current.push_str(&active_sgr);
                }
            }
            _ => current.push(c),
        }
    }
    lines.push(current);
    lines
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
#[path = "style_tests.rs"]
mod tests;
