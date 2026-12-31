use super::*;

#[test]
fn reviewed_questions_require_inference_support_and_exclude_agent_graphs() {
    let principal = Principal::local().reviewed_only(&["urn:agent:*".into()]);
    let view = principal.view("ds", Endpoint::Query).unwrap();
    assert!(!view.read.allows_named_iri("urn:agent:memory"));
    assert!(view.read.allows_named_iri(INFERRED_GRAPH));
    assert!(view.hides_triples());
    assert!(Principal::local().view("ds", Endpoint::Query).is_none());
}

#[test]
fn stored_query_owners_carry_their_kind() {
    let who = |kind, scheme| Principal::new(kind, "bob", scheme, Access::of(Grants::default()));
    // a Basic-auth user and a UI session of the same user are one owner
    assert_eq!(who(Kind::User, Scheme::Basic).identity(), Some("user:bob"));
    assert_eq!(
        who(Kind::User, Scheme::Session).identity(),
        Some("user:bob")
    );
    // callers of other kinds with the same name are not
    assert_eq!(
        who(Kind::Oidc, Scheme::Session).identity(),
        Some("oidc:bob")
    );
    assert_eq!(
        who(Kind::Proxy, Scheme::Proxy).identity(),
        Some("proxy:bob")
    );
    assert_eq!(
        who(Kind::Token, Scheme::Bearer).identity(),
        Some("token:bob")
    );
    assert_eq!(who(Kind::Anonymous, Scheme::None).identity(), None);
    assert_eq!(Principal::local().identity(), None);
}

#[test]
fn globs() {
    assert!(glob("*", "anything"));
    assert!(glob("*", ""));
    assert!(glob("wiki", "wiki"));
    assert!(!glob("wiki", "wiki2"));
    assert!(glob("wiki-*", "wiki-"));
    assert!(glob("wiki-*", "wiki-sandbox"));
    assert!(!glob("wiki-*", "wiki"));
    assert!(glob("team-*-prod", "team-a-prod"));
    assert!(glob("team-*-prod", "team--prod"));
    assert!(!glob("team-*-prod", "team-a-dev"));
    assert!(glob("*a*b*", "xxaxxbxx"));
    assert!(!glob("*a*b*", "xxbxxaxx"));
    assert!(!glob("Wiki", "wiki"));
    assert!(glob("a**", "abc"));
}

#[test]
fn levels_union_and_server_admin() {
    let g = Grants {
        datasets: vec![
            ("wiki".into(), Level::Write),
            ("team-*".into(), Level::Read),
            ("*".into(), Level::Read),
            ("team-a".into(), Level::Admin),
        ],
        server: vec![ServerPerm::Metrics],
        ..Default::default()
    };
    assert_eq!(g.level("wiki"), Some(Level::Write));
    assert_eq!(g.level("team-a"), Some(Level::Admin));
    assert_eq!(g.level("team-b"), Some(Level::Read));
    assert_eq!(g.level("other"), Some(Level::Read));
    assert!(g.has(ServerPerm::Metrics));
    assert!(!g.has(ServerPerm::Federate));
    let none = Grants::default();
    assert_eq!(none.level("wiki"), None);
    let admin = Grants {
        datasets: vec![],
        server: vec![ServerPerm::ServerAdmin],
        ..Default::default()
    };
    assert_eq!(admin.level("anything"), Some(Level::Admin));
    assert!(admin.has(ServerPerm::Federate));
    let p = Principal::local();
    let bob = Access {
        grants: g.clone(),
        scopes: vec![Scope {
            datasets: [("team-*".to_string(), Level::Admin)].into(),
            server: vec![],
        }],
    };
    assert_eq!(bob.level("team-a"), Some(Level::Admin));
    assert_eq!(bob.level("team-b"), Some(Level::Read));
    assert_eq!(bob.level("wiki"), None);
    assert!(!bob.has(ServerPerm::Metrics));
    let all = Access {
        grants: g.clone(),
        scopes: vec![Scope::all(), Scope::all()],
    };
    assert_eq!(all.level("wiki"), Some(Level::Write));
    assert!(all.has(ServerPerm::Metrics));
    assert!(!all.has(ServerPerm::Federate));
    // server-admin in a scope does not widen its datasets
    let narrow = Access {
        grants: admin.clone(),
        scopes: vec![Scope {
            datasets: [("wiki".to_string(), Level::Read)].into(),
            server: vec!["server-admin".into()],
        }],
    };
    assert_eq!(narrow.level("wiki"), Some(Level::Read));
    assert_eq!(narrow.level("other"), None);
    assert!(narrow.has(ServerPerm::Metrics));
    assert!(p.can("x", Level::Admin));
    assert_eq!(p.access("x"), None);
    assert_eq!(p.log_name(), None);
}
