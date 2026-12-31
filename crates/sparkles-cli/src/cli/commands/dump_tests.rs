use super::*;
use crate::http::jena_formats::JenaFormat;
use clap::Parser;

#[derive(clap::Parser)]
struct Cli {
    #[command(flatten)]
    dump: DumpArgs,
}

fn args(a: &[&str]) -> DumpArgs {
    Cli::try_parse_from(std::iter::once("dump").chain(a.iter().copied()))
        .unwrap()
        .dump
}

fn db() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let loc = dir.path().join("db");
    let store = sparkles::store::Store::open(&loc, StoreOptions::default()).unwrap();
    store.set_prefix("ex", "http://e/").unwrap();
    sparkles::sparql::update::update(
        &store,
        "INSERT DATA { <http://e/a> <http://e/p> 1 . \
             GRAPH <http://e/g> { <http://e/b> <http://e/p> 2 } \
             GRAPH <http://e/h> { <http://e/c> <http://e/p> 3 } }",
        &Default::default(),
    )
    .unwrap();
    drop(store);
    (dir, loc)
}

fn dump(loc: &std::path::Path, extra: &[&str], out: &str) -> String {
    let dir = loc.parent().unwrap();
    let file = dir.join(out);
    let mut a = vec![
        "--loc",
        loc.to_str().unwrap(),
        "--out",
        file.to_str().unwrap(),
    ];
    a.extend_from_slice(extra);
    run(args(&a), StoreOptions::default()).unwrap();
    let bytes = std::fs::read(&file).unwrap();
    let mut r = Codec::from_extension(&file)
        .unwrap_or_default()
        .reader(std::io::Cursor::new(bytes), None)
        .unwrap();
    let mut s = Vec::new();
    std::io::Read::read_to_end(&mut r, &mut s).unwrap();
    String::from_utf8_lossy(&s).into_owned()
}

/// The response's own length shrinks with every chunk, so the first one is kept.
#[cfg(feature = "auth")]
#[test]
fn a_download_keeps_the_length_of_its_body() {
    use std::io::{BufRead, Read};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let remote = crate::remote::Remote::open_base(base).unwrap();
    let plan = Plan::new(&args(&["--loc", "db"])).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let transfer = download::Transfer::new(&runtime, &plan, &remote).unwrap();
    let (resume, wait) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut reader = std::io::BufReader::new(conn.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
            line.clear();
        }
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
            .unwrap();
        conn.write_all(&[b'x'; 50]).unwrap();
        wait.recv().unwrap();
        conn.write_all(&[b'x'; 50]).unwrap();
    });
    let mut body = transfer
        .send(transfer.request(reqwest::Method::GET, "/ds/data"))
        .unwrap()
        .part(0, 1);
    body.read_exact(&mut [0; 50]).unwrap();
    assert_eq!(body.progress(), Some((50, Some(100))));
    resume.send(()).unwrap();
    body.read_exact(&mut [0; 50]).unwrap();
    assert_eq!(body.read(&mut [0]).unwrap(), 0);
    assert_eq!(body.progress(), Some((100, Some(100))));
    server.join().unwrap();
}

#[cfg(feature = "auth")]
#[test]
fn cancellation_interrupts_a_stalled_body() {
    use std::io::{BufRead, Read};
    use std::time::Duration;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let remote = crate::remote::Remote::open_base(base).unwrap();
    let plan = Plan::new(&args(&["--loc", "db"])).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let transfer = download::Transfer::new(&runtime, &plan, &remote).unwrap();
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = std::io::BufReader::new(&conn);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
            line.clear();
        }
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nx")
            .unwrap();
        let _ = conn.read(&mut [0]);
    });
    let mut body = transfer
        .send(transfer.request(reqwest::Method::GET, "/ds/data"))
        .unwrap();
    body.read_exact(&mut [0]).unwrap();
    let wake = plan.wake.clone();
    let cancelled = plan.cancelled.clone();
    runtime.spawn(async move {
        tokio::task::yield_now().await;
        cancelled.store(true, Ordering::Relaxed);
        wake.notify_one();
    });
    assert!(
        body.read_exact(&mut [0])
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    drop(body);
    drop(runtime);
    server.join().unwrap();
}

#[test]
fn cancelled_and_failed_writes_cannot_publish() {
    struct Full;
    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::StorageFull.into())
        }
    }
    let mut output = Destination {
        inner: Full,
        closed: Default::default(),
        attempted: Default::default(),
        failed: Default::default(),
        bytes: Default::default(),
        limit: None,
        cancelled: Arc::default(),
    };
    output.cancelled.store(true, Ordering::Relaxed);
    assert!(
        output
            .write_all(b"data")
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    assert!(!output.attempted.get());
    output.cancelled.store(false, Ordering::Relaxed);
    assert_eq!(
        output.write_all(b"data").unwrap_err().kind(),
        std::io::ErrorKind::StorageFull
    );
    assert!(output.attempted.get());
    assert!(output.failed.replace(false));
    assert!(output.flush().is_err());
    assert!(output.failed.get());
    assert_eq!(output.bytes.get(), 0);
}

#[test]
fn compressed_dump_limit_includes_the_footer_and_preserves_old_output() {
    let (dir, loc) = db();
    let file = dir.path().join("out.nq.gz");
    dump(&loc, &[], "out.nq.gz");
    let encoded = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"old").unwrap();
    let write = |limit: usize| {
        run(
            args(&[
                "--loc",
                loc.to_str().unwrap(),
                "--out",
                file.to_str().unwrap(),
                "--max-bytes",
                &limit.to_string(),
            ]),
            StoreOptions::default(),
        )
    };
    assert!(write(encoded.len() - 1).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"old");
    assert!(
        !std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".sparkles-out-"))
    );
    write(encoded.len()).unwrap();
    assert_eq!(std::fs::read(file).unwrap(), encoded);
}

#[test]
fn formats_from_the_flag_and_the_extension() {
    let a = args(&["--loc", "x", "--graph", "default", "--out", "d.ttl.gz"]);
    assert_eq!(
        Plan::new(&a).unwrap().syntax,
        Syntax::Rdf(RdfFormat::Turtle)
    );
    let a = args(&["--loc", "x", "--out", "d.trix", "--format", "rt"]);
    assert_eq!(
        Plan::new(&a).unwrap().syntax,
        Syntax::Jena(JenaFormat::Thrift)
    );
    let a = args(&["--loc", "x", "--out", "d.backup"]);
    assert!(Plan::new(&a).unwrap().plain_nquads());
    let a = args(&["--loc", "x", "--format", "nt", "--graph", "http://e/g"]);
    assert!(
        Plan::new(&a).unwrap().merge,
        "a named graph in a triple syntax"
    );
    assert!(Plan::new(&args(&["--loc", "x", "--format", "nope"])).is_err());
}

#[test]
fn dumps_in_each_syntax() {
    let (_dir, loc) = db();
    let nq = dump(&loc, &[], "all.nq.zst");
    assert_eq!(nq.lines().count(), 3, "{nq}");
    let ttl = dump(&loc, &["--graph", "default"], "d.ttl");
    assert!(ttl.contains("@prefix ex: <http://e/>"), "{ttl}");
    assert!(ttl.contains("ex:a ex:p 1"), "{ttl}");
    assert!(!ttl.contains("ex:b"), "named graphs are left out: {ttl}");
    let merged = dump(&loc, &["--merge"], "m.nt.gz");
    assert_eq!(merged.lines().count(), 3, "{merged}");
    let g = dump(&loc, &["--graph", "http://e/g"], "g.nt");
    assert_eq!(
        g.trim(),
        "<http://e/b> <http://e/p> \"2\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
    );
    let two = dump(
        &loc,
        &["--graph", "http://e/h", "--graph", "default"],
        "two.nq",
    );
    assert_eq!(two.lines().count(), 2, "{two}");
    assert!(two.contains("<http://e/h>"), "{two}");
    let trig = dump(&loc, &[], "d.trig");
    assert!(trig.contains("ex:g {"), "{trig}");
    let xml = dump(&loc, &["--graph", "default"], "d.rdf");
    assert!(xml.contains("xmlns:ex=\"http://e/\""), "{xml}");
    let trix = dump(&loc, &[], "d.trix");
    assert_eq!(trix.matches("<graph>").count(), 3, "{trix}");
    let rj = dump(&loc, &["--graph", "default"], "d.rj");
    assert!(rj.contains("\"http://e/a\""), "{rj}");
    let jsonld = dump(&loc, &[], "d.jsonld");
    assert!(jsonld.contains("http://e/g"), "{jsonld}");
    // the binary syntaxes read back to the same quads
    for ext in ["rt", "rpb"] {
        let file = loc.parent().unwrap().join(format!("d.{ext}"));
        dump(&loc, &[], &format!("d.{ext}"));
        let j = JenaFormat::from_path(&file).unwrap();
        let mut nq = Vec::new();
        crate::http::jena_formats::transcode_with_base(
            j,
            std::fs::File::open(&file).unwrap(),
            true,
            &mut nq,
            None,
        )
        .unwrap();
        assert_eq!(String::from_utf8(nq).unwrap().lines().count(), 3, "{ext}");
    }
}
