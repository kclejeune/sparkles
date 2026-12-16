//! `sparkles schema`: schema discovery, constraints, profiles, diffs, and shape drafting.

use crate::cli::common::open_or_load;
use crate::http;
#[cfg(all(feature = "shacl", feature = "shex"))]
use crate::write_validation;
use anyhow::{Context, Result, bail};
use sparkles::store::StoreOptions;
#[cfg(feature = "shacl")]
use sparkles_runtime::validation_common;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(clap::Args)]
pub struct SchemaArgs {
    /// Database directory
    #[arg(long, conflicts_with = "data")]
    pub loc: Option<PathBuf>,
    /// Data files (loaded into memory)
    #[arg(long)]
    pub data: Vec<PathBuf>,
    /// Graph whose triples are counted: `default`, `union` (all graphs) or a graph IRI
    #[arg(long, default_value = "default")]
    pub graph: String,
    /// Graph read for declarations (default: the same as --graph)
    #[arg(long)]
    pub declared_graph: Option<String>,
    /// Leave materialized inferences (`urn:x-sparkles:inferred`) out of the counts
    #[arg(long)]
    pub no_inferences: bool,
    /// Declarations to read: `asserted`, or `all` (including inferred ones)
    #[arg(long, default_value = "asserted")]
    pub declared: String,
    /// Output format: text, json, void (the VoID description in Turtle) or turtle
    /// (the VoID description and the declarations in Turtle)
    #[arg(long, default_value = "text")]
    pub format: String,
    /// Timeout in seconds
    #[arg(long)]
    pub timeout: Option<f64>,
    /// Largest number of classes, and of predicates
    #[arg(long, default_value_t = sparkles::schema::DEFAULT_MAX_ENTRIES)]
    pub max_entries: usize,
    /// List, for each predicate, the classes of its subjects with their triples
    #[arg(long, conflicts_with = "draft_shapes")]
    pub subject_classes: bool,
    /// SHACL shapes for the constraints layer: `guard` (the database's write-time
    /// validation), `default`, a graph IRI, or `none` (repeatable; default: the
    /// write-time validation's shapes, if it has SHACL validation)
    #[arg(long, value_name = "SOURCE", conflicts_with_all = ["draft_shapes", "profiles", "diff"])]
    pub shapes: Vec<String>,
    /// Draft SHACL shapes (or, with --format shexc, a ShEx schema) from the data
    /// instead of printing the schema; --format is then turtle, shaclc (the SHACL
    /// Compact Syntax), shexc or json
    #[arg(long, conflicts_with_all = ["declared", "declared_graph"])]
    pub draft_shapes: bool,
    /// Draft a constraint when at least this share of the instances it applies to
    /// satisfy it, in (0, 1]
    #[arg(long, default_value_t = 1.0, requires = "draft_shapes")]
    pub support: f64,
    /// Draft closed shapes
    #[arg(long, requires = "draft_shapes")]
    pub closed: bool,
    /// Largest sh:in list (0: none)
    #[arg(long, default_value_t = sparkles::schema::draft::DEFAULT_MAX_IN, requires = "draft_shapes")]
    pub max_in: usize,
    /// Largest sh:maxCount drafted (0: none)
    #[arg(long, default_value_t = sparkles::schema::draft::DEFAULT_MAX_COUNT, requires = "draft_shapes")]
    pub max_count: u64,
    /// Most inverse property shapes drafted per class (0: none)
    #[arg(long, default_value_t = sparkles::schema::draft::DEFAULT_MAX_INVERSE, requires = "draft_shapes")]
    pub max_inverse: usize,
    /// Draft or profile only this class (IRI; repeatable)
    #[arg(long, value_name = "IRI")]
    pub class: Vec<String>,
    /// Skip classes with fewer instances
    #[arg(long, default_value_t = 1, requires = "draft_shapes")]
    pub min_instances: u64,
    /// Draft from the data with its materialized inferences (drafts leave them out
    /// by default, as write-time validation does)
    #[arg(long, requires = "draft_shapes", conflicts_with = "no_inferences")]
    pub with_inferences: bool,
    /// Print per-class property profiles instead of the schema: the predicates the
    /// instances of each class (or of each --class) use, and the predicates that point
    /// at them; --format is text or json
    #[arg(long, conflicts_with_all = ["draft_shapes", "subject_classes", "diff"])]
    pub profiles: bool,
    /// Print what changed in the schema since this state instead of the schema: a
    /// commit (`N` or `commit:N`), `time:<RFC 3339>` or `snapshot:<name>`; --format is
    /// text or json
    #[arg(long, value_name = "AT", requires = "loc", conflicts_with_all = ["data", "draft_shapes", "subject_classes"])]
    pub diff: Option<String>,
    /// The later state of --diff (default: the head)
    #[arg(long, value_name = "AT", requires = "diff")]
    pub to: Option<String>,
}

pub fn run(args: SchemaArgs, opts: StoreOptions) -> Result<()> {
    let SchemaArgs {
        loc,
        data,
        graph,
        declared_graph,
        no_inferences,
        declared,
        format,
        timeout,
        max_entries,
        subject_classes,
        shapes,
        draft_shapes,
        support,
        closed,
        max_in,
        max_count,
        max_inverse,
        class,
        min_instances,
        with_inferences,
        profiles,
        diff,
        to,
    } = args;
    use sparkles::index::Perm;
    if !class.is_empty() && !draft_shapes && !profiles {
        bail!("--class goes with --draft-shapes or --profiles");
    }
    use sparkles::schema::{GraphSelection, Page, SchemaError, SchemaOptions};
    if draft_shapes {
        return schema_draft(
            loc,
            &data,
            opts,
            SchemaDraftArgs {
                graph,
                format,
                timeout,
                max_entries,
                support,
                closed,
                max_in,
                max_count,
                max_inverse,
                classes: class,
                min_instances,
                with_inferences,
            },
        );
    }
    // `void` is the VoID description, `turtle` the description and the declarations
    let (json, void) = match format.as_str() {
        "json" => (true, None),
        "text" => (false, None),
        "void" => (false, Some(false)),
        "turtle" => (false, Some(true)),
        f => bail!("unknown format '{f}' (text, json, void or turtle)"),
    };
    if void.is_some() && (!shapes.is_empty() || subject_classes) {
        bail!("--shapes and --subject-classes require text or JSON output");
    }
    let declared_from_inferred = match declared.as_str() {
        "asserted" => false,
        "all" => true,
        d => bail!("--declared must be asserted or all, not '{d}'"),
    };
    let name = loc
        .as_deref()
        .and_then(|l| l.file_name())
        .map_or_else(|| "data".to_string(), |f| f.to_string_lossy().into_owned());
    let store = open_or_load(loc, &data, opts)?;
    let snap = store.snapshot();
    let sopts = SchemaOptions {
        graph: GraphSelection::parse(&graph).map_err(anyhow::Error::msg)?,
        declared_graph: declared_graph
            .as_deref()
            .map(GraphSelection::parse)
            .transpose()
            .map_err(anyhow::Error::msg)?,
        inferred_graph: Some(http::INFERRED_GRAPH.to_string()),
        include_inferred: !no_inferences
            && snap
                .lookup_iri(http::INFERRED_GRAPH)
                .is_some_and(|g| snap.count(Perm::Gspo, &[g.0]).unwrap_or(0) > 0),
        declared_from_inferred,
        deadline: timeout.map(|t| Instant::now() + Duration::from_secs_f64(t)),
        cancel: None,
        max_entries,
        term_totals: void.is_some(),
        graphs: None,
        subject_classes,
        // `sparkles schema` is asked for the report itself: it always scans
        statistics_above: None,
    };
    if profiles {
        return schema_profiles(&snap, sopts, class, &format);
    }
    if let Some(from) = diff {
        return schema_diff(&store, &sopts, &from, to.as_deref(), &format);
    }
    let report = match sparkles::schema::discover(&snap, &sopts) {
        Ok(r) => r,
        Err(e @ (SchemaError::Timeout { .. } | SchemaError::TooManyEntries { .. })) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
        Err(e) => return Err(e.into()),
    };
    // the constraints layer, for the JSON and text reports
    let constraints = match void {
        None => schema_constraints(&store, &snap, &shapes)?,
        Some(_) => None,
    };
    let mut out = std::io::stdout().lock();
    if let Some(declarations) = void {
        let mut prefixes = sparkles::io::standard_prefixes();
        prefixes.extend(store.prefixes());
        let vopts = sparkles::schema::VoidOptions {
            dataset: &name,
            declarations,
            prefixes: prefixes.into_iter().collect(),
        };
        let turtle = oxrdfio::RdfFormat::Turtle;
        let text = sparkles::schema::void_text(&report, &vopts, turtle);
        out.write_all(text.as_bytes())?;
    } else if json {
        // every item on one page
        let summary = report.summary(
            &name,
            Page {
                items: &report.classes,
                total: report.classes.len(),
                next: None,
            },
            Page {
                items: &report.predicates,
                total: report.predicates.len(),
                next: None,
            },
        );
        let summary = summary.with_constraints(constraints.as_ref());
        serde_json::to_writer_pretty(&mut out, &summary)?;
        writeln!(out)?;
    } else {
        print_schema(&mut out, &report)?;
        if let Some(c) = &constraints {
            print_constraints(&mut out, c)?;
        }
    }
    out.flush()?;
    Ok(())
}

/// The constraints layer of `sparkles schema`: the sources of `--shapes`, or else the
/// shapes and schemas of the database's write-time validation, if any.
fn schema_constraints(
    store: &sparkles::store::Store,
    snap: &sparkles::store::Snapshot,
    shapes: &[String],
) -> Result<Option<sparkles::schema::ConstraintsLayer>> {
    let req = http::ShapesRequest::from_values(shapes).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "shacl")]
    {
        let mut layer = sparkles::schema::ConstraintsLayer::default();
        if req.guard != Some(false) {
            #[cfg(feature = "shex")]
            if let Some(guard) = write_validation::install(store)? {
                if let Some(g) = guard.shacl() {
                    layer
                        .sources
                        .push(sparkles_shacl::constraints::guard_source(g));
                }
                if let Some(g) = guard.shex() {
                    layer
                        .sources
                        .push(sparkles_shex::constraints::guard_source(g));
                }
            }
            #[cfg(not(feature = "shex"))]
            if let Some((cfg, shapes)) = sparkles_shacl::guard::configured_shapes(store)? {
                layer
                    .sources
                    .push(sparkles_shacl::constraints::configured_source(
                        &cfg, &shapes,
                    ));
            }
            if layer.sources.is_empty() && req.guard == Some(true) {
                bail!("the database has no write-time validation");
            }
        }
        for g in req.graphs.iter().filter(|g| *g != "default") {
            if !validation_common::graph_exists(snap, g) {
                bail!("no such graph: <{g}>");
            }
        }
        if !req.graphs.is_empty() {
            layer
                .sources
                .push(sparkles_shacl::constraints::graphs_source(
                    snap,
                    &req.graphs,
                )?);
        }
        Ok((!layer.is_empty()).then_some(layer))
    }
    #[cfg(not(feature = "shacl"))]
    {
        let _ = (store, snap);
        if req.guard == Some(true) || !req.graphs.is_empty() {
            bail!("built without the `shacl` feature");
        }
        Ok(None)
    }
}

/// `sparkles schema --format text`: the constraints layer, one line per property shape.
fn print_constraints(
    out: &mut impl Write,
    layer: &sparkles::schema::ConstraintsLayer,
) -> Result<()> {
    use sparkles::schema::constraints::SourceKind;
    let short = |i: &str| {
        let xsd = "http://www.w3.org/2001/XMLSchema#";
        let sh = "http://www.w3.org/ns/shacl#";
        match (i.strip_prefix(xsd), i.strip_prefix(sh)) {
            (Some(l), _) => format!("xsd:{l}"),
            (_, Some(l)) => format!("sh:{l}"),
            _ => format!("<{i}>"),
        }
    };
    for src in &layer.sources {
        let mut from: Vec<String> = src
            .graphs
            .iter()
            .map(|g| match g.as_str() {
                "default" => "the default graph".to_string(),
                g => format!("<{g}>"),
            })
            .collect();
        if src.file {
            from.push("a shapes file".into());
        }
        let what = match src.kind {
            SourceKind::Guard => format!(
                "write-time validation ({}, threshold {})",
                src.mode.as_deref().unwrap_or("?"),
                src.threshold.as_deref().unwrap_or("?")
            ),
            SourceKind::Graphs => "shapes graphs, validated on request".to_string(),
        };
        writeln!(
            out,
            "\nconstraints from {what}: {} · {} shapes · {} classes",
            from.join(", "),
            src.shapes,
            src.classes.len()
        )?;
        for c in &src.classes {
            write!(out, "  <{}>", c.class)?;
            if c.closed {
                write!(out, "  closed")?;
            }
            if c.other_paths > 0 {
                write!(out, "  (+{} other paths)", c.other_paths)?;
            }
            writeln!(out)?;
            for p in &c.properties {
                writeln!(
                    out,
                    "    {}<{}>  {}  [{}]",
                    if p.inverse { "^" } else { "" },
                    p.path,
                    p.summary(short),
                    p.enforcement.name()
                )?;
            }
        }
        if src.other_targets > 0 {
            writeln!(
                out,
                "  {} shapes with other targets are not listed",
                src.other_targets
            )?;
        }
    }
    Ok(())
}

/// `sparkles schema --format text`: one line per class and per predicate.
fn print_schema(out: &mut impl Write, r: &sparkles::schema::SchemaReport) -> Result<()> {
    let s = &r.selection;
    writeln!(
        out,
        "# version {} · generation {} · computed {}",
        r.snapshot.version, r.snapshot.generation, r.snapshot.computed_at
    )?;
    writeln!(
        out,
        "# graph {} · declarations from {} ({}) · inferences {}",
        s.graph,
        s.declared_graph,
        s.declared,
        if s.reasoning { "included" } else { "excluded" }
    )?;
    let t = &r.totals;
    writeln!(
        out,
        "# {} triples · {} classes · {} predicates",
        t.triples, t.classes, t.predicates
    )?;
    for o in &r.ontology {
        let version = o.version_info.first().map(|v| v.value.as_str());
        writeln!(out, "# ontology <{}> {}", o.iri, version.unwrap_or(""))?;
    }
    writeln!(out, "\nclasses ({}):", r.classes.len())?;
    for c in &r.classes {
        write!(out, "  <{}>  instances {}", c.iri, c.observed.instances)?;
        if !c.declared.super_classes.is_empty() {
            write!(out, "  ⊑ {}", c.declared.super_classes.join(", "))?;
        }
        if c.declared.types.is_empty() {
            write!(out, "  (undeclared)")?;
        }
        writeln!(out)?;
    }
    for cycle in &r.hierarchy.cycles {
        writeln!(out, "  cycle: {}", cycle.join(" ⊑ "))?;
    }
    writeln!(out, "\npredicates ({}):", r.predicates.len())?;
    for p in &r.predicates {
        let o = &p.observed;
        let mut kinds: Vec<String> = Vec::new();
        for (name, k) in [
            ("iri", o.objects.iri),
            ("blank", o.objects.blank),
            ("triple", o.objects.triple_term),
        ] {
            if let Some(k) = k {
                kinds.push(format!("{name} {}", k.triples));
            }
        }
        for l in &o.objects.literals {
            let dt = l.datatype.rsplit(['#', '/']).next().unwrap_or(&l.datatype);
            kinds.push(format!("{dt} {}", l.triples));
        }
        writeln!(
            out,
            "  <{}>  triples {}  S {}  O {}  max/subject {}{}",
            p.iri,
            o.triples,
            o.distinct_subjects,
            o.distinct_objects,
            o.max_per_subject,
            if kinds.is_empty() {
                String::new()
            } else {
                format!("  [{}]", kinds.join(", "))
            }
        )?;
        if let Some(classes) = &o.subject_classes {
            let mut parts: Vec<String> = classes
                .iter()
                .map(|c| format!("<{}> {}", c.class, c.triples))
                .collect();
            if let Some(u) = o.untyped_subjects.filter(|u| u.triples > 0) {
                parts.push(format!("untyped {}", u.triples));
            }
            writeln!(out, "    subjects: {}", parts.join(", "))?;
        }
    }
    Ok(())
}

/// `sparkles schema --draft-shapes` arguments.
struct SchemaDraftArgs {
    graph: String,
    format: String,
    timeout: Option<f64>,
    max_entries: usize,
    support: f64,
    closed: bool,
    max_in: usize,
    max_count: u64,
    max_inverse: usize,
    classes: Vec<String>,
    min_instances: u64,
    with_inferences: bool,
}

/// Exit with status 2 on a budget error of the schema API.
fn schema_budget<T>(r: Result<T, sparkles::schema::SchemaError>) -> Result<T> {
    use sparkles::schema::SchemaError;
    match r {
        Ok(x) => Ok(x),
        Err(e @ (SchemaError::Timeout { .. } | SchemaError::TooManyEntries { .. })) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
        Err(e) => Err(e.into()),
    }
}

/// `sparkles schema --profiles`.
fn schema_profiles(
    snap: &Arc<sparkles::store::Snapshot>,
    schema: sparkles::schema::SchemaOptions,
    classes: Vec<String>,
    format: &str,
) -> Result<()> {
    let json = match format {
        "json" => true,
        "text" => false,
        f => bail!("unknown format '{f}' with --profiles (text or json)"),
    };
    let mut iris = Vec::new();
    for c in classes {
        let iri = c.trim().trim_start_matches('<').trim_end_matches('>');
        oxrdf::NamedNode::new(iri).with_context(|| format!("--class {iri}"))?;
        iris.push(iri.to_string());
    }
    let opts = sparkles::schema::ProfileOptions {
        schema,
        classes: iris,
    };
    let p = schema_budget(sparkles::schema::profiles(snap, &opts))?;
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut out, &p)?;
        writeln!(out)?;
    } else {
        let short = |iri: &str| iri.rsplit(['#', '/']).next().unwrap_or(iri).to_string();
        writeln!(
            out,
            "# version {} · commit {} · graph {} · inferences {}",
            p.snapshot.version,
            p.snapshot.commit,
            p.selection.graph,
            if p.selection.reasoning {
                "included"
            } else {
                "excluded"
            }
        )?;
        for c in &p.classes {
            writeln!(out, "\n<{}>  instances {}", c.class, c.instances)?;
            for x in &c.properties {
                let mut kinds: Vec<String> = Vec::new();
                for (name, n) in [
                    ("iri", x.objects.iri),
                    ("blank", x.objects.blank),
                    ("triple", x.objects.triple_term),
                ] {
                    if n > 0 {
                        kinds.push(format!("{name} {n}"));
                    }
                }
                for l in &x.objects.literals {
                    kinds.push(format!("{} {}", short(&l.datatype), l.triples));
                }
                let classes: Vec<String> = x
                    .object_classes
                    .iter()
                    .take(5)
                    .map(|k| format!("{} {}", short(&k.class), k.triples))
                    .collect();
                write!(
                    out,
                    "  <{}>  instances {}/{}  triples {}  values {}..{}  {}",
                    x.predicate,
                    x.instances,
                    c.instances,
                    x.triples,
                    x.min_per_instance,
                    x.max_per_instance,
                    kinds.join(", ")
                )?;
                if !classes.is_empty() {
                    write!(out, "  → {}", classes.join(", "))?;
                }
                writeln!(out)?;
            }
            for i in &c.incoming {
                writeln!(
                    out,
                    "  ← <{}>  triples {}  instances {}",
                    i.predicate, i.triples, i.instances
                )?;
            }
        }
    }
    out.flush()?;
    Ok(())
}

/// `sparkles schema --diff FROM [--to TO]`.
fn schema_diff(
    store: &sparkles::store::Store,
    opts: &sparkles::schema::SchemaOptions,
    from: &str,
    to: Option<&str>,
    format: &str,
) -> Result<()> {
    use sparkles::history::{At, HistoryOptions};
    let json = match format {
        "json" => true,
        "text" => false,
        f => bail!("unknown format '{f}' with --diff (text or json)"),
    };
    let at = |s: &str| s.parse::<At>().map_err(anyhow::Error::from);
    let (from, to) = (at(from)?, to.map(at).transpose()?.unwrap_or(At::Head));
    let ho = HistoryOptions {
        cancel: None,
        deadline: opts.deadline,
    };
    let (a, _) = store.snapshot_at(&from, &ho)?;
    let (b, _) = store.snapshot_at(&to, &ho)?;
    let ra = schema_budget(sparkles::schema::discover(&a, opts))?;
    let rb = schema_budget(sparkles::schema::discover(&b, opts))?;
    let d = sparkles::schema::compare(&ra, &rb);
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut out, &d)?;
        writeln!(out)?;
    } else {
        out.write_all(sparkles::schema::diff_text(&d).as_bytes())?;
    }
    out.flush()?;
    Ok(())
}

/// `sparkles schema --draft-shapes`: SHACL shapes, a ShEx schema or the JSON draft.
fn schema_draft(
    loc: Option<PathBuf>,
    data: &[PathBuf],
    opts: StoreOptions,
    a: SchemaDraftArgs,
) -> Result<()> {
    use sparkles::schema::draft::{DraftOptions, TRACKED_VALUES, default_base};
    use sparkles::schema::{GraphSelection, SchemaError, SchemaOptions};
    #[derive(PartialEq)]
    enum Out {
        Turtle,
        Shaclc,
        ShexC,
        Json,
    }
    let out = match a.format.as_str() {
        "turtle" | "text" => Out::Turtle,
        "shaclc" => Out::Shaclc,
        "shexc" => Out::ShexC,
        "json" => Out::Json,
        f => bail!("unknown format '{f}' with --draft-shapes (turtle, shaclc, shexc or json)"),
    };
    if !(a.support > 0.0 && a.support <= 1.0) {
        bail!("--support must be in (0, 1]");
    }
    if a.max_in > TRACKED_VALUES {
        bail!("--max-in must be at most {TRACKED_VALUES}");
    }
    if a.max_inverse > sparkles::schema::draft::MAX_INVERSE_LIMIT {
        bail!(
            "--max-inverse must be at most {}",
            sparkles::schema::draft::MAX_INVERSE_LIMIT
        );
    }
    let name = loc
        .as_deref()
        .and_then(|l| l.file_name())
        .map_or_else(|| "data".to_string(), |f| f.to_string_lossy().into_owned());
    let store = open_or_load(loc, data, opts)?;
    let mut prefixes = sparkles::io::standard_prefixes();
    prefixes.extend(store.prefixes());
    let classes = a
        .classes
        .iter()
        .map(|c| {
            let iri = c.trim().trim_start_matches('<').trim_end_matches('>');
            oxrdf::NamedNode::new(iri)
                .map(|n| n.into_string())
                .map_err(|e| anyhow::anyhow!("--class {c}: {e}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let dopts = DraftOptions {
        schema: SchemaOptions {
            graph: GraphSelection::parse(&a.graph).map_err(anyhow::Error::msg)?,
            inferred_graph: Some(http::INFERRED_GRAPH.to_string()),
            include_inferred: a.with_inferences,
            deadline: a
                .timeout
                .map(|t| Instant::now() + Duration::from_secs_f64(t)),
            max_entries: a.max_entries,
            ..Default::default()
        },
        base: default_base(&name),
        dataset: name,
        support: a.support,
        classes,
        min_instances: a.min_instances,
        max_in: a.max_in,
        max_count: a.max_count,
        max_inverse: a.max_inverse,
        closed: a.closed,
        prefixes: prefixes.into_iter().collect(),
    };
    let draft = match sparkles::schema::draft_shapes(&store.snapshot(), &dopts) {
        Ok(d) => d,
        Err(e @ (SchemaError::Timeout { .. } | SchemaError::TooManyEntries { .. })) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
        Err(e) => return Err(e.into()),
    };
    let mut w = std::io::stdout().lock();
    match out {
        Out::Turtle => w.write_all(draft.shacl.as_bytes())?,
        Out::Shaclc => w.write_all(draft.shaclc.as_bytes())?,
        Out::ShexC => {
            w.write_all(draft.shex.as_bytes())?;
            writeln!(
                w,
                "\n# Shape map:\n# {}",
                draft.shape_map.replace('\n', "\n# ")
            )?;
        }
        Out::Json => {
            serde_json::to_writer_pretty(&mut w, &draft)?;
            writeln!(w)?;
        }
    }
    w.flush()?;
    Ok(())
}
