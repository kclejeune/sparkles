"""Demo 2.1 replay on an embedded dataset. No server or model is involved."""

import json
from pathlib import Path

import pytest
import sparkles

PACK = Path(__file__).resolve().parents[3] / "testsuite/memory/demo21-core.json"


def test_demo21_agent_memory():
    pack = json.loads(PACK.read_text())
    ds = sparkles.Dataset()
    ds.update(pack["setup"])
    memory = ds.agent_memory
    assert memory.link_entities(pack["link"])["mentions"][0]["verdict"] == "exact"
    request = pack["template"]
    with pytest.raises(sparkles.InvalidInputError) as bad:
        memory.shape_template(dict(request, values={}))
    assert bad.value.code == "bad-argument"
    with pytest.raises(sparkles.NotFoundError) as missing:
        memory.shape_template({"shapesGraph": "urn:e4:missing"})
    assert missing.value.code == "template-unavailable"
    token = sparkles.CancelToken()
    token.cancel()
    with pytest.raises(sparkles.CancelledError):
        memory.recall(pack["recall"], cancel=token)
    ds.branches.create("trial")
    branch = memory.shape_template(dict(request, branch="trial"))["assertion"]
    assert branch["branch"] == "trial"
    memory.assert_facts(dict(branch, dryRun=False, idempotencyKey="trial"))
    assert memory.recall(dict(pack["recall"], branch="trial"))["citations"]
    draft = memory.shape_template(request)["assertion"]
    assert pack["expected"] in draft["facts"]
    draft["idempotencyKey"] = pack["key"]
    preview = memory.assert_facts(draft)
    assert not preview["committed"]
    assert not memory.recall(pack["recall"])["citations"]
    write = dict(draft, ifHead=preview["head"], dryRun=False)
    receipt = memory.assert_facts(write)
    assert receipt["committed"]
    assert receipt["activity"] == preview["activity"]
    retry = memory.assert_facts(dict(draft, dryRun=False))
    assert retry["alreadyApplied"] and retry["activity"] == receipt["activity"]
    recall = memory.recall(pack["recall"])
    assert recall["commit"] == receipt["commit"]
    assert any(c.get("reifier") for c in recall["citations"])
    assert "Review deployment" in json.dumps(recall["entities"])
    ds.close()
    with pytest.raises(sparkles.InvalidInputError, match="closed"):
        memory.recall(pack["recall"])
