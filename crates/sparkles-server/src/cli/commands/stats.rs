//! `sparkles stats`: print database statistics and predicate patterns.

use super::branch;
use crate::{reasoning, state, write_validation};
use anyhow::Result;
use sparkles::store::{Store, StoreOptions};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct StatsArgs {
    #[arg(long)]
    pub loc: PathBuf,
    /// Also print the predicate patterns: their number, the subjects per pattern and
    /// the size of the table
    #[arg(long)]
    pub patterns: bool,
}

pub fn run(args: StatsArgs, opts: StoreOptions) -> Result<()> {
    let StatsArgs { loc, patterns } = args;
    let store = branch::open_db(&loc, opts)?;
    let s = store.snapshot();
    let g = &s.generation;
    println!("generation      {}", g.name);
    println!("quads           {}", s.len());
    println!("  base          {}", g.meta.quads);
    println!(
        "  delta +/-     {} / {}",
        s.delta.inserts(),
        s.delta.deletes()
    );
    println!(
        "terms           {} (+{} delta)",
        g.vocab.len(),
        g.dvocab.len()
    );
    println!(
        "index format    {}, vocabulary {}",
        g.meta.format_version,
        if g.vocab.is_fsst() { "fsst" } else { "front" }
    );
    // With no base, every live row is in the delta. Count the sorted keys
    // directly without allocating a vector of all subjects or objects.
    let mut preds;
    let (subjects, predicates, objects) = if g.meta.quads == 0 {
        use sparkles::index::Perm;
        let distinct = |perm: Perm| {
            let mut previous = None;
            s.delta.ins[perm.index()]
                .iter()
                .filter(|k| previous.replace(k[0]) != Some(k[0]))
                .count() as u64
        };
        preds = s
            .delta
            .predicate_stats()
            .filter_map(|(p, _)| s.predicate_stat(p))
            .collect::<Vec<_>>();
        (distinct(Perm::Spo), preds.len() as u64, distinct(Perm::Osp))
    } else {
        preds = g.stats.predicates.clone();
        (
            g.stats.distinct_subjects,
            g.stats.distinct_predicates,
            g.stats.distinct_objects,
        )
    };
    println!("subjects        {subjects}");
    println!("predicates      {predicates}");
    println!("objects         {objects}");
    println!("named graphs    {}", s.graph_ids()?.len());
    if let Some(info) = state::read_reasoning_file(&loc) {
        println!("reasoning       {}", reasoning::status_line(&info, &store));
    }
    if let Some(v) = validation_stats(&store) {
        println!("validation      {v}");
    }
    println!(
        "disk            {:.1} MiB",
        store.disk_bytes() as f64 / (1 << 20) as f64
    );
    preds.sort_by_key(|p| std::cmp::Reverse(p.count));
    println!("\ntop predicates:");
    for p in preds.iter().take(20) {
        let name = s
            .term(sparkles::id::Id(p.p))
            .map(|t| t.to_string())
            .unwrap_or_default();
        println!(
            "  {:>12}  {name}  (S {}, O {})",
            p.count, p.distinct_subjects, p.distinct_objects
        );
    }
    if patterns {
        print_patterns(&s)?;
    }
    Ok(())
}

/// The `sparkles stats` line of a validated database:
/// `reject · 2 shape graphs · 20 shapes · last full 164 ms`.
fn validation_stats(store: &Store) -> Option<String> {
    match sparkles::guard::config::config_language(store.root()?) {
        Ok(None) => return None,
        Ok(Some(_)) => {}
        Err(e) => return Some(format!("cannot be loaded: {e:#}")),
    }
    Some(match write_validation::install(store) {
        Ok(Some(v)) => v.stats_line(),
        Ok(None) => "off".to_string(),
        Err(e) => format!("cannot be loaded: {e:#}"),
    })
}

/// `sparkles stats --patterns`: the predicate patterns of the current generation.
fn print_patterns(s: &sparkles::store::Snapshot) -> anyhow::Result<()> {
    use sparkles::patterns::Scope;
    let g = &s.generation;
    println!("\npredicate patterns:");
    let Some(file) = g.patterns.file.as_ref() else {
        let why = g.patterns.missing.as_deref().unwrap_or("none");
        println!("  none: {why}");
        return Ok(());
    };
    let index = g.disk_bytes().max(1);
    println!(
        "  size          {:.1} MiB ({:.2}% of the index)",
        file.bytes() as f64 / (1 << 20) as f64,
        file.bytes() as f64 * 100.0 / index as f64
    );
    for scope in Scope::ALL {
        let Some(t) = file.table(scope) else { continue };
        let n = t.patterns();
        let subjects = t.subjects();
        println!(
            "  {:<13} {n} patterns, {subjects} subjects ({:.1} per pattern), {} predicates",
            format!("{} table", scope.name()),
            subjects as f64 / n.max(1) as f64,
            t.predicates()
        );
        let mut buf = Vec::new();
        for pid in 0..n.min(5) as u32 {
            t.pattern(pid, &mut buf)?;
            println!(
                "    pattern {pid:<4} {} subjects, {} predicates",
                t.pattern_subjects(pid),
                buf.len()
            );
        }
    }
    Ok(())
}
