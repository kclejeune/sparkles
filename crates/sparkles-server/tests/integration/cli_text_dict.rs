//! `sparkles text-dict`: install a dictionary from a local source, list it, and index and
//! search a database with its analyzer, run as the real binary.

use crate::common;
use std::process::Output;

const FIXTURE: &str = r#"
@prefix ex: <http://example.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:a rdfs:label "研究生命起源"@zh .
ex:b rdfs:label "研究生"@zh .
"#;

#[track_caller]
fn expect(args: &[&str], dicts: &str, code: i32) -> Output {
    common::expect_exit(
        common::cli().args(args).env("SPARKLES_TEXT_DICTS", dicts),
        code,
        args,
    )
}

#[test]
fn text_dict_install_list_and_search() {
    let dir = tempfile::tempdir().unwrap();
    let dicts = dir.path().join("dicts");
    let dicts = dicts.to_str().unwrap();
    let list = dir.path().join("dict.txt");
    std::fs::write(
        &list,
        "研究 2000 vn\n研究生 300 n\n生命 1500 n\n起源 800 n\n",
    )
    .unwrap();
    let license = dir.path().join("LICENSE");
    std::fs::write(&license, "test words\n").unwrap();

    // a layout that does not suit the name is refused
    expect(
        &[
            "index",
            "text",
            "dict",
            "install",
            "ja-dict",
            "--from",
            list.to_str().unwrap(),
            "--dir",
            dicts,
        ],
        dicts,
        1,
    );
    expect(
        &[
            "index",
            "text",
            "dict",
            "install",
            "zh-dict",
            "--from",
            list.to_str().unwrap(),
            "--license",
            license.to_str().unwrap(),
            "--dir",
            dicts,
        ],
        dicts,
        0,
    );
    let o = expect(
        &[
            "index", "text", "dict", "list", "--format", "json", "--dir", dicts,
        ],
        dicts,
        0,
    );
    let rows: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["name"], "zh-dict");
    assert_eq!(rows[0]["words"], 4);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("dicts/zh-dict.license.txt")).unwrap(),
        "test words\n"
    );

    let data = dir.path().join("data.ttl");
    std::fs::write(&data, FIXTURE).unwrap();
    let db = dir.path().join("db");
    let db = db.to_str().unwrap();
    expect(
        &["load", "--create", "--store", db, data.to_str().unwrap()],
        dicts,
        0,
    );
    expect(
        &[
            "index",
            "text",
            "build",
            "--store",
            db,
            "--predicate",
            "http://www.w3.org/2000/01/rdf-schema#label",
            "--language",
            "zh=zh-dict",
            "--text-dicts",
            dicts,
        ],
        dicts,
        0,
    );
    let q = "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> \
             PREFIX text: <http://jena.apache.org/text#> \
             SELECT ?s WHERE { ?s text:query (rdfs:label '研究' 'lang:zh') }";
    let o = expect(&["query", "--store", db, "--format", "tsv", q], dicts, 0);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("<http://example.org/a>"), "{out}");
    assert!(!out.contains("<http://example.org/b>"), "{out}");
}

#[test]
fn smartcn_directory_and_atomic_user_dictionary_install() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let dir = path.to_str().unwrap();
    std::fs::write(
        path.join("coredict.txt"),
        "始##始 100000\n末##末 100000\n研究 2000\n生命 1500\n",
    )
    .unwrap();
    std::fs::write(path.join("bigramdict.txt"), "研究@生命 800\n").unwrap();
    expect(
        &["index", "text", "dict", "install", "zh-dict", "--from", dir],
        dir,
        0,
    );
    let bytes = std::fs::read(path.join("zh-dict.sdict")).unwrap();
    let d = sparkles::text::dict::Dictionary::from_bytes(&bytes).unwrap();
    assert_eq!(d.layout(), sparkles::text::dict::Layout::SmartCn);
    for (name, line) in [
        ("ja-dict", "東京大学,東京 大学,トウキョウ ダイガク,名詞"),
        ("ko-dict", "세종시 세종 시"),
    ] {
        let source = path.join("user.txt");
        std::fs::write(&source, line).unwrap();
        let args = [
            "index",
            "text",
            "dict",
            "install-user",
            name,
            "--from",
            source.to_str().unwrap(),
        ];
        expect(&args, dir, 0);
        let file = path.join(format!("{name}.user.txt"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), line);
        std::fs::write(&source, [0xff]).unwrap();
        expect(&args, dir, 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), line);
    }
}

#[test]
fn smartcn_sidecars_are_replaced_without_truncation_and_failure_keeps_old_dictionary() {
    use std::fs;
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let dir = path.to_str().unwrap();
    let core = path.join("coredict.txt");
    let source = path.join("LICENSE");
    let license = path.join("zh-dict.license.txt");
    let metadata = path.join("zh-dict.json");
    let dictionary = path.join("zh-dict.sdict");
    let args = [
        "index",
        "text",
        "dict",
        "install",
        "zh-dict",
        "--from",
        dir,
        "--license",
        source.to_str().unwrap(),
    ];
    fs::write(
        &core,
        "始##始 100000\n末##末 100000\n研究 2000\n生命 1500\n",
    )
    .unwrap();
    fs::write(path.join("bigramdict.txt"), "研究@生命 800\n").unwrap();
    fs::write(&source, "first").unwrap();
    expect(&args, dir, 0);
    let old = fs::read(&metadata).unwrap();
    fs::hard_link(&metadata, path.join("old.json")).unwrap();
    fs::hard_link(&license, path.join("old.license")).unwrap();
    fs::write(&source, "second").unwrap();
    fs::write(
        &core,
        "始##始 100000\n末##末 100000\n研究 5000\n生命 1500\n",
    )
    .unwrap();
    expect(&args, dir, 0);
    assert_eq!(fs::read(path.join("old.json")).unwrap(), old);
    assert_eq!(fs::read(path.join("old.license")).unwrap(), b"first");
    assert_ne!(fs::read(&metadata).unwrap(), old);
    let installed = fs::read(&dictionary).unwrap();
    let d = sparkles::text::dict::Dictionary::from_bytes(&installed).unwrap();
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(&metadata).unwrap()).unwrap();
    assert_eq!(meta["sha256"], d.sha256);
    fs::remove_file(&metadata).unwrap();
    fs::create_dir(&metadata).unwrap();
    fs::write(&source, "third").unwrap();
    fs::write(
        &core,
        "始##始 100000\n末##末 100000\n研究 1000\n生命 1500\n",
    )
    .unwrap();
    expect(&args, dir, 1);
    assert_eq!(fs::read(dictionary).unwrap(), installed);
    assert_eq!(fs::read(license).unwrap(), b"second");
}
