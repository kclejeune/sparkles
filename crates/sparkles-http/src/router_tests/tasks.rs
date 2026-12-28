//! Tasks: cancellation (`DELETE /$/tasks/{id}`), the `queued`/`cancelled` states and
//! `detail`, server-scoped tasks, and the restoring layer.

use super::*;
use sparkles_runtime::state::task_state;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// A task that runs until cancelled or until `stop` is set; it reports `queued`
/// first when `queued`.
pub(super) fn spin(
    st: &Arc<AppState>,
    dataset: &str,
    cancellable: bool,
    stop: Arc<AtomicBool>,
) -> String {
    let id = st.next_task_id();
    st.start_task_opts(id.clone(), "test", dataset, None, cancellable, move |h| {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(30) && !stop.load(Ordering::Relaxed) {
            if h.is_cancelled() {
                return Err(sparkles::Error::Cancelled.into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok("stopped".into())
    });
    id
}

pub(super) async fn wait_done(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    wait_task_done(st, id, Duration::from_secs(30), Duration::from_millis(5)).await
}

async fn delete(app: &Router, path: &str) -> Resp {
    send(
        app,
        empty_req(
            "POST",
            &format!(
                "{}/cancel",
                path.replace("/$/tasks/", "/api/v1/server/tasks/")
            ),
        ),
    )
    .await
}

async fn get(app: &Router, path: &str) -> Resp {
    get_uri(app, path).await
}

#[tokio::test]
async fn cancel_ends_a_task_cancelled() {
    let s = server();
    let id = spin(&s.state, "ds", true, Arc::default());
    let t = get(&s.app, &format!("/$/tasks/{id}")).await.json();
    assert_eq!(t["state"], "running");
    assert_eq!(t["cancellable"], true);
    assert!(t.get("detail").is_none(), "{t}");

    let r = delete(&s.app, &format!("/$/tasks/{id}")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(r.json()["id"], id.as_str());
    assert_eq!(r.json()["message"], "cancelling");

    let t = wait_done(&s.state, &id).await;
    assert_eq!(t.state, task_state::CANCELLED);
    assert_eq!(t.message.as_deref(), Some("cancelled"));
    assert!(!t.cancellable);
    // a finished task no longer accepts it
    let r = delete(&s.app, &format!("/$/tasks/{id}")).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "not-cancellable");
}

#[tokio::test]
async fn tasks_that_refuse_cancellation() {
    let s = server();
    let stop = Arc::new(AtomicBool::new(false));
    let id = spin(&s.state, "ds", false, stop.clone());
    let r = delete(&s.app, &format!("/$/tasks/{id}")).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "not-cancellable");
    assert!(
        r.json()["error"]
            .as_str()
            .unwrap()
            .contains("does not accept")
    );
    stop.store(true, Ordering::Relaxed);
    let t = wait_done(&s.state, &id).await;
    assert_eq!(t.state, task_state::DONE);
    assert_eq!(t.message.as_deref(), Some("stopped"));

    let r = delete(&s.app, "/$/tasks/nope").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn queued_state_detail_and_other_errors() {
    let s = server();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let id = s.state.next_task_id();
    s.state
        .start_task_opts(id.clone(), "test", "ds", None, true, move |h| {
            // The detail comes first. A client polls the task and may read it between
            // the two updates, so the state that the test waits for must be the last one
            // set, or the poll can see `queued` before the detail is there.
            h.set_detail(serde_json::json!({"level": "exists"}));
            h.set_state(task_state::QUEUED);
            while !stop2.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(2));
            }
            h.set_state(task_state::RUNNING);
            h.set_cancellable(false);
            anyhow::bail!("broken")
        });
    let t0 = Instant::now();
    let t = loop {
        let t = get(&s.app, &format!("/$/tasks/{id}")).await.json();
        if t["state"] == "queued" || t0.elapsed() > Duration::from_secs(10) {
            break t;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    assert_eq!(t["state"], "queued");
    assert_eq!(t["detail"]["level"], "exists");
    stop.store(true, Ordering::Relaxed);
    let t = wait_done(&s.state, &id).await;
    // an error that is not a cancellation fails the task
    assert_eq!(t.state, task_state::FAILED);
    let message = t.message.unwrap();
    assert!(!message.contains("broken"), "{message}");
    assert!(message.starts_with("internal: "), "{message}");
    assert!(message.contains(&id), "{message}");
    assert_eq!(t.detail.unwrap()["level"], "exists");
}

/// The task list redacts the text of an unexpected failure and names the task, whose id
/// finds the cause in the log. A failure that a caller can act on keeps its text.
#[tokio::test]
async fn failed_tasks_show_public_messages_only() {
    /// Makes an error whose cause holds the given text.
    type Failure = fn(&str) -> anyhow::Error;
    let s = server();
    let marker = "/srv/marker-secret/databases/ds";
    let failures: [(Failure, Option<&str>); 5] = [
        (|m| anyhow::anyhow!("open {m}"), None),
        (
            |m| anyhow::Error::new(std::io::Error::other(m.to_string())).context("reading a file"),
            None,
        ),
        (|m| sparkles::Error::Corrupt(m.into()).into(), None),
        (
            |_| sparkles::Error::invalid("the shape is wrong").into(),
            Some("the shape is wrong"),
        ),
        (
            |_| sparkles_runtime::state::TaskFailure::error("the index was dropped"),
            Some("the index was dropped"),
        ),
    ];
    for (failure, public) in failures {
        let task = s
            .state
            .start_task("test", "ds", move |_| Err(failure(marker)));
        assert_eq!(
            wait_done(&s.state, &task.id).await.state,
            task_state::FAILED
        );
        let t = get(&s.app, &format!("/$/tasks/{}", task.id)).await.json();
        let message = t["message"].as_str().unwrap();
        match public {
            Some(text) => assert_eq!(message, text),
            None => {
                assert!(!t.to_string().contains("marker-secret"), "{t}");
                assert!(message.starts_with("internal: "), "{message}");
                assert!(message.contains(&task.id), "{message}");
            }
        }
    }
}

#[tokio::test]
async fn server_scoped_tasks_are_listed_for_server_admins() {
    let s = server();
    let stop = Arc::new(AtomicBool::new(false));
    let id = spin(&s.state, "", true, stop.clone());
    // without auth, the caller is the local server admin
    let list = get(&s.app, "/$/tasks").await.json();
    let t = list
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id.as_str())
        .unwrap();
    assert_eq!(t["dataset"], "");
    let r = delete(&s.app, &format!("/$/tasks/{id}")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(wait_done(&s.state, &id).await.state, task_state::CANCELLED);
}

#[tokio::test]
async fn restoring_datasets_answer_503() {
    let s = server();
    let ask = |app: Router| async move {
        send(
            &app,
            Request::get("/ds/sparql?query=ASK%7B%7D")
                .body(Body::empty())
                .unwrap(),
        )
        .await
    };
    assert_eq!(ask(s.app.clone()).await.status, StatusCode::OK);
    let restoring = s
        .state
        .catalog
        .reserve("ds", sparkles::catalog::ReservationKind::Restore, "7")
        .unwrap();
    let r = ask(s.app.clone()).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    let j = r.json();
    assert_eq!(j["code"], "dataset-restoring");
    assert!(j["error"].as_str().unwrap().contains("task 7"), "{j}");
    let res = s
        .app
        .clone()
        .oneshot(Request::get("/$/datasets/ds").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers()[header::RETRY_AFTER], "5");
    // routes without that dataset are not affected
    assert_eq!(get(&s.app, "/$/tasks").await.status, StatusCode::OK);
    assert_eq!(get(&s.app, "/$/datasets").await.status, StatusCode::OK);
    drop(restoring);
    assert_eq!(ask(s.app.clone()).await.status, StatusCode::OK);
}

/// An upload is listed only once it has run for a second. Here it waits for the writer.
#[tokio::test]
async fn a_long_upload_is_listed_as_a_load() {
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let upload = |id: &str| {
        let request = Request::post("/ds/upload")
            .header(header::CONTENT_TYPE, "application/n-triples")
            .header("x-request-id", id)
            .body(Body::from("<urn:upload> <urn:p> <urn:o> .\n"))
            .unwrap();
        let app = s.app.clone();
        tokio::spawn(async move { send(&app, request).await })
    };
    let r = upload("short").await.unwrap();
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(get(&s.app, "/$/tasks").await.json(), serde_json::json!([]));

    let writer = ds.store.write();
    let waiting = upload("long");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // The writer is still held, so the load has nothing to report yet. The short upload
    // ended more than a second ago and is not listed.
    let tasks = get(&s.app, "/$/tasks").await.json();
    let [task] = tasks.as_array().unwrap().as_slice() else {
        panic!("{tasks}");
    };
    assert_eq!(task["state"], "running");
    assert_eq!(task["detail"]["requestId"], "long");
    assert_eq!(task["detail"]["branch"], "main");
    assert!(!waiting.is_finished());
    drop(writer);
    let r = waiting.await.unwrap();
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let tasks = get(&s.app, "/$/tasks").await.json();
    let [task] = tasks.as_array().unwrap().as_slice() else {
        panic!("{tasks}");
    };
    assert_eq!(task["kind"], "load");
    assert_eq!(task["dataset"], "ds");
    assert_eq!(task["state"], "done");
    assert_eq!(task["message"], "loaded 1 quads");
    assert_eq!(task["detail"]["requestId"], "long");
    assert_eq!(task["cancellable"], false);
}

/// The estimate of a running load reaches a client that polls the task.
#[tokio::test]
async fn a_running_load_shows_its_estimate() {
    use sparkles::task::{LoadPhase, LoadProgress};
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let task = sparkles_runtime::state::LoadTask::new(&s.state, &ds, Some("r1"));
    let mut p = LoadProgress::default();
    p.phase = LoadPhase::Indexing;
    p.fraction = 0.75;
    p.quads = 1_200_000;
    p.elapsed = Duration::from_secs(30);
    task.report(&p);
    let list = get(&s.app, "/$/tasks").await.json();
    assert_eq!(list[0]["phase"], "indexing");
    assert_eq!(list[0]["progress"], 0.75);
    assert!(list[0].get("estimatedRemainingMs").is_none(), "{list}");

    p.estimated_remaining = Some(Duration::from_secs(10));
    task.report(&p);
    let id = list[0]["id"].as_str().unwrap();
    let shown = get(&s.app, &format!("/$/tasks/{id}")).await.json();
    assert_eq!(shown["estimatedRemainingMs"], 10_000);
    assert_eq!(shown["message"], "indexing · 1.2M quads");
    task.finish(Ok(1_200_000));
    let shown = get(&s.app, &format!("/$/tasks/{id}")).await.json();
    assert_eq!(shown["state"], "done");
    assert!(shown.get("estimatedRemainingMs").is_none(), "{shown}");
}
