//! GraphRAG, change requests, merge requests and history retention.

use crate::admin_mock::{sent, start};
use serde_json::{Value, json};
use sparkles_client::admin_types::GateOverride;
use sparkles_client::graphrag::{GraphragOptions, ReportReview};
use sparkles_client::proposals::{
    ChangeRequestCreate, ChangeRequestMerge, ChangeRequestPatch, ChangeRequestReview,
    ChangeRequestsOptions, MergeProposalCreate, MergeProposalPublish, MergeProposalReview,
};
use sparkles_client::retention::{Amount, PinSchedule, RetentionRequest};
use sparkles_client::{AdminOptions, Error};
use std::time::Duration;

fn task() -> Value {
    json!({
        "cancellable": true, "dataset": "ds", "id": "t1", "kind": "graphrag",
        "startedAt": "now", "state": "queued",
    })
}

fn merged() -> Value {
    json!({
        "changes": {"inserted": 2, "deleted": 1}, "conflicts": {"found": 0},
        "fastForward": false, "merged": true, "source": {}, "target": {}, "upToDate": false,
    })
}

#[tokio::test]
async fn graphrag_reports() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = GraphragOptions::new().config("themes");

    mock.json(
        200,
        json!({
            "dataset": "ds", "enabled": true, "available": true, "reportsGraph": "urn:r",
            "reports": {"reviewed": 2}, "levels": [{"level": 0, "communities": 3}],
            "lastBuild": {"tokens": 10}, "budget": {"tokensPerDay": 100}, "future": 1,
        }),
    );
    let status = ds.graphrag(&options).await.unwrap();
    assert_eq!(status.reports.unwrap()["reviewed"], 2);
    assert_eq!(status.extra["future"], 1);
    sent(&mock, "GET /ai/graphrag?config=themes", Value::Null);

    mock.json(202, task());
    assert_eq!(ds.build_graphrag(true, &options).await.unwrap().id, "t1");
    sent(
        &mock,
        "POST /ai/graphrag/build?config=themes",
        json!({"confirm": true}),
    );
    mock.json(202, task());
    ds.refresh_graphrag(false, &GraphragOptions::new())
        .await
        .unwrap();
    sent(
        &mock,
        "POST /ai/graphrag/refresh",
        json!({"confirm": false}),
    );
    mock.json(200, "");
    ds.confirm_graphrag("t1", true, &options).await.unwrap();
    sent(
        &mock,
        "POST /ai/graphrag/confirm?config=themes",
        json!({"task": "t1", "confirm": true}),
    );
    mock.json(
        200,
        json!({"dataset": "ds", "migrated": false, "configurations": []}),
    );
    let migration = ds.migrate_graphrag(&AdminOptions::new()).await.unwrap();
    assert!(!migration.migrated);
    sent(&mock, "POST /ai/graphrag/migrate", Value::Null);

    mock.json(
        200,
        json!({"available": true, "communities": [
            {"iri": "urn:c", "level": 1, "report": {"iri": "urn:r1", "status": "stale"}},
        ]}),
    );
    let list = ds.graphrag_communities(&options).await.unwrap();
    let report = list.communities[0].report.as_ref().unwrap();
    assert_eq!(report.status.as_deref(), Some("stale"));
    sent(
        &mock,
        "GET /ai/graphrag/communities?config=themes",
        Value::Null,
    );
    mock.json(
        200,
        json!({"iri": "urn:c", "members": [{"iri": "urn:a"}], "report": {
            "iri": "urn:r1", "findings": [{"text": "f", "cites": ["<<( s p o )>>"]}],
        }}),
    );
    let community = ds.graphrag_community("urn:c?a&b", &options).await.unwrap();
    assert_eq!(community.report.unwrap().findings.unwrap()[0].text, "f");
    sent(
        &mock,
        "GET /ai/graphrag/community?config=themes&iri=urn:c?a&b",
        Value::Null,
    );
    mock.json(200, json!({"report": "urn:r2", "status": "reviewed"}));
    let mut review = ReportReview::new("urn:r1");
    review.title = Some("Better".into());
    let reviewed = ds.review_graphrag_report(&review, &options).await.unwrap();
    assert_eq!(reviewed.report, "urn:r2");
    sent(
        &mock,
        "POST /ai/graphrag/review?config=themes",
        json!({"report": "urn:r1", "title": "Better"}),
    );

    // Memberships are a read of a branch, so a refusal is retried although it is a POST.
    let memberships = json!({
        "available": true, "memberships": [{"node": "urn:a", "community": "urn:c"}],
        "communities": [{"iri": "urn:c", "memberCount": 4}],
    });
    mock.json(503, json!({"error": "busy"}));
    mock.json(200, memberships);
    let nodes = ["urn:a".to_owned()];
    let found = client
        .dataset("ds@topic")
        .graphrag_memberships(&nodes, Some(1), &GraphragOptions::new())
        .await
        .unwrap();
    assert_eq!(found.communities[0].member_count, Some(4));
    assert_eq!(mock.count(), 2);
}

fn change_request(state: &str) -> Value {
    json!({
        "id": "c1", "dataset": "ds", "vocabulary": "books", "title": "T", "author": "a",
        "state": state, "status": "review", "merging": false, "source": "topic",
        "sourceId": "b1", "sourceHead": 9, "targetId": "b0", "yourRoles": ["reviewer"],
        "approvals": {"approved": true, "approvedBy": ["b"], "changesBy": [], "required": 1},
        "events": [{"kind": "review", "at": "now", "by": "b", "verdict": "approve", "head": 9}],
        "future": 1,
    })
}

#[tokio::test]
async fn change_requests() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.json(
        200,
        json!({"changeRequests": [change_request("review")], "next": "n2", "partial": true}),
    );
    let filter = ChangeRequestsOptions::new()
        .vocabulary("books")
        .state("open")
        .limit(3)
        .after("n1");
    let page = ds.change_requests(&filter).await.unwrap();
    assert_eq!(
        (page.next.as_deref(), page.partial),
        (Some("n2"), Some(true))
    );
    sent(
        &mock,
        "GET /change-requests?vocabulary=books&state=open&limit=3&after=n1",
        Value::Null,
    );

    mock.json(200, change_request("approved"));
    let request = ds.change_request("c1", &options).await.unwrap();
    assert!(request.approvals.approved);
    assert_eq!(request.events.unwrap()[0].head, Some(9));
    assert_eq!(request.extra["future"], 1);
    sent(&mock, "GET /change-requests/c1", Value::Null);

    mock.json(201, change_request("draft"));
    let mut create = ChangeRequestCreate::new("books", "topic", "T");
    create.review = Some(true);
    ds.create_change_request(&create, &options).await.unwrap();
    sent(
        &mock,
        "POST /change-requests",
        json!({"vocabulary": "books", "source": "topic", "title": "T", "review": true}),
    );

    mock.json(200, change_request("review"));
    let patch = ChangeRequestPatch {
        status: Some("review".into()),
        ..Default::default()
    };
    ds.update_change_request("c1", &patch, &options)
        .await
        .unwrap();
    sent(
        &mock,
        "PATCH /change-requests/c1",
        json!({"status": "review"}),
    );

    for (review, body) in [
        (
            ChangeRequestReview::approve(9),
            json!({"verdict": "approve", "head": 9}),
        ),
        (
            ChangeRequestReview::request_changes("fix"),
            json!({"verdict": "changes", "body": "fix"}),
        ),
        (
            ChangeRequestReview::comment("hm"),
            json!({"verdict": "comment", "body": "hm"}),
        ),
    ] {
        mock.json(200, change_request("review"));
        ds.review_change_request("c1", &review, &options)
            .await
            .unwrap();
        sent(&mock, "POST /change-requests/c1/reviews", body);
    }

    let merge = ChangeRequestMerge {
        message: Some("release".into()),
        expected_target: Some(7),
        gate_override: None,
    };
    mock.json(
        200,
        json!({"merge": merged(), "outcome": "commit", "commit": {"seq": 10}, "changes": {}}),
    );
    let preview = ds
        .preview_change_request_merge("c1", &merge, Some(20), &options)
        .await
        .unwrap();
    assert_eq!(preview.preview_outcome.as_deref(), Some("commit"));
    sent(
        &mock,
        "POST /change-requests/c1/merge",
        json!({"message": "release", "expect": {"target": 7}, "dryRun": true, "changes": 20}),
    );

    mock.json(200, merged());
    let result = ds.merge_change_request("c1", &merge, &options).await;
    assert!(result.unwrap().merged);
    sent(
        &mock,
        "POST /change-requests/c1/merge",
        json!({"message": "release", "expect": {"target": 7}}),
    );
    mock.json(200, merged());
    ds.merge_change_request("c1", &ChangeRequestMerge::default(), &options)
        .await
        .unwrap();
    sent(&mock, "POST /change-requests/c1/merge", json!({}));
}

fn merge_request(status: &str) -> Value {
    json!({
        "id": "m1", "datasetId": "d1", "title": "T", "description": "", "author": "a",
        "created": "now", "status": status, "revision": 4, "source": "topic",
        "sourceId": "b1", "sourceHead": 9, "target": "main", "targetId": "b0",
        "targetHead": 7, "stale": false, "archived": false, "gate": null, "commit": null,
        "reviews": [{"at": "now", "by": "b", "verdict": "approve", "body": ""}],
        "suites": [], "format": 1,
    })
}

#[tokio::test]
async fn merge_requests() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.json(
        200,
        json!({"requests": [{
            "id": "m1", "title": "T", "status": "draft", "source": "topic", "target": "main",
            "revision": 1, "archived": false,
        }]}),
    );
    let listed = ds.merge_requests(&options).await.unwrap();
    assert_eq!((listed[0].id.as_str(), listed[0].revision), ("m1", 1));
    sent(&mock, "GET /merge-requests", Value::Null);

    mock.json(200, merge_request("approved"));
    let request = ds.merge_request("m1", &options).await.unwrap();
    assert_eq!((request.revision, request.commit), (4, None));
    assert_eq!(request.reviews[0].verdict, "approve");
    sent(&mock, "GET /merge-requests/m1", Value::Null);

    mock.json(201, merge_request("draft"));
    let mut create = MergeProposalCreate::new("topic", "T");
    create.target = Some("main".into());
    ds.create_merge_request(&create, &options).await.unwrap();
    sent(
        &mock,
        "POST /merge-requests",
        json!({"source": "topic", "title": "T", "target": "main"}),
    );

    mock.json(200, merge_request("review"));
    ds.update_merge_request("m1", 4, "review", &options)
        .await
        .unwrap();
    sent(
        &mock,
        "PATCH /merge-requests/m1",
        json!({"revision": 4, "status": "review"}),
    );

    mock.json(200, merge_request("approved"));
    let mut review = MergeProposalReview::new(4, "approve");
    review.body = Some("fine".into());
    ds.review_merge_request("m1", &review, &options)
        .await
        .unwrap();
    sent(
        &mock,
        "POST /merge-requests/m1/reviews",
        json!({"revision": 4, "verdict": "approve", "body": "fine"}),
    );

    mock.json(200, merged());
    let mut publish = MergeProposalPublish::new(4);
    publish.gate_override = Some(GateOverride::new("urgent", vec!["shapes".into()]));
    publish.timeout = Some(2.5);
    let result = ds.publish_merge_request("m1", &publish, &options).await;
    assert!(result.unwrap().merged);
    sent(
        &mock,
        "POST /merge-requests/m1/merge",
        json!({"revision": 4, "gateOverride": {"reason": "urgent", "checks": ["shapes"]}, "timeout": 2.5}),
    );

    // A moved branch is a refusal of the revision.
    mock.json(409, json!({"error": "proposal stale"}));
    let error = ds
        .publish_merge_request("m1", &MergeProposalPublish::new(3), &options)
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(409));
    mock.request();

    // Requests name their branches themselves.
    let branch = client.dataset("ds@topic");
    for error in [
        branch.merge_requests(&options).await.map(|_| ()),
        branch.change_request("c1", &options).await.map(|_| ()),
        branch.graphrag(&GraphragOptions::new()).await.map(|_| ()),
    ] {
        assert!(matches!(error, Err(Error::Config(_))), "{error:?}");
    }
    assert_eq!(mock.count(), 0);
}

#[tokio::test]
async fn history_retention() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds@topic");
    let options = AdminOptions::new();
    let status = json!({
        "dataset": "ds", "datasetId": "d1", "head": 9,
        "retention": {"keepCommits": 10, "keepAge": "604800s"},
        "schedules": [{"prefix": "daily", "every": "86400s", "keepLast": 7}],
        "catalog": {"firstRetained": 1}, "changeLog": null,
        "reconstructable": [{"from": 3, "to": 9}], "reconstructableFromLog": null,
        "generations": [{
            "name": "g1", "baseSeq": 1, "endSeq": 9, "bytes": 5, "current": true,
            "heldBy": ["head"],
        }],
        "bytes": 0, "snapshots": 2,
        "cache": {"entries": 0, "bytes": 0, "hits": 0, "misses": 0, "materializations": 0},
    });

    mock.json(200, &status);
    let kept = ds.retention(&options).await.unwrap();
    assert_eq!(kept.reconstructable[0].from, 3);
    assert!(kept.change_log.is_none());
    sent(&mock, "GET /settings/retention?branch=topic", Value::Null);

    // The window goes back whole, and the members that stay unchanged are left out.
    mock.json(200, &status);
    let mut body = RetentionRequest::from_status(&kept);
    body.window.max_bytes = Some("10GiB".into());
    ds.set_retention(&body, &options).await.unwrap();
    sent(
        &mock,
        "PUT /settings/retention?branch=topic",
        json!({"keepCommits": 10, "keepAge": "604800s", "maxBytes": "10GiB"}),
    );

    mock.json(200, &status);
    let body = RetentionRequest {
        schedules: Some(vec![PinSchedule {
            prefix: "daily".into(),
            every: Duration::from_millis(86_399_500).into(),
            keep_last: 7,
        }]),
        catalog: Some(Default::default()),
        ..Default::default()
    };
    ds.set_retention(&body, &options).await.unwrap();
    sent(
        &mock,
        "PUT /settings/retention?branch=topic",
        json!({
            "schedules": [{"prefix": "daily", "every": 86400, "keepLast": 7}], "catalog": {},
        }),
    );
    assert_eq!(Amount::from(5), Amount::Number(5));
}
