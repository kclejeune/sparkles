//! Client certificates as principals (`[tls]`), without the handshake, which
//! `sparkles-tls` tests.

use super::*;
use sparkles_runtime::sparkles_tls::Profile;
use sparkles_runtime::sparkles_tls::client_auth::{ClientAuth, ClientAuthOptions, VerifiedCert};
use std::path::PathBuf;

/// Cards named by their DoD number, one of which is bob's.
const CARDS: &str = r#"
[tls]
principal = ["edipi", "cn"]
required_ekus = ["smartcard-logon"]
required_policies = ["2.16.840.1.101.3.2.1.3.13"]
[[tls.client_users]]
name = "1234567890"
user = "bob"
"#;

fn data(name: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../sparkles-tls/testdata")
        .join(name)
}

fn verifier(crls: &[PathBuf]) -> Arc<ClientAuth> {
    ClientAuth::open(
        ClientAuthOptions {
            crls: crls.to_vec(),
            ..ClientAuthOptions::new(data("ca.pem"))
        },
        Profile::default().provider(),
    )
    .unwrap()
}

/// The peer of a connection that presented `pem`.
fn peer(auth: &Arc<ClientAuth>, pem: &str) -> Peer {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let chain: Vec<_> = CertificateDer::pem_file_iter(data(pem))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let cert = VerifiedCert::new(&chain, auth.clone()).unwrap();
    Peer::Tls("127.0.0.2:1".parse().unwrap(), Some(cert))
}

async fn whoami(s: &AuthServer, peer: Peer) -> J {
    call_from(&s.app, peer, "GET", "/api/v1/auth/me", &[], "")
        .await
        .json()
}

#[tokio::test]
async fn a_card_is_its_mapped_user() {
    let s = build_extra(CARDS);
    let card = peer(&verifier(&[]), "card.pem");
    let w = whoami(&s, card.clone()).await;
    assert_eq!(w["principal"]["kind"], "cert");
    assert_eq!(w["principal"]["name"], "1234567890");
    assert_eq!(w["method"], "mtls");
    assert_eq!(w["datasets"]["wiki"], "write");
    assert!(w["expires"].as_str().unwrap().starts_with("21"), "{w}");

    // Authorization comes first
    let alice = b("alice");
    let r = call_from(
        &s.app,
        card,
        "GET",
        "/api/v1/auth/me",
        &[("authorization", &alice)],
        "",
    )
    .await;
    assert_eq!(r.json()["principal"]["kind"], "user");
}

#[tokio::test]
async fn a_certificate_without_the_policy_is_refused() {
    let s = build_extra(CARDS);
    let v = verifier(&[]);
    for pem in ["software.pem", "no-usage.pem"] {
        let p = peer(&v, pem);
        let r = call_from(&s.app, p.clone(), "GET", &format!("/wiki{ASK}"), &[], "").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{pem}: {}", r.text());
        // public routes answer it like an anonymous caller
        assert_eq!(whoami(&s, p).await["principal"]["kind"], "anonymous");
    }
}

#[tokio::test]
async fn without_the_table_a_certificate_is_nobody() {
    let s = build_extra("");
    let card = peer(&verifier(&[]), "card.pem");
    assert_eq!(whoami(&s, card).await["principal"]["kind"], "anonymous");
}

#[tokio::test]
async fn an_unmapped_certificate_is_admitted_like_an_external_identity() {
    let s = build_extra("[tls]\nprincipal = [\"cn\"]\n");
    let jane = peer(&verifier(&[]), "software.pem");
    let uri = format!("/wiki{ASK}");
    let r = call_from(&s.app, jane.clone(), "GET", &uri, &[], "").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let text = config_text(&s.fixture).replace(
        "allowed_groups = [\"sparkles\"]",
        "allowed_users = [\"jane\"]\nuser_roles = { jane = [\"wiki-editors\"] }",
    );
    std::fs::write(&s.config, text).unwrap();
    s.auth().reload().unwrap();
    let w = whoami(&s, jane).await;
    assert_eq!(w["principal"]["name"], "jane");
    assert_eq!(w["datasets"]["wiki"], "write");
    // a certificate without id-kp-clientAuth names nobody, whatever its name
    let none = peer(&verifier(&[]), "no-usage.pem");
    let r = call_from(&s.app, none, "GET", &uri, &[], "").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn only_browsers_need_the_csrf_token() {
    let s = build_extra(CARDS);
    let card = peer(&verifier(&[]), "card.pem");
    let post = |extra: &[(&'static str, String)]| {
        let mut h = vec![("content-type", "application/sparql-update".to_string())];
        h.extend_from_slice(extra);
        let (app, card) = (s.app.clone(), card.clone());
        async move {
            let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
            call_from(&app, card, "POST", "/wiki/update", &h, INSERT).await
        }
    };
    let r = post(&[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for browser in [
        ("sec-fetch-site", "same-origin"),
        ("cookie", "theme=dark"),
        ("referer", "https://kg.example.org/"),
        ("user-agent", "Mozilla/5.0 (X11; Linux x86_64)"),
    ] {
        let h = (browser.0, browser.1.to_string());
        let r = post(std::slice::from_ref(&h)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{browser:?}");
        let csrf = whoami(&s, card.clone()).await["csrfToken"]
            .as_str()
            .unwrap()
            .to_string();
        let r = post(&[h, ("x-sparkles-csrf", csrf)]).await;
        assert_eq!(r.status, StatusCode::OK, "{browser:?}: {}", r.text());
    }
}

#[tokio::test]
async fn a_revoked_card_loses_its_open_connection() {
    let s = build_extra(CARDS);
    let dir = tempfile::tempdir().unwrap();
    let crl = dir.path().join("issuing.crl");
    std::fs::copy(data("current.crl"), &crl).unwrap();
    std::fs::copy(data("root.crl"), dir.path().join("root.crl")).unwrap();
    let v = verifier(&[dir.path().to_path_buf()]);
    let card = peer(&v, "card.pem");
    let uri = format!("/wiki{ASK}");
    let r = call_from(&s.app, card.clone(), "GET", &uri, &[], "").await;
    assert_eq!(r.status, StatusCode::OK);
    std::fs::copy(data("revoked.crl"), &crl).unwrap();
    v.reload().unwrap();
    let r = call_from(&s.app, card, "GET", &uri, &[], "").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_token_ends_with_the_mapping_that_minted_it() {
    let s = build_extra(CARDS);
    let card = peer(&verifier(&[]), "card.pem");
    let r = call_from(
        &s.app,
        card,
        "POST",
        "/api/v1/auth/tokens",
        &[("content-type", "application/json")],
        r#"{"name":"ci"}"#,
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let token = bearer(r.json()["token"].as_str().unwrap());
    let uri = format!("/wiki{ASK}");
    let r = get_as(&s.app, &uri, Some(&token)).await;
    assert_eq!(r.status, StatusCode::OK);
    std::fs::write(&s.config, config_text(&Fixture::default())).unwrap();
    s.auth().reload().unwrap();
    let r = get_as(&s.app, &uri, Some(&token)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[test]
fn broken_tables_are_refused() {
    use sparkles_runtime::auth::config::FileConfig;
    for (table, says) in [
        ("[tls]\nprincipal = []", "tls.principal"),
        ("[tls]\nprincipal = [\"CN\"]", "tls.principal"),
        ("[tls]\nprincipal = [\"cn\", \"cn\"]", "twice"),
        (
            "[tls]\nprincipal = [\"cn\"]\nrequired_ekus = [\"smartcard\"]",
            "tls.required_ekus",
        ),
        (
            "[tls]\nprincipal = [\"cn\"]\nrequired_policies = [\"piv\"]",
            "tls.required_policies",
        ),
        (
            "[tls]\nprincipal = [\"cn\"]\nclient_users = [{ name = \"x\", user = \"nobody\" }]",
            "nobody",
        ),
    ] {
        let e = FileConfig::parse(&format!("version = 1\n{table}\n")).unwrap_err();
        assert!(format!("{e:#}").contains(says), "{table}: {e:#}");
    }
    FileConfig::parse("version = 1\n[tls]\nprincipal = [\"upn\"]\n").unwrap();
}
