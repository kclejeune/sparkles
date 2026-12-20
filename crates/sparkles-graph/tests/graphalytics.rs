//! F14 native Graphalytics validation. Run both pinned examples by default,
//! or set GRAPHALYTICS_PREFIX to a local EVLP path without its extension.
use sha2::{Digest, Sha256};
use sparkles_graph::{
    Aggregate, Control, Graph, Par, RawEdges, components, labelprop, pagerank, traverse, triangles,
};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testsuite/graphalytics");

fn lines(path: &str) -> impl Iterator<Item = String> + use<> {
    BufReader::new(fs::File::open(path).unwrap_or_else(|e| panic!("{path}: {e}")))
        .lines()
        .map(Result::unwrap)
}

fn close(actual: f64, expected: f64) -> bool {
    actual.is_finite()
        && expected.is_finite()
        && actual >= 0.0
        && expected >= 0.0
        && (actual - expected).abs() <= 1e-4 * expected
}

// Check the identity of every row before comparing values. Sorted EVLP
// reference files let the comparison stream without a second result table.
fn compare(ids: &[u64], prefix: &str, alg: &str, mut matches: impl FnMut(usize, &str) -> bool) {
    let mut rows = lines(&format!("{prefix}-{alg}"));
    for (i, id) in ids.iter().enumerate() {
        let row = rows.next().expect("missing reference row");
        let mut fields = row.split_whitespace();
        assert_eq!(fields.next().unwrap().parse::<u64>().unwrap(), *id, "{alg}");
        let value = fields.next().unwrap();
        assert!(fields.next().is_none());
        assert!(
            matches(i, value),
            "{prefix}-{alg}: vertex {id}, expected {value}"
        );
    }
    assert!(rows.next().is_none(), "{alg}: extra reference row");
}

fn run(prefix: &str) {
    let name = Path::new(prefix).file_name().unwrap().to_str().unwrap();
    let key = format!("graph.{name}.");
    let mut params = HashMap::new();
    for line in lines(&format!("{prefix}.properties")) {
        if let Some((k, v)) = line.split_once('=')
            && let Some(k) = k.trim().strip_prefix(&key)
        {
            assert!(params.insert(k.to_owned(), v.trim().to_owned()).is_none());
        }
    }
    assert_eq!(params["sssp.weight-property"], "weight");
    assert_eq!(params["edge-properties.names"], "weight");
    assert_eq!(params["vertex-file"], format!("{name}.v"));
    assert_eq!(params["edge-file"], format!("{name}.e"));
    let directed = params["directed"].parse::<bool>().unwrap();
    let nodes: Vec<u64> = lines(&format!("{prefix}.v"))
        .map(|s| s.trim().parse().unwrap())
        .collect();
    assert!(nodes.windows(2).all(|p| p[0] < p[1]));
    assert_eq!(
        nodes.len(),
        params["meta.vertices"].parse::<usize>().unwrap()
    );
    let mut raw = RawEdges {
        nodes,
        symmetric: !directed,
        ..Default::default()
    };
    let mut weights = Vec::new();
    let mut previous = None;
    for line in lines(&format!("{prefix}.e")) {
        let mut fields = line.split_whitespace();
        let mut id = || fields.next().unwrap().parse::<u64>().unwrap();
        let (u, v) = (id(), id());
        let weight = fields.next().unwrap().parse::<f32>().unwrap();
        assert!(weight.is_finite() && weight >= 0.0 && fields.next().is_none());
        assert!(u != v && (directed || u < v));
        assert!(
            previous.is_none_or(|p| p < (u, v)),
            "unsorted or duplicate edge"
        );
        previous = Some((u, v));
        raw.src.push(u);
        raw.dst.push(v);
        weights.push(weight);
        if !directed {
            raw.src.push(v);
            raw.dst.push(u);
            weights.push(weight);
        }
    }
    let edges = params["meta.edges"].parse::<usize>().unwrap();
    assert_eq!(weights.len(), if directed { edges } else { edges * 2 });
    let (par, ctl) = (Par::single(), Control::unlimited());
    let g = Graph::build(raw.clone(), Aggregate::None, &par, &ctl).unwrap();
    assert_eq!(
        g.m(),
        weights.len(),
        "edge endpoint missing from vertex set"
    );
    let source = |key: &str| g.ids.binary_search(&params[key].parse().unwrap()).unwrap() as u32;
    {
        let depth = traverse::bfs(&g, &[source("bfs.source-vertex")], &par, &ctl).unwrap();
        compare(&g.ids, prefix, "BFS", |i, v| {
            let want = v.parse::<u64>().unwrap();
            if depth[i] == traverse::UNREACHED {
                want == i64::MAX as u64
            } else {
                u64::from(depth[i]) == want
            }
        });
    }
    {
        let result = components::wcc(&g, &par, &ctl).unwrap();
        let (mut forward, mut reverse) = (HashMap::new(), HashMap::new());
        compare(&g.ids, prefix, "WCC", |i, v| {
            let want = v.parse::<u64>().unwrap();
            let actual = result.comp[i];
            *forward.entry(actual).or_insert(want) == want
                && *reverse.entry(want).or_insert(actual) == actual
        });
    }
    {
        let p = pagerank::Params {
            damping: params["pr.damping-factor"].parse().unwrap(),
            max_iterations: params["pr.num-iterations"].parse().unwrap(),
            fixed: true,
            ..Default::default()
        };
        let result = pagerank::run(&g, &p, &par, &ctl).unwrap();
        compare(&g.ids, prefix, "PR", |i, v| {
            close(result.score[i], v.parse().unwrap())
        });
    }
    {
        let result = labelprop::run(
            &g,
            params["cdlp.max-iterations"].parse().unwrap(),
            &par,
            &ctl,
        )
        .unwrap();
        compare(&g.ids, prefix, "CDLP", |i, v| {
            g.ids[result.label[i] as usize] == v.parse::<u64>().unwrap()
        });
    }
    {
        let result = triangles::clustering_graphalytics(&g, &par, &ctl).unwrap();
        compare(&g.ids, prefix, "LCC", |i, v| {
            close(result[i], v.parse().unwrap())
        });
    }
    let start = source("sssp.source-vertex");
    drop(g);
    raw.w = Some(weights);
    let g = Graph::build(raw, Aggregate::None, &par, &ctl).unwrap();
    let distance = traverse::sssp(&g, &[start], &par, &ctl).unwrap();
    compare(&g.ids, prefix, "SSSP", |i, v| {
        if v == "Infinity" {
            distance[i] == f64::INFINITY
        } else {
            close(distance[i], v.parse().unwrap())
        }
    });
}

#[test]
fn pinned_examples() {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(format!("{FIXTURES}/provenance.json")).unwrap()).unwrap();
    assert_eq!(manifest["format"]["version"], 1);
    let files = manifest["files"].as_array().unwrap();
    assert_eq!(files.len(), 18);
    for file in files {
        let contents = fs::read(Path::new(FIXTURES).join(file["path"].as_str().unwrap())).unwrap();
        assert_eq!(
            Sha256::digest(contents)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            file["sha256"]
        );
    }
    for name in ["directed", "undirected"] {
        run(&format!("{FIXTURES}/upstream/example-{name}"));
    }
}

#[test]
fn numeric_controls() {
    assert!(!close(1e-20, 0.0));
    assert!(!close(f64::NAN, 1.0));
    assert!(!close(f64::INFINITY, f64::INFINITY));
    assert!(!close(-1.0, -1.0));
    assert!(!close(1.001, 1.0));
}

#[test]
#[ignore = "requires an external sorted EVLP graph with all six reference files"]
fn external_graph() {
    run(&std::env::var("GRAPHALYTICS_PREFIX").unwrap());
}
