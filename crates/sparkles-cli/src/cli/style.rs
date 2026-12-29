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

    #[test]
    fn sanitize_terminal_text_and_inline_neutralize_control_sequences() {
        let evil = "a\x1b[31mred\x1b]0;pwn\x07b\rc\nd\te\x7ff\u{9b}31mg\u{9d}0;x\u{9c}";
        let text = sanitize_terminal_text(evil);
        assert!(text.contains('\n'));
        assert!(text.contains('\t'));
        assert!(!text.contains('\x1b'));
        assert!(!text.contains('\x07'));
        assert!(!text.contains('\r'));
        assert!(!text.contains('\x7f'));
        assert!(
            !text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t')),
            "control character leaked: {text:?}"
        );

        let inline = sanitize_inline(&format!("{evil}\u{2028}\u{2029}"));
        assert!(!inline.contains('\n'));
        assert!(!inline.contains('\r'));
        assert!(!inline.contains('\t'));
        assert!(!inline.contains('\x1b'));
        assert!(!inline.contains('\u{2028}'));
        assert!(!inline.contains('\u{2029}'));
        assert!(
            !inline.chars().any(char::is_control),
            "control character leaked in inline text: {inline:?}"
        );
    }

    #[test]
    fn prescan_and_clap_color_policy_respect_args_double_dash_and_env() {
        fn argv(items: &[&str]) -> Vec<OsString> {
            items.iter().map(OsString::from).collect()
        }
        fn some(s: &str) -> Option<&OsStr> {
            Some(OsStr::new(s))
        }

        assert_eq!(
            prescan_color_choice(&argv(&["sparkles", "--color", "never", "query"]), None),
            ColorChoice::Never
        );
        assert_eq!(
            prescan_color_choice(&argv(&["sparkles", "query", "--color=always"]), None),
            ColorChoice::Always
        );
        // Arguments after `--` must not affect color policy.
        assert_eq!(
            prescan_color_choice(
                &argv(&["sparkles", "query", "--", "--color", "always"]),
                None
            ),
            ColorChoice::Auto
        );
        assert_eq!(
            prescan_color_choice(
                &argv(&["sparkles", "query", "--", "--color=never"]),
                some("always")
            ),
            ColorChoice::Always
        );
        // Explicit CLI flag overrides SPARKLES_COLOR.
        assert_eq!(
            prescan_color_choice(
                &argv(&["sparkles", "--color", "never", "version"]),
                some("always")
            ),
            ColorChoice::Never
        );
        // Environment fallback when flag is absent.
        assert_eq!(
            prescan_color_choice(&argv(&["sparkles", "version"]), some("never")),
            ColorChoice::Never
        );

        assert_eq!(
            clap_color_choice(ColorChoice::Never, None, some("1"), some("xterm-256color")),
            clap::ColorChoice::Never
        );
        assert_eq!(
            clap_color_choice(ColorChoice::Always, some("1"), None, some("dumb")),
            clap::ColorChoice::Always
        );
        assert_eq!(
            clap_color_choice(ColorChoice::Auto, some("1"), some("1"), some("xterm")),
            clap::ColorChoice::Never
        );
        assert_eq!(
            clap_color_choice(ColorChoice::Auto, some(""), some("1"), None),
            clap::ColorChoice::Always
        );
        assert_eq!(
            clap_color_choice(ColorChoice::Auto, None, None, some("dumb")),
            clap::ColorChoice::Never
        );
        assert_eq!(
            clap_color_choice(ColorChoice::Auto, None, some("0"), some("xterm-256color")),
            clap::ColorChoice::Auto
        );
    }

    #[test]
    fn unicode_display_width_and_table_wide_combining_and_multiline_cells() {
        assert_eq!(char_display_width('a'), 1);
        assert_eq!(char_display_width('\u{0301}'), 0);
        assert_eq!(char_display_width('\u{200d}'), 0);
        assert_eq!(char_display_width('\u{fe0f}'), 0);
        assert_eq!(char_display_width('✓'), 1);
        assert_eq!(char_display_width('⚠'), 1);
        assert_eq!(char_display_width('日'), 2);
        assert_eq!(char_display_width('Ａ'), 2);
        assert_eq!(char_display_width('🚀'), 2);

        assert_eq!(visible_width("e\u{0301}"), 1);
        assert_eq!(visible_width("日本語"), 6);
        assert_eq!(visible_width("🚀 ok"), 5);
        assert_eq!(visible_width("\x1b[1m日本語\x1b[0m"), 6);

        // ZWJ emoji sequences, skin-tone modifiers, variation selectors, and flag pairs.
        assert_eq!(char_display_width('\u{1F3FD}'), 0);
        assert_eq!(char_display_width('\u{FE0E}'), 0);
        assert_eq!(char_display_width('\u{FE0F}'), 0);
        assert_eq!(visible_width("👩‍💻"), 2);
        assert_eq!(visible_width("👩🏽‍💻"), 2);
        assert_eq!(visible_width("👨‍👩‍👧‍👦"), 2);
        assert_eq!(visible_width("🤷‍♀️"), 2);
        assert_eq!(visible_width("A\u{200D}🚀"), 3);
        assert_eq!(visible_width("🚀\u{200D}A"), 3);
        assert_eq!(visible_width("🇺🇸"), 2);
        assert_eq!(visible_width("🇺🇸🇯🇵"), 4);
        assert_eq!(visible_width("👍🏽"), 2);
        assert_eq!(visible_width("\x1b[1m👩‍💻 🇺🇸 👍🏽\x1b[0m"), 8);

        let build = |st: Style| {
            let mut t = Table::new(
                st,
                vec![
                    Column::left("name"),
                    Column::right("n"),
                    Column::left("detail"),
                ],
            );
            t.row([
                st.bold("日本語"),
                st.code("10"),
                st.dim("first line\nsecond line"),
            ]);
            t.row([
                st.bold("cafe\u{0301}"),
                st.code("2"),
                st.dim("🚀\r\nplain\tcell"),
            ]);
            t.render()
        };

        let plain = build(Style::plain());
        let styled = build(Style::styled());
        assert!(!plain.contains('\x1b'));
        assert!(styled.contains('\x1b'));
        assert_eq!(strip_ansi(&styled), plain);
        assert_eq!(
            plain,
            concat!(
                "name     n  detail\n",
                "──────  ──  ───────────\n",
                "日本語  10  first line\n",
                "            second line\n",
                "cafe\u{0301}     2  🚀\n",
                "            plain\\tcell\n",
            )
        );
        // Ensure styled multiline cells close SGR before newline so styling never bleeds.
        for line in styled.lines() {
            if line.contains("first line") {
                assert!(
                    line.ends_with("\x1b[0m"),
                    "multiline SGR must close before newline: {line:?}"
                );
            }
            if line.contains("second line") {
                assert!(
                    line.contains("\x1b[2msecond line\x1b[0m"),
                    "multiline SGR must reopen on continuation line: {line:?}"
                );
            }
        }
    }

    #[test]
    fn tracing_text_layer_respects_ansi_flag() {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::prelude::*;

        #[derive(Clone)]
        struct BufWriter(Arc<Mutex<Vec<u8>>>);
        impl io::Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let capture = |with_ansi: bool| -> String {
            let bytes = Arc::new(Mutex::new(Vec::new()));
            let writer = BufWriter(bytes.clone());
            let subscriber = tracing_subscriber::registry().with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(with_ansi)
                    .with_writer(move || writer.clone()),
            );
            tracing::subscriber::with_default(subscriber, || {
                tracing::warn!("color-policy-check");
            });
            String::from_utf8(bytes.lock().unwrap().clone()).unwrap()
        };

        let plain = capture(false);
        assert!(plain.contains("color-policy-check"));
        assert!(
            !plain.contains('\x1b'),
            "tracing stderr with ansi=false leaked ANSI: {plain:?}"
        );

        let styled = capture(true);
        assert!(styled.contains("color-policy-check"));
        assert!(
            styled.contains('\x1b'),
            "tracing stderr with ansi=true should emit ANSI: {styled:?}"
        );
    }
}
