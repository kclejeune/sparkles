from sparkles import Dataset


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
