"""The synchronous reader accepts the same split responses as the HTTP clients."""

import io
import json
from pathlib import Path

import pytest
from sparkles import Literal, NamedNode, ParseError, RdfSyntaxError, Triple
from sparkles._sparkles import _HttpRows

CASES = json.loads(
    (Path(__file__).resolve().parents[3] / "testsuite/consolidation/results.json").read_text()
)


class SplitStream(io.BytesIO):
    def read(self, size=-1):
        return super().read(1 if size else 0)


def test_http_rows_split_inside_terms():
    rows = _HttpRows(SplitStream(json.dumps(CASES["solutions"], ensure_ascii=False).encode()), False)
    first, second = rows
    assert first["s"] == Literal("café", language="fr")
    assert first["absent"] is None
    nested = Triple(NamedNode("urn:s"), NamedNode("urn:p"), Literal("é"))
    assert second["s"] == nested
    first, second = _HttpRows(SplitStream(CASES["quads"].encode()), True)
    assert first.graph_name == NamedNode("urn:g")
    assert first.object == Literal("café", language="fr")
    assert second.object == nested


@pytest.mark.parametrize("graph", [False, True])
def test_http_rows_refuse_incomplete_terms(graph):
    data = CASES["badQuads" if graph else "badSolutions"]
    with pytest.raises(RdfSyntaxError if graph else ParseError):
        list(_HttpRows(SplitStream(data.encode()), graph))
