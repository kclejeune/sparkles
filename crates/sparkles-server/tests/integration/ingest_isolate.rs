//! Child-process isolation tests that spawn the real `sparkles` binary.

#[cfg(feature = "pdf")]
#[allow(dead_code)]
#[path = "../../../sparkles-assist/src/ingest/fixtures.rs"]
mod fixtures;

use sparkles_assist::ingest::PdfRuntime;
use sparkles_assist::ingest::convert::{Format, Options, Refusal};
use sparkles_assist::ingest::isolate::{
    CHILD_ARG, CHILD_THREADS, EXIT_LIMITS, EXIT_PROTOCOL, Isolation, Job, MAGIC, PROTOCOL, Reply,
    child_env, decode, limit_args, probe, run,
};
use sparkles_assist::ingest::office;
#[cfg(feature = "pdf")]
use sparkles_assist::ingest::pdf;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparkles"))
}

fn options(deadline: Duration, rt: PdfRuntime) -> Options {
    Options {
        allow_partial: false,
        max_input: 1 << 20,
        max_text: 1000,
        deadline: Instant::now() + deadline,
        cancel: Default::default(),
        pdf: std::sync::Arc::new(rt),
        max_images: 0,
    }
}

fn shell(script: &str) -> Isolation {
    Isolation {
        exe: "/bin/sh".into(),
        memory: 1 << 30,
        prefix: vec!["-c".into(), script.into(), "sh".into()],
    }
}

const JOB: Job = Job::Text(Format::Docx);

fn child_reply(
    exe: &Path,
    args: &[String],
    env: Vec<(OsString, OsString)>,
) -> std::process::Output {
    child_reply_to(exe, args, env, b"")
}

fn child_reply_to(
    exe: &Path,
    args: &[String],
    env: Vec<(OsString, OsString)>,
    input: &[u8],
) -> std::process::Output {
    let mut child = Command::new(exe)
        .arg(CHILD_ARG)
        .args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    out
}

fn refusal_of(out: &std::process::Output) -> Refusal {
    assert!(out.stdout.starts_with(MAGIC), "{out:?}");
    match decode(&out.stdout[8..]) {
        Some(Err(f)) => f,
        _ => panic!("{out:?}"),
    }
}

/// The address-space limit of the children these tests start. The debug binary's
/// own mappings and the child's threads need about 300 MiB before it reads its
/// input, and grow with the binary, so the limit keeps a wide margin above them.
const TEST_AS: u64 = 1 << 30;

fn base_args() -> Vec<String> {
    let mut a = limit_args(TEST_AS, Duration::from_secs(5), true);
    a.extend([
        "max_input=10".into(),
        "millis=5000".into(),
        format!("protocol={PROTOCOL}"),
    ]);
    a
}

#[test]
fn the_child_runs_under_its_limits() {
    let exe = binary();
    let mut args = base_args();
    args.push("job=limits".into());
    let out = child_reply(&exe, &args, child_env([]));
    let f = refusal_of(&out);
    assert_eq!(f.message, format!("as={TEST_AS} fsize=0 core=0"));
    let out = child_reply(
        &exe,
        &[
            "job=limits".into(),
            "max_input=10".into(),
            "millis=5000".into(),
        ],
        child_env([]),
    );
    assert_eq!(out.status.code(), Some(EXIT_LIMITS));
    assert!(out.stdout.is_empty());
    let mut args = base_args();
    args.push("protocol=999".into());
    let out = child_reply(&exe, &args, child_env([]));
    assert_eq!(out.status.code(), Some(EXIT_PROTOCOL));
}

#[test]
fn the_child_gets_no_secrets_from_the_environment() {
    let exe = binary();
    let server: Vec<(OsString, OsString)> = vec![
        ("SPARKLES_TEST_SECRET".into(), "sk-marker".into()),
        ("ANTHROPIC_API_KEY".into(), "sk-marker".into()),
        ("TZ".into(), "UTC".into()),
    ];
    let env = child_env(server);
    let mut args = base_args();
    args.push("job=env".into());
    let out = child_reply(&exe, &args, env);
    let names = refusal_of(&out).message;
    let names: Vec<&str> = names.split(' ').collect();
    assert!(names.contains(&"TZ"), "{names:?}");
    assert!(names.contains(&"MIMALLOC_ARENA_RESERVE"), "{names:?}");
    assert!(!names.contains(&"SPARKLES_TEST_SECRET"), "{names:?}");
    assert!(!names.contains(&"ANTHROPIC_API_KEY"), "{names:?}");
}

/// Configuring an ONNX Runtime path while the OTEL exporters' threads run, in the order
/// `serve` does it, leaves this process's environment as it was.
#[cfg(all(feature = "pdf-ocr", feature = "otel"))]
#[test]
fn an_onnx_runtime_path_leaves_the_servers_environment_alone() {
    use sparkles_assist::ingest::{IngestServeArgs, OcrArgs, Runtime};
    use sparkles_runtime::otel;
    use std::collections::{BTreeMap, BTreeSet};

    // a process of its own, whose exporters do not follow the caller's OTEL_* variables
    const CHILD: &str = "SPARKLES_OTEL_ENVIRONMENT_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("OTEL_") {
                cmd.env_remove(k);
            }
        }
        let out = cmd
            .args([
                "--exact",
                "ingest_isolate::an_onnx_runtime_path_leaves_the_servers_environment_alone",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env_remove("ORT_DYLIB_PATH")
            // nothing listens there, and no proxy is asked
            .env("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:1")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{out:?}"
        );
        return;
    }
    let before: BTreeMap<_, _> = std::env::vars_os().collect();
    let guard = otel::init(&otel::Settings {
        enabled: true,
        ..Default::default()
    })
    .unwrap();
    assert!(otel::describe(&guard).is_some(), "the exporters are off");
    let lib = PathBuf::from("/nonexistent/libonnxruntime-configured.so");
    let rt = Runtime::new(&IngestServeArgs {
        ocr: OcrArgs {
            pdf_ocr_models: Some("/nonexistent/models".into()),
            pdfium_lib: None,
            onnxruntime_lib: Some(lib.clone()),
        },
        ..Default::default()
    });
    let after: BTreeMap<_, _> = std::env::vars_os().collect();
    guard.shutdown();
    assert_eq!(rt.pdf.ocr_config().unwrap().onnxruntime, Some(lib));
    // only the names are shown, since a value may be a secret
    let changed: BTreeSet<_> = before
        .keys()
        .chain(after.keys())
        .filter(|k| before.get(*k) != after.get(*k))
        .collect();
    assert!(changed.is_empty(), "changed variables: {changed:?}");
}

/// The conversion child gets the configured ONNX Runtime path in its own environment.
#[cfg(feature = "pdf-ocr")]
#[test]
fn the_child_gets_the_configured_onnx_runtime() {
    let lib = "/nonexistent/libonnxruntime-configured.so";
    let ocr = sparkles_assist::ingest::OcrArgs {
        pdf_ocr_models: Some("/nonexistent/models".into()),
        pdfium_lib: None,
        onnxruntime_lib: Some(lib.into()),
    };
    let before = std::env::var_os("ORT_DYLIB_PATH");
    let o = options(Duration::from_secs(20), PdfRuntime::new(1, ocr.config()));
    let iso = shell("printf 'ort=%s;' \"$ORT_DYLIB_PATH\" >&2; exit 9");
    let r = run(&iso, JOB, b"", &o).unwrap_err().unwrap();
    assert!(r.message.contains(&format!("ort={lib};")), "{}", r.message);
    assert!(
        std::env::var_os("ORT_DYLIB_PATH") == before,
        "ORT_DYLIB_PATH changed"
    );
}

#[test]
fn the_child_bounds_what_its_threads_reserve() {
    let exe = binary();
    let mut args = limit_args(1 << 30, Duration::from_secs(5), true);
    args.extend([
        "max_input=10".into(),
        "max_text=64".into(),
        "millis=5000".into(),
        format!("protocol={PROTOCOL}"),
        "job=threads".into(),
    ]);
    let mut env = child_env([]);
    env.push(("RAYON_NUM_THREADS".into(), "64".into()));
    let out = child_reply(&exe, &args, env);
    let f = refusal_of(&out);
    let pool: usize = f.message.rsplit('=').next().unwrap().parse().unwrap();
    assert!(f.message.starts_with("started=64 "), "{}", f.message);
    assert!((1..=CHILD_THREADS).contains(&pool), "{}", f.message);
}

#[cfg(feature = "pdf")]
#[test]
fn a_pdf_converts_in_a_child_on_a_host_with_many_cores() {
    let exe = binary();
    let mut args = limit_args(1 << 30, Duration::from_secs(30), true);
    let pdf_bytes = fixtures::report();
    args.extend([
        format!("max_input={}", pdf_bytes.len()),
        "max_text=1048576".into(),
        "millis=30000".into(),
        format!("protocol={PROTOCOL}"),
        "job=pdf".into(),
        "partial=0".into(),
    ]);
    let mut env = child_env([]);
    env.push(("RAYON_NUM_THREADS".into(), "64".into()));
    let out = child_reply_to(&exe, &args, env, &pdf_bytes);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let here_rt = std::sync::Arc::new(PdfRuntime::new(1, None));
    let here = pdf::inspect(&pdf_bytes, false, &here_rt).map(Reply::Text);
    assert!(out.stdout.starts_with(MAGIC), "{out:?}");
    assert_eq!(decode(&out.stdout[8..]), Some(here));
}

#[test]
fn the_probe_checks_the_child() {
    let docx = sparkles_office::fixtures::docx();
    let iso = Isolation {
        exe: binary(),
        memory: TEST_AS,
        prefix: Vec::new(),
    };
    probe(&iso).unwrap();
    let e = probe(&shell("exit 3")).unwrap_err();
    assert!(e.contains("resource limits"), "{e}");
    let rt = PdfRuntime::new(1, None).with_broken(Some(e));
    let o = options(Duration::from_secs(20), rt);
    let r = office::convert(&docx, Format::Docx, &o).unwrap_err();
    assert_eq!(r.status, 500);
    assert!(r.message.contains("--convert-in-process"), "{}", r.message);
}

#[test]
fn the_binary_converts_in_a_child() {
    let docx = sparkles_office::fixtures::docx();
    let iso = Isolation {
        exe: binary(),
        memory: TEST_AS,
        prefix: Vec::new(),
    };
    let rt = PdfRuntime::new(1, None).with_isolation(Some(iso));
    let mut o = options(Duration::from_secs(60), rt);
    o.max_text = 1 << 20;
    let child = office::convert(&docx, Format::Docx, &o).unwrap();
    let here = office::convert_here(&docx, Format::Docx, &o).unwrap();
    assert_eq!(child, here);
    assert!(!child.text.is_empty());
}

#[cfg(feature = "pdf")]
#[test]
fn the_binary_converts_pdfs_and_sheets_in_a_child() {
    let xlsx = sparkles_office::fixtures::xlsx();
    let iso = Isolation {
        exe: binary(),
        memory: 1 << 30,
        prefix: Vec::new(),
    };
    let rt = PdfRuntime::new(1, None).with_isolation(Some(iso));
    let mut o = options(Duration::from_secs(60), rt);
    o.max_text = 1 << 20;
    o.max_input = 16 << 20;
    let here_rt = std::sync::Arc::new(PdfRuntime::new(1, None));
    for pdf_bytes in [fixtures::report(), fixtures::scanned()] {
        let child = pdf::convert(&pdf_bytes, &o);
        let here = pdf::inspect(&pdf_bytes, false, &here_rt);
        assert_eq!(child, here);
    }
    let child = office::sheets(&xlsx, Format::Xlsx, &o).unwrap();
    let here = office::sheets_here(&xlsx, Format::Xlsx, &o).unwrap();
    assert_eq!(child, here);
    assert!(!child.is_empty());
}

#[test]
#[ignore = "a measurement, run by hand"]
fn overhead() {
    let exe = std::env::var_os("SPARKLES_CHILD_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(binary);
    let docx = sparkles_office::fixtures::docx();
    let iso = Isolation {
        exe,
        memory: 2 << 30,
        prefix: Vec::new(),
    };
    let rt = PdfRuntime::new(1, None).with_isolation(Some(iso.clone()));
    let mut o = options(Duration::from_secs(60), rt);
    o.max_text = 1 << 20;
    let mut times = Vec::new();
    for _ in 0..200 {
        let t = Instant::now();
        run(&iso, JOB, &docx, &o).unwrap();
        times.push(t.elapsed());
    }
    times.sort();
    println!(
        "child: median {:?}, p90 {:?}, min {:?}",
        times[100], times[180], times[0]
    );
}
