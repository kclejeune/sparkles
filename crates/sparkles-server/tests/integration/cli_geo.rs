//! `sparkles geo-index`: enable, status, reconfigure, rebuild and disable a database's
//! spatial index, run as the real binary; `sparkles check` and `clone` with `geo.json`.

use crate::common;
use serde_json::Value as J;
use std::path::Path;
use std::process::Output;

const FIXTURE: &str = r#"
@prefix ex: <http://example.org/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
ex:gA geo:asWKT "POLYGON((0 0, 10 0, 10 10, 0 10, 0 0))"^^geo:wktLiteral .
ex:g1 geo:asWKT "POINT(2 2)"^^geo:wktLiteral .
ex:g2 geo:asWKT "<http://www.opengis.net/def/crs/EPSG/0/4326> POINT(2 12)"^^geo:wktLiteral .
ex:gX geo:asWKT "POINT(1)"^^geo:wktLiteral .
"#;

#[track_caller]
fn expect(args: &[&str], code: i32) -> Output {
    common::expect_exit(common::cli().args(args), code, args)
}

#[cfg_attr(not(feature = "geo"), allow(dead_code))]
fn status(db: &str) -> J {
    let o = expect(&["index", "geo", "status", "--store", db], 0);
    serde_json::from_slice(&o.stdout).unwrap()
}

#[cfg_attr(not(feature = "geo"), allow(dead_code))]
fn total(s: &J) -> u64 {
    ["base", "overlay", "tail"]
        .iter()
        .map(|p| s["rows"][p].as_u64().unwrap())
        .sum()
}

fn load(dir: &Path) -> String {
    let data = dir.join("data.ttl");
    std::fs::write(&data, FIXTURE).unwrap();
    let db = dir.join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    db
}

#[cfg(feature = "geo")]
#[test]
fn geo_index_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let db = load(dir.path());
    assert_eq!(status(&db), serde_json::json!({ "enabled": false }));
    // enable with the defaults: the status goes to stderr
    let o = expect(&["index", "geo", "build", "--store", &db], 0);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("3 rows") && err.contains("ready"), "{err}");
    assert!(Path::new(&db).join("geo.json").exists());
    // a fresh process builds the index when it opens the database, and reports it built
    let s = status(&db);
    assert_eq!(
        (s["enabled"].as_bool(), s["state"].as_str()),
        (Some(true), Some("ready"))
    );
    assert_eq!((total(&s), s["literals"].as_u64()), (3, Some(3)));
    assert_eq!(s["skipped"]["malformed"], 1);
    // reconfigure, rebuild
    expect(
        &[
            "index",
            "geo",
            "build",
            "--store",
            &db,
            "--distance",
            "haversine",
        ],
        0,
    );
    assert_eq!(status(&db)["config"]["distance"], "haversine");
    let o = expect(
        &[
            "index",
            "geo",
            "build",
            "--store",
            &db,
            "--distance",
            "flat",
        ],
        1,
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("--distance flat"));
    expect(&["index", "geo", "rebuild", "--store", &db], 0);
    let s = status(&db);
    assert_eq!((s["state"].as_str(), total(&s)), (Some("ready"), 3));
    assert_eq!(s["config"]["distance"], "haversine");
    // only these predicates
    expect(
        &[
            "index",
            "geo",
            "build",
            "--store",
            &db,
            "--predicate",
            "http://www.opengis.net/ont/geosparql#asGeoJSON",
        ],
        0,
    );
    assert_eq!(total(&status(&db)), 0);
    // check validates geo.json; clone copies it
    let o = expect(
        &["dataset", "verify", "--store", &db, "--format", "json"],
        0,
    );
    let report: J = serde_json::from_slice(&o.stdout).unwrap();
    let geo = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "geo")
        .unwrap_or_else(|| panic!("{report}"));
    assert_eq!(geo["status"], "ok", "{geo}");
    let copy = dir.path().join("copy");
    expect(
        &[
            "dataset",
            "clone",
            "--store",
            &db,
            "--to",
            copy.to_str().unwrap(),
        ],
        0,
    );
    assert!(copy.join("geo.json").exists());
    // a broken geo.json is an error of check
    std::fs::write(Path::new(&db).join("geo.json"), br#"{"maxVertices":0}"#).unwrap();
    let o = expect(
        &["dataset", "verify", "--store", &db, "--format", "json"],
        1,
    );
    assert!(String::from_utf8_lossy(&o.stdout).contains("maxVertices"));
    std::fs::write(Path::new(&db).join("geo.json"), b"{}").unwrap();
    // disable
    expect(&["index", "geo", "disable", "--yes", "--store", &db], 0);
    assert!(!Path::new(&db).join("geo.json").exists());
    assert_eq!(status(&db)["enabled"], false);
}

#[cfg(not(feature = "geo"))]
#[test]
fn geo_index_needs_the_feature() {
    let dir = tempfile::tempdir().unwrap();
    let db = load(dir.path());
    let o = expect(&["index", "geo", "build", "--store", &db], 2);
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .contains("built without GeoSPARQL (cargo feature \"geo\")")
    );
}

#[test]
fn serve_registers_grids_before_crs_definitions() {
    let dir = tempfile::tempdir().unwrap();
    let grids = dir.path().join("missing-grids");
    let crs = dir.path().join("missing-definitions");
    let output = expect(
        &[
            "--geo-crs",
            crs.to_str().unwrap(),
            "serve",
            "--geo-grids",
            grids.to_str().unwrap(),
        ],
        1,
    );
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("--geo-grids") && err.contains("missing-grids"),
        "{err}"
    );
}
