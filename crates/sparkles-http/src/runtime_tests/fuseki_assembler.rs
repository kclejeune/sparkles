//! Fuseki configuration converter agreement with `POST /$/datasets` assembler parsing.

use crate::fuseki::assembler;
use sparkles::sparql::FileLoads;
use sparkles_runtime::fuseki_config::convert::DatasetPlan;
use sparkles_runtime::fuseki_config::{UserSource, convert::Mode, plan_for};
use sparkles_runtime::state::GspDirectNaming;
use std::path::PathBuf;

const SUBDIRS: [&str; 6] = [
    "examples",
    "examples/rdfs",
    "testing/Access",
    "testing/FusekiBuild",
    "testing/GeoAssembler",
    "testing/Shiro",
];

/// Jena's examples, without the `..` that the load directory's own path does not have.
fn jena() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/fuseki/jena");
    std::fs::canonicalize(dir).unwrap()
}

/// The settings and files of a dataset, to compare two readings of one description.
fn settings(d: &DatasetPlan) -> String {
    let data: Vec<_> = d.data.iter().map(|x| (&x.path, &x.graph)).collect();
    format!(
        "text {:?} geo {:?} rdfs {:?} reasoning {:?} aggregates {:?} data {data:?}",
        d.text, d.geo, d.rdfs, d.reasoning, d.aggregate_errors
    )
}

/// The GeoSPARQL and inference examples that only query are refused as they are, since a
/// Sparkles dataset takes writes. With an update endpoint they convert as at startup. All
/// of them infer, which a build without the reasoner refuses.
#[cfg(feature = "reasoning")]
#[test]
fn a10_query_only_examples_convert_with_an_update_endpoint() {
    for name in [
        "examples/config-inference-1.ttl",
        "testing/GeoAssembler/geo-config.ttl",
        "testing/GeoAssembler/geo-config-ex.ttl",
    ] {
        let original = jena().join(name);
        let text = std::fs::read_to_string(&original).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file_loads = FileLoads::under(dir.path()).unwrap();
        let server = assembler::Server {
            union_default_graph: false,
            gsp_direct_naming: &GspDirectNaming::OFF,
            file_loads: &file_loads,
        };
        let turtle = oxrdfio::RdfFormat::Turtle;
        let refused = assembler::parse(text.as_bytes(), turtle, &server)
            .err()
            .unwrap_or_else(|| panic!("{name} is accepted"));
        assert!(refused.message.contains("read-only"), "{}", refused.message);
        let writable = text.replacen(
            "    fuseki:dataset ",
            "    fuseki:endpoint [ fuseki:operation fuseki:update ] ;\n    fuseki:dataset ",
            1,
        );
        assert_ne!(writable, text);
        let FileLoads::Under(root) = &file_loads else {
            unreachable!()
        };
        let f = root.join("config.ttl");
        std::fs::write(&f, &writable).unwrap();
        let spec = assembler::parse(writable.as_bytes(), turtle, &server)
            .unwrap_or_else(|r| panic!("{name}: {}", r.message));
        let p = plan_for(&[f], &UserSource::default(), Mode::Serve).unwrap();
        assert_eq!(settings(&p.datasets[0]), settings(&spec.plan), "{name}");
        assert!(spec.plan.reasoning.is_some(), "{name}");
    }
}

/// The converter turns the timeout of Jena's server example into `--timeout`, which a
/// description sent to a running server cannot set.
#[test]
fn the_server_timeout_example_is_refused() {
    let dir = jena().join("examples");
    let body = std::fs::read(dir.join("config-timeout-server.ttl")).unwrap();
    let file_loads = FileLoads::under(&dir).unwrap();
    let server = assembler::Server {
        union_default_graph: false,
        gsp_direct_naming: &GspDirectNaming::OFF,
        file_loads: &file_loads,
    };
    let refused = assembler::parse(&body, oxrdfio::RdfFormat::Turtle, &server)
        .err()
        .expect("the timeout is refused");
    assert!(
        refused.message.contains("server: query timeout 10 s"),
        "{}",
        refused.message
    );
    assert!(refused.report.has_unsupported());
}

/// A10: where the assembler bodies of `POST /$/datasets` accept a description, the
/// converter makes a dataset of the same name, type, indexes, inference and data files.
#[test]
fn a10_agrees_with_assembler_bodies() {
    let root = jena();
    let mut checked: Vec<String> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    for sub in SUBDIRS {
        for e in std::fs::read_dir(root.join(sub)).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "ttl") {
                files.push(p);
            }
        }
    }
    files.sort();
    for f in files {
        let body = std::fs::read(&f).unwrap();
        // relative files lead to the same place as the converter's
        let file_loads = FileLoads::under(f.parent().unwrap()).unwrap();
        let accepts = |union: bool| {
            let server = assembler::Server {
                union_default_graph: union,
                gsp_direct_naming: &GspDirectNaming::OFF,
                file_loads: &file_loads,
            };
            assembler::parse(&body, oxrdfio::RdfFormat::Turtle, &server).ok()
        };
        let (plain, union) = (accepts(false), accepts(true));
        let Some(spec) = plain.as_ref().or(union.as_ref()) else {
            continue;
        };
        let spec = &spec.plan;
        let p = plan_for(
            std::slice::from_ref(&f),
            &UserSource::default(),
            Mode::Serve,
        )
        .unwrap();
        let ds = p
            .datasets
            .iter()
            .find(|d| d.name == spec.name)
            .unwrap_or_else(|| panic!("{}: no dataset {}", f.display(), spec.name));
        assert_eq!(
            ds.persistent(Mode::Serve),
            spec.persistent(Mode::Runtime),
            "{}",
            f.display()
        );
        assert_eq!(settings(ds), settings(spec), "{}", f.display());
        // a description that needs one union setting gets it
        match (plain.is_some(), union.is_some()) {
            (true, false) => assert!(!p.server.union_default_graph, "{}", f.display()),
            (false, true) => assert!(p.server.union_default_graph, "{}", f.display()),
            _ => {}
        }
        checked.push(f.strip_prefix(&root).unwrap().display().to_string());
    }
    // every other file is refused, and a build without the reasoner or SHACL also refuses
    // the example that needs it
    let expected: Vec<&str> = [
        ("examples/config-1-mem.ttl", true),
        ("examples/config-2-mem-old.ttl", true),
        (
            "examples/config-inference-2.ttl",
            cfg!(feature = "reasoning"),
        ),
        ("examples/config-shacl.ttl", cfg!(feature = "shacl")),
        ("examples/config-text-tdb2.ttl", true),
        ("examples/rdfs/config-rdfs.ttl", true),
        ("testing/FusekiBuild/config-context-path.ttl", true),
    ]
    .into_iter()
    .filter_map(|(name, accepted)| accepted.then_some(name))
    .collect();
    assert_eq!(checked, expected);
}
