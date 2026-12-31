use super::*;
use clap::FromArgMatches;
fn parse_line(line: &str) -> Result<Cli> {
    let (_, mut matches, _guard) = parse(line.split_whitespace().map(OsString::from).collect())?;
    Ok(Cli::from_arg_matches_mut(&mut matches)?)
}
#[test]
fn every_destructive_operation_requires_explicit_consent() {
    let command = Command::new("test");
    assert_eq!(super::super::routes::DESTRUCTIVE.len(), 34);
    for &path in super::super::routes::DESTRUCTIVE {
        assert!(super::super::routes::MUTATIONS.contains(&path), "{path}");
        let err = controls(path, "", &mut vec![], &command, true).unwrap_err();
        assert!(err.to_string().contains("confirmation required"), "{path}");
        controls(path, "", &mut vec!["--yes".into()], &command, true).unwrap();
    }
}

#[cfg(feature = "default")]
#[test]
fn noninteractive_dispatch_blocks_every_destructive_leaf() {
    std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK)
        .spawn(|| {
            for &path in super::super::routes::DESTRUCTIVE {
                let target = if path == "config reset" {
                    " --scope server"
                } else {
                    ""
                };
                let line = format!("sparkles --non-interactive {path}{target}");
                let Err(err) = parse_line(&line) else {
                    panic!("accepted {line}")
                };
                assert!(
                    err.to_string().contains("confirmation required"),
                    "{line}: {err}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn dispatches_public_paths_and_rejects_ambiguous_writes() {
    std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK)
        .spawn(|| {
            for line in [
                "sparkles server ready --server http://localhost",
                "sparkles graph stored get q --store db --version 1",
                "sparkles query --store=db --format=json ASK{}",
                "sparkles update --server http://localhost --dataset books --format json CLEAR",
                "sparkles log --store db --changes --from 1",
                "sparkles diff --store db --from 1 --to head",
                "sparkles dataset list --data-dir data --format json",
                "sparkles --color always dataset list --data-dir data",
                "sparkles dataset list --color=never --data-dir data",
                "sparkles dataset stats --server http://localhost --dataset books --color=always",
                "sparkles tools version",
            ] {
                parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:#}"));
            }
            for line in [
                "sparkles update --store db --server http://localhost --dataset books CLEAR",
                "sparkles patch --dry-run --store db --dataset books p.rdfp",
                "sparkles dataset delete --non-interactive --data-dir db books",
                "sparkles query --store db --dry-run ASK{}",
                "sparkles query --loc db ASK{}",
                "sparkles tools openapi --cache-mb 1",
                "sparkles tools convert --out data.nt",
                "sparkles graph reason explain --server http://localhost --dataset books",
                "sparkles graph reason run --server http://localhost --dataset books --clear",
            ] {
                assert!(parse_line(line).is_err(), "{line}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn color_before_positional_config_routes_to_handler() {
    use super::super::style::ColorChoice;

    std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK)
        .spawn(|| {
            for line in [
                "sparkles config show --color never quota --store db",
                "sparkles config show --color=never quota --store db",
                "sparkles config --color never show quota --store db",
            ] {
                let cli = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:#}"));
                assert!(
                    matches!(cli.cmd, crate::Cmd::Quota(_)),
                    "{line} did not route to Quota"
                );
                assert_eq!(cli.color, ColorChoice::Never, "{line}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn color_never_suppresses_clap_color_on_help_and_errors() {
    std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK)
        .spawn(|| {
            let (typed_never, _, _) = parse(
                ["sparkles", "--color", "never", "tools", "version"]
                    .into_iter()
                    .map(OsString::from)
                    .collect(),
            )
            .unwrap();
            assert_eq!(typed_never.get_color(), clap::ColorChoice::Never);
            let query_sub = typed_never.find_subcommand("query").unwrap();
            assert_eq!(query_sub.get_color(), clap::ColorChoice::Never);

            let (typed_always, _, _) = parse(
                ["sparkles", "tools", "version", "--color=always"]
                    .into_iter()
                    .map(OsString::from)
                    .collect(),
            )
            .unwrap();
            assert_eq!(typed_always.get_color(), clap::ColorChoice::Always);

            // Verify public Clap help and error paths receive ColorChoice::Never
            // on both root and nested subcommands and render zero ANSI escapes.
            let mut public_never = super::super::style::apply_clap_color(
                surface::command(false),
                clap::ColorChoice::Never,
            );
            let help_err = public_never
                .try_get_matches_from_mut(["sparkles", "--color", "never", "query", "--help"])
                .unwrap_err();
            assert_eq!(help_err.kind(), ErrorKind::DisplayHelp);
            let help_ansi = help_err.render().ansi().to_string();
            assert!(
                !help_ansi.contains('\x1b'),
                "Clap help with --color never leaked ANSI: {help_ansi:?}"
            );
            let query_public = public_never.find_subcommand("query").unwrap();
            assert_eq!(query_public.get_color(), clap::ColorChoice::Never);

            let missing_err = typed_never
                .clone()
                .try_get_matches_from_mut(["sparkles", "query", "--at"])
                .unwrap_err();
            assert_eq!(missing_err.kind(), ErrorKind::InvalidValue);
            let err_ansi = missing_err.render().ansi().to_string();
            assert!(
                !err_ansi.contains('\x1b'),
                "Clap error with --color never leaked ANSI: {err_ansi:?}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "ontology")]
#[test]
fn robot_subcommands_chaining_color_and_unsupported_commands() {
    use super::super::commands::robot::{RobotCmd, SUPPORTED_COMMANDS};
    use super::super::style::ColorChoice;

    std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK)
        .spawn(|| {
            let reason =
                parse_line("sparkles robot reason -r ELK -i in.ofn relax reduce -o out.ofn")
                    .unwrap();
            let crate::Cmd::Robot {
                cmd: RobotCmd::Reason(r),
            } = reason.cmd
            else {
                panic!("expected RobotCmd::Reason");
            };
            assert_eq!(r.reasoner.as_deref(), Some("ELK"));
            assert_eq!(r.io.input, Some(PathBuf::from("in.ofn")));
            assert_eq!(r.io.rest, vec!["relax", "reduce", "-o", "out.ofn"]);

            for line in [
                "sparkles robot reduce -i in.ofn -o out.ofn",
                "sparkles robot relax -i in.ofn -o out.ofn",
                "sparkles robot materialize -i in.ofn -t BFO:0000050 -o out.ofn",
                "sparkles robot convert -i in.ofn -o out.owl",
                "sparkles robot convert -i in.ofn -f ttl -o out.txt",
                "sparkles robot extract -i in.ofn --method BOT --term http://ex.org/A -o out.ofn",
                "sparkles robot extract -i in.ofn -m STAR -T terms.txt reason -r ELK -o out.ofn",
                "sparkles robot validate-profile -i in.ofn --profile EL",
            ] {
                let cli = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:#}"));
                assert!(matches!(cli.cmd, crate::Cmd::Robot { .. }), "{line}");
            }

            // `--color never` works in every global/group/subcommand position without
            // leaking into trailing chain args.
            for line in [
                "sparkles --color never robot reason -r ELK -i in.ofn relax reduce -o out.ofn",
                "sparkles robot --color never reason -r ELK -i in.ofn relax reduce -o out.ofn",
                "sparkles robot --color=never reason -r ELK -i in.ofn relax reduce -o out.ofn",
                "sparkles robot reason --color never -r ELK -i in.ofn relax reduce -o out.ofn",
                "sparkles robot reason --input in.ofn relax --color never reduce -o out.ofn",
            ] {
                let cli = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:#}"));
                assert_eq!(cli.color, ColorChoice::Never, "{line}");
                let crate::Cmd::Robot {
                    cmd: RobotCmd::Reason(r),
                } = cli.cmd
                else {
                    panic!("expected RobotCmd::Reason for {line}");
                };
                assert_eq!(r.io.input, Some(PathBuf::from("in.ofn")));
                assert_eq!(r.io.rest, vec!["relax", "reduce", "-o", "out.ofn"]);
            }

            // Unsupported real ROBOT commands fail cleanly with supported list.
            for unsupported in [
                "merge",
                "verify",
                "filter",
                "annotate",
                "report",
                "export-prefixes",
                "python",
            ] {
                let line = format!("sparkles robot {unsupported} -i a.owl -o b.owl");
                let err = parse_line(&line)
                    .err()
                    .unwrap_or_else(|| panic!("expected error for {line}"))
                    .downcast::<clap::Error>()
                    .unwrap();
                assert_eq!(err.kind(), ErrorKind::InvalidSubcommand);
                let msg = err.to_string();
                assert!(
                    msg.contains(&format!("unsupported ROBOT command \"{unsupported}\"")),
                    "{msg}"
                );
                for name in SUPPORTED_COMMANDS {
                    assert!(msg.contains(name), "missing {name} in: {msg}");
                }
            }

            // Unknown non-ROBOT subcommand also lists supported commands.
            let err = parse_line("sparkles robot not-a-cmd")
                .err()
                .unwrap()
                .downcast::<clap::Error>()
                .unwrap();
            assert_eq!(err.kind(), ErrorKind::InvalidSubcommand);
            assert!(
                err.to_string()
                    .contains("unknown ROBOT command \"not-a-cmd\"")
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "ontology")]
#[test]
fn color_flag_stays_out_of_trailing_ontology_chain_args() {
    use super::super::commands::ontology::OntologyCmd;
    use super::super::style::ColorChoice;

    std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let cli = parse_line(
                    "sparkles graph ontology reason --color never --input x.owl relax reduce --output y.omn",
                )
                .unwrap();
                assert_eq!(cli.color, ColorChoice::Never);
                let crate::Cmd::Ontology {
                    cmd: OntologyCmd::Reason(reason),
                } = cli.cmd
                else {
                    panic!("expected OntologyCmd::Reason");
                };
                assert_eq!(reason.io.input, Some(PathBuf::from("x.owl")));
                assert_eq!(reason.io.rest, vec!["relax", "reduce", "--output", "y.omn"]);

                let cli = parse_line(
                    "sparkles graph ontology reason --input x.owl check --profile el --color=never",
                )
                .unwrap();
                assert_eq!(cli.color, ColorChoice::Never);
                let crate::Cmd::Ontology {
                    cmd: OntologyCmd::Reason(reason),
                } = cli.cmd
                else {
                    panic!("expected OntologyCmd::Reason");
                };
                assert_eq!(reason.io.rest, vec!["check", "--profile", "el"]);
            })
            .unwrap()
            .join()
            .unwrap();
}

#[test]
fn dispatch_errors_attach_configured_clap_color_policy() {
    std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                // Unknown subcommand path (dispatch.rs invalid subcommand) and
                // unexpected argument path (dispatch.rs leaf argument check).
                for (args_always, args_never, expected_kind) in [
                    (
                        vec!["sparkles", "--color", "always", "no-such-command"],
                        vec!["sparkles", "--color", "never", "no-such-command"],
                        ErrorKind::InvalidSubcommand,
                    ),
                    (
                        vec![
                            "sparkles",
                            "--color",
                            "always",
                            "tools",
                            "openapi",
                            "--cache-mb",
                            "1",
                        ],
                        vec![
                            "sparkles",
                            "--color",
                            "never",
                            "tools",
                            "openapi",
                            "--cache-mb",
                            "1",
                        ],
                        ErrorKind::UnknownArgument,
                    ),
                ] {
                    let err_always = parse(args_always.iter().map(OsString::from).collect())
                        .err()
                        .expect("expected error for --color always")
                        .downcast::<clap::Error>()
                        .expect("expected clap::Error for --color always");
                    assert_eq!(err_always.kind(), expected_kind);
                    let styled = err_always.render().ansi().to_string();
                    assert!(
                        styled.contains('\x1b'),
                        "expected ANSI styling under --color always for {args_always:?}, got: {styled:?}"
                    );

                    let err_never = parse(args_never.iter().map(OsString::from).collect())
                        .err()
                        .expect("expected error for --color never")
                        .downcast::<clap::Error>()
                        .expect("expected clap::Error for --color never");
                    assert_eq!(err_never.kind(), expected_kind);
                    let plain = err_never.render().ansi().to_string();
                    assert!(
                        !plain.contains('\x1b'),
                        "unexpected ANSI styling under --color never for {args_never:?}, got: {plain:?}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
}

#[cfg(feature = "reasoning")]
#[test]
fn graph_reason_export_routes_through_reason_and_help_hides_overlap() {
    use super::super::commands::reason::ReasonCmd;

    std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let count_cli = parse_line(
                    "sparkles graph reason export --store db --profile owl-rl --count-only --format json",
                )
                .unwrap();
                let crate::Cmd::Reason {
                    cmd: ReasonCmd::Export(exp),
                } = count_cli.cmd
                else {
                    panic!("expected ReasonCmd::Export");
                };
                assert_eq!(exp.loc, PathBuf::from("db"));
                assert_eq!(exp.profile.as_deref(), Some("owl-rl"));
                assert!(exp.count_only);
                assert!(exp.output.is_none());
                assert_eq!(exp.format, "json");

                let out_cli = parse_line(
                    "sparkles graph reason export --store db --output derived.nt --quiet",
                )
                .unwrap();
                let crate::Cmd::Reason {
                    cmd: ReasonCmd::Export(exp),
                } = out_cli.cmd
                else {
                    panic!("expected ReasonCmd::Export");
                };
                assert_eq!(exp.loc, PathBuf::from("db"));
                assert_eq!(exp.output, Some(PathBuf::from("derived.nt")));
                assert!(exp.quiet.quiet);

                let stdout_cli =
                    parse_line("sparkles graph reason export --store db --output -").unwrap();
                let crate::Cmd::Reason {
                    cmd: ReasonCmd::Export(exp),
                } = stdout_cli.cmd
                else {
                    panic!("expected ReasonCmd::Export for stdout");
                };
                assert_eq!(exp.output, Some(PathBuf::from("-")));
                assert!(!exp.count_only);

                // Local `graph reason run` defaults to `auto` and accepts `--check`.
                let local_run = parse_line("sparkles graph reason run --store db --check").unwrap();
                let crate::Cmd::Reason { cmd } = local_run.cmd else {
                    panic!("expected ReasonCmd::Run");
                };
                let crate::Cmd::Infer(infer) = cmd.route().unwrap() else {
                    panic!("expected routed Cmd::Infer");
                };
                assert_eq!(infer.args.run.profile.as_deref(), Some("auto"));
                assert!(infer.args.run.check);

                // Remote `graph reason run` routes through `infer` (server defaults to RDFS)
                // and rejects `--check`. `--server`/`--dataset` come from `OwlOptions`.
                #[cfg(feature = "ontology")]
                {
                    let remote_run = parse_line(
                        "sparkles graph reason run --server http://localhost --dataset ds",
                    )
                    .unwrap();
                    let crate::Cmd::Infer(remote_infer) = remote_run.cmd else {
                        panic!("expected remote Cmd::Infer");
                    };
                    assert!(remote_infer.args.run.profile.is_none());
                    assert_eq!(
                        remote_infer.remote.server.as_deref(),
                        Some("http://localhost")
                    );
                    assert_eq!(remote_infer.remote.dataset.as_deref(), Some("ds"));

                    let remote_check_err = parse_line(
                        "sparkles graph reason run --server http://localhost --dataset ds --check",
                    )
                    .err()
                    .expect("remote --check must fail")
                    .downcast::<clap::Error>()
                    .expect("expected clap::Error");
                    assert_eq!(remote_check_err.kind(), ErrorKind::ArgumentConflict);
                    assert!(
                        remote_check_err
                            .to_string()
                            .contains("remote materialization does not support --check"),
                        "unexpected error: {remote_check_err}"
                    );
                }

                for bad in [
                    "sparkles graph reason export --server http://localhost --dataset ds --count-only",
                    "sparkles graph reason export --store db --dry-run --count-only",
                    "sparkles graph reason export --store db",
                    "sparkles graph reason export --store db --count-only --output derived.nt",
                ] {
                    assert!(parse_line(bad).is_err(), "{bad}");
                }

                // Retired and internal-only spellings are rejected on the public CLI surface.
                for (retired, expected_hint) in [
                    ("sparkles infer --store db --status", Some("sparkles graph reason")),
                    (
                        "sparkles infer export --store db --count-only",
                        Some("sparkles graph reason"),
                    ),
                    (
                        "sparkles reason export --store db --count-only",
                        Some("sparkles graph reason"),
                    ),
                    ("sparkles graph ontology classify --store db", None),
                    (
                        "sparkles graph ontology dl-query ex:Animal --store db",
                        None,
                    ),
                ] {
                    let err = parse_line(retired)
                        .err()
                        .unwrap_or_else(|| panic!("public CLI unexpectedly accepted: {retired}"))
                        .downcast::<clap::Error>()
                        .unwrap_or_else(|e| panic!("expected clap::Error for {retired}: {e:#}"));
                    assert_eq!(err.kind(), ErrorKind::InvalidSubcommand, "{retired}");
                    if let Some(hint) = expected_hint {
                        assert!(
                            err.to_string().contains(hint),
                            "missing hint {hint:?} for {retired}: {err}"
                        );
                    }
                }

                #[cfg(feature = "ontology")]
                {
                    use super::super::commands::ontology::OntologyCmd;

                    let classify_cli =
                        parse_line("sparkles graph reason classify --store db").unwrap();
                    let crate::Cmd::Reason { cmd } = classify_cli.cmd else {
                        panic!("expected ReasonCmd::Classify");
                    };
                    assert!(matches!(
                        cmd.route().unwrap(),
                        crate::Cmd::Ontology {
                            cmd: OntologyCmd::Classify(_)
                        }
                    ));

                    let dl_cli =
                        parse_line("sparkles graph reason dl-query ex:Animal --store db").unwrap();
                    let crate::Cmd::Reason { cmd } = dl_cli.cmd else {
                        panic!("expected ReasonCmd::DlQuery");
                    };
                    assert!(matches!(
                        cmd.route().unwrap(),
                        crate::Cmd::Ontology {
                            cmd: OntologyCmd::DlQuery(_)
                        }
                    ));
                }

                let mut public = surface::command(false);
                assert!(public.find_subcommand("infer").is_none());
                let graph = public.find_subcommand_mut("graph").unwrap();
                let reason_help = graph
                    .find_subcommand_mut("reason")
                    .unwrap()
                    .render_help()
                    .to_string();
                assert!(
                    reason_help
                        .lines()
                        .any(|line| line.trim_start().starts_with("export")),
                    "graph reason help missing export: {reason_help}"
                );
                #[cfg(feature = "ontology")]
                {
                    let onto = graph.find_subcommand("ontology").unwrap();
                    assert!(onto.find_subcommand("classify").is_none());
                    assert!(onto.find_subcommand("dl-query").is_none());
                }
                for (term, expected) in [
                    ("reason export", "reason export    Use sparkles graph reason export."),
                    ("infer export", "infer export    Use sparkles graph reason export."),
                    (
                        "ontology classify",
                        "ontology classify    Use sparkles graph reason classify.",
                    ),
                    (
                        "ontology dl-query",
                        "ontology dl-query    Use sparkles graph reason dl-query.",
                    ),
                ] {
                    assert!(
                        surface::search(term).any(|line| line == expected),
                        "missing search hint for {term:?}: expected {expected:?}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
}
