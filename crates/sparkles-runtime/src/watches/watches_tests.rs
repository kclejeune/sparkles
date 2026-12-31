use super::*;

fn format(watch: serde_json::Value) -> u64 {
    let body = serde_json::json!({ "cursors": {}, "watches": [watch] });
    let bytes = sparkles::formats::settings_to_vec(FILE, &body).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    v["format"].as_u64().unwrap()
}

/// Releases before the kind `cert` read format 1 and would call the file corrupt.
#[test]
fn a_certificate_owner_needs_format_two() {
    let owned = |kind| format(serde_json::json!({ "owner": Owner::named(kind, "jane") }));
    assert_eq!(owned(Kind::User), 1);
    assert_eq!(owned(Kind::Cert), 2);
    let newer = parse(br#"{"format": 4}"#).err().unwrap();
    assert!(newer.contains("format 4"), "{newer}");
}

/// Releases before format 3 would drop these members at their next write.
#[test]
fn what_older_releases_would_lose_needs_format_three() {
    let owner = serde_json::json!({ "kind": "cert", "name": "jane" });
    let with = |k: &str, v: serde_json::Value| {
        let mut w = serde_json::json!({ "owner": owner, "scope": "subtree" });
        w[k] = v;
        format(w)
    };
    assert_eq!(with("mailOwn", true.into()), 3);
    assert_eq!(with("mailOwn", false.into()), 2);
    assert_eq!(with("scope", "inferred".into()), 3);
    let hid = serde_json::json!([{ "commit": 1 }, { "commit": 2, "view": "ab" }]);
    assert_eq!(with("matches", hid), 3);
    assert_eq!(with("matches", serde_json::json!([{ "commit": 1 }])), 2);
}

/// A match is shown to a reader that hides no more than was hidden when it was made.
#[test]
fn a_reader_is_shown_what_it_could_have_matched() {
    let made = |view: Option<&str>, inferred: bool| Match {
        commit: 1,
        time: String::new(),
        author: None,
        members: Vec::new(),
        count: 1,
        summary: false,
        partial: false,
        exact: true,
        own: false,
        inferred,
        view: view.map(str::to_string),
    };
    let reader = |view: Option<&str>, everything: bool| http::Sight {
        rules: None,
        view: view.map(str::to_string),
        everything,
    };
    let all = [
        made(None, false),
        made(None, true),
        made(Some("a"), false),
        made(Some("b"), false),
    ];
    let shown = |r: http::Sight| all.iter().map(|m| r.shows(m)).collect::<Vec<_>>();
    assert_eq!(shown(reader(None, true)), [true; 4]);
    assert_eq!(shown(reader(None, false)), [true, false, true, true]);
    assert_eq!(shown(reader(Some("a"), false)), [false, false, true, false]);
}
