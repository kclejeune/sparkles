"""The synchronous reader accepts the same split responses as the HTTP clients."""

import io
import json
import os
from pathlib import Path

import pytest
from sparkles import Literal, NamedNode, ParseError, RdfSyntaxError, Triple
from sparkles._sparkles import _HttpRows


@pytest.fixture(scope="module")
def cases():
    root = Path(__file__).resolve().parent.parent.parent.parent
    suite = root / "testsuite"
    if (
        not suite.is_dir()
        and not (root / "Cargo.toml").is_file()
        and os.environ.get("SPARKLES_PY_TEST_DEPS") != "required"
    ):
        pytest.skip("standalone tests need the shared testsuite/consolidation/results.json fixture")
    return json.loads((suite / "consolidation/results.json").read_text(encoding="utf-8"))


class SplitStream(io.BytesIO):
    def read(self, size=-1):
        return super().read(1 if size else 0)


def test_http_rows_split_inside_terms(cases):
    rows = _HttpRows(SplitStream(json.dumps(cases["solutions"], ensure_ascii=False).encode()), False)
    first, second = rows
    assert first["s"] == Literal("café", language="fr")
    assert first["absent"] is None
    nested = Triple(NamedNode("urn:s"), NamedNode("urn:p"), Literal("é"))
    assert second["s"] == nested
    first, second = _HttpRows(SplitStream(cases["quads"].encode()), True)
    assert first.graph_name == NamedNode("urn:g")
    assert first.object == Literal("café", language="fr")
    assert second.object == nested


@pytest.mark.parametrize("graph", [False, True])
def test_http_rows_refuse_incomplete_terms(graph, cases):
    data = cases["badQuads" if graph else "badSolutions"]
    with pytest.raises(RdfSyntaxError if graph else ParseError):
        list(_HttpRows(SplitStream(data.encode()), graph))
