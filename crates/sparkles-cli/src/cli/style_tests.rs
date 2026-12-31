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
                let cli = Cli::try_parse_from(["sparkles", "--color", flag, "version"]).unwrap();
                assert_eq!(cli.color, expected);
                let after = Cli::try_parse_from(["sparkles", "version", "--color", flag]).unwrap();
                assert_eq!(after.color, expected);
            }
            assert!(Cli::try_parse_from(["sparkles", "--color", "invalid", "version"]).is_err());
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
