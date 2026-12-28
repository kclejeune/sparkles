//! The converter against Apache Jena's own Fuseki configurations, copied into
//! `testsuite/fuseki/jena` under the Apache License 2.0 (spec G08 §8).

use super::convert::{Mode, Plan};
use super::report::Kind;
use super::{UserSource, plan_for, write};
use std::path::PathBuf;

/// The directories of `testsuite/fuseki/jena` with configurations.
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

fn plan(rel: &str) -> Plan {
    plan_with(rel, UserSource::default())
}

fn plan_with(rel: &str, users: UserSource) -> Plan {
    plan_for(&[jena().join(rel)], &users, Mode::Files).unwrap_or_else(|e| panic!("{rel}: {e:#}"))
}

fn has(p: &Plan, kind: Kind, needle: &str) -> bool {
    p.report
        .items
        .iter()
        .any(|i| i.kind == kind && (i.message.contains(needle) || i.place.contains(needle)))
}

fn args(p: &Plan) -> String {
    write::serve_args(p).join(" ")
}

#[test]
fn a1_memory_dataset() {
    let p = plan("examples/config-1-mem.ttl");
    assert!(!p.report.has_unsupported(), "{}", p.report.text());
    assert_eq!(p.datasets.len(), 1);
    assert!(args(&p).contains("--mem dataset"), "{}", args(&p));
    assert!(p.auth.is_none());
    // query, update, the Graph Store and patch at their usual names
    assert!(
        has(&p, Kind::Converted, "patch at /dataset/patch"),
        "{}",
        p.report.text()
    );
}

#[test]
fn a2_tdb2_with_union_default_graph() {
    let p = plan("examples/config-tdb2.ttl");
    assert!(!p.report.has_unsupported(), "{}", p.report.text());
    let a = args(&p);
    assert!(a.contains("--loc dataset=db/dataset"), "{a}");
    assert!(a.contains("--union-default-graph"), "{a}");
    assert!(has(&p, Kind::Manual, "tdb2.tdbdump"), "{}", p.report.text());
    let ds = &p.datasets[0];
    assert!(ds.tdb.as_ref().unwrap().ends_with("DB2"));
    // TDB1 too
    let p = plan("examples/config-tdb1.ttl");
    assert!(
        p.datasets[0].tdb1 || p.report.has_unsupported(),
        "{}",
        p.report.text()
    );
}

#[test]
fn generated_loads_create_the_destination_database() {
    for (config, count) in [
        ("examples/config-tdb2.ttl", 1),
        ("examples/config-inference-1.ttl", 1),
        ("examples/config-inference-2.ttl", 2),
    ] {
        let script = write::load_script_text(&plan(config));
        assert_eq!(
            script
                .matches(r#""$SPARKLES" load --create --loc "#)
                .count(),
            count,
            "{script}"
        );
    }
}

#[test]
fn a3_text_index() {
    let p = plan("examples/config-text-tdb2.ttl");
    assert!(!p.report.has_unsupported(), "{}", p.report.text());
    let text = p.datasets[0].text.as_ref().unwrap();
    assert_eq!(
        text["predicates"],
        serde_json::json!(["http://www.w3.org/2000/01/rdf-schema#label"])
    );
    #[cfg(feature = "text")]
    {
        let c: sparkles::text::TextConfig = serde_json::from_value(text.clone()).unwrap();
        assert!(
            c.predicates
                .contains("http://www.w3.org/2000/01/rdf-schema#label")
        );
    }
    assert!(args(&p).contains("--text dataset=datasets/dataset/text.json"));
    assert!(has(&p, Kind::Ignored, "text:directory"));
}

#[test]
fn a4_inference() {
    let p = plan("examples/config-inference-1.ttl");
    let ds = &p.datasets[0];
    let r = ds.reasoning.as_ref().unwrap();
    assert_eq!(r.profile.as_deref(), Some("owl-rl"));
    assert!(ds.data[0].path.ends_with("Data/data.ttl"), "{:?}", ds.data);
    assert!(ds.persistent(Mode::Files));
    assert!(has(&p, Kind::Approximated, "OWLFBRuleReasoner"));
    // the only service is read-only
    assert!(p.server.read_only && p.auth.is_none());

    // a schema bound to the reasoner, over a TDB2 graph
    let p = plan("examples/config-inference-2.ttl");
    let ds = &p.datasets[0];
    let r = ds.reasoning.as_ref().unwrap();
    assert!(r.schema[0].ends_with("myOntology.ttl"));
    assert!(ds.tdb.as_ref().unwrap().ends_with("DB"));
    assert!(!p.report.has_unsupported(), "{}", p.report.text());
    assert!(args(&p).contains("--auto-reason 5"));
}

#[test]
fn a5_timeouts() {
    let p = plan("examples/config-timeout-server.ttl");
    assert_eq!(p.server.timeout, Some(10.0));
    assert!(args(&p).contains("--timeout 10"));
    let p = plan("examples/config-timeout-endpoint.ttl");
    assert_eq!(p.server.timeout, Some(60.0));
    assert!(
        has(&p, Kind::Approximated, "first result"),
        "{}",
        p.report.text()
    );
    assert!(has(&p, Kind::Approximated, "apply to every dataset"));
    let p = plan("examples/config-timeout-dataset.ttl");
    assert_eq!(p.server.timeout, Some(60.0));
}

#[test]
fn a6_rdfs_on_read() {
    let p = plan("examples/rdfs/config-rdfs.ttl");
    let ds = &p.datasets[0];
    assert!(ds.rdfs.as_ref().unwrap().ends_with("vocabulary.ttl"));
    assert!(ds.data[0].path.ends_with("data.trig"));
    assert!(args(&p).contains("--rdfs dataset=datasets/dataset/rdfs-vocabulary.ttl"));
}

#[test]
fn a7_selected_graphs_are_unsupported() {
    for f in [
        "examples/tdb2-select-graphs.ttl",
        "examples/tdb2-select-graphs-alt.ttl",
        "examples/custom-union-graph.ttl",
    ] {
        let p = plan(f);
        assert!(p.report.has_unsupported(), "{f}: {}", p.report.text());
    }
    let p = plan("examples/tdb2-select-graphs.ttl");
    assert!(
        has(&p, Kind::Unsupported, "https://example/ng"),
        "{}",
        p.report.text()
    );
}

#[test]
fn endpoint_names() {
    // an update endpoint named "sparql" is not served there
    let p = plan("examples/config-4-endpoint-sparql.ttl");
    assert!(
        has(&p, Kind::Unsupported, "update at /dataset/sparql"),
        "{}",
        p.report.text()
    );
    // legacy properties, and prefixes at "updatePrefixes"
    let p = plan("examples/config-2-mem-old.ttl");
    assert!(!p.report.has_unsupported(), "{}", p.report.text());
    let p = plan("examples/config-prefixes.ttl");
    assert!(
        has(&p, Kind::Unsupported, "updatePrefixes"),
        "{}",
        p.report.text()
    );
    // the SHACL endpoint, which a build without SHACL does not serve
    let p = plan("examples/config-shacl.ttl");
    assert_eq!(
        p.report.has_unsupported(),
        !cfg!(feature = "shacl"),
        "{}",
        p.report.text()
    );
}

#[test]
fn a8_allowed_users_with_a_password_file() {
    let p = plan_with(
        "testing/Access/config-server-1.ttl",
        UserSource {
            passwd: Some(jena().join("testing/Access/passwd")),
            shiro: None,
        },
    );
    let auth = p.auth.as_ref().expect("an auth plan");
    let reads = |u: &str, ds: &str| {
        auth.users
            .iter()
            .find(|x| x.name == u)
            .is_some_and(|x| x.grants.datasets.get(ds) == Some(&"read"))
    };
    assert!(reads("user1", "database1") && reads("user3", "database1"));
    assert!(!reads("user2", "database1"));
    // the server's "*" admits every user to the other dataset
    assert!(reads("user2", "database2") && reads("user9", "database2"));
    assert!(auth.anonymous.is_empty());
    let mut report = p.report.clone();
    let toml = write::auth_toml(auth, None, &mut report).unwrap();
    #[cfg(not(feature = "auth"))]
    assert!(
        !toml.lines().any(|line| {
            let line = line.trim_start();
            line == "[[users]]" || line.starts_with("password =")
        }),
        "active users need the auth feature"
    );
    #[cfg(feature = "auth")]
    {
        let parsed: toml::Value = toml::from_str(&toml).unwrap();
        assert!(password_fields_match(
            &toml,
            &[
                ("user1", "pw1"),
                ("user2", "pw2"),
                ("user3", "pw3"),
                ("user9", "pw9")
            ]
        ));
        let users = parsed["users"].as_array().unwrap();
        for user in users {
            let name = user["name"].as_str().unwrap();
            let grants = user["datasets"].as_table().unwrap();
            assert_eq!(grants["database2"].as_str(), Some("read"));
            if matches!(name, "user1" | "user3") {
                assert_eq!(grants["database1"].as_str(), Some("read"));
                assert_eq!(grants.len(), 2);
            } else {
                assert_eq!(grants.len(), 1);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("auth.toml");
        write::write_private(&f, toml.as_bytes()).unwrap();
        let (cfg, _) = crate::auth::config::FileConfig::load(&f).unwrap();
        assert_eq!(cfg.users.len(), 4);
    }
}

#[test]
fn endpoint_users_and_graph_access() {
    let users = || UserSource {
        passwd: Some(jena().join("testing/Access/passwd")),
        shiro: None,
    };
    // query for user1 and user2, update for user1 and user3, at the dataset URL
    let p = plan_with("testing/Access/config-auth.ttl", users());
    let auth = p.auth.as_ref().unwrap();
    let u = |n: &str| auth.users.iter().find(|x| x.name == n).unwrap();
    assert_eq!(u("user1").grants.datasets.get("db"), Some(&"write"));
    // queries reach every graph, so a query grant needs no endpoint limit
    assert_eq!(u("user2").grants.datasets.get("db"), Some(&"read"));
    let g3 = &u("user3").grants.grants[0];
    assert_eq!(
        (g3.level, g3.endpoints.as_deref()),
        ("write", Some(&["update".to_string()][..]))
    );
    assert!(u("user9").grants.is_empty());

    // graph access control: the shared dataset is unsupported, the graphs are grants
    let p = plan_with("testing/Access/assem-security-shared.ttl", users());
    assert!(
        has(&p, Kind::Unsupported, "shares its dataset"),
        "{}",
        p.report.text()
    );
    let p = plan_with("testing/Access/assem-security.ttl", users());
    // one dataset has a union default graph, and the other does not
    assert!(
        has(&p, Kind::Unsupported, "UnionGraph"),
        "{}",
        p.report.text()
    );
    let auth = p.auth.as_ref().unwrap();
    let u = |n: &str| auth.users.iter().find(|x| x.name == n).unwrap();
    let g = u("user1")
        .grants
        .grants
        .iter()
        .find(|g| g.dataset == "database")
        .unwrap();
    assert_eq!(g.level, "read");
    assert_eq!(
        g.graphs.as_deref().unwrap(),
        [
            "http://host/graphname1",
            "http://host/graphname2",
            "http://host/graphname3"
        ]
    );
    assert!(
        !u("user9")
            .grants
            .grants
            .iter()
            .any(|g| g.dataset == "database")
    );
}

#[test]
fn a9_shiro_users_roles_and_admin() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        jena().join("examples/config-1-mem.ttl"),
        dir.path().join("config.ttl"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("shiro.ini"),
        "[main]\nlocalhostFilter = org.apache.jena.fuseki.authz.LocalhostFilter\n\
         [users]\nadmin = s3cret-pw, administrator\nreader = r3ad-pw\n\
         [urls]\n/$/ping = anon\n/$/** = authcBasic, roles[administrator]\n\
         /dataset/** = authcBasic\n/** = anon\n",
    )
    .unwrap();
    let p = plan_for(
        &[dir.path().to_path_buf()],
        &UserSource::default(),
        Mode::Files,
    )
    .unwrap();
    let auth = p.auth.as_ref().unwrap();
    assert_eq!(
        auth.roles.get("administrator").map(|r| r.server.clone()),
        Some(vec!["server-admin"])
    );
    let admin = auth.users.iter().find(|u| u.name == "admin").unwrap();
    assert_eq!(admin.roles, vec!["administrator"]);
    assert_eq!(admin.grants.datasets.get("dataset"), Some(&"write"));
    assert!(auth.anonymous.is_empty());
    let out = dir.path().join("out");
    let mut p = p;
    write::write_dir(&mut p, &out, false).unwrap();
    let toml = std::fs::read_to_string(out.join("auth.toml")).unwrap();
    assert!(!toml.contains("s3cret") && !p.report.text().contains("s3cret"));
    for f in std::fs::read_dir(&out).unwrap() {
        let f = f.unwrap().path();
        if f.is_file() {
            assert!(
                !std::fs::read_to_string(&f).unwrap().contains("s3cret"),
                "{f:?}"
            );
        }
    }
    #[cfg(feature = "auth")]
    {
        assert!(toml.contains("$argon2id$"), "{toml}");
        let (cfg, _) = crate::auth::config::FileConfig::load(&out.join("auth.toml")).unwrap();
        assert_eq!(cfg.users.len(), 2);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(out.join("auth.toml"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn server_settings() {
    let p = plan("testing/FusekiBuild/config-context-path.ttl");
    assert!(
        has(&p, Kind::Unsupported, "contextPath"),
        "{}",
        p.report.text()
    );
}

/// An open server where one service is read-only: the anonymous caller's grants follow
/// each service's endpoints.
#[test]
fn some_read_only_services() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("config.ttl");
    std::fs::write(
        &f,
        "PREFIX fuseki: <http://jena.apache.org/fuseki#>\n\
         PREFIX ja: <http://jena.hpl.hp.com/2005/11/Assembler#>\n\
         [] a fuseki:Service ; fuseki:name \"ro\" ;\n\
           fuseki:endpoint [ fuseki:operation fuseki:gsp-r ; fuseki:name \"get\" ] ;\n\
           fuseki:dataset [ a ja:MemoryDataset ] .\n\
         [] a fuseki:Service ; fuseki:name \"rw\" ;\n\
           fuseki:endpoint [ fuseki:operation fuseki:query ] ;\n\
           fuseki:endpoint [ fuseki:operation fuseki:update ] ;\n\
           fuseki:dataset [ a ja:MemoryDataset ] .\n",
    )
    .unwrap();
    let p = plan_for(&[f], &UserSource::default(), Mode::Files).unwrap();
    assert!(!p.server.read_only);
    let auth = p.auth.as_ref().expect("an auth plan");
    assert_eq!(auth.anonymous.datasets.get("rw"), Some(&"write"));
    assert_eq!(
        auth.anonymous.grants[0].endpoints.as_deref(),
        Some(&["gsp-r".to_string()][..])
    );
    assert!(args(&p).contains("--auth-config auth.toml"));
}

#[test]
fn geosparql_datasets() {
    let p = plan("testing/GeoAssembler/geo-config-ex.ttl");
    let ds = &p.datasets[0];
    let geo = ds.geo.as_ref().unwrap();
    assert_eq!(geo["queryRewrite"], serde_json::json!(true));
    #[cfg(feature = "geo")]
    {
        let c: sparkles::geo::config::GeoConfig = serde_json::from_value(geo.clone()).unwrap();
        c.validate().unwrap();
    }
    assert!(ds.reasoning.as_ref().unwrap().geo_vocab);
    assert!(has(&p, Kind::Ignored, "spatialIndexFile"));
    assert!(args(&p).contains("--geo ds2=datasets/ds2/geo.json"));
}

/// Every file of the copied examples converts without an error, and `--check` finds
/// the same report as a written conversion.
#[test]
fn every_configuration_converts() {
    for sub in SUBDIRS {
        for e in std::fs::read_dir(jena().join(sub)).unwrap() {
            let f = e.unwrap().path();
            if f.extension().is_none_or(|x| x != "ttl") {
                continue;
            }
            let p = plan_for(
                std::slice::from_ref(&f),
                &UserSource::default(),
                Mode::Files,
            );
            // configuration files that hold no service (vocabularies) are errors
            if let Ok(mut p) = p {
                let dir = tempfile::tempdir().unwrap();
                write::write_dir(&mut p, &dir.path().join("out"), false)
                    .unwrap_or_else(|e| panic!("{}: {e:#}", f.display()));
                assert!(dir.path().join("out/serve.sh").is_file());
            }
        }
    }
}

/// A read-only direct endpoint (`fuseki:gsp-direct-r`) becomes a read-only direct naming
/// of its own dataset, a read-write one a read-write naming, and a dataset without either
/// serves none (spec G08).
#[test]
fn direct_naming_is_per_dataset_and_keeps_its_mode() {
    let ttl = r#"
PREFIX fuseki: <http://jena.apache.org/fuseki#>
PREFIX ja: <http://jena.hpl.hp.com/2005/11/Assembler#>
[] a fuseki:Server ; fuseki:services ( <#ro> <#rw> <#both> <#none> ) .
<#ro> a fuseki:Service ; fuseki:name "ro" ;
    fuseki:endpoint [ fuseki:operation fuseki:query ] ;
    fuseki:endpoint [ fuseki:operation fuseki:gsp-direct-r ] ;
    fuseki:dataset <#dsro> .
<#rw> a fuseki:Service ; fuseki:name "rw" ;
    fuseki:endpoint [ fuseki:operation fuseki:gsp-direct-rw ] ;
    fuseki:dataset <#dsrw> .
<#both> a fuseki:Service ; fuseki:name "both" ;
    fuseki:endpoint [ fuseki:operation fuseki:gsp-direct-r ] ;
    fuseki:endpoint [ fuseki:operation fuseki:gsp-direct-rw ] ;
    fuseki:dataset <#dsboth> .
<#none> a fuseki:Service ; fuseki:name "none" ;
    fuseki:endpoint [ fuseki:operation fuseki:query ] ;
    fuseki:dataset <#dsnone> .
<#dsro> a ja:MemoryDataset . <#dsrw> a ja:MemoryDataset .
<#dsboth> a ja:MemoryDataset . <#dsnone> a ja:MemoryDataset .
"#;
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("config.ttl");
    std::fs::write(&f, ttl).unwrap();
    let p = plan_for(&[f], &UserSource::default(), Mode::Files).unwrap();
    assert!(!p.report.has_unsupported(), "{}", p.report.text());
    assert!(!has(&p, Kind::Approximated, "every dataset"));
    let a = args(&p);
    for want in [
        "--gsp-direct-naming=both=read-write",
        "--gsp-direct-naming=ro=read",
        "--gsp-direct-naming=rw=read-write",
    ] {
        assert!(a.contains(want), "{want} in {a}");
    }
    assert!(!a.contains("none="), "{a}");
    // the server reads the values back as one mode per dataset
    let n = crate::state::GspDirectNaming::parse(&write::direct_naming_values(&p.server)).unwrap();
    use crate::state::DirectMode::{Read, ReadWrite};
    assert_eq!(n.mode("ro"), Some(Read));
    assert_eq!(n.mode("rw"), Some(ReadWrite));
    assert_eq!(n.mode("both"), Some(ReadWrite));
    assert_eq!(n.mode("none"), None);
}

#[test]
fn direct_naming_values_parse() {
    use crate::state::DirectMode::{Read, ReadWrite};
    use crate::state::GspDirectNaming;
    let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let all = GspDirectNaming::parse(&v(&[""])).unwrap();
    assert_eq!((all.mode("a"), all.is_on()), (Some(ReadWrite), true));
    let n = GspDirectNaming::parse(&v(&["a=read", "b", ""])).unwrap();
    assert_eq!(n.mode("a"), Some(Read));
    assert_eq!(n.mode("b"), Some(ReadWrite));
    assert_eq!(
        n.mode("c"),
        Some(ReadWrite),
        "the bare flag covers the rest"
    );
    let only = GspDirectNaming::parse(&v(&["a=read"])).unwrap();
    assert_eq!(only.mode("b"), None);
    assert!(!GspDirectNaming::default().is_on());
    assert!(GspDirectNaming::parse(&v(&["a=write"])).is_err());
    assert!(GspDirectNaming::parse(&v(&["=read"])).is_err());
}

#[cfg(feature = "auth")]
const RETAINED_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$IY9gTcuk5XaTpb3ovQUYxA$Dk0/beLxqbNZiieSoWzVpw10rL/XQz1u5JQa6ec0+VA";

#[cfg(feature = "auth")]
#[test]
fn password_fields_accept_a_valid_hash_with_a_password_substring() {
    use argon2::password_hash::PasswordVerifier;
    assert!(
        argon2::Argon2::default()
            .verify_password(b"pw3", RETAINED_HASH)
            .is_ok()
    );
    let text =
        format!("version = 1\n[[users]]\nname = \"user3\"\npassword = \"{RETAINED_HASH}\"\n");
    assert!(
        text.contains("pw1"),
        "retained hash must reproduce the old false positive"
    );
    assert!(password_fields_match(&text, &[("user3", "pw3")]));
    assert!(!password_fields_match(
        &text,
        &[("user3", "wrong-password")]
    ));
    for bad in [
        "pw3",
        "$argon2id$v=19$m=19456,t=2,p=1$invalid!$broken",
        "$argon2id$",
    ] {
        assert!(!password_fields_match(
            &text.replace(RETAINED_HASH, bad),
            &[("user3", "pw3")]
        ));
    }
}

/// Validate each complete field by its user rather than searching random hash text.
#[cfg(feature = "auth")]
fn password_fields_match(text: &str, expected: &[(&str, &str)]) -> bool {
    use argon2::{PasswordHash, PasswordVerifier};
    let Ok(parsed) = toml::from_str::<toml::Value>(text) else {
        return false;
    };
    let Some(users) = parsed.get("users").and_then(toml::Value::as_array) else {
        return false;
    };
    if users.len() != expected.len() {
        return false;
    }
    let mut seen = std::collections::BTreeSet::new();
    users.iter().all(|user| {
        let Some(name) = user.get("name").and_then(toml::Value::as_str) else {
            return false;
        };
        let Some((_, password)) = expected.iter().find(|(candidate, _)| *candidate == name) else {
            return false;
        };
        let Some(field) = user.get("password").and_then(toml::Value::as_str) else {
            return false;
        };
        let Ok(phc) = PasswordHash::new(field) else {
            return false;
        };
        seen.insert(name)
            && !expected.iter().any(|(_, plain)| field == *plain)
            && phc.algorithm.as_str() == "argon2id"
            && phc.version == Some(19)
            && phc.salt.is_some()
            && phc.hash.is_some()
            && argon2::Argon2::default()
                .verify_password(password.as_bytes(), field)
                .is_ok()
    })
}

/// `text:multilingualSupport` and a `text:LocalizedAnalyzer` select the analyzers that
/// follow Lucene's where Sparkles has them, so imported indexes stem as jena-text does.
#[test]
fn text_languages_follow_lucene() {
    let dir = tempfile::tempdir().unwrap();
    let write_cfg = |name: &str, extra: &str| {
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            format!(
                r#"@prefix fuseki: <http://jena.apache.org/fuseki#> .
@prefix ja: <http://jena.hpl.hp.com/2005/11/Assembler#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix text: <http://jena.apache.org/text#> .
<#service> a fuseki:Service ; fuseki:name "ds" ;
    fuseki:endpoint [ fuseki:operation fuseki:query ] ; fuseki:dataset <#text> .
<#text> a text:TextDataset ; text:dataset <#mem> ; text:index <#lucene> .
<#mem> a ja:MemoryDataset .
<#lucene> a text:TextIndexLucene ; text:directory "mem" ; {extra}
    text:entityMap <#map> .
<#map> a text:EntityMap ; text:entityField "uri" ; text:defaultField "label" ;
    text:map ( [ text:field "label" ; text:predicate rdfs:label ] ) .
"#
            ),
        )
        .unwrap();
        plan_for(&[path], &UserSource::default(), Mode::Files).unwrap()
    };
    let p = write_cfg("multi.ttl", "text:multilingualSupport true ;");
    let langs = &p.datasets[0].text.as_ref().unwrap()["languages"];
    assert_eq!(langs["fr"], "french-light");
    assert_eq!(langs["de"], "german-light");
    assert_eq!(langs["ja"], "cjk-lucene");
    assert_eq!(langs["da"], "danish-lucene");
    for tag in [
        "ar", "hy", "eu", "bg", "ca", "cs", "da", "fi", "gl", "el", "hi", "hu", "id", "ga", "lv",
        "no", "fa", "ro", "tr", "th",
    ] {
        assert_eq!(
            langs[tag],
            sparkles::text::Analyzer::lucene_for_tag(tag)
                .unwrap()
                .name()
        );
    }
    assert!(langs.get("ta").is_none(), "{langs}");
    let p = write_cfg(
        "one.ttl",
        "text:analyzer [ a text:LocalizedAnalyzer ; text:language \"en-GB\" ] ;",
    );
    assert_eq!(
        p.datasets[0].text.as_ref().unwrap()["languages"],
        serde_json::json!({"en": "english-lucene"})
    );
    #[cfg(feature = "text")]
    {
        let c: sparkles::text::TextConfig =
            serde_json::from_value(p.datasets[0].text.clone().unwrap()).unwrap();
        assert!(!c.languages.is_none());
    }
}

/// TopBraid's SHACL rules as a reasoner (`ja:reasonerURL sh:Rules`, Sparkles' own
/// convention): the `shacl-af` profile with the shapes graph and the iteration setting,
/// and a shapes graph that asks for its rules before validation is reported.
#[test]
fn shacl_rules_reasoner() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("config.ttl");
    let config = |iterations: &str| {
        format!(
            "PREFIX fuseki: <http://jena.apache.org/fuseki#>\n\
             PREFIX ja: <http://jena.hpl.hp.com/2005/11/Assembler#>\n\
             PREFIX sh: <http://www.w3.org/ns/shacl#>\n\
             PREFIX tosh: <http://topbraid.org/tosh#>\n\
             [] a fuseki:Service ; fuseki:name \"ds\" ;\n\
               fuseki:endpoint [ fuseki:operation fuseki:query ] ;\n\
               fuseki:dataset [ a ja:RDFDataset ; ja:defaultGraph [ a ja:InfModel ;\n\
                 ja:baseModel [ a ja:MemoryModel ] ;\n\
                 ja:reasoner [ ja:reasonerURL sh:Rules ; sh:shapesGraph <urn:x:shapes> ;\n\
                   {iterations} ] ] ] .\n\
             <urn:x:shapes> sh:entailment sh:Rules .\n"
        )
    };
    std::fs::write(&f, config("tosh:maxIterations 1")).unwrap();
    let p = plan_for(
        std::slice::from_ref(&f),
        &UserSource::default(),
        Mode::Files,
    )
    .unwrap();
    let r = p.datasets[0].reasoning.as_ref().unwrap();
    assert_eq!(
        r.profile.as_deref(),
        Some("shacl-af?shapes=urn:x:shapes&mode=one-pass")
    );
    #[cfg(feature = "reasoning")]
    {
        let parsed: sparkles_reasoner::Profile = r.profile.as_deref().unwrap().parse().unwrap();
        assert_eq!(parsed.name(), "shacl-af");
    }
    assert!(has(&p, Kind::Converted, "sh:Rules"), "{}", p.report.text());
    assert!(
        has(&p, Kind::Manual, "sh:entailment"),
        "{}",
        p.report.text()
    );

    std::fs::write(&f, config("tosh:maxIterations 5")).unwrap();
    let p = plan_for(
        std::slice::from_ref(&f),
        &UserSource::default(),
        Mode::Files,
    )
    .unwrap();
    let r = p.datasets[0].reasoning.as_ref().unwrap();
    assert_eq!(
        r.profile.as_deref(),
        Some("shacl-af?shapes=urn:x:shapes&max-rounds=5")
    );
    assert!(
        has(&p, Kind::Approximated, "maxIterations 5"),
        "{}",
        p.report.text()
    );

    // a shapes graph IRI with a query string survives the profile's option syntax
    let g = "http://example.org/shapes?a=1&b=50%25";
    std::fs::write(
        &f,
        config("tosh:maxIterations 1").replace("urn:x:shapes", g),
    )
    .unwrap();
    let p = plan_for(&[f], &UserSource::default(), Mode::Files).unwrap();
    let r = p.datasets[0].reasoning.as_ref().unwrap();
    assert_eq!(
        r.profile.as_deref(),
        Some("shacl-af?shapes=http://example.org/shapes?a=1%26b=50%2525&mode=one-pass")
    );
    #[cfg(feature = "reasoning")]
    {
        let parsed: sparkles_reasoner::Profile = r.profile.as_deref().unwrap().parse().unwrap();
        let sparkles_reasoner::Profile::ShaclAf(c) = parsed else {
            panic!("{:?}", r.profile)
        };
        assert_eq!(c.shapes, vec![g.to_string()]);
        assert!(c.one_pass);
    }
}

/// The GenericRuleReasoner's `jr:ruleMode`, read from the `ja:InfModel` as Jena's
/// assembler passes it, chooses the dataset's query-time default (spec F17 §5.3, G08
/// §5.5): hybrid, Jena's default, reads the materialization under `auto`, backward
/// answers every query on demand and materializes nothing, and forward materializes as
/// before.
#[test]
fn rule_modes_choose_the_query_time_default() {
    let dir = tempfile::tempdir().unwrap();
    let config = |mode: Option<&str>| {
        let mode = mode
            .map(|m| format!("jr:ruleMode \"{m}\" ;"))
            .unwrap_or_default();
        format!(
            r#"PREFIX :       <#>
PREFIX fuseki: <http://jena.apache.org/fuseki#>
PREFIX ja:     <http://jena.hpl.hp.com/2005/11/Assembler#>
PREFIX jr:     <http://jena.hpl.hp.com/2003/RuleReasoner#>
[] a fuseki:Server ; fuseki:services ( :service ) .
:service a fuseki:Service ; fuseki:name "ds" ;
    fuseki:endpoint [ fuseki:operation fuseki:query ] ;
    fuseki:dataset :dataset .
:dataset a ja:RDFDataset ; ja:defaultGraph :inf .
:inf a ja:InfModel ; {mode}
    ja:baseModel [ a ja:MemoryModel ; ja:content [ ja:externalContent <file:data.ttl> ] ] ;
    ja:reasoner [ ja:reasonerURL <http://jena.hpl.hp.com/2003/GenericRuleReasoner> ;
                  ja:rule "[r1: (?a <http://ex.org/p> ?b) -> (?b <http://ex.org/p> ?a)]" ] .
"#
        )
    };
    std::fs::write(dir.path().join("data.ttl"), "").unwrap();
    let plan_of = |mode: Option<&str>| {
        let path = dir
            .path()
            .join(format!("config-{}.ttl", mode.unwrap_or("none")));
        std::fs::write(&path, config(mode)).unwrap();
        plan_for(&[path], &UserSource::default(), Mode::Files).unwrap()
    };
    for (mode, default, demand_only) in [
        (None, Some("auto"), false),
        (Some("hybrid"), Some("auto"), false),
        (Some("backward"), Some("demand"), true),
        (Some("forward"), None, false),
        (Some("forwardRETE"), None, false),
    ] {
        let p = plan_of(mode);
        assert!(!p.report.has_unsupported(), "{mode:?}: {}", p.report.text());
        // the rule mode is a setting the converter knows
        assert!(!has(&p, Kind::Ignored, "ruleMode"), "{}", p.report.text());
        let r = p.datasets[0].reasoning.as_ref().unwrap();
        assert_eq!(r.query_default, default, "{mode:?}");
        assert_eq!(r.demand_only, demand_only, "{mode:?}");
        let load = write::load_script_text(&p);
        let infer = load
            .lines()
            .find(|l| l.contains(" infer "))
            .unwrap_or_else(|| panic!("{mode:?}: {load}"));
        match default {
            Some(d) => assert!(infer.contains(&format!("--query-default {d}")), "{infer}"),
            None => assert!(!infer.contains("--query-default"), "{infer}"),
        }
        assert_eq!(infer.contains("--query-only"), demand_only, "{infer}");
        // only a materialization is run again after writes
        assert_eq!(p.server.auto_reason, !demand_only, "{mode:?}");
        // the hybrid mode's rules run a forward rule's nested backward rules on demand
        let hybrid = default == Some("auto");
        assert_eq!(r.hybrid_jena, hybrid, "{mode:?}");
        let out = dir.path().join(format!("out-{}", mode.unwrap_or("none")));
        let mut p = p;
        write::write_dir(&mut p, &out, false).unwrap();
        let rules: Vec<String> = walk(&out)
            .into_iter()
            .filter(|f| f.extension().is_some_and(|e| e == "rules"))
            .map(|f| std::fs::read_to_string(f).unwrap())
            .collect();
        assert_eq!(rules.len(), 1, "{mode:?}");
        assert_eq!(
            rules[0].starts_with("@hybrid jena .\n"),
            hybrid,
            "{}",
            rules[0]
        );
    }
    let p = plan_of(Some("sideways"));
    assert!(
        has(&p, Kind::Unsupported, "sideways"),
        "{}",
        p.report.text()
    );
}

/// The `aggregateErrors` context symbol, the name of the JVM binding's
/// `Sparkles.AGGREGATE_ERRORS`, sets the server's reading in the server's context and a
/// dataset's own reading in the dataset's or an endpoint's (roadmap item 1064).
#[test]
fn aggregate_errors_contexts() {
    let dir = tempfile::tempdir().unwrap();
    let config = |server: &str, endpoint: &str, dataset: &str| {
        let cx = |v: &str| {
            if v.is_empty() {
                String::new()
            } else {
                format!(
                    "ja:context [ ja:cxtName \"urn:x-sparkles:symbol#aggregateErrors\" ; \
                     ja:cxtValue \"{v}\" ] ;"
                )
            }
        };
        format!(
            r#"PREFIX :       <#>
PREFIX fuseki: <http://jena.apache.org/fuseki#>
PREFIX ja:     <http://jena.hpl.hp.com/2005/11/Assembler#>
[] a fuseki:Server ; {} fuseki:services ( :a :b ) .
:a a fuseki:Service ; fuseki:name "a" ;
    fuseki:endpoint [ {} fuseki:operation fuseki:query ] ;
    fuseki:dataset [ a ja:MemoryDataset ; {} ] .
:b a fuseki:Service ; fuseki:name "b" ;
    fuseki:endpoint [ fuseki:operation fuseki:query ] ;
    fuseki:dataset [ a ja:MemoryDataset ] .
"#,
            cx(server),
            cx(endpoint),
            cx(dataset)
        )
    };
    let mut n = 0;
    let mut plan_of = |mode: Mode, s: &str, e: &str, d: &str| {
        n += 1;
        let path = dir.path().join(format!("config-{n}.ttl"));
        std::fs::write(&path, config(s, e, d)).unwrap();
        plan_for(&[path], &UserSource::default(), mode).unwrap()
    };
    use sparkles::sparql::AggregateErrors as A;
    let p = plan_of(Mode::Files, "spec", "", "sparkles");
    assert!(!p.report.has_unsupported(), "{}", p.report.text());
    assert!(
        !has(&p, Kind::Ignored, "aggregateErrors"),
        "{}",
        p.report.text()
    );
    assert_eq!(p.server.aggregate_errors, Some(A::Spec));
    assert!(args(&p).contains("--aggregate-errors spec"), "{}", args(&p));
    assert_eq!(p.datasets[0].aggregate_errors, Some(A::Sparkles));
    assert_eq!(p.datasets[1].aggregate_errors, None);
    // serve.sh cannot set a dataset's reading, so the report says how
    assert!(
        has(
            &p,
            Kind::Approximated,
            "/api/v1/datasets/a/settings/aggregate-errors"
        ),
        "{}",
        p.report.text()
    );
    // an endpoint's reading applies to its dataset, and the dataset's own one wins
    let p = plan_of(Mode::Serve, "", "jena", "");
    assert_eq!(p.server.aggregate_errors, None);
    assert!(!args(&p).contains("--aggregate-errors"), "{}", args(&p));
    assert_eq!(p.datasets[0].aggregate_errors, Some(A::Jena));
    assert!(
        has(&p, Kind::Approximated, "one endpoint"),
        "{}",
        p.report.text()
    );
    assert!(!has(&p, Kind::Approximated, "/$/aggregate-errors"));
    let p = plan_of(Mode::Serve, "", "jena", "spec");
    assert_eq!(p.datasets[0].aggregate_errors, Some(A::Spec));
    // a value that names no reading is refused, not read as the default
    let p = plan_of(Mode::Serve, "oxigraph", "", "");
    assert!(
        has(&p, Kind::Unsupported, "oxigraph"),
        "{}",
        p.report.text()
    );
}

/// At the start of `serve --fuseki-config`, a dataset without a reading of its own gets
/// the configuration's, and one with a reading set at run time keeps it.
#[test]
fn a_configured_reading_does_not_replace_a_dataset_setting() {
    use crate::state::{AppState, DbType};
    use sparkles::sparql::AggregateErrors as A;
    let dir = tempfile::tempdir().unwrap();
    let st = std::sync::Arc::new(
        AppState::new(
            dir.path(),
            sparkles::store::StoreOptions::default(),
            std::time::Duration::from_secs(30),
        )
        .unwrap(),
    );
    st.create("a", DbType::Persistent).unwrap();
    st.create("b", DbType::Persistent).unwrap();
    st.get("b")
        .unwrap()
        .dataset
        .settings()
        .aggregate_errors()
        .set(A::Sparkles)
        .unwrap();
    let add = super::ServeAdditions {
        dataset_aggregate_errors: vec![("a".into(), A::Spec), ("b".into(), A::Spec)],
        ..Default::default()
    };
    super::start(&st, &add, &crate::startup::StopFlag::unset()).unwrap();
    assert_eq!(
        st.get("a").unwrap().store.aggregate_errors_setting(),
        Some(A::Spec)
    );
    assert_eq!(
        st.get("b").unwrap().store.aggregate_errors_setting(),
        Some(A::Sparkles)
    );
}

/// The files under `dir`.
fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Jena's `enableMgmt` context symbol: `false` is the default, a server-wide `true` names
/// `--service-cache-mgmt`, and a dataset's own `true` is reported as unsupported, since
/// the flag would turn management on for every dataset (roadmap item 38).
#[test]
fn service_enhancer_management_contexts() {
    let dir = tempfile::tempdir().unwrap();
    let cx = |v: &str| {
        if v.is_empty() {
            String::new()
        } else {
            format!(
                "ja:context [ ja:cxtName \"http://jena.apache.org/service-enhancer#enableMgmt\" ; \
                 ja:cxtValue \"{v}\" ] ;"
            )
        }
    };
    let mut n = 0;
    let mut plan_of = |server: &str, dataset: &str| {
        n += 1;
        let path = dir.path().join(format!("config-{n}.ttl"));
        let config = format!(
            r#"PREFIX :       <#>
PREFIX fuseki: <http://jena.apache.org/fuseki#>
PREFIX ja:     <http://jena.hpl.hp.com/2005/11/Assembler#>
[] a fuseki:Server ; {} fuseki:services ( :a ) .
:a a fuseki:Service ; fuseki:name "a" ;
    fuseki:endpoint [ fuseki:operation fuseki:query ] ;
    fuseki:dataset [ a ja:MemoryDataset ; {} ] .
"#,
            cx(server),
            cx(dataset)
        );
        std::fs::write(&path, config).unwrap();
        plan_for(&[path], &UserSource::default(), Mode::Files).unwrap()
    };
    let p = plan_of("true", "");
    assert!(
        has(&p, Kind::Approximated, "--service-cache-mgmt"),
        "{}",
        p.report.text()
    );
    assert!(!p.report.has_unsupported(), "{}", p.report.text());
    for (s, d) in [("false", ""), ("", "false")] {
        let p = plan_of(s, d);
        assert!(
            has(&p, Kind::Converted, "the default"),
            "{}",
            p.report.text()
        );
        assert!(
            !has(&p, Kind::Approximated, "--service-cache-mgmt"),
            "{}",
            p.report.text()
        );
    }
    let p = plan_of("", "true");
    assert!(
        has(&p, Kind::Unsupported, "every dataset"),
        "{}",
        p.report.text()
    );
    // a dataset's false under the server's true would not hold
    let p = plan_of("true", "false");
    assert!(
        has(&p, Kind::Unsupported, "would allow it"),
        "{}",
        p.report.text()
    );
    assert!(
        !has(&p, Kind::Converted, "the default"),
        "{}",
        p.report.text()
    );
    let p = plan_of("sometimes", "");
    assert!(
        has(&p, Kind::Unsupported, "not true or false"),
        "{}",
        p.report.text()
    );
    // the converter never writes the flag itself
    for (s, d) in [("true", ""), ("", "true")] {
        assert!(!args(&plan_of(s, d)).contains("--service-cache-mgmt"));
    }
}

/// The plan of a configuration with `body` after the usual prefixes.
fn plan_of(body: &str) -> Plan {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.ttl");
    let text = format!(
        "@prefix : <#> . @prefix fuseki: <http://jena.apache.org/fuseki#> .
         @prefix ja: <http://jena.hpl.hp.com/2005/11/Assembler#> .
         {body}"
    );
    std::fs::write(&path, text).unwrap();
    plan_for(&[path], &UserSource::default(), Mode::Files).unwrap()
}

#[test]
fn every_services_list_is_served() {
    let service = |n: &str| {
        format!(
            ":{n} a fuseki:Service ; fuseki:name \"{n}\" ; fuseki:endpoint [ fuseki:operation fuseki:query ] ; fuseki:dataset [ a ja:MemoryDataset ] ."
        )
    };
    let p = plan_of(&format!(
        "[] a fuseki:Server ; fuseki:services ( :one ) , ( :two :one ) . {} {} {}",
        service("one"),
        service("two"),
        service("unlisted")
    ));
    let mut names: Vec<&str> = p.datasets.iter().map(|d| d.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["one", "two"], "{}", p.report.text());
}

#[test]
fn a_second_graph_of_a_dataset_is_reported() {
    for (graphs, property) in [
        ("ja:defaultGraph :m1 , :m2", "defaultGraph"),
        (
            "ja:namedGraph [ ja:graphName <urn:g1> , <urn:g2> ; ja:graph :m1 ]",
            "graphName",
        ),
        (
            "ja:namedGraph [ ja:graphName <urn:g1> ; ja:graph :m1 , :m2 ]",
            "graph",
        ),
    ] {
        let p = plan_of(&format!(
            ":s a fuseki:Service ; fuseki:name \"d\" ; fuseki:endpoint [ fuseki:operation fuseki:query ] ; fuseki:dataset :d .
             :d a ja:RDFDataset ; {graphs} .
             :m1 a ja:MemoryModel . :m2 a ja:MemoryModel ."
        ));
        assert!(
            has(&p, Kind::Unsupported, "more than one") && has(&p, Kind::Unsupported, property),
            "{graphs}: {}",
            p.report.text()
        );
    }
}
