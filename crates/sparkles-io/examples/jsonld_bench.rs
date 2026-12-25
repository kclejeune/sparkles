//! Throughput of the JSON-LD 1.1 algorithms on generated data.
//!
//! ```sh
//! mise run bench:jsonld [NODES] [ROUNDS]
//! ```
//!
//! The data is a set of typed people with names in two languages, numbers, references to
//! other people, an ordered list and a nested address, which exercises type-scoped and
//! property-scoped contexts, term selection and list conversion. Each line gives the best
//! of ROUNDS runs. The last column is the time per node at NODES against the time per
//! node at a quarter of them: about 1 for an algorithm that is linear in its input. The
//! run fails when it passes 3, which no cache effect explains.

use serde_json::{Value, json};
use sparkles_io::jsonld::{self, Form, Options};
use std::hint::black_box;
use std::time::{Duration, Instant};

/// The most that the time per node may grow for four times the nodes.
const MAX_GROWTH: f64 = 3.0;

fn context() -> Value {
    json!({
        "@vocab": "http://example.org/vocab/",
        "id": "@id",
        "type": "@type",
        "xsd": "http://www.w3.org/2001/XMLSchema#",
        "ex": "http://example.org/person/",
        "name": {"@container": "@language"},
        "born": {"@type": "xsd:date"},
        "knows": {"@type": "@id"},
        "tags": {"@container": "@list"},
        "address": {"@context": {"city": "http://example.org/place/city"}},
        "Person": {"@context": {"age": {"@type": "xsd:integer"}}}
    })
}

fn document(nodes: usize) -> Value {
    let people: Vec<Value> = (0..nodes)
        .map(|i| {
            json!({
                "id": format!("ex:{i}"),
                "type": "Person",
                "name": {"en": format!("Person {i}"), "de": [format!("Mensch {i}")]},
                "age": format!("{}", i % 90),
                "score": i as f64 / 7.0,
                "born": "1990-01-01",
                "knows": [format!("ex:{}", (i * 7 + 1) % nodes), format!("ex:{}", (i * 13 + 5) % nodes)],
                "tags": ["a", "b", i],
                "address": {"city": format!("City {}", i % 100)}
            })
        })
        .collect();
    json!({"@context": context(), "@graph": people})
}

/// The best time of each algorithm for a document of `nodes` people.
fn measure(
    nodes: usize,
    rounds: usize,
) -> Result<Vec<(&'static str, Duration)>, jsonld::JsonLdError> {
    let options = Options::default();
    let input = document(nodes);
    let context = context();
    let frame = json!({
        "@context": context, "type": "Person", "@embed": "@never", "address": {"@embed": "@always"}
    });
    let expanded = jsonld::expand(&input, &options)?;
    let quads = jsonld::to_rdf(&input, &options)?;
    let compacted = Form::Compacted(context.clone());
    let mut results = Vec::new();
    let mut time = |name, run: &dyn Fn() -> Result<usize, jsonld::JsonLdError>| {
        let mut best = Duration::MAX;
        for _ in 0..rounds {
            let start = Instant::now();
            black_box(run()?);
            best = best.min(start.elapsed());
        }
        results.push((name, best));
        Ok::<(), jsonld::JsonLdError>(())
    };
    let size = |v: Value| v.as_array().map_or(1, Vec::len);
    time("expand", &|| jsonld::expand(&input, &options).map(size))?;
    time("compact", &|| {
        jsonld::compact(&expanded, &context, &options).map(size)
    })?;
    time("flatten", &|| {
        jsonld::flatten(&expanded, None, &options).map(size)
    })?;
    time("frame", &|| {
        jsonld::frame(&expanded, &frame, &options).map(size)
    })?;
    time("to_rdf", &|| {
        jsonld::to_rdf(&input, &options).map(|q| q.len())
    })?;
    time("from_rdf", &|| jsonld::from_rdf(&quads, &options).map(size))?;
    time("from_rdf+compact", &|| {
        jsonld::transform_rdf(&quads, &compacted, &options).map(size)
    })?;
    Ok(results)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut number = |default: usize| args.next().map_or(Ok(default), |a| a.parse());
    let nodes = number(20_000)?.max(4);
    let rounds = number(5)?.max(1);
    let quads = jsonld::to_rdf(&document(nodes), &Options::default())?.len();
    println!("{nodes} nodes, {quads} quads, best of {rounds}");
    println!(
        "{:<18}{:>12}{:>14}{:>14}{:>10}",
        "algorithm", "ms", "nodes/s", "quads/s", "growth"
    );
    let quarter = measure(nodes / 4, rounds)?;
    let mut slow = Vec::new();
    for ((name, time), (_, small)) in measure(nodes, rounds)?.into_iter().zip(quarter) {
        let seconds = time.as_secs_f64();
        let growth = (seconds / nodes as f64) / (small.as_secs_f64() / (nodes / 4) as f64);
        println!(
            "{name:<18}{:>12.2}{:>14.0}{:>14.0}{growth:>10.2}",
            seconds * 1e3,
            nodes as f64 / seconds,
            quads as f64 / seconds
        );
        if growth > MAX_GROWTH {
            slow.push(name);
        }
    }
    if slow.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the time per node grows with the input: {}",
            slow.join(", ")
        )
        .into())
    }
}
