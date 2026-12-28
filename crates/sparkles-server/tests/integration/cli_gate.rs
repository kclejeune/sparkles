//! `sparkles branch gate` and the gate options of `sparkles merge` as the real binary
//! (spec C31): required suites, run history and administrator overrides, on a local
//! directory and against a server with authentication.

use crate::common::{self, run_local as run, stderr as err, stdout as out};

use serde_json::Value as J;
use std::path::Path;
use std::process::Output;

const SUITE: &str = "urn:example:release";
const CHECK: &str = "urn:example:release#no-bad";

/// A database `db` whose `main` holds the suite and whose branch `dev` fails it.
fn fixture(dir: &Path) {
    let ds = sparkles::Dataset::open(dir.join("db")).unwrap();
    ds.update(&format!(
        "PREFIX chk: <urn:x-sparkles:checks#>
         INSERT DATA {{ <urn:a> <urn:p> <urn:o> . GRAPH <{SUITE}> {{
           <{SUITE}> a chk:Suite ; chk:check <{CHECK}> .
           <{CHECK}> a chk:QueryCheck ; chk:query \"SELECT ?s WHERE {{ ?s a <urn:Bad> }}\" .
         }} }}"
    ))
    .unwrap();
    ds.create_branch("dev", &Default::default()).unwrap();
    ds.branch("dev")
        .unwrap()
        .update("INSERT DATA { <urn:x> a <urn:Bad> }")
        .unwrap();
}

#[track_caller]
fn exits(o: &Output, code: i32) {
    assert_eq!(o.status.code(), Some(code), "{}{}", out(o), err(o));
}

#[track_caller]
fn json(o: &Output) -> J {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}{}", out(o), err(o)))
}

/// The options that bind an override to what `gate` was about.
fn bound(gate: &J) -> Vec<String> {
    vec![
        "--expect-source".into(),
        gate["source"]["seq"].to_string(),
        "--expect-source-id".into(),
        gate["source"]["branchId"].as_str().unwrap().into(),
        "--expect-target".into(),
        gate["target"]["seq"].to_string(),
        "--expect-target-id".into(),
        gate["target"]["branchId"].as_str().unwrap().into(),
    ]
}

/// The whole life of a gate, the same on both paths. `call` runs a command line with the
/// target's options appended.
fn gate_life(call: &dyn Fn(&[&str]) -> Output, principal: &str) {
    // a requirement needs a protected branch
    let o = call(&["branch", "gate", "set", "main", SUITE]);
    exits(&o, 1);
    assert!(err(&o).contains("branch-not-protected"), "{}", err(&o));
    exits(&call(&["branch", "protect", "main"]), 0);
    let o = call(&["branch", "gate", "get", "--format", "json"]);
    exits(&o, 0);
    assert_eq!(json(&o)["suites"], serde_json::json!([]));
    // a suite the branch does not hold is refused and changes nothing
    let o = call(&["branch", "gate", "set", "main", "urn:none"]);
    exits(&o, 1);
    assert!(out(&call(&["branch", "gate", "get", "main"])).contains("requires no gate suites"));
    let o = call(&["branch", "gate", "get", "nope"]);
    exits(&o, 1);
    assert!(err(&o).contains("no-such-branch"), "{}", err(&o));

    // a merge names a missing branch and a stale head, and so does its preview
    for args in [
        &["branch", "merge", "nope"][..],
        &["branch", "merge", "dev", "--into", "nope"],
    ] {
        for dry in [None, Some("--dry-run")] {
            let args: Vec<&str> = args.iter().copied().chain(dry).collect();
            let o = call(&args);
            exits(&o, 1);
            assert!(err(&o).contains("no-such-branch"), "{args:?}: {}", err(&o));
        }
    }
    for head in ["--expect-source", "--expect-target"] {
        let o = call(&["branch", "merge", "dev", "--dry-run", head, "1000"]);
        exits(&o, 1);
        assert!(err(&o).contains("head-moved"), "{head}: {}", err(&o));
    }

    let suite = format!("<{SUITE}>");
    let o = call(&["branch", "gate", "set", "main", &suite, "--format", "json"]);
    exits(&o, 0);
    let j = json(&o);
    assert_eq!(j["branch"], "main");
    assert_eq!(j["suites"][0]["suite"], SUITE);
    assert_eq!(j["suites"][0]["state"], "current");
    let o = call(&["branch", "gate", "get", "main", "--format", "json"]);
    assert_eq!(json(&o), j);
    let o = call(&["branch", "gate", "get", "main"]);
    assert!(out(&o).contains(&suite), "{}", out(&o));

    // a dry run meets the gate and merges nothing
    let o = call(&["branch", "merge", "dev", "--dry-run"]);
    exits(&o, 1);
    assert!(
        out(&o).contains("the merge would be refused"),
        "{}",
        out(&o)
    );
    let o = call(&["branch", "merge", "dev", "--format", "json"]);
    exits(&o, 1);
    let refused = json(&o);
    assert_eq!(refused["code"], "gate-failed");
    let gate = &refused["gate"];
    assert_eq!(gate["passed"], false);
    assert_eq!(gate["suites"][0]["blocked"], serde_json::json!([CHECK]));
    // the text names every option of the override
    let o = call(&["branch", "merge", "dev"]);
    exits(&o, 1);
    assert!(err(&o).contains("gate"), "{}", err(&o));
    for part in ["nothing merged", CHECK, "--gate-override-check"] {
        assert!(out(&o).contains(part), "{part}: {}", out(&o));
    }
    for id in ["source", "target"] {
        let id = gate[id]["branchId"].as_str().unwrap();
        assert!(out(&o).contains(id), "{}", out(&o));
    }
    let o = call(&["branch", "gate", "runs", "main"]);
    assert!(out(&o).contains("no gate runs"), "{}", out(&o));

    let bound = bound(gate);
    let merge = |bound: &[String], check: &str| {
        let mut args = vec!["branch", "merge", "dev", "--format", "json"];
        args.extend(["--gate-override-reason", "known exception"]);
        args.extend(["--gate-override-check", check]);
        args.extend(bound.iter().map(String::as_str));
        call(&args)
    };
    // an override that leaves a blocking check out
    let o = merge(&bound, "urn:example:release#other");
    exits(&o, 1);
    assert_eq!(json(&o)["code"], "gate-failed");
    // another incarnation of the source, and a source head that moved
    let mut other = bound.clone();
    other[3] = "00000000-0000-4000-8000-000000000000".into();
    let o = merge(&other, CHECK);
    exits(&o, 1);
    assert!(err(&o).contains("precondition-failed"), "{}", err(&o));
    let mut moved = bound.clone();
    moved[1] = "1".into();
    let o = merge(&moved, CHECK);
    exits(&o, 1);
    assert!(err(&o).contains("head-moved"), "{}", err(&o));

    let o = merge(&bound, &format!("<{CHECK}>"));
    exits(&o, 0);
    let j = json(&o);
    assert_eq!(j["gate"]["passed"], false);
    assert_eq!(j["gate"]["overridden"]["principal"], principal);

    let o = call(&["branch", "gate", "runs", "main", "--format", "json"]);
    exits(&o, 0);
    let j = json(&o);
    assert_eq!(j["branch"], "main");
    assert_eq!(j["runs"].as_array().unwrap().len(), 1);
    let r = &j["runs"][0];
    assert_eq!(r["suite"], SUITE);
    assert_eq!(r["stale"], false);
    assert_eq!(r["overridden"]["principal"], principal);
    assert_eq!(r["overridden"]["reason"], "known exception");
    let o = call(&["branch", "gate", "runs", "main"]);
    assert!(
        out(&o).contains("overridden") && out(&o).contains(principal),
        "{}",
        out(&o)
    );
    let after = r["target"]["parent"].to_string();
    let o = call(&[
        "branch", "gate", "runs", "main", "--after", &after, "--limit", "1", "--format", "json",
    ]);
    assert_eq!(json(&o)["runs"], serde_json::json!([]));

    // the requirement holds the protection until it is removed
    let o = call(&["branch", "protect", "main", "--off"]);
    exits(&o, 1);
    let o = call(&["branch", "gate", "set", "main", "--clear"]);
    exits(&o, 0);
    assert!(out(&o).contains("requires no gate suites"), "{}", out(&o));
    exits(&call(&["branch", "protect", "main", "--off"]), 0);
}

#[test]
fn a_local_gate_is_required_refuses_and_is_overridden() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fixture(dir);
    gate_life(
        &|args| {
            let mut c = common::cli_in(dir);
            c.args(args)
                .args(["--store", "db"])
                .env("USER", "gatekeeper")
                .env_remove("SPARKLES_SERVER");
            c.output().unwrap()
        },
        "local:gatekeeper",
    );
}

/// Overrides, accepted and refused, and requirement changes reach the local audit log.
#[test]
fn local_gate_changes_are_audited() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fixture(dir);
    exits(
        &run(dir, &["branch", "protect", "--store", "db", "main"]),
        0,
    );
    let o = run(
        dir,
        &["branch", "gate", "set", "--store", "db", "main", SUITE],
    );
    exits(&o, 0);
    assert!(err(&o).contains("gate_requirement"), "{}", err(&o));
    let o = run(
        dir,
        &[
            "branch", "merge", "--store", "db", "dev", "--format", "json",
        ],
    );
    let bound = bound(&json(&o)["gate"]);
    let merge = |check: &str| {
        let mut args = vec![
            "branch",
            "merge",
            "--store",
            "db",
            "dev",
            "--gate-override-reason",
            "x",
        ];
        args.extend(["--gate-override-check", check]);
        args.extend(bound.iter().map(String::as_str));
        run(dir, &args)
    };
    let o = merge("urn:other");
    exits(&o, 1);
    assert!(err(&o).contains("gate_override_refused"), "{}", err(&o));
    let o = merge(CHECK);
    exits(&o, 0);
    assert!(
        err(&o).contains("a failing merge gate was overridden"),
        "{}",
        err(&o)
    );
    assert!(out(&o).contains("overridden by local:"), "{}", out(&o));
}

/// A passing gate merges with exit 0 and shows its verdict.
#[test]
fn a_passing_gate_merges_and_is_recorded() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    fixture(dir);
    exits(
        &run(dir, &["branch", "protect", "--store", "db", "main"]),
        0,
    );
    exits(
        &run(
            dir,
            &["branch", "gate", "set", "--store", "db", "main", SUITE],
        ),
        0,
    );
    let fix = "DELETE DATA { <urn:x> a <urn:Bad> }";
    exits(
        &run(dir, &["update", "--store", "db", "--branch", "dev", fix]),
        0,
    );
    for dry in [true, false] {
        let mut args = vec![
            "branch", "merge", "--store", "db", "dev", "--format", "json",
        ];
        args.extend(dry.then_some("--dry-run"));
        let o = run(dir, &args);
        exits(&o, 0);
        assert_eq!(json(&o)["gate"]["passed"], true, "{}", out(&o));
    }
    let args = [
        "branch", "gate", "runs", "--store", "db", "--format", "json",
    ];
    let j = json(&run(dir, &args));
    assert_eq!(j["runs"][0]["passed"], true);
    assert_eq!(j["runs"][0]["overridden"], J::Null);
}

/// Incomplete and contradictory options are usage errors, before any database opens.
#[test]
fn invalid_gate_options_are_usage_errors() {
    let d = tempfile::tempdir().unwrap();
    let id = "00000000-0000-4000-8000-000000000000";
    let whole = [
        "--gate-override-reason",
        "x",
        "--gate-override-check",
        CHECK,
        "--expect-source",
        "1",
        "--expect-source-id",
        id,
        "--expect-target",
        "1",
        "--expect-target-id",
        id,
    ];
    // an override without any one of its parts
    for skip in 0..whole.len() / 2 {
        let mut args = vec!["branch", "merge", "--store", "db", "dev"];
        for (i, pair) in whole.chunks(2).enumerate() {
            if i != skip {
                args.extend(pair);
            }
        }
        exits(&run(d.path(), &args), 2);
    }
    let mut dry = vec!["branch", "merge", "--store", "db", "dev", "--dry-run"];
    dry.extend(whole);
    exits(&run(d.path(), &dry), 2);
    for args in [
        &[
            "branch",
            "merge",
            "--store",
            "db",
            "dev",
            "--expect-source-id",
            "x",
        ][..],
        &["branch", "gate", "set", "--store", "db", "main"],
        &[
            "branch", "gate", "set", "--store", "db", "main", SUITE, "--clear",
        ],
        &["branch", "gate", "runs", "--store", "db", "--limit", "0"],
        &["branch", "gate", "runs", "--store", "db", "--limit", "1001"],
        &["branch", "gate", "runs", "--store", "db", "--after", "x"],
        &["branch", "gate", "get", "--store", "db", "--format", "xml"],
    ] {
        exits(&run(d.path(), args), 2);
    }
    // nothing was created on the way
    assert!(!d.path().join("db").exists());
    exits(
        &run(d.path(), &["branch", "gate", "get", "--store", "db"]),
        1,
    );
    assert!(!d.path().join("db").exists());
}

#[cfg(feature = "auth")]
mod server {
    use super::*;
    use std::process::Command;

    fn sparkles(dir: &Path) -> Command {
        let mut c = common::cli_isolated_in(dir);
        c.env_remove("SPARKLES_SERVER").env_remove("SPARKLES_TOKEN");
        c
    }

    /// A static token and its configuration entry with one level on `ds`.
    fn token(dir: &Path, name: &str, level: &str) -> (String, String) {
        let args = ["auth", "token", "create", "--offline", "--name", name];
        let o = common::expect_ok(sparkles(dir).args(args), &args);
        let token = out(&o).trim().to_string();
        let entry = err(&o);
        let hash = entry
            .lines()
            .find(|l| l.starts_with("hash = "))
            .unwrap_or_else(|| panic!("{entry}"));
        let entry =
            format!("[[tokens]]\nname = \"{name}\"\n{hash}\ndatasets = {{ ds = \"{level}\" }}\n");
        (token, entry)
    }

    /// A remote dry run previews the merge that its options describe: it gives what a
    /// local one gives, whichever request carries them, and writes nothing.
    #[test]
    fn a_remote_dry_run_keeps_every_option() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let dev = {
            let ds = sparkles::Dataset::open(dir.join("db")).unwrap();
            ds.update("INSERT DATA { <urn:a> <urn:age> 30 }").unwrap();
            ds.create_branch("dev", &Default::default()).unwrap();
            ds.update(
                "DELETE DATA { <urn:a> <urn:age> 30 } ; INSERT DATA { <urn:a> <urn:age> 31 }",
            )
            .unwrap();
            ds.branch("dev")
                .unwrap()
                .update(
                    "DELETE DATA { <urn:a> <urn:age> 30 } ;
                     INSERT DATA { <urn:a> <urn:age> 32 .
                       GRAPH <urn:x-sparkles:inferred> { <urn:a> a <urn:Aged> } }",
                )
                .unwrap();
            let head = ds.branch("dev").unwrap().head_commit().seq;
            head.to_string()
        };
        std::fs::write(
            dir.join("r.json"),
            r#"[{"graph": null, "subject": "<urn:a>", "predicate": "<urn:age>", "take": "theirs"}]"#,
        )
        .unwrap();
        // the options, the exit status and the code of a refusal
        let cases: &[(&[&str], i32, &str)] = &[
            (&[], 2, ""),
            (&["--on-conflict", "theirs"], 0, ""),
            (&["--on-conflict", "ours", "--squash"], 0, ""),
            (&["--on-conflict", "theirs", "--include-inferences"], 0, ""),
            (&["--exempt", "urn:age"], 0, ""),
            (&["--resolve", "r.json"], 0, ""),
            (&["--resolve", "r.json", "--include-inferences"], 0, ""),
            (&["--on-conflict", "theirs", "--expect-source", &dev], 0, ""),
            (&["--ff-only"], 1, "not-fast-forward"),
            (&["--ff-only", "--resolve", "r.json"], 1, "not-fast-forward"),
            (&["--expect-source", "1000"], 1, "head-moved"),
            (&["--expect-target", "1000"], 1, "head-moved"),
        ];
        let dry = |target: &[&str], options: &[&str]| {
            let mut c = sparkles(dir);
            c.args(["branch", "merge", "dev", "--dry-run", "--format", "json"])
                .args(options)
                .args(target);
            c.output().unwrap()
        };
        let local: Vec<Output> = cases.iter().map(|c| dry(&["--store", "db"], c.0)).collect();
        let inserted = |o: &Output| json(o)["changes"]["inserted"].clone();
        assert_ne!(
            inserted(&local[1]),
            inserted(&local[3]),
            "the inferred graph makes no difference"
        );
        let list = || {
            let args = ["branch", "list", "--store", "db", "--format", "json"];
            json(&common::expect_ok(sparkles(dir).args(args), &args))
        };
        let (_server, port) = common::ServerProcess::start(
            common::serve()
                .arg("--mount")
                .arg(format!("ds={}", dir.join("db").display()))
                .arg("--data-dir")
                .arg(dir.join("data")),
            &dir.join("server.log"),
        );
        common::wait_ready(port);
        let before = list();
        let base = format!("http://127.0.0.1:{port}");
        for ((options, code, refusal), local) in cases.iter().zip(&local) {
            let remote = dry(&["--server", &base, "--dataset", "ds"], options);
            for o in [local, &remote] {
                assert_eq!(
                    o.status.code(),
                    Some(*code),
                    "{options:?}: {}{}",
                    out(o),
                    err(o)
                );
                assert!(err(o).contains(refusal), "{options:?}: {}", err(o));
            }
            match code {
                0 => {
                    for key in ["changes", "conflicts", "squashed", "fastForward"] {
                        assert_eq!(json(local)[key], json(&remote)[key], "{options:?} {key}");
                    }
                }
                2 => assert_eq!(json(local)["cells"], json(&remote)["cells"], "{options:?}"),
                _ => {}
            }
        }
        let heads = |j: J| -> Vec<J> {
            let list = j.as_array().unwrap().iter();
            list.map(|b| b["head"].clone()).collect()
        };
        assert_eq!(heads(before), heads(list()), "a dry run wrote");
    }

    /// The server answers a dry run that its write guard refuses with status 200, and the
    /// command still fails as the merge itself does.
    #[cfg(feature = "shacl")]
    #[test]
    fn a_remote_dry_run_reports_a_refused_commit() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let (dev, picked) = {
            let ds = sparkles::Dataset::open(dir.join("db")).unwrap();
            ds.update("INSERT DATA { <urn:a> <urn:p> <urn:o> }")
                .unwrap();
            ds.create_branch("dev", &Default::default()).unwrap();
            ds.branch("dev")
                .unwrap()
                .update("INSERT DATA { <urn:s> <urn:blocked> <urn:v> }")
                .unwrap();
            // main moves on, so the merge is a commit of its own
            ds.update("INSERT DATA { <urn:b> <urn:p> <urn:o> }")
                .unwrap();
            let head = ds.branch("dev").unwrap().head_commit().seq;
            (head.to_string(), ds.store().head_commit().seq.to_string())
        };
        std::fs::write(
            dir.join("shape.ttl"),
            "@prefix sh: <http://www.w3.org/ns/shacl#> .
             <urn:shape> a sh:NodeShape ; sh:targetSubjectsOf <urn:blocked> ;
               sh:property [ sh:path <urn:required> ; sh:minCount 1 ] .",
        )
        .unwrap();
        let args = [
            "config",
            "set",
            "validation",
            "--store",
            "db",
            "--shapes",
            "shape.ttl",
            "--mode",
            "reject",
        ];
        common::expect_ok(sparkles(dir).args(args), &args);
        let (_server, port) = common::ServerProcess::start(
            common::serve()
                .arg("--mount")
                .arg(format!("ds={}", dir.join("db").display()))
                .arg("--data-dir")
                .arg(dir.join("data")),
            &dir.join("server.log"),
        );
        common::wait_ready(port);
        let base = format!("http://127.0.0.1:{port}");
        let call = |args: &[&str]| {
            let mut c = sparkles(dir);
            c.args(args).args(["--server", &base, "--dataset", "ds"]);
            c.output().unwrap()
        };
        let refused = |o: &Output| {
            exits(o, 1);
            assert!(err(o).contains("blocking result"), "{}", err(o));
            assert!(!out(o).contains("would"), "{}", out(o));
        };
        // the matching head makes the dry run a POST, which judges the commit
        let merge = ["branch", "merge", "dev", "--expect-source", &dev];
        let dry = [&merge[..], &["--dry-run"]].concat();
        let o = call(&dry);
        refused(&o);
        assert!(err(&o).starts_with("Error: rejected: "), "{}", err(&o));
        let o = call(&[&dry[..], &["--format", "json"]].concat());
        exits(&o, 1);
        let j = json(&o);
        assert_eq!(j["outcome"], "rejected", "{j}");
        assert_eq!(j["code"], "rejected", "{j}");
        assert_eq!(j["validation"]["status"], "rejected", "{j}");
        assert_eq!(j["merge"]["source"]["branch"], "dev", "{j}");
        // a cherry-pick reads the same answer
        let pick = [
            "branch",
            "cherry-pick",
            "dev",
            &dev,
            "--expect-target",
            &picked,
        ];
        refused(&call(&[&pick[..], &["--dry-run"]].concat()));
        refused(&call(&merge));

        // a message that the merge refuses is refused by its preview too
        let options: [&[&str]; 2] = [&[], &["--expect-source", &dev]];
        for options in options {
            let bad = [
                "branch",
                "merge",
                "dev",
                "--dry-run",
                "--message",
                "a\u{7}b",
            ];
            let o = call(&[&bad[..], options].concat());
            exits(&o, 1);
            assert!(err(&o).contains("U+0007"), "{}", err(&o));
        }
    }

    #[test]
    fn a_server_gate_checks_the_caller_and_records_who_overrode() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        fixture(dir);
        let (owner, a) = token(dir, "owner", "admin");
        let (writer, b) = token(dir, "writer", "write");
        let (reader, c) = token(dir, "reader", "read");
        let cfg = dir.join("auth.toml");
        std::fs::write(&cfg, format!("version = 1\n{a}{b}{c}")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let (_server, port) = common::ServerProcess::start(
            common::serve()
                .arg("--mount")
                .arg(format!("ds={}", dir.join("db").display()))
                .arg("--data-dir")
                .arg(dir.join("data"))
                .arg("--auth-config")
                .arg(&cfg),
            &dir.join("server.log"),
        );
        common::wait_ready(port);
        let base = format!("http://127.0.0.1:{port}");
        let call = |token: Option<&str>, args: &[&str]| {
            let mut c = sparkles(dir);
            c.args(args).args(["--server", &base, "--dataset", "ds"]);
            if let Some(t) = token {
                c.env("SPARKLES_TOKEN", t);
            }
            c.output().unwrap()
        };

        // without a login, and with levels below the one a command needs
        exits(&call(None, &["branch", "gate", "get"]), 1);
        exits(&call(Some(&reader), &["branch", "gate", "get"]), 0);
        exits(&call(Some(&reader), &["branch", "gate", "runs"]), 0);
        for t in [&reader, &writer] {
            for args in [
                &["branch", "gate", "set", "main", SUITE][..],
                &["branch", "gate", "set", "main", "--clear"],
            ] {
                let o = call(Some(t), args);
                exits(&o, 1);
                assert!(err(&o).contains("403"), "{}", err(&o));
            }
        }
        // a writer merges, but an override needs admin on the target
        exits(&call(Some(&owner), &["branch", "protect", "main"]), 0);
        let set = ["branch", "gate", "set", "main", SUITE];
        exits(&call(Some(&owner), &set), 0);
        let o = call(
            Some(&writer),
            &["branch", "merge", "dev", "--format", "json"],
        );
        exits(&o, 1);
        let bound = bound(&json(&o)["gate"]);
        let mut args = vec!["branch", "merge", "dev", "--gate-override-reason", "x"];
        args.extend(["--gate-override-check", CHECK]);
        args.extend(bound.iter().map(String::as_str));
        let o = call(Some(&writer), &args);
        exits(&o, 1);
        assert!(err(&o).contains("403"), "{}", err(&o));
        // one expected head alone reaches the server as it was given
        let o = call(
            Some(&writer),
            &["branch", "merge", "dev", "--expect-source", "1"],
        );
        exits(&o, 1);
        assert!(err(&o).contains("head-moved"), "{}", err(&o));

        let owner_call = |args: &[&str]| call(Some(&owner), args);
        exits(
            &owner_call(&["branch", "gate", "set", "main", "--clear"]),
            0,
        );
        exits(&owner_call(&["branch", "protect", "main", "--off"]), 0);
        gate_life(&owner_call, "token:cfg-owner");
    }
}
