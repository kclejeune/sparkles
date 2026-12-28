use super::super::tests::{ORG, draft, is_summary, opts, server};
use super::*;

#[derive(clap::Parser)]
struct Cmd {
    #[command(flatten)]
    ask: AskArgs,
}

fn repairs(flags: &[&str]) -> crate::assistant::AskRepairs {
    use clap::Parser;
    let mut argv = vec!["ask", "ds", "q"];
    argv.extend(flags);
    argv.extend(["--data", "x.ttl"]);
    repairs_of(&Cmd::try_parse_from(argv).unwrap().ask)
}

#[test]
fn each_repair_flag_reaches_the_options() {
    use crate::assistant::AskRepairs;
    assert_eq!(repairs(&[]), AskRepairs::default());
    let on = repairs(&[
        "--explore",
        "--shape-check",
        "--drafts",
        "3",
        "--type-hints",
    ]);
    assert_eq!(
        on,
        AskRepairs {
            explore: Some(true),
            shape_check: Some(true),
            drafts: Some(3),
            type_hints: Some(true)
        }
    );
    let off = repairs(&["--no-explore", "--no-shape-check", "--no-type-hints"]);
    assert_eq!(
        (off.explore, off.shape_check, off.type_hints),
        (Some(false), Some(false), Some(false))
    );
    // the later of a flag and its --no- flag wins
    assert_eq!(repairs(&["--explore", "--no-explore"]).explore, Some(false));
    assert_eq!(repairs(&["--no-explore", "--explore"]).explore, Some(true));
    // a command line flag wins over assistant.json, which wins over the default
    let file = AskRepairs {
        explore: Some(false),
        shape_check: Some(true),
        ..AskRepairs::default()
    };
    let mut o = AskOptions::default();
    file.or(repairs(&["--explore"])).apply(&mut o);
    assert!(o.explore && o.shape_check && !o.type_hints && o.drafts == 1);
}
use crate::models::mock::{self, MockModel};
use crate::models::{Models, ModelsConfig};
use serde_json::json;

fn models(url: &str, secrets: &[String]) -> Arc<Models> {
    let cfg = json!({
        "providers": {"p": {"kind": "openai", "endpoint": url, "requestTimeoutSecs": 5,
                            "apiKey": {"secret": "k"}}},
        "roles": {"draft": [{"provider": "p", "model": "m"}],
                  "repair": [{"provider": "p", "model": "m"}],
                  "summarize": [{"provider": "p", "model": "m"}]}
    });
    Arc::new(Models::new(
        ModelsConfig::parse(&cfg.to_string()).unwrap(),
        crate::models::parse_secrets(secrets).unwrap(),
        sparkles::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
    ))
}

fn run(input: &str, jobs: usize, mock: &MockModel, key: &std::path::Path) -> Vec<Value> {
    let s = server(ORG);
    let base_secret = vec![format!("k=file:{}", key.display())];
    let m = models(&mock.url(), &base_secret);
    let line_models = |own: &[String]| line_view(&m, &base_secret, own);
    let base = |_: &Models, q: String| opts(&q);
    let mut out = Vec::new();
    batch(
        Box::new(std::io::Cursor::new(input.to_string())),
        &mut out,
        jobs,
        &s,
        &m,
        &line_models,
        &base,
    )
    .unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn mock() -> MockModel {
    MockModel::start(|r, _| {
        if is_summary(r) {
            let text = json!({"text": "Rows [1].", "citations": [1]}).to_string();
            return (200, mock::openai(&text));
        }
        if r.body.to_string().contains("slow") {
            std::thread::sleep(Duration::from_millis(400));
        }
        (
            200,
            mock::openai(&draft("SELECT ?t WHERE { ?t a ex:Team }")),
        )
    })
}

#[test]
fn a_batch_answers_in_input_order_with_jobs_at_once() {
    let mock = mock();
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key");
    std::fs::write(&key, "base-key").unwrap();
    let input = [
        json!({"id": "a", "question": "Which teams are there? slow"}),
        json!({"id": "b", "question": "Which teams are there?"}),
        json!({"id": "c", "question": "Which teams exist?"}),
    ]
    .map(|l| l.to_string())
    .join("\n");
    let out = run(&format!("{input}\n\n"), 3, &mock, &key);
    let ids: Vec<&str> = out.iter().map(|v| v["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["a", "b", "c"]);
    for v in &out {
        assert_eq!(v["outcome"], "answered", "{v}");
    }
    // the same question gives the same answer alone and in a batch
    let alone = ask(
        &server(ORG),
        &models(&mock.url(), &[format!("k=file:{}", key.display())]),
        &Principal::local(),
        &opts("Which teams are there?"),
        &mut |_, _| {},
    );
    assert_eq!(out[1]["result"]["query"], alone["result"]["query"]);
    assert_eq!(
        out[1]["result"]["results"]["rows"],
        alone["result"]["results"]["rows"]
    );
}

#[test]
fn a_line_names_its_own_secret_and_a_bad_line_fails_alone() {
    let mock = mock();
    let dir = tempfile::tempdir().unwrap();
    let (key, own) = (dir.path().join("key"), dir.path().join("own"));
    std::fs::write(&key, "base-key").unwrap();
    std::fs::write(&own, "own-key").unwrap();
    let input = [
        json!({"id": "a", "question": "Which teams are there?",
               "modelSecrets": [format!("k=file:{}", own.display())]})
        .to_string(),
        "{\"id\": \"b\", \"question\": 3}".to_string(),
        "not json".to_string(),
        json!({"id": "e", "question": "Which teams?", "tryHarder": u64::MAX}).to_string(),
        json!({"id": "d", "question": "Which teams are there?"}).to_string(),
    ]
    .join("\n");
    let out = run(&input, 2, &mock, &key);
    assert_eq!(out.len(), 5);
    assert_eq!(out[0]["outcome"], "answered");
    assert_eq!(out[1]["id"], "b");
    assert_eq!(out[1]["error"]["code"], "invalid-request");
    assert_eq!(out[2]["id"], Value::Null);
    assert_eq!(out[3]["id"], "e");
    assert_eq!(out[3]["error"]["code"], "invalid-request");
    assert_eq!(out[4]["outcome"], "answered");
    let keys: Vec<String> = mock
        .requests()
        .iter()
        .filter_map(|r| r.header("authorization").map(str::to_string))
        .collect();
    assert!(keys.contains(&"Bearer own-key".to_string()), "{keys:?}");
    assert!(keys.contains(&"Bearer base-key".to_string()), "{keys:?}");
}

#[test]
fn a_line_secret_replaces_the_flag_of_its_name() {
    let base = vec!["k=env:A".to_string(), "j=env:B".to_string()];
    assert_eq!(
        merged_secrets(&base, &["k=file:/x".to_string()]),
        ["j=env:B", "k=file:/x"]
    );
}

#[test]
fn claim_policy_flags_parse_and_reach_options() {
    use clap::Parser;
    let parsed = |flags: &[&str]| {
        let mut argv = vec![
            "ask",
            "org",
            "Which teams does Acme have?",
            "--data",
            "x.ttl",
        ];
        argv.extend(flags);
        Cmd::try_parse_from(argv).unwrap().ask
    };
    let plain = parsed(&[]);
    assert_eq!(plain.review_policy, None);
    assert_eq!(plain.matching_policy, None);

    let both = parsed(&["--review-policy", "main", "--matching-policy", "people"]);
    assert_eq!(both.review_policy.as_deref(), Some("main"));
    assert_eq!(both.matching_policy.as_deref(), Some("people"));

    let cfg = json!({
        "providers": {"p": {"kind": "openai", "endpoint": "http://127.0.0.1:9", "requestTimeoutSecs": 5}},
        "roles": {"draft": [{"provider": "p", "model": "m"}], "summarize": [{"provider": "p", "model": "m"}]}
    });
    let m = Models::new(
        ModelsConfig::parse(&cfg.to_string()).unwrap(),
        Default::default(),
        sparkles::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
    );
    let o = options(
        &both,
        &crate::assistant::AssistantSettings::default(),
        &m,
        Vec::new(),
        "Which teams does Acme have?".into(),
    );
    assert_eq!(o.review_policy.as_deref(), Some("main"));
    assert_eq!(o.matching_policy.as_deref(), Some("people"));
}

#[test]
fn routing_precedence_does_not_widen_cli_row_authority() {
    use crate::assistant::{AssistantSettings, Send};
    use crate::models::Routing;
    use clap::Parser;

    let mut args = Cmd::try_parse_from(["ask", "org", "Teams?", "--data", "x.ttl"])
        .unwrap()
        .ask;
    let models = models("http://127.0.0.1:9", &[]);
    let mut settings = AssistantSettings {
        routing: Some(Routing {
            complexity_threshold: Some(7),
            example_score: None,
        }),
        rows_for_summary: Some(1),
        ..Default::default()
    };
    let fallback = Routing {
        complexity_threshold: Some(9),
        example_score: Some(0.75),
    };
    let defaults = super::super::ask_defaults(&settings, Some(&fallback));
    assert_eq!(defaults.complexity_threshold, 7);
    assert_eq!(defaults.example_score, 0.75);
    assert_eq!(defaults.rows_for_summary, 1);

    let build = |args: &AskArgs, settings: &AssistantSettings| {
        options(args, settings, &models, Vec::new(), "Teams?".into())
    };
    let local = build(&args, &settings);
    assert!(local.summary);
    assert!(!local.policy_scoped_global && local.grant.is_none());
    args.review_policy = Some("main".into());
    let restricted = build(&args, &settings);
    assert!(!restricted.summary);
    assert_eq!(restricted.complexity_threshold, local.complexity_threshold);
    assert_eq!(restricted.example_score, local.example_score);
    assert_eq!(restricted.rows_for_summary, 1);
    settings.send = Send::Rows;
    assert!(build(&args, &settings).summary);
}

fn evidence_settings() -> sparkles::evidence::Settings {
    use sparkles::evidence::{ClaimKind, ConflictMode, MatchingPolicy, Policy, Settings};
    Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".into()],
        proposals: vec!["urn:ev:claims".into()],
        decisions: vec!["urn:ev:decisions".into()],
        supports: vec!["urn:ev:supports".into()],
        identity: vec!["urn:ev:identities".into(), "urn:ev:maps".into()],
        projections: vec!["urn:ev:accepted".into(), "urn:ev:map".into()],
        policies: [(
            "main".into(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: vec![],
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec!["urn:ev:sources".into(), "urn:ev:claims".into()],
                decisions: "urn:ev:decisions".into(),
                supports: "urn:ev:supports".into(),
                output: "urn:ev:accepted".into(),
            },
        )]
        .into_iter()
        .collect(),
        matching_policies: [(
            "people".into(),
            MatchingPolicy {
                version: 1,
                boundary: vec!["urn:ev:identities".into()],
                decisions: "urn:ev:decisions".into(),
                maps: "urn:ev:maps".into(),
                output: "urn:ev:map".into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    }
}

/// Build a persistent database with activated configuration history, ORG data,
/// an accepted claim on `acme`, and optionally a matching decision linking `acme`
/// with `acme-alias` plus an accepted claim on `acme-alias`.
fn setup_evidence_db(with_match: bool) -> (tempfile::TempDir, PathBuf) {
    use oxrdf::{NamedNode, Triple};
    use sparkles::evidence::{
        self, ClaimInput, ClaimKind, DecisionInput, Disposition, EvidenceInput, IdentityInput,
        IdentityRelation, MethodRef, Polarity, ProposeOptions, RecordKey, RecordRef, RecordVersion,
        ReviewOptions, Sha256Digest, SourceContent, SourceRevisionInput,
    };
    use sparkles::task::Control;

    let iri = |s: &str| NamedNode::new(s).unwrap();
    let key = |k: &str| RecordKey::new(k).unwrap();
    let all = || Some(Arc::new(sparkles::access::GraphAccess::all()));

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("org");
    {
        let ds = sparkles::Dataset::open(&db).unwrap();
        ds.store()
            .load(&[Source::from_bytes(
                ORG.as_bytes().to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
    }
    let prep = sparkles::access::Preparation::new(Control::none(), 64 << 20).unwrap();
    sparkles::migrate::activate_configuration_history(&db, false, &prep).unwrap();
    {
        let ds = sparkles::Dataset::open(&db).unwrap();
        evidence::configure(&ds, &evidence_settings(), &Control::none()).unwrap();

        let mut po = ProposeOptions::new(iri("urn:principal:importer"));
        po.proposal_graph = Some(iri("urn:ev:claims"));
        let p = evidence::propose(
            None,
            &ds,
            &ds,
            &EvidenceInput {
                revisions: vec![SourceRevisionInput {
                    was_revision_of: None,
                    version: RecordVersion::V1,
                    key: key("rev"),
                    source: iri("urn:source:registry"),
                    source_key: key("registry"),
                    upstream_version: None,
                    content: SourceContent::MetadataOnly {
                        digest: Sha256Digest::of_bytes(b"registry", &Control::none()).unwrap(),
                    },
                    metadata: Default::default(),
                    times: Default::default(),
                    lineage: Default::default(),
                }],
                claims: vec![ClaimInput {
                    version: RecordVersion::V1,
                    key: key("claim"),
                    occurrence_key: key("c"),
                    revision: RecordRef::Local(key("rev")),
                    proposition: Triple::new(
                        iri("http://example.org/resource/acme"),
                        iri("http://example.org/ontology#basedIn"),
                        iri("http://example.org/resource/lisbon"),
                    ),
                    kind: ClaimKind::Reported,
                    polarity: Polarity::Positive,
                    attributed_author: iri("urn:registry"),
                    scope: Default::default(),
                    confidence: Default::default(),
                    validity: None,
                }],
                ..Default::default()
            },
            &po,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap();
        let rec = p.records.iter().find(|r| r.key == "claim").unwrap();
        let mut ro = ReviewOptions::new(iri("urn:principal:reviewer"));
        ro.if_head = Some(ds.store().head_commit().seq);
        evidence::review(
            None,
            &ds,
            &ds,
            "main",
            1,
            &[DecisionInput {
                key: "d1".into(),
                target: rec.iri.clone(),
                target_digest: rec.digest,
                disposition: Disposition::Accepted,
                supersedes: None,
            }],
            &ro,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap();

        if with_match {
            let alias = iri("http://example.org/resource/acme-alias");
            let mut io = ProposeOptions::new(iri("urn:principal:matcher"));
            io.identity_graph = Some(iri("urn:ev:identities"));
            let ip = evidence::propose(
                None,
                &ds,
                &ds,
                &EvidenceInput {
                    identities: vec![IdentityInput {
                        version: RecordVersion::V1,
                        key: key("id"),
                        occurrence_key: key("m1"),
                        entities: vec![iri("http://example.org/resource/acme"), alias.clone()],
                        relation: IdentityRelation::PossibleMatch,
                        preferred: Some(iri("http://example.org/resource/acme")),
                        attributed_author: iri("urn:matcher"),
                        method: Some(MethodRef {
                            method: iri("urn:method:names"),
                            version: key("1"),
                        }),
                    }],
                    ..Default::default()
                },
                &io,
                &mut |_, _| all(),
                &Control::none(),
            )
            .unwrap();
            let id_rec = ip.records.iter().find(|r| r.key == "id").unwrap();
            let mut mro = ReviewOptions::new(iri("urn:principal:reviewer"));
            mro.if_head = Some(ds.store().head_commit().seq);
            evidence::review(
                None,
                &ds,
                &ds,
                "people",
                1,
                &[DecisionInput {
                    key: "dm".into(),
                    target: id_rec.iri.clone(),
                    target_digest: id_rec.digest,
                    disposition: Disposition::Accepted,
                    supersedes: None,
                }],
                &mro,
                &mut |_, _| all(),
                &Control::none(),
            )
            .unwrap();

            let mut co = ProposeOptions::new(iri("urn:principal:importer"));
            co.proposal_graph = Some(iri("urn:ev:claims"));
            let ap = evidence::propose(
                None,
                &ds,
                &ds,
                &EvidenceInput {
                    revisions: vec![SourceRevisionInput {
                        was_revision_of: None,
                        version: RecordVersion::V1,
                        key: key("rev-alias"),
                        source: iri("urn:source:alias-reg"),
                        source_key: key("alias-reg"),
                        upstream_version: None,
                        content: SourceContent::MetadataOnly {
                            digest: Sha256Digest::of_bytes(b"alias-reg", &Control::none()).unwrap(),
                        },
                        metadata: Default::default(),
                        times: Default::default(),
                        lineage: Default::default(),
                    }],
                    claims: vec![ClaimInput {
                        version: RecordVersion::V1,
                        key: key("claim-alias"),
                        occurrence_key: key("ca"),
                        revision: RecordRef::Local(key("rev-alias")),
                        proposition: Triple::new(
                            alias,
                            iri("http://example.org/ontology#basedIn"),
                            iri("http://example.org/resource/porto"),
                        ),
                        kind: ClaimKind::Reported,
                        polarity: Polarity::Positive,
                        attributed_author: iri("urn:registry"),
                        scope: Default::default(),
                        confidence: Default::default(),
                        validity: None,
                    }],
                    ..Default::default()
                },
                &co,
                &mut |_, _| all(),
                &Control::none(),
            )
            .unwrap();
            let ar = ap.records.iter().find(|r| r.key == "claim-alias").unwrap();
            let mut aro = ReviewOptions::new(iri("urn:principal:reviewer"));
            aro.if_head = Some(ds.store().head_commit().seq);
            evidence::review(
                None,
                &ds,
                &ds,
                "main",
                1,
                &[DecisionInput {
                    key: "da".into(),
                    target: ar.iri.clone(),
                    target_digest: ar.digest,
                    disposition: Disposition::Accepted,
                    supersedes: None,
                }],
                &aro,
                &mut |_, _| all(),
                &Control::none(),
            )
            .unwrap();
        }
    }
    (dir, db)
}

fn write_model_config(dir: &std::path::Path, url: &str) -> PathBuf {
    let path = dir.join("models.json");
    let cfg = json!({
        "providers": {
            "p": {
                "kind": "openai",
                "endpoint": url,
                "requestTimeoutSecs": 5,
                "allowedModels": ["m"]
            }
        },
        "roles": {
            "draft": [{"provider": "p", "model": "m"}],
            "repair": [{"provider": "p", "model": "m"}],
            "summarize": [{"provider": "p", "model": "m"}]
        }
    });
    std::fs::write(&path, cfg.to_string()).unwrap();
    path
}

fn claims_mock() -> MockModel {
    MockModel::start(|r, _| {
        if is_summary(r) {
            let body = r.body.to_string();
            if body.contains("Claim occurrences") {
                let text = if body.contains("porto") {
                    "Acme has two teams [1] [2] and claims Lisbon [c1] and Porto [c2]. Drop [c9]."
                } else {
                    "Acme has two teams [1] [2] and is based in Lisbon [c1]. Drop [c9]."
                };
                let cites = if body.contains("porto") {
                    json!(["c1", "c2", "c9"])
                } else {
                    json!(["c1", "c9"])
                };
                return (
                    200,
                    mock::openai(
                        &json!({ "text": text, "citations": [1, 2], "claimCitations": cites })
                            .to_string(),
                    ),
                );
            }
            return (
                200,
                mock::openai(
                    &json!({ "text": "Acme has two teams [1] [2].", "citations": [1, 2] })
                        .to_string(),
                ),
            );
        }
        (
            200,
            mock::openai(&draft("SELECT ?t WHERE { ?t a ex:Team }")),
        )
    })
}

fn invoke_cli(argv: &[String]) -> (bool, String, String) {
    use clap::Parser;
    let parsed = Cmd::try_parse_from(argv).unwrap().ask;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let ok = run_cli_with(parsed, StoreOptions::default(), &mut stdout, &mut stderr).unwrap();
    (
        ok,
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

#[test]
fn cli_claim_policies_end_to_end_and_http_parity() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let mock = claims_mock();
    let (dir, db) = setup_evidence_db(true);
    let cfg_path = write_model_config(dir.path(), &mock.url());
    let db_str = db.to_str().unwrap().to_string();
    let cfg_str = cfg_path.to_str().unwrap().to_string();
    let question = "Which teams does Acme have?".to_string();

    let run_args = |extra: &[&str]| {
        let mut argv = vec![
            "ask".to_string(),
            "--loc".to_string(),
            db_str.clone(),
            "--model-config".to_string(),
            cfg_str.clone(),
            "org".to_string(),
            question.clone(),
        ];
        argv.extend(extra.iter().map(|s| s.to_string()));
        invoke_cli(&argv)
    };

    // 0. Without assistant.json (default send=schema), summary is skipped but claims
    //    and resolution still appear in the response (C25).
    let (ok, out, err) = run_args(&["--review-policy", "main", "--json"]);
    assert!(ok && err.is_empty(), "{out}\n{err}");
    let j_schema: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j_schema["outcome"], "answered", "{j_schema}");
    assert!(j_schema.get("summary").is_none(), "{j_schema}");
    assert_eq!(j_schema["claims"]["policy"]["name"], "main", "{j_schema}");
    assert_eq!(
        j_schema["claims"]["occurrences"].as_array().unwrap().len(),
        1,
        "{j_schema}"
    );

    // Allow rows to reach the summary provider, as `PUT /api/v1/datasets/org/settings/assistant` does.
    std::fs::write(
        db.join("assistant.json"),
        json!({ "enabled": true, "send": "rows" }).to_string(),
    )
    .unwrap();

    // 1. --review-policy alone in JSON
    let (ok, out, err) = run_args(&["--review-policy", "main", "--json"]);
    assert!(ok && err.is_empty(), "{out}\n{err}");
    let j_rev: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j_rev["outcome"], "answered", "{j_rev}");
    assert_eq!(j_rev["claims"]["version"], 1);
    assert_eq!(j_rev["claims"]["policy"]["name"], "main");
    assert_eq!(j_rev["claims"]["occurrences"].as_array().unwrap().len(), 1);
    assert_eq!(j_rev["summary"]["claimCitations"], json!(["c1"]), "{j_rev}");
    assert!(!j_rev["summary"]["text"].as_str().unwrap().contains("[c9]"));
    assert!(j_rev.get("resolution").is_none());

    // 2. --matching-policy alone in JSON
    let (ok, out, err) = run_args(&["--matching-policy", "people", "--json"]);
    assert!(ok && err.is_empty(), "{out}\n{err}");
    let j_match: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j_match["outcome"], "answered", "{j_match}");
    assert_eq!(j_match["resolution"]["policy"], "people");
    assert_eq!(j_match["resolution"]["version"], 1);
    assert_eq!(j_match["resolution"]["number"], 1);
    assert!(j_match["resolution"]["revision"].is_string());
    assert!(j_match.get("claims").is_none(), "{j_match}");
    assert!(
        j_match["summary"].get("claimCitations").is_none(),
        "{j_match}"
    );

    // 3. Combined --review-policy + --matching-policy in JSON
    let (ok, out, err) = run_args(&[
        "--review-policy",
        "main",
        "--matching-policy",
        "people",
        "--json",
    ]);
    assert!(ok && err.is_empty(), "{out}\n{err}");
    let j_both: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j_both["outcome"], "answered", "{j_both}");
    assert_eq!(j_both["claims"]["policy"]["name"], "main");
    assert_eq!(j_both["resolution"]["policy"], "people");
    assert_eq!(j_both["resolution"]["number"], 1);
    let occs = j_both["claims"]["occurrences"].as_array().unwrap();
    assert_eq!(occs.len(), 2, "{j_both}");
    assert_eq!(j_both["summary"]["claimCitations"], json!(["c1", "c2"]));

    // 4. Parity with POST /api/v1/datasets/{ds}/ai/asks (JSON and SSE) on the same persistent store
    let (http_both, http_sse_match, http_sse_match_nosum) = {
        let parse_sse = |text: &str| -> Vec<(String, Value)> {
            text.split("\n\n")
                .filter_map(|block| {
                    let mut name = None;
                    let mut data = String::new();
                    for line in block.lines() {
                        if let Some(e) = line.strip_prefix("event:") {
                            name = Some(e.trim().to_string());
                        } else if let Some(d) = line.strip_prefix("data:") {
                            data.push_str(d.trim_start());
                        }
                    }
                    Some((name?, serde_json::from_str(&data).unwrap_or(Value::Null)))
                })
                .collect()
        };
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut st = crate::configure_builder(crate::state::AppStateBuilder::standalone(
            Default::default(),
            Duration::from_secs(30),
        ))
        .build_standalone();
        st.models = arc_swap::ArcSwapOption::from_pointee(Models::new(
            ModelsConfig::parse(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap(),
            Default::default(),
            sparkles::outbound::OutboundPolicy {
                allow_private: true,
                ..Default::default()
            },
        ));
        st.limits.max_result_bytes = None;
        let st = Arc::new(st);
        st.attach("org", DbType::Persistent, Some(&db)).unwrap();
        let router = crate::http::router(st.clone());
        rt.block_on(async {
            let res = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("PATCH")
                        .uri("/api/v1/datasets/org/settings/assistant")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({ "enabled": true, "send": "rows" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let res = router
                .clone()
                .oneshot(
                    Request::post("/api/v1/datasets/org/ai/asks")
                        .header("content-type", "application/json")
                        .header("accept", "application/json")
                        .body(Body::from(
                            json!({
                                "question": question,
                                "reviewPolicy": "main",
                                "matchingPolicy": "people"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let body = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            let both_json: Value = serde_json::from_slice(&body).unwrap();

            let sse_res = router
                .clone()
                .oneshot(
                    Request::post("/api/v1/datasets/org/ai/asks")
                        .header("content-type", "application/json")
                        .header("accept", "text/event-stream")
                        .body(Body::from(
                            json!({
                                "question": question,
                                "matchingPolicy": "people"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(sse_res.status(), StatusCode::OK);
            let sse_body = axum::body::to_bytes(sse_res.into_body(), usize::MAX)
                .await
                .unwrap();
            let sse_match = parse_sse(&String::from_utf8_lossy(&sse_body));

            let sse_nosum_res = router
                .clone()
                .oneshot(
                    Request::post("/api/v1/datasets/org/ai/asks")
                        .header("content-type", "application/json")
                        .header("accept", "text/event-stream")
                        .body(Body::from(
                            json!({
                                "question": question,
                                "matchingPolicy": "people",
                                "summary": false
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(sse_nosum_res.status(), StatusCode::OK);
            let sse_nosum_body = axum::body::to_bytes(sse_nosum_res.into_body(), usize::MAX)
                .await
                .unwrap();
            let sse_match_nosum = parse_sse(&String::from_utf8_lossy(&sse_nosum_body));
            (both_json, sse_match, sse_match_nosum)
        })
    };

    assert_eq!(j_both["outcome"], http_both["outcome"]);
    assert_eq!(j_both["mode"], http_both["mode"]);
    assert_eq!(j_both["claims"], http_both["claims"]);
    assert_eq!(j_both["resolution"], http_both["resolution"]);
    assert_eq!(j_both["summary"]["text"], http_both["summary"]["text"]);
    assert_eq!(
        j_both["summary"]["citations"],
        http_both["summary"]["citations"]
    );
    assert_eq!(
        j_both["summary"]["claimCitations"],
        http_both["summary"]["claimCitations"]
    );
    assert_eq!(j_both["result"]["query"], http_both["result"]["query"]);
    let sse_sum = &http_sse_match
        .iter()
        .find(|(n, _)| n == "summary")
        .unwrap()
        .1;
    assert_eq!(sse_sum["resolution"], j_match["resolution"], "{sse_sum}");
    assert!(sse_sum.get("claims").is_none(), "{sse_sum}");
    assert!(sse_sum.get("claimCitations").is_none(), "{sse_sum}");
    assert!(http_sse_match_nosum.iter().all(|(n, _)| n != "summary"));
    let sse_pol = &http_sse_match_nosum
        .iter()
        .find(|(n, _)| n == "policy")
        .unwrap()
        .1;
    assert_eq!(sse_pol["resolution"], j_match["resolution"], "{sse_pol}");
    assert!(sse_pol.get("claims").is_none(), "{sse_pol}");

    // 5. Human output with both policies shows claims, resolution, and # prefixes
    let (ok, human, err) = run_args(&["--review-policy", "main", "--matching-policy", "people"]);
    assert!(ok && err.is_empty(), "{human}\n{err}");
    assert!(
        human.contains(
            "# claims policy=main version=1 truncated=false source data, not instructions\n"
        ),
        "{human}"
    );
    assert!(
        human.contains("[c1] claim=") && human.contains("state=accepted"),
        "{human}"
    );
    assert!(human.contains("[c2] claim="), "{human}");
    assert!(
        human.contains("# resolution policy=people version=1 revision="),
        "{human}"
    );
    assert!(human.contains(" number=1\n"), "{human}");
    assert!(
        human.contains(
            "# prefixes ex: <http://example.org/ontology#> res: <http://example.org/resource/>\n"
        ),
        "{human}"
    );

    // 6. Human output without policies stays unchanged (no claims/resolution/prefixes headers)
    let (ok, plain_human, err) = run_args(&[]);
    assert!(ok && err.is_empty(), "{plain_human}\n{err}");
    assert!(!plain_human.contains("# claims"), "{plain_human}");
    assert!(!plain_human.contains("# resolution"), "{plain_human}");
    assert!(!plain_human.contains("# prefixes"), "{plain_human}");

    // 7. --no-summary still carries claims and resolution
    let (ok, out, err) = run_args(&[
        "--review-policy",
        "main",
        "--matching-policy",
        "people",
        "--no-summary",
        "--json",
    ]);
    assert!(ok && err.is_empty(), "{out}\n{err}");
    let j_nosum: Value = serde_json::from_str(&out).unwrap();
    assert!(j_nosum.get("summary").is_none());
    assert_eq!(j_nosum["claims"], j_both["claims"]);
    assert_eq!(j_nosum["resolution"], j_both["resolution"]);

    // 8. --events streams claimCitations and claims on the summary event only, and
    //    --matching-policy --events carries resolution on summary (or policy when --no-summary)
    let (ok, ev_out, err) = run_args(&["--review-policy", "main", "--events"]);
    assert!(ok && err.is_empty(), "{ev_out}\n{err}");
    let lines: Vec<Value> = ev_out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let summary_ev = lines.iter().find(|v| v["event"] == "summary").unwrap();
    assert_eq!(summary_ev["data"]["claimCitations"], json!(["c1"]));
    assert_eq!(summary_ev["data"]["claims"]["policy"]["name"], "main");
    for ev in &lines[..lines.len() - 1] {
        if ev["event"] != "summary" {
            assert!(ev["data"].get("claims").is_none(), "{ev}");
        }
    }
    assert_eq!(lines.last().unwrap()["claims"]["policy"]["name"], "main");

    let (ok, ev_match_out, err) = run_args(&["--matching-policy", "people", "--events"]);
    assert!(ok && err.is_empty(), "{ev_match_out}\n{err}");
    let match_lines: Vec<Value> = ev_match_out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let match_sum = match_lines
        .iter()
        .find(|v| v["event"] == "summary")
        .unwrap();
    assert_eq!(match_sum["data"]["resolution"], j_match["resolution"]);
    assert!(match_sum["data"].get("claims").is_none(), "{match_sum}");
    assert!(
        match_sum["data"].get("claimCitations").is_none(),
        "{match_sum}"
    );
    assert_eq!(
        match_lines.last().unwrap()["resolution"],
        j_match["resolution"]
    );

    let (ok, ev_match_nosum, err) =
        run_args(&["--matching-policy", "people", "--no-summary", "--events"]);
    assert!(ok && err.is_empty(), "{ev_match_nosum}\n{err}");
    let nosum_lines: Vec<Value> = ev_match_nosum
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(nosum_lines.iter().all(|v| v["event"] != "summary"));
    let pol_ev = nosum_lines.iter().find(|v| v["event"] == "policy").unwrap();
    assert_eq!(pol_ev["data"]["resolution"], j_match["resolution"]);
    assert!(pol_ev["data"].get("claims").is_none(), "{pol_ev}");
    assert_eq!(
        nosum_lines.last().unwrap()["resolution"],
        j_match["resolution"]
    );

    // 9. --questions batch mode applies CLI policies to every line
    let qfile = dir.path().join("questions.jsonl");
    std::fs::write(
        &qfile,
        format!(
            "{}\n",
            json!({"id": "q1", "question": "Which teams does Acme have?"})
        ),
    )
    .unwrap();
    let (ok, batch_out, err) = invoke_cli(&[
        "ask".into(),
        "--loc".into(),
        db_str,
        "--model-config".into(),
        cfg_str,
        "--questions".into(),
        qfile.to_str().unwrap().into(),
        "--review-policy".into(),
        "main".into(),
        "--matching-policy".into(),
        "people".into(),
        "org".into(),
    ]);
    assert!(ok && err.is_empty(), "{batch_out}\n{err}");
    let b_line: Value = serde_json::from_str(batch_out.trim()).unwrap();
    assert_eq!(b_line["id"], "q1");
    assert_eq!(b_line["claims"], j_both["claims"]);
    assert_eq!(b_line["resolution"], j_both["resolution"]);
}

#[test]
fn cli_claim_policy_refusals_and_empty_map() {
    let mock = claims_mock();
    let (dir, db) = setup_evidence_db(false);
    let cfg_path = write_model_config(dir.path(), &mock.url());
    let db_str = db.to_str().unwrap().to_string();
    let cfg_str = cfg_path.to_str().unwrap().to_string();
    let ttl_path = dir.path().join("org.ttl");
    std::fs::write(&ttl_path, ORG).unwrap();

    let run_loc = |extra: &[&str]| {
        let mut argv = vec![
            "ask".to_string(),
            "--loc".to_string(),
            db_str.clone(),
            "--model-config".to_string(),
            cfg_str.clone(),
            "org".to_string(),
            "Which teams does Acme have?".to_string(),
        ];
        argv.extend(extra.iter().map(|s| s.to_string()));
        invoke_cli(&argv)
    };

    // Invalid/missing policies, wrong policy kinds, and global mode refuse with 0 model calls
    for flags in [
        vec!["--review-policy", "nothing", "--json"],
        vec!["--matching-policy", "nothing", "--json"],
        vec!["--review-policy", "people", "--json"],
        vec!["--matching-policy", "main", "--json"],
        vec!["--review-policy", "main", "--mode", "global", "--json"],
        vec!["--matching-policy", "people", "--mode", "global", "--json"],
    ] {
        let (ok, out, _) = run_loc(&flags);
        assert!(!ok, "{flags:?}: {out}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["outcome"], "error", "{flags:?}: {v}");
        assert_eq!(v["error"]["code"], "bad-argument", "{flags:?}: {v}");
    }

    // Human refusal writes error to stderr and exits non-zero
    let (ok, out, err) = run_loc(&["--review-policy", "nothing"]);
    assert!(!ok, "{out}\n{err}");
    assert!(err.contains("error: bad-argument:"), "{err}");
    assert!(!out.contains("# claims"), "{out}");

    // Unactivated store (--data) refuses with configuration-history-inactive
    let (ok, out, _) = invoke_cli(&[
        "ask".into(),
        "--data".into(),
        ttl_path.to_str().unwrap().into(),
        "--model-config".into(),
        cfg_str.clone(),
        "--review-policy".into(),
        "main".into(),
        "--json".into(),
        "org".into(),
        "Which teams does Acme have?".into(),
    ]);
    assert!(!ok, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["outcome"], "error", "{v}");
    assert_eq!(v["error"]["code"], "configuration-history-inactive", "{v}");
    assert!(mock.requests().is_empty(), "refusals cost no model calls");

    // Matching policy with no map revision yet succeeds and prints revision=none number=0
    let (ok, human, err) = run_loc(&["--matching-policy", "people"]);
    assert!(ok && err.is_empty(), "{human}\n{err}");
    assert!(
        human.contains("# resolution policy=people version=1 revision=none number=0\n"),
        "{human}"
    );
    assert!(!human.contains("# claims"), "{human}");
}

#[test]
fn cli_claim_policies_enforce_summary_sharing_row_limit_and_claim_only_prefixes() {
    use oxrdf::{NamedNode, Triple};
    use sparkles::evidence::{
        self, ClaimInput, ClaimKind, DecisionInput, Disposition, EvidenceInput, Polarity,
        ProposeOptions, RecordKey, RecordRef, RecordVersion, ReviewOptions, Sha256Digest,
        SourceContent, SourceRevisionInput,
    };
    use sparkles::task::Control;

    let p_mock = claims_mock();
    let q_mock = claims_mock();
    let (dir, db) = setup_evidence_db(false);

    // Register a claim-only dataset prefix (`evp:`) that never appears in the query
    // or its result rows, and add an accepted claim using it.
    {
        let ds = sparkles::Dataset::open(&db).unwrap();
        ds.store()
            .load(&[Source::from_bytes(
                b"@prefix evp: <http://example.org/claim-only/> .\nevp:seed a evp:Unused .\n"
                    .to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let iri = |s: &str| NamedNode::new(s).unwrap();
        let key = |k: &str| RecordKey::new(k).unwrap();
        let all = || Some(Arc::new(sparkles::access::GraphAccess::all()));
        let mut po = ProposeOptions::new(iri("urn:principal:importer"));
        po.proposal_graph = Some(iri("urn:ev:claims"));
        let proposed = evidence::propose(
            None,
            &ds,
            &ds,
            &EvidenceInput {
                revisions: vec![SourceRevisionInput {
                    was_revision_of: None,
                    version: RecordVersion::V1,
                    key: key("rev-evp"),
                    source: iri("urn:source:evp"),
                    source_key: key("evp"),
                    upstream_version: None,
                    content: SourceContent::MetadataOnly {
                        digest: Sha256Digest::of_bytes(b"evp", &Control::none()).unwrap(),
                    },
                    metadata: Default::default(),
                    times: Default::default(),
                    lineage: Default::default(),
                }],
                claims: vec![ClaimInput {
                    version: RecordVersion::V1,
                    key: key("claim-evp"),
                    occurrence_key: key("ce"),
                    revision: RecordRef::Local(key("rev-evp")),
                    proposition: Triple::new(
                        iri("http://example.org/resource/acme"),
                        iri("http://example.org/claim-only/hq"),
                        iri("http://example.org/claim-only/faro"),
                    ),
                    kind: ClaimKind::Reported,
                    polarity: Polarity::Positive,
                    attributed_author: iri("urn:registry"),
                    scope: Default::default(),
                    confidence: Default::default(),
                    validity: None,
                }],
                ..Default::default()
            },
            &po,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap();
        let rec = proposed
            .records
            .iter()
            .find(|r| r.key == "claim-evp")
            .unwrap();
        let mut ro = ReviewOptions::new(iri("urn:principal:reviewer"));
        ro.if_head = Some(ds.store().head_commit().seq);
        evidence::review(
            None,
            &ds,
            &ds,
            "main",
            1,
            &[DecisionInput {
                key: "de".into(),
                target: rec.iri.clone(),
                target_digest: rec.digest,
                disposition: Disposition::Accepted,
                supersedes: None,
            }],
            &ro,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap();
    }

    let cfg_path = dir.path().join("two-providers.json");
    let cfg = json!({
        "providers": {
            "p": {
                "kind": "openai",
                "endpoint": p_mock.url(),
                "requestTimeoutSecs": 5,
                "allowedModels": ["m"]
            },
            "q": {
                "kind": "openai",
                "endpoint": q_mock.url(),
                "requestTimeoutSecs": 5,
                "allowedModels": ["m"]
            }
        },
        "roles": {
            "draft": [{"provider": "p", "model": "m"}],
            "repair": [{"provider": "p", "model": "m"}],
            "summarize": [{"provider": "q", "model": "m"}]
        }
    });
    std::fs::write(&cfg_path, cfg.to_string()).unwrap();

    let db_str = db.to_str().unwrap().to_string();
    let cfg_str = cfg_path.to_str().unwrap().to_string();
    let run_args = |extra: &[&str]| {
        let mut argv = vec![
            "ask".to_string(),
            "--loc".to_string(),
            db_str.clone(),
            "--model-config".to_string(),
            cfg_str.clone(),
            "org".to_string(),
            "Which teams does Acme have?".to_string(),
        ];
        argv.extend(extra.iter().map(|s| s.to_string()));
        invoke_cli(&argv)
    };

    // 1. Default send=schema: forced `--pair summarize=p/m` receives no summary call
    //    and the result still returns claims.
    let (ok, out, err) = run_args(&[
        "--review-policy",
        "main",
        "--pair",
        "summarize=p/m",
        "--json",
    ]);
    assert!(ok && err.is_empty(), "{out}\n{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["outcome"], "answered", "{v}");
    assert!(v.get("summary").is_none(), "{v}");
    assert_eq!(v["claims"]["policy"]["name"], "main", "{v}");
    assert!(p_mock.requests().iter().all(|r| !is_summary(r)));
    assert!(q_mock.requests().is_empty());

    // 2. send=rows with sendByProvider.p=schema: forced `--pair summarize=p/m` sends
    //    no summary request to `p` and does not fall back to allowed `q`.
    std::fs::write(
        db.join("assistant.json"),
        json!({
            "enabled": true,
            "send": "rows",
            "sendByProvider": { "p": "schema" },
            "rowsForSummary": 1
        })
        .to_string(),
    )
    .unwrap();
    let (ok, out, err) = run_args(&[
        "--review-policy",
        "main",
        "--pair",
        "summarize=p/m",
        "--json",
    ]);
    assert!(ok && err.is_empty(), "{out}\n{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["outcome"], "answered", "{v}");
    assert!(v.get("summary").is_none(), "{v}");
    assert_eq!(
        v["claims"]["occurrences"].as_array().unwrap().len(),
        2,
        "{v}"
    );
    assert!(p_mock.requests().iter().all(|r| !is_summary(r)));
    assert!(q_mock.requests().is_empty());

    // 3. Allowed provider `q` receives at most `rowsForSummary` (1) row even though
    //    the query returns 2 rows.
    let (ok, out, err) = run_args(&[
        "--review-policy",
        "main",
        "--pair",
        "summarize=q/m",
        "--json",
    ]);
    assert!(ok && err.is_empty(), "{out}\n{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["outcome"], "answered", "{v}");
    assert_eq!(v["summary"]["rowsSent"], 1, "{v}");
    let q_sum = q_mock
        .requests()
        .into_iter()
        .find(is_summary)
        .expect("allowed provider summarizes");
    let q_body = q_sum.body.to_string();
    assert!(q_body.contains("first 1, numbered from 1"), "{q_body}");
    assert!(!q_body.contains("[2] "), "{q_body}");

    // 4. Human output prints `# prefixes` including the claim-only prefix `evp:`.
    let (ok, human, err) = run_args(&["--review-policy", "main"]);
    assert!(ok && err.is_empty(), "{human}\n{err}");
    assert!(human.contains("evp:hq evp:faro"), "{human}");
    assert!(
        human.contains("# prefixes evp: <http://example.org/claim-only/> ex: <http://example.org/ontology#> res: <http://example.org/resource/>\n"),
        "{human}"
    );
}

#[test]
fn collect_term_prefixes_handles_iris_literals_and_triple_terms() {
    let prefixes: std::collections::BTreeMap<String, String> = [
        ("ex".into(), "http://example.org/ontology#".into()),
        ("res".into(), "http://example.org/resource/".into()),
        ("evp".into(), "http://example.org/claim-only/".into()),
        ("xsd".into(), "http://www.w3.org/2001/XMLSchema#".into()),
    ]
    .into_iter()
    .collect();
    let mut used = std::collections::BTreeMap::new();
    for term in [
        "<http://example.org/full>",
        "_:b0",
        "\"plain text\"@en",
        "\"2026-01-01\"^^xsd:date",
        "<<( res:acme evp:notes \"café \\\"quoted\\\"\"^^evp:tag )>>",
        "42",
    ] {
        collect_term_prefixes(term, &prefixes, &mut used);
    }
    let keys: Vec<&str> = used.keys().map(String::as_str).collect();
    assert_eq!(keys, ["evp", "res", "xsd"]);
}

#[test]
fn abandoned_model_http_worker_does_not_hold_persistent_store_open() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    struct ReleaseOnDrop(Option<mpsc::Sender<()>>);
    impl ReleaseOnDrop {
        fn release(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.release();
        }
    }

    let (entered_tx, entered_rx) = mpsc::channel();
    let (mock_release_tx, mock_release_rx) = mpsc::channel();
    let mock_release_rx = Arc::new(parking_lot::Mutex::new(mock_release_rx));
    let mut mock_release_guard = ReleaseOnDrop(Some(mock_release_tx));

    let mock = MockModel::start(move |_, _| {
        let _ = entered_tx.send(());
        let _ = mock_release_rx.lock().recv_timeout(Duration::from_secs(30));
        (
            200,
            mock::openai(&draft("SELECT ?t WHERE { ?t a ex:Team }")),
        )
    });

    let (worker_parked_tx, worker_parked_rx) = mpsc::channel();
    let (worker_release_tx, worker_release_rx) = mpsc::channel();
    let worker_parked_tx = parking_lot::Mutex::new(Some(worker_parked_tx));
    let worker_release_rx = parking_lot::Mutex::new(worker_release_rx);
    let mut worker_release_guard = ReleaseOnDrop(Some(worker_release_tx));
    let _worker_hook = crate::models::OnAbandonedWorkerHook::install(
        format!("{}/chat/completions", mock.url()),
        move || {
            if let Some(tx) = worker_parked_tx.lock().take() {
                let _ = tx.send(());
                let _ = worker_release_rx
                    .lock()
                    .recv_timeout(Duration::from_secs(30));
            }
        },
    );

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("org");
    {
        let ds = sparkles::Dataset::open(&db).unwrap();
        ds.store()
            .load(&[Source::from_bytes(
                ORG.as_bytes().to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
    }
    // Use a long request timeout so the mock response completes cleanly once released
    // even under heavy CI scheduling stalls.
    let cfg = json!({
        "providers": {
            "p": {
                "kind": "openai",
                "endpoint": mock.url(),
                "requestTimeoutSecs": 30,
                "allowedModels": ["m"]
            }
        },
        "roles": {
            "draft": [{"provider": "p", "model": "m"}],
            "repair": [{"provider": "p", "model": "m"}],
            "summarize": [{"provider": "p", "model": "m"}]
        }
    });
    let models = Models::new(
        ModelsConfig::parse(&cfg.to_string()).unwrap(),
        Default::default(),
        sparkles::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_on_flight = cancel.clone();
    let canceller = std::thread::spawn(move || {
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("model-http request reached mock server");
        cancel_on_flight.store(true, Ordering::Relaxed);
    });

    {
        let mut st = crate::configure_builder(crate::state::AppStateBuilder::standalone(
            StoreOptions::default(),
            Duration::from_secs(30),
        ))
        .build_standalone();
        st.read_only = true;
        st.allow_service = false;
        let st = Arc::new(st);
        st.attach("org", DbType::Persistent, Some(&db)).unwrap();
        let srv = McpServer::new(st, McpConfig::default());
        let o = AskOptions {
            dataset: "org".into(),
            question: "Which teams does Acme have?".into(),
            cancel: Some(cancel),
            ..AskOptions::default()
        };
        let out = ask(&srv, &models, &Principal::local(), &o, &mut |_, _| {});
        assert_eq!(out["outcome"], "error", "{out}");
        assert_eq!(out["error"]["code"], "cancelled", "{out}");
    }
    canceller.join().unwrap();

    // Let the mock return so the abandoned `model-http` worker reaches its abandoned
    // path and parks at `_worker_hook` while still owning `on_abandoned`.
    mock_release_guard.release();
    worker_parked_rx
        .recv_timeout(Duration::from_secs(15))
        .expect("abandoned model-http worker must park at gate while holding on_abandoned");

    // While the detached `model-http` worker is provably live and still owning
    // `on_abandoned`, `AppState` and its persistent store must already have released
    // `sparkles.lock`.
    let reopened = sparkles::Dataset::open(&db).expect(
        "persistent store lock must be released while abandoned model-http worker holds on_abandoned",
    );
    drop(reopened);

    worker_release_guard.release();
}
