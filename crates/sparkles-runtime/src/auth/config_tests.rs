use super::*;

#[test]
fn public_url_accepts_only_safe_deployment_prefixes() {
    assert!(check_public_url("https://qa.example.org/team/graphs/").is_ok());
    for url in [
        "http://qa.example.org/graphs",
        "https://qa.example.org/team/ui/graphs",
        "https://qa.example.org/team/%75i/graphs",
        "https://qa.example.org/team/%2e%2e",
        "https://qa.example.org/team%2fgraphs",
        "https://qa.example.org/graphs%3bpassword=SECRET",
        "https://qa.example.org/graphs#SECRET",
        "https://user:SECRET@qa.example.org/graphs",
    ] {
        let error = check_public_url(url).unwrap_err();
        assert!(!format!("{error:#}").contains("SECRET"));
    }
    assert!(
        FileConfig::parse(
            r#"version = 1
[cloudflare_access]
team_domain = "https://example.cloudflareaccess.com/graphs"
audience = ["test"]
"#
        )
        .is_err()
    );
}

const HASH: &str = "sha256:6b3a55e0261b0304143f805a24924d0c1c44524821305f31d9277843b8a10f4e";

#[cfg(unix)]
#[test]
fn auth_permissions_allow_group_read_without_a_warning() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.toml");
    std::fs::write(&path, "version = 1").unwrap();
    for mode in [0o440, 0o640, 0o660, 0o644] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let (_, warnings) = FileConfig::load(&path).unwrap();
        assert_eq!(
            warnings.iter().any(|w| w.contains("unsafe permissions")),
            matches!(mode, 0o660 | 0o644)
        );
    }
}

#[test]
fn inference_modes_default_to_hide_and_reject_legacy_flag() {
    for (value, hide, supported) in [
        ("", true, false),
        ("inferences = 'hide'", true, false),
        ("inferences = 'show'", false, false),
        ("inferences = 'supported'", false, true),
    ] {
        let text = format!(
            "version = 1\n[[protections]]\nname = 'private'\ndataset = 'ds'\npredicates = ['urn:p']\n{value}"
        );
        let cfg = FileConfig::parse(&text).unwrap();
        let p = cfg.protections[0].protection();
        assert_eq!(p.hide_inferences, hide);
        assert_eq!(
            matches!(p.graphs, Some(sparkles::access::Graphs::Only(g)) if g.supported_inferences),
            supported
        );
    }
    let legacy = "version = 1\n[[protections]]\nname = 'private'\ndataset = 'ds'\npredicates = ['urn:p']\nhide_inferences = false";
    assert!(FileConfig::parse(legacy).is_err());
}

#[test]
fn parses_the_example() {
    let cfg = FileConfig::parse(&format!(
        r#"
version = 1
[anonymous]
datasets = {{ public = "read" }}
[roles.wiki-editors]
datasets = {{ wiki = "write", "wiki-*" = "write" }}
[[users]]
name = "alice"
password = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA"
server = ["server-admin"]
[[users]]
name = "bob"
password = "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA"
roles = ["wiki-editors"]
[[tokens]]
name = "etl"
hash = "{HASH}"
datasets = {{ wiki = "write" }}
expires = "2027-06-30T00:00:00Z"
[cors]
origins = ["https://yasgui.example.org"]
"#
    ))
    .unwrap();
    assert_eq!(cfg.users.len(), 2);
    assert_eq!(cfg.realm, "sparkles");
    let w = cfg.warnings();
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("bob"));
    assert_eq!(
        cfg.summary(),
        "2 users, 1 token, 1 role, anonymous: public=read"
    );
}

#[test]
fn errors_name_the_key_and_position() {
    let e = FileConfig::parse("version = 1\n[[users]]\nname = \"x\"\ndataset = {}\n")
        .unwrap_err()
        .to_string();
    assert!(e.contains("dataset"), "{e}");
    assert!(e.contains("line 4"), "{e}");
    let bad = |t: &str| FileConfig::parse(t).unwrap_err().to_string();
    assert!(bad("version = 2").contains("version"));
    assert!(
        bad(
            "version = 1\n[[users]]\nname = \"a:b\"\npassword = \"$argon2id$v=19$m=8,t=1,p=1$x$y\""
        )
        .contains("user name")
    );
    assert!(bad("version = 1\n[[users]]\nname = \"a\"\npassword = \"plain\"").contains("argon2id"));
    assert!(
            bad("version = 1\n[[users]]\nname = \"a\"\npassword = \"$argon2id$v=19$m=8,t=1,p=1$x$y\"\nroles = [\"nope\"]")
                .contains("unknown role")
        );
    assert!(bad("version = 1\n[[tokens]]\nname = \"a\"\nhash = \"sha256:AB\"").contains("hash"));
    assert!(bad("version = 1\n[anonymous]\ndatasets = { \"a/b\" = \"read\" }").contains("pattern"));
    assert!(bad("version = 1\n[anonymous]\ndatasets = { a = \"owner\" }").contains("owner"));
    assert!(bad("version = 1\n[anonymous]\nserver = [\"root\"]").contains("root"));
    assert!(bad("version = 1\n[cors]\norigins = [\"*\"]").contains("cors"));
    assert!(bad("version = 1\n[cors]\norigins = [\"https://a.example/path\"]").contains("cors"));
    assert!(
        bad(&format!(
            "version = 1\n[[tokens]]\nname = \"a\"\nhash = \"{HASH}\"\nexpires = \"tomorrow\""
        ))
        .contains("expires")
    );
}

#[test]
fn helpers() {
    assert_eq!(
        argon2id_params("$argon2id$v=19$m=19456,t=2,p=1$abc$def"),
        Some((19456, 2, 1))
    );
    assert_eq!(
        argon2id_params("$argon2i$v=19$m=19456,t=2,p=1$abc$def"),
        None
    );
    assert!(parse_token_hash(HASH).is_some());
    assert!(parse_token_hash(&HASH.to_uppercase()).is_none());
    assert!(valid_pattern("*"));
    assert!(valid_pattern("team-*"));
    assert!(valid_pattern("a*b*"));
    assert!(!valid_pattern("a b"));
    assert!(!valid_pattern(""));
    assert!(crate::exposure::valid_origin("http://localhost:5173"));
    assert!(!crate::exposure::valid_origin("localhost:5173"));
}
