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
    "annotate", "collapse", "diff", "expand", "explain", "export", "filter", "measure", "merge",
    "mirror", "query", "remove", "rename", "repair", "report", "template", "unmerge", "verify",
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
    /// Validate an ontology against an OWL 2 profile (EL, QL, RL, DL or all); exits with
    /// status 1 when the ontology is outside the profile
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

                let (_, cmd) = parse_robot(&[
                    "sparkles",
                    "robot",
                    "reason",
                    "-r",
                    "ELK",
                    "-i",
                    input.to_str().unwrap(),
                    "merge",
                    "-o",
                    "out.ofn",
                ])
                .unwrap();

                let err = execute(cmd, StoreOptions::default()).unwrap_err();
                let msg = err.to_string();
                assert!(
                    msg.contains("unsupported ROBOT command \"merge\""),
                    "unexpected error: {msg}"
                );
                for name in SUPPORTED_COMMANDS {
                    assert!(msg.contains(name), "missing {name} in: {msg}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
