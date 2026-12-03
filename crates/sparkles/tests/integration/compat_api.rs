//! Regression checks that `sparkles::algo` and `sparkles::text::dict` preserve the
//! pre-extraction `sparkles::Result` signatures, `sparkles::Error` variant matches,
//! and untyped `None` cancellation arguments.

use sparkles::algo::{
    Aggregate, Control, Csr, Graph, Par, RawEdges, betweenness, cache, community, components,
    fastrp, kcore, labelprop, node2vec, pagerank, similarity, traverse, triangles,
};
use sparkles::{Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn build_graph(raw: RawEdges, ctl: &Control) -> Result<Graph> {
    Graph::build(raw, Aggregate::None, &Par::single(), ctl)
}

fn take_ids(g: Graph) -> Vec<u64> {
    g.ids
}

fn take_out(g: Graph) -> Csr {
    g.out
}

fn set_symmetric(g: &mut Graph) {
    g.symmetric = true;
}

fn run_pagerank(g: &Graph, ctl: &Control) -> Result<pagerank::Output> {
    pagerank::run(g, &pagerank::Params::default(), &Par::single(), ctl)
}

fn acquire_par(ctl: &Control) -> Result<Par> {
    Par::acquire(1, ctl)
}

#[test]
fn algo_compat_preserves_core_result_error_variants_and_untyped_none() {
    let flag = Arc::new(AtomicBool::new(false));
    // Untyped `None` must still infer `Option<Cancellation>`.
    let zero_budget = Control::with_cancellation(flag.clone(), None, None, 0);
    assert!(matches!(
        zero_budget.charge(1),
        Err(Error::BudgetExceeded(_))
    ));

    let g = build_graph(
        RawEdges {
            nodes: vec![10, 20, 30],
            src: vec![10, 20],
            dst: vec![20, 30],
            w: None,
            symmetric: false,
        },
        &Control::unlimited(),
    )
    .unwrap();
    assert_eq!(g.ids, vec![10, 20, 30]);
    assert_eq!(g.out.n(), 3);
    assert!(!g.symmetric);

    // Direct `sparkles::Result` return and `sparkles::Error::BudgetExceeded` match.
    assert!(matches!(
        run_pagerank(&g, &zero_budget),
        Err(Error::BudgetExceeded(_))
    ));
    assert!(matches!(g.inn(&zero_budget), Err(Error::BudgetExceeded(_))));
    assert!(matches!(
        g.simple(&zero_budget),
        Err(Error::BudgetExceeded(_))
    ));

    // Direct `sparkles::Error::Cancelled` match through `Control`, `Par`, and algorithms.
    flag.store(true, Ordering::Relaxed);
    let cancelled = Control::with_cancellation(flag, None, None, u64::MAX);
    assert!(matches!(cancelled.check(), Err(Error::Cancelled)));
    assert!(matches!(acquire_par(&cancelled), Err(Error::Cancelled)));
    assert!(matches!(
        run_pagerank(&g, &cancelled),
        Err(Error::Cancelled)
    ));

    // Direct `sparkles::Error::Invalid` match on mismatched raw edge arrays.
    let bad_raw = RawEdges {
        nodes: vec![1, 2],
        src: vec![1, 2],
        dst: vec![2],
        w: None,
        symmetric: false,
    };
    assert!(matches!(
        build_graph(bad_raw, &Control::unlimited()),
        Err(Error::Invalid(_))
    ));

    // Confirm remaining algorithm entry points return `sparkles::Result<_>` directly.
    let par = Par::single();
    let ctl = Control::unlimited();
    let _: Result<Vec<f64>> = betweenness::run(&g, &betweenness::Params::default(), &par, &ctl);
    let _: Result<community::Output> = community::run(&g, &community::Params::default(), &ctl);
    let _: Result<components::Components> = components::wcc(&g, &par, &ctl);
    let _: Result<components::Components> = components::scc(&g, &ctl);
    let _: Result<Vec<f32>> = fastrp::run(&g, &fastrp::Params::default(), &par, &ctl);
    let _: Result<Vec<u32>> = kcore::run(&g, &ctl);
    let _: Result<labelprop::Output> = labelprop::run(&g, 5, &par, &ctl);
    let _: Result<Vec<f32>> = node2vec::run(&g, &node2vec::Params::default(), &ctl);
    let _: Result<Vec<(u32, u32, f64)>> =
        similarity::run(&g, &similarity::Params::default(), &par, &ctl);
    let _: Result<Vec<u32>> = traverse::bfs(&g, &[0], &par, &ctl);
    let _: Result<Vec<f64>> = traverse::sssp(&g, &[0], &par, &ctl);
    let _: Result<Vec<u32>> = triangles::count(&g, &par, &ctl);
    let _: Result<triangles::Clustering> = triangles::clustering(&g, &par, &ctl);
    let _: Result<Vec<f64>> = triangles::clustering_graphalytics(&g, &par, &ctl);

    let g = Arc::new(g);
    cache::put("compat-api-test".into(), g.clone());
    let hit = cache::get("compat-api-test").unwrap();
    assert!(Arc::ptr_eq(&hit, &g));
    cache::clear();

    // Direct field ownership and mutable access on `Graph`.
    let mut mutable = build_graph(
        RawEdges {
            nodes: vec![1, 2],
            src: vec![1],
            dst: vec![2],
            w: None,
            symmetric: false,
        },
        &Control::unlimited(),
    )
    .unwrap();
    set_symmetric(&mut mutable);
    assert!(mutable.symmetric);
    mutable.ids.push(3);
    assert_eq!(take_ids(mutable), vec![1, 2, 3]);

    let owned_for_out = build_graph(
        RawEdges {
            nodes: vec![1, 2],
            src: vec![1],
            dst: vec![2],
            w: None,
            symmetric: false,
        },
        &Control::unlimited(),
    )
    .unwrap();
    assert_eq!(take_out(owned_for_out).nnz(), 1);
}

#[cfg(feature = "text-cjk-dict")]
static DICT_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(feature = "text-cjk-dict")]
struct DictDirGuard(std::path::PathBuf);

#[cfg(feature = "text-cjk-dict")]
impl Drop for DictDirGuard {
    fn drop(&mut self) {
        sparkles::text::dict::set_dir(&self.0);
    }
}

#[cfg(feature = "text-cjk-dict")]
#[test]
fn text_dict_compat_preserves_core_result_and_error_variants() {
    use sparkles::text::dict;

    fn compile_dict(path: &std::path::Path) -> Result<Vec<u8>> {
        dict::compile(path, dict::Layout::Frequency)
    }

    fn decode_dict(bytes: &[u8]) -> Result<dict::Dictionary> {
        dict::Dictionary::from_bytes(bytes)
    }

    fn install_dict(name: &str, bytes: &[u8]) -> Result<String> {
        dict::install(name, bytes)
    }

    fn load_dict(name: &str) -> Result<Arc<dict::Dictionary>> {
        dict::load(name)
    }

    assert!(matches!(decode_dict(b"not a dict"), Err(Error::Invalid(_))));
    assert!(matches!(
        load_dict("does-not-exist"),
        Err(Error::Invalid(_))
    ));

    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("dict.txt");
    std::fs::write(&src, "研究 100\n生命 100\n").unwrap();
    let bytes = compile_dict(&src).unwrap();
    let decoded = decode_dict(&bytes).unwrap();
    assert_eq!(decoded.layout(), dict::Layout::Frequency);
    assert_eq!(decoded.words(), 2);
    assert_eq!(decoded.sha256.len(), 64);

    assert!(matches!(
        install_dict("ja-dict", &bytes),
        Err(Error::Invalid(_))
    ));

    // Loading an unchanged installed dictionary must share the same cached `Arc<Dictionary>`.
    let _turn = DICT_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = DictDirGuard(dict::dir());
    let dicts = tmp.path().join("dicts");
    dict::set_dir(&dicts);
    let installed_sha = install_dict("zh-dict", &bytes).unwrap();
    assert_eq!(installed_sha, decoded.sha256);
    let first = load_dict("zh-dict").unwrap();
    let second = load_dict("zh-dict").unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.sha256, installed_sha);
}

#[cfg(feature = "text-cjk-dict")]
#[test]
fn text_dict_reload_releases_retired_version_when_readers_drop() {
    use sparkles::text::dict;
    use std::fs::{File, FileTimes};
    use std::time::{Duration, UNIX_EPOCH};

    let _turn = DICT_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = DictDirGuard(dict::dir());
    let tmp = tempfile::tempdir().unwrap();
    let dicts = tmp.path().join("dicts");
    dict::set_dir(&dicts);

    let src_v1 = tmp.path().join("v1.txt");
    std::fs::write(&src_v1, "研究 100\n生命 100\n").unwrap();
    let bytes_v1 = dict::compile(&src_v1, dict::Layout::Frequency).unwrap();

    let src_v2 = tmp.path().join("v2.txt");
    std::fs::write(&src_v2, "研究 200\n起源 100\n").unwrap();
    let bytes_v2 = dict::compile(&src_v2, dict::Layout::Frequency).unwrap();

    // 1. Install v1, load it, and keep a Weak handle while the reader holds d1.
    let sha_v1 = dict::install("zh-dict", &bytes_v1).unwrap();
    File::open(dict::path_of("zh-dict"))
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1)))
        .unwrap();
    let d1 = dict::load("zh-dict").unwrap();
    assert_eq!(d1.sha256, sha_v1);
    let weak_d1 = Arc::downgrade(&d1);
    assert!(weak_d1.upgrade().is_some());

    // 2. Install v2 at the same path and load it twice; both loads share one Arc.
    let sha_v2 = dict::install("zh-dict", &bytes_v2).unwrap();
    assert_ne!(sha_v1, sha_v2);
    File::open(dict::path_of("zh-dict"))
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(2)))
        .unwrap();
    let d2a = dict::load("zh-dict").unwrap();
    let d2b = dict::load("zh-dict").unwrap();
    assert!(Arc::ptr_eq(&d2a, &d2b));
    assert_eq!(d2a.sha256, sha_v2);
    assert!(weak_d1.upgrade().is_some());

    // Canonicalized equivalent path shares the same cached Arc.
    let sub = dicts.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    dict::set_dir(sub.join(".."));
    let d2_alias = dict::load("zh-dict").unwrap();
    assert!(Arc::ptr_eq(&d2a, &d2_alias));
    dict::set_dir(&dicts);

    // 3. Dropping d1 must reclaim v1 immediately, even while continuing to hit d2.
    drop(d1);
    assert!(weak_d1.upgrade().is_none());
    let d2c = dict::load("zh-dict").unwrap();
    assert!(Arc::ptr_eq(&d2a, &d2c));
    assert!(weak_d1.upgrade().is_none());

    // 4. An external file replacement (mtime change without dict::install) also detaches d2.
    let weak_d2 = Arc::downgrade(&d2a);
    drop(d2b);
    drop(d2_alias);
    drop(d2c);
    std::fs::write(dict::path_of("zh-dict"), &bytes_v1).unwrap();
    File::open(dict::path_of("zh-dict"))
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(3)))
        .unwrap();
    let d3a = dict::load("zh-dict").unwrap();
    let d3b = dict::load("zh-dict").unwrap();
    assert!(Arc::ptr_eq(&d3a, &d3b));
    assert_eq!(d3a.sha256, sha_v1);
    drop(d2a);
    assert!(weak_d2.upgrade().is_none());
    let d3c = dict::load("zh-dict").unwrap();
    assert!(Arc::ptr_eq(&d3a, &d3c));
    assert!(weak_d2.upgrade().is_none());
}
