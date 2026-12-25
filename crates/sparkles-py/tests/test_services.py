import uuid

import pytest
import sparkles
from sparkles import Catalog, ConflictError, Dataset, InvalidInputError, NotFoundError

JOBS = {"format": 1, "profile": 2, "enabled": True,
        "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"], "concurrency": 4}},
        "destinations": {"sink": {"channel": "webhook", "definitions": ["collect"],
                                  "recipient": "urn:x-sparkles:principal:recipient"}}}


def test_job_lifecycle_and_gate(tmp_path):
    ds = Dataset.open(tmp_path / "jobs")
    jobs = ds.jobs
    jobs.configure({"format": 1, "profile": 1, "enabled": True, "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"]}}})
    assert jobs.settings()["control"]
    receipt = jobs.submit("collect", {"page": 1}, "k1")
    run = receipt["run"]
    assert jobs.submit("collect", {"page": 1}, "k1")["replayed"]
    assert len(jobs.list(definition="collect")["runs"]) == 1
    assert "payload" not in jobs.get(run)
    assert jobs.cancel(run)["state"] == "cancelled"
    assert not jobs.deliveries()
    jobs.put_recurring("daily", {"definition": "collect", "principal": "urn:x-sparkles:principal:embedded",
                                 "schedule": {"kind": "interval", "everyMs": 86400000}})
    assert jobs.pause_recurring("daily", True)["paused"]
    assert jobs.recurring()[0]["name"] == "daily"
    jobs.delete_recurring("daily")
    assert jobs.recurring() == []
    assert ds.gate.get("main") == []
    assert ds.gate.set("main", []) == []
    assert ds.gate.runs("main")["runs"] == []


def test_private_updates_and_lists():
    ds = Dataset.memory()
    q = ds.queries
    q.put("add", "INSERT { ?s <urn:p> 1 } WHERE {}", kind="update", owner="a",
          parameters={"s": {"type": "iri", "list": True}})
    assert q.get("add") is None
    assert q.get("add", owner="a")["definition"]["kind"] == "update"
    assert q.update("add", {"s": ["urn:a", "urn:b"]}, owner="a")["inserted"] == 2
    assert q.delete("add", owner="a")


def test_job_worker_leases_publication_and_replay(tmp_path):
    ds = Dataset.open(tmp_path / "jobs")
    jobs = ds.jobs
    jobs.configure(JOBS)
    assert jobs.claim() is None
    run = jobs.submit("collect", {"page": 1}, "k1")["run"]
    lease = jobs.claim(["collect"])
    assert lease["run"] == run
    assert lease["payload"] == {"page": 1}
    token = lease["token"]
    renewed = jobs.renew(run, token, extend_ms=5000, expected_version=lease["version"])
    assert renewed["version"] == lease["version"] + 1
    with pytest.raises(ConflictError) as stale:
        jobs.renew(run, token, expected_version=lease["version"])
    assert stale.value.code == "precondition-failed"
    with pytest.raises(ConflictError) as lost:
        jobs.renew(run, "wrong")
    assert lost.value.code == "lease-lost"

    operation = str(uuid.uuid4())
    line = '<urn:s> <urn:p> "v" <urn:g> .'
    with pytest.raises(InvalidInputError, match=r"insert\[1\]"):
        jobs.publish(run, token, operation, insert=[line, "not a quad"])
    event = {"destination": "sink", "eventType": "collector.changed", "schemaVersion": 1,
             "payload": {"page": 1}}
    result = {"insert": [line], "checkpoint": "page=2", "message": "page 1", "deliveries": [event]}
    receipt = jobs.publish(run, token, operation, **result)
    assert not receipt["replayed"]
    assert ds.ask('ASK { GRAPH <urn:g> { <urn:s> <urn:p> "v" } }')
    again = jobs.publish(run, token, operation, **result)
    assert again["replayed"] and again["commit"] == receipt["commit"]
    with pytest.raises(ConflictError) as conflict:
        jobs.publish(run, token, operation, insert=[])
    assert conflict.value.code == "publication-conflict"
    view = jobs.get(run)
    assert (view["state"], view["checkpoint"]) == ("succeeded", "page=2")

    (delivery,) = jobs.deliveries()
    assert delivery["state"] == "pending"
    with pytest.raises(ConflictError):
        jobs.resolve_delivery(delivery["id"], discard=True)
    with pytest.raises(NotFoundError):
        jobs.resolve_delivery(str(uuid.uuid4()), discard=True)


def test_job_worker_failures(tmp_path):
    jobs = Dataset.open(tmp_path / "jobs").jobs
    jobs.configure(JOBS)
    jobs.submit("collect", {}, "transient")
    lease = jobs.claim()
    failed = jobs.fail(lease["run"], lease["token"], "source unavailable", transient=True,
                       retry_after_ms=60_000, expected_version=lease["version"])
    assert failed["state"] == "retry-wait"
    with pytest.raises(ConflictError) as lost:
        jobs.fail(lease["run"], lease["token"], "again")
    assert lost.value.code == "lease-lost"
    assert jobs.claim() is None
    jobs.submit("collect", {}, "permanent")
    lease = jobs.claim()
    assert jobs.fail(lease["run"], lease["token"], "bad input")["state"] == "failed"
    assert jobs.resume() == {"recovery": None, "resumed": []}
    with pytest.raises(ConflictError):
        jobs.resume([lease["run"]])


@pytest.mark.skipif("backup" not in sparkles.FEATURES, reason="built without backup")
def test_restored_jobs_resume_by_selection(tmp_path):
    repo = sparkles.BackupRepository.open((tmp_path / "repo").as_uri())
    with Catalog(tmp_path / "catalog") as cat:
        ds = cat.create("src")
        ds.jobs.configure(JOBS)
        runs = [ds.jobs.submit("collect", {}, key)["run"] for key in ("a", "b")]
        ds.backups(repo).create("one")
        jobs = cat.restore(repo, "one", name="copy").jobs
        # the restored work waits for a decision
        assert jobs.claim() is None
        assert [jobs.get(run)["state"] for run in runs] == ["paused", "paused"]
        status = jobs.resume([runs[1]])
        assert status["resumed"] == [runs[1]]
        assert status["recovery"]["paused"] == 1
        assert jobs.claim()["run"] == runs[1]
        assert jobs.claim() is None
