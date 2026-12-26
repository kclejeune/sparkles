//! Users, grants and rate limits (B12 and B13).
#![cfg(feature = "auth")]

use super::*;
use crate::auth_test_support::{self as support, AuthServer, Fixture, t_etl, t_old, tok, user_pw};

const GRAPHS: &str = r#"@prefix ex: <http://ex/> .
<http://ex/a/1> { ex:ann a ex:Person ; ex:name "Ann" . ex:ben a ex:Person ; ex:name "Ben" . }
<http://ex/b/1> { ex:ann ex:KNOWS ex:ben ; ex:salary 100 ; a ex:Boss . }
"#;

/// Users of the dataset `cy`, whose default graph is the union of its graphs.
fn users() -> String {
    format!(
        r#"
[[users]]
name = "ca"
password = "{a}"
[[users.grants]]
dataset = "cy"
level = "read"
graphs = ["http://ex/a/*"]

[[users]]
name = "cgsp"
password = "{gsp}"
[[users.grants]]
dataset = "cy"
level = "read"
endpoints = ["gsp-r"]
"#,
        a = user_pw("ca"),
        gsp = user_pw("cgsp"),
    )
}

async fn started(f: Fixture) -> (AuthServer, Bolt) {
    let s = AuthServer::build(f, |dir, config, f| {
        support::open_state_with(
            dir,
            config,
            f,
            |d| {
                let options = StoreOptions {
                    union_default_graph: true,
                    ..Default::default()
                };
                support::default_app_state(d, options)
            },
            |_, _| {},
            crate::router,
        )
    });
    let cy = s.state.attach("cy", DbType::Mem, None).unwrap();
    support::load_rdf(&cy.store, GRAPHS, oxrdfio::RdfFormat::TriG);
    let bolt = Bolt::over(s.state.clone(), None, Some("wiki"), Transport::Plain).await;
    (s, bolt)
}

fn with_users() -> Fixture {
    Fixture {
        extra: users(),
        ..Default::default()
    }
}

const COUNT: &str = "MATCH (n) RETURN count(n) AS n";

#[tokio::test]
async fn credentials_are_those_of_http() {
    let (_s, bolt) = started(with_users()).await;
    // a password, a token as the password of any name, and a bearer token
    for credentials in [
        basic("bob", "bob-pw"),
        basic("", &t_etl()),
        auth("bearer", &[("credentials", &t_etl())]),
    ] {
        let mut c = bolt.greeted().await;
        c.ask(0x6A, vec![credentials]).await.success();
        c.all(COUNT).await;
        let r = c.run_with("RETURN 1", NONE, db("secret")).await;
        assert_eq!(r.code(), "DatabaseNotFound");
    }
    let mut messages = Vec::new();
    for (credentials, code) in [
        (basic("bob", "wrong"), "Unauthorized"),
        (basic("nobody", "wrong"), "Unauthorized"),
        (basic("bob:x", "bob-pw"), "Unauthorized"),
        (
            auth("bearer", &[("credentials", &tok('Z'))]),
            "Unauthorized",
        ),
        (auth("bearer", &[("credentials", &t_old())]), "TokenExpired"),
        (auth("kerberos", &[("credentials", "x")]), "Unauthorized"),
    ] {
        let mut c = bolt.greeted().await;
        let r = c.ask(0x6A, vec![credentials]).await;
        assert_eq!(r.code(), code);
        messages.push(r.message());
        assert!(c.closed().await);
    }
    assert_eq!(messages[0], messages[1]);
}

/// The anonymous user has the grants of `[anonymous]`.
#[tokio::test]
async fn a_logon_without_credentials_is_anonymous() {
    let (_s, bolt) = started(with_users()).await;
    let mut c = bolt.client().await;
    c.all_with(COUNT, NONE, db("public")).await;
    // the default dataset is unreadable, and so is the name without one
    let r = c.run(COUNT).await;
    assert_eq!(r.code(), "DatabaseNotFound");
    c.reset().await;
    let (rows, _) = c.all("SHOW DATABASES YIELD name").await;
    assert_eq!(rows, [json!(["public"])]);
}

#[tokio::test]
async fn an_unreadable_database_does_not_exist() {
    let (_s, bolt) = started(with_users()).await;
    let mut c = bolt.login("bob", "bob-pw").await;
    let mut seen = Vec::new();
    for name in ["secret", "absent"] {
        for tag in [0x10, 0x11, 0x66] {
            let fields = match tag {
                0x10 => vec![text("RETURN 1"), dict(NONE), db(name)],
                0x11 => vec![db(name)],
                _ => vec![dict(NONE), Value::List(vec![]), db(name)],
            };
            let r = c.ask(tag, fields).await;
            assert_eq!(r.code(), "DatabaseNotFound");
            seen.push(r.message().replace(name, "X"));
            c.reset().await;
        }
    }
    seen.dedup();
    assert_eq!(seen.len(), 1, "{seen:?}");
}

/// A16 of F01, and an endpoint grant without `query`.
#[tokio::test]
async fn a_query_sees_the_graphs_of_its_user() {
    let (_s, bolt) = started(with_users()).await;
    let knows = "MATCH ()-[:KNOWS]->() RETURN count(*) AS n";
    let mut alice = bolt.login("alice", "alice-pw").await;
    let (rows, end) = alice.all_with(knows, NONE, db("cy")).await;
    assert_eq!((rows, statuses(&end)), (vec![json!([1])], vec!["00000"]));
    let mut a = bolt.login("ca", "ca-pw").await;
    let (rows, end) = a.all_with(knows, NONE, db("cy")).await;
    assert_eq!(
        (rows, statuses(&end)),
        (vec![json!([0])], vec!["01N51", "00000"])
    );
    let node = "MATCH (n {name: 'Ann'}) RETURN n";
    let (rows, _) = a.all_with(node, NONE, db("cy")).await;
    assert_eq!(rows[0][0]["4E"][1], json!(["Person"]));
    assert_eq!(rows[0][0]["4E"][2], json!({ "name": "Ann" }));
    let (rows, _) = a.all_with("CALL db.labels()", NONE, db("cy")).await;
    assert_eq!(rows, [json!(["Person"])]);
    let mut gsp = bolt.login("cgsp", "cgsp-pw").await;
    for tag in [0x10, 0x11] {
        let fields = match tag {
            0x10 => vec![text("RETURN 1"), dict(NONE), db("cy")],
            _ => vec![db("cy")],
        };
        assert_eq!(gsp.ask(tag, fields).await.code(), "Forbidden");
        gsp.reset().await;
    }
}

#[tokio::test]
async fn a_change_of_the_policy_reaches_open_connections() {
    let (s, bolt) = started(with_users()).await;
    let mut c = bolt.login("bob", "bob-pw").await;
    let mut etl = bolt.greeted().await;
    let token = auth("bearer", &[("credentials", &t_etl())]);
    etl.ask(0x6A, vec![token]).await.success();
    etl.all(COUNT).await;
    c.begin(dict(NONE)).await.success();
    c.all(COUNT).await;
    let mut done = bolt.login("bob", "bob-pw").await;
    done.begin(dict(NONE)).await.success();
    done.all(COUNT).await;
    // bob loses wiki, and the token is gone
    let mut text = support::config_text(&Fixture {
        bob_wiki: false,
        ..with_users()
    });
    text = text.replace(
        &sparkles_runtime::auth::token_hash(&t_etl()),
        &sparkles_runtime::auth::token_hash(&tok('Q')),
    );
    std::fs::write(&s.config, text).unwrap();
    s.auth().reload().unwrap();
    assert_eq!(c.run(COUNT).await.code(), "AuthorizationExpired");
    // the end of a transaction whose results are read is a request too
    assert_eq!(done.commit().await.code(), "AuthorizationExpired");
    c.reset().await;
    assert_eq!(c.run(COUNT).await.code(), "DatabaseNotFound");
    c.reset().await;
    c.all_with(COUNT, NONE, db("team-a")).await;
    assert_eq!(etl.run(COUNT).await.code(), "TokenExpired");
    // another user on the same connection
    c.ask(0x6B, vec![]).await.success();
    c.ask(0x6A, vec![basic("alice", "alice-pw")])
        .await
        .success();
    c.all_with(COUNT, NONE, db("secret")).await;
}

#[tokio::test]
async fn rate_limits_count_queries_and_logins() {
    let (_s, bolt) = started(Fixture {
        rate_limits: vec!["query=3/min", "preauth=2/min"],
        ..with_users()
    })
    .await;
    let mut c = bolt.login("bob", "bob-pw").await;
    for _ in 0..3 {
        c.all("RETURN 1").await;
    }
    let r = c.run("RETURN 1").await;
    assert_eq!(r.code(), "NoThreadsAvailable");
    assert!(r.message().contains("Retry after"));
    for code in ["Unauthorized", "Unauthorized", "AuthenticationRateLimit"] {
        let mut c = bolt.greeted().await;
        let r = c.ask(0x6A, vec![basic("bob", "wrong")]).await;
        assert_eq!(r.code(), code);
    }
}

/// A client certificate is the user of a logon without credentials, and explicit
/// credentials come first.
#[cfg(feature = "tls")]
#[tokio::test]
async fn a_certificate_names_a_user() {
    use rustls::pki_types::{CertificateDer, pem::PemObject as _};
    use sparkles_runtime::sparkles_tls::Profile;
    use sparkles_runtime::sparkles_tls::client_auth::{
        ClientAuth, ClientAuthOptions, VerifiedCert,
    };
    let data = |name: &str| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../sparkles-tls/testdata")
            .join(name)
    };
    let (s, _bolt) = started(Fixture {
        extra: r#"
[tls]
principal = ["edipi", "cn"]
[[tls.client_users]]
name = "1234567890"
user = "bob"
"#
        .into(),
        ..Default::default()
    })
    .await;
    let options = ClientAuthOptions::new(data("ca.pem"));
    let verifier = ClientAuth::open(options, Profile::default().provider()).unwrap();
    let chain: Vec<_> = CertificateDer::pem_file_iter(data("card.pem"))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let cert = VerifiedCert::new(&chain, verifier).unwrap();
    let card = Peer::Tls("127.0.0.2:1".parse().unwrap(), Some(cert));
    let p = logon::logon(&s.state, &card, None).await.ok().unwrap();
    assert!(p.can("wiki", Level::Write) && !p.can("secret", Level::Read));
    let wrong = HeaderValue::from_str(&support::basic("bob", "wrong")).unwrap();
    let refused = logon::logon(&s.state, &card, Some(wrong)).await;
    assert_eq!(refused.err(), Some(Refused::Invalid));
}
