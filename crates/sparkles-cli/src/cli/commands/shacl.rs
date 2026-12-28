//! `sparkles shacl`: SHACL validation and shapes syntax conversion.

#[cfg(feature = "shacl")]
use crate::cli::common::{open_or_load, validation_timeout};
#[cfg(feature = "shacl")]
use crate::{http, shacl};
#[cfg(feature = "shacl")]
use anyhow::Context;
use anyhow::{Result, bail};
use clap::Subcommand;
#[cfg(feature = "shacl")]
use sparkles::io::Source;
use sparkles::store::StoreOptions;
#[cfg(feature = "shacl")]
use sparkles_runtime::validation_common;
#[cfg(feature = "shacl")]
use std::io::Write;
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct ShaclCommandArgs {
    #[command(subcommand)]
    pub cmd: Option<ShaclCmd>,
    #[command(flatten)]
    pub args: ShaclValidateArgs,
}

#[derive(Subcommand)]
pub enum ShaclCmd {
    /// Validate a database or data files against a SHACL shapes graph. Exits with
    /// status 1 when the data does not conform
    Validate(ShaclValidateArgs),
    /// Read shapes files, check that they are well-formed SHACL, and print them in
    /// another syntax (Jena's `shacl parse`); several files are printed one after
    /// another, each after a `# FILE` header
    #[command(visible_aliases = ["p", "print"])]
    Parse {
        /// Shapes files (`-` for stdin; `.gz` allowed)
        #[arg(required = true, value_name = "FILE")]
        files: Vec<PathBuf>,
        /// Output syntax: shaclc (or compact), turtle, nt, jsonld or rdfxml
        #[arg(long, default_value = "shaclc", value_name = "SYNTAX")]
        out: String,
        /// Input syntax, when the file name does not say (stdin): shaclc, turtle, nt,
        /// jsonld, rdfxml, trig or nquads; default: by extension, else Turtle
        #[arg(long = "in", value_name = "SYNTAX")]
        input: Option<String>,
        /// Base IRI for relative IRIs (default: the file's location)
        #[arg(long, value_name = "IRI")]
        base: Option<String>,
    },
}

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("source").required(true).args(["loc", "data", "server"])))]
pub struct ShaclValidateArgs {
    #[command(flatten)]
    pub remote: super::remote_validation::RemoteValidation,
    /// Database directory
    #[arg(long)]
    pub loc: Option<PathBuf>,
    /// Data files to validate (loaded into memory)
    #[arg(long, conflicts_with = "loc")]
    pub data: Vec<PathBuf>,
    /// Shapes graph file (Turtle, N-Triples, RDF/XML, JSON-LD, ..., or SHACLC as
    /// `.shaclc` or `.shc`; `.gz` allowed)
    #[arg(long, required = true)]
    pub shapes: Option<PathBuf>,
    /// Data graph: `default`, `union` (all graphs) or a graph IRI
    #[arg(long, default_value = "default")]
    pub graph: String,
    /// Report format: ttl, json, text (also nt, jsonld, rdfxml)
    #[arg(long, default_value = "ttl")]
    pub format: String,
    /// Leave materialized inferences (`urn:x-sparkles:inferred`) out of the data graph
    #[arg(long)]
    pub no_inferences: bool,
    /// Timeout in seconds
    #[arg(long)]
    pub timeout: Option<f64>,
}

#[cfg(not(feature = "shacl"))]
pub fn run(_args: ShaclCommandArgs, _opts: StoreOptions) -> Result<()> {
    bail!("built without the `shacl` feature")
}

#[cfg(feature = "shacl")]
pub fn run(cmd_args: ShaclCommandArgs, opts: StoreOptions) -> Result<()> {
    let ShaclCommandArgs { cmd, args } = cmd_args;
    let args = match cmd {
        Some(ShaclCmd::Parse {
            files,
            out,
            input,
            base,
        }) => return shacl_parse(&files, &out, input.as_deref(), base.as_deref()),
        Some(ShaclCmd::Validate(args)) => args,
        None => args,
    };
    let ShaclValidateArgs {
        remote,
        loc,
        data,
        shapes,
        graph,
        format,
        no_inferences,
        timeout,
    } = args;
    crate::cli::common::single_stdin(data.iter().chain(&shapes))?;
    let timeout = validation_timeout(timeout);
    let fmt = shacl::ReportFormat::from_name(&format)
        .with_context(|| format!("unknown report format '{format}'"))?;
    let path = shapes.context("--shapes is required")?;
    if remote.server.is_some() {
        let (text, syntax, _) = read_shapes_text(&path)?;
        return remote.validate(
            "shacl",
            syntax.media_type(),
            text,
            &graph,
            no_inferences,
            timeout.map(|t| t.as_secs_f64()),
            vec![],
        );
    }
    let shapes = read_shapes(&path)?;
    let store = open_or_load(loc, &data, opts)?;
    let graph = validation_common::GraphParam::parse(&graph)?;
    let snap = store.snapshot();
    if let validation_common::GraphParam::Named(iri) = &graph
        && !validation_common::graph_exists(&snap, iri)
    {
        bail!("no such graph: <{iri}>");
    }
    let inferred = validation_common::graph_exists(&snap, http::INFERRED_GRAPH)
        .then_some(http::INFERRED_GRAPH);
    let mut vopts = shacl::validate_options(&snap, &graph, inferred, !no_inferences)?;
    vopts.timeout = timeout;
    let report = sparkles_shacl::validate(&snap, &shapes, &vopts)?;
    let mut out = std::io::stdout().lock();
    if fmt == shacl::ReportFormat::Text {
        let mut diagnostic = crate::cli::diagnostic::Diagnostic::new(store.prefixes());
        writeln!(
            out,
            "conforms: {} ({} results)",
            report.conforms,
            report.results.len()
        )?;
        for r in &report.results {
            let severity = r
                .severity
                .as_str()
                .rsplit('#')
                .next()
                .unwrap_or("Violation");
            diagnostic.show(
                &mut out,
                &format!("{severity}[SHACL]"),
                &r.focus_node.to_string(),
                &[
                    ("constraint", r.source_constraint_component.to_string()),
                    ("shape", r.source_shape.to_string()),
                    (
                        "path",
                        r.result_path
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_default(),
                    ),
                    (
                        "value",
                        r.value
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_default(),
                    ),
                    ("message", r.message().unwrap_or_default().into()),
                ],
            )?;
        }
    } else {
        out.write_all(&shacl::write_report(&report, fmt)?)?;
    }
    if fmt == shacl::ReportFormat::Json {
        writeln!(out)?;
    }
    out.flush()?;
    if !report.conforms {
        std::process::exit(1);
    }
    Ok(())
}

/// The text of a shapes file (`-` for stdin), decompressed, with its syntax and the
/// base IRI of its location.
#[cfg(feature = "shacl")]
fn read_shapes_text(
    path: &std::path::Path,
) -> Result<(String, sparkles_shacl::ShapesSyntax, Option<String>)> {
    use std::io::Read;
    if path.as_os_str() == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("reading stdin")?;
        return Ok((text, sparkles_shacl::ShapesSyntax::default(), None));
    }
    // `.shaclc` and `.shc` are SHACLC; other names as for RDF files, Turtle by default
    let (format, _) = sparkles_shacl::ShapesSyntax::from_path(path).unwrap_or_default();
    let codec = Source::from_path(path, None)
        .and_then(|s| s.codec())
        .unwrap_or_default();
    let raw = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mut text = String::new();
    codec
        .reader(&raw[..], None)?
        .read_to_string(&mut text)
        .with_context(|| format!("reading {} ({codec})", path.display()))?;
    let base = std::path::absolute(path)
        .ok()
        .map(|p| format!("file://{}", p.display()));
    Ok((text, format, base))
}

#[cfg(feature = "shacl")]
fn read_shapes(path: &std::path::Path) -> Result<sparkles_shacl::Shapes> {
    let (text, format, base) = read_shapes_text(path)?;
    sparkles_shacl::Shapes::parse(&text, format, base.as_deref())
        .with_context(|| format!("reading shapes from {}", path.display()))
}

/// `sparkles shacl parse`: each file read, checked as SHACL and written in `out`.
#[cfg(feature = "shacl")]
fn shacl_parse(
    files: &[PathBuf],
    out: &str,
    input: Option<&str>,
    base: Option<&str>,
) -> Result<()> {
    use sparkles_shacl::ShapesSyntax;
    use sparkles_shacl::syntax::{read_document, to_turtle};
    crate::cli::common::single_stdin(files)?;
    let to = ShapesSyntax::from_name(out).with_context(|| {
        format!("unknown output syntax '{out}' (shaclc, turtle, nt, jsonld or rdfxml)")
    })?;
    let from = input
        .map(|i| ShapesSyntax::from_name(i).with_context(|| format!("unknown input syntax '{i}'")))
        .transpose()?;
    let mut w = std::io::stdout().lock();
    for f in files {
        let (text, syntax, file_base) = read_shapes_text(f)?;
        let syntax = from.unwrap_or(syntax);
        // a SHACLC document without BASE would name its base as the ontology
        // (`<base> a owl:Ontology`), so the file's location is not its base
        let file_base = file_base.filter(|_| syntax != ShapesSyntax::Compact);
        let what = || format!("reading shapes from {}", f.display());
        let mut doc =
            read_document(&text, syntax, base.or(file_base.as_deref())).with_context(what)?;
        // SHACLC's predeclared prefixes, for the other syntaxes (only those used are written)
        for (p, ns) in [
            ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
            ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
            ("sh", "http://www.w3.org/ns/shacl#"),
            ("xsd", "http://www.w3.org/2001/XMLSchema#"),
        ] {
            if !doc.prefixes.iter().any(|(q, n)| q == p || n == ns) {
                doc.prefixes.push((p.to_string(), ns.to_string()));
            }
        }
        // well-formed SHACL, as Jena's `shacl parse` checks
        sparkles_shacl::Shapes::from_graph(doc.graph.clone()).with_context(what)?;
        let printed = match to {
            ShapesSyntax::Compact => sparkles_shacl::compact::write(&doc.graph, &doc.prefixes)
                .with_context(|| format!("{} has no SHACLC form", f.display()))?,
            ShapesSyntax::Rdf(sparkles::io::RdfFormat::Turtle) => {
                to_turtle(&doc.graph, &doc.prefixes)?
            }
            ShapesSyntax::Rdf(format) => {
                let mut s = oxrdfio::RdfSerializer::from_format(format).for_writer(Vec::new());
                for t in doc.graph.iter() {
                    s.serialize_triple(t)?;
                }
                String::from_utf8(s.finish()?)?
            }
        };
        if files.len() > 1 {
            writeln!(w, "# {}", f.display())?;
        }
        w.write_all(printed.as_bytes())?;
        if !printed.ends_with('\n') {
            writeln!(w)?;
        }
    }
    w.flush()?;
    Ok(())
}

#[cfg(test)]
mod shacl_cli_tests {
    use super::*;
    use crate::cli::common::LogFormat;
    use crate::{Cli, Cmd, THREAD_STACK};
    use clap::{Parser, error::ErrorKind};

    #[test]
    fn legacy_and_explicit_shacl_parsing() {
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                let legacy = Cli::try_parse_from([
                    "sparkles",
                    "shacl",
                    "--log-format",
                    "json",
                    "--shapes",
                    "validate",
                    "--loc",
                    "validate",
                ])
                .unwrap();
                assert!(matches!(legacy.log_format, LogFormat::Json));
                let Cmd::Shacl(ShaclCommandArgs { cmd: None, args }) = legacy.cmd else {
                    panic!("expected legacy validation");
                };
                assert_eq!(args.shapes, Some(PathBuf::from("validate")));
                assert_eq!(args.loc, Some(PathBuf::from("validate")));
                assert!(args.data.is_empty());
                assert_eq!(args.format, "ttl");
                assert_eq!(args.graph, "default");

                let files = Cli::try_parse_from([
                    "sparkles", "shacl", "--shapes", "validate", "--data", "parse",
                ])
                .unwrap();
                let Cmd::Shacl(ShaclCommandArgs { cmd: None, args }) = files.cmd else {
                    panic!("expected legacy validation with data files");
                };
                assert!(args.loc.is_none());
                assert_eq!(args.data, [PathBuf::from("parse")]);

                let explicit = Cli::try_parse_from([
                    "sparkles",
                    "--no-validate",
                    "shacl",
                    "validate",
                    "--shapes",
                    "validate",
                    "--data",
                    "parse",
                    "--data",
                    "validate",
                    "--log-format",
                    "json",
                ])
                .unwrap();
                assert!(explicit.store.no_validate);
                assert!(matches!(explicit.log_format, LogFormat::Json));
                let Cmd::Shacl(ShaclCommandArgs {
                    cmd: Some(ShaclCmd::Validate(args)),
                    ..
                }) = explicit.cmd
                else {
                    panic!("expected explicit validation");
                };
                assert_eq!(args.shapes, Some(PathBuf::from("validate")));
                assert_eq!(
                    args.data,
                    [PathBuf::from("parse"), PathBuf::from("validate")]
                );
                assert_eq!(args.format, "ttl");

                for command in ["parse", "p", "print"] {
                    let cli =
                        Cli::try_parse_from(["sparkles", "shacl", command, "validate"]).unwrap();
                    let Cmd::Shacl(ShaclCommandArgs {
                        cmd: Some(ShaclCmd::Parse { files, .. }),
                        ..
                    }) = cli.cmd
                    else {
                        panic!("expected shapes conversion");
                    };
                    assert_eq!(files, [PathBuf::from("validate")]);
                }

                for args in [&["shacl"][..], &["shacl", "validate"][..]] {
                    let conflicting = std::iter::once("sparkles")
                        .chain(args.iter().copied())
                        .chain([
                            "--shapes", "validate", "--loc", "validate", "--data", "parse",
                        ]);
                    match Cli::try_parse_from(conflicting) {
                        Err(error) => assert_eq!(error.kind(), ErrorKind::ArgumentConflict),
                        Ok(_) => panic!("accepted both --loc and --data for {args:?}"),
                    }
                    match Cli::try_parse_from(
                        std::iter::once("sparkles").chain(args.iter().copied()),
                    ) {
                        Err(error) => assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument),
                        Ok(_) => panic!("unexpectedly accepted {args:?}"),
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
