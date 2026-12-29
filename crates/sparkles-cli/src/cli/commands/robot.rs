//! `sparkles robot`: ROBOT 1.9.11-compatible CLI front door backed directly by
//! Sparkles' in-memory ontology transformation chain (`ontology_chain.rs`).

use super::ontology_chain::{
    self, ConvertArgs, ExtractArgs, MaterializeArgs, ReasonArgs, ReduceArgs, RelaxArgs, Step,
    ValidateProfileArgs,
};
use anyhow::Result;
use clap::Subcommand;
use sparkles::store::StoreOptions;

/// Supported `sparkles robot` subcommands, in alphabetical order.
pub(crate) const SUPPORTED_COMMANDS: &[&str] = &[
    "convert",
    "extract",
    "materialize",
    "reason",
    "reduce",
    "relax",
    "validate-profile",
];

/// Real ROBOT 1.9.11 subcommands that Sparkles does not implement under `sparkles robot` yet.
pub(crate) const UNSUPPORTED_COMMANDS: &[&str] = &[
    "annotate",
    "collapse",
    "diff",
    "expand",
    "explain",
    "export",
    "export-prefixes",
    "filter",
    "measure",
    "merge",
    "mirror",
    "python",
    "query",
    "remove",
    "rename",
    "repair",
    "report",
    "template",
    "unmerge",
    "verify",
];

/// Whether `word` begins another ROBOT command in a chain.
pub(crate) fn is_chain_command(word: &str) -> bool {
    SUPPORTED_COMMANDS.contains(&word) || UNSUPPORTED_COMMANDS.contains(&word)
}

/// Clear diagnostic for an unsupported or unrecognized `sparkles robot` subcommand.
pub(crate) fn unsupported_command_message(sub: &str) -> String {
    let supported = SUPPORTED_COMMANDS.join(", ");
    if UNSUPPORTED_COMMANDS.contains(&sub) {
        format!(
            "unsupported ROBOT command {sub:?}. Supported sparkles robot commands: {supported}."
        )
    } else {
        format!("unknown ROBOT command {sub:?}. Supported sparkles robot commands: {supported}.")
    }
}

/// Clear diagnostic when `sparkles robot` is invoked without a subcommand.
pub(crate) fn missing_command_message() -> String {
    let supported = SUPPORTED_COMMANDS.join(", ");
    format!(
        "incomplete command \"robot\". Supported sparkles robot commands: {supported}.\nRun sparkles robot --help."
    )
}

#[derive(Subcommand, Debug, Clone)]
pub enum RobotCmd {
    /// Convert an ontology between OWL 2 and OBO syntaxes (.ofn, .owl, .ttl, .nt, .owx,
    /// .omn, .obo, .json, optionally .gz); other ROBOT commands can follow in one chain
    Convert(ConvertArgs),
    /// Extract a syntactic locality module (BOT, TOP or STAR) for --term and --term-file
    /// seeds; other ROBOT commands can follow in one chain
    Extract(ExtractArgs),
    /// Assert direct superclasses of the form ObjectSomeValuesFrom(p C) for the
    /// properties of --term and --term-file; other ROBOT commands can follow in one chain
    Materialize(MaterializeArgs),
    /// Assert inferred axioms using OWL 2 EL (ELK) or Horn rules; other ROBOT commands
    /// can follow in one chain. Exits with status 1 when inconsistent or unsatisfiable
    Reason(Box<ReasonArgs>),
    /// Remove subclass axioms entailed by other subclass axioms; other ROBOT commands
    /// can follow in one chain
    Reduce(ReduceArgs),
    /// Relax equivalence axioms into subclass axioms for their existentials and named
    /// conjuncts; other ROBOT commands can follow in one chain
    Relax(RelaxArgs),
    /// Validate an ontology against an OWL 2 profile (EL, QL, RL, DL or all); writes the
    /// validation report to --output when given, and exits with status 1 when the ontology
    /// is outside the profile
    ValidateProfile(ValidateProfileArgs),
}

impl RobotCmd {
    fn into_step(self) -> Step {
        match self {
            RobotCmd::Convert(a) => Step::Convert(a),
            RobotCmd::Extract(a) => Step::Extract(a),
            RobotCmd::Materialize(a) => Step::Materialize(a),
            RobotCmd::Reason(a) => Step::Reason(a),
            RobotCmd::Reduce(a) => Step::Reduce(a),
            RobotCmd::Relax(a) => Step::Relax(a),
            RobotCmd::ValidateProfile(a) => Step::ValidateProfile(a),
        }
    }
}

/// Run a `sparkles robot` command or in-memory ROBOT pipeline.
pub fn run(cmd: RobotCmd, opts: StoreOptions) -> Result<()> {
    ontology_chain::run_robot(cmd.into_step(), opts)
}

/// Execute a `sparkles robot` command without calling `std::process::exit`, returning
/// `Ok(false)` when a profile validation step fails.
#[cfg(test)]
pub(crate) fn execute(cmd: RobotCmd, opts: StoreOptions) -> Result<bool> {
    ontology_chain::execute_robot(cmd.into_step(), opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::style::ColorChoice;
    use clap::FromArgMatches;
    use sparkles::owl::{self, Axiom, Class, ObjectProperty};
    use std::ffi::OsString;

    fn parse_robot(args: &[&str]) -> Result<(ColorChoice, RobotCmd)> {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (_, mut matches, _guard) = crate::cli::parse(argv)?;
        let cli = crate::Cli::from_arg_matches_mut(&mut matches)?;
        let color = cli.color;
        let crate::Cmd::Robot { cmd } = cli.cmd else {
            panic!("expected Cmd::Robot");
        };
        Ok((color, cmd))
    }

    const SAMPLE_ONTOLOGY: &str = "\
Prefix(:=<http://example.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)

Ontology(<http://example.org/bio>
  Declaration(Class(:Organ))
  Declaration(Class(:Cell))
  Declaration(Class(:Heart))
  Declaration(Class(:CardiacCell))
  Declaration(Class(:HeartPart))
  Declaration(Class(:Leaf))
  Declaration(Class(:PlantPart))
  Declaration(ObjectProperty(:partOf))
  AnnotationAssertion(rdfs:label :Heart \"heart\")
  AnnotationAssertion(rdfs:label :Leaf \"leaf\")
  SubClassOf(:Heart :Organ)
  SubClassOf(:CardiacCell :Cell)
  SubClassOf(:CardiacCell ObjectSomeValuesFrom(:partOf :Heart))
  EquivalentClasses(:HeartPart ObjectIntersectionOf(:Cell ObjectSomeValuesFrom(:partOf :Heart)))
  SubClassOf(:CardiacCell :Organ)
  SubClassOf(:Leaf :PlantPart)
)
";

    #[test]
    fn end_to_end_chained_reason_relax_reduce_pipeline() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let input = dir.path().join("in.ofn");
                let output = dir.path().join("out.ofn");
                std::fs::write(&input, SAMPLE_ONTOLOGY).unwrap();

                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "reason",
                    "--reasoner",
                    "ELK",
                    "--input",
                    input.to_str().unwrap(),
                    "relax",
                    "reduce",
                    "--output",
                    output.to_str().unwrap(),
                ])
                .unwrap();

                let ok = execute(cmd, StoreOptions::default()).unwrap();
                assert!(ok);
                assert!(output.is_file(), "expected output file to be written");

                let text = std::fs::read_to_string(&output).unwrap();
                let parsed = owl::ofn_read::parse(&text).unwrap();

                // Reason inferred CardiacCell SubClassOf HeartPart; relax emitted
                // HeartPart SubClassOf Cell and HeartPart SubClassOf (partOf some Heart);
                // reduce removed the redundant CardiacCell SubClassOf Cell axiom while
                // keeping CardiacCell SubClassOf HeartPart.
                let cardiac_cell = Class::new("http://example.org/CardiacCell");
                let heart_part = Class::new("http://example.org/HeartPart");
                let cell = Class::new("http://example.org/Cell");
                let heart = Class::new("http://example.org/Heart");
                let part_of = ObjectProperty::new("http://example.org/partOf");

                assert!(
                    parsed.axioms.contains(&Axiom::sub_class_of(
                        cardiac_cell.clone(),
                        heart_part.clone()
                    )),
                    "missing inferred subclass axiom in:\n{text}"
                );
                assert!(
                    parsed.axioms.contains(&Axiom::sub_class_of(
                        heart_part.clone(),
                        owl::ClassExpression::ObjectSomeValuesFrom(
                            part_of.into(),
                            Box::new(heart.into()),
                        ),
                    )),
                    "missing relaxed existential axiom in:\n{text}"
                );
                assert!(
                    !parsed
                        .axioms
                        .contains(&Axiom::sub_class_of(cardiac_cell, cell)),
                    "redundant subclass axiom should have been removed by reduce:\n{text}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn end_to_end_convert_between_syntaxes_and_explicit_format() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let input = dir.path().join("in.ofn");
                let out_owl = dir.path().join("out.owl");
                let out_custom = dir.path().join("out.txt");
                std::fs::write(&input, SAMPLE_ONTOLOGY).unwrap();

                // Extension-inferred conversion (.ofn -> .owl RDF/XML)
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "convert",
                    "-i",
                    input.to_str().unwrap(),
                    "-o",
                    out_owl.to_str().unwrap(),
                ])
                .unwrap();
                assert!(execute(cmd, StoreOptions::default()).unwrap());
                let rdf_xml = std::fs::read_to_string(&out_owl).unwrap();
                assert!(rdf_xml.contains("rdf:RDF"), "{rdf_xml}");

                // Explicit --format override to functional syntax with arbitrary extension
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "convert",
                    "-i",
                    out_owl.to_str().unwrap(),
                    "-f",
                    "ofn",
                    "-o",
                    out_custom.to_str().unwrap(),
                ])
                .unwrap();
                assert!(execute(cmd, StoreOptions::default()).unwrap());
                let ofn = std::fs::read_to_string(&out_custom).unwrap();
                let reparsed = owl::ofn_read::parse(&ofn).unwrap();
                assert!(
                    reparsed.axioms.contains(&Axiom::sub_class_of(
                        Class::new("http://example.org/Heart"),
                        Class::new("http://example.org/Organ"),
                    )),
                    "{ofn}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn end_to_end_extract_locality_module_and_chain_to_reason() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let input = dir.path().join("in.ofn");
                let terms = dir.path().join("terms.txt");
                let output = dir.path().join("module.ofn");
                std::fs::write(&input, SAMPLE_ONTOLOGY).unwrap();
                std::fs::write(&terms, "# seed terms\nhttp://example.org/Heart # organ\n").unwrap();

                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "extract",
                    "-i",
                    input.to_str().unwrap(),
                    "--method",
                    "BOT",
                    "--term-file",
                    terms.to_str().unwrap(),
                    "reason",
                    "-r",
                    "ELK",
                    "-o",
                    output.to_str().unwrap(),
                ])
                .unwrap();

                assert!(execute(cmd, StoreOptions::default()).unwrap());
                let text = std::fs::read_to_string(&output).unwrap();
                let parsed = owl::ofn_read::parse(&text).unwrap();

                // Heart -> Organ and Heart's label are kept; unrelated Leaf -> PlantPart is excluded.
                assert!(
                    parsed.axioms.contains(&Axiom::sub_class_of(
                        Class::new("http://example.org/Heart"),
                        Class::new("http://example.org/Organ"),
                    )),
                    "expected Heart SubClassOf Organ in module:\n{text}"
                );
                assert!(
                    !parsed.axioms.contains(&Axiom::sub_class_of(
                        Class::new("http://example.org/Leaf"),
                        Class::new("http://example.org/PlantPart"),
                    )),
                    "unrelated Leaf axiom should be excluded from BOT module:\n{text}"
                );
                assert!(
                    text.contains("\"heart\""),
                    "expected Heart annotation:\n{text}"
                );
                assert!(
                    !text.contains("\"leaf\""),
                    "unexpected Leaf annotation:\n{text}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn end_to_end_validate_profile_and_color_flag() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let input = dir.path().join("in.ofn");
                std::fs::write(&input, SAMPLE_ONTOLOGY).unwrap();

                let (color, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "--color",
                    "never",
                    "validate-profile",
                    "-i",
                    input.to_str().unwrap(),
                    "--profile",
                    "EL",
                ])
                .unwrap();
                assert_eq!(color, ColorChoice::Never);
                assert!(execute(cmd, StoreOptions::default()).unwrap());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn unsupported_robot_command_in_chain_fails_with_clear_message() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let input = dir.path().join("in.ofn");
                std::fs::write(&input, SAMPLE_ONTOLOGY).unwrap();

                for unsupported in ["merge", "export-prefixes", "python"] {
                    let (_, cmd) = parse_robot(&[
                        "sparkles",
                        "robot",
                        "reason",
                        "-r",
                        "ELK",
                        "-i",
                        input.to_str().unwrap(),
                        unsupported,
                        "-o",
                        "out.ofn",
                    ])
                    .unwrap();

                    let err = execute(cmd, StoreOptions::default())
                        .unwrap_err()
                        .downcast::<clap::Error>()
                        .expect("unsupported chained command should be a clap::Error");
                    assert_eq!(err.kind(), clap::error::ErrorKind::InvalidSubcommand);
                    let msg = err.to_string();
                    assert!(
                        msg.contains(&format!("unsupported ROBOT command \"{unsupported}\"")),
                        "unexpected error: {msg}"
                    );
                    for name in SUPPORTED_COMMANDS {
                        assert!(msg.contains(name), "missing {name} in: {msg}");
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    const NON_EL_ONTOLOGY: &str = "\
Prefix(:=<http://example.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)

Ontology(<http://example.org/non-el>
  Declaration(Class(:A))
  Declaration(Class(:B))
  Declaration(Class(:C))
  SubClassOf(:A ObjectUnionOf(:B :C))
)
";

    #[test]
    fn extract_rejects_entirely_unmatched_seed_set_and_allows_mixed_seed_set() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let input = dir.path().join("in.ofn");
                let failed_out = dir.path().join("should-not-exist.ofn");
                let mixed_out = dir.path().join("mixed.ofn");
                std::fs::write(&input, SAMPLE_ONTOLOGY).unwrap();

                // Entirely unmatched seed set must fail cleanly without creating output.
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "extract",
                    "-i",
                    input.to_str().unwrap(),
                    "--method",
                    "BOT",
                    "--term",
                    "http://example.org/DoesNotExist",
                    "-o",
                    failed_out.to_str().unwrap(),
                ])
                .unwrap();

                let err = execute(cmd, StoreOptions::default()).unwrap_err();
                let msg = err.to_string();
                assert!(
                    msg.contains("EXTRACT TERMS ERROR")
                        && msg.contains("http://example.org/DoesNotExist"),
                    "unexpected error: {msg}"
                );
                assert!(
                    !failed_out.exists(),
                    "output file must not be written when extract matches zero seeds"
                );

                // Mixed seed set (>= 1 matched seed + 1 unmatched seed) succeeds and extracts
                // the matched entity's module.
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "extract",
                    "-i",
                    input.to_str().unwrap(),
                    "--method",
                    "BOT",
                    "--term",
                    "http://example.org/Heart",
                    "--term",
                    "http://example.org/DoesNotExist",
                    "-o",
                    mixed_out.to_str().unwrap(),
                ])
                .unwrap();

                assert!(execute(cmd, StoreOptions::default()).unwrap());
                assert!(mixed_out.is_file(), "expected mixed-seed output file");
                let text = std::fs::read_to_string(&mixed_out).unwrap();
                let parsed = owl::ofn_read::parse(&text).unwrap();
                assert!(
                    parsed.axioms.contains(&Axiom::sub_class_of(
                        Class::new("http://example.org/Heart"),
                        Class::new("http://example.org/Organ"),
                    )),
                    "expected matched seed axiom in:\n{text}"
                );
                assert!(
                    !parsed.axioms.contains(&Axiom::sub_class_of(
                        Class::new("http://example.org/Leaf"),
                        Class::new("http://example.org/PlantPart"),
                    )),
                    "unrelated axiom should be excluded:\n{text}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn validate_profile_writes_report_to_output_for_conforming_and_failing_runs() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let el_input = dir.path().join("el.ofn");
                let non_el_input = dir.path().join("non-el.ofn");
                std::fs::write(&el_input, SAMPLE_ONTOLOGY).unwrap();
                std::fs::write(&non_el_input, NON_EL_ONTOLOGY).unwrap();

                // Conforming run -> text report written to .txt, Ok(true) (exit 0).
                let ok_txt = dir.path().join("ok-report.txt");
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "validate-profile",
                    "-i",
                    el_input.to_str().unwrap(),
                    "--profile",
                    "EL",
                    "-o",
                    ok_txt.to_str().unwrap(),
                ])
                .unwrap();
                assert!(execute(cmd, StoreOptions::default()).unwrap());
                let txt = std::fs::read_to_string(&ok_txt).unwrap();
                assert!(txt.contains("conforms"), "expected text report:\n{txt}");
                assert!(
                    !txt.contains("SubClassOf(") && !txt.contains("Ontology("),
                    "report file must not contain ontology axioms:\n{txt}"
                );

                // Conforming run -> JSON report written to .json, Ok(true) (exit 0).
                let ok_json = dir.path().join("ok-report.json");
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "validate-profile",
                    "-i",
                    el_input.to_str().unwrap(),
                    "--profile",
                    "EL",
                    "--format",
                    "json",
                    "-o",
                    ok_json.to_str().unwrap(),
                ])
                .unwrap();
                assert!(execute(cmd, StoreOptions::default()).unwrap());
                let json_text = std::fs::read_to_string(&ok_json).unwrap();
                let parsed: serde_json::Value =
                    serde_json::from_str(&json_text).expect("expected valid JSON report");
                assert_eq!(parsed["conforms"], serde_json::Value::Bool(true));
                assert_eq!(parsed["reports"][0]["profile"], "el");
                assert!(
                    !json_text.contains("\"nodes\"") && !json_text.contains("\"edges\""),
                    "report must not be an OBO Graphs JSON ontology: {json_text}"
                );

                // Failing run -> text report written to .txt BEFORE returning Ok(false) (exit 1).
                let fail_txt = dir.path().join("fail-report.txt");
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "validate-profile",
                    "-i",
                    non_el_input.to_str().unwrap(),
                    "--profile",
                    "EL",
                    "-o",
                    fail_txt.to_str().unwrap(),
                ])
                .unwrap();
                assert!(
                    !execute(cmd, StoreOptions::default()).unwrap(),
                    "non-conforming profile must return Ok(false) -> exit status 1"
                );
                let txt = std::fs::read_to_string(&fail_txt).unwrap();
                assert!(
                    txt.contains("violations"),
                    "expected violation report in:\n{txt}"
                );
                assert!(
                    !txt.contains("Ontology(<http://example.org/non-el>"),
                    "report file must not contain serialized ontology document:\n{txt}"
                );

                // Failing run -> JSON report inferred from .json path BEFORE returning Ok(false) (exit 1).
                let fail_json = dir.path().join("fail-report.json");
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "validate-profile",
                    "-i",
                    non_el_input.to_str().unwrap(),
                    "--profile",
                    "EL",
                    "-o",
                    fail_json.to_str().unwrap(),
                ])
                .unwrap();
                assert!(
                    !execute(cmd, StoreOptions::default()).unwrap(),
                    "non-conforming profile must return Ok(false) -> exit status 1"
                );
                let json_text = std::fs::read_to_string(&fail_json).unwrap();
                let parsed: serde_json::Value =
                    serde_json::from_str(&json_text).expect("expected valid JSON report");
                assert_eq!(parsed["conforms"], serde_json::Value::Bool(false));
                assert!(
                    parsed["reports"][0]["violations"]
                        .as_array()
                        .is_some_and(|v| !v.is_empty()),
                    "expected violations in JSON report:\n{json_text}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn sanitizes_untrusted_esc_and_c1_controls_in_diagnostics() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let input = dir.path().join("in.ofn");
                let bad_terms = dir.path().join("terms.txt");
                std::fs::write(&input, SAMPLE_ONTOLOGY).unwrap();
                std::fs::write(&bad_terms, "bad\x1b[31m\u{009b}2Jterm\n").unwrap();

                let assert_clean = |text: &str| {
                    assert!(
                        !text
                            .chars()
                            .any(|c| c == '\x1b' || ('\u{0080}'..='\u{009f}').contains(&c)),
                        "untrusted raw ESC/C1 control leaked in: {text:?}"
                    );
                };

                // Untrusted --format value on convert
                let fmt_err = ontology_chain::parse_output_format("bad\x1b[31m\u{009b}2J")
                    .unwrap_err()
                    .to_string();
                assert_clean(&fmt_err);
                assert!(fmt_err.contains("INVALID FORMAT ERROR"), "{fmt_err}");

                // Untrusted --method value on extract
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "extract",
                    "-i",
                    input.to_str().unwrap(),
                    "--method",
                    "BAD\x1b[31m\u{009b}2J",
                    "--term",
                    "http://example.org/Heart",
                ])
                .unwrap();
                let method_err = execute(cmd, StoreOptions::default())
                    .unwrap_err()
                    .to_string();
                assert_clean(&method_err);
                assert!(method_err.contains("INVALID METHOD ERROR"), "{method_err}");

                // Untrusted term-file warning and unknown-seed warning formatters
                let warn_line = ontology_chain::format_extract_warning(
                    "bad\x1b[31m\u{009b}2J is not a valid IRI.",
                );
                assert_clean(&warn_line);
                let unknown_line = ontology_chain::format_unknown_seed_warning(
                    "http://example.org/\x1b[31m\u{009b}2J",
                );
                assert_clean(&unknown_line);

                // Term file containing ESC/C1 controls fails cleanly when no valid seed remains
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "extract",
                    "-i",
                    input.to_str().unwrap(),
                    "--term-file",
                    bad_terms.to_str().unwrap(),
                ])
                .unwrap();
                let term_err = execute(cmd, StoreOptions::default())
                    .unwrap_err()
                    .to_string();
                assert_clean(&term_err);

                // Untrusted --profile value on validate-profile
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "validate-profile",
                    "-i",
                    input.to_str().unwrap(),
                    "--profile",
                    "BAD\x1b[31m\u{009b}2J",
                ])
                .unwrap();
                let profile_err = execute(cmd, StoreOptions::default()).unwrap_err();
                assert_clean(&profile_err.to_string());
                assert_clean(&format!("{profile_err:#}"));
                assert!(
                    profile_err.to_string().contains("unknown profile"),
                    "{profile_err}"
                );

                // Untrusted output path on validate-profile report write failure
                let bad_report = dir
                    .path()
                    .join("missing\x1b[31m\u{009b}2Jdir")
                    .join("report\x1b[31m\u{009b}2J.txt");
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "validate-profile",
                    "-i",
                    input.to_str().unwrap(),
                    "-o",
                    bad_report.to_str().unwrap(),
                ])
                .unwrap();
                let report_err = execute(cmd, StoreOptions::default()).unwrap_err();
                assert_clean(&report_err.to_string());
                assert_clean(&format!("{report_err:#}"));
                assert!(
                    report_err
                        .to_string()
                        .contains("cannot write validation report"),
                    "{report_err}"
                );

                // Untrusted --equivalent-classes-allowed value on reason
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "reason",
                    "-i",
                    input.to_str().unwrap(),
                    "--equivalent-classes-allowed",
                    "BAD\x1b[31m\u{009b}2J",
                ])
                .unwrap();
                let eq_err = execute(cmd, StoreOptions::default()).unwrap_err();
                assert_clean(&eq_err.to_string());
                assert_clean(&format!("{eq_err:#}"));
                assert!(
                    eq_err
                        .to_string()
                        .contains("EQUIVALENT CLASSES OPTION ERROR"),
                    "{eq_err}"
                );

                // Untrusted --axiom-generators value on reason
                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "reason",
                    "-i",
                    input.to_str().unwrap(),
                    "--axiom-generators",
                    "BAD\x1b[31m\u{009b}2J",
                ])
                .unwrap();
                let gen_err = execute(cmd, StoreOptions::default()).unwrap_err();
                assert_clean(&gen_err.to_string());
                assert_clean(&format!("{gen_err:#}"));
                assert!(
                    gen_err.to_string().contains("UNKNOWN AXIOM GENERATOR"),
                    "{gen_err}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn chained_clap_parsing_obeys_color_policy() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let (never_choice, cmd_never) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "reason",
                    "-i",
                    "in.ofn",
                    "reduce",
                    "--threads",
                    "invalid",
                    "--color",
                    "never",
                ])
                .unwrap();
                assert_eq!(never_choice, ColorChoice::Never);
                let RobotCmd::Reason(r_never) = cmd_never else {
                    panic!("expected RobotCmd::Reason");
                };
                let never_err = ontology_chain::parse_robot_chain_with_color(
                    r_never.io.rest.clone(),
                    clap::ColorChoice::Never,
                )
                .unwrap_err()
                .downcast::<clap::Error>()
                .expect("expected clap::Error");
                let never_rendered = never_err.render().ansi().to_string();
                assert!(
                    !never_rendered.contains('\x1b'),
                    "--color never leaked ANSI in chained Clap error: {never_rendered:?}"
                );

                let (always_choice, cmd_always) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "reason",
                    "-i",
                    "in.ofn",
                    "reduce",
                    "--threads",
                    "invalid",
                    "--color",
                    "always",
                ])
                .unwrap();
                assert_eq!(always_choice, ColorChoice::Always);
                let RobotCmd::Reason(r_always) = cmd_always else {
                    panic!("expected RobotCmd::Reason");
                };
                let always_err = ontology_chain::parse_robot_chain_with_color(
                    r_always.io.rest,
                    clap::ColorChoice::Always,
                )
                .unwrap_err()
                .downcast::<clap::Error>()
                .expect("expected clap::Error");
                let always_rendered = always_err.render().ansi().to_string();
                assert!(
                    always_rendered.contains('\x1b'),
                    "--color always should include ANSI in chained Clap error: {always_rendered:?}"
                );

                // `Next` (`sparkles graph ontology`) chained Clap parser obeys color policy too.
                let next_never = ontology_chain::parse_ontology_next_with_color(
                    vec!["reduce".into(), "--threads".into(), "invalid".into()],
                    clap::ColorChoice::Never,
                )
                .unwrap_err();
                assert!(!next_never.render().ansi().to_string().contains('\x1b'));
                let next_always = ontology_chain::parse_ontology_next_with_color(
                    vec!["reduce".into(), "--threads".into(), "invalid".into()],
                    clap::ColorChoice::Always,
                )
                .unwrap_err();
                assert!(next_always.render().ansi().to_string().contains('\x1b'));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn malformed_chained_inputs_return_usage_error_exit_status_2() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                for args in [
                    &[
                        "sparkles",
                        "robot",
                        "reason",
                        "-i",
                        "in.ofn",
                        "reduce",
                        "-i",
                        "other.ofn",
                    ][..],
                    &[
                        "sparkles", "robot", "reason", "-i", "in.ofn", "reduce", "--loc", "db",
                    ][..],
                    &[
                        "sparkles",
                        "robot",
                        "reason",
                        "-i",
                        "in.ofn",
                        "reduce",
                        "--server",
                        "http://localhost:3030",
                        "--dataset",
                        "bio",
                    ][..],
                ] {
                    let (_, cmd) = parse_robot(args).unwrap();
                    let err = execute(cmd, StoreOptions::default())
                        .unwrap_err()
                        .downcast::<clap::Error>()
                        .unwrap_or_else(|e| panic!("expected clap::Error for {args:?}: {e:#}"));
                    assert_eq!(
                        err.kind(),
                        clap::error::ErrorKind::ArgumentConflict,
                        "{args:?}"
                    );
                    assert_eq!(err.exit_code(), 2, "{args:?}");
                    assert!(
                        err.to_string().contains("CHAINED INPUT ERROR"),
                        "unexpected error for {args:?}: {err}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
