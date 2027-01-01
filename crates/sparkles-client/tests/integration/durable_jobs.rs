//! Durable jobs: submissions, worker leases, publications, deliveries and schedules.

use crate::admin_mock::{sent, start};
use serde_json::{Value, json};
use sparkles_client::jobs::{
    JobClaim, JobDeliveriesOptions, JobEvent, JobFailure, JobInput, JobPublish, JobRenew,
    JobSchedule, JobSubmission, JobsOptions, LeaseToken, RecurringJobDefinition,
};
use sparkles_client::{AdminOptions, CancellationToken, Error};
use std::time::Duration;

fn run(state: &str) -> Value {
    json!({
        "id": "r/1", "state": state, "definition": "import", "revision": "d1",
        "kind": "sync", "kindVersion": 1, "version": 3, "generation": 1, "attempts": 1,
        "operation": "o1", "principal": "urn:sparkles:user:a", "payloadDigest": "p1",
        "submittedCommit": 7, "submittedMs": 1000, "inputs": [{"branchId": "b1", "seq": 7}],
        "future": true,
    })
}

fn submitted() -> Value {
    json!({"run": "r/1", "state": "queued", "version": 1, "commit": 7, "replayed": false})
}

#[tokio::test]
async fn runs_are_submitted_listed_and_ended() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.json(200, submitted());
    let mut body = JobSubmission::new("import", "key-1");
    body.payload = json!({"file": "a.ttl"}).as_object().cloned();
    body.inputs.push(JobInput {
        branch_id: "b1".into(),
        seq: 7,
    });
    body.expected_revision = Some("d1".into());
    let receipt = ds.submit_job(&body, &options).await.unwrap();
    assert_eq!((receipt.run.as_str(), receipt.replayed), ("r/1", false));
    sent(
        &mock,
        "POST /jobs",
        json!({
            "definition": "import", "idempotencyKey": "key-1", "payload": {"file": "a.ttl"},
            "inputs": [{"branchId": "b1", "seq": 7}], "expectedRevision": "d1",
        }),
    );

    mock.json(200, json!({"runs": [run("queued")], "nextCursor": 12}));
    let page = JobsOptions::new()
        .state("queued")
        .definition("import")
        .limit(5)
        .cursor(20);
    let runs = ds.jobs(&page).await.unwrap();
    assert_eq!(runs.next_cursor, Some(12));
    assert!(!runs.runs[0].is_finished());
    assert_eq!(runs.runs[0].extra["future"], true);
    sent(
        &mock,
        "GET /jobs?state=queued&definition=import&limit=5&cursor=20",
        Value::Null,
    );

    mock.json(200, run("succeeded"));
    assert!(ds.job("r/1", &options).await.unwrap().is_finished());
    sent(&mock, "GET /jobs/r%2F1", Value::Null);

    mock.json(200, run("cancelled"));
    let ended = ds.cancel_job("r/1", &options).await.unwrap();
    assert_eq!(ended.state, "cancelled");
    sent(&mock, "POST /jobs/r%2F1/cancel", Value::Null);

    mock.json(200, submitted());
    ds.retry_job("r/1", "key-2", &options).await.unwrap();
    sent(
        &mock,
        "POST /jobs/r%2F1/retry",
        json!({"idempotencyKey": "key-2"}),
    );

    mock.json(
        200,
        json!({"resumed": ["r/1"], "recovery": {
            "id": "c1", "phase": "awaiting-decision", "sourceDataset": "s", "captureCommit": 7,
            "captureMs": 1, "startedMs": 2, "paused": 0, "resumed": 1, "cancelled": 0,
            "ended": true,
        }}),
    );
    let resume = ["r/1".to_owned()];
    let recovery = ds.recover_jobs(&resume, &options).await.unwrap();
    assert!(recovery.recovery.unwrap().ended);
    sent(&mock, "POST /jobs/recover", json!({"resume": ["r/1"]}));
}

#[tokio::test]
async fn a_claimed_payload_is_any_json_value() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let (claim, options) = (JobClaim::default(), AdminOptions::new());
    // the server stores `null` for a submission without a payload
    for payload in [
        json!(null),
        json!({"file": "a.ttl"}),
        json!([1, "b"]),
        json!("text"),
        json!(3),
    ] {
        mock.json(
            200,
            json!({
                "run": "r1", "attempt": "a1", "number": 1, "definition": "import", "kind": "sync",
                "kindVersion": 1, "version": 2, "generation": 1, "token": "hush",
                "leaseExpiresMs": 9, "graphs": [], "inputs": [], "payload": payload,
            }),
        );
        let job = ds.claim_job(&claim, &options).await.unwrap().unwrap();
        assert_eq!(job.payload, payload);
        mock.request();
    }
}

#[tokio::test]
async fn a_worker_claims_renews_publishes_and_fails_under_its_lease() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.json(204, "");
    let claim = JobClaim {
        definitions: vec!["import".into()],
    };
    assert!(ds.claim_job(&claim, &options).await.unwrap().is_none());
    sent(
        &mock,
        "POST /jobs/claim",
        json!({"definitions": ["import"]}),
    );

    mock.json(
        200,
        json!({
            "run": "r1", "attempt": "a1", "number": 1, "definition": "import", "kind": "sync",
            "kindVersion": 1, "version": 2, "generation": 1, "token": "hush",
            "leaseExpiresMs": 9, "graphs": ["urn:g"], "inputs": [], "payload": {},
        }),
    );
    let job = ds.claim_job(&JobClaim::default(), &options).await.unwrap();
    let job = job.unwrap();
    assert!(!format!("{job:?}").contains("hush"), "{job:?}");
    assert_eq!(job.token.as_str(), "hush");
    let claimed = sent(&mock, "POST /jobs/claim", json!({}));
    assert_eq!(claimed.lease, None);

    mock.json(
        200,
        json!({"run": "r1", "version": 3, "leaseExpiresMs": 20}),
    );
    let renew = JobRenew {
        extend_ms: Some(5000),
        expected_version: Some(2),
    };
    let renewed = ds.renew_job(&job.run, &job.token, &renew, &options).await;
    assert_eq!(renewed.unwrap().lease_expires_ms, 20);
    let seen = sent(
        &mock,
        "POST /jobs/r1/renew",
        json!({"extendMs": 5000, "expectedVersion": 2}),
    );
    assert_eq!(seen.lease.as_deref(), Some("hush"));

    mock.json(
        200,
        json!({
            "run": "r1", "publication": "u1", "commit": 8, "committed": true, "inserted": 1,
            "deleted": 0, "replayed": false, "version": 4,
        }),
    );
    let mut result = JobPublish::new("u1");
    result.insert.push("<urn:a> <urn:p> \"1\" <urn:g> .".into());
    result.checkpoint = Some("c2".into());
    result.deliveries.push(JobEvent {
        destination: "hook".into(),
        event_type: "done".into(),
        schema_version: 1,
        payload: json!({"n": 1}),
        stream: None,
    });
    let published = ds
        .publish_job(&job.run, &job.token, &result, &options)
        .await;
    assert_eq!(published.unwrap().commit, 8);
    let seen = sent(
        &mock,
        "POST /jobs/r1/publish",
        json!({
            "operation": "u1", "insert": ["<urn:a> <urn:p> \"1\" <urn:g> ."],
            "checkpoint": "c2",
            "deliveries": [{
                "destination": "hook", "eventType": "done", "schemaVersion": 1,
                "payload": {"n": 1},
            }],
        }),
    );
    assert_eq!(seen.lease.as_deref(), Some("hush"));

    mock.json(200, run("retry-wait"));
    let failure = JobFailure {
        transient: true,
        retry_after_ms: Some(100),
        reason: Some("upstream".into()),
        expected_version: None,
    };
    let kept = LeaseToken::new("kept");
    let failed = ds.fail_job("r1", &kept, &failure, &options).await.unwrap();
    assert_eq!(failed.state, "retry-wait");
    let seen = sent(
        &mock,
        "POST /jobs/r1/fail",
        json!({"transient": true, "retryAfterMs": 100, "reason": "upstream"}),
    );
    assert_eq!(seen.lease.as_deref(), Some("kept"));
}

#[tokio::test]
async fn deliveries_and_recurring_jobs() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    let delivery = json!({
        "id": "e1", "run": "r1", "commit": 8, "destination": "hook", "eventType": "done",
        "schemaVersion": 1, "payloadDigest": "p", "state": "dead-letter", "attempts": 5,
        "createdMs": 1, "nextEligibleMs": 2, "possibleDuplicate": true, "stream": null,
    });
    mock.json(200, json!([delivery]));
    let page = JobDeliveriesOptions::new().after("e0").limit(2);
    let deliveries = ds.job_deliveries(&page).await.unwrap();
    assert!(deliveries[0].possible_duplicate);
    sent(&mock, "GET /jobs/deliveries?after=e0&limit=2", Value::Null);

    mock.json(200, &delivery);
    ds.resolve_job_delivery("e1", true, &options).await.unwrap();
    sent(&mock, "POST /jobs/deliveries/e1", json!({"discard": true}));

    let recurring = json!({
        "name": "nightly", "revision": "v1", "paused": false, "nextMs": 5, "skipped": 0,
        "skippedIsLowerBound": false, "updatedBy": null,
        "definition": {
            "definition": "import", "principal": "sync",
            "schedule": {"kind": "cron", "expression": "0 2 * * *"}, "overlap": "skip",
        },
    });
    mock.json(200, json!([recurring]));
    let listed = ds.recurring_jobs(&options).await.unwrap();
    assert!(
        matches!(&listed[0].definition.schedule, JobSchedule::Cron { expression } if expression == "0 2 * * *")
    );
    sent(&mock, "GET /jobs/recurring", Value::Null);

    mock.json(200, &recurring);
    let schedule = JobSchedule::Interval { every_ms: 60_000 };
    let mut definition = RecurringJobDefinition::new("import", "sync", schedule);
    definition.catch_up = Some(2);
    ds.put_recurring_job("nightly", &definition, &options)
        .await
        .unwrap();
    sent(
        &mock,
        "PUT /jobs/recurring/nightly",
        json!({"definition": {
            "definition": "import", "principal": "sync", "catchUp": 2,
            "schedule": {"kind": "interval", "everyMs": 60_000},
        }}),
    );

    mock.json(200, &recurring);
    ds.pause_recurring_job("nightly", true, &options)
        .await
        .unwrap();
    sent(
        &mock,
        "POST /jobs/recurring/nightly",
        json!({"paused": true}),
    );

    mock.json(204, "");
    ds.delete_recurring_job("nightly", &options).await.unwrap();
    sent(&mock, "DELETE /jobs/recurring/nightly", Value::Null);
}

#[tokio::test]
async fn refusals_and_call_controls_apply_to_jobs() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");

    // A lost lease is a structured refusal that is not repeated.
    mock.json(412, json!({"error": "another version", "code": "stale"}));
    let token = LeaseToken::new("t");
    let error = ds
        .renew_job("r1", &token, &JobRenew::default(), &AdminOptions::new())
        .await
        .unwrap_err();
    assert_eq!((error.status(), error.code()), (Some(412), Some("stale")));
    assert!(!format!("{error:?}").contains("\"t\""));
    mock.request();

    let cancel = CancellationToken::new();
    cancel.cancel();
    let options = AdminOptions::new()
        .cancel(cancel)
        .deadline(Duration::from_secs(5));
    let error = ds.recurring_jobs(&options).await.unwrap_err();
    assert!(matches!(error, Error::Cancelled), "{error:?}");

    // Jobs belong to the dataset and not to a branch.
    let branch = client.dataset("ds@topic");
    let error = branch.jobs(&JobsOptions::new()).await.unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error:?}");
    assert_eq!(mock.count(), 0);
}
