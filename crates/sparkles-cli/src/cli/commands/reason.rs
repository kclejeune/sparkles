//! Route `sparkles reason` to the existing commands before opening any target.

#[cfg(feature = "ontology")]
use super::ontology::{self, OntologyCmd};
use super::{
    infer::{InferArgs, InferCommandArgs, InferExportArgs},
    query::QueryArgs,
};
use crate::cli::Cmd;
use clap::{ArgMatches, Command, Subcommand, error::ErrorKind};
use sparkles_reasoner::ProfileRequest;
#[cfg(feature = "ontology")]
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum ReasonCmd {
    /// Materialize rules locally (auto by default), classify EL or DL, or check QL
    #[command(defer(run_options))]
    Run {
        #[command(flatten)]
        args: Box<InferArgs>,
        #[cfg(feature = "ontology")]
        #[command(flatten)]
        owl: OwlOptions,
    },
    /// Classify an ontology with the tiered classifier or only the EL rules
    #[cfg(feature = "ontology")]
    Classify {
        #[arg(long, default_value = "auto", value_parser = ["auto", "el", "dl", "owl-el", "owl-dl"], conflicts_with = "el_only")]
        profile: String,
        /// An ontology file in place of positional FILE
        #[arg(long = "file", value_name = "FILE", conflicts_with_all = ["file", "loc"])]
        file_option: Option<PathBuf>,
        #[command(flatten)]
        args: Box<ontology::ClassifyArgs>,
    },
    /// Run SPARQL with query-time reasoning
    #[command(defer(query_options))]
    Query(Box<QueryArgs>),
    /// Query an OWL class expression
    #[cfg(feature = "ontology")]
    DlQuery(Box<ontology::DlQueryArgs>),
    /// Explain an entailment or find missing facts
    #[command(defer(infer_options))]
    Explain(Box<InferArgs>),
    /// Show the most recent materialization and its freshness
    #[command(defer(infer_options))]
    Status(Box<InferArgs>),
    /// Check consistency without materializing. Exit 1 for findings, 2 if incomplete
    #[command(defer(infer_options))]
    Diagnostics(Box<InferArgs>),
    /// Compare entailments without writing to the database
    #[command(defer(infer_options))]
    Diff {
        /// Two states such as main..feature
        #[arg(
            value_name = "FROM..TO",
            required_unless_present = "diff",
            conflicts_with = "diff"
        )]
        range: Option<String>,
        #[command(flatten)]
        args: Box<InferArgs>,
    },
    /// Remove materialized inferences
    #[command(defer(infer_options))]
    Clear(Box<InferArgs>),
    /// Compute derived counts or stream derived N-Triples without writing to the database
    Export(Box<InferExportArgs>),
}

#[cfg(feature = "ontology")]
#[derive(clap::Args)]
pub struct OwlOptions {
    /// Ontology file for EL, DL or QL
    #[arg(conflicts_with = "loc")]
    file: Option<PathBuf>,
    /// An ontology file in place of positional FILE
    #[arg(long = "file", value_name = "FILE", conflicts_with_all = ["file", "loc"])]
    file_option: Option<PathBuf>,
    /// Ontology server for EL, DL or QL
    #[arg(long)]
    server: Option<String>,
    /// Dataset on --server
    #[arg(long, requires = "server")]
    dataset: Option<String>,
    /// Allow plain HTTP to a server other than localhost
    #[arg(long)]
    insecure_http: bool,
    /// Validate IRIs in functional-style and OWL/XML files
    #[arg(long, env = "SPARKLES_IRI_MODE", default_value_t)]
    iri_mode: sparkles::owl::IriMode,
    /// Read the ontology in lenient or strict mode
    #[arg(long, default_value = "lenient")]
    mode: String,
    /// Skip owl:imports in the dataset
    #[arg(long)]
    no_imports: bool,
    /// Classify or check only the terminology
    #[arg(long)]
    no_assertions: bool,
    /// Require complete classification
    #[arg(long)]
    strict: bool,
    /// Allow partial classification with text or JSON output
    #[arg(long)]
    partial: bool,
    /// Write the ontology after classification of FILE (repeatable)
    #[arg(short = 'o', long)]
    output: Vec<PathBuf>,
}

fn profile(value: &str) -> Result<String, String> {
    let value = value.trim();
    match value.to_ascii_lowercase().as_str() {
        "el" | "owl-el" => Ok("owl-el".into()),
        "dl" | "owl-dl" => Ok("owl-dl".into()),
        "rl" => Ok("owl-rl".into()),
        _ => value
            .parse::<ProfileRequest>()
            .map(|p| p.persisted_name())
            .map_err(|e| e.to_string()),
    }
}

fn query_options(cmd: Command) -> Command {
    cmd.mut_arg("reasoning", |a| {
        a.value_parser(["auto", "demand", "materialized", "rdfs"])
            .help("Use automatic or demand reasoning, stored inferences, or local RDFS on read")
    })
    .mut_arg("profile", |a| {
        a.value_parser(profile)
            .help("auto, rdfs, rdfs-simple, owl-ql (ql) or owl-rl (rl)")
    })
}

fn run_options(cmd: Command) -> Command {
    let cmd = cmd.mut_arg("profile", |a| {
        a.default_value("auto").value_parser(profile)
            .conflicts_with("rules")
            .help("auto, rdfs-simple, rdfs, owl-rl (rl), shacl-af, owl-el (el), owl-dl (dl) or owl-ql (ql)")
        })
        .mut_arg("rules", |a| a.help("Jena or Datalog rule file"))
        .mut_arg("check", |a| a.help("Check consistency after materializing. Exit 1 for findings, 2 if incomplete"))
        .mut_arg("threads", |a| a.help("Worker threads for materialization or classification"))
        .mut_arg("timeout", |a| a.help("Time limit in seconds for diagnostics or classification"))
        .mut_arg("export", |a| a.visible_alias(None));
    #[cfg(feature = "ontology")]
    let cmd = cmd
        .mut_arg("loc", |a| a.required(false))
        .mut_arg("graphs", |a| {
            a.requires(clap::builder::Resettable::Reset)
                .help("Graph for classification, QL or --check (repeatable)")
        })
        .mut_arg("format", |a| {
            a.default_value("")
                .hide_default_value(true)
                .help("Classification defaults to ofn, checks to text. Both support json")
        });
    infer_options(cmd)
}

// Reuse infer's parsers and defaults. Exclude switches for other actions, in
// particular any that could turn a read-only command into a materialization.
fn infer_options(cmd: Command) -> Command {
    let name = cmd.get_name().to_owned();
    let cmd = match name.as_str() {
        "diff" => cmd.mut_arg("profile", |a| a.conflicts_with("rules")),
        "explain" => cmd.group(
            clap::ArgGroup::new("question")
                .args(["why", "why_not"])
                .required(true),
        ),
        _ => cmd,
    };
    cmd.mut_args(|a| {
        let id = a.get_id().as_str();
        if matches!(id, "server" | "dataset" | "insecure-http" | "yes") {
            return a;
        }
        if id == "loc" {
            return a.help("Local database directory");
        }
        if a.is_global_set() || id == "help" {
            return a;
        }
        let allowed = match id {
            "status" | "clear" | "query_default" | "query_only" | "count_only" | "export" => false,
            "why" | "why_not" | "max_missing" | "max_hypotheses" | "source" | "max_trees"
            | "max_depth" | "raw" => name == "explain",
            "range" | "diff" => name == "diff",
            "format" => name != "clear",
            "timeout" => !matches!(name.as_str(), "clear" | "status"),
            "profile" => matches!(name.as_str(), "run" | "diff" | "explain"),
            "rules"
            | "vocab"
            | "geo_default_geometry"
            | "data_graphs"
            | "ontology_graphs"
            | "imports"
            | "location_mapping"
            | "threads"
            | "max_inferred" => matches!(name.as_str(), "run" | "diff"),
            "justify" | "max_checks" | "checks" | "limit" | "no_inferences" | "graphs"
            | "closure" => matches!(name.as_str(), "run" | "diagnostics"),
            _ => name == "run",
        };
        if !allowed {
            return a.hide(true).group("unsupported");
        }
        match (name.as_str(), id) {
            ("run", _) => a,
            ("diagnostics", "format") => a.help("text, json or turtle"),
            ("diagnostics", _) => a.requires(clap::builder::Resettable::Reset),
            (_, "format") => a.help("text or json"),
            (_, "profile") => a
                .value_parser(profile)
                .help("Reasoning profile for the analysis"),
            (_, "rules") => a.help("Jena or Datalog rule file"),
            _ => a,
        }
    })
}

fn conflict(message: impl Into<String>) -> clap::Error {
    clap::Error::raw(ErrorKind::ArgumentConflict, message.into())
}

/// Check explicitly supplied flags before clap consumes their source information.
pub fn validate(reason: &ArgMatches) -> clap::error::Result<()> {
    let Some((name, args)) = reason.subcommand() else {
        return Ok(());
    };
    if let Ok(Some(id)) = args.try_get_one::<clap::Id>("unsupported") {
        return Err(conflict(format!(
            "--{} cannot be used with reason {name}",
            id.as_str().replace('_', "-")
        )));
    }
    if name != "run" {
        return Ok(());
    }
    let profile = args.get_one::<String>("profile").unwrap().as_str();
    let owl = matches!(profile, "owl-el" | "owl-dl" | "owl-ql");
    if owl && args.get_flag("dry_run") {
        return Err(conflict(
            "unsupported-preview: OWL classification has no dry run",
        ));
    }
    if owl && !cfg!(feature = "ontology") {
        return Err(conflict("built without the `ontology` feature"));
    }
    for id in args
        .ids()
        .filter(|id| args.value_source(id.as_str()) == Some(clap::parser::ValueSource::CommandLine))
    {
        let flag = id.as_str();
        let allowed = match flag {
            "file" | "file_option" | "server" | "dataset" | "insecure_http" | "iri_mode"
            | "mode" | "no_imports" | "no_assertions" => owl,
            "strict" | "partial" | "output" => owl && profile != "owl-ql",
            "threads" | "timeout" => profile != "owl-ql",
            "graphs" => owl || args.get_flag("check"),
            "check"
            | "full"
            | "max_checks"
            | "vocab"
            | "geo_default_geometry"
            | "data_graphs"
            | "ontology_graphs"
            | "imports"
            | "location_mapping"
            | "ont_policy"
            | "refresh_imports"
            | "max_inferred" => !owl,
            _ if flag.starts_with("outbound_")
                || flag.starts_with("service_bulk_")
                || flag == "service_parallel_max" =>
            {
                !owl
            }
            _ => true,
        };
        if !allowed {
            let option = match flag {
                "file" => "FILE".into(),
                "file_option" => "--file".into(),
                "graphs" => "--graph".into(),
                _ => format!("--{}", flag.replace('_', "-")),
            };
            return Err(conflict(format!(
                "{option} cannot be used with --profile {profile}"
            )));
        }
    }
    if !owl && !args.contains_id("loc") {
        return Err(clap::Error::raw(
            ErrorKind::MissingRequiredArgument,
            "materialization requires --loc",
        ));
    }
    Ok(())
}

impl ReasonCmd {
    pub fn route(self) -> clap::error::Result<Cmd> {
        let args = match self {
            Self::Run {
                mut args,
                #[cfg(feature = "ontology")]
                owl,
            } => {
                if args.run.format.is_empty() {
                    args.run.format =
                        if matches!(args.run.profile.as_deref(), Some("owl-el" | "owl-dl")) {
                            "ofn"
                        } else {
                            "text"
                        }
                        .into();
                }
                #[cfg(feature = "ontology")]
                if matches!(
                    args.run.profile.as_deref(),
                    Some("owl-el" | "owl-dl" | "owl-ql")
                ) {
                    return Ok(owl.route(args.run));
                }
                args
            }
            #[cfg(feature = "ontology")]
            Self::Classify {
                profile,
                file_option,
                mut args,
            } => {
                args.file = args.file.or(file_option);
                args.el_only |= matches!(profile.as_str(), "el" | "owl-el");
                return Ok(Cmd::Ontology {
                    cmd: OntologyCmd::Classify(*args),
                });
            }
            #[cfg(feature = "ontology")]
            Self::DlQuery(args) => {
                return Ok(Cmd::Ontology {
                    cmd: OntologyCmd::DlQuery(*args),
                });
            }
            Self::Query(args) => return query(*args).map(Cmd::Query),
            Self::Explain(args) => args,
            Self::Diff { range, mut args } => {
                args.diff = args.diff.or(range);
                args
            }
            Self::Status(mut args) => {
                args.status = true;
                args
            }
            Self::Clear(mut args) => {
                args.clear = true;
                args
            }
            Self::Diagnostics(mut args) => {
                args.run.check = true;
                args
            }
            Self::Export(args) => {
                return Ok(Cmd::Reason {
                    cmd: Self::Export(args),
                });
            }
        };
        Ok(Cmd::Infer(InferCommandArgs {
            cmd: None,
            args,
            remote: Default::default(),
        }))
    }
}

#[cfg(feature = "ontology")]
impl OwlOptions {
    fn route(self, run: super::infer::InferRunArgs) -> Cmd {
        let file = self.file.or(self.file_option);
        let at = ontology::Target {
            loc: run.loc,
            server: self.server,
            dataset: self.dataset,
            insecure_http: self.insecure_http,
        };
        let read = ontology::Read {
            graph: run.graphs,
            no_imports: self.no_imports,
            mode: self.mode,
            iri_mode: self.iri_mode,
        };
        let cmd = if run.profile.as_deref() == Some("owl-ql") {
            if run.format != "json" {
                eprintln!(
                    "OWL 2 QL runs at query time with `sparkles reason query --profile owl-ql`. Checking profile conformance without materializing."
                );
            }
            OntologyCmd::Check {
                file,
                at,
                read,
                profile: "ql".into(),
                inferences: false,
                no_assertions: self.no_assertions,
                max_violations: 1000,
                quiet: run.quiet,
                format: run.format,
                output: vec![],
                rest: vec![],
            }
        } else {
            OntologyCmd::Classify(ontology::ClassifyArgs {
                file,
                at,
                read,
                output: self.output,
                no_assertions: self.no_assertions,
                assertions: false,
                el_only: run.profile.as_deref() == Some("owl-el"),
                target: None,
                message: None,
                about: None,
                threads: run.threads.unwrap_or_default(),
                allow_unsatisfiable: false,
                timeout: run.timeout,
                partial: self.partial,
                strict: self.strict,
                expansion: "cautious".into(),
                quiet: run.quiet,
                format: run.format,
                rest: vec![],
            })
        };
        Cmd::Ontology { cmd }
    }
}

fn query(mut args: QueryArgs) -> clap::error::Result<QueryArgs> {
    let profile = args.profile.as_deref();
    if matches!(profile, Some("owl-el" | "owl-dl"))
        || profile.is_some_and(|p| p.starts_with("shacl-af"))
    {
        return Err(conflict(
            "reason query takes auto, rdfs, rdfs-simple, owl-rl or owl-ql",
        ));
    }
    match args.reasoning.as_deref() {
        Some("rdfs") => {
            if !matches!(profile, None | Some("rdfs"))
                || args.rules.is_some()
                || args.max_derived.is_some()
            {
                return Err(conflict(
                    "--reasoning rdfs takes only the rdfs profile and --rdfs or --rdfs-graph",
                ));
            }
            if args.server.is_some()
                || args.dataset.is_some()
                || (args.loc.is_none() && args.data.is_empty())
            {
                return Err(conflict("--reasoning rdfs requires local --loc or --data"));
            }
            args.profile = None;
            // The stored view preserves --rdfs and --rdfs-graph. Turning
            // reasoning off would also discard that schema.
            args.reasoning = Some("materialized".into());
            if args.rdfs.is_none() && args.rdfs_graph.is_none() {
                args.rdfs_graph = Some("default".into());
            }
        }
        Some("materialized")
            if profile.is_some() || args.rules.is_some() || args.max_derived.is_some() =>
        {
            return Err(conflict(
                "--profile, --rules and --max-derived need --reasoning demand or auto",
            ));
        }
        None if !args.live => {
            args.reasoning = Some(
                if profile.is_some() || args.rules.is_some() {
                    "demand"
                } else {
                    "auto"
                }
                .into(),
            );
        }
        _ => {}
    }
    if args.reasoning.as_deref() == Some("auto") && args.profile.is_none() && args.rules.is_none() {
        args.profile = Some("auto".into());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    fn parse(args: &[&str]) -> clap::error::Result<Cmd> {
        let cli = Cli::try_parse_from(
            ["sparkles", "reason"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let Cmd::Reason { cmd } = cli.cmd else {
            panic!("expected reason")
        };
        cmd.route()
    }

    #[test]
    fn profiles_preserve_rule_parameters() {
        for (input, expected) in [
            ("RL", "owl-rl"),
            ("owl", "owl-rl"),
            ("ql", "owl-ql"),
            ("EL", "owl-el"),
            ("dl", "owl-dl"),
            ("simple", "rdfs-simple"),
            ("shacl-af?max-rounds=3", "shacl-af?max-rounds=3"),
        ] {
            assert_eq!(profile(input).unwrap(), expected);
        }
        assert!(profile("invalid").is_err());
    }

    #[test]
    fn run_and_management_use_infer() {
        // Keep a single parsed command on the stack across the four routes.
        for args in [
            &["run", "--loc", "db", "--check"][..],
            &["diagnostics", "--loc", "db", "--checks", "a,b", "--justify"],
            &["diff", "--loc", "db", "--diff", "1..head"],
            &["explain", "--loc", "db", "--why-not", "triple"],
        ] {
            let Cmd::Infer(command) = parse(args).unwrap() else {
                panic!("expected infer for {args:?}")
            };
            let infer = &command.args;
            match args[0] {
                "run" => {
                    assert_eq!(infer.run.profile.as_deref(), Some("auto"));
                    assert!(infer.run.check);
                }
                "diagnostics" => {
                    assert!(infer.run.check && infer.run.justify);
                    assert!(infer.run.profile.is_none());
                    assert_eq!(infer.run.checks, ["a", "b"]);
                }
                "diff" => assert_eq!(infer.diff.as_deref(), Some("1..head")),
                "explain" => assert_eq!(infer.why_not.as_deref(), Some("triple")),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn query_selects_mode_and_profile() {
        for (args, mode, profile) in [
            (&[][..], "auto", Some("auto")),
            (&["--profile", "ql"], "demand", Some("owl-ql")),
            (
                &["--profile", "rl", "--reasoning", "auto"],
                "auto",
                Some("owl-rl"),
            ),
            (&["--reasoning", "materialized"], "materialized", None),
            (&["--reasoning", "rdfs"], "materialized", None),
        ] {
            let Cmd::Query(q) = parse(&[&["query", "--loc", "db"][..], args].concat()).unwrap()
            else {
                panic!()
            };
            assert_eq!(q.reasoning.as_deref(), Some(mode));
            assert_eq!(q.profile.as_deref(), profile);
            if args.contains(&"rdfs") {
                assert_eq!(q.rdfs_graph.as_deref(), Some("default"));
            }
        }
    }

    #[cfg(feature = "ontology")]
    #[test]
    fn classifier_profiles_and_targets() {
        for (action, profile, el_only) in [
            ("run", "el", true),
            ("run", "owl-dl", false),
            ("classify", "auto", false),
            ("classify", "owl-el", true),
            ("classify", "dl", false),
        ] {
            let Cmd::Ontology {
                cmd: OntologyCmd::Classify(c),
            } = parse(&[
                action,
                "--profile",
                profile,
                "--file",
                "a.ofn",
                "--strict",
                "--threads",
                "3",
                "-o",
                "out.ofn",
            ])
            .unwrap()
            else {
                panic!()
            };
            assert_eq!(c.el_only, el_only);
            assert!(c.strict);
            assert_eq!(c.threads, 3);
            assert_eq!(c.format, "ofn");
            assert_eq!(c.output, [PathBuf::from("out.ofn")]);
            assert!(!c.quiet.quiet);
        }
        for profile in ["owl-el", "owl-dl", "owl-ql"] {
            for flag in ["-q", "--quiet"] {
                let args = ["run", "--profile", profile, "--file", "a.ofn", flag];
                let quiet = match parse(&args).unwrap() {
                    Cmd::Ontology {
                        cmd: OntologyCmd::Classify(c),
                    } => c.quiet,
                    Cmd::Ontology {
                        cmd: OntologyCmd::Check { quiet, .. },
                    } => quiet,
                    _ => panic!("{profile} is not routed to an ontology command"),
                };
                assert!(quiet.quiet, "{profile} {flag}");
            }
        }
        let Cmd::Ontology {
            cmd: OntologyCmd::Check { profile, at, .. },
        } = parse(&[
            "run",
            "--profile",
            "ql",
            "--server",
            "http://localhost",
            "--dataset",
            "ds",
        ])
        .unwrap()
        else {
            panic!()
        };
        assert_eq!(profile, "ql");
        assert_eq!(at.dataset.as_deref(), Some("ds"));
    }

    #[test]
    fn incompatible_actions_are_usage_errors() {
        for args in [
            &["run", "--profile", "rdfs"][..],
            &["run", "--loc", "db", "--clear"],
            &["run", "--loc", "db", "--rules", "a", "--profile", "rl"],
            &["diagnostics", "--loc", "db", "--profile", "auto"],
            &["clear", "--loc", "db", "--status"],
            &["diff", "--loc", "db"],
            &["explain", "--loc", "db"],
            &["explain", "--loc", "db", "--why", "a", "--why-not", "b"],
            &["query", "--profile", "ql", "--reasoning", "materialized"],
            &[
                "query",
                "--reasoning",
                "rdfs",
                "--server",
                "http://localhost",
                "--dataset",
                "db",
            ],
            &["run", "--profile", "el", "--loc", "db", "--full"],
            &[
                "run",
                "--profile",
                "dl",
                "a.ofn",
                "--server",
                "http://localhost",
            ],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn reason_export_parses_routes_and_exports_triples() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let Cmd::Reason {
                    cmd: ReasonCmd::Export(exp),
                } = parse(&[
                    "export",
                    "--loc",
                    "db",
                    "--profile",
                    "owl-rl",
                    "--count-only",
                    "--format",
                    "json",
                    "--max-inferred",
                    "0",
                ])
                .unwrap()
                else {
                    panic!("expected reason export");
                };
                assert_eq!(exp.loc, std::path::PathBuf::from("db"));
                assert_eq!(exp.profile.as_deref(), Some("owl-rl"));
                assert!(exp.count_only);
                assert!(exp.output.is_none());
                assert_eq!(exp.format, "json");
                assert_eq!(exp.max_inferred, 0);

                let Cmd::Reason {
                    cmd: ReasonCmd::Export(stream),
                } = parse(&["export", "--loc", "db", "--output", "-"]).unwrap()
                else {
                    panic!("expected reason export stream");
                };
                assert!(!stream.count_only);
                assert_eq!(stream.output, Some(std::path::PathBuf::from("-")));

                for (args, expected) in [
                    (&["export", "--loc", "db"][..], ErrorKind::MissingRequiredArgument),
                    (
                        &["export", "--loc", "db", "--count-only", "--output", "out.nt"][..],
                        ErrorKind::ArgumentConflict,
                    ),
                ] {
                    assert_eq!(parse(args).err().unwrap().kind(), expected, "{args:?}");
                }

                // End-to-end export through the shared handler on a real database.
                let dir = tempfile::tempdir().unwrap();
                let db_path = dir.path().join("db");
                let out_path = dir.path().join("derived.nt");
                let store = sparkles::store::Store::open(
                    &db_path,
                    sparkles::store::StoreOptions::default(),
                )
                .unwrap();
                let ttl = "@prefix ex: <http://ex.org/> .\n\
                           @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                           ex:Cat rdfs:subClassOf ex:Animal .\n\
                           ex:tom a ex:Cat .\n";
                store
                    .load(&[sparkles::io::Source::from_bytes(
                        ttl.as_bytes().to_vec(),
                        sparkles::io::RdfFormat::Turtle,
                        None,
                    )])
                    .unwrap();
                drop(store);

                let Cmd::Reason {
                    cmd: ReasonCmd::Export(exp),
                } = parse(&[
                    "export",
                    "--loc",
                    db_path.to_str().unwrap(),
                    "--profile",
                    "rdfs-simple",
                    "--output",
                    out_path.to_str().unwrap(),
                    "--quiet",
                ])
                .unwrap()
                else {
                    panic!("expected reason export");
                };
                crate::cli::commands::infer::export(*exp, sparkles::store::StoreOptions::default())
                    .unwrap();
                let exported = std::fs::read_to_string(&out_path).unwrap();
                assert!(
                    exported.contains(
                        "<http://ex.org/tom> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Animal> ."
                    ),
                    "unexpected export output: {exported:?}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// Verify the internal typed `Cli` parser hides overlapping handlers (`infer`,
    /// `ontology classify`, `ontology dl-query`) from internal help while still accepting
    /// them as typed rewrite/routing targets. Public CLI enforcement (accepting only
    /// `sparkles graph reason ...` and rejecting retired spellings) is tested through
    /// `dispatch::parse` in `cli::dispatch::tests`.
    #[test]
    fn internal_typed_handlers_hidden_from_help_while_parsing_directly() {
        use clap::CommandFactory;

        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let mut cmd = Cli::command();
                cmd.build();

                // `infer` is hidden from internal typed root help while `reason` (with `export`) is visible.
                assert!(cmd.find_subcommand("infer").unwrap().is_hide_set());
                assert!(!cmd.find_subcommand("reason").unwrap().is_hide_set());
                let root_help = cmd.render_help().to_string();
                assert!(
                    !root_help.contains("infer,"),
                    "root help leaked hidden infer: {root_help}"
                );
                assert!(
                    root_help.contains("reason"),
                    "root help missing reason: {root_help}"
                );

                let reason_help = cmd
                    .find_subcommand_mut("reason")
                    .unwrap()
                    .render_help()
                    .to_string();
                assert!(
                    reason_help.contains("export"),
                    "reason help missing export: {reason_help}"
                );

                // Internal typed `infer` and `infer export` handlers still parse for
                // `dispatch::parse` rewrite targets and direct internal tests (the public
                // CLI rejects `sparkles infer ...` in `dispatch::parse`).
                assert!(matches!(
                    Cli::try_parse_from(["sparkles", "infer", "--loc", "db", "--status"])
                        .unwrap()
                        .cmd,
                    Cmd::Infer(_)
                ));
                assert!(matches!(
                    Cli::try_parse_from([
                        "sparkles",
                        "infer",
                        "export",
                        "--loc",
                        "db",
                        "--count-only"
                    ])
                    .unwrap()
                    .cmd,
                    Cmd::Infer(_)
                ));

                #[cfg(feature = "ontology")]
                {
                    let ontology = cmd.find_subcommand_mut("ontology").unwrap();
                    assert!(ontology.find_subcommand("classify").unwrap().is_hide_set());
                    assert!(ontology.find_subcommand("dl-query").unwrap().is_hide_set());
                    let onto_help = ontology.render_help().to_string();
                    for hidden in ["classify", "dl-query"] {
                        assert!(
                            !onto_help
                                .lines()
                                .any(|line| line.trim_start().starts_with(hidden)),
                            "ontology help leaked hidden {hidden}: {onto_help}"
                        );
                    }
                    for visible in [
                        "summary",
                        "axioms",
                        "entities",
                        "entity",
                        "check",
                        "guards",
                        "module",
                        "parse",
                        "edit",
                        "reason",
                        "reduce",
                        "relax",
                        "materialize",
                    ] {
                        assert!(
                            onto_help
                                .lines()
                                .any(|line| line.trim_start().starts_with(visible)),
                            "ontology help missing {visible}: {onto_help}"
                        );
                    }
                    assert!(matches!(
                        Cli::try_parse_from(["sparkles", "ontology", "classify", "--loc", "db"])
                            .unwrap()
                            .cmd,
                        Cmd::Ontology {
                            cmd: OntologyCmd::Classify(_)
                        }
                    ));
                    assert!(matches!(
                        Cli::try_parse_from([
                            "sparkles",
                            "ontology",
                            "dl-query",
                            "ex:Animal",
                            "--loc",
                            "db"
                        ])
                        .unwrap()
                        .cmd,
                        Cmd::Ontology {
                            cmd: OntologyCmd::DlQuery(_)
                        }
                    ));
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
