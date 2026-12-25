//! Manage a local database's write-time guard through `settings validation` or `validation`.

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use sparkles::Dataset;
use sparkles::guard::{GuardLanguage, GuardMode};
use sparkles::handles::validation::GuardOutcome;
use sparkles::store::StoreOptions;
use std::path::{Path, PathBuf};

const MODES: [&str; 2] = ["reject", "warn"];

#[derive(Args, Debug)]
pub struct ValidationArgs {
    #[arg(long)]
    pub loc: PathBuf,
    /// print the configuration and status and change nothing
    #[arg(long)]
    pub status: bool,
    /// reject or warn
    #[arg(long, value_parser = MODES)]
    pub mode: Option<String>,
    #[command(flatten)]
    config: GuardArgs,
    /// turn validation off
    #[arg(long, conflicts_with_all = ["mode", "status"])]
    pub off: bool,
    /// text or json
    #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
    pub format: String,
    #[command(flatten)]
    sources: GuardSourceArgs,
}

#[derive(Subcommand, Debug)]
pub enum ValidationCmd {
    /// Print the installed guard configuration and status
    Status {
        /// Local database directory
        #[arg(long)]
        loc: PathBuf,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// Install a write-time guard
    Set(Box<SetArgs>),
    /// Turn off write-time validation
    Disable {
        /// Local database directory
        #[arg(long)]
        loc: PathBuf,
    },
}

#[derive(Args, Debug)]
pub struct SetArgs {
    /// Local database directory
    #[arg(long)]
    loc: PathBuf,
    /// reject or warn
    #[arg(long, value_parser = MODES)]
    mode: String,
    #[command(flatten)]
    config: GuardArgs,
    #[command(flatten)]
    sources: GuardSourceArgs,
}

#[derive(Args, Debug)]
#[group(skip)]
struct GuardArgs {
    /// the shape language: shacl, shex, or combined
    #[arg(long, value_parser = ["shacl", "shex", "combined"])]
    lang: Option<String>,
    /// shapes graph of the dataset (repeatable; SHACL)
    #[arg(long)]
    shapes_graph: Vec<String>,
    /// a shapes file (Turtle, another RDF syntax by its extension, or SHACLC as `.shaclc`
    /// or `.shc`), stored in the database as Turtle (SHACL); with --shapes-graph, merged
    /// with the graphs
    #[arg(long)]
    shapes: Option<PathBuf>,
    /// a schema file (ShExC, ShExJ, or ShExR in Turtle), copied into the database with
    /// its imports resolved (ShEx)
    #[arg(long, value_name = "FILE")]
    schema: Option<PathBuf>,
    /// the schema's syntax: shexc, shexj or shexr (default: from the file name, else
    /// sniffed)
    #[arg(long, value_parser = ["shexc", "shexj", "shexr"], requires = "schema")]
    schema_format: Option<String>,
    /// a named graph of the dataset that holds the schema in ShExR (repeatable; ShEx),
    /// read from the state each write leaves and combined with --schema when given
    #[arg(long, value_name = "IRI")]
    schema_graph: Vec<String>,
    /// a prefix the shape map may use with --schema-graph, as `ex=http://ex.org/`
    /// (repeatable)
    #[arg(long, value_name = "PREFIX=IRI", requires = "schema_graph")]
    schema_prefix: Vec<String>,
    /// the query shape map, in compact syntax (ShEx), e.g. '{FOCUS a ex:Person}@ex:Person'
    #[arg(long, value_name = "MAP")]
    shape_map: Option<String>,
    /// default, union, or graph IRIs (repeatable)
    #[arg(long)]
    data_graph: Vec<String>,
    #[arg(long)]
    include_inferences: bool,
    /// violation, warning or info (SHACL; default violation)
    #[arg(long)]
    threshold: Option<String>,
    /// judge a write by the blocking results (SHACL) or nonconformant associations
    /// (ShEx) it introduces, so those the data already has do not block it (allows
    /// `--mode reject` on data that does not conform)
    #[arg(long)]
    grandfather: bool,
    #[arg(long, default_value_t = 10.0)]
    timeout: f64,
    #[arg(long, default_value_t = 100)]
    report_limit: usize,
}

// Keep these options after --format in the legacy command's help.
#[derive(Args, Debug)]
#[group(skip)]
struct GuardSourceArgs {
    #[command(flatten)]
    imports: super::shex::ImportArgs,
    #[command(flatten)]
    outbound: crate::outbound::OutboundArgs,
}

/// The language a `--mode` asks for (`--lang`, or ShEx when `--schema` or `--shape-map`
/// is given), and the flags of the other language it may not use.
fn language(a: &GuardArgs) -> Result<GuardLanguage> {
    let shex_flags = a.schema.is_some() || a.shape_map.is_some() || !a.schema_graph.is_empty();
    let lang = match a.lang.as_deref() {
        Some("shex") => GuardLanguage::Shex,
        Some("combined") => GuardLanguage::Combined,
        Some(_) => GuardLanguage::Shacl,
        None if shex_flags => GuardLanguage::Shex,
        None => GuardLanguage::Shacl,
    };
    match lang {
        GuardLanguage::Shacl => {
            if shex_flags {
                bail!(
                    "--schema, --schema-graph and --shape-map are for ShEx (SHACL takes --shapes)"
                );
            }
        }
        GuardLanguage::Shex => {
            if a.shapes.is_some() || !a.shapes_graph.is_empty() {
                bail!("--shapes and --shapes-graph are for SHACL (ShEx takes --schema)");
            }
            if a.threshold.is_some() {
                bail!("--threshold is for SHACL: every nonconformant ShEx association blocks");
            }
        }
        GuardLanguage::Combined => {}
    }
    Ok(lang)
}

fn data_graph(gs: &[String]) -> sparkles::guard::config::DataGraphSel {
    use sparkles::guard::config::DataGraphSel;
    match gs {
        [] => DataGraphSel::default(),
        [g] if g == "default" || g == "union" => DataGraphSel::Named(g.clone()),
        gs => DataGraphSel::Graphs(gs.to_vec()),
    }
}

enum Operation<'a> {
    Status(&'a str),
    Set {
        mode: &'a str,
        config: &'a GuardArgs,
        sources: &'a GuardSourceArgs,
    },
    Disable,
}

pub fn run(a: ValidationArgs, opts: StoreOptions) -> Result<()> {
    // The legacy parser accepts --status with --mode and gives status precedence.
    let operation = match a.mode.as_deref() {
        _ if a.status => Operation::Status(&a.format),
        _ if a.off => Operation::Disable,
        Some(mode) => Operation::Set {
            mode,
            config: &a.config,
            sources: &a.sources,
        },
        None => Operation::Status(&a.format),
    };
    run_operation(&a.loc, opts, operation)
}

pub fn run_explicit(cmd: ValidationCmd, opts: StoreOptions) -> Result<()> {
    let (loc, operation) = match &cmd {
        ValidationCmd::Status { loc, format } => (loc, Operation::Status(format)),
        ValidationCmd::Set(a) => (
            &a.loc,
            Operation::Set {
                mode: &a.mode,
                config: &a.config,
                sources: &a.sources,
            },
        ),
        ValidationCmd::Disable { loc } => (loc, Operation::Disable),
    };
    run_operation(loc, opts, operation)
}

fn run_operation(loc: &Path, mut opts: StoreOptions, operation: Operation<'_>) -> Result<()> {
    opts.unvalidated_writes = true;
    let ds = Dataset::open_existing_with(loc, opts)?;
    match operation {
        Operation::Status(format) => status(&ds, format),
        Operation::Set {
            mode,
            config,
            sources,
        } => set(&ds, mode, config, sources),
        Operation::Disable => {
            ds.validation().guard().reset()?;
            println!("validation off");
            Ok(())
        }
    }
}

fn set(ds: &Dataset, mode: &str, a: &GuardArgs, sources: &GuardSourceArgs) -> Result<()> {
    let mode: GuardMode = serde_json::from_value(serde_json::json!(mode))?;
    let outcome = match language(a)? {
        GuardLanguage::Shacl => set_shacl(ds, a, mode)?,
        GuardLanguage::Shex => set_shex(ds, a, sources, mode)?,
        #[cfg(all(feature = "shacl", feature = "shex"))]
        GuardLanguage::Combined => {
            use sparkles::write_guard::GuardConfig;
            let shacl = shacl_config(a, mode)?;
            let (shex, resolver) = shex_config(a, sources, mode)?;
            ds.validation().guard().set_guards(
                vec![GuardConfig::Shacl(shacl), GuardConfig::Shex(shex)],
                &resolver,
            )?
        }
        #[cfg(not(all(feature = "shacl", feature = "shex")))]
        GuardLanguage::Combined => {
            bail!("combined validation needs both the `shacl` and `shex` features")
        }
    };
    let summary = match outcome {
        GuardOutcome::Installed(s) => Ok(s),
        GuardOutcome::NotConforming(s) => Err(s),
        _ => bail!("validation was turned off"),
    };
    // ShEx counts associations, every nonconformant one blocking
    let (total, blocking) = match summary.as_ref().unwrap_or_else(|s| s) {
        s if s.language == GuardLanguage::Shex => ("associations", "nonconformant"),
        _ => ("results", "blocking"),
    };
    match summary {
        Ok(s) => {
            println!(
                "validation on: {} {total} ({} {blocking}) in {} ms",
                s.total, s.blocking, s.millis
            );
            Ok(())
        }
        Err(s) => {
            println!("{}", serde_json::to_string_pretty(&s)?);
            eprintln!(
                "the data does not conform ({} {blocking} {total}); fix it or use --mode warn first",
                s.blocking
            );
            std::process::exit(1);
        }
    }
}

/// Print the installed configuration and status. A configuration whose guard could not
/// be installed is an error.
fn status(ds: &Dataset, format: &str) -> Result<()> {
    if let Some(why) = ds.guard_error() {
        bail!("{why}");
    }
    let v = ds.validation().guard().get();
    if format == "json" {
        let j = v
            .as_ref()
            .map_or_else(crate::write_validation::none_json, |v| v.json());
        println!("{}", serde_json::to_string_pretty(&j)?);
        return Ok(());
    }
    let Some(v) = v else {
        println!("validation off");
        return Ok(());
    };
    let j = v.json();
    if v.language() == GuardLanguage::Combined {
        println!(
            "validation {}",
            crate::write_validation::mode_name(v.mode())
        );
        for section in j["status"]["guards"].as_array().into_iter().flatten() {
            let status = &section["status"];
            println!(
                "{} {}: {} shapes",
                section["language"].as_str().unwrap_or_default(),
                status["mode"].as_str().unwrap_or_default(),
                status["shapeCount"].as_u64().unwrap_or(0),
            );
        }
        return Ok(());
    }
    println!(
        "validation {}",
        j["config"]["mode"].as_str().unwrap_or_default()
    );
    if v.language() != GuardLanguage::Shacl {
        println!("language   {}", v.language().name());
    }
    println!(
        "shapes     {} shapes",
        j["status"]["shapeCount"].as_u64().unwrap_or(0)
    );
    if let Some(n) = j["status"]["associations"].as_u64() {
        println!("map        {n} associations");
    }
    for w in j["status"]["warnings"].as_array().into_iter().flatten() {
        println!("warning    {}", w.as_str().unwrap_or_default());
    }
    Ok(())
}

#[cfg(feature = "shacl")]
fn set_shacl(ds: &Dataset, a: &GuardArgs, mode: GuardMode) -> Result<GuardOutcome> {
    Ok(ds.validation().guard().set_shacl(shacl_config(a, mode)?)?)
}

#[cfg(feature = "shacl")]
fn shacl_config(a: &GuardArgs, mode: GuardMode) -> Result<sparkles_shacl::guard::ValidationConfig> {
    use sparkles_shacl::guard::{self, ShapesSource, ValidationConfig};
    let threshold: sparkles::guard::Severity = serde_json::from_value(serde_json::json!(
        a.threshold.as_deref().unwrap_or("violation")
    ))
    .context("--threshold is violation, warning or info")?;
    if a.shapes.is_none() && a.shapes_graph.is_empty() {
        bail!("give --shapes FILE, --shapes-graph IRI, or both");
    }
    let mut shapes = ShapesSource {
        graphs: (!a.shapes_graph.is_empty()).then(|| a.shapes_graph.clone()),
        ..Default::default()
    };
    if let Some(f) = &a.shapes {
        shapes.inline = Some(
            crate::write_validation::read_shapes_file(f)
                .with_context(|| format!("reading {}", f.display()))?,
        );
        shapes.source = Some(f.display().to_string());
        // the syntax from the file name: SHACLC, or an RDF syntax (Turtle by default)
        if let Some((syntax, _)) = sparkles_shacl::ShapesSyntax::from_path(f) {
            shapes.format = Some(syntax.media_type().to_string());
        }
    }
    Ok(ValidationConfig {
        format: 2,
        language: Some(GuardLanguage::Shacl),
        mode,
        shapes,
        data_graph: data_graph(&a.data_graph),
        include_inferences: a.include_inferences,
        threshold,
        baseline: if a.grandfather {
            guard::BaselinePolicy::Grandfather
        } else {
            guard::BaselinePolicy::Strict
        },
        timeout_seconds: a.timeout,
        report_limit: a.report_limit,
        record: true,
        updated: None,
    })
}

#[cfg(not(feature = "shacl"))]
fn set_shacl(_: &Dataset, _: &GuardArgs, _: GuardMode) -> Result<GuardOutcome> {
    bail!("built without the `shacl` feature")
}

#[cfg(feature = "shex")]
fn set_shex(
    ds: &Dataset,
    a: &GuardArgs,
    sources: &GuardSourceArgs,
    mode: GuardMode,
) -> Result<GuardOutcome> {
    let (cfg, resolver) = shex_config(a, sources, mode)?;
    Ok(ds.validation().guard().set_shex(cfg, &resolver)?)
}

#[cfg(feature = "shex")]
fn shex_config(
    a: &GuardArgs,
    sources: &GuardSourceArgs,
    mode: GuardMode,
) -> Result<(
    sparkles_shex::guard::ShexValidationConfig,
    sparkles_shex::FileResolver,
)> {
    use sparkles_shex::guard::{
        self, CONFIG_FORMAT, MapSource, SchemaSource, ShexValidationConfig,
    };
    let Some(map) = &a.shape_map else {
        bail!("give --schema FILE (or --schema-graph IRI) and --shape-map MAP");
    };
    if a.schema.is_none() && a.schema_graph.is_empty() {
        bail!("give --schema FILE, --schema-graph IRI, or both");
    }
    let mut schema = SchemaSource {
        graphs: (!a.schema_graph.is_empty()).then(|| a.schema_graph.clone()),
        ..Default::default()
    };
    for p in &a.schema_prefix {
        let (k, v) = p
            .split_once('=')
            .with_context(|| format!("--schema-prefix {p}: expected PREFIX=IRI"))?;
        schema.prefixes.insert(k.to_string(), v.to_string());
    }
    let mut dirs = Vec::new();
    if let Some(path) = &a.schema {
        let abs = std::path::absolute(path)?;
        schema.inline = Some(
            guard::read_schema_file(&abs).with_context(|| format!("reading {}", path.display()))?,
        );
        schema.format =
            a.schema_format
                .clone()
                .or_else(|| match path.extension().and_then(|e| e.to_str()) {
                    Some("json" | "shexj") => Some("shexj".to_string()),
                    Some("ttl") => Some("shexr".to_string()),
                    _ => None,
                });
        schema.base = Some(sparkles_shex::resolve::file_url(&abs));
        schema.source = Some(abs.display().to_string());
        dirs.extend(abs.parent().map(PathBuf::from));
    }
    let policy = sources.outbound.local_policy()?;
    let budget = sparkles::outbound::RequestBudget::new(&policy);
    let resolver = sparkles_shex::FileResolver {
        dirs,
        outbound: Some((policy, budget)),
        limits: sources.imports.limits()?,
        ..Default::default()
    };
    Ok((
        ShexValidationConfig {
            format: CONFIG_FORMAT,
            language: GuardLanguage::Shex,
            mode,
            schema,
            shape_map: MapSource::Compact(map.clone()),
            data_graph: data_graph(&a.data_graph),
            include_inferences: a.include_inferences,
            baseline: if a.grandfather {
                guard::BaselinePolicy::Grandfather
            } else {
                guard::BaselinePolicy::Strict
            },
            timeout_seconds: a.timeout,
            report_limit: a.report_limit,
            record: true,
            updated: None,
        },
        resolver,
    ))
}

#[cfg(not(feature = "shex"))]
fn set_shex(_: &Dataset, _: &GuardArgs, _: &GuardSourceArgs, _: GuardMode) -> Result<GuardOutcome> {
    bail!("built without the `shex` feature")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: ValidationArgs,
    }

    fn parse(args: &[&str]) -> Result<GuardArgs> {
        let mut v = vec!["validation"];
        v.extend_from_slice(args);
        Ok(Cli::try_parse_from(v)?.args.config)
    }

    #[test]
    fn flags_of_each_language() {
        let a = parse(&["--loc", "db", "--mode", "reject", "--shapes", "s.ttl"]).unwrap();
        assert_eq!(language(&a).unwrap(), GuardLanguage::Shacl);
        let a = parse(&[
            "--loc",
            "db",
            "--lang",
            "shex",
            "--mode",
            "warn",
            "--schema",
            "s.shex",
            "--shape-map",
            "{FOCUS a <http://ex.org/P>}@<http://ex.org/S>",
        ])
        .unwrap();
        assert_eq!(language(&a).unwrap(), GuardLanguage::Shex);
        // --schema and --shape-map imply ShEx
        let a = parse(&["--loc", "db", "--mode", "reject", "--schema", "s.shex"]).unwrap();
        assert_eq!(language(&a).unwrap(), GuardLanguage::Shex);
        let a = parse(&[
            "--loc",
            "db",
            "--mode",
            "reject",
            "--shape-map",
            "<urn:a>@START",
        ])
        .unwrap();
        assert_eq!(language(&a).unwrap(), GuardLanguage::Shex);
        // the other language's flags are refused
        let a = parse(&[
            "--loc", "db", "--lang", "shacl", "--mode", "reject", "--schema", "s.shex",
        ])
        .unwrap();
        assert!(language(&a).is_err());
        let a = parse(&[
            "--loc", "db", "--mode", "reject", "--schema", "s.shex", "--shapes", "s.ttl",
        ])
        .unwrap();
        assert!(language(&a).is_err());
        let a = parse(&[
            "--loc",
            "db",
            "--lang",
            "shex",
            "--mode",
            "reject",
            "--threshold",
            "warning",
        ])
        .unwrap();
        assert!(language(&a).is_err());
        assert!(parse(&["--loc", "db", "--lang", "owl"]).is_err());
        assert!(parse(&["--loc", "db", "--schema-format", "shexc"]).is_err());
    }
}
