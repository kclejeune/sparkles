//! Runs of the build against stub model providers (C22 §3, §5, §11).

use super::*;
use crate::models::mock::{self, MockModel, Received};
use crate::models::{Models, ModelsConfig};
use crate::state::DbType;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use sparkles::io::{RdfFormat, Source};
use tower::ServiceExt;

pub(crate) const ORG: &str = "urn:g:org";

/// Two clusters of `n` people each, every pair of a cluster knowing each other, with
/// one edge between the clusters and a few literals per person.
pub(crate) fn data(n: usize) -> String {
    let mut t = format!("<{ORG}> {{\n");
    for c in ["x", "y"] {
        for i in 0..n {
            t.push_str(&format!(
                "<http://ex/{c}{i}> <http://www.w3.org/2000/01/rdf-schema#label> \"{c} person {i}\" .\n"
            ));
            for j in 0..n {
                if i < j {
                    t.push_str(&format!(
                        "<http://ex/{c}{i}> <http://ex/knows> <http://ex/{c}{j}> .\n"
                    ));
                }
            }
        }
    }
    t.push_str("<http://ex/x0> <http://ex/knows> <http://ex/y0> .\n}\n");
    t
}

/// The report a stub model writes: one finding that cites item 1 and the entity that
/// item names.
pub(crate) fn answer(r: &Received) -> String {
    let prompt = mock::prompt_of(r);
    let first = prompt
        .lines()
        .find_map(|l| l.strip_prefix("[1] "))
        .unwrap_or("");
    let subject = first.split(' ').next().unwrap_or("");
    let entity = prompt
        .lines()
        .filter_map(|l| l.strip_prefix('E'))
        .find_map(|l| {
            let (n, rest) = l.split_once(' ')?;
            (rest.split(' ').next() == Some(subject)).then(|| n.parse::<u64>().ok())?
        })
        .unwrap_or(1);
    json!({
        "title": "A community",
        "summary": "People who know each other.",
        "findings": [{ "text": "They know each other.", "entities": [entity], "cites": [1] }],
        "rating": 5
    })
    .to_string()
}

pub(crate) struct Fixture {
    pub(crate) st: Arc<AppState>,
    pub(crate) app: axum::Router,
    pub(crate) mock: MockModel,
}

pub(crate) fn fixture(n: usize) -> Fixture {
    fixture_with(
        n,
        |r, _| (200, mock::openai(&answer(r))),
        json!({ "provider": "p", "model": "m" }),
    )
}

/// A fixture whose provider answers with `handler`, and whose community role is `pair`.
pub(crate) fn fixture_with(
    n: usize,
    handler: impl Fn(&Received, usize) -> (u16, Value) + Send + Sync + 'static,
    pair: Value,
) -> Fixture {
    let mock = MockModel::start(handler);
    let mut st = crate::configure_builder(crate::state::AppStateBuilder::standalone(
        Default::default(),
        Duration::from_secs(30),
    ))
    .build_standalone();
    st.models = arc_swap::ArcSwapOption::from_pointee(models_for(&mock.url(), &pair));
    let st = Arc::new(st);
    let ds = st.attach("org", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            data(n).into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let app = crate::http::router(st.clone());
    Fixture { st, app, mock }
}

/// The model configuration of a fixture whose provider listens at `url`.
pub(crate) fn models_for(url: &str, pair: &Value) -> Models {
    let cfg = json!({
        "providers": { "p": { "kind": "openai", "endpoint": url, "requestTimeoutSecs": 5,
                              "allowedModels": ["m"], "structuredOutput": "json-schema" } },
        "roles": { "community": [pair] }
    });
    Models::new(
        ModelsConfig::parse(&cfg.to_string()).unwrap(),
        Default::default(),
        sparkles::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
    )
}

pub(crate) async fn patch(app: &axum::Router, uri: &str, body: Value) -> StatusCode {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    res.status()
}

pub(crate) fn settings(extra: Value) -> GraphragSettings {
    let mut v = json!({
        "enabled": true,
        "principal": "reports",
        "projection": { "graphs": [ORG] },
        "levels": 1,
        "minCommunitySize": 2
    });
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        for (k, x) in e {
            o.insert(k.clone(), x.clone());
        }
    }
    serde_json::from_value(v).unwrap()
}

impl Fixture {
    pub(crate) async fn allow_rows(&self) {
        assert_eq!(
            patch(
                &self.app,
                "/api/v1/datasets/org/settings/assistant",
                json!({ "send": "rows" })
            )
            .await,
            StatusCode::OK
        );
    }

    pub(crate) fn run(&self, settings: GraphragSettings, mode: Mode) -> Result<Outcome, RunError> {
        let ds = self.st.datasets().get("org").cloned().unwrap();
        store_settings(&self.st, &ds, &settings);
        run(&Run {
            st: &self.st,
            ds,
            settings,
            mode,
            confirmed: true,
            task: None,
            task_id: "t1".into(),
            cancel: Arc::new(AtomicBool::new(false)),
            limits: Default::default(),
        })
    }

    pub(crate) fn rows(&self, q: &str) -> Vec<Vec<String>> {
        let ds = self.st.datasets().get("org").cloned().unwrap();
        let mut v: Vec<Vec<String>> =
            sparql::query(ds.store.snapshot(), q, &QueryOptions::default())
                .unwrap()
                .rows()
                .unwrap()
                .into_iter()
                .map(|r| {
                    r.values()
                        .iter()
                        .map(|t| t.as_ref().map(|t| t.to_string()).unwrap_or_default())
                        .collect()
                })
                .collect();
        v.sort();
        v
    }

    pub(crate) fn reports(&self) -> Vec<Vec<String>> {
        self.rows(&format!(
            "SELECT ?c ?r ?s WHERE {{ GRAPH <urn:x-sparkles:graphrag:reports> {{ ?c a <{}> ; <{}> ?r . ?r <{}> ?s }} }}",
            super::super::guard::gr("Community"),
            super::super::guard::gr("report"),
            super::super::guard::gr("status"),
        ))
    }
}

/// Make `s` the dataset's live settings, which a run checks against its own.
pub(crate) fn store_settings(st: &AppState, ds: &Dataset, s: &GraphragSettings) {
    crate::settings::store_runtime(
        st,
        ds,
        &crate::settings::GRAPHRAG,
        &serde_json::to_value(s).unwrap(),
    )
    .unwrap();
}

/// A1: two clusters make two communities at the finest level, each with a report whose
/// finding cites a fact of its own cluster.
#[tokio::test(flavor = "multi_thread")]
async fn two_clusters_make_two_reported_communities() {
    let f = fixture(5);
    f.allow_rows().await;
    let (o, f) = tokio::task::spawn_blocking(move || (f.run(settings(json!({})), Mode::Build), f))
        .await
        .unwrap();
    let f2 = &f;
    let o = o.unwrap();
    assert_eq!(o.stopped, None, "{o:?}");
    assert!(o.written >= 2, "{o:?}");
    let reports = f2.reports();
    assert_eq!(reports.len(), 2, "{reports:?}");
    for r in &reports {
        assert_eq!(r[2], "\"unreviewed\"");
    }
    // each finding cites a fact whose subject is a member of its community
    let bad = f2.rows(&format!(
        "SELECT ?c ?s WHERE {{ GRAPH <urn:x-sparkles:graphrag:reports> {{ ?c <{report}> ?r . ?r <{finding}> ?f . ?f <{cites}> ?t . FILTER(isTRIPLE(?t)) BIND(SUBJECT(?t) AS ?s) FILTER NOT EXISTS {{ ?c <{member}> ?s }} }} }}",
        report = super::super::guard::gr("report"),
        finding = super::super::guard::gr("finding"),
        cites = super::super::guard::gr("cites"),
        member = super::super::guard::gr("member"),
    ));
    assert!(bad.is_empty(), "{bad:?}");
    // the footprint is in the same data, and the commits are of kind graphrag
    let fps = f2.rows(&format!(
        "SELECT ?f WHERE {{ GRAPH <{}> {{ ?f <{}> ?j }} }}",
        super::super::guard::DISCLOSURE_GRAPH,
        super::super::guard::gr("footprint")
    ));
    assert_eq!(fps.len(), 1);
    let ds = f2.st.datasets().get("org").cloned().unwrap();
    let c = ds.store.commit(*o.commits.last().unwrap()).unwrap();
    assert_eq!(c.kind, CommitKind::Graphrag);
    assert_eq!(f.mock.requests().len(), 2, "one request per community");
}

/// A3 and A4: a refresh keeps a report whose facts changed by less than the fraction,
/// and rewrites one whose facts changed by more, superseding the old report.
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_rewrites_only_changed_communities() {
    let f = fixture(5);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({ "refresh": { "minChangedFraction": 0.1 } }));
        f.run(s.clone(), Mode::Build).unwrap();
        let before = f.reports();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        let add = |k: usize| {
            let mut t = format!("<{ORG}> {{\n");
            for i in 0..k {
                t.push_str(&format!("<http://ex/x1> <http://ex/note> \"note {i}\" .\n"));
            }
            t.push_str("}\n");
            ds.store
                .load(&[Source::from_bytes(t.into_bytes(), RdfFormat::TriG, None)])
                .unwrap();
        };
        // cluster x has 5 labels and 10 edges inside: one more fact is below 10%
        add(1);
        let o = f.run(s.clone(), Mode::Refresh).unwrap();
        assert_eq!(o.written, 0, "{o:?}");
        assert_eq!(f.reports(), before);
        // six more facts pass it, and only cluster x's report changes
        add(7);
        let o = f.run(s, Mode::Refresh).unwrap();
        assert!(o.written >= 1 && o.kept >= 1, "{o:?}");
        let after = f.reports();
        let changed: Vec<_> = after.iter().filter(|r| !before.contains(r)).collect();
        assert_eq!(changed.len(), 1, "{before:?} {after:?}");
        let rev = f.rows(&format!(
            "SELECT ?old WHERE {{ GRAPH <urn:x-sparkles:graphrag:reports> {{ {} <http://www.w3.org/ns/prov#wasRevisionOf> ?old }} }}",
            changed[0][1]
        ));
        assert_eq!(rev.len(), 1);
    })
    .await
    .unwrap();
}

/// A language that is not a tag gives plain literals, which a refresh keeps.
#[tokio::test(flavor = "multi_thread")]
async fn a_language_that_is_no_tag_does_not_rewrite_for_ever() {
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        f.run(settings(json!({})), Mode::Build).unwrap();
        let s = settings(json!({ "language": "plain English" }));
        let o = f.run(s.clone(), Mode::Refresh).unwrap();
        assert_eq!((o.written, o.kept), (2, 0), "{o:?}");
        let o = f.run(s, Mode::Refresh).unwrap();
        assert_eq!((o.written, o.kept), (0, 2), "{o:?}");
        // a tag is compared without regard to case
        let o = f.run(settings(json!({ "language": "EN" })), Mode::Refresh);
        assert_eq!(o.unwrap().written, 2);
        let o = f.run(settings(json!({ "language": "en" })), Mode::Refresh);
        assert_eq!(o.unwrap().written, 0);
    })
    .await
    .unwrap();
}

/// Phase 3 and A4 with `refresh.mode: "auto"`: the loop starts no refresh while the
/// changes since the build stay below the fraction, starts one once they pass it after
/// the debounce, and its own commit of reports starts none.
#[tokio::test(flavor = "multi_thread")]
async fn an_automatic_refresh_follows_the_change_feed() {
    use crate::graphrag::refresh::{Watch, tick_once};
    let f = fixture(5);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.1 }
        }));
        f.run(s, Mode::Build).unwrap();
        let before = f.reports();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        let add = |k: usize| {
            let mut t = format!("<{ORG}> {{\n");
            for i in 0..k {
                t.push_str(&format!(
                    "<http://ex/x1> <http://ex/note> \"auto {k} {i}\" .\n"
                ));
            }
            t.push_str("}\n");
            ds.store
                .load(&[Source::from_bytes(t.into_bytes(), RdfFormat::TriG, None)])
                .unwrap();
        };
        let tasks = |st: &AppState| -> Vec<crate::state::Task> {
            st.tasks
                .lock()
                .iter()
                .filter(|t| t.kind == TASK_KIND)
                .cloned()
                .collect()
        };
        let wait = |st: &AppState| {
            let end = Instant::now() + Duration::from_secs(60);
            while st.active_task(TASK_KIND, "org").is_some() {
                assert!(Instant::now() < end, "the refresh did not finish");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let sec = Duration::from_secs(1);
        let mut w: HashMap<String, Watch> = HashMap::new();
        let mut now = Instant::now();
        // first sight waits a debounce, then finds nothing changed
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert!(tasks(&f.st).is_empty());
        // one fact is below the fraction
        add(1);
        now += sec;
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert!(tasks(&f.st).is_empty());
        let requests = f.mock.requests().len();
        // seven more pass it: not before the debounce, then a refresh
        add(7);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert!(tasks(&f.st).is_empty());
        now += sec;
        tick_once(&f.st, &mut w, now);
        let started = tasks(&f.st);
        assert_eq!(started.len(), 1, "{started:?}");
        wait(&f.st);
        let done = tasks(&f.st);
        assert_eq!(done[0].state, "done", "{:?}", done[0]);
        let msg = done[0].message.clone().unwrap_or_default();
        assert!(msg.starts_with("automatic refresh ("), "{msg}");
        assert!(f.mock.requests().len() > requests);
        let after = f.reports();
        assert_eq!(
            after.iter().filter(|r| !before.contains(r)).count(),
            1,
            "{before:?} {after:?}"
        );
        // the refresh's own commit changes no fact of the projection
        for _ in 0..3 {
            now += sec;
            tick_once(&f.st, &mut w, now);
        }
        assert_eq!(tasks(&f.st).len(), 1);
        // manual mode stops the loop
        let manual = settings(json!({ "refresh": { "mode": "manual" } }));
        store_settings(&f.st, &ds, &manual);
        add(20);
        for _ in 0..3 {
            now += sec;
            tick_once(&f.st, &mut w, now);
        }
        assert_eq!(tasks(&f.st).len(), 1);
    })
    .await
    .unwrap();
}

/// Phase 3, round 2: a pending retry whose refresh failed is tried again after the
/// backoff, on the same day and without a commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_pending_retry_runs_again_after_the_backoff() {
    use crate::graphrag::refresh::{Watch, tick_once};
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        // every community is left pending by a budget that fits no request
        let s = settings(json!({
            "budget": { "tokensPerBuild": 10 },
            "refresh": { "mode": "auto", "debounceSeconds": 1 }
        }));
        let o = f.run(s, Mode::Build).unwrap();
        assert!(o.pending > 0, "{o:?}");
        let tasks = |st: &AppState| -> Vec<crate::state::Task> {
            st.tasks
                .lock()
                .iter()
                .filter(|t| t.kind == TASK_KIND)
                .cloned()
                .collect()
        };
        let wait = |st: &AppState| {
            let end = Instant::now() + Duration::from_secs(60);
            while st.active_task(TASK_KIND, "org").is_some() {
                assert!(Instant::now() < end, "the refresh did not finish");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let models = f.st.models.load_full();
        f.st.models.store(None);
        let sec = Duration::from_secs(1);
        let mut w: HashMap<String, Watch> = HashMap::new();
        let mut now = Instant::now();
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert_eq!(tasks(&f.st).len(), 1);
        wait(&f.st);
        assert_eq!(tasks(&f.st)[0].state, "failed", "{:?}", tasks(&f.st));
        // the next tick sees the failure; the backoff of two periods holds
        now += sec;
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert_eq!(tasks(&f.st).len(), 1);
        f.st.models.store(models);
        now += sec * 2;
        tick_once(&f.st, &mut w, now);
        let all = tasks(&f.st);
        assert_eq!(all.len(), 2, "{all:?}");
        wait(&f.st);
        let all = tasks(&f.st);
        assert!(
            all.iter().any(|t| t.state == "done"
                && t.message.as_deref().is_some_and(|m| m.contains("pending"))),
            "{all:?}"
        );
    })
    .await
    .unwrap();
}

/// Phase 3, round 1 finding 4: a dataset admits one GraphRAG task at a time, whichever
/// path starts it, so an automatic refresh cannot run beside a build waiting for its
/// confirmation.
#[tokio::test(flavor = "multi_thread")]
async fn one_graphrag_task_runs_per_dataset() {
    let f = fixture(3);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({}));
        let ds = f.st.datasets().get("org").cloned().unwrap();
        store_settings(&f.st, &ds, &s);
        let first = spawn(&f.st, ds.clone(), s.clone(), Mode::Build, false, None).unwrap();
        let end = Instant::now() + Duration::from_secs(30);
        while !crate::graphrag::runtime(&f.st).is_waiting("org", &first.id) {
            assert!(
                Instant::now() < end,
                "the build never waited for confirmation"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let second = spawn(
            &f.st,
            ds.clone(),
            s,
            Mode::Refresh,
            true,
            Some("test".into()),
        );
        assert_eq!(second.unwrap_err(), first.id);
        assert!(crate::graphrag::runtime(&f.st).answer("org", &first.id, false));
        while f.st.active_task(TASK_KIND, "org").is_some() {
            assert!(Instant::now() < end, "the build did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(f.mock.requests().is_empty());
    })
    .await
    .unwrap();
}

/// A8: a budget smaller than the first reservation sends no request and leaves every
/// community pending.
#[tokio::test(flavor = "multi_thread")]
async fn a_budget_that_does_not_fit_sends_nothing() {
    let f = fixture(4);
    f.allow_rows().await;
    let (o, f) = tokio::task::spawn_blocking(move || {
        let o = f
            .run(
                settings(json!({ "budget": { "tokensPerBuild": 10 } })),
                Mode::Build,
            )
            .unwrap();
        (o, f)
    })
    .await
    .unwrap();
    assert!(o.stopped.is_some(), "{o:?}");
    assert_eq!(o.written, 0);
    assert_eq!(o.pending, o.communities);
    assert!(f.mock.requests().is_empty());
}

/// A10: a provider limited to the schema cannot serve the community role.
#[tokio::test(flavor = "multi_thread")]
async fn schema_only_providers_refuse_the_build() {
    let f = fixture(3);
    let e = f.run(settings(json!({})), Mode::Build).unwrap_err();
    assert!(
        matches!(&e, RunError::Refused(m) if m.contains("send")),
        "{e}"
    );
    assert!(f.mock.requests().is_empty());
}

/// A run without a prior confirmation waits for one, and a refusal ends it.
#[tokio::test(flavor = "multi_thread")]
async fn runs_wait_for_confirmation() {
    let f = fixture(3);
    f.allow_rows().await;
    let st = f.st.clone();
    for confirm in [false, true] {
        let st2 = st.clone();
        let h = std::thread::spawn(move || {
            let ds = st2.datasets().get("org").cloned().unwrap();
            store_settings(&st2, &ds, &settings(json!({})));
            run(&Run {
                st: &st2,
                ds,
                settings: settings(json!({})),
                mode: Mode::Build,
                confirmed: false,
                task: None,
                task_id: format!("w{confirm}"),
                cancel: Arc::new(AtomicBool::new(false)),
                limits: Default::default(),
            })
        });
        let id = format!("w{confirm}");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !crate::graphrag::runtime(&st).answer("org", &id, confirm) {
            assert!(Instant::now() < deadline, "the run never waited");
            std::thread::sleep(Duration::from_millis(20));
        }
        let r = h.join().unwrap();
        if confirm {
            assert!(r.is_ok(), "{r:?}");
        } else {
            assert!(matches!(r, Err(RunError::NotConfirmed)), "{r:?}");
        }
    }
}

/// Four clusters in two pairs: the coarser level's reports are written from their
/// children's reports and cite them.
#[tokio::test(flavor = "multi_thread")]
async fn parents_are_written_from_their_children() {
    let f = fixture(2);
    f.allow_rows().await;
    let ds = f.st.datasets().get("org").cloned().unwrap();
    let mut t = format!("<{ORG}> {{\n");
    for c in ["a", "b", "c", "d"] {
        for i in 0..5 {
            for j in (i + 1)..5 {
                t.push_str(&format!(
                    "<http://ex/{c}{i}> <http://ex/knows> <http://ex/{c}{j}> .\n"
                ));
            }
        }
    }
    for (x, y) in [("a", "b"), ("c", "d")] {
        for i in 0..3 {
            t.push_str(&format!(
                "<http://ex/{x}{i}> <http://ex/near> <http://ex/{y}{i}> .\n"
            ));
        }
    }
    t.push_str("<http://ex/b4> <http://ex/far> <http://ex/c4> .\n}\n");
    ds.store
        .load(&[Source::from_bytes(t.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let (o, f) = tokio::task::spawn_blocking(move || {
        (
            f.run(
                settings(json!({ "levels": 3, "resolution": 0.5 })),
                Mode::Build,
            ),
            f,
        )
    })
    .await
    .unwrap();
    let o = o.unwrap();
    let levels = f.rows(&format!(
        "SELECT DISTINCT ?l WHERE {{ GRAPH <urn:x-sparkles:graphrag:reports> {{ ?c <{}> ?l }} }}",
        super::super::guard::gr("level")
    ));
    assert!(levels.len() >= 2, "{o:?} {levels:?}");
    // every parent's report cites a report of one of its children
    let parents = f.rows(&format!(
        "SELECT DISTINCT ?p WHERE {{ GRAPH <urn:x-sparkles:graphrag:reports> {{ ?c <{broader}> ?p }} }}",
        broader = store::SKOS_BROADER
    ));
    assert!(!parents.is_empty());
    let uncited = f.rows(&format!(
        "SELECT ?p WHERE {{ GRAPH <urn:x-sparkles:graphrag:reports> {{ ?c <{broader}> ?p . ?p <{report}> ?pr FILTER NOT EXISTS {{ ?pr <{cites}> ?cr . ?c2 <{broader}> ?p ; <{report}> ?cr }} }} }}",
        broader = store::SKOS_BROADER,
        report = super::super::guard::gr("report"),
        cites = super::super::guard::gr("citesReport"),
    ));
    assert!(uncited.is_empty(), "{uncited:?}");
}

fn gr(n: &str) -> String {
    super::super::guard::gr(n)
}

const REPORTS: &str = "urn:x-sparkles:graphrag:reports";

impl Fixture {
    fn ds(&self) -> Arc<Dataset> {
        self.st.datasets().get("org").cloned().unwrap()
    }

    fn load(&self, trig: String) {
        self.ds()
            .store
            .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
            .unwrap();
    }

    /// Add `k` new literal facts about `subject`.
    fn add_notes(&self, subject: &str, from: usize, k: usize) {
        let mut t = format!("<{ORG}> {{\n");
        for i in from..from + k {
            t.push_str(&format!("<{subject}> <http://ex/note> \"note {i}\" .\n"));
        }
        t.push_str("}\n");
        self.load(t);
    }

    /// Start a run that waits for its confirmation, and return it with its task id.
    fn waiting(
        &self,
        s: GraphragSettings,
        mode: Mode,
        id: &str,
    ) -> std::thread::JoinHandle<Result<Outcome, RunError>> {
        let st = self.st.clone();
        let id2 = id.to_string();
        store_settings(&st, &self.ds(), &s);
        let h = std::thread::spawn(move || {
            let ds = st.datasets().get("org").cloned().unwrap();
            run(&Run {
                st: &st,
                ds,
                settings: s,
                mode,
                confirmed: false,
                task: None,
                task_id: id2,
                cancel: Arc::new(AtomicBool::new(false)),
                limits: Default::default(),
            })
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while !crate::graphrag::runtime(&self.st).is_waiting("org", id) {
            assert!(Instant::now() < deadline, "the run never waited");
            std::thread::sleep(Duration::from_millis(20));
        }
        h
    }
}

/// Every community links the footprint of the run that wrote its counts and members,
/// so a run that keeps every report keeps its own footprint (round 6, finding 1).
#[tokio::test(flavor = "multi_thread")]
async fn community_records_keep_the_footprint_that_read_them() {
    let f = fixture(5);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({}));
        f.run(s.clone(), Mode::Build).unwrap();
        f.add_notes("http://ex/x1", 0, 1);
        let o = f.run(s, Mode::Refresh).unwrap();
        assert_eq!(o.written, 0, "{o:?}");
        let missing = f.rows(&format!(
            "SELECT ?c ?f WHERE {{ GRAPH <{REPORTS}> {{ ?c a <{}> ; <{}> ?f }} FILTER NOT EXISTS {{ GRAPH <{}> {{ ?f <{}> <{REPORTS}> }} }} }}",
            gr("Community"),
            gr("disclosure"),
            super::super::guard::DISCLOSURE_GRAPH,
            gr("covers"),
        ));
        assert!(missing.is_empty(), "{missing:?}");
        let linked = f.rows(&format!(
            "SELECT DISTINCT ?f WHERE {{ GRAPH <{REPORTS}> {{ ?c a <{}> ; <{}> ?f }} }}",
            gr("Community"),
            gr("disclosure"),
        ));
        assert_eq!(linked.len(), 1, "{linked:?}");
    })
    .await
    .unwrap();
}

/// Settings changed while a run waits for its confirmation refuse the run before it
/// sends anything (round 6, finding 5).
#[tokio::test(flavor = "multi_thread")]
async fn settings_changed_during_the_wait_refuse_the_run() {
    let f = fixture(3);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let h = f.waiting(settings(json!({})), Mode::Build, "w1");
        store_settings(&f.st, &f.ds(), &settings(json!({ "language": "de" })));
        assert!(crate::graphrag::runtime(&f.st).answer("org", "w1", true));
        let r = h.join().unwrap();
        assert!(
            matches!(&r, Err(RunError::Refused(m)) if m.contains("settings changed")),
            "{r:?}"
        );
        assert!(f.mock.requests().is_empty());
    })
    .await
    .unwrap();
}

/// A model configuration replaced while a run waits refuses the run, even when its role
/// pairs stay the same, since a provider's endpoint or limits may have changed (round 7,
/// finding 3).
#[tokio::test(flavor = "multi_thread")]
async fn models_replaced_during_the_wait_refuse_the_run() {
    let f = fixture(3);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let h = f.waiting(settings(json!({})), Mode::Build, "w1");
        let pair = json!({ "provider": "p", "model": "m" });
        f.st.models
            .store(Some(Arc::new(models_for(&f.mock.url(), &pair))));
        assert!(crate::graphrag::runtime(&f.st).answer("org", "w1", true));
        let r = h.join().unwrap();
        assert!(
            matches!(&r, Err(RunError::Refused(m)) if m.contains("model configuration changed")),
            "{r:?}"
        );
        assert!(f.mock.requests().is_empty());
    })
    .await
    .unwrap();
}

/// The live check runs before every request, so a retry after a failed attempt does not
/// send the facts once the configuration has changed (round 7, finding 2).
#[tokio::test(flavor = "multi_thread")]
async fn a_retry_rechecks_the_live_configuration() {
    let slot: Arc<std::sync::OnceLock<(Arc<AppState>, String)>> = Default::default();
    let slot2 = slot.clone();
    let f = fixture_with(
        3,
        move |r, i| {
            if i == 0 {
                // the administrator changes the configuration after the first attempt
                if let Some((st, url)) = slot2.get() {
                    let pair = json!({ "provider": "p", "model": "m" });
                    st.models.store(Some(Arc::new(models_for(url, &pair))));
                }
                return (503, json!({ "error": { "message": "busy" } }));
            }
            (200, mock::openai(&answer(r)))
        },
        json!({ "provider": "p", "model": "m" }),
    );
    slot.set((f.st.clone(), f.mock.url())).ok().unwrap();
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let r = f.run(settings(json!({})), Mode::Build);
        assert!(matches!(&r, Err(RunError::Refused(_))), "{r:?}");
        assert_eq!(f.mock.requests().len(), 1);
    })
    .await
    .unwrap();
}

/// A review that changes a report link while a refresh waits fails the refresh, which
/// would otherwise relink the old report (round 6, finding 7).
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_does_not_undo_a_concurrent_edit() {
    let f = fixture(4);
    f.allow_rows().await;
    let f = tokio::task::spawn_blocking(move || {
        f.run(settings(json!({})), Mode::Build).unwrap();
        f
    })
    .await
    .unwrap();
    let rep = f.reports()[0][1].trim_matches(['<', '>']).to_string();
    let f = Arc::new(f);
    let f2 = f.clone();
    let h =
        tokio::task::spawn_blocking(move || f2.waiting(settings(json!({})), Mode::Refresh, "w2"))
            .await
            .unwrap();
    // a person edits the report while the refresh waits
    let res = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/datasets/org/ai/graphrag/review")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "report": rep, "title": "Edited" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let f3 = f.clone();
    tokio::task::spawn_blocking(move || {
        assert!(crate::graphrag::runtime(&f3.st).answer("org", "w2", true));
        let r = h.join().unwrap();
        assert!(
            matches!(&r, Err(RunError::Failed(m)) if m.contains("changed during the run")),
            "{r:?}"
        );
        let titles = f3.rows(&format!(
            "SELECT ?t WHERE {{ GRAPH <{REPORTS}> {{ ?c <{}> ?r . ?r <{}> ?t }} }}",
            gr("report"),
            store::RDFS_LABEL
        ));
        assert!(titles.iter().any(|t| t[0].contains("Edited")), "{titles:?}");
    })
    .await
    .unwrap();
}

/// Small changes add up: a kept report keeps the baseline it was written from, so two
/// refreshes that each change less than the fraction rewrite it together (round 6,
/// finding 9).
#[tokio::test(flavor = "multi_thread")]
async fn small_changes_add_up_across_refreshes() {
    let f = fixture(5);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({ "refresh": { "minChangedFraction": 0.1 } }));
        f.run(s.clone(), Mode::Build).unwrap();
        f.add_notes("http://ex/x1", 0, 1);
        assert_eq!(f.run(s.clone(), Mode::Refresh).unwrap().written, 0);
        f.add_notes("http://ex/x1", 1, 1);
        let o = f.run(s, Mode::Refresh).unwrap();
        assert_eq!(o.written, 1, "{o:?}");
    })
    .await
    .unwrap();
}

/// A refresh that finds no community removes the old ones (round 6, finding 10).
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_hierarchy_removes_the_old_communities() {
    let f = fixture(3);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({}));
        f.run(s.clone(), Mode::Build).unwrap();
        assert_eq!(f.reports().len(), 2);
        let ds = f.ds();
        sparql::update::update(
            &ds.store,
            &format!("CLEAR GRAPH <{ORG}>"),
            &QueryOptions::default(),
        )
        .unwrap();
        let o = f.run(s, Mode::Refresh).unwrap();
        assert_eq!(o.communities, 0, "{o:?}");
        let left = f.rows(&format!(
            "SELECT ?s WHERE {{ GRAPH <{REPORTS}> {{ ?s ?p ?o }} }}"
        ));
        assert!(left.is_empty(), "{left:?}");
    })
    .await
    .unwrap();
}

/// A cited fact that has a reifier is cited with its reifier too (round 6, finding 13).
#[tokio::test(flavor = "multi_thread")]
async fn cited_facts_carry_their_reifiers() {
    let f = fixture(3);
    f.allow_rows().await;
    // every fact of the two clusters gets a reifier
    let mut t = format!("<{ORG}> {{\n");
    for (k, line) in data(3)
        .lines()
        .filter(|l| l.starts_with("<http"))
        .enumerate()
    {
        let triple = line.trim_end_matches(" .");
        t.push_str(&format!(
            "<http://ex/rf{k}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( {triple} )>> .\n"
        ));
    }
    t.push_str("}\n");
    f.load(t);
    tokio::task::spawn_blocking(move || {
        f.run(settings(json!({})), Mode::Build).unwrap();
        let cites = f.rows(&format!(
            "SELECT ?f ?x WHERE {{ GRAPH <{REPORTS}> {{ ?f <{}> ?x }} }}",
            gr("cites")
        ));
        let terms = cites.iter().filter(|c| c[1].starts_with("<<(")).count();
        let reifiers = cites
            .iter()
            .filter(|c| c[1].starts_with("<http://ex/rf"))
            .count();
        assert!(terms > 0 && terms == reifiers, "{cites:?}");
    })
    .await
    .unwrap();
}

/// The estimate counts the output limit the requests will carry: the pair's own
/// (round 6, finding 14).
#[tokio::test(flavor = "multi_thread")]
async fn the_estimate_uses_the_pairs_output_limit() {
    let f = fixture_with(
        3,
        |r, _| (200, mock::openai(&answer(r))),
        json!({ "provider": "p", "model": "m", "maxOutputTokens": 4096 }),
    );
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let ds = f.ds();
        let s = settings(json!({}));
        store_settings(&f.st, &ds, &s);
        let r = Run {
            st: &f.st,
            ds,
            settings: s,
            mode: Mode::Build,
            confirmed: true,
            task: None,
            task_id: "e".into(),
            cancel: Arc::new(AtomicBool::new(false)),
            limits: Default::default(),
        };
        let (models, pairs, p) = r.admit().unwrap();
        let prep = r.prepare(&p, &BuildState::default()).unwrap();
        let plans = r.plan(&prep, &BuildState::default());
        let e = r.estimate(&models, &pairs, &prep, &plans);
        assert_eq!(e["outputLimit"], 4096, "{e}");
    })
    .await
    .unwrap();
}

/// With prompt caching, every attempt reserves its input at the write price of the
/// provider's TTL, so the estimate counts the input at that price too, and an estimate
/// under the cap is never refused at its first reservation.
#[tokio::test(flavor = "multi_thread")]
async fn the_estimate_counts_the_cache_write_price() {
    let f = fixture_with(
        3,
        |r, _| (200, mock::openai(&answer(r))),
        json!({ "provider": "p", "model": "m" }),
    );
    f.allow_rows().await;
    let url = f.mock.url();
    tokio::task::spawn_blocking(move || {
        let ds = f.ds();
        let s = settings(json!({}));
        store_settings(&f.st, &ds, &s);
        let r = Run {
            st: &f.st,
            ds,
            settings: s,
            mode: Mode::Build,
            confirmed: true,
            task: None,
            task_id: "e".into(),
            cancel: Arc::new(AtomicBool::new(false)),
            limits: Default::default(),
        };
        let estimate = |kind: &str, caching: Value| {
            let headers = if kind == "openai" {
                json!({"X-Sparkles-Upstream": "api.openai.com"})
            } else {
                json!({})
            };
            let cfg = json!({
                "providers": { "p": { "kind": kind, "endpoint": url, "headers": headers,
                    "allowedModels": ["m"], "structuredOutput": "json-schema",
                    "promptCaching": caching } },
                "roles": { "community": [{ "provider": "p", "model": "m" }] }
            });
            f.st.set_models(Some(Arc::new(Models::new(
                ModelsConfig::parse(&cfg.to_string()).unwrap(),
                Default::default(),
                sparkles::outbound::OutboundPolicy {
                    allow_private: true,
                    ..Default::default()
                },
            ))));
            let (models, pairs, p) = r.admit().unwrap();
            let prep = r.prepare(&p, &BuildState::default()).unwrap();
            let plans = r.plan(&prep, &BuildState::default());
            r.estimate(&models, &pairs, &prep, &plans)
        };
        let plain = estimate("anthropic", json!({ "enabled": false }));
        let hour = estimate("anthropic", json!({ "ttl": "1h" }));
        let n = |v: &Value, k: &str| v[k].as_u64().unwrap();
        let out = n(&plain, "outputLimit") * n(&plain, "requests");
        assert!(n(&plain, "requests") > 0, "{plain}");
        assert_eq!(
            n(&hour, "tokens"),
            2 * (n(&plain, "tokens") - out) + out,
            "{hour} {plain}"
        );
        let five = estimate("anthropic", json!({}));
        assert!(n(&five, "tokens") > n(&plain, "tokens"), "{five}");
        assert!(n(&five, "tokens") < n(&hour, "tokens"), "{five}");
        let openai = estimate("openai", json!({}));
        let disabled = estimate("openai", json!({ "enabled": false }));
        assert_eq!(openai["tokens"], five["tokens"]);
        assert_eq!(disabled["tokens"], plain["tokens"]);
    })
    .await
    .unwrap();
}

/// An accounting anomaly stops the run: the remaining communities stay pending rather
/// than failed, and a dataset without a directory keeps the anomaly (round 6, findings
/// 15 and 17).
#[tokio::test(flavor = "multi_thread")]
async fn an_anomaly_leaves_the_rest_pending() {
    let f = fixture_with(
        5,
        |r, _| {
            let mut v = mock::openai(&answer(r));
            v["usage"] = json!({ "prompt_tokens": 50_000_000, "completion_tokens": 5 });
            (200, v)
        },
        json!({ "provider": "p", "model": "m" }),
    );
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let o = f.run(settings(json!({})), Mode::Build).unwrap();
        assert_eq!(o.failed, 0, "{o:?}");
        assert!(o.pending >= 1, "{o:?}");
        assert!(
            o.stopped.as_deref().is_some_and(|m| m.contains("anomaly")),
            "{o:?}"
        );
        assert_eq!(f.mock.requests().len(), 1);
        let ds = f.st.datasets().get("org").cloned().unwrap();
        assert_eq!(
            crate::graphrag::runtime(&f.st)
                .anomalies(ds.store.dataset_id())
                .len(),
            1
        );
        assert_eq!(
            crate::graphrag::runtime(&f.st).figures(&f.st)["org"].anomalies,
            1
        );
    })
    .await
    .unwrap();
}

/// The dataset's own secret patterns apply to generated reports (round 6, finding 16).
#[tokio::test(flavor = "multi_thread")]
async fn configured_secret_patterns_apply_to_reports() {
    let f = fixture_with(
        3,
        |r, _| {
            let text = answer(r).replace("People who know each other.", "Their key is ACME-12345.");
            (200, mock::openai(&text))
        },
        json!({ "provider": "p", "model": "m" }),
    );
    f.allow_rows().await;
    assert_eq!(
        patch(
            &f.app,
            "/api/v1/datasets/org/settings/memory",
            json!({ "agentGraphs": ["urn:x-sparkles:import/*"], "imports": { "base": "urn:x-sparkles:import/", "secretPatterns": [{ "name": "acme", "regex": "ACME-[0-9]+" }] } })
        )
        .await,
        StatusCode::OK
    );
    tokio::task::spawn_blocking(move || {
        let o = f.run(settings(json!({})), Mode::Build).unwrap();
        assert_eq!(o.written, 0, "{o:?}");
        assert_eq!(o.failed, 2, "{o:?}");
    })
    .await
    .unwrap();
}

/// Every branch of a dataset spends the dataset's one daily ledger (round 6, finding 4).
#[tokio::test(flavor = "multi_thread")]
async fn branches_share_the_daily_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let f = fixture(3);
    f.allow_rows().await;
    let main =
        f.st.attach("disk", DbType::Persistent, Some(&dir.path().join("db")))
            .unwrap();
    main.store
        .load(&[Source::from_bytes(
            data(3).into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    assert_eq!(
        patch(
            &f.app,
            "/api/v1/datasets/disk/settings/assistant",
            json!({ "send": "rows" })
        )
        .await,
        StatusCode::OK
    );
    tokio::task::spawn_blocking(move || {
        main.store
            .create_branch("dev", &Default::default())
            .unwrap();
        let dev = f.st.branch_dataset(&main, "dev").unwrap();
        let s = settings(json!({}));
        store_settings(&f.st, &dev, &s);
        let o = run(&Run {
            st: &f.st,
            ds: dev.clone(),
            settings: s,
            mode: Mode::Build,
            confirmed: true,
            task: None,
            task_id: "b".into(),
            cancel: Arc::new(AtomicBool::new(false)),
            limits: Default::default(),
        })
        .unwrap();
        assert!(o.tokens > 0, "{o:?}");
        let root = main.store.root().unwrap();
        let used = super::super::ledger::DatasetLedger::open(root)
            .unwrap()
            .day
            .lock()
            .used;
        assert_eq!(used, o.tokens);
        assert_ne!(dev.store.root(), main.store.root());
    })
    .await
    .unwrap();
}

/// A person's edit chain of any length leads back to the report it edits, and a chain
/// through a generated report or around a loop does not (item 652).
#[test]
fn edit_chains_of_any_length_lead_back() {
    let mut revs: HashMap<String, Revision> = HashMap::new();
    revs.insert(
        "urn:r:0".into(),
        Revision {
            prev: Some("urn:r:old".into()),
            generated: true,
            policy: None,
        },
    );
    for i in 1..=100 {
        revs.insert(
            format!("urn:r:{i}"),
            Revision {
                prev: Some(format!("urn:r:{}", i - 1)),
                generated: false,
                policy: None,
            },
        );
    }
    assert!(edit_of(&revs, "urn:r:100", "urn:r:0"));
    assert!(edit_of(&revs, "urn:r:64", "urn:r:0"));
    assert!(edit_of(&revs, "urn:r:0", "urn:r:0"));
    // a generated report does not lead back through what it replaced
    assert!(!edit_of(&revs, "urn:r:100", "urn:r:old"));
    // a loop ends
    revs.insert(
        "urn:r:a".into(),
        Revision {
            prev: Some("urn:r:b".into()),
            generated: false,
            policy: None,
        },
    );
    revs.insert(
        "urn:r:b".into(),
        Revision {
            prev: Some("urn:r:a".into()),
            generated: false,
            policy: None,
        },
    );
    assert!(!edit_of(&revs, "urn:r:a", "urn:r:0"));
}

/// The heap bytes a quad owns besides its slot, which the run's charges must bound.
fn owned(q: &oxrdf::Quad) -> u64 {
    let object = match &q.object {
        Term::NamedNode(n) => n.as_str().len(),
        Term::Literal(l) => {
            l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
        }
        t => t.to_string().len(),
    };
    let graph = match &q.graph_name {
        oxrdf::GraphName::NamedNode(n) => n.as_str().len(),
        _ => 0,
    };
    (q.subject.to_string().len() + q.predicate.as_str().len() + object + graph) as u64
}

fn long_quad(graph: &str, value: &str) -> oxrdf::Quad {
    oxrdf::Quad::new(
        oxrdf::NamedNode::new_unchecked("urn:s"),
        oxrdf::NamedNode::new_unchecked("urn:p"),
        oxrdf::Literal::new_simple_literal(value),
        oxrdf::GraphName::NamedNode(oxrdf::NamedNode::new_unchecked(graph)),
    )
}

#[test]
fn commit_charges_bound_the_whole_update() {
    let reports = format!("urn:g:{}", "r".repeat(5_000));
    let controls: String = (0u8..0x20).map(char::from).collect();
    let deleted: Vec<String> = (0..1000)
        .map(|i| format!("urn:uuid:00000000-0000-0000-0000-{i:012}"))
        .collect();
    let cases: Vec<(Vec<String>, Vec<oxrdf::Quad>)> = vec![
        // an empty hierarchy deletes many communities and writes almost nothing
        (deleted.clone(), Vec::new()),
        (deleted, vec![long_quad(&reports, &controls)]),
        (
            Vec::new(),
            vec![
                long_quad(&reports, &controls.repeat(50)),
                long_quad("urn:a/b", "x"),
                long_quad("urn:a", "y"),
                long_quad(&reports, "z"),
            ],
        ),
        (Vec::new(), Vec::new()),
    ];
    for (delete, quads) in cases {
        let pending = ["urn:pending", "urn:pending2"];
        let marked = commit_text(&reports, &delete, &pending, &quads);
        assert_eq!(
            commit_bytes(&reports, &delete, &pending, &quads),
            marked.len() as u64
        );
        assert_eq!(marked.capacity(), marked.len());
        let bound = commit_bytes(&reports, &delete, &[], &quads);
        let text = commit_text(&reports, &delete, &[], &quads);
        assert!(marked.ends_with(&text));
        assert!(marked.contains("VALUES ?r { <urn:pending> <urn:pending2> }"));
        assert_eq!(bound, text.len() as u64);
        // the buffer never grew past its first allocation
        assert_eq!(text.capacity(), text.len());
        // the text is the one the statements build on their own
        let mut parts: Vec<String> = Vec::new();
        parts.extend(store::delete_subjects(&reports, &delete));
        if !quads.is_empty() {
            let mut by_graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for q in &quads {
                by_graph
                    .entry(q.graph_name.to_string())
                    .or_default()
                    .push(format!("{} {} {} .", q.subject, q.predicate, q.object));
            }
            let mut body = String::new();
            for (g, ts) in by_graph {
                body.push_str(&format!("GRAPH {g} {{\n{}\n}}\n", ts.join("\n")));
            }
            parts.push(format!("INSERT DATA {{\n{body}}}"));
        }
        parts.push(store::delete_unreachable_reports(&reports));
        parts.push(store::delete_unlinked_footprints(&reports));
        assert_eq!(text, parts.join(" ;\n"));
    }
}

#[test]
fn report_charges_bound_what_the_report_builds() {
    use super::super::report::{check, render_leaf};
    use super::super::store::ReportEvidence;
    let graph = format!("urn:g:{}", "r".repeat(10_000));
    let slot = std::mem::size_of::<oxrdf::Quad>() as u64;
    let string = std::mem::size_of::<String>() as u64;
    let vec = std::mem::size_of::<Vec<(String, String)>>() as u64;
    // enough pairs that the report's vector of quads crosses capacity boundaries
    for n in [1usize, 3, 37, 400, 1300] {
        let members: BTreeSet<String> = ["<http://ex/a>", "<http://ex/b>"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let fact = |s: &str, o: &str| Fact {
            s: format!("<http://ex/{s}>"),
            p: "<http://ex/knows>".into(),
            o: o.into(),
            reifier: None,
        };
        // a cited literal of 1 MiB, whose escaped quote makes the parser's buffer grow
        let big = format!("\"{}\\\"\"", "v".repeat(1 << 20));
        let facts = vec![fact("a", "<http://ex/b>"), fact("b", &big)];
        let input = render_leaf(&members, &facts, &HashMap::<String, EntityInfo>::new());
        let findings: Vec<Value> = (0..12)
            .map(|i| json!({"text": format!("Finding {i}."), "entities": [1], "cites": [1, 2]}))
            .collect();
        let out = json!({"title": "T", "summary": "S", "rating": 3, "findings": findings});
        let checked = check(&out, &input, &|_| None).unwrap();
        let pairs: Vec<(String, String)> = (0..n)
            .map(|i| {
                (
                    format!("urn:claim:{i}:{}", "c".repeat(100)),
                    format!("urn:decision:{i}:{}", "d".repeat(100)),
                )
            })
            .collect();
        let half = (n / 2) as u32;
        // two items with pairs, and two child items with none
        let read = Read {
            items: vec![
                (0..half).collect(),
                (half..n as u32).collect(),
                Vec::new(),
                Vec::new(),
            ],
            own: (0..n as u32).collect(),
            children: vec![7],
            all: None,
        };
        let child = format!("urn:child:{}", "x".repeat(1000));
        let current: HashMap<usize, String> = [(7, child.clone())].into_iter().collect();
        let iri = "urn:uuid:00000000-0000-0000-0000-000000000001";
        let charged = report_bytes(
            |p| &pairs[p as usize],
            &read,
            &checked,
            &input,
            iri,
            &graph,
            &current,
        );
        let pair = |p: &u32| pairs[*p as usize].clone();
        let evidence = ReportEvidence {
            policy: "urn:policy".into(),
            version: 1,
            configuration: "l/1".into(),
            items: read
                .items
                .iter()
                .map(|x| x.iter().map(pair).collect())
                .collect(),
            used: read.own.iter().map(pair).collect(),
            children: vec![child],
        };
        let strings: u64 = evidence.items.len() as u64 * vec
            + evidence
                .items
                .iter()
                .flatten()
                .chain(&evidence.used)
                .map(|(c, d)| (c.len() + d.len()) as u64 + 2 * string)
                .sum::<u64>()
            + evidence
                .children
                .iter()
                .map(|c| c.len() as u64 + string)
                .sum::<u64>();
        let quads = report_quads(
            &NewReport {
                iri: iri.into(),
                community: "urn:c".into(),
                status: Status::Unreviewed,
                source_commit: 1,
                footprint: "urn:fp".into(),
                language: "en".into(),
                activity: Some(Activity {
                    model: "p/m".into(),
                    input_tokens: 1,
                    output_tokens: 1,
                    started_at: "2026-11-09T00:00:00Z".into(),
                }),
                revision_of: None,
                body: store::Body::Written { checked, input },
                evidence: Some(evidence),
            },
            &graph,
        );
        // the report's vector with its spare capacity, and the level's at twice the
        // report's length with the buffer it grew from
        let built: u64 = quads.capacity() as u64 * slot
            + 3 * quads.len() as u64 * slot
            + quads.iter().map(owned).sum::<u64>();
        assert!(
            charged >= strings + built,
            "{n}: {charged} < {strings} + {built}"
        );
    }
}

/// End-to-end automatic refresh on the internal F13 accumulator circuit:
/// - attaches after build and detaches when switched to manual or disabled,
/// - counts insertions, deletions and updates independently across two communities,
/// - rewrites only the community whose count crosses `minChangedFraction`,
/// - triggers refresh when an entity joins a community (in either direction),
/// - replaces the circuit cleanly when projection settings change.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_handles_insertions_deletions_updates_and_joining_across_communities() {
    use crate::graphrag::refresh::{Watch, tick_once};
    let f = fixture(5);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.15 }
        }));
        f.run(s, Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        assert_eq!(
            ds.dataset.inner_state().views.internal_count(),
            1,
            "build in auto mode attaches the internal refresh circuit"
        );
        let tasks = |st: &AppState| -> Vec<crate::state::Task> {
            st.tasks
                .lock()
                .iter()
                .filter(|t| t.kind == TASK_KIND)
                .cloned()
                .collect()
        };
        let wait = |st: &AppState| {
            let end = Instant::now() + Duration::from_secs(60);
            while st.active_task(TASK_KIND, "org").is_some() {
                assert!(Instant::now() < end, "the refresh did not finish");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let upd = |u: &str| {
            sparkles::sparql::update::update(&ds.store, u, &Default::default()).unwrap();
        };
        let sec = Duration::from_secs(1);
        let mut w: HashMap<String, Watch> = HashMap::new();
        let mut now = Instant::now();

        // First sight waits one debounce and starts nothing.
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert!(tasks(&f.st).is_empty());

        // Insertions + deletions + replacements in community x only; community y gets 1
        // small change below threshold.
        let before = f.reports();
        upd(&format!(
            "INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/n> \"1\", \"2\", \"3\", \"4\" . \
             <http://ex/y0> <http://ex/n> \"small\" }} }}"
        ));
        upd(&format!(
            "DELETE DATA {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/n> \"1\" }} }}"
        ));
        upd(&format!(
            "DELETE {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/n> \"2\" }} }} \
             INSERT {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/n> \"2b\" }} }} WHERE {{}}"
        ));
        // 4 inserts + 1 delete + 2 (replace) = 7 gross changes (3 net facts out of 16 >= 15%)
        // on community x; community y has only 1 change (< 15%).
        now += sec;
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert_eq!(tasks(&f.st).len(), 1);
        wait(&f.st);
        assert_eq!(tasks(&f.st)[0].state, "done", "{:?}", tasks(&f.st)[0]);
        let after = f.reports();
        assert_eq!(
            after.iter().filter(|r| !before.contains(r)).count(),
            1,
            "only the changed community's report is rewritten"
        );

        // Next ticks see no further refresh because `after_build` discarded prior counts.
        for _ in 0..3 {
            now += sec;
            tick_once(&f.st, &mut w, now);
        }
        assert_eq!(tasks(&f.st).len(), 1);

        // An entity joining a community (`new -> member`) triggers refresh even on 1 edge.
        upd(&format!(
            "INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/newcomer> <http://ex/knows> <http://ex/y1> }} }}"
        ));
        now += sec;
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert_eq!(tasks(&f.st).len(), 2, "{:?}", tasks(&f.st));
        wait(&f.st);
        assert_eq!(tasks(&f.st)[1].state, "done", "{:?}", tasks(&f.st)[1]);
        assert!(
            tasks(&f.st)[1]
                .message
                .as_deref()
                .is_some_and(|m| m.contains("newcomer") && m.contains("joined")),
            "{:?}",
            tasks(&f.st)[1].message
        );

        // Changing projection settings replaces the circuit cleanly without conflict and
        // starts counting writes to the newly included graph.
        let wider = settings(json!({
            "projection": { "graphs": [ORG, "urn:g:extra"] },
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.15 }
        }));
        store_settings(&f.st, &ds, &wider);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert_eq!(ds.dataset.inner_state().views.internal_count(), 1);
        upd("INSERT DATA { GRAPH <urn:g:extra> { <http://ex/newcomer2> <http://ex/knows> <http://ex/y1> } }");
        now += sec;
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        assert_eq!(
            tasks(&f.st).len(),
            3,
            "replaced circuit must count writes to the newly added graph: {:?}",
            tasks(&f.st)
        );
        wait(&f.st);
        assert_eq!(tasks(&f.st)[2].state, "done", "{:?}", tasks(&f.st)[2]);
        assert!(
            tasks(&f.st)[2]
                .message
                .as_deref()
                .is_some_and(|m| m.contains("newcomer2") && m.contains("joined")),
            "{:?}",
            tasks(&f.st)[2].message
        );

        // Switching to manual detaches and collects the internal circuit.
        let manual = settings(json!({ "refresh": { "mode": "manual" } }));
        store_settings(&f.st, &ds, &manual);
        now += sec;
        tick_once(&f.st, &mut w, now);
        ds.dataset
            .inner_state()
            .views
            .settle(Duration::from_secs(10));
        assert_eq!(
            ds.dataset.inner_state().views.internal_count(),
            0,
            "manual mode detaches the internal circuit"
        );
    })
    .await
    .unwrap();
}

/// Persistent restart recovery: accumulator counts checkpointed on clean close are
/// reloaded on reopen, offline commits are replayed from the change log, and an
/// unbridgeable gap without a change log falls back to a refresh cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_recovers_checkpoint_across_restart_and_handles_gap() {
    use crate::graphrag::refresh::{CIRCUIT_ID, Watch, tick_once};
    for change_log in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("org");
        let mock = MockModel::start(|r, _| (200, mock::openai(&answer(r))));
        let pair = json!({ "provider": "p", "model": "m" });
        let opts = sparkles::store::StoreOptions {
            change_log,
            history_max_generations: if change_log { 8 } else { 1 },
            ..Default::default()
        };
        let s = settings(json!({
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.15 }
        }));
        let mock_url = mock.url();
        let db_clone = db.clone();
        let s_clone = s.clone();
        tokio::task::spawn_blocking(move || {
            let open_state = |mock_url: &str| {
                let mut st = crate::configure_builder(crate::state::AppStateBuilder::standalone(opts.clone(), Duration::from_secs(30))).build_standalone();
                st.models = arc_swap::ArcSwapOption::from_pointee(models_for(mock_url, &pair));
                let st = Arc::new(st);
                let ds = st.attach("org", DbType::Persistent, Some(&db_clone)).unwrap();
                (st, ds)
            };
            // Phase 1: initial build + 2 facts (below threshold), then clean close.
            {
                let (st, ds) = open_state(&mock_url);
                ds.store
                    .load(&[Source::from_bytes(
                        data(5).into_bytes(),
                        RdfFormat::TriG,
                        None,
                    )])
                    .unwrap();
                let mut assistant: crate::assistant::AssistantSettings =
                    crate::settings::effective(&st, &ds, &crate::settings::ASSISTANT);
                assistant.send = crate::assistant::Send::Rows;
                crate::settings::store_runtime(
                    &st,
                    &ds,
                    &crate::settings::ASSISTANT,
                    &serde_json::to_value(assistant).unwrap(),
                )
                .unwrap();
                store_settings(&st, &ds, &s_clone);
                run(&Run {
                    st: &st,
                    ds: ds.clone(),
                    settings: s_clone.clone(),
                    mode: Mode::Build,
                    confirmed: true,
                    task: None,
                    task_id: String::new(),
                    cancel: Default::default(),
                    limits: Default::default(),
                })
                .unwrap();
                // Add 2 facts (below 15% threshold of ~20 facts) and wait for circuit.
                sparkles::sparql::update::update(
                    &ds.store,
                    &format!(
                        "INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/n> \"pre1\", \"pre2\" }} }}"
                    ),
                    &Default::default(),
                )
                .unwrap();
                let mut w = HashMap::new();
                let now = Instant::now();
                tick_once(&st, &mut w, now);
                tick_once(&st, &mut w, now + Duration::from_secs(2));
                assert!(
                    st.tasks
                        .lock()
                        .iter()
                        .all(|t| t.kind != TASK_KIND),
                    "2 facts stay below threshold before restart"
                );
                // Clean close writes the internal circuit checkpoint.
                crate::graphrag::runtime(&st).detach_circuit("org");
                ds.dataset.inner_state().views.close(&ds.store);
            }
            let ckpt_dir = db_clone.join("circuits").join(CIRCUIT_ID).join("main");
            assert!(
                ckpt_dir.exists()
                    && std::fs::read_dir(&ckpt_dir)
                        .unwrap()
                        .next()
                        .is_some(),
                "clean close wrote internal circuit checkpoint at {}",
                ckpt_dir.display()
            );

            // Phase 2: offline commit adds 4 more facts while server is stopped
            // (2 pre-restart + 4 offline = 6 >= 15% threshold). Without change_log,
            // compacting discards the old generation so the gap cannot be bridged.
            {
                let store = sparkles::store::Store::open(&db_clone, opts.clone()).unwrap();
                sparkles::sparql::update::update(
                    &store,
                    &format!(
                        "INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/n> \"off1\", \"off2\", \"off3\", \"off4\" }} }}"
                    ),
                    &Default::default(),
                )
                .unwrap();
                if !change_log {
                    store.compact().unwrap();
                }
            }

            // Phase 3: reopen server and tick: loads checkpoint, replays or falls back,
            // and triggers the refresh cleanly.
            let (st, ds) = open_state(&mock_url);
            let mut w: HashMap<String, Watch> = HashMap::new();
            let now = Instant::now();
            tick_once(&st, &mut w, now);
            assert_eq!(
                ds.dataset.inner_state().views.stats(&ds.store).loaded,
                1,
                "change_log={change_log}: checkpoint must be loaded on reopen"
            );
            tick_once(&st, &mut w, now + Duration::from_secs(2));
            let started: Vec<_> = st
                .tasks
                .lock()
                .iter()
                .filter(|t| t.kind == TASK_KIND)
                .cloned()
                .collect();
            assert_eq!(
                started.len(),
                1,
                "change_log={change_log}: expected refresh after restart: {started:?}"
            );
            let end = Instant::now() + Duration::from_secs(60);
            while st.active_task(TASK_KIND, "org").is_some() {
                assert!(Instant::now() < end, "refresh did not finish");
                std::thread::sleep(Duration::from_millis(20));
            }
            let done = st
                .tasks
                .lock()
                .iter()
                .find(|t| t.kind == TASK_KIND)
                .cloned()
                .unwrap();
            assert_eq!(done.state, "done", "change_log={change_log}: {done:?}");
            let msg = done.message.unwrap_or_default();
            if change_log {
                assert!(
                    msg.contains("facts of <"),
                    "with change_log, exact count triggers refresh: {msg}"
                );
            } else {
                assert!(
                    msg.contains("cannot count every commit"),
                    "without change_log, unbridgeable gap triggers fallback refresh: {msg}"
                );
            }
        })
        .await
        .unwrap();
    }
}

/// Tight memory budget on the refresh accumulator keeps memory bounded, triggers a clean
/// fallback refresh on eviction, and resumes exact counting after refresh discards counts.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_enforces_memory_bounds_and_recovers_after_eviction() {
    use crate::graphrag::refresh::{Watch, tick_once};
    let mock = MockModel::start(|r, _| (200, mock::openai(&answer(r))));
    let pair = json!({ "provider": "p", "model": "m" });
    let mut st = crate::configure_builder(crate::state::AppStateBuilder::standalone(
        Default::default(),
        Duration::from_secs(30),
    ))
    .build_standalone();
    st.models = arc_swap::ArcSwapOption::from_pointee(models_for(&mock.url(), &pair));
    st.views_options.views_memory = Some(16 << 10);
    let st = Arc::new(st);
    let ds = st.attach("org", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            data(5).into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let app = crate::http::router(st.clone());
    let f = Fixture { st, app, mock };
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
        }));
        f.run(s, Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        // Push many distinct large subjects (unrelated to stored communities) in separate
        // commits so the 16 KiB tally cap evicts earlier commits and records `unknown`.
        for i in 0..80 {
            let big = "k".repeat(300);
            sparkles::sparql::update::update(
                &ds.store,
                &format!(
                    "INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/big/{big}/{i}> <http://ex/n> \"v\" }} }}"
                ),
                &Default::default(),
            )
            .unwrap();
        }
        let sec = Duration::from_secs(1);
        let mut w: HashMap<String, Watch> = HashMap::new();
        let mut now = Instant::now();
        tick_once(&f.st, &mut w, now);
        now += sec;
        tick_once(&f.st, &mut w, now);
        let started: Vec<_> = f
            .st
            .tasks
            .lock()
            .iter()
            .filter(|t| t.kind == TASK_KIND)
            .cloned()
            .collect();
        assert_eq!(started.len(), 1, "eviction triggers fallback refresh: {started:?}");
        let end = Instant::now() + Duration::from_secs(60);
        while f.st.active_task(TASK_KIND, "org").is_some() {
            assert!(Instant::now() < end, "refresh did not finish");
            std::thread::sleep(Duration::from_millis(20));
        }
        let done = f
            .st
            .tasks
            .lock()
            .iter()
            .find(|t| t.kind == TASK_KIND)
            .cloned()
            .unwrap();
        assert_eq!(done.state, "done", "{done:?}");
        assert!(
            done.message
                .as_deref()
                .is_some_and(|m| m.contains("cannot count every commit")),
            "{:?}",
            done.message
        );
        // After refresh discards counts, a small change is counted cleanly and stays below 50%.
        sparkles::sparql::update::update(
            &ds.store,
            &format!("INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/n> \"tiny\" }} }}"),
            &Default::default(),
        )
        .unwrap();
        for _ in 0..3 {
            now += sec;
            tick_once(&f.st, &mut w, now);
        }
        let all: Vec<_> = f
            .st
            .tasks
            .lock()
            .iter()
            .filter(|t| t.kind == TASK_KIND)
            .cloned()
            .collect();
        assert_eq!(
            all.len(),
            1,
            "exact counting resumes after refresh discards evicted range: {all:?}"
        );
    })
    .await
    .unwrap();
}

/// Deleting a dataset detaches its internal refresh circuit cleanly without pinning it,
/// clearing runtime state so recreating the dataset under the same name starts clean.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_detaches_on_dataset_delete() {
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "refresh": { "mode": "auto", "debounceSeconds": 1 }
        }));
        f.run(s, Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        assert!(crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds));
        drop(ds);
        assert!(f.st.delete("org").unwrap());
        let recreated = f.st.create("org", DbType::Mem).unwrap();
        assert!(
            !crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &recreated),
            "recreated dataset must not inherit a stale refresh circuit"
        );
        assert_eq!(recreated.dataset.inner_state().views.internal_count(), 0);
    })
    .await
    .unwrap();
}

/// A finishing build hook (`after_build`) reads live settings under the per-dataset
/// circuit lock, so it neither clobbers a newer projection installed by `tick_once` nor
/// re-attaches when settings switched to manual mode before the hook ran.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_after_build_does_not_clobber_newer_projection() {
    use crate::graphrag::refresh::{Watch, after_build, due_reason, tick_once};
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let initial = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
        }));
        f.run(initial, Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        let state = state_of(&f.st, &ds).unwrap();
        let source_commit = state.last_build.unwrap().source_commit;

        // Settings update installs a wider projection via `tick_once` before a finishing
        // build runs its `after_build` hook.
        let wider = settings(json!({
            "projection": { "graphs": [ORG, "urn:g:extra"] },
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
        }));
        store_settings(&f.st, &ds, &wider);
        let mut w: HashMap<String, Watch> = HashMap::new();
        let now = Instant::now();
        tick_once(&f.st, &mut w, now);

        // Simulate the older build completing its hook now.
        after_build(&f.st, &ds, crate::graphrag::configurations::default_id(), source_commit);

        // Idle ticks and due checks must still observe the newer projection (`urn:g:extra`).
        tick_once(&f.st, &mut w, now + Duration::from_secs(1));
        sparkles::sparql::update::update(
            &ds.store,
            "INSERT DATA { GRAPH <urn:g:extra> { <http://ex/extra_join> <http://ex/knows> <http://ex/x0> } }",
            &Default::default(),
        )
        .unwrap();
        let reason = due_reason(&f.st, &ds, &wider, &mut Watch::default()).unwrap();
        assert!(
            reason
                .as_deref()
                .is_some_and(|r| r.contains("extra_join") && r.contains("joined")),
            "newer projection must survive after_build: {reason:?}"
        );

        // If settings switched to manual before `after_build`, the hook detaches instead
        // of re-attaching.
        let manual = settings(json!({ "refresh": { "mode": "manual" } }));
        store_settings(&f.st, &ds, &manual);
        after_build(&f.st, &ds, crate::graphrag::configurations::default_id(), source_commit);
        ds.dataset.inner_state().views.settle(Duration::from_secs(10));
        assert!(!crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds));
        assert_eq!(ds.dataset.inner_state().views.internal_count(), 0);
    })
    .await
    .unwrap();
}

/// While a dataset holds a `Restore` reservation, `tick_once` detaches any existing
/// refresh circuit and does not re-attach to the draining dataset.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_skips_and_detaches_during_restore_reservation() {
    use crate::graphrag::refresh::{Watch, tick_once};
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "refresh": { "mode": "auto", "debounceSeconds": 1 }
        }));
        f.run(s, Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        assert!(crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds));

        let reservation =
            f.st.catalog
                .reserve(
                    "org",
                    sparkles::catalog::ReservationKind::Restore,
                    "restore-test",
                )
                .unwrap();
        let mut w: HashMap<String, Watch> = HashMap::new();
        let now = Instant::now();
        tick_once(&f.st, &mut w, now);
        ds.dataset
            .inner_state()
            .views
            .settle(Duration::from_secs(10));
        assert!(
            !crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds),
            "tick_once must detach and skip attaching during restore reservation"
        );
        assert_eq!(ds.dataset.inner_state().views.internal_count(), 0);

        drop(reservation);
        tick_once(&f.st, &mut w, now + Duration::from_secs(1));
        assert!(
            crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds),
            "circuit re-attaches cleanly once restore reservation ends"
        );
        assert_eq!(ds.dataset.inner_state().views.internal_count(), 1);
    })
    .await
    .unwrap();
}

/// Renaming an in-memory or persistent dataset detaches the old dataset name's refresh
/// circuit cleanly so the renamed dataset can attach a different projection without
/// `internal-conflict`.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_detaches_and_reattaches_cleanly_on_rename() {
    use crate::graphrag::refresh::{Watch, tick_once};
    for kind in [DbType::Mem, DbType::Persistent] {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockModel::start(|r, _| (200, mock::openai(&answer(r))));
        let pair = json!({ "provider": "p", "model": "m" });
        let mut st = crate::configure_builder(crate::state::AppStateBuilder::standalone(
            Default::default(),
            Duration::from_secs(30),
        ))
        .build_standalone();
        st.data_dir = dir.path().to_path_buf();
        st.catalog = sparkles::Catalog::open(dir.path(), Default::default()).unwrap();
        st.models = arc_swap::ArcSwapOption::from_pointee(models_for(&mock.url(), &pair));
        let st = Arc::new(st);
        let ds = st.create("org", kind).unwrap();
        ds.store
            .load(&[Source::from_bytes(
                data(4).into_bytes(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let mut assistant: crate::assistant::AssistantSettings =
            crate::settings::effective(&st, &ds, &crate::settings::ASSISTANT);
        assistant.send = crate::assistant::Send::Rows;
        crate::settings::store_runtime(
            &st,
            &ds,
            &crate::settings::ASSISTANT,
            &serde_json::to_value(assistant).unwrap(),
        )
        .unwrap();
        let s1 = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 1 }
        }));
        store_settings(&st, &ds, &s1);
        tokio::task::spawn_blocking(move || {
            run(&Run {
                st: &st,
                ds: ds.clone(),
                settings: s1,
                mode: Mode::Build,
                confirmed: true,
                task: None,
                task_id: String::new(),
                cancel: Default::default(),
                limits: Default::default(),
            })
            .unwrap();
            assert!(crate::graphrag::runtime(&st).has_refresh_circuit("org", &ds));
            let orig_source_commit = state_of(&st, &ds)
                .unwrap()
                .last_build
                .unwrap()
                .source_commit;
            drop(ds);
            st.rename("org", "org2").unwrap();
            let ds2 = st.datasets().get("org2").cloned().unwrap();
            assert!(!crate::graphrag::runtime(&st).has_refresh_circuit("org", &ds2));
            let carried = state_of(&st, &ds2).unwrap();
            assert_eq!(
                carried.last_build.as_ref().map(|b| b.source_commit),
                Some(orig_source_commit),
                "{kind:?}: rename must preserve refresh baseline at destination without pre-seeding"
            );
            if kind == DbType::Mem {
                let fresh = st.create("org", DbType::Mem).unwrap();
                assert!(
                    state_of(&st, &fresh).unwrap().last_build.is_none(),
                    "fresh dataset created at the old name after rename must not inherit the moved baseline"
                );
                drop(fresh);
                st.delete("org").unwrap();
            }
            // Give the renamed dataset a DIFFERENT projection so an uncollected old
            // handle on the shared in-memory views runtime would hit `internal-conflict`.
            let s2 = settings(json!({
                "projection": { "graphs": [ORG, "urn:g:renamed"] },
                "refresh": { "mode": "auto", "debounceSeconds": 1 }
            }));
            store_settings(&st, &ds2, &s2);
            let mut w: HashMap<String, Watch> = HashMap::new();
            tick_once(&st, &mut w, Instant::now());
            assert!(
                crate::graphrag::runtime(&st).has_refresh_circuit("org2", &ds2),
                "{kind:?}: renamed dataset must attach new circuit cleanly"
            );
            assert_eq!(ds2.dataset.inner_state().views.internal_count(), 1);
            // A write under the new projection must trigger due_reason against the carried baseline.
            sparkles::sparql::update::update(
                &ds2.store,
                "INSERT DATA { GRAPH <urn:g:renamed> { <http://ex/renamed_join> <http://ex/knows> <http://ex/x0> } }",
                &Default::default(),
            )
            .unwrap();
            let reason = crate::graphrag::refresh::due_reason(&st, &ds2, &s2, &mut Watch::default())
                .unwrap();
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|r| r.contains("renamed_join") && r.contains("joined")),
                "{kind:?}: renamed dataset must count changes against carried baseline: {reason:?}"
            );
        })
        .await
        .unwrap();
    }
}

/// An attachment failure in `due_reason` routes through the C22 uncounted refresh
/// fallback instead of failing and stalling behind backoff.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_falls_back_on_attachment_failure() {
    use crate::graphrag::refresh::{Watch, due_reason, tick_once};
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
        }));
        f.run(s.clone(), Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        // Detach the circuit and wait until the views worker has collected the old cell so
        // `attach_internal` cannot join the still-registered cell and must run its initial
        // build under `pass_timeout = 0`.
        crate::graphrag::runtime(&f.st).detach_circuit("org");
        let views = &ds.dataset.inner_state().views;
        let deadline = Instant::now() + Duration::from_secs(10);
        while views.internal_count() > 0 && Instant::now() < deadline {
            views.settle(Duration::from_secs(2));
        }
        assert_eq!(
            views.internal_count(),
            0,
            "old refresh circuit must be collected before inducing attach failure"
        );
        let prev_opts = views.options();
        let mut failing_opts = prev_opts.clone();
        failing_opts.pass_timeout = Duration::ZERO;
        views.set_options(failing_opts);

        sparkles::sparql::update::update(
            &ds.store,
            &format!("INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/n> \"chg\" }} }}"),
            &Default::default(),
        )
        .unwrap();
        let reason = due_reason(&f.st, &ds, &s, &mut Watch::default()).unwrap();
        assert!(
            reason
                .as_deref()
                .is_some_and(|r| r.contains("could not attach")),
            "attach failure must route through fallback refresh: {reason:?}"
        );
        assert_eq!(
            views.internal_count(),
            0,
            "failed attach must not leave a circuit attached"
        );
        assert!(!crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds));

        // Once the failure clears, the next tick attaches cleanly again.
        views.set_options(prev_opts);
        let mut w: HashMap<String, Watch> = HashMap::new();
        tick_once(&f.st, &mut w, Instant::now());
        assert!(crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds));
    })
    .await
    .unwrap();
}

/// Stale tick observations (older projection snapshot, `last_build = None` before first
/// build completes, stale due settings, or a stale catalog snapshot before `retain_circuits`)
/// must never replace, detach or prune a circuit published concurrently by a newer build.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_stale_tick_does_not_clobber_or_detach_newer_circuit() {
    use crate::graphrag::refresh::{
        TickHookPoint, Watch, after_build, due_reason, set_tick_hook, tick_once,
    };
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        // 1. Stale `AfterSettings` projection A must not replace newer projection B
        // published by `after_build`, and stale `BeforeDue` projection A must not replace B.
        let proj_a = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
        }));
        let proj_b = settings(json!({
            "projection": { "graphs": [ORG, "urn:g:extra"] },
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
        }));
        f.run(proj_a.clone(), Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        let source_commit = state_of(&f.st, &ds)
            .unwrap()
            .last_build
            .unwrap()
            .source_commit;
        let mut w: HashMap<String, Watch> = HashMap::new();
        let now = Instant::now();
        tick_once(&f.st, &mut w, now);

        // Pause right after `tick_once` samples `proj_a`, update settings to `proj_b` and
        // publish circuit B via `after_build`, then resume the tick.
        let st_hook = f.st.clone();
        let ds_hook = ds.clone();
        let proj_b_hook = proj_b.clone();
        let mut fired = false;
        let _guard = set_tick_hook(move |point, name| {
            if point == TickHookPoint::AfterSettings && name == "org" && !fired {
                fired = true;
                store_settings(&st_hook, &ds_hook, &proj_b_hook);
                after_build(&st_hook, &ds_hook, crate::graphrag::configurations::default_id(), source_commit);
            }
        });
        tick_once(&f.st, &mut w, now + Duration::from_millis(100));
        drop(_guard);
        assert!(
            crate::graphrag::runtime(&f.st)
                .has_matching_circuit("org", &ds, &proj_b, f.st.access_epoch()),
            "stale tick must not replace projection B with A in ensure_attached"
        );

        // Same race on the `due_outcome` path: switch to `proj_c` right before `due_outcome`
        // after `tick_once` already sampled `proj_b` and waited past debounce.
        let proj_c = settings(json!({
            "projection": { "graphs": [ORG, "urn:g:extra", "urn:g:third"] },
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
        }));
        sparkles::sparql::update::update(
            &ds.store,
            &format!("INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/tag> \"t1\" }} }}"),
            &Default::default(),
        )
        .unwrap();
        tick_once(&f.st, &mut w, now + Duration::from_secs(1));
        let st_hook = f.st.clone();
        let ds_hook = ds.clone();
        let proj_c_hook = proj_c.clone();
        let mut fired = false;
        let _guard = set_tick_hook(move |point, name| {
            if point == TickHookPoint::BeforeDue && name == "org" && !fired {
                fired = true;
                store_settings(&st_hook, &ds_hook, &proj_c_hook);
                // Simulate a build finishing at the current head before publishing proj_c.
                let new_head = ds_hook.store.head_commit().seq;
                let ds_id = ds_hook.store.dataset_id();
                let mut cur_state = crate::graphrag::runtime(&st_hook).state(ds_id);
                if let Some(b) = cur_state.last_build.as_mut() {
                    b.source_commit = new_head;
                }
                crate::graphrag::runtime(&st_hook)
                    .set_state_if_live(&st_hook, &ds_hook, cur_state);
                after_build(&st_hook, &ds_hook, crate::graphrag::configurations::default_id(), new_head);
            }
        });
        tick_once(&f.st, &mut w, now + Duration::from_secs(3));
        drop(_guard);
        assert!(
            crate::graphrag::runtime(&f.st)
                .has_matching_circuit("org", &ds, &proj_c, f.st.access_epoch()),
            "stale due_outcome must not replace projection C with B"
        );
        sparkles::sparql::update::update(
            &ds.store,
            "INSERT DATA { GRAPH <urn:g:third> { <http://ex/third_join> <http://ex/knows> <http://ex/x0> } }",
            &Default::default(),
        )
        .unwrap();
        let reason = due_reason(&f.st, &ds, &proj_c, &mut Watch::default()).unwrap();
        assert!(
            reason
                .as_deref()
                .is_some_and(|r| r.contains("third_join") && r.contains("joined")),
            "circuit under projection C must count changes in urn:g:third: {reason:?}"
        );

        // 2. Stale `last_build = None` before `ensure_attached` locks must not detach a
        // first build's circuit published concurrently.
        let saved_state = state_of(&f.st, &ds).unwrap();
        crate::graphrag::runtime(&f.st)
            .set_state_if_live(&f.st, &ds, Default::default());
        crate::graphrag::runtime(&f.st).detach_circuit("org");
        let mut w_nobuild: HashMap<String, Watch> = HashMap::new();
        tick_once(&f.st, &mut w_nobuild, now + Duration::from_secs(4));
        assert!(!crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds));
        // Advance head (like report commit) so the next tick enters ensure_attached slow path.
        sparkles::sparql::update::update(
            &ds.store,
            &format!("INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/x0> <http://ex/tag> \"t2\" }} }}"),
            &Default::default(),
        )
        .unwrap();
        let st_hook = f.st.clone();
        let ds_hook = ds.clone();
        let mut fired = false;
        let _guard = set_tick_hook(move |point, name| {
            if point == TickHookPoint::BeforeEnsureLock && name == "org" && !fired {
                fired = true;
                crate::graphrag::runtime(&st_hook)
                    .set_state_if_live(&st_hook, &ds_hook, saved_state.clone());
                after_build(&st_hook, &ds_hook, crate::graphrag::configurations::default_id(), source_commit);
            }
        });
        tick_once(&f.st, &mut w_nobuild, now + Duration::from_secs(5));
        drop(_guard);
        assert!(
            crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds),
            "ensure_attached must re-read build state under circuit_lock and keep first build's circuit"
        );
        // Subsequent idle tick must also keep the circuit attached.
        tick_once(&f.st, &mut w_nobuild, now + Duration::from_secs(6));
        assert!(crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds));

        // 3. `retain_circuits` must not prune a dataset created and built after
        // `tick_once` captured its catalog snapshot.
        let st_hook = f.st.clone();
        let proj_a_hook = proj_a.clone();
        let saved_for_new = state_of(&f.st, &ds).unwrap();
        let mut fired = false;
        let _guard = set_tick_hook(move |point, _| {
            if point == TickHookPoint::BeforeRetain && !fired {
                fired = true;
                let ds_new = st_hook.create("org_new", DbType::Mem).unwrap();
                store_settings(&st_hook, &ds_new, &proj_a_hook);
                crate::graphrag::runtime(&st_hook)
                    .set_state_if_live(&st_hook, &ds_new, saved_for_new.clone());
                after_build(&st_hook, &ds_new, crate::graphrag::configurations::default_id(), 0);
            }
        });
        tick_once(&f.st, &mut w_nobuild, now + Duration::from_secs(7));
        drop(_guard);
        let ds_new = f.st.datasets().get("org_new").cloned().unwrap();
        assert!(
            crate::graphrag::runtime(&f.st).has_refresh_circuit("org_new", &ds_new),
            "retain_circuits must check live routing before pruning a newly built dataset"
        );
    })
    .await
    .unwrap();
}

/// Acquiring a `Restore` reservation while `tick_once` is already processing a dataset
/// must prevent admitting an automatic refresh task and detach any remaining circuit.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_restore_reservation_mid_tick_blocks_admission() {
    use crate::graphrag::refresh::{TickHookPoint, Watch, set_tick_hook, tick_once};
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.1 }
        }));
        f.run(s, Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();
        let mut w: HashMap<String, Watch> = HashMap::new();
        let now = Instant::now();
        tick_once(&f.st, &mut w, now);

        // Trigger a direct refresh reason (entity joins community).
        sparkles::sparql::update::update(
            &ds.store,
            &format!(
                "INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/new_ent> <http://ex/knows> <http://ex/x0> }} }}"
            ),
            &Default::default(),
        )
        .unwrap();
        tick_once(&f.st, &mut w, now + Duration::from_secs(1));

        // Hold the reservation slot outside the hook so it stays alive across `build::spawn`.
        let held_res: Arc<parking_lot::Mutex<Option<sparkles::catalog::Reservation>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let held_hook = held_res.clone();
        let st_hook = f.st.clone();
        let _guard = set_tick_hook(move |point, name| {
            if point == TickHookPoint::BeforeSpawn && name == "org" {
                let r = st_hook.reserve_restore("org", "restore-mid-tick").unwrap();
                *held_hook.lock() = Some(r);
            }
        });
        tick_once(&f.st, &mut w, now + Duration::from_secs(3));
        drop(_guard);
        assert!(
            held_res.lock().is_some(),
            "test hook must have acquired restore reservation before spawn"
        );
        assert!(
            f.st.tasks.lock().is_empty(),
            "restore reservation acquired mid-tick must block automatic refresh admission"
        );
        assert!(
            !w.contains_key("org"),
            "watch must be cleared once dataset becomes non-live"
        );
        assert!(
            !crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds),
            "circuit must be detached once restore reservation is seen"
        );
        drop(held_res.lock().take());
    })
    .await
    .unwrap();
}

/// R3-1: When a watch tracks dataset instance A, a tick snapshots replacement B, and
/// before the watch reset runs B is deleted and C is created and publishes its circuit,
/// the stale watch reset must not detach C's live circuit.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_stale_watch_reset_does_not_detach_current_circuit() {
    use crate::graphrag::refresh::{TickHookPoint, Watch, due_reason, set_tick_hook, tick_once};
    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
        }));
        f.run(s.clone(), Mode::Build).unwrap();
        let ds_a = f.st.datasets().get("org").cloned().unwrap();
        assert!(crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds_a));

        // First tick binds the watch to instance A.
        let mut w: HashMap<String, Watch> = HashMap::new();
        let now = Instant::now();
        tick_once(&f.st, &mut w, now);
        drop(ds_a);

        // Replace A with B under the same name, with auto settings enabled.
        f.st.delete("org").unwrap();
        let ds_b = f.st.create("org", DbType::Mem).unwrap();
        store_settings(&f.st, &ds_b, &s);
        drop(ds_b);

        // Pause B's tick right after B's settings are read (before the watch reset for A != B),
        // replace B with C, and run a build on C so C publishes its live circuit.
        let st_hook = f.st.clone();
        let s_hook = s.clone();
        let c_holder: Arc<parking_lot::Mutex<Option<Arc<Dataset>>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let c_holder_cb = c_holder.clone();
        let mut fired = false;
        let _guard = set_tick_hook(move |point, name| {
            if point == TickHookPoint::AfterSettings && name == "org" && !fired {
                fired = true;
                st_hook.delete("org").unwrap();
                let ds_c = st_hook.create("org", DbType::Mem).unwrap();
                ds_c.store
                    .load(&[Source::from_bytes(
                        data(4).into_bytes(),
                        RdfFormat::TriG,
                        None,
                    )])
                    .unwrap();
                store_settings(&st_hook, &ds_c, &s_hook);
                crate::settings::store_runtime(
                    &st_hook,
                    &ds_c,
                    &crate::settings::ASSISTANT,
                    &json!({ "send": "rows" }),
                )
                .unwrap();
                run(&Run {
                    st: &st_hook,
                    ds: ds_c.clone(),
                    settings: s_hook.clone(),
                    mode: Mode::Build,
                    confirmed: true,
                    task: None,
                    task_id: String::new(),
                    cancel: Default::default(),
                    limits: Default::default(),
                })
                .unwrap();
                assert!(crate::graphrag::runtime(&st_hook).has_refresh_circuit("org", &ds_c));
                *c_holder_cb.lock() = Some(ds_c);
            }
        });
        tick_once(&f.st, &mut w, now + Duration::from_secs(1));
        drop(_guard);

        let ds_c = c_holder
            .lock()
            .take()
            .expect("AfterSettings hook must have created and built C");
        assert!(
            crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds_c),
            "stale watch reset for retired B must not detach live C's circuit"
        );
        assert_eq!(ds_c.dataset.inner_state().views.internal_count(), 1);
        sparkles::sparql::update::update(
            &ds_c.store,
            &format!(
                "INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/c_join> <http://ex/knows> <http://ex/x0> }} }}"
            ),
            &Default::default(),
        )
        .unwrap();
        let reason = due_reason(&f.st, &ds_c, &s, &mut Watch::default()).unwrap();
        assert!(
            reason
                .as_deref()
                .is_some_and(|r| r.contains("c_join") && r.contains("joined")),
            "C's surviving circuit must count writes after stale tick: {reason:?}"
        );
    })
    .await
    .unwrap();
}

/// R3-2 / R4-3: `build::spawn` for an automatic refresh and `AppState::reserve_restore`
/// share one serialization boundary (`restore_admission`) through task publication, and
/// cancelling a queued automatic refresh task deterministically cancels it while work is
/// still outstanding.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_spawn_and_restore_reservation_are_serialized() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    let f = fixture(4);
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 1 }
        }));
        f.run(s.clone(), Mode::Build).unwrap();
        let ds = f.st.datasets().get("org").cloned().unwrap();

        // Hold the single task queue slot so the published automatic refresh stays
        // queued and cannot race to completion before `cancel_auto_refresh` cancels it.
        f.st.task_queue.set_max(1);
        let (blocker_ready_tx, blocker_ready_rx) = mpsc::channel();
        let (blocker_release_tx, blocker_release_rx) = mpsc::channel();
        let blocker = f.st.start_task("restore-test-blocker", "", move |_| {
            blocker_ready_tx.send(()).unwrap();
            let _ = blocker_release_rx.recv_timeout(Duration::from_secs(30));
            Ok("done".into())
        });
        blocker_ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // Pause inside `build::spawn` AFTER its final `is_live_dataset` check and BEFORE
        // `start_task_opts` publishes the task. Deterministically probe `restore_admission`
        // inside both `SpawnPublish` and `ReserveRestore` so either side dropping the mutex
        // fails regardless of thread scheduling.
        let (started_tx, started_rx) = mpsc::channel();
        let reserved_early = Arc::new(AtomicBool::new(false));
        let reserved_early_cb = reserved_early.clone();
        let reserve_hook_fired = Arc::new(AtomicBool::new(false));
        let reserve_hook_cb = reserve_hook_fired.clone();
        let st_hook = f.st.clone();
        let join_handle: Arc<
            parking_lot::Mutex<Option<std::thread::JoinHandle<sparkles::catalog::Reservation>>>,
        > = Arc::new(parking_lot::Mutex::new(None));
        let join_cb = join_handle.clone();
        let hook_fired = Arc::new(AtomicBool::new(false));
        let hook_fired_cb = hook_fired.clone();

        let _guard = set_build_hook(move |point, name| {
            if point == BuildHookPoint::SpawnPublish && name == "org" {
                hook_fired_cb.store(true, Ordering::SeqCst);
                assert!(
                    st_hook.restore_admission.try_lock().is_none(),
                    "automatic build::spawn must hold restore_admission through SpawnPublish"
                );
                let st_t = st_hook.clone();
                let flag = reserved_early_cb.clone();
                let r_fired = reserve_hook_cb.clone();
                let tx = started_tx.clone();
                let t = std::thread::spawn(move || {
                    let st_probe = st_t.clone();
                    let _rguard = sparkles_runtime::state::test_hooks::set_reserve_restore_hook(move |n| {
                        if n == "org" {
                            r_fired.store(true, Ordering::SeqCst);
                            assert!(
                                st_probe.restore_admission.try_lock().is_none(),
                                "reserve_restore must hold restore_admission across catalog reservation"
                            );
                        }
                    });
                    tx.send(()).unwrap();
                    let r = st_t.reserve_restore("org", "restore-serialized").unwrap();
                    flag.store(true, Ordering::SeqCst);
                    r
                });
                started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(
                    !reserved_early_cb.load(Ordering::SeqCst),
                    "reserve_restore must block until automatic build::spawn finishes task publication"
                );
                *join_cb.lock() = Some(t);
            }
        });

        let task = spawn(
            &f.st,
            ds.clone(),
            s,
            Mode::Refresh,
            true,
            Some("test auto trigger".into()),
        )
        .unwrap();
        drop(_guard);
        assert!(hook_fired.load(Ordering::SeqCst));

        // Now that `spawn` released `restore_admission`, `reserve_restore` completes.
        let res = join_handle
            .lock()
            .take()
            .unwrap()
            .join()
            .expect("restore reservation thread must succeed after spawn publishes");
        assert!(reserve_hook_fired.load(Ordering::SeqCst));
        assert!(reserved_early.load(Ordering::SeqCst));

        // Work is deterministically still queued while the blocker occupies the worker slot.
        assert!(
            f.st.tasks
                .lock()
                .iter()
                .any(|t| t.id == task.id && t.state == crate::state::task_state::QUEUED),
            "automatic refresh task must still be queued before cancel_auto_refresh"
        );

        // Cancelling the auto refresh task must explicitly cancel the queued work.
        crate::graphrag::runtime(&f.st).cancel_auto_refresh(&f.st, "org");
        assert!(
            f.st.active_task(TASK_KIND, "org").is_none(),
            "cancelled queued automatic refresh task must leave active tasks immediately"
        );
        assert!(
            f.st.tasks
                .lock()
                .iter()
                .any(|t| t.id == task.id && t.state == crate::state::task_state::CANCELLED),
            "published automatic refresh task must end in cancelled state, not done"
        );

        let _ = blocker_release_tx.send(());
        let end = Instant::now() + Duration::from_secs(10);
        while f
            .st
            .tasks
            .lock()
            .iter()
            .any(|t| t.id == blocker.id && t.active())
            && Instant::now() < end
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(res);
    })
    .await
    .unwrap();
}

/// R3-3 & Neon P3-1: When static `--settings` already enables GraphRAG in automatic mode
/// for the destination of an in-memory rename, a tick arriving right after
/// `catalog.rename` and before `graphrag.rename` must immediately observe the carried
/// baseline, never cache `no_build_head`, attach the circuit cleanly, and count the first
/// post-rename commit incrementally.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_in_memory_rename_tick_before_state_move_attaches_circuit() {
    use crate::graphrag::refresh::{Watch, due_reason, tick_once};
    use std::sync::atomic::{AtomicBool, Ordering};

    let mock = MockModel::start(|r, _| (200, mock::openai(&answer(r))));
    let dir = tempfile::tempdir().unwrap();
    let models = models_for(&mock.url(), &json!({ "provider": "p", "model": "m" }));
    let s_auto = settings(json!({
        "projection": { "graphs": [ORG] },
        "refresh": { "mode": "auto", "debounceSeconds": 1, "minChangedFraction": 0.5 }
    }));
    let settings_file = dir.path().join("settings.json");
    std::fs::write(
        &settings_file,
        serde_json::to_string_pretty(&json!({
            "defaults": {
                "assistant": { "send": "rows" },
                "graphrag": s_auto
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut st = crate::configure_builder(crate::state::AppStateBuilder::new(
        dir.path(),
        Default::default(),
        Duration::from_secs(30),
    ))
    .build()
    .unwrap();
    st.models = arc_swap::ArcSwapOption::from_pointee(models);
    st.settings = crate::settings::Settings::load(&settings_file, st.models().as_deref()).unwrap();
    let st = Arc::new(st);

    let ds = st.create("org", DbType::Mem).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            data(4).into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();

    tokio::task::spawn_blocking(move || {
        let _mock = mock;
        let _dir = dir;
        run(&Run {
            st: &st,
            ds: ds.clone(),
            settings: s_auto.clone(),
            mode: Mode::Build,
            confirmed: true,
            task: None,
            task_id: String::new(),
            cancel: Default::default(),
            limits: Default::default(),
        })
        .unwrap();
        assert!(crate::graphrag::runtime(&st).has_refresh_circuit("org", &ds));
        drop(ds);

        // Run a tick right after `catalog.rename("org", "org2")` and BEFORE
        // `graphrag.rename` runs, while static defaults already enable `auto` on `org2`.
        let watches = Arc::new(parking_lot::Mutex::new(HashMap::<String, Watch>::new()));
        let watches_cb = watches.clone();
        let st_cb = st.clone();
        let hook_fired = Arc::new(AtomicBool::new(false));
        let hook_fired_cb = hook_fired.clone();
        let t0 = Instant::now();
        let _guard = sparkles_runtime::state::test_hooks::set_rename_after_catalog_hook(move |from, to| {
            if from == "org" && to == "org2" {
                hook_fired_cb.store(true, Ordering::SeqCst);
                let mut w = watches_cb.lock();
                tick_once(&st_cb, &mut w, t0);
            }
        });
        st.rename("org", "org2").unwrap();
        drop(_guard);
        assert!(hook_fired.load(Ordering::SeqCst));

        // Subsequent idle tick must keep the circuit attached (no cached `no_build_head`).
        let mut w = watches.lock();
        tick_once(&st, &mut w, t0 + Duration::from_millis(100));
        let ds2 = st.datasets().get("org2").cloned().unwrap();
        assert!(
            crate::graphrag::runtime(&st).has_refresh_circuit("org2", &ds2),
            "tick during in-memory rename window must see carried baseline and attach circuit"
        );
        assert_eq!(ds2.dataset.inner_state().views.internal_count(), 1);

        // First post-rename write must be counted incrementally by the attached circuit.
        sparkles::sparql::update::update(
            &ds2.store,
            &format!(
                "INSERT DATA {{ GRAPH <{ORG}> {{ <http://ex/post_rename> <http://ex/knows> <http://ex/x0> }} }}"
            ),
            &Default::default(),
        )
        .unwrap();
        let reason = due_reason(&st, &ds2, &s_auto, &mut Watch::default()).unwrap();
        assert!(
            reason
                .as_deref()
                .is_some_and(|r| r.contains("post_rename") && r.contains("joined")),
            "first post-rename commit must be counted incrementally: {reason:?}"
        );
    })
    .await
    .unwrap();
}

/// R3-4: (1) Delayed in-memory delete cleanup after `drop(leaving)` must not wipe a
/// replacement dataset's circuit, baseline, daily ledger, anomalies, or figures; and
/// (2) a retired in-memory build finishing `save_state` after deletion (with or without
/// name reuse) must not resurrect stale state or overwrite the replacement's state.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_in_memory_delete_and_retired_build_do_not_clobber_replacement() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let f = fixture_with(
        4,
        |r, _| (200, mock::openai(&answer(r))),
        json!({ "provider": "p", "model": "m" }),
    );
    f.allow_rows().await;
    tokio::task::spawn_blocking(move || {
        let s = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 1 }
        }));

        // --- Part 1: Delayed `graphrag.forget` after `drop(leaving)` ---
        f.run(s.clone(), Mode::Build).unwrap();
        let ds_a = f.st.datasets().get("org").cloned().unwrap();
        let id_a = ds_a.store.dataset_id();
        crate::graphrag::runtime(&f.st).record_anomaly_if_live(
            &f.st,
            &ds_a,
            super::super::budget::Anomaly {
                provider: "p".into(),
                model: "m".into(),
                source: super::super::budget::Source::ByteBound,
                reserved: 10,
                reported: 99,
                configuration: None,
            },
        );
        assert!(crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds_a));
        drop(ds_a);

        let st_cb = f.st.clone();
        let s_cb = s.clone();
        let ds_b_slot: Arc<parking_lot::Mutex<Option<Arc<Dataset>>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let ds_b_cb = ds_b_slot.clone();
        let delete_hook_fired = Arc::new(AtomicBool::new(false));
        let delete_hook_flag = delete_hook_fired.clone();
        let _guard = sparkles_runtime::state::test_hooks::set_delete_after_leave_hook(move |name| {
            if name == "org" {
                delete_hook_flag.store(true, Ordering::SeqCst);
                let ds_b = st_cb.create("org", DbType::Mem).unwrap();
                ds_b.store
                    .load(&[Source::from_bytes(
                        data(4).into_bytes(),
                        RdfFormat::TriG,
                        None,
                    )])
                    .unwrap();
                store_settings(&st_cb, &ds_b, &s_cb);
                crate::settings::store_runtime(
                    &st_cb,
                    &ds_b,
                    &crate::settings::ASSISTANT,
                    &json!({ "send": "rows" }),
                )
                .unwrap();
                run(&Run {
                    st: &st_cb,
                    ds: ds_b.clone(),
                    settings: s_cb.clone(),
                    mode: Mode::Build,
                    confirmed: true,
                    task: None,
                    task_id: String::new(),
                    cancel: Default::default(),
                    limits: Default::default(),
                })
                .unwrap();
                crate::graphrag::runtime(&st_cb).record_anomaly_if_live(
                    &st_cb,
                    &ds_b,
                    super::super::budget::Anomaly {
                        provider: "p".into(),
                        model: "m".into(),
                        source: super::super::budget::Source::ByteBound,
                        reserved: 20,
                        reported: 200,
                        configuration: None,
                    },
                );
                *ds_b_cb.lock() = Some(ds_b);
            }
        });
        assert!(f.st.delete("org").unwrap());
        drop(_guard);
        assert!(delete_hook_fired.load(Ordering::SeqCst));

        let ds_b = ds_b_slot.lock().take().unwrap();
        let id_b = ds_b.store.dataset_id();
        assert_ne!(id_a, id_b);
        // R4-1: Replacement B's in-memory runtime GraphRAG settings must survive A's
        // delayed `volatile.forget`, and the next refresh tick (before any rewrite) must
        // keep B's circuit attached and watched.
        let eff_b: GraphragSettings =
            crate::graphrag::configurations::selected(&f.st, &ds_b);
        assert!(
            eff_b.enabled && eff_b.refresh.mode == crate::graphrag::settings::RefreshMode::Auto,
            "delayed delete cleanup must not wipe replacement B's runtime GraphRAG settings: {eff_b:?}"
        );
        let mut watches = HashMap::new();
        crate::graphrag::refresh::tick_once(&f.st, &mut watches, Instant::now());
        assert!(
            watches.contains_key("org"),
            "next refresh tick after delayed delete cleanup must keep replacement B watched"
        );
        assert!(
            crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds_b),
            "delayed delete cleanup and next tick must not detach replacement B's circuit"
        );
        assert!(
            state_of(&f.st, &ds_b).unwrap().last_build.is_some(),
            "delayed delete cleanup must not clear replacement B's baseline"
        );
        assert!(
            crate::graphrag::runtime(&f.st).day_snapshot(id_b).used > 0,
            "delayed delete cleanup must not clear replacement B's daily ledger"
        );
        assert_eq!(
            crate::graphrag::runtime(&f.st).anomalies(id_b).len(),
            1,
            "delayed delete cleanup must not clear replacement B's anomalies"
        );
        assert_eq!(
            crate::graphrag::runtime(&f.st).figures(&f.st)["org"].anomalies,
            1,
            "delayed delete cleanup must not clear replacement B's figures"
        );
        // Old instance A's UUID-keyed state was cleaned up.
        assert!(crate::graphrag::runtime(&f.st).state(id_a).last_build.is_none());
        assert!(crate::graphrag::runtime(&f.st).anomalies(id_a).is_empty());

        // --- Part 2: Retired build finishing `save_state` after delete + name reuse ---
        // Neither GraphRAG nor assistant runtime settings are rewritten for B here: both
        // survived A's delayed `volatile.forget`.
        let st_cb2 = f.st.clone();
        let s_cb2 = s.clone();
        let ds_c_slot: Arc<parking_lot::Mutex<Option<Arc<Dataset>>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let ds_c_cb = ds_c_slot.clone();
        let save_hook_fired = Arc::new(AtomicBool::new(false));
        let save_hook_flag = save_hook_fired.clone();
        let _guard2 = set_build_hook(move |point, name| {
            if point == BuildHookPoint::SaveState && name == "org" {
                save_hook_flag.store(true, Ordering::SeqCst);
                // Delete B while B's build is paused right before `save_state`, then
                // recreate C under `"org"` without building C yet.
                assert!(st_cb2.delete("org").unwrap());
                let ds_c = st_cb2.create("org", DbType::Mem).unwrap();
                store_settings(&st_cb2, &ds_c, &s_cb2);
                *ds_c_cb.lock() = Some(ds_c);
            }
        });
        run(&Run {
            st: &f.st,
            ds: ds_b.clone(),
            settings: s.clone(),
            mode: Mode::Build,
            confirmed: true,
            task: None,
            task_id: String::new(),
            cancel: Default::default(),
            limits: Default::default(),
        })
        .unwrap();
        drop(_guard2);
        assert!(save_hook_fired.load(Ordering::SeqCst));

        let ds_c = ds_c_slot.lock().take().unwrap();
        let id_c = ds_c.store.dataset_id();
        assert_ne!(id_b, id_c);
        assert!(
            state_of(&f.st, &ds_c).unwrap().last_build.is_none(),
            "retired build on B must not publish its baseline to replacement C"
        );
        assert!(
            crate::graphrag::runtime(&f.st).state(id_b).last_build.is_none(),
            "retired build on deleted B must not resurrect B's state in memory"
        );
        assert!(
            !crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds_b)
                && !crate::graphrag::runtime(&f.st).has_refresh_circuit("org", &ds_c),
            "retired build on deleted B must not leave a circuit attached under org"
        );
        assert!(
            !crate::graphrag::runtime(&f.st).figures(&f.st).contains_key("org"),
            "retired build on deleted B must not publish figures under org"
        );
    })
    .await
    .unwrap();
}

/// R4-1 & R4-2: UUID-keyed `Volatile` runtime settings and `GraphragRuntime::figures`
/// carry atomically across in-memory rename without racing with destination updates,
/// source-name reuse, or destination delete-and-reuse during the rename window.
#[tokio::test(flavor = "multi_thread")]
async fn circuit_refresh_in_memory_rename_preserves_runtime_settings_and_figures() {
    use crate::graphrag::refresh::{Watch, tick_once};
    use crate::graphrag::settings::RefreshMode;
    use std::sync::atomic::{AtomicBool, Ordering};

    let mock = MockModel::start(|r, _| (200, mock::openai(&answer(r))));
    let dir = tempfile::tempdir().unwrap();
    let models = models_for(&mock.url(), &json!({ "provider": "p", "model": "m" }));
    let mut st = crate::configure_builder(crate::state::AppStateBuilder::new(
        dir.path(),
        Default::default(),
        Duration::from_secs(30),
    ))
    .build()
    .unwrap();
    st.models = arc_swap::ArcSwapOption::from_pointee(models);
    let st = Arc::new(st);

    let ds_org = st.create("org", DbType::Mem).unwrap();
    ds_org
        .store
        .load(&[Source::from_bytes(
            data(4).into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();

    tokio::task::spawn_blocking(move || {
        let _mock = mock;
        let _dir = dir;
        // --- Part 1: Same owner updates settings & figures at destination, while source
        // name is recreated with distinct settings & figures during the rename hook. ---
        let s_initial = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 1 }
        }));
        let s_updated = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 2 }
        }));
        let s_disabled = settings(json!({
            "enabled": false,
            "projection": { "graphs": [ORG] }
        }));
        store_settings(&st, &ds_org, &s_initial);
        crate::settings::store_runtime(
            &st,
            &ds_org,
            &crate::settings::ASSISTANT,
            &json!({ "send": "rows" }),
        )
        .unwrap();
        run(&Run {
            st: &st,
            ds: ds_org.clone(),
            settings: s_initial.clone(),
            mode: Mode::Build,
            confirmed: true,
            task: None,
            task_id: String::new(),
            cancel: Default::default(),
            limits: Default::default(),
        })
        .unwrap();
        crate::graphrag::runtime(&st).record_anomaly_if_live(
            &st,
            &ds_org,
            super::super::budget::Anomaly {
                provider: "p".into(),
                model: "m".into(),
                source: super::super::budget::Source::ByteBound,
                reserved: 10,
                reported: 50,
                configuration: None,
            },
        );
        let pre_tokens = crate::graphrag::runtime(&st).figures(&st)["org"].tokens["build"];
        assert!(pre_tokens > 0);
        drop(ds_org);

        let st_cb = st.clone();
        let s_upd_cb = s_updated.clone();
        let s_dis_cb = s_disabled.clone();
        let hook1_fired = Arc::new(AtomicBool::new(false));
        let hook1_flag = hook1_fired.clone();
        let _guard1 = sparkles_runtime::state::test_hooks::set_rename_after_catalog_hook(move |from, to| {
            if from == "org" && to == "org2" {
                hook1_flag.store(true, Ordering::SeqCst);
                let ds_to = st_cb.datasets().get("org2").cloned().unwrap();
                let id_to = ds_to.store.dataset_id();
                // Destination immediately sees carried runtime settings and pre-rename figures.
                let eff_to: GraphragSettings =
                    crate::graphrag::configurations::selected(&st_cb, &ds_to);
                assert!(eff_to.enabled && eff_to.refresh.debounce_seconds == 1);
                let figs_before = crate::graphrag::runtime(&st_cb).figures(&st_cb);
                assert_eq!(figs_before["org2"].anomalies, 1);
                assert_eq!(figs_before["org2"].tokens["build"], pre_tokens);

                // Update destination's runtime settings and publish newer figures during the hook.
                store_settings(&st_cb, &ds_to, &s_upd_cb);
                crate::graphrag::runtime(&st_cb).update_if_live(&st_cb, "org2", id_to, |fig| {
                    fig.stale = 7;
                    fig.anomalies += 1;
                    *fig.tokens.entry("refresh").or_default() += 42;
                });

                // Reuse the source name with a brand-new dataset, distinct settings and figures.
                let ds_new_src = st_cb.create("org", DbType::Mem).unwrap();
                store_settings(&st_cb, &ds_new_src, &s_dis_cb);
                crate::graphrag::runtime(&st_cb).update_if_live(
                    &st_cb,
                    "org",
                    ds_new_src.store.dataset_id(),
                    |fig| {
                        fig.stale = 99;
                    },
                );
            }
        });
        st.rename("org", "org2").unwrap();
        drop(_guard1);
        assert!(hook1_fired.load(Ordering::SeqCst));

        let ds_to = st.datasets().get("org2").cloned().unwrap();
        let eff_to: GraphragSettings =
            crate::graphrag::configurations::selected(&st, &ds_to);
        assert!(
            eff_to.enabled
                && eff_to.refresh.mode == RefreshMode::Auto
                && eff_to.refresh.debounce_seconds == 2,
            "rename completion must preserve destination's hook-updated runtime settings: {eff_to:?}"
        );
        let figs = crate::graphrag::runtime(&st).figures(&st);
        assert_eq!(figs["org2"].anomalies, 2);
        assert_eq!(figs["org2"].stale, 7);
        assert_eq!(figs["org2"].tokens["build"], pre_tokens);
        assert_eq!(figs["org2"].tokens["refresh"], 42);

        let ds_reused = st.datasets().get("org").cloned().unwrap();
        let eff_reused: GraphragSettings =
            crate::graphrag::configurations::selected(&st, &ds_reused);
        assert!(
            !eff_reused.enabled,
            "rename completion must not move reused source dataset's runtime settings: {eff_reused:?}"
        );
        assert_eq!(figs["org"].stale, 99);

        let mut watches: HashMap<String, Watch> = HashMap::new();
        tick_once(&st, &mut watches, Instant::now());
        assert!(
            crate::graphrag::runtime(&st).has_refresh_circuit("org2", &ds_to),
            "renamed destination must keep/attach its refresh circuit with surviving runtime settings"
        );

        // --- Part 2: Destination is deleted and recreated under a new UUID during the
        // rename hook; rename completion must neither overwrite nor remove the replacement's
        // figures or runtime settings. ---
        let ds_src = st.create("src", DbType::Mem).unwrap();
        store_settings(&st, &ds_src, &s_initial);
        crate::graphrag::runtime(&st)
            .update_if_live(&st, "src", ds_src.store.dataset_id(), |fig| {
                fig.stale = 3;
                fig.anomalies = 1;
            });
        drop(ds_src);

        let s_replacement = settings(json!({
            "projection": { "graphs": [ORG] },
            "refresh": { "mode": "auto", "debounceSeconds": 5 }
        }));
        let st_cb2 = st.clone();
        let s_rep_cb = s_replacement.clone();
        let hook2_fired = Arc::new(AtomicBool::new(false));
        let hook2_flag = hook2_fired.clone();
        let _guard2 = sparkles_runtime::state::test_hooks::set_rename_after_catalog_hook(move |from, to| {
            if from == "src" && to == "dst" {
                hook2_flag.store(true, Ordering::SeqCst);
                assert!(st_cb2.delete("dst").unwrap());
                let ds_rep = st_cb2.create("dst", DbType::Mem).unwrap();
                store_settings(&st_cb2, &ds_rep, &s_rep_cb);
                crate::graphrag::runtime(&st_cb2).update_if_live(
                    &st_cb2,
                    "dst",
                    ds_rep.store.dataset_id(),
                    |fig| {
                        fig.stale = 11;
                        fig.anomalies = 4;
                    },
                );
            }
        });
        st.rename("src", "dst").unwrap();
        drop(_guard2);
        assert!(hook2_fired.load(Ordering::SeqCst));

        let ds_dst = st.datasets().get("dst").cloned().unwrap();
        let eff_dst: GraphragSettings =
            crate::graphrag::configurations::selected(&st, &ds_dst);
        assert_eq!(eff_dst.refresh.debounce_seconds, 5);
        let figs2 = crate::graphrag::runtime(&st).figures(&st);
        assert_eq!(figs2["dst"].stale, 11);
        assert_eq!(figs2["dst"].anomalies, 4);
    })
    .await
    .unwrap();
}

/// Canonical per-community snapshot for differential `prepare` comparisons (ignoring
/// randomly minted community IRIs).
#[derive(Debug, PartialEq, Eq)]
struct NodeSnapshot {
    depth: u32,
    parent: Option<usize>,
    children: Vec<usize>,
    members: Vec<String>,
    fact_count: u64,
    facts: Vec<Fact>,
    digests: Vec<u64>,
}

fn node_snapshots(prep: &Prepared) -> Vec<NodeSnapshot> {
    prep.nodes
        .iter()
        .map(|n| NodeSnapshot {
            depth: n.depth,
            parent: n.parent,
            children: n.children.clone(),
            members: n.members.clone(),
            fact_count: n.fact_count,
            facts: n.facts.clone(),
            digests: n.digests.clone(),
        })
        .collect()
}

fn assert_prepared_eq(lhs: &Prepared, rhs: &Prepared) {
    assert_eq!(lhs.source_commit, rhs.source_commit);
    assert_eq!(lhs.projection_graphs, rhs.projection_graphs);
    assert_eq!(node_snapshots(lhs), node_snapshots(rhs));
    assert_eq!(lhs.info, rhs.info);
    assert_eq!(lhs.entity_claims, rhs.entity_claims);
    assert_eq!(lhs.gone, rhs.gone);
    assert_eq!(lhs.ended, rhs.ended);
    assert_eq!(lhs.revisions, rhs.revisions);
    match (&lhs.evidence, &rhs.evidence) {
        (Some(le), Some(re)) => {
            for n in &lhs.nodes {
                for f in &n.facts {
                    let k = key(f);
                    let lp: Vec<_> = le.claims(&k).iter().map(|&i| le.pair(i).clone()).collect();
                    let rp: Vec<_> = re.claims(&k).iter().map(|&i| re.pair(i).clone()).collect();
                    assert_eq!(lp, rp, "evidence claims differed for {f:?}");
                }
            }
        }
        (None, None) => {}
        _ => panic!("evidence presence mismatch"),
    }
}

/// Multi-level graph with 4 dense clusters in 2 pairs, inter-child edges, multiple
/// projection graphs, competing named + blank-node reifiers across graphs, literals for
/// deterministic truncation, and an unprojected background graph.
fn multilevel_reifier_trig(extra_graph: &str, unprojected_graph: &str) -> String {
    let mut t = String::new();
    t.push_str(&format!("<{ORG}> {{\n"));
    for c in ["a", "b", "c", "d"] {
        for i in 0..5 {
            t.push_str(&format!(
                "<http://ex/{c}{i}> <http://www.w3.org/2000/01/rdf-schema#label> \"{c}{i}\" .\n"
            ));
            for note in 0..4 {
                t.push_str(&format!(
                    "<http://ex/{c}{i}> <http://ex/note> \"{c}{i}-n{note}\" .\n"
                ));
            }
            for j in (i + 1)..5 {
                t.push_str(&format!(
                    "<http://ex/{c}{i}> <http://ex/knows> <http://ex/{c}{j}> .\n"
                ));
            }
        }
    }
    // Inter-cluster bridges inside each pair (a-b and c-d) and between pairs (b-c).
    for (x, y) in [("a", "b"), ("c", "d")] {
        for i in 0..4 {
            t.push_str(&format!(
                "<http://ex/{x}{i}> <http://ex/near> <http://ex/{y}{i}> .\n"
            ));
        }
    }
    t.push_str("<http://ex/b4> <http://ex/far> <http://ex/c4> .\n");
    // Competing reifiers in ORG (larger IRI + blank node that must be ignored).
    t.push_str(
        "<http://ex/reifier/z-org> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/a0> <http://ex/near> <http://ex/b0> )>> .\n",
    );
    t.push_str(
        "_:b_ignored <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/a0> <http://ex/near> <http://ex/b0> )>> .\n",
    );
    t.push_str(
        "<http://ex/reifier/z-leaf> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/a0> <http://ex/knows> <http://ex/a1> )>> .\n",
    );
    t.push_str("}\n");

    // Second projection graph holds smaller named reifiers for the same triples plus
    // a reifier on a triple that has NO reifier in ORG (testing MIN across graphs).
    t.push_str(&format!("<{extra_graph}> {{\n"));
    t.push_str("<http://ex/a0> <http://ex/near> <http://ex/b0> .\n");
    t.push_str(
        "<http://ex/reifier/a-least> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/a0> <http://ex/near> <http://ex/b0> )>> .\n",
    );
    t.push_str(
        "<http://ex/reifier/m-mid> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/a0> <http://ex/near> <http://ex/b0> )>> .\n",
    );
    t.push_str("<http://ex/a0> <http://ex/knows> <http://ex/a1> .\n");
    t.push_str(
        "<http://ex/reifier/a-leaf> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/a0> <http://ex/knows> <http://ex/a1> )>> .\n",
    );
    t.push_str("<http://ex/c0> <http://ex/near> <http://ex/d0> .\n");
    t.push_str(
        "<http://ex/reifier/c-only-extra> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/c0> <http://ex/near> <http://ex/d0> )>> .\n",
    );
    t.push_str("}\n");

    // Unprojected background graph: must never be scanned or leak facts into a sparse projection.
    t.push_str(&format!("<{unprojected_graph}> {{\n"));
    for i in 0..40 {
        t.push_str(&format!(
            "<http://ex/bg{i}> <http://ex/knows> <http://ex/bg{}> .\n",
            i + 1
        ));
    }
    t.push_str("<http://ex/a0> <http://ex/secret> \"must-not-appear\" .\n");
    t.push_str("}\n");
    t
}

/// EXT-13 differential test: cross-level subject-fact reuse produces output bit-for-bit
/// identical to uncached preparation across a multi-level hierarchy with multiple
/// projection graphs, competing named/blank reifiers, folded/parent edge selection, and
/// deterministic sort/truncate, while fetching each distinct subject only once.
#[test]
fn prepare_reuses_subject_facts_across_multilevel_hierarchy_differential() {
    const EXTRA: &str = "urn:g:extra";
    const UNPROJECTED: &str = "urn:g:background";

    let st = Arc::new(
        crate::configure_builder(crate::state::AppStateBuilder::standalone(
            Default::default(),
            Duration::from_secs(30),
        ))
        .build_standalone(),
    );
    let ds = st.attach("org", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            multilevel_reifier_trig(EXTRA, UNPROJECTED).into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();

    // Tight maxFactsPerCommunity forces deterministic sort & truncate on both leaves and parents.
    let s = settings(json!({
        "projection": { "graphs": [ORG, EXTRA] },
        "levels": 3,
        "resolution": 0.5,
        "minCommunitySize": 2,
        "maxFactsPerCommunity": 6
    }));
    let run_ctx = Run {
        st: &st,
        ds,
        settings: s,
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "diff-1".into(),
        cancel: Arc::new(AtomicBool::new(false)),
        limits: Limits::default(),
    };
    let principal = Principal::local();
    let previous = BuildState::default();

    let mut uncached_stats = SubjectFactStats::default();
    let uncached = run_ctx
        .prepare_uncached_reference(&principal, &previous, Some(&mut uncached_stats))
        .unwrap();

    let mut reused_stats = SubjectFactStats::default();
    let reused = run_ctx
        .prepare_with_cache(&principal, &previous, None, Some(&mut reused_stats))
        .unwrap();

    assert_prepared_eq(&reused, &uncached);

    // Verify multi-level hierarchy was actually exercised.
    let max_depth = reused.nodes.iter().map(|n| n.depth).max().unwrap_or(0);
    assert!(
        max_depth >= 1,
        "expected multi-level hierarchy, got depths: {:?}",
        reused.nodes.iter().map(|n| n.depth).collect::<Vec<_>>()
    );
    assert!(
        reused
            .nodes
            .iter()
            .any(|n| !n.leaf() && !n.facts.is_empty()),
        "expected at least one non-leaf parent with selected edges/folded facts"
    );

    // Distinct subjects across all communities vs total memberships across levels.
    let distinct_subjects: BTreeSet<&str> = reused
        .nodes
        .iter()
        .flat_map(|n| n.members.iter().map(String::as_str))
        .collect();
    assert_eq!(
        reused_stats.total_memberships,
        uncached_stats.total_memberships
    );
    assert!(
        reused_stats.total_memberships > distinct_subjects.len(),
        "expected cross-level memberships ({}) > distinct subjects ({})",
        reused_stats.total_memberships,
        distinct_subjects.len()
    );
    assert_eq!(
        uncached_stats.subject_reads,
        uncached_stats.total_memberships
    );
    assert_eq!(
        reused_stats.subject_reads,
        distinct_subjects.len(),
        "each distinct subject must be fetched exactly once: {reused_stats:?}"
    );
    assert_eq!(
        reused_stats.cache_hits,
        reused_stats.total_memberships - distinct_subjects.len(),
        "every repeated membership across levels must hit the cache: {reused_stats:?}"
    );
    assert!(reused_stats.peak_cache_bytes > 0);

    // Verify least named reifier selection across graphs on both leaf and parent facts,
    // and confirm unprojected background graph facts never leaked in.
    let mut saw_least_bridge_reifier = false;
    let mut saw_least_leaf_reifier = false;
    let mut saw_extra_only_reifier = false;
    for n in &reused.nodes {
        assert!(
            n.facts.len() <= 6,
            "truncation limit must hold for every community"
        );
        for f in &n.facts {
            assert_ne!(
                f.p, "<http://ex/secret>",
                "unprojected background graph must not be read"
            );
            if f.s == "<http://ex/a0>" && f.p == "<http://ex/near>" && f.o == "<http://ex/b0>" {
                assert_eq!(f.reifier.as_deref(), Some("<http://ex/reifier/a-least>"));
                saw_least_bridge_reifier = true;
            }
            if f.s == "<http://ex/a0>" && f.p == "<http://ex/knows>" && f.o == "<http://ex/a1>" {
                assert_eq!(f.reifier.as_deref(), Some("<http://ex/reifier/a-leaf>"));
                saw_least_leaf_reifier = true;
            }
            if f.s == "<http://ex/c0>" && f.p == "<http://ex/near>" && f.o == "<http://ex/d0>" {
                assert_eq!(
                    f.reifier.as_deref(),
                    Some("<http://ex/reifier/c-only-extra>")
                );
                saw_extra_only_reifier = true;
            }
        }
    }
    assert!(
        saw_least_bridge_reifier && saw_least_leaf_reifier && saw_extra_only_reifier,
        "expected reified facts to be verified across leaf and parent levels"
    );
}

/// EXT-13 budget & pool test: retained subject-fact cache bytes are pre-admitted and
/// charged against the run's byte allowance, `query_memory_bytes`, and the server
/// `QueryPool`, cleanly evicting or falling back without changing output or leaking grants.
#[test]
fn prepare_subject_fact_cache_respects_budget_evicts_and_falls_back_cleanly() {
    const EXTRA: &str = "urn:g:extra";
    const UNPROJECTED: &str = "urn:g:background";

    let dir = tempfile::tempdir().unwrap();
    let st = Arc::new(
        crate::state::AppState::with_memory(
            dir.path(),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
            Some(16 << 20),
        )
        .unwrap(),
    );
    let pool = st.catalog.pool().expect("query pool configured").clone();
    let ds = st.attach("org", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            multilevel_reifier_trig(EXTRA, UNPROJECTED).into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();

    let s = settings(json!({
        "projection": { "graphs": [ORG, EXTRA] },
        "levels": 3,
        "resolution": 0.5,
        "minCommunitySize": 2,
        "maxFactsPerCommunity": 6
    }));
    let principal = Principal::local();
    let previous = BuildState::default();

    let make_run = |limits: Limits| Run {
        st: &st,
        ds: ds.clone(),
        settings: s.clone(),
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "budget-test".into(),
        cancel: Arc::new(AtomicBool::new(false)),
        limits,
    };

    let uncached = make_run(Limits::default())
        .prepare_uncached_reference(&principal, &previous, None)
        .unwrap();
    let distinct_subjects: BTreeSet<&str> = uncached
        .nodes
        .iter()
        .flat_map(|n| n.members.iter().map(String::as_str))
        .collect();

    // 1. Uncontended pooled run: reuses all subjects and releases all pool credit on drop.
    let mut pooled_stats = SubjectFactStats::default();
    let pooled = make_run(Limits::default())
        .prepare_with_cache(&principal, &previous, None, Some(&mut pooled_stats))
        .unwrap();
    assert_prepared_eq(&pooled, &uncached);
    assert_eq!(pooled_stats.subject_reads, distinct_subjects.len());
    assert!(pooled_stats.peak_cache_bytes > 0);
    assert_eq!(
        pool.granted(),
        0,
        "subject-fact cache must release all query pool grants after prepare"
    );

    // 2. Tight `Run.limits.bytes` (one third of peak): caps retained bytes, triggers eviction
    //    or budget skipping, falls back to re-reading evicted subjects, and matches output.
    let tight_cap = (pooled_stats.peak_cache_bytes / 3).max(512);
    let mut tight_stats = SubjectFactStats::default();
    let tight = make_run(Limits {
        bytes: tight_cap,
        ..Limits::default()
    })
    .prepare_with_cache(&principal, &previous, None, Some(&mut tight_stats))
    .unwrap();
    assert_prepared_eq(&tight, &uncached);
    assert!(
        tight_stats.peak_cache_bytes <= tight_cap,
        "peak retained bytes {} exceeded cap {tight_cap}",
        tight_stats.peak_cache_bytes
    );
    assert!(
        tight_stats.evictions > 0 || tight_stats.skipped_for_budget > 0,
        "expected tight budget to evict or skip caching: {tight_stats:?}"
    );
    assert!(
        tight_stats.subject_reads > distinct_subjects.len()
            && tight_stats.subject_reads <= tight_stats.total_memberships,
        "expected partial fallback reads under tight cap: {tight_stats:?}"
    );
    assert_eq!(pool.granted(), 0);

    // 3. Zero budget (`Run.limits.bytes = 0`): clean full fallback with zero cached bytes.
    let mut zero_stats = SubjectFactStats::default();
    let zero = make_run(Limits {
        bytes: 0,
        ..Limits::default()
    })
    .prepare_with_cache(&principal, &previous, None, Some(&mut zero_stats))
    .unwrap();
    assert_prepared_eq(&zero, &uncached);
    assert_eq!(zero_stats.peak_cache_bytes, 0);
    assert_eq!(zero_stats.cache_hits, 0);
    assert_eq!(zero_stats.subject_reads, zero_stats.total_memberships);
    assert_eq!(pool.granted(), 0);

    // 4. `opts.max_memory_bytes` (from `st.limits.query_memory_bytes`) bounds the cache cap.
    let q_opts = QueryOptions {
        max_memory_bytes: Some(tight_cap),
        ..Default::default()
    };
    assert_eq!(
        subject_cache_base_limit(&Limits::default(), &q_opts, None, None),
        tight_cap
    );

    // 5. Contended pool: hold 12 MiB of the 16 MiB pool so only 4 MiB remains; prepare
    //    shares a single granule cleanly, matches uncached output, and releases its grant.
    let hog = pool.try_grant(12 << 20).expect("hold 12 MiB of pool");
    let mut contended_stats = SubjectFactStats::default();
    let contended = make_run(Limits::default())
        .prepare_with_cache(&principal, &previous, None, Some(&mut contended_stats))
        .unwrap();
    assert_prepared_eq(&contended, &uncached);
    assert_eq!(
        pool.granted(),
        12 << 20,
        "prepare must release all of its own pool granules under contention"
    );
    drop(hog);
    assert_eq!(pool.granted(), 0);

    // 6. Real fact-query `ServerMemory` retry while the cache holds a live charge:
    //    an 8 MiB (2-granule) pool with a 4-component 2-level forest where Leaves D, C, B
    //    each hold ~750 KiB of facts (staying strictly inside granule 1 without any
    //    post-query trim; ~2.25 MiB cached) and Leaf A holds 2,250 KiB (~2.2 MiB). After
    //    Leaf B finishes, a build hook hogs granule 2 so 0 free granules remain. Leaf A's
    //    2,250 KiB (~2.2 MiB) fact query pushes the shared grant past 4 MiB ->
    //    `BudgetExceeded(ServerMemory)` -> `populate_community_facts` clears and disables
    //    the cache (`pool_refusals >= 1`, `evictions >= 6`), retries Leaf A cleanly inside
    //    granule 1, finishes all roots uncached, matches uncached output exactly, and
    //    leaks 0 pool bytes.
    {
        use sparkles::sparql::pool::GRANULE;
        use std::sync::Mutex;

        let retry_dir = tempfile::tempdir().unwrap();
        let retry_st = Arc::new(
            crate::state::AppState::with_memory(
                retry_dir.path(),
                sparkles::store::StoreOptions::default(),
                Duration::from_secs(30),
                Some(2 * GRANULE),
            )
            .unwrap(),
        );
        let retry_pool = retry_st.catalog.pool().expect("8 MiB query pool").clone();
        let retry_ds = retry_st.attach("retry", DbType::Mem, None).unwrap();

        // Components b, c, d: 2 subjects x 3 facts x 125 KiB (~750 KiB each, ~2.2 MiB total).
        // Component a: 2 subjects x 9 facts x 125 KiB (2,250 KiB, ~2.2 MiB), so querying
        // Leaf A while Leaves D+C+B hold ~2.2 MiB pushes the shared 4 MiB granule past
        // capacity, whereas retrying Leaf A alone after `clear_and_disable` fits cleanly
        // inside granule 1.
        let big = "x".repeat(125 * 1024);
        let mut trig = format!("<{ORG}> {{\n");
        for (comp, per_subj) in [("a", 9usize), ("b", 3), ("c", 3), ("d", 3)] {
            for s in 0..2 {
                for j in 0..per_subj {
                    trig.push_str(&format!(
                        "<http://ex/{comp}{s}> <http://ex/blob{j}> \"{comp}{s}-{j}-{big}\" .\n"
                    ));
                }
            }
        }
        trig.push_str("}\n");
        retry_ds
            .store
            .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
            .unwrap();

        let mk_node = |iri: &str,
                       depth: u32,
                       parent: Option<usize>,
                       children: Vec<usize>,
                       members: Vec<&str>| Node {
            iri: iri.into(),
            depth,
            parent,
            children,
            members: members.into_iter().map(String::from).collect(),
            inherited: None,
            fact_count: 0,
            facts: Vec::new(),
            digests: Vec::new(),
        };
        // Traversal order is reversed: 7 (Leaf D) -> 6 (Leaf C) -> 5 (Leaf B) -> 4 (Leaf A) -> 3..0 (Roots).
        let template = vec![
            mk_node(
                "urn:c:root-a",
                0,
                None,
                vec![4],
                vec!["<http://ex/a0>", "<http://ex/a1>"],
            ),
            mk_node(
                "urn:c:root-b",
                0,
                None,
                vec![5],
                vec!["<http://ex/b0>", "<http://ex/b1>"],
            ),
            mk_node(
                "urn:c:root-c",
                0,
                None,
                vec![6],
                vec!["<http://ex/c0>", "<http://ex/c1>"],
            ),
            mk_node(
                "urn:c:root-d",
                0,
                None,
                vec![7],
                vec!["<http://ex/d0>", "<http://ex/d1>"],
            ),
            mk_node(
                "urn:c:leaf-a",
                1,
                Some(0),
                vec![],
                vec!["<http://ex/a0>", "<http://ex/a1>"],
            ),
            mk_node(
                "urn:c:leaf-b",
                1,
                Some(1),
                vec![],
                vec!["<http://ex/b0>", "<http://ex/b1>"],
            ),
            mk_node(
                "urn:c:leaf-c",
                1,
                Some(2),
                vec![],
                vec!["<http://ex/c0>", "<http://ex/c1>"],
            ),
            mk_node(
                "urn:c:leaf-d",
                1,
                Some(3),
                vec![],
                vec!["<http://ex/d0>", "<http://ex/d1>"],
            ),
        ];

        let retry_settings = settings(json!({
            "projection": { "graphs": [ORG] },
            "maxFactsPerCommunity": 20
        }));
        let retry_run = Run {
            st: &retry_st,
            ds: retry_ds.clone(),
            settings: retry_settings,
            mode: Mode::Build,
            confirmed: true,
            task: None,
            task_id: "pool-retry".into(),
            cancel: Arc::new(AtomicBool::new(false)),
            limits: Limits::default(),
        };
        let view = BuildView::Snapshot(retry_ds.store.snapshot());
        let opts = retry_ds.dataset.query_options();
        let graphs = vec![format!("<{ORG}>")];

        let mut uncached_nodes = template.clone();
        let mut uncached_retry_stats = SubjectFactStats::default();
        retry_run
            .populate_community_facts_uncached_reference(
                &view,
                &opts,
                &graphs,
                None,
                &mut None,
                &mut uncached_nodes,
                Some(&mut uncached_retry_stats),
            )
            .unwrap();
        assert_eq!(retry_pool.granted(), 0);

        // After Leaves D, C, B cache ~2.2 MiB inside granule 1 (without trimming), hog
        // granule 2 so Leaf A's 2,250 KiB (~2.2 MiB) fact query fails with
        // `BudgetExceeded(ServerMemory)` and triggers `cache.clear_and_disable()` +
        // uncached retry.
        let step_counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let held_hog = Arc::new(Mutex::new(None));
        let step_cb = step_counter.clone();
        let hog_cb = held_hog.clone();
        let pool_cb = retry_pool.clone();
        let _hook = set_build_hook(move |point, name| {
            if point == BuildHookPoint::PrepareAfterCommunity && name == "retry" {
                let done = step_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if done == 3 {
                    assert_eq!(
                        pool_cb.granted(),
                        GRANULE,
                        "Leaves D + C + B cache should stay strictly inside one 4 MiB granule"
                    );
                    let g = pool_cb
                        .try_grant(GRANULE)
                        .expect("hog second 4 MiB granule to exhaust pool");
                    *hog_cb.lock().unwrap() = Some(g);
                }
            }
        });

        let mut retry_nodes = template.clone();
        let mut retry_stats = SubjectFactStats::default();
        retry_run
            .populate_community_facts(
                &view,
                &opts,
                &graphs,
                None,
                &mut None,
                &mut retry_nodes,
                None,
                Some(&mut retry_stats),
            )
            .unwrap();

        let snap = |nodes: &[Node]| -> Vec<NodeSnapshot> {
            nodes
                .iter()
                .map(|n| NodeSnapshot {
                    depth: n.depth,
                    parent: n.parent,
                    children: n.children.clone(),
                    members: n.members.clone(),
                    fact_count: n.fact_count,
                    facts: n.facts.clone(),
                    digests: n.digests.clone(),
                })
                .collect()
        };
        assert_eq!(snap(&retry_nodes), snap(&uncached_nodes));
        assert!(
            retry_stats.pool_refusals >= 1,
            "expected real ServerMemory fact-query retry refusal: {retry_stats:?}"
        );
        assert!(
            retry_stats.evictions >= 6,
            "expected clear_and_disable to evict the 6 cached leaf subjects: {retry_stats:?}"
        );
        assert_eq!(
            retry_stats.query_chunks,
            uncached_retry_stats.query_chunks + 1,
            "query_chunks must count both the failed Leaf A query and its retry: {retry_stats:?}"
        );
        assert_eq!(
            retry_stats.subject_reads,
            uncached_retry_stats.subject_reads + 2,
            "subject_reads must count both the failed Leaf A subjects and their retry: {retry_stats:?}"
        );
        assert_eq!(
            retry_pool.granted(),
            GRANULE,
            "only the external hog granule may remain granted after populate_community_facts"
        );
        drop(held_hog.lock().unwrap().take());
        drop(_hook);
        assert_eq!(retry_pool.granted(), 0);

        // 7. R3-2 inactive-cache regression with a competing pool request between
        //    communities: ordinary fact reads must NOT trim the shared snapshot grant's
        //    headroom back to 0 between communities, so a competing caller cannot steal
        //    the prepare run's held granule before the next community executes.
        let inactive_step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let competitor_hog = Arc::new(Mutex::new(None));
        let step_cb2 = inactive_step.clone();
        let hog_cb2 = competitor_hog.clone();
        let pool_cb2 = retry_pool.clone();
        let _inactive_hook = set_build_hook(move |point, name| {
            if point == BuildHookPoint::PrepareAfterCommunity && name == "retry" {
                let done = step_cb2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if done == 1 {
                    assert_eq!(
                        pool_cb2.granted(),
                        GRANULE,
                        "ordinary inactive fact read must preserve its shared grant granule"
                    );
                    let g = pool_cb2
                        .try_grant(GRANULE)
                        .expect("competitor takes only the remaining free granule");
                    *hog_cb2.lock().unwrap() = Some(g);
                }
            }
        });

        let mut inactive_nodes = vec![template[7].clone(), template[6].clone()];
        retry_run
            .populate_community_facts(
                &view,
                &opts,
                &graphs,
                None,
                &mut None,
                &mut inactive_nodes,
                Some(0),
                None,
            )
            .unwrap();
        assert_eq!(retry_pool.granted(), GRANULE);
        drop(competitor_hog.lock().unwrap().take());
        drop(_inactive_hook);
        assert_eq!(retry_pool.granted(), 0);
    }
}

/// EXT-13 review-policy differential test: cross-level subject-fact reuse under an active
/// review policy preserves output-only origin filtering, policy-dependent fact digests,
/// least named reifier across ordinary + output graphs, and evidence claims across both
/// full reuse and tight-budget eviction.
#[test]
fn prepare_reuses_subject_facts_under_review_policy_differential() {
    use oxrdf::{Literal, NamedNode, Triple};
    use sparkles::access::GraphAccess;
    use sparkles::evidence::{
        self, ClaimInput, ClaimKind, ConflictMode, DecisionInput, Disposition, EvidenceInput,
        Polarity, Policy, ProposeOptions, RecordKey, RecordRef, RecordVersion, ReviewOptions,
        Settings, Sha256Digest, SourceContent, SourceRevisionInput,
    };
    use sparkles::task::Control;

    const SOURCES: &str = "urn:ev:sources";
    const CLAIMS: &str = "urn:ev:claims";
    const HIDDEN_CLAIMS: &str = "urn:ev:hidden-claims";
    const DECISIONS: &str = "urn:ev:decisions";
    const SUPPORTS: &str = "urn:ev:supports";
    const ACCEPTED: &str = "urn:ev:accepted";

    let iri = |s: &str| NamedNode::new(s).unwrap();
    let ex = |local: &str| iri(&format!("http://ex/{local}"));
    let sha = |t: &str| Sha256Digest::of_bytes(t.as_bytes(), &Control::none()).unwrap();
    let all = || Some(Arc::new(GraphAccess::all()));

    let st = Arc::new(
        crate::configure_builder(crate::state::AppStateBuilder::standalone(
            Default::default(),
            Duration::from_secs(30),
        ))
        .build_standalone(),
    );
    let ds = st.attach("ev", DbType::Mem, None).unwrap();
    let prep = sparkles::access::Preparation::new(Control::none(), 64 << 20).unwrap();
    ds.dataset
        .store()
        .activate_memory_configuration_history(&prep)
        .unwrap();
    drop(prep);

    let ev_settings = Settings {
        enabled: true,
        source_records: vec![SOURCES.into()],
        proposals: vec![CLAIMS.into(), HIDDEN_CLAIMS.into()],
        decisions: vec![DECISIONS.into()],
        supports: vec![SUPPORTS.into()],
        projections: vec![ACCEPTED.into()],
        policies: [(
            "main".into(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: vec![],
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec![SOURCES.into(), CLAIMS.into(), HIDDEN_CLAIMS.into()],
                decisions: DECISIONS.into(),
                supports: SUPPORTS.into(),
                output: ACCEPTED.into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    evidence::configure(&ds.dataset, &ev_settings, &Control::none()).unwrap();

    // Load 4 clusters in 2 pairs into ORG so we get a multi-level hierarchy, plus
    // a dual-graph triple (ORG + ACCEPTED) and competing reifiers.
    let mut trig = format!("<{ORG}> {{\n");
    for c in ["a", "b", "c", "d"] {
        for i in 0..5 {
            for j in (i + 1)..5 {
                trig.push_str(&format!(
                    "<http://ex/{c}{i}> <http://ex/knows> <http://ex/{c}{j}> .\n"
                ));
            }
        }
    }
    for (x, y) in [("a", "b"), ("c", "d")] {
        for i in 0..3 {
            trig.push_str(&format!(
                "<http://ex/{x}{i}> <http://ex/near> <http://ex/{y}{i}> .\n"
            ));
        }
    }
    trig.push_str("<http://ex/b4> <http://ex/far> <http://ex/c4> .\n");
    // Dual-graph fact also present in ORG (so even with a hidden claim it stays visible).
    trig.push_str("<http://ex/a0> <http://ex/dual> <http://ex/b0> .\n");
    trig.push_str("}\n");
    ds.store
        .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();

    let propose_and_accept = |proposal_graph: &str, source_tag: &str, proposition: Triple| {
        let rk = |k: &str| RecordKey::new(k).unwrap();
        let input = EvidenceInput {
            revisions: vec![SourceRevisionInput {
                version: RecordVersion::V1,
                key: rk("rev"),
                source: iri(&format!("urn:source:{source_tag}")),
                source_key: rk(source_tag),
                upstream_version: None,
                content: SourceContent::MetadataOnly {
                    digest: sha(source_tag),
                },
                metadata: Default::default(),
                times: Default::default(),
                lineage: Default::default(),
                was_revision_of: None,
            }],
            claims: vec![ClaimInput {
                version: RecordVersion::V1,
                key: rk("claim"),
                occurrence_key: rk("c"),
                revision: RecordRef::Local(rk("rev")),
                proposition,
                kind: ClaimKind::Reported,
                polarity: Polarity::Positive,
                attributed_author: iri("urn:publisher"),
                scope: Default::default(),
                confidence: Default::default(),
                validity: None,
            }],
            ..Default::default()
        };
        let mut po = ProposeOptions::new(iri("urn:principal:importer"));
        po.proposal_graph = Some(iri(proposal_graph));
        let proposed = evidence::propose(
            None,
            &ds.dataset,
            &ds.dataset,
            &input,
            &po,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap();
        let rec = proposed.records.iter().find(|r| r.key == "claim").unwrap();
        let mut ro = ReviewOptions::new(iri("urn:principal:reviewer"));
        ro.if_head = Some(ds.store.head_commit().seq);
        evidence::review(
            None,
            &ds.dataset,
            &ds.dataset,
            "main",
            1,
            &[DecisionInput {
                key: "d".into(),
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
    };

    // 1. Output-only triple WITH a visible accepted claim (must be kept with policy digest).
    propose_and_accept(
        CLAIMS,
        "vis-bridge",
        Triple::new(ex("a1"), ex("evBridge"), ex("b1")),
    );
    propose_and_accept(
        CLAIMS,
        "vis-leaf",
        Triple::new(ex("a0"), ex("evNote"), Literal::new_simple_literal("cited")),
    );
    // 2. Output-only triple whose accepted claim lives in HIDDEN_CLAIMS (must be excluded
    //    for a principal that cannot read HIDDEN_CLAIMS!).
    propose_and_accept(
        HIDDEN_CLAIMS,
        "hidden-only",
        Triple::new(ex("a2"), ex("evHiddenOnly"), ex("b2")),
    );
    // 3. Dual-graph triple (in ORG AND ACCEPTED) whose accepted claim is in HIDDEN_CLAIMS
    //    (must remain visible as an ordinary fact because `!o.only_output`!).
    propose_and_accept(
        HIDDEN_CLAIMS,
        "hidden-dual",
        Triple::new(ex("a0"), ex("dual"), ex("b0")),
    );

    // Restrict the principal so it reads everything EXCEPT HIDDEN_CLAIMS.
    let principal = Principal::local().hiding_graphs(&[HIDDEN_CLAIMS.to_string()]);

    let s = settings(json!({
        "projection": { "graphs": [ORG] },
        "levels": 3,
        "resolution": 0.5,
        "minCommunitySize": 2,
        "reviewPolicy": "main"
    }));
    let previous = BuildState::default();
    let make_run = |limits: Limits| Run {
        st: &st,
        ds: ds.clone(),
        settings: s.clone(),
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "ev-diff".into(),
        cancel: Arc::new(AtomicBool::new(false)),
        limits,
    };

    let mut uncached_stats = SubjectFactStats::default();
    let uncached = make_run(Limits::default())
        .prepare_uncached_reference(&principal, &previous, Some(&mut uncached_stats))
        .unwrap();

    let mut reused_stats = SubjectFactStats::default();
    let reused = make_run(Limits::default())
        .prepare_with_cache(&principal, &previous, None, Some(&mut reused_stats))
        .unwrap();

    assert_prepared_eq(&reused, &uncached);

    // Verify multi-level reuse happened under the review policy.
    let distinct_subjects: BTreeSet<&str> = reused
        .nodes
        .iter()
        .flat_map(|n| n.members.iter().map(String::as_str))
        .collect();
    assert!(reused_stats.total_memberships > distinct_subjects.len());
    assert_eq!(reused_stats.subject_reads, distinct_subjects.len());
    assert_eq!(
        reused_stats.cache_hits,
        reused_stats.total_memberships - distinct_subjects.len()
    );

    // Verify exact policy-dependent origin filtering across both leaf and parent levels.
    let all_facts: Vec<&Fact> = reused.nodes.iter().flat_map(|n| n.facts.iter()).collect();
    assert!(
        all_facts
            .iter()
            .any(|f| f.p == "<http://ex/evBridge>" && f.s == "<http://ex/a1>"),
        "visible output-only inter-child bridge must be kept"
    );
    assert!(
        all_facts
            .iter()
            .any(|f| f.p == "<http://ex/evNote>" && f.s == "<http://ex/a0>"),
        "visible output-only leaf fact must be kept"
    );
    assert!(
        !all_facts.iter().any(|f| f.p == "<http://ex/evHiddenOnly>"),
        "hidden output-only fact must be excluded across every level"
    );
    assert!(
        all_facts
            .iter()
            .any(|f| f.p == "<http://ex/dual>" && f.s == "<http://ex/a0>"),
        "dual-graph fact present in ORG must remain visible even when its claim is hidden"
    );

    // Also verify tight cache cap under review policy produces identical output & evidence.
    let mut tight_stats = SubjectFactStats::default();
    let tight = make_run(Limits::default())
        .prepare_with_cache(
            &principal,
            &previous,
            Some((reused_stats.peak_cache_bytes / 3).max(512)),
            Some(&mut tight_stats),
        )
        .unwrap();
    assert_prepared_eq(&tight, &uncached);
    assert!(tight_stats.evictions > 0 || tight_stats.skipped_for_budget > 0);
}

/// EXT-13 explicit 3-level folded-member + zero-fact-subject differential test: verifies
/// leaves, folded members at multiple levels, inter-child edges, edges to folded members,
/// zero-fact subjects, deterministic truncation, and Belady eviction match uncached output.
#[test]
fn prepare_populate_community_facts_handles_folded_nodes_and_zero_fact_subjects() {
    const G2: &str = "urn:g:g2";
    let st = Arc::new(
        crate::configure_builder(crate::state::AppStateBuilder::standalone(
            Default::default(),
            Duration::from_secs(30),
        ))
        .build_standalone(),
    );
    let ds = st.attach("org", DbType::Mem, None).unwrap();
    let trig = format!(
        r#"
<{ORG}> {{
  <http://ex/n0> <http://ex/knows> <http://ex/n1> .
  <http://ex/n0> <http://ex/knows> <http://ex/n2> .
  <http://ex/n0> <http://ex/aToFolded> <http://ex/f1> .
  <http://ex/n0> <http://ex/note> "n0-a" .
  <http://ex/n0> <http://ex/note> "n0-b" .
  <http://ex/n1> <http://ex/knows> <http://ex/n3> .
  <http://ex/n2> <http://ex/knows> <http://ex/n3> .
  <http://ex/n2> <http://ex/toRootFolded> <http://ex/f0> .
  <http://ex/f1> <http://ex/foldedNote> "folded-1" .
  <http://ex/f1> <http://ex/foldedEdge> <http://ex/n1> .
  <http://ex/f0> <http://ex/rootFoldedNote> "folded-0" .
  <http://ex/reifier/z> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/n0> <http://ex/aToFolded> <http://ex/f1> )>> .
}}
<{G2}> {{
  <http://ex/n0> <http://ex/aToFolded> <http://ex/f1> .
  <http://ex/reifier/a> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( <http://ex/n0> <http://ex/aToFolded> <http://ex/f1> )>> .
}}
"#
    );
    ds.store
        .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();

    // 3-level hierarchy:
    //   0 (depth 0, root): children [1, 2], folded [<http://ex/f0>, <http://ex/empty_root>]
    //   1 (depth 1, parent): children [3, 4], folded [<http://ex/f1>]
    //   2 (depth 1, leaf): [<http://ex/n3>, <http://ex/empty_shared>]
    //   3 (depth 2, leaf): [<http://ex/n0>, <http://ex/n1>]
    //   4 (depth 2, leaf): [<http://ex/n2>]
    let mk_node = |iri: &str,
                   depth: u32,
                   parent: Option<usize>,
                   children: Vec<usize>,
                   mut members: Vec<&str>| {
        members.sort();
        members.dedup();
        Node {
            iri: iri.into(),
            depth,
            parent,
            children,
            members: members.into_iter().map(String::from).collect(),
            inherited: None,
            fact_count: 0,
            facts: Vec::new(),
            digests: Vec::new(),
        }
    };
    let template = vec![
        mk_node(
            "urn:c:0",
            0,
            None,
            vec![1, 2],
            vec![
                "<http://ex/n0>",
                "<http://ex/n1>",
                "<http://ex/n2>",
                "<http://ex/n3>",
                "<http://ex/f0>",
                "<http://ex/f1>",
                "<http://ex/empty_shared>",
                "<http://ex/empty_root>",
            ],
        ),
        mk_node(
            "urn:c:1",
            1,
            Some(0),
            vec![3, 4],
            vec![
                "<http://ex/n0>",
                "<http://ex/n1>",
                "<http://ex/n2>",
                "<http://ex/f1>",
            ],
        ),
        mk_node(
            "urn:c:2",
            1,
            Some(0),
            vec![],
            vec!["<http://ex/n3>", "<http://ex/empty_shared>"],
        ),
        mk_node(
            "urn:c:3",
            2,
            Some(1),
            vec![],
            vec!["<http://ex/n0>", "<http://ex/n1>"],
        ),
        mk_node("urn:c:4", 2, Some(1), vec![], vec!["<http://ex/n2>"]),
    ];

    let s = settings(json!({
        "projection": { "graphs": [ORG, G2] },
        "maxFactsPerCommunity": 3
    }));
    let run_ctx = Run {
        st: &st,
        ds: ds.clone(),
        settings: s,
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "folded-diff".into(),
        cancel: Arc::new(AtomicBool::new(false)),
        limits: Limits::default(),
    };
    let view = BuildView::Snapshot(ds.store.snapshot());
    let opts = QueryOptions::default();
    let graphs = vec![format!("<{ORG}>"), format!("<{G2}>")];

    let mut uncached_nodes = template.clone();
    let mut uncached_stats = SubjectFactStats::default();
    run_ctx
        .populate_community_facts_uncached_reference(
            &view,
            &opts,
            &graphs,
            None,
            &mut None,
            &mut uncached_nodes,
            Some(&mut uncached_stats),
        )
        .unwrap();

    let mut reused_nodes = template.clone();
    let mut reused_stats = SubjectFactStats::default();
    run_ctx
        .populate_community_facts(
            &view,
            &opts,
            &graphs,
            None,
            &mut None,
            &mut reused_nodes,
            None,
            Some(&mut reused_stats),
        )
        .unwrap();

    let snap = |nodes: &[Node]| -> Vec<NodeSnapshot> {
        nodes
            .iter()
            .map(|n| NodeSnapshot {
                depth: n.depth,
                parent: n.parent,
                children: n.children.clone(),
                members: n.members.clone(),
                fact_count: n.fact_count,
                facts: n.facts.clone(),
                digests: n.digests.clone(),
            })
            .collect()
    };

    assert_eq!(snap(&reused_nodes), snap(&uncached_nodes));
    // 8 distinct subjects across 17 total memberships across 3 levels (including zero-fact subjects).
    assert_eq!(reused_stats.total_memberships, 17);
    assert_eq!(uncached_stats.subject_reads, 17);
    assert_eq!(reused_stats.subject_reads, 8);
    assert_eq!(reused_stats.cache_hits, 9);
    // Verify parent 1 kept its folded member's facts + child-to-folded edge with least
    // reifier <a>, while deterministically truncating `<http://ex/knows>` under max=3.
    assert!(
        reused_nodes[1].facts.iter().any(|f| {
            f.s == "<http://ex/n0>"
                && f.p == "<http://ex/aToFolded>"
                && f.o == "<http://ex/f1>"
                && f.reifier.as_deref() == Some("<http://ex/reifier/a>")
        }),
        "parent 1 must preserve child-to-folded edge and least named reifier: {:?}",
        reused_nodes[1].facts
    );
    assert!(
        !reused_nodes[1]
            .facts
            .iter()
            .any(|f| f.p == "<http://ex/knows>" && f.o == "<http://ex/n2>"),
        "parent 1 must deterministically truncate lexicographically larger inter-child edge: {:?}",
        reused_nodes[1].facts
    );
    assert!(
        reused_nodes[1]
            .facts
            .iter()
            .any(|f| f.s == "<http://ex/f1>"),
        "parent 1 must include its folded member's own facts: {:?}",
        reused_nodes[1].facts
    );
    assert!(
        reused_nodes[0]
            .facts
            .iter()
            .any(|f| f.s == "<http://ex/f0>"),
        "root must include its folded member's own facts: {:?}",
        reused_nodes[0].facts
    );

    // Also verify tight cap (two-thirds of unconstrained peak) produces exact same snapshots
    // while keeping the schedule active and triggering eviction or budget skipping.
    let tight_cap = (reused_stats.peak_cache_bytes * 2 / 3).max(1200);
    assert!(
        tight_cap < reused_stats.peak_cache_bytes,
        "tight cap ({tight_cap}) must sit below unconstrained peak ({})",
        reused_stats.peak_cache_bytes
    );
    let mut tight_nodes = template;
    let mut tight_stats = SubjectFactStats::default();
    run_ctx
        .populate_community_facts(
            &view,
            &opts,
            &graphs,
            None,
            &mut None,
            &mut tight_nodes,
            Some(tight_cap),
            Some(&mut tight_stats),
        )
        .unwrap();
    assert_eq!(snap(&tight_nodes), snap(&uncached_nodes));
    assert!(tight_stats.peak_cache_bytes <= tight_cap);
    assert!(tight_stats.evictions > 0 || tight_stats.skipped_for_budget > 0);
}

/// R2-1 / R1-1 teardown, flat-slot accounting, and churn test: verifies pre-admission of
/// schedule + flat slot array bytes (including fallback when too small), zero-tombstone
/// repeated deletion-and-reinsertion churn under a tight cap and live `PoolGrant`,
/// drop-before-release on `clear_and_disable` and `Drop`, and borrowed `missing_chunks`.
#[test]
fn subject_fact_cache_tracks_backing_capacity_and_drops_before_release() {
    use sparkles::sparql::pool::QueryPool;

    let pool = QueryPool::new(16 << 20);
    let ok = || Ok(());
    let mk_node = |depth: u32, members: Vec<&str>| Node {
        iri: format!("urn:c:{depth}"),
        depth,
        parent: None,
        children: Vec::new(),
        members: members.into_iter().map(String::from).collect(),
        inherited: None,
        fact_count: 0,
        facts: Vec::new(),
        digests: Vec::new(),
    };
    let nodes = vec![
        mk_node(
            0,
            vec![
                "<http://ex/a>",
                "<http://ex/b>",
                "<http://ex/c>",
                "<http://ex/one_shot>",
            ],
        ),
        mk_node(1, vec!["<http://ex/a>", "<http://ex/b>", "<http://ex/c>"]),
    ];
    let order = vec![1, 0];

    // 1. Schedule pre-admission fallback when budget cannot fit temporary/retained schedule.
    {
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        cache.init_schedule(&nodes, &order, 16, &ok).unwrap();
        assert!(!cache.is_active(), "tiny budget must fall back to uncached");
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(grant.used(), 0);
    }
    assert_eq!(pool.granted(), 0);

    // 2. Single-level / no-reuse nodes skip schedule retention completely.
    {
        let single = vec![mk_node(0, vec!["<http://ex/a>", "<http://ex/b>"])];
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        cache.init_schedule(&single, &[0], 1 << 20, &ok).unwrap();
        assert!(!cache.is_active(), "single-level hierarchy needs no cache");
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(grant.used(), 0);
    }
    assert_eq!(pool.granted(), 0);

    // 3. Multi-level schedule skips one-shot subjects, pre-admits the flat slot array in
    //    `schedule_bytes`, and frees everything cleanly on `clear_and_disable`.
    {
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        cache.init_schedule(&nodes, &order, 1 << 20, &ok).unwrap();
        assert!(cache.is_active());
        assert!(
            cache.subject_id("<http://ex/one_shot>").is_none(),
            "one-shot subjects must be omitted from the schedule"
        );
        assert_eq!(cache.entries.len(), 3);
        assert!(cache.schedule_bytes > 0);
        assert_eq!(grant.used(), cache.used_bytes());

        let mk_fact = |s: &str, i: usize| Fact {
            s: s.to_string(),
            p: "<http://ex/p>".to_string(),
            o: format!("\"val-{i}\""),
            reifier: None,
        };
        for (idx, s) in ["<http://ex/a>", "<http://ex/b>", "<http://ex/c>"]
            .iter()
            .enumerate()
        {
            let id = cache.subject_id(s).unwrap();
            cache
                .admit_id(id, vec![mk_fact(s, idx)], 1, 1 << 20, &ok)
                .unwrap();
        }
        assert_eq!(cache.live_entries, 3);
        assert!(cache.payload_bytes > 0);
        assert_eq!(
            cache.used_bytes(),
            cache.schedule_bytes + cache.payload_bytes
        );
        assert_eq!(grant.used(), cache.used_bytes());

        // Removing an entry drops its payload credit while keeping the pre-admitted flat
        // slot array unchanged in `schedule_bytes`.
        let sched_before = cache.schedule_bytes;
        let payload_before = cache.payload_bytes;
        let id_a = cache.subject_id("<http://ex/a>").unwrap();
        cache.remove_id(id_a);
        assert_eq!(cache.live_entries, 2);
        assert!(cache.payload_bytes < payload_before);
        assert_eq!(cache.schedule_bytes, sched_before);
        assert_eq!(
            cache.used_bytes(),
            cache.schedule_bytes + cache.payload_bytes
        );
        assert_eq!(grant.used(), cache.used_bytes());

        // `clear_and_disable` replaces/drops containers and releases 100% of credit.
        cache.clear_and_disable();
        assert_eq!(cache.entries.capacity(), 0);
        assert_eq!(cache.live_entries, 0);
        assert_eq!(cache.payload_bytes, 0);
        assert_eq!(cache.schedule_bytes, 0);
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(grant.used(), 0);
        assert_eq!(pool.granted(), 0);
    }
    assert_eq!(pool.granted(), 0);

    // 4. R2-1 deletion-and-reinsertion churn under a tight byte cap and live `PoolGrant`:
    //    repeatedly inserting, removing, and reinserting across 64 flat slots never grows
    //    the backing container, never triggers rollback/reconciliation drift, and keeps
    //    `used_bytes == schedule_bytes + payload_bytes <= tight_cap` and
    //    `grant.used() == used_bytes` at every single step.
    {
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        assert!(cache.init_slots_for_test(64, 128));
        let fixed_sched = cache.schedule_bytes;
        let fixed_cap = cache.entries.capacity();

        let mk_fixed_fact = |slot: u32| Fact {
            s: format!("<http://ex/s{slot:03}>"),
            p: "<http://ex/p>".into(),
            o: format!("\"{}\"", "z".repeat(128)),
            reifier: None,
        };
        let one_payload = {
            let mut f = vec![mk_fixed_fact(0)];
            f.shrink_to_fit();
            subject_payload_bytes(&f, f.capacity())
        };
        // Tight cap fits the pre-admitted flat slot array plus exactly 4 payloads.
        let tight_cap = fixed_sched + 4 * one_payload;

        for round in 0..8u32 {
            for slot in 0..64u32 {
                let next_use = 120 - ((slot as usize + round as usize) % 64);
                cache
                    .admit_id(slot, vec![mk_fixed_fact(slot)], next_use, tight_cap, &ok)
                    .unwrap();
                assert_eq!(cache.entries.capacity(), fixed_cap);
                assert_eq!(cache.schedule_bytes, fixed_sched);
                assert_eq!(
                    cache.used_bytes(),
                    cache.schedule_bytes + cache.payload_bytes
                );
                assert!(
                    cache.used_bytes() <= tight_cap,
                    "round {round} slot {slot}: used {} exceeded tight_cap {tight_cap}",
                    cache.used_bytes()
                );
                assert_eq!(grant.used(), cache.used_bytes());
                if slot % 3 == 0 {
                    cache.remove_id(slot);
                    assert_eq!(
                        cache.used_bytes(),
                        cache.schedule_bytes + cache.payload_bytes
                    );
                    assert_eq!(grant.used(), cache.used_bytes());
                }
            }
        }
        drop(cache);
        assert_eq!(grant.used(), 0);
    }
    assert_eq!(pool.granted(), 0);

    // 5. `Drop` with live cached entries drops containers and releases all pool credit.
    {
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        cache.init_schedule(&nodes, &order, 1 << 20, &ok).unwrap();
        let id_a = cache.subject_id("<http://ex/a>").unwrap();
        cache
            .admit_id(
                id_a,
                vec![Fact {
                    s: "<http://ex/a>".into(),
                    p: "<http://ex/p>".into(),
                    o: "\"v\"".into(),
                    reifier: None,
                }],
                1,
                1 << 20,
                &ok,
            )
            .unwrap();
        assert!(grant.used() > 0);
        assert!(pool.granted() > 0);
    }
    assert_eq!(
        pool.granted(),
        0,
        "dropping SubjectFactCache must release all pool grants"
    );

    // 6. R2-3 borrowed `missing_chunks`: all-miss chunks borrow original slices with zero
    //    cloning, partial-miss chunks borrow `&str`, and all-hit chunks are skipped.
    let members: Vec<String> = (0..(CHUNK + 5))
        .map(|i| format!("<http://ex/m{i:04}>"))
        .collect();
    let all_miss = missing_chunks(&members, |_| true, &ok).unwrap();
    assert_eq!(all_miss.len(), 2);
    assert!(matches!(all_miss[0], MemberChunk::Borrowed(s) if s.len() == CHUNK));
    assert!(matches!(all_miss[1], MemberChunk::Borrowed(s) if s.len() == 5));

    let mixed = missing_chunks(
        &members,
        |m| m == "<http://ex/m0002>" || m == "<http://ex/m0401>",
        &ok,
    )
    .unwrap();
    assert_eq!(mixed.len(), 2);
    assert!(matches!(&mixed[0], MemberChunk::Filtered(v) if v.as_slice() == ["<http://ex/m0002>"]));
    assert!(matches!(&mixed[1], MemberChunk::Filtered(v) if v.as_slice() == ["<http://ex/m0401>"]));

    let all_hit = missing_chunks(&members, |_| false, &ok).unwrap();
    assert!(all_hit.is_empty());
}

/// R1-6 deterministic Belady + last-use retirement + actual pool refusal unit test:
/// proves furthest-future eviction, O(1) skip with zero evictions when all cached entries
/// are needed sooner, zero-fact entry retention + retirement on last use, and actual
/// `PoolGrant` refusal while the cache holds a nonzero grant.
#[test]
fn subject_fact_cache_belady_eviction_and_last_use_retirement() {
    use sparkles::sparql::pool::{GRANULE, QueryPool};

    let ok = || Ok(());
    let mk_fact = |s: &str, payload_len: usize| {
        let mut o = String::with_capacity(payload_len + 2);
        o.push('"');
        for _ in 0..payload_len {
            o.push('x');
        }
        o.push('"');
        Fact {
            s: s.to_string(),
            p: "<http://ex/p>".to_string(),
            o,
            reifier: None,
        }
    };

    // 1. Furthest-future Belady eviction + zero-eviction reject + zero-fact retirement.
    let mut cache = SubjectFactCache::new(None, false);
    assert!(cache.init_slots_for_test(8, 12));
    // Admit 3 equal-sized entries at next_use = 2 (id 0), 5 (id 1), 9 (id 2).
    let f0 = vec![mk_fact("<http://ex/0>", 200)];
    let f1 = vec![mk_fact("<http://ex/1>", 200)];
    let f2 = vec![mk_fact("<http://ex/2>", 200)];
    cache.admit_id(0, f0, 2, 1 << 20, &ok).unwrap();
    cache.admit_id(1, f1, 5, 1 << 20, &ok).unwrap();
    cache.admit_id(2, f2, 9, 1 << 20, &ok).unwrap();
    let cap_for_three = cache.used_bytes();

    // Admit id 3 (next_use = 4) under `cap_for_three`: must evict specifically id 2 (step 9).
    cache
        .admit_id(
            3,
            vec![mk_fact("<http://ex/3>", 200)],
            4,
            cap_for_three,
            &ok,
        )
        .unwrap();
    assert!(
        !cache.contains_id(2),
        "furthest-future entry (step 9) must be evicted"
    );
    assert!(cache.contains_id(0) && cache.contains_id(1) && cache.contains_id(3));
    assert_eq!(cache.stats.evictions, 1);

    // Admit id 4 (next_use = 8): all cached entries are at steps {2, 4, 5} <= 8, so
    // `reclaimable_after(8) == 0` skips immediately with ZERO additional evictions.
    assert_eq!(cache.reclaimable_after(8), 0);
    cache
        .admit_id(
            4,
            vec![mk_fact("<http://ex/4>", 200)],
            8,
            cap_for_three,
            &ok,
        )
        .unwrap();
    assert!(!cache.contains_id(4));
    assert_eq!(
        cache.stats.evictions, 1,
        "must not evict entries needed sooner than candidate"
    );
    assert_eq!(cache.stats.skipped_for_budget, 1);

    // Zero-fact entry (id 5): retained across intermediate step, then retired on last use.
    cache.admit_id(5, Vec::new(), 6, 1 << 20, &ok).unwrap();
    assert!(cache.contains_id(5));
    let payload_with_zero = cache.payload_bytes;
    cache.advance_use_id(5, 6, Some(10));
    assert!(
        cache.contains_id(5),
        "zero-fact entry must remain cached before last use"
    );
    cache.advance_use_id(5, 10, None);
    assert!(
        !cache.contains_id(5),
        "zero-fact entry must retire on last use"
    );
    assert!(
        cache.payload_bytes < payload_with_zero,
        "retiring zero-fact entry must release its entry overhead"
    );

    // 2. Actual pool refusal while cache holds a nonzero grant: 8 MiB pool (2 granules),
    //    cache occupies granule 1, hog takes granule 2, admitting a large entry that needs
    //    granule 2 triggers a real `PoolGrant::charge` Err -> evicts further-future entry
    //    or skips cleanly with `pool_refusals > 0` and zero leaked pool bytes on drop.
    let pool = QueryPool::new(2 * GRANULE);
    {
        let grant = Arc::new(pool.empty_grant());
        let mut pcache = SubjectFactCache::new(Some(grant.clone()), true);
        assert!(pcache.init_slots_for_test(8, 10));
        // Occupy ~2.5 MiB inside granule 1 (4 MiB) with a further-future entry (step 8).
        pcache
            .admit_id(
                0,
                vec![mk_fact("<http://ex/big0>", (5 << 19) as usize)],
                8,
                16 << 20,
                &ok,
            )
            .unwrap();
        assert_eq!(pool.granted(), GRANULE);
        assert!(grant.used() > (2 << 20));

        // Hog the remaining 4 MiB granule so the pool has zero free granules left.
        let hog = pool.try_grant(GRANULE).expect("hog second granule");
        assert_eq!(pool.granted(), 2 * GRANULE);

        // Admit a ~2.5 MiB entry with sooner next_use (step 3): `grant.charge` fails
        // on granule 2 -> real pool refusal -> evicts id 0 (step 8) -> fits inside granule 1!
        pcache
            .admit_id(
                1,
                vec![mk_fact("<http://ex/big1>", (5 << 19) as usize)],
                3,
                16 << 20,
                &ok,
            )
            .unwrap();
        assert!(
            pcache.stats.pool_refusals > 0,
            "expected actual pool refusal while cache held a nonzero grant: {:?}",
            pcache.stats
        );
        assert!(
            !pcache.contains_id(0),
            "further-future entry must be evicted on pool refusal"
        );
        assert!(
            pcache.contains_id(1),
            "sooner entry must fit after evicting into granule 1"
        );

        // Now try admitting a ~2.5 MiB entry at step 7 (> step 3): `grant.charge` fails,
        // cannot evict step 3, skips cleanly with another pool refusal.
        let refusals_before = pcache.stats.pool_refusals;
        pcache
            .admit_id(
                2,
                vec![mk_fact("<http://ex/big2>", (5 << 19) as usize)],
                7,
                16 << 20,
                &ok,
            )
            .unwrap();
        assert!(pcache.stats.pool_refusals > refusals_before);
        assert!(!pcache.contains_id(2));
        assert!(pcache.contains_id(1));

        drop(pcache);
        drop(grant);
        assert_eq!(pool.granted(), GRANULE);
        drop(hog);
    }
    assert_eq!(pool.granted(), 0);
}

/// R1-2 mixed hit/miss review-policy test: mandatory `Evidence::read` takes priority at
/// the actual charge boundary, evicting retained cache entries (including current-community
/// hits, which are cleanly reread uncached) so `cache_bytes + evidence_bytes <= Run.limits.bytes`
/// holds strictly at every charge point.
#[test]
fn prepare_review_policy_mixed_hit_miss_evicts_cache_at_evidence_charge_boundary() {
    use oxrdf::{Literal, NamedNode, Triple};
    use sparkles::access::GraphAccess;
    use sparkles::evidence::{
        self, ClaimInput, ClaimKind, ConflictMode, DecisionInput, Disposition, EvidenceInput,
        Polarity, Policy, ProposeOptions, RecordKey, RecordRef, RecordVersion, ReviewOptions,
        Settings, Sha256Digest, SourceContent, SourceRevisionInput,
    };
    use sparkles::task::Control;

    const SOURCES: &str = "urn:ev:sources";
    const CLAIMS: &str = "urn:ev:claims";
    const DECISIONS: &str = "urn:ev:decisions";
    const SUPPORTS: &str = "urn:ev:supports";
    const ACCEPTED: &str = "urn:ev:accepted";

    let iri = |s: &str| NamedNode::new(s).unwrap();
    let ex = |local: &str| iri(&format!("http://ex/{local}"));
    let sha = |t: &str| Sha256Digest::of_bytes(t.as_bytes(), &Control::none()).unwrap();
    let all = || Some(Arc::new(GraphAccess::all()));

    let st = Arc::new(
        crate::configure_builder(crate::state::AppStateBuilder::standalone(
            Default::default(),
            Duration::from_secs(30),
        ))
        .build_standalone(),
    );
    let ds = st.attach("ev", DbType::Mem, None).unwrap();
    let prep = sparkles::access::Preparation::new(Control::none(), 64 << 20).unwrap();
    ds.dataset
        .store()
        .activate_memory_configuration_history(&prep)
        .unwrap();
    drop(prep);

    let ev_settings = Settings {
        enabled: true,
        source_records: vec![SOURCES.into()],
        proposals: vec![CLAIMS.into()],
        decisions: vec![DECISIONS.into()],
        supports: vec![SUPPORTS.into()],
        projections: vec![ACCEPTED.into()],
        policies: [(
            "main".into(),
            Policy {
                version: 1,
                admitted_kinds: vec![ClaimKind::Reported],
                required_scope: vec![],
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec![SOURCES.into(), CLAIMS.into()],
                decisions: DECISIONS.into(),
                supports: SUPPORTS.into(),
                output: ACCEPTED.into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    evidence::configure(&ds.dataset, &ev_settings, &Control::none()).unwrap();

    // Load leaf subjects (`h0`, `h1`) with sizable literal payloads in ORG so caching them
    // takes several KiB, while folded miss `f0` will introduce accepted output-graph claims
    // at the parent community.
    let mut trig = format!("<{ORG}> {{\n");
    for s in ["h0", "h1"] {
        for j in 0..8 {
            trig.push_str(&format!(
                "<http://ex/{s}> <http://ex/note> \"{s}-payload-{j}-{}\" .\n",
                "v".repeat(120)
            ));
        }
    }
    trig.push_str("<http://ex/h0> <http://ex/knows> <http://ex/h1> .\n");
    trig.push_str("<http://ex/h0> <http://ex/toFolded> <http://ex/f0> .\n");
    trig.push_str("}\n");
    ds.store
        .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();

    // Propose & accept multiple claims for folded subject `f0` in ACCEPTED (only seen at
    // parent community, which is a mixed hit/miss community with hits `h0, h1` and miss `f0`!).
    for idx in 0..5 {
        let rk = |k: &str| RecordKey::new(k).unwrap();
        let tag = format!("folded-src-{idx}");
        let input = EvidenceInput {
            revisions: vec![SourceRevisionInput {
                version: RecordVersion::V1,
                key: rk("rev"),
                source: iri(&format!("urn:source:{tag}")),
                source_key: rk(&tag),
                upstream_version: None,
                content: SourceContent::MetadataOnly { digest: sha(&tag) },
                metadata: Default::default(),
                times: Default::default(),
                lineage: Default::default(),
                was_revision_of: None,
            }],
            claims: vec![ClaimInput {
                version: RecordVersion::V1,
                key: rk("claim"),
                occurrence_key: rk(&format!("c{idx}")),
                revision: RecordRef::Local(rk("rev")),
                proposition: Triple::new(
                    ex("f0"),
                    ex(&format!("evProp{idx}")),
                    Literal::new_simple_literal(format!("accepted-claim-{idx}")),
                ),
                kind: ClaimKind::Reported,
                polarity: Polarity::Positive,
                attributed_author: iri("urn:publisher"),
                scope: Default::default(),
                confidence: Default::default(),
                validity: None,
            }],
            ..Default::default()
        };
        let mut po = ProposeOptions::new(iri("urn:principal:importer"));
        po.proposal_graph = Some(iri(CLAIMS));
        let proposed = evidence::propose(
            None,
            &ds.dataset,
            &ds.dataset,
            &input,
            &po,
            &mut |_, _| all(),
            &Control::none(),
        )
        .unwrap();
        let rec = proposed.records.iter().find(|r| r.key == "claim").unwrap();
        let mut ro = ReviewOptions::new(iri("urn:principal:reviewer"));
        ro.if_head = Some(ds.store.head_commit().seq);
        evidence::review(
            None,
            &ds.dataset,
            &ds.dataset,
            "main",
            1,
            &[DecisionInput {
                key: format!("d{idx}"),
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

    // 2-level hierarchy:
    //   0 (depth 0, parent): children [1], members [f0 (folded miss), h0 (hit), h1 (hit)]
    //   1 (depth 1, leaf): members [h0, h1]
    let template = vec![
        Node {
            iri: "urn:c:parent".into(),
            depth: 0,
            parent: None,
            children: vec![1],
            members: vec![
                "<http://ex/f0>".into(),
                "<http://ex/h0>".into(),
                "<http://ex/h1>".into(),
            ],
            inherited: None,
            fact_count: 0,
            facts: Vec::new(),
            digests: Vec::new(),
        },
        Node {
            iri: "urn:c:leaf".into(),
            depth: 1,
            parent: Some(0),
            children: Vec::new(),
            members: vec!["<http://ex/h0>".into(), "<http://ex/h1>".into()],
            inherited: None,
            fact_count: 0,
            facts: Vec::new(),
            digests: Vec::new(),
        },
    ];

    let s = settings(json!({
        "projection": { "graphs": [ORG] },
        "reviewPolicy": "main",
        "maxFactsPerCommunity": 20
    }));
    let opts = QueryOptions::default();
    let graphs = vec![format!("<{ORG}>"), format!("<{ACCEPTED}>")];

    // Measure exact mandatory evidence bytes and unconstrained leaf cache bytes first.
    let mut ev_ref = Evidence::admit(
        &ds,
        Some("main"),
        None,
        Default::default(),
        Limits::default(),
        &opts,
    )
    .unwrap();
    let view_ref = BuildView::Source {
        source: ev_ref.as_ref().unwrap().read_source(),
        commit: ev_ref.as_ref().unwrap().commit(),
    };
    let mut uncached_nodes = template.clone();
    let run_unbounded = Run {
        st: &st,
        ds: ds.clone(),
        settings: s.clone(),
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "ev-ref".into(),
        cancel: Default::default(),
        limits: Limits::default(),
    };
    run_unbounded
        .populate_community_facts_uncached_reference(
            &view_ref,
            &opts,
            &graphs,
            Some(ACCEPTED),
            &mut ev_ref,
            &mut uncached_nodes,
            None,
        )
        .unwrap();
    let mandatory_ev_bytes = ev_ref.as_ref().unwrap().spent_bytes();

    // Measure full leaf cache peak (so we can pick a tight limit strictly between
    // `max(mandatory_ev_bytes, leaf_cache_bytes)` and `mandatory_ev_bytes + leaf_cache_bytes`).
    let mut ev_full = Evidence::admit(
        &ds,
        Some("main"),
        None,
        Default::default(),
        Limits::default(),
        &opts,
    )
    .unwrap();
    let view_full = BuildView::Source {
        source: ev_full.as_ref().unwrap().read_source(),
        commit: ev_full.as_ref().unwrap().commit(),
    };
    let mut full_nodes = template.clone();
    let mut full_stats = SubjectFactStats::default();
    run_unbounded
        .populate_community_facts(
            &view_full,
            &opts,
            &graphs,
            Some(ACCEPTED),
            &mut ev_full,
            &mut full_nodes,
            None,
            Some(&mut full_stats),
        )
        .unwrap();
    assert!(full_stats.peak_cache_bytes > 0);
    assert!(mandatory_ev_bytes > 0);

    // Choose a tight `limits.bytes` that fits BOTH the leaf cache AND mandatory evidence
    // individually, but is STRICTLY LESS than `leaf_cache + mandatory_ev_bytes`, forcing
    // `Evidence::read_with_reclaim` to evict current-community cache hits (`h0`/`h1`) and
    // reread them uncached!
    let tight_limit = mandatory_ev_bytes.max(full_stats.peak_cache_bytes) + 256;
    assert!(
        tight_limit < mandatory_ev_bytes + full_stats.peak_cache_bytes,
        "test setup must force contention between leaf cache ({}) and evidence ({})",
        full_stats.peak_cache_bytes,
        mandatory_ev_bytes
    );
    let tight_limits = Limits {
        bytes: tight_limit,
        ..Limits::default()
    };
    let mut ev_tight = Evidence::admit(
        &ds,
        Some("main"),
        None,
        Default::default(),
        tight_limits,
        &opts,
    )
    .unwrap();
    let view_tight = BuildView::Source {
        source: ev_tight.as_ref().unwrap().read_source(),
        commit: ev_tight.as_ref().unwrap().commit(),
    };
    let mut tight_nodes = template;
    let mut tight_stats = SubjectFactStats::default();
    let run_tight = Run {
        st: &st,
        ds: ds.clone(),
        settings: s,
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "ev-tight".into(),
        cancel: Default::default(),
        limits: tight_limits,
    };
    run_tight
        .populate_community_facts(
            &view_tight,
            &opts,
            &graphs,
            Some(ACCEPTED),
            &mut ev_tight,
            &mut tight_nodes,
            None,
            Some(&mut tight_stats),
        )
        .unwrap();

    let snap = |nodes: &[Node]| -> Vec<NodeSnapshot> {
        nodes
            .iter()
            .map(|n| NodeSnapshot {
                depth: n.depth,
                parent: n.parent,
                children: n.children.clone(),
                members: n.members.clone(),
                fact_count: n.fact_count,
                facts: n.facts.clone(),
                digests: n.digests.clone(),
            })
            .collect()
    };
    assert_eq!(
        snap(&tight_nodes),
        snap(&uncached_nodes),
        "evicted current-community hits must be reread uncached to preserve exact output"
    );
    assert!(
        tight_stats.peak_combined_bytes <= tight_limit,
        "combined evidence + cache bytes ({}) must never exceed Run.limits.bytes ({tight_limit})",
        tight_stats.peak_combined_bytes
    );
    assert!(
        tight_stats.evictions > 0,
        "expected mandatory evidence charge boundary to evict cached hits: {tight_stats:?}"
    );
    assert_eq!(ev_tight.as_ref().unwrap().spent_bytes(), mandatory_ev_bytes);

    // R2-2: cancellation returned from `Evidence::read_with_reclaim`'s reclamation closure
    // propagates immediately as `RunError::Cancelled` without charging `Evidence`.
    let mut ev_cancel = Evidence::admit(
        &ds,
        Some("main"),
        None,
        Default::default(),
        tight_limits,
        &opts,
    )
    .unwrap()
    .expect("evidence admitted");
    let cancel_keys = vec![(
        "<http://ex/f0>".to_string(),
        "<http://ex/evProp0>".to_string(),
        "\"accepted-claim-0\"".to_string(),
    )];
    let cancel_err = ev_cancel
        .read_with_reclaim(&cancel_keys, &mut |_| Err(RunError::Cancelled))
        .expect_err("reclamation cancellation must propagate out of Evidence::read_with_reclaim");
    assert!(matches!(cancel_err, RunError::Cancelled));
    assert_eq!(ev_cancel.spent_bytes(), 0);
}

/// R1-3 >400-member chunk-boundary differential test: when a parent community spans two
/// original 400-member chunks and each chunk has an expensive cache miss, preserving
/// original chunk boundaries keeps each SPARQL query within `max_rows`, whereas compacting
/// misses across chunks into one query would fail with `BudgetExceeded(Rows)`.
#[test]
fn prepare_preserves_400_member_chunk_boundaries_under_row_budget() {
    let st = Arc::new(
        crate::configure_builder(crate::state::AppStateBuilder::standalone(
            Default::default(),
            Duration::from_secs(30),
        ))
        .build_standalone(),
    );
    let ds = st.attach("org", DbType::Mem, None).unwrap();

    // 800 members (`m000..m799`, two exact 400-member chunks):
    //   - original chunk 0 (`m000..m399`): 200 cached leaf members (`m000..m199`, 1 fact
    //     each = 200 facts) + 200 folded misses (`m200..m399`, 4 facts each = 800 facts)
    //     -> 1,000 facts matched per original chunk.
    //   - original chunk 1 (`m400..m799`): 200 cached leaf members (`m400..m599`, 1 fact
    //     each = 200 facts) + 200 folded misses (`m600..m799`, 4 facts each = 800 facts)
    //     -> 1,000 facts matched per original chunk.
    // Every member resolves in `ORG` (no UNDEF `VALUES ?s` terms) and `no_cache: true`
    // disables query-result caching so single-chunk (`400 + 5 * 1,000 = 5,400`) and
    // compacted 400-miss (`400 + 5 * 1,600 = 8,400`) queries deterministically execute
    // the same index-lookup plan.
    let mut trig = format!("<{ORG}> {{\n");
    for i in (0..200).chain(400..600) {
        trig.push_str(&format!(
            "<http://ex/m{i:03}> <http://ex/leaf> \"l-{i:03}\" .\n"
        ));
    }
    for i in 200..400 {
        for j in 0..4 {
            trig.push_str(&format!(
                "<http://ex/m{i:03}> <http://ex/note> \"c0-{i:03}-{j}\" .\n"
            ));
        }
    }
    for i in 600..800 {
        for j in 0..4 {
            trig.push_str(&format!(
                "<http://ex/m{i:03}> <http://ex/note> \"c1-{i:03}-{j}\" .\n"
            ));
        }
    }
    trig.push_str("}\n");
    ds.store
        .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();

    let all_members: Vec<String> = (0..800).map(|i| format!("<http://ex/m{i:03}>")).collect();
    let leaf0_members: Vec<String> = (0..200).map(|i| format!("<http://ex/m{i:03}>")).collect();
    let leaf1_members: Vec<String> = (400..600).map(|i| format!("<http://ex/m{i:03}>")).collect();
    let compacted_misses: Vec<String> = (200..400)
        .chain(600..800)
        .map(|i| format!("<http://ex/m{i:03}>"))
        .collect();
    let template = vec![
        Node {
            iri: "urn:c:root".into(),
            depth: 0,
            parent: None,
            children: vec![1, 2],
            members: all_members.clone(),
            inherited: None,
            fact_count: 0,
            facts: Vec::new(),
            digests: Vec::new(),
        },
        Node {
            iri: "urn:c:l0".into(),
            depth: 1,
            parent: Some(0),
            children: Vec::new(),
            members: leaf0_members,
            inherited: None,
            fact_count: 0,
            facts: Vec::new(),
            digests: Vec::new(),
        },
        Node {
            iri: "urn:c:l1".into(),
            depth: 1,
            parent: Some(0),
            children: Vec::new(),
            members: leaf1_members,
            inherited: None,
            fact_count: 0,
            facts: Vec::new(),
            digests: Vec::new(),
        },
    ];

    let s = settings(json!({
        "projection": { "graphs": [ORG] },
        "maxFactsPerCommunity": 40
    }));
    let run_ctx = Run {
        st: &st,
        ds: ds.clone(),
        settings: s,
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "chunk-boundary".into(),
        cancel: Default::default(),
        limits: Limits::default(),
    };
    let view = BuildView::Snapshot(ds.store.snapshot());
    let graphs = vec![format!("<{ORG}>")];

    let measure_work = |members: &[String]| -> u64 {
        let work = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let probe_opts = QueryOptions {
            work: Some(work.clone()),
            no_cache: true,
            ..Default::default()
        };
        run_ctx
            .facts_of(&view, &probe_opts, &graphs, members, None)
            .unwrap();
        work.load(std::sync::atomic::Ordering::Relaxed)
    };
    // Warm all snapshot index blocks once so every probe and run executes fresh on warm
    // blocks without query-result caching (`no_cache: true`).
    let _ = measure_work(&all_members);
    let chunk0_work = measure_work(&all_members[..CHUNK]);
    let chunk1_work = measure_work(&all_members[CHUNK..]);
    let single_chunk_max = chunk0_work.max(chunk1_work);
    let compacted_work = measure_work(&compacted_misses);
    assert!(
        compacted_work > single_chunk_max,
        "compacting misses across chunks ({compacted_work}) must exceed single-chunk work ({single_chunk_max})"
    );
    let row_budget = single_chunk_max + (compacted_work - single_chunk_max) / 2;
    let opts = QueryOptions {
        max_rows_produced: Some(row_budget),
        no_cache: true,
        ..Default::default()
    };

    // Confirm compacting the 400 misses across original chunks into one query fails
    // `max_rows_produced` (proving chunk-boundary preservation is load-bearing here).
    let compacted_err = run_ctx
        .facts_of(&view, &opts, &graphs, &compacted_misses, None)
        .expect_err("compacting misses from separate chunks must exceed max_rows_produced");
    assert!(
        matches!(compacted_err, RunError::Failed(ref m) if m.contains("rows")),
        "unexpected error: {compacted_err:?}"
    );

    let mut uncached_nodes = template.clone();
    let mut uncached_stats = SubjectFactStats::default();
    run_ctx
        .populate_community_facts_uncached_reference(
            &view,
            &opts,
            &graphs,
            None,
            &mut None,
            &mut uncached_nodes,
            Some(&mut uncached_stats),
        )
        .unwrap();

    let mut reused_nodes = template;
    let mut reused_stats = SubjectFactStats::default();
    run_ctx
        .populate_community_facts(
            &view,
            &opts,
            &graphs,
            None,
            &mut None,
            &mut reused_nodes,
            None,
            Some(&mut reused_stats),
        )
        .unwrap();

    let snap = |nodes: &[Node]| -> Vec<NodeSnapshot> {
        nodes
            .iter()
            .map(|n| NodeSnapshot {
                depth: n.depth,
                parent: n.parent,
                children: n.children.clone(),
                members: n.members.clone(),
                fact_count: n.fact_count,
                facts: n.facts.clone(),
                digests: n.digests.clone(),
            })
            .collect()
    };
    assert_eq!(snap(&reused_nodes), snap(&uncached_nodes));
    // 2 leaves (1 chunk each) + root (2 separate 200-miss chunks) = 4 chunks.
    assert_eq!(reused_stats.query_chunks, 4, "{reused_stats:?}");
    assert_eq!(reused_stats.subject_reads, 800, "{reused_stats:?}");
    assert_eq!(reused_stats.cache_hits, 400, "{reused_stats:?}");
    assert_eq!(uncached_stats.subject_reads, 1200, "{uncached_stats:?}");
}

/// R1-4 mid-phase cancellation test with a live `QueryPool` grant: cancelling right after
/// the first community populates the cache returns `RunError::Cancelled` and releases 100%
/// of the `PoolGrant`.
#[test]
fn prepare_cancellation_mid_phase_releases_pool_grant() {
    const EXTRA: &str = "urn:g:extra";
    const UNPROJECTED: &str = "urn:g:background";

    let dir = tempfile::tempdir().unwrap();
    let st = Arc::new(
        crate::state::AppState::with_memory(
            dir.path(),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
            Some(16 << 20),
        )
        .unwrap(),
    );
    let pool = st.catalog.pool().expect("query pool configured").clone();
    let ds = st.attach("org", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            multilevel_reifier_trig(EXTRA, UNPROJECTED).into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_cb = cancel.clone();
    let pool_cb = pool.clone();
    let observed_nonzero_grant = Arc::new(AtomicBool::new(false));
    let observed_cb = observed_nonzero_grant.clone();
    let _guard = set_build_hook(move |point, name| {
        if point == BuildHookPoint::PrepareAfterCommunity && name == "org" {
            if pool_cb.granted() > 0 {
                observed_cb.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            cancel_cb.store(true, std::sync::atomic::Ordering::Release);
        }
    });

    let s = settings(json!({
        "projection": { "graphs": [ORG, EXTRA] },
        "levels": 3,
        "resolution": 0.5,
        "minCommunitySize": 2,
        "maxFactsPerCommunity": 6
    }));
    let run_ctx = Run {
        st: &st,
        ds,
        settings: s,
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "cancel-mid-phase".into(),
        cancel,
        limits: Limits::default(),
    };

    let err = run_ctx
        .prepare_with_cache(&Principal::local(), &BuildState::default(), None, None)
        .err()
        .expect("mid-phase cancellation must return Err(RunError::Cancelled)");
    assert!(
        matches!(err, RunError::Cancelled),
        "unexpected error: {err:?}"
    );
    assert!(
        observed_nonzero_grant.load(std::sync::atomic::Ordering::SeqCst),
        "cache must hold a live nonzero pool grant before cancellation"
    );
    assert_eq!(
        pool.granted(),
        0,
        "mid-phase cancellation must drop containers and release 100% of the pool grant"
    );
}

/// R2-2 cancellation test for schedule sort, non-1 run-length schedule scans, and long
/// eviction/reclamation loops with live `PoolGrant`s: guarantees monotonic work-count
/// cancellation polling and zero leaked pool grants on early abort.
#[test]
fn subject_fact_cache_cancels_during_schedule_sort_scan_and_eviction() {
    use sparkles::sparql::pool::QueryPool;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. `cancellable_sort_by` cancels mid-sort on large unsorted input.
    {
        let mut vals: Vec<u32> = (0..4096u32).rev().collect();
        let polls = AtomicUsize::new(0);
        let err = cancellable_sort_by(&mut vals, Ord::cmp, &|| {
            if polls.fetch_add(1, Ordering::Relaxed) + 1 >= 3 {
                Err(RunError::Cancelled)
            } else {
                Ok(())
            }
        })
        .expect_err("cancellable_sort_by must abort mid-sort");
        assert!(matches!(err, RunError::Cancelled));
        assert_eq!(polls.load(Ordering::Relaxed), 3);
    }

    // 2. Schedule sort + non-1 run-length scans: build 4,098 memberships where the first
    //    subject has run length 2 (`pos = 0 -> 2`) and every subsequent subject has run
    //    length 4 (`pos = 2, 6, 10, ...`, NEVER a multiple of 1024). Confirm monotonic
    //    work-count polling triggers inside BOTH the sort and the run-counting/populate
    //    scans, and cancelling mid-scan releases 100% of transient `PoolGrant`s.
    let pool = QueryPool::new(16 << 20);
    let mk_node = |depth: u32, members: Vec<String>| Node {
        iri: format!("urn:c:{depth}"),
        depth,
        parent: None,
        children: Vec::new(),
        members,
        inherited: None,
        fact_count: 0,
        facts: Vec::new(),
        digests: Vec::new(),
    };
    let mut n0 = vec!["<http://ex/a0000>".to_string()];
    let mut n1 = vec!["<http://ex/a0000>".to_string()];
    let mut n2 = Vec::new();
    let mut n3 = Vec::new();
    for i in 1..=1024usize {
        let iri = format!("<http://ex/b{i:04}>");
        n0.push(iri.clone());
        n1.push(iri.clone());
        n2.push(iri.clone());
        n3.push(iri);
    }
    let nodes = vec![
        mk_node(0, n0),
        mk_node(1, n1),
        mk_node(2, n2),
        mk_node(3, n3),
    ];
    let order = vec![3, 2, 1, 0];

    let total_polls = {
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        let polls = AtomicUsize::new(0);
        cache
            .init_schedule(&nodes, &order, 16 << 20, &|| {
                polls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
            .unwrap();
        assert!(cache.is_active());
        assert_eq!(grant.used(), cache.used_bytes());
        polls.load(Ordering::Relaxed)
    };
    assert_eq!(pool.granted(), 0);
    // Collect (4 polls) + sort (>20 polls) + run-count scan (4 polls) + populate scan (8 polls).
    assert!(
        total_polls >= 20,
        "expected monotonic cancellation polls across sort and scans, got {total_polls}"
    );

    // Cancel mid-sort and mid-populate-scan while live `TransientGrantGuard`s hold pool bytes.
    for cancel_at in [8usize, total_polls - 2] {
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        let polls = AtomicUsize::new(0);
        let err = cache
            .init_schedule(&nodes, &order, 16 << 20, &|| {
                if polls.fetch_add(1, Ordering::Relaxed) + 1 >= cancel_at {
                    Err(RunError::Cancelled)
                } else {
                    Ok(())
                }
            })
            .expect_err("init_schedule must abort on cancellation");
        assert!(matches!(err, RunError::Cancelled));
        assert!(!cache.is_active());
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(grant.used(), 0);
        drop(cache);
        drop(grant);
        assert_eq!(
            pool.granted(),
            0,
            "cancelling init_schedule at poll {cancel_at} must leak zero pool bytes"
        );
    }

    // 3. Long eviction loops (`shrink_above_step` and `shrink_to`) poll cancellation every
    //    `PREPARE_CANCEL_STRIDE` evictions and leave zero leaked pool grants on abort.
    {
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        let n_entries = PREPARE_CANCEL_STRIDE + 600;
        assert!(cache.init_slots_for_test(n_entries, 4));
        let ok = || Ok(());
        for i in 0..n_entries {
            cache
                .admit_id(
                    i as u32,
                    vec![Fact {
                        s: format!("<http://ex/e{i:04}>"),
                        p: "<http://ex/p>".into(),
                        o: "\"v\"".into(),
                        reifier: None,
                    }],
                    2,
                    16 << 20,
                    &ok,
                )
                .unwrap();
        }
        assert_eq!(cache.live_entries, n_entries);
        assert!(pool.granted() > 0);

        let cancel_now = || Err(RunError::Cancelled);
        let err = cache
            .shrink_above_step(0, 0, &cancel_now)
            .expect_err("shrink_above_step must cancel mid-eviction");
        assert!(matches!(err, RunError::Cancelled));
        assert!(
            cache.live_entries > 0 && cache.live_entries < n_entries,
            "shrink_above_step should abort mid-loop, remaining={}",
            cache.live_entries
        );
        assert_eq!(grant.used(), cache.used_bytes());

        // Refill back above stride and cancel mid-`shrink_to`.
        for i in 0..n_entries {
            if !cache.contains_id(i as u32) {
                cache
                    .admit_id(
                        i as u32,
                        vec![Fact {
                            s: format!("<http://ex/e{i:04}>"),
                            p: "<http://ex/p>".into(),
                            o: "\"v\"".into(),
                            reifier: None,
                        }],
                        2,
                        16 << 20,
                        &ok,
                    )
                    .unwrap();
            }
        }
        let err = cache
            .shrink_to(0, &cancel_now)
            .expect_err("shrink_to must cancel mid-eviction");
        assert!(matches!(err, RunError::Cancelled));
        assert!(
            cache.live_entries > 0 && cache.live_entries < n_entries,
            "shrink_to should abort mid-loop, remaining={}",
            cache.live_entries
        );
        assert_eq!(grant.used(), cache.used_bytes());

        drop(cache);
        drop(grant);
    }
    assert_eq!(
        pool.granted(),
        0,
        "dropping cache after cancelled eviction must release 100% of pool grants"
    );

    // 4. R3-1 many short sub-stride (1-entry) reclamation callbacks share the persistent
    //    `reclaim_polls` counter, so repeated 1-entry `shrink_to` / `shrink_above_step`
    //    callbacks still trigger cancellation within `PREPARE_CANCEL_STRIDE` steps and
    //    repay 100% of the live `PoolGrant` on drop.
    {
        let grant = Arc::new(pool.empty_grant());
        let mut cache = SubjectFactCache::new(Some(grant.clone()), true);
        let n_entries = PREPARE_CANCEL_STRIDE + 100;
        assert!(cache.init_slots_for_test(n_entries, 4));
        let ok = || Ok(());
        for i in 0..n_entries {
            cache
                .admit_id(
                    i as u32,
                    vec![Fact {
                        s: format!("<http://ex/sub{i:04}>"),
                        p: "<http://ex/p>".into(),
                        o: "\"v\"".into(),
                        reifier: None,
                    }],
                    2,
                    16 << 20,
                    &ok,
                )
                .unwrap();
        }
        assert!(pool.granted() > 0);

        let cancel_now = || Err(RunError::Cancelled);
        let mut callbacks = 0usize;
        let mut cancelled = false;
        while cache.live_entries > 0 {
            callbacks += 1;
            let one_less = cache.used_bytes().saturating_sub(1);
            let res = if callbacks.is_multiple_of(2) {
                cache.shrink_above_step(one_less, 0, &cancel_now)
            } else {
                cache.shrink_to(one_less, &cancel_now)
            };
            if let Err(RunError::Cancelled) = res {
                cancelled = true;
                break;
            }
            res.unwrap();
            assert!(
                callbacks <= PREPARE_CANCEL_STRIDE,
                "many 1-entry reclamation callbacks skipped cancellation past stride"
            );
        }
        assert!(
            cancelled,
            "sub-stride reclamation callbacks must cancel before draining all entries"
        );
        assert!(
            cache.live_entries > 0 && cache.live_entries < n_entries,
            "expected partial progress before sub-stride cancellation, remaining={}",
            cache.live_entries
        );
        assert_eq!(grant.used(), cache.used_bytes());
        drop(cache);
        drop(grant);
    }
    assert_eq!(
        pool.granted(),
        0,
        "dropping cache after sub-stride cancellation must repay 100% of pool grants"
    );
}

/// R4-1 `BuildView::Source` separate-grant trim regression: under a review policy in a
/// 10 MiB pool, `BuildView::Source` fact queries run on their own bound-source grant while
/// `SubjectFactCache` owns a separate grant. After `Leaf A` caches ~1 MiB of live data
/// (initially reserving a 4 MiB granule), trimming the separate cache grant returns ~3 MiB
/// of idle headroom (`pool.granted()` drops from ~8 MiB to ~5 MiB) so `Leaf B`'s source
/// read can grow the bound-source grant from 4 MiB to 8 MiB (`8 + 1 <= 10 MiB`) without
/// hitting `ServerMemory` or disabling cross-level reuse for `Parent A`.
#[test]
fn prepare_source_view_trims_separate_cache_grant_to_avoid_false_retry() {
    use sparkles::evidence::{self, ConflictMode, Policy, Settings};
    use sparkles::sparql::pool::GRANULE;
    use sparkles::task::Control;

    const SOURCES: &str = "urn:ev:sources";
    const CLAIMS: &str = "urn:ev:claims";
    const DECISIONS: &str = "urn:ev:decisions";
    const SUPPORTS: &str = "urn:ev:supports";
    const ACCEPTED: &str = "urn:ev:accepted";

    let dir = tempfile::tempdir().unwrap();
    let st = Arc::new(
        crate::state::AppState::with_memory(
            dir.path(),
            sparkles::store::StoreOptions::default(),
            Duration::from_secs(30),
            Some(10 << 20),
        )
        .unwrap(),
    );
    let pool = st.catalog.pool().expect("10 MiB query pool").clone();
    let ds = st.attach("src-trim", DbType::Mem, None).unwrap();
    let prep = sparkles::access::Preparation::new(Control::none(), 64 << 20).unwrap();
    ds.dataset
        .store()
        .activate_memory_configuration_history(&prep)
        .unwrap();
    drop(prep);

    let ev_settings = Settings {
        enabled: true,
        source_records: vec![SOURCES.into()],
        proposals: vec![CLAIMS.into()],
        decisions: vec![DECISIONS.into()],
        supports: vec![SUPPORTS.into()],
        projections: vec![ACCEPTED.into()],
        policies: [(
            "main".into(),
            Policy {
                version: 1,
                admitted_kinds: vec![sparkles::evidence::ClaimKind::Reported],
                required_scope: vec![],
                conflicts: ConflictMode::AdmitLabelled,
                boundary: vec![SOURCES.into(), CLAIMS.into()],
                decisions: DECISIONS.into(),
                supports: SUPPORTS.into(),
                output: ACCEPTED.into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    evidence::configure(&ds.dataset, &ev_settings, &Control::none()).unwrap();

    // In a 10 MiB pool:
    // - Component a (Leaf A + Parent A): 2 subjects x 4 facts x 125 KiB (~1.0 MiB).
    //   Fits in 1 granule on the bound-source grant (4 MiB) and ~1.0 MiB on the separate
    //   cache grant (which trims from 4 MiB -> ~1.0 MiB, leaving ~5.0 MiB free).
    // - One-shot Leaf B: 2 subjects x 18 facts x 125 KiB (~4.4 MiB). Querying Leaf B on
    //   `BuildView::Source` grows the bound-source grant from 4 MiB -> 8 MiB (+4 MiB),
    //   which succeeds (8 + 1 <= 10 MiB) ONLY because the separate cache grant trimmed its
    //   idle 3 MiB headroom, preserving Leaf A's cached entries for Parent A.
    // Pooled byte loads use the delta vocabulary, which the evidence view retains.
    // Reuse one literal per subject to keep that charge small. Distinct predicates
    // still give every result row and cached fact its own 125 KiB payload.
    let big = "x".repeat(125 * 1024);
    let mut trig = format!("<{ORG}> {{\n");
    for (comp, per_subj) in [("a", 4usize), ("b", 18)] {
        for s in 0..2 {
            for j in 0..per_subj {
                trig.push_str(&format!(
                    "<http://ex/{comp}{s}> <http://ex/blob{j}> \"{comp}{s}-{big}\" .\n"
                ));
            }
        }
    }
    trig.push_str("}\n");
    ds.store
        .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();

    let mk_node =
        |iri: &str, depth: u32, parent: Option<usize>, children: Vec<usize>, members: Vec<&str>| {
            Node {
                iri: iri.into(),
                depth,
                parent,
                children,
                members: members.into_iter().map(String::from).collect(),
                inherited: None,
                fact_count: 0,
                facts: Vec::new(),
                digests: Vec::new(),
            }
        };
    // Reversed traversal order: 2 (Leaf A) -> 1 (one-shot Leaf B) -> 0 (Parent A).
    let template = vec![
        mk_node(
            "urn:c:root-a",
            0,
            None,
            vec![2],
            vec!["<http://ex/a0>", "<http://ex/a1>"],
        ),
        mk_node(
            "urn:c:leaf-b",
            0,
            None,
            vec![],
            vec!["<http://ex/b0>", "<http://ex/b1>"],
        ),
        mk_node(
            "urn:c:leaf-a",
            1,
            Some(0),
            vec![],
            vec!["<http://ex/a0>", "<http://ex/a1>"],
        ),
    ];

    let s = settings(json!({
        "projection": { "graphs": [ORG] },
        "reviewPolicy": "main",
        "maxFactsPerCommunity": 20
    }));
    let opts = ds.dataset.query_options();
    let graphs = vec![format!("<{ORG}>"), format!("<{ACCEPTED}>")];
    let run_ctx = Run {
        st: &st,
        ds: ds.clone(),
        settings: s,
        mode: Mode::Build,
        confirmed: true,
        task: None,
        task_id: "src-trim".into(),
        cancel: Arc::new(AtomicBool::new(false)),
        limits: Limits::default(),
    };

    let mut uncached_nodes = template.clone();
    {
        let mut ev_ref = Evidence::admit(
            &ds,
            Some("main"),
            None,
            Default::default(),
            Limits::default(),
            &opts,
        )
        .unwrap();
        let view_ref = BuildView::Source {
            source: ev_ref.as_ref().unwrap().read_source(),
            commit: ev_ref.as_ref().unwrap().commit(),
        };
        run_ctx
            .populate_community_facts_uncached_reference(
                &view_ref,
                &opts,
                &graphs,
                Some(ACCEPTED),
                &mut ev_ref,
                &mut uncached_nodes,
                None,
            )
            .unwrap();
    }
    assert_eq!(pool.granted(), 0);

    let step_counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let granted_after_leaf_a = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let granted_after_leaf_b = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let step_cb = step_counter.clone();
    let leaf_a_cb = granted_after_leaf_a.clone();
    let leaf_b_cb = granted_after_leaf_b.clone();
    let pool_cb = pool.clone();
    let _hook = set_build_hook(move |point, name| {
        if point == BuildHookPoint::PrepareAfterCommunity && name == "src-trim" {
            let done = step_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let cur = pool_cb.granted();
            if done == 1 {
                leaf_a_cb.store(cur, std::sync::atomic::Ordering::SeqCst);
            } else if done == 2 {
                leaf_b_cb.store(cur, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });

    let mut reused_nodes = template;
    let mut stats = SubjectFactStats::default();
    let granted_after_admit;
    {
        // Bind `Evidence` to its own `ev_grant` and trim the admission-time
        // `reserve_available()` spike back down to retained usage, while passing
        // `opts` (with `grant: None, pool: Some(pool)`) to `populate_community_facts`
        // so `SubjectFactCache` creates a separate owned grant on the same 10 MiB pool.
        let ev_grant = Arc::new(pool.empty_grant());
        let ev_opts = QueryOptions {
            grant: Some(ev_grant.clone()),
            ..opts.clone()
        };
        let mut ev_cached = Evidence::admit(
            &ds,
            Some("main"),
            None,
            Default::default(),
            Limits::default(),
            &ev_opts,
        )
        .unwrap();
        ev_grant.trim_to_used();
        granted_after_admit = pool.granted();
        let view_cached = BuildView::Source {
            source: ev_cached.as_ref().unwrap().read_source(),
            commit: ev_cached.as_ref().unwrap().commit(),
        };
        run_ctx
            .populate_community_facts(
                &view_cached,
                &opts,
                &graphs,
                Some(ACCEPTED),
                &mut ev_cached,
                &mut reused_nodes,
                None,
                Some(&mut stats),
            )
            .unwrap();
    }

    let snap = |nodes: &[Node]| -> Vec<NodeSnapshot> {
        nodes
            .iter()
            .map(|n| NodeSnapshot {
                depth: n.depth,
                parent: n.parent,
                children: n.children.clone(),
                members: n.members.clone(),
                fact_count: n.fact_count,
                facts: n.facts.clone(),
                digests: n.digests.clone(),
            })
            .collect()
    };
    assert_eq!(snap(&reused_nodes), snap(&uncached_nodes));
    let after_a = granted_after_leaf_a.load(std::sync::atomic::Ordering::SeqCst);
    let after_b = granted_after_leaf_b.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        after_a > GRANULE && after_a < (6 << 20),
        "separate BuildView::Source cache grant must trim idle 4 MiB granule down to ~1 MiB after Leaf A (admit={granted_after_admit}, after_a={after_a}, after_b={after_b}, stats={stats:?})"
    );
    assert!(
        after_b > 2 * GRANULE,
        "Leaf B must grow the bound-source grant to 8 MiB alongside the trimmed ~1 MiB cache (admit={granted_after_admit}, after_a={after_a}, after_b={after_b}, stats={stats:?})"
    );
    assert_eq!(
        stats.pool_refusals, 0,
        "Leaf B's 8 MiB source read must succeed without false retry or disabling reuse: {stats:?}"
    );
    assert_eq!(
        stats.cache_hits, 2,
        "Parent A must still reuse Leaf A's cached subjects: {stats:?}"
    );
    assert_eq!(stats.subject_reads, 4, "{stats:?}");
    assert_eq!(pool.granted(), 0);
}
