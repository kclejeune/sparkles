//! Fuseki configuration converter agreement with `POST /$/datasets` assembler parsing.

use crate::fuseki::assembler;
use sparkles_runtime::fuseki_config::{UserSource, convert::Mode, plan_for};
use sparkles_runtime::state::{DbType, GspDirectNaming};
use std::path::PathBuf;

const SUBDIRS: [&str; 6] = [
    "examples",
    "examples/rdfs",
    "testing/Access",
    "testing/FusekiBuild",
    "testing/GeoAssembler",
    "testing/Shiro",
];

fn jena() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/fuseki/jena")
}

/// A10: where the assembler bodies of `POST /$/datasets` accept a description, the
/// converter makes a dataset of the same name and type.
#[test]
fn a10_agrees_with_assembler_bodies() {
    let mut checked = 0;
    let mut files: Vec<PathBuf> = Vec::new();
    for sub in SUBDIRS {
        for e in std::fs::read_dir(jena().join(sub)).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "ttl") {
                files.push(p);
            }
        }
    }
    files.sort();
    for f in files {
        let body = std::fs::read(&f).unwrap();
        let accepts = |union: bool| {
            let server = assembler::Server {
                union_default_graph: union,
                gsp_direct_naming: &GspDirectNaming::OFF,
            };
            assembler::parse(&body, oxrdfio::RdfFormat::Turtle, &server).ok()
        };
        let (plain, union) = (accepts(false), accepts(true));
        let Some(spec) = plain.as_ref().or(union.as_ref()) else {
            continue;
        };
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
            spec.kind == DbType::Persistent,
            "{}",
            f.display()
        );
        // a description that needs one union setting gets it
        match (plain.is_some(), union.is_some()) {
            (true, false) => assert!(!p.server.union_default_graph, "{}", f.display()),
            (false, true) => assert!(p.server.union_default_graph, "{}", f.display()),
            _ => {}
        }
        checked += 1;
    }
    eprintln!("compared {checked} configurations");
    // the SHACL example is refused by the assembler in a build without SHACL
    let least = if cfg!(feature = "shacl") { 5 } else { 4 };
    assert!(checked >= least, "only {checked} configurations compared");
}
