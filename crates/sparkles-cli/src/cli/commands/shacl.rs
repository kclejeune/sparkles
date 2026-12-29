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
        write_text_report(
            &mut out,
            &report,
            store.prefixes(),
            crate::cli::style::Style::stdout(),
        )?;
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

#[cfg(feature = "shacl")]
fn write_text_report(
    out: &mut impl Write,
    report: &sparkles_shacl::ValidationReport,
    prefixes: impl IntoIterator<Item = (String, String)>,
    style: crate::cli::style::Style,
) -> std::io::Result<()> {
    use crate::cli::style::{sanitize_inline, sanitize_terminal_text};

    const SH_WARNING: &str = "http://www.w3.org/ns/shacl#Warning";
    const SH_INFO: &str = "http://www.w3.org/ns/shacl#Info";

    let plural = |n: usize, singular: &'static str, plural: &'static str| {
        if n == 1 { singular } else { plural }
    };

    let mut diagnostic = crate::cli::diagnostic::Diagnostic::new(prefixes);
    if style.is_enabled() {
        let total = report.results.len();
        if report.conforms {
            if total == 0 {
                writeln!(out, "{}", style.badge_ok("Conforms"))?;
            } else {
                let noun = plural(total, "finding", "findings");
                writeln!(
                    out,
                    "{} {}",
                    style.badge_ok("Conforms"),
                    style.dim(format!("({total} {noun})"))
                )?;
            }
        } else {
            let violations = report.violations();
            let warnings = report
                .results
                .iter()
                .filter(|r| r.severity.as_str() == SH_WARNING)
                .count();
            let infos = report
                .results
                .iter()
                .filter(|r| r.severity.as_str() == SH_INFO)
                .count();
            if violations > 0 {
                let badge = style.badge_err(&format!(
                    "{violations} {}",
                    plural(violations, "violation", "violations")
                ));
                if total > violations {
                    let noun = plural(total, "finding", "findings");
                    writeln!(out, "{badge} {}", style.dim(format!("({total} {noun})")))?;
                } else {
                    writeln!(out, "{badge}")?;
                }
            } else if warnings > 0 {
                let badge = style.badge_warn(&format!(
                    "{warnings} {}",
                    plural(warnings, "warning", "warnings")
                ));
                if total > warnings {
                    let noun = plural(total, "finding", "findings");
                    writeln!(out, "{badge} {}", style.dim(format!("({total} {noun})")))?;
                } else {
                    writeln!(out, "{badge}")?;
                }
            } else if infos > 0 {
                let badge = style.badge_info(&format!(
                    "{infos} {}",
                    plural(infos, "info finding", "info findings")
                ));
                if total > infos {
                    let noun = plural(total, "finding", "findings");
                    writeln!(out, "{badge} {}", style.dim(format!("({total} {noun})")))?;
                } else {
                    writeln!(out, "{badge}")?;
                }
            } else if total > 0 {
                writeln!(
                    out,
                    "{}",
                    style.badge_warn(&format!("{total} {}", plural(total, "finding", "findings")))
                )?;
            } else {
                writeln!(out, "{}", style.badge_err("Does not conform"))?;
            }
        }
    } else {
        writeln!(
            out,
            "conforms: {} ({} results)",
            report.conforms,
            report.results.len()
        )?;
    }
    for r in &report.results {
        let severity = sanitize_inline(
            r.severity
                .as_str()
                .rsplit('#')
                .next()
                .unwrap_or("Violation"),
        );
        let focus_raw = r.focus_node.to_string();
        let path_raw = r.result_path.as_ref().map(|p| p.to_string());
        let value_raw = r.value.as_ref().map(|v| v.to_string());
        let constraint_raw = r.source_constraint_component.to_string();
        diagnostic.show_with_style(
            out,
            style,
            &format!("{severity}[SHACL]"),
            &sanitize_inline(&focus_raw),
            &[
                ("constraint", sanitize_inline(&constraint_raw)),
                ("shape", sanitize_inline(&r.source_shape.to_string())),
                (
                    "path",
                    path_raw.as_deref().map(sanitize_inline).unwrap_or_default(),
                ),
                (
                    "value",
                    value_raw
                        .as_deref()
                        .map(sanitize_inline)
                        .unwrap_or_default(),
                ),
                (
                    "message",
                    r.message().map(sanitize_terminal_text).unwrap_or_default(),
                ),
            ],
        )?;
        write_shacl_trace(
            out,
            &mut diagnostic,
            style,
            &severity,
            &focus_raw,
            path_raw.as_deref(),
            value_raw.as_deref(),
            &constraint_raw,
        )?;
    }
    Ok(())
}

#[cfg(feature = "shacl")]
fn shacl_absent_value_label(constraint_raw: &str) -> Option<&'static str> {
    let local = constraint_raw
        .trim_matches(|c| c == '<' || c == '>')
        .rsplit(['#', '/', ':'])
        .next()
        .unwrap_or(constraint_raw);
    match local {
        "MinCountConstraintComponent"
        | "QualifiedMinCountConstraintComponent"
        | "HasValueConstraintComponent" => Some("(missing)"),
        "MaxCountConstraintComponent" | "QualifiedMaxCountConstraintComponent" => {
            Some("(too many)")
        }
        _ => None,
    }
}

#[cfg(feature = "shacl")]
#[allow(clippy::too_many_arguments)]
fn write_shacl_trace(
    out: &mut impl Write,
    diagnostic: &mut crate::cli::diagnostic::Diagnostic,
    style: crate::cli::style::Style,
    severity: &str,
    focus_raw: &str,
    path_raw: Option<&str>,
    value_raw: Option<&str>,
    constraint_raw: &str,
) -> std::io::Result<()> {
    use crate::cli::style::sanitize_inline;

    let focus = sanitize_inline(&diagnostic.compact(focus_raw));
    let path = path_raw.map(|p| sanitize_inline(&diagnostic.compact(p)));
    let value = value_raw.map(|v| sanitize_inline(&diagnostic.compact(v)));
    let absent_label = shacl_absent_value_label(constraint_raw);
    let constraint = sanitize_inline(&diagnostic.compact(constraint_raw));
    let mark = match severity {
        "Warning" => "⚠",
        "Info" => "•",
        _ => "✗",
    };

    if !style.is_enabled() {
        let arrow = match (&path, &value) {
            (Some(p), Some(v)) => format!("{focus} ──{p}──▶ {v}"),
            (Some(p), None) => match absent_label {
                Some(lbl) => format!("{focus} ──{p}──▶ {lbl}"),
                None => format!("{focus} ──{p}"),
            },
            (None, Some(v)) => format!("{focus} ──▶ {v}"),
            (None, None) => focus,
        };
        return writeln!(out, "   |      trace  {arrow}  {mark} {constraint}");
    }

    let arrow = match (&path, &value) {
        (Some(p), Some(v)) => format!(
            "{} {}{}{} {}",
            style.bold(&focus),
            style.dim("──"),
            style.accent(p),
            style.dim("──▶"),
            style.code(v)
        ),
        (Some(p), None) => match absent_label {
            Some(lbl) => format!(
                "{} {}{}{} {}",
                style.bold(&focus),
                style.dim("──"),
                style.accent(p),
                style.dim("──▶"),
                style.dim(lbl)
            ),
            None => format!(
                "{} {}{}",
                style.bold(&focus),
                style.dim("──"),
                style.accent(p)
            ),
        },
        (None, Some(v)) => format!(
            "{} {} {}",
            style.bold(&focus),
            style.dim("──▶"),
            style.code(v)
        ),
        (None, None) => style.bold(&focus),
    };
    let badge = match severity {
        "Warning" => style.bold_warn(format!("{mark} {constraint}")),
        "Info" => style.bold_accent(format!("{mark} {constraint}")),
        _ => style.bold_err(format!("{mark} {constraint}")),
    };
    writeln!(
        out,
        "  {} {}  {arrow}  {badge}",
        style.dim("└─"),
        style.dim("trace")
    )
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

    #[cfg(feature = "shacl")]
    #[test]
    fn shacl_text_report_renders_plain_and_styled_banners_and_severities() {
        use crate::cli::style::{Style, strip_ansi};
        use sparkles::store::Store;

        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                r#"
                @prefix ex: <http://example.org/> .
                ex:alice a ex:Person ; ex:name "Alice" .
                ex:bob a ex:Person .
                "#
                .as_bytes()
                .to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let shapes = sparkles_shacl::Shapes::parse(
            r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix ex: <http://example.org/> .
            ex:PersonShape a sh:NodeShape ;
                sh:targetClass ex:Person ;
                sh:property [
                    sh:path ex:name ;
                    sh:minCount 1 ;
                    sh:severity sh:Violation ;
                ] ;
                sh:property [
                    sh:path ex:email ;
                    sh:minCount 1 ;
                    sh:severity sh:Warning ;
                ] ;
                sh:property [
                    sh:path ex:bio ;
                    sh:minCount 1 ;
                    sh:severity sh:Info ;
                ] .
            "#,
            sparkles_shacl::ShapesSyntax::default(),
            None,
        )
        .unwrap();
        let snap = store.snapshot();
        let report = sparkles_shacl::validate(&snap, &shapes, &Default::default()).unwrap();
        assert!(!report.conforms);

        let mut plain_buf = Vec::new();
        write_text_report(&mut plain_buf, &report, store.prefixes(), Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(plain.starts_with("conforms: false ("));

        let mut styled_buf = Vec::new();
        write_text_report(&mut styled_buf, &report, store.prefixes(), Style::styled()).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(styled.contains("\x1b[1;31m✗ "));
        assert!(styled.contains("\x1b[1;31mViolation[SHACL]\x1b[0m"));
        assert!(styled.contains("\x1b[1;33mWarning[SHACL]\x1b[0m"));
        assert!(styled.contains("\x1b[1;36mInfo[SHACL]\x1b[0m"));
        let stripped = strip_ansi(&styled);
        assert!(
            stripped.starts_with("✗ 1 violation (5 findings)\n"),
            "unexpected banner: {stripped:?}"
        );

        // Warning-only report
        let warn_shapes = sparkles_shacl::Shapes::parse(
            r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix ex: <http://example.org/> .
            ex:WarnShape a sh:NodeShape ;
                sh:targetClass ex:Person ;
                sh:property [
                    sh:path ex:email ;
                    sh:minCount 1 ;
                    sh:severity sh:Warning ;
                ] .
            "#,
            sparkles_shacl::ShapesSyntax::default(),
            None,
        )
        .unwrap();
        let warn_report =
            sparkles_shacl::validate(&snap, &warn_shapes, &Default::default()).unwrap();
        assert!(!warn_report.conforms);
        assert_eq!(warn_report.violations(), 0);
        assert_eq!(warn_report.results.len(), 2);
        let mut warn_styled = Vec::new();
        write_text_report(
            &mut warn_styled,
            &warn_report,
            store.prefixes(),
            Style::styled(),
        )
        .unwrap();
        let warn_styled = String::from_utf8(warn_styled).unwrap();
        assert!(warn_styled.contains("\x1b[1;33m⚠ 2 warnings\x1b[0m"));
        assert!(strip_ansi(&warn_styled).starts_with("⚠ 2 warnings\n"));

        // Violation-only report (no findings suffix when every finding is a violation)
        let viol_shapes = sparkles_shacl::Shapes::parse(
            r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix ex: <http://example.org/> .
            ex:ViolShape a sh:NodeShape ;
                sh:targetClass ex:Person ;
                sh:property [
                    sh:path ex:email ;
                    sh:minCount 1 ;
                    sh:severity sh:Violation ;
                ] .
            "#,
            sparkles_shacl::ShapesSyntax::default(),
            None,
        )
        .unwrap();
        let viol_report =
            sparkles_shacl::validate(&snap, &viol_shapes, &Default::default()).unwrap();
        assert_eq!(viol_report.violations(), 2);
        let mut viol_styled = Vec::new();
        write_text_report(
            &mut viol_styled,
            &viol_report,
            store.prefixes(),
            Style::styled(),
        )
        .unwrap();
        let viol_styled = String::from_utf8(viol_styled).unwrap();
        assert!(strip_ansi(&viol_styled).starts_with("✗ 2 violations\n"));

        // Conformant case
        let ok_shapes = sparkles_shacl::Shapes::parse(
            r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix ex: <http://example.org/> .
            ex:OkShape a sh:NodeShape ; sh:targetNode ex:alice ;
                sh:property [ sh:path ex:name ; sh:minCount 1 ] .
            "#,
            sparkles_shacl::ShapesSyntax::default(),
            None,
        )
        .unwrap();
        let ok_report = sparkles_shacl::validate(&snap, &ok_shapes, &Default::default()).unwrap();
        assert!(ok_report.conforms);
        let mut ok_styled = Vec::new();
        write_text_report(
            &mut ok_styled,
            &ok_report,
            store.prefixes(),
            Style::styled(),
        )
        .unwrap();
        let ok_styled = String::from_utf8(ok_styled).unwrap();
        assert!(ok_styled.contains("\x1b[1;32m✓ Conforms\x1b[0m"));
    }

    #[cfg(feature = "shacl")]
    #[test]
    fn shacl_text_report_sanitizes_control_sequences_in_messages_and_values() {
        use crate::cli::style::{Style, strip_ansi};
        use oxrdf::{Literal, NamedNode, Term};

        let report = sparkles_shacl::ValidationReport {
            conforms: false,
            results: vec![sparkles_shacl::ValidationResult {
                focus_node: Term::NamedNode(NamedNode::new_unchecked("http://example.org/a")),
                result_path: None,
                value: Some(Term::Literal(Literal::new_simple_literal(
                    "val\x1b[31m\x1b]0;pwn\x07\u{9b}1m",
                ))),
                source_shape: Term::NamedNode(NamedNode::new_unchecked("http://example.org/S")),
                source_constraint_component: NamedNode::new_unchecked(
                    "http://www.w3.org/ns/shacl#DatatypeConstraintComponent",
                ),
                source_constraint: None,
                severity: NamedNode::new_unchecked("http://www.w3.org/ns/shacl#Violation"),
                messages: vec![Literal::new_simple_literal(
                    "bad \x1b[31mmsg\x1b]0;osc\x07\r\x7f\u{9b}31m",
                )],
                details: vec![],
            }],
        };

        let mut plain_buf = Vec::new();
        write_text_report(&mut plain_buf, &report, [], Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(!plain.contains('\x07'));
        assert!(!plain.contains('\r'));
        assert!(!plain.contains('\x7f'));
        assert!(!plain.contains('\u{9b}'));

        let mut styled_buf = Vec::new();
        write_text_report(&mut styled_buf, &report, [], Style::styled()).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(!styled.contains('\x07'));
        assert!(!styled.contains('\r'));
        assert!(!styled.contains('\x7f'));
        assert!(!styled.contains('\u{9b}'));
        let stripped = strip_ansi(&styled);
        assert!(!stripped.contains('\x1b'));
        assert!(stripped.contains("\\u{1b}"));
        assert!(stripped.contains("\\u{9b}"));
    }

    #[cfg(feature = "shacl")]
    #[test]
    fn shacl_text_report_includes_trace_strip_in_plain_and_styled_modes() {
        use crate::cli::style::{Style, strip_ansi};
        use oxrdf::{Literal, NamedNode, Term};

        let report = sparkles_shacl::ValidationReport {
            conforms: false,
            results: vec![sparkles_shacl::ValidationResult {
                focus_node: Term::NamedNode(NamedNode::new_unchecked("http://example.org/alice")),
                result_path: Some(sparkles_shacl::PropertyPath::Predicate(
                    NamedNode::new_unchecked("http://example.org/age"),
                )),
                value: Some(Term::Literal(Literal::new_simple_literal("not-a-number"))),
                source_shape: Term::NamedNode(NamedNode::new_unchecked(
                    "http://example.org/PersonShape",
                )),
                source_constraint_component: NamedNode::new_unchecked(
                    "http://www.w3.org/ns/shacl#DatatypeConstraintComponent",
                ),
                source_constraint: None,
                severity: NamedNode::new_unchecked("http://www.w3.org/ns/shacl#Violation"),
                messages: vec![],
                details: vec![],
            }],
        };
        let prefixes = [("ex".to_string(), "http://example.org/".to_string())];

        let mut plain_buf = Vec::new();
        write_text_report(&mut plain_buf, &report, prefixes.clone(), Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(
            plain.contains(
                "trace  ex:alice ──ex:age──▶ \"not-a-number\"  ✗ sh:DatatypeConstraintComponent"
            ),
            "{plain}"
        );

        let mut styled_buf = Vec::new();
        write_text_report(&mut styled_buf, &report, prefixes, Style::styled()).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(styled.contains("\x1b[1;31m✗ sh:DatatypeConstraintComponent\x1b[0m"));
        assert!(
            strip_ansi(&styled).contains(
                "└─ trace  ex:alice ──ex:age──▶ \"not-a-number\"  ✗ sh:DatatypeConstraintComponent"
            ),
            "{styled}"
        );
    }

    #[cfg(feature = "shacl")]
    #[test]
    fn shacl_trace_distinguishes_min_count_max_count_and_other_valueless_constraints() {
        use crate::cli::style::{Style, strip_ansi};
        use oxrdf::{NamedNode, Term};

        let mk_result = |component: &str| sparkles_shacl::ValidationResult {
            focus_node: Term::NamedNode(NamedNode::new_unchecked("http://example.org/alice")),
            result_path: Some(sparkles_shacl::PropertyPath::Predicate(
                NamedNode::new_unchecked("http://example.org/tag"),
            )),
            value: None,
            source_shape: Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/PersonShape",
            )),
            source_constraint_component: NamedNode::new_unchecked(format!(
                "http://www.w3.org/ns/shacl#{component}"
            )),
            source_constraint: None,
            severity: NamedNode::new_unchecked("http://www.w3.org/ns/shacl#Violation"),
            messages: vec![],
            details: vec![],
        };
        let report = sparkles_shacl::ValidationReport {
            conforms: false,
            results: vec![
                mk_result("MinCountConstraintComponent"),
                mk_result("MaxCountConstraintComponent"),
                mk_result("ClosedConstraintComponent"),
            ],
        };
        let prefixes = [("ex".to_string(), "http://example.org/".to_string())];

        let mut plain_buf = Vec::new();
        write_text_report(&mut plain_buf, &report, prefixes.clone(), Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(
            plain.contains(
                "trace  ex:alice ──ex:tag──▶ (missing)  ✗ sh:MinCountConstraintComponent"
            ),
            "{plain}"
        );
        assert!(
            plain.contains(
                "trace  ex:alice ──ex:tag──▶ (too many)  ✗ sh:MaxCountConstraintComponent"
            ),
            "{plain}"
        );
        assert!(
            !plain.contains("(missing)  ✗ sh:MaxCountConstraintComponent"),
            "{plain}"
        );
        assert!(
            plain.contains("trace  ex:alice ──ex:tag  ✗ sh:ClosedConstraintComponent"),
            "{plain}"
        );

        let mut styled_buf = Vec::new();
        write_text_report(&mut styled_buf, &report, prefixes, Style::styled()).unwrap();
        let stripped = strip_ansi(&String::from_utf8(styled_buf).unwrap());
        assert!(
            stripped.contains(
                "└─ trace  ex:alice ──ex:tag──▶ (missing)  ✗ sh:MinCountConstraintComponent"
            ),
            "{stripped}"
        );
        assert!(
            stripped.contains(
                "└─ trace  ex:alice ──ex:tag──▶ (too many)  ✗ sh:MaxCountConstraintComponent"
            ),
            "{stripped}"
        );
        assert!(
            stripped.contains("└─ trace  ex:alice ──ex:tag  ✗ sh:ClosedConstraintComponent"),
            "{stripped}"
        );
    }
}
