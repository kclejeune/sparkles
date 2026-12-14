"""Publication, cancellation and ownership of RDF dump destinations."""

import gzip
import io
import json
import time

import pytest

from sparkles import CancelledError, CancelToken, Dataset, DefaultGraph, NamedNode, QueryTimeoutError


def test_dump_path_is_atomic_and_choices_are_independent(tmp_path):
    ds = Dataset()
    ds.load("<urn:s> <urn:p> 1 . <urn:g> { <urn:n> <urn:p> 2 . }", "trig")
    path = tmp_path / "rows.nq.gz"
    path.write_bytes(b"old")
    token = CancelToken()
    token.cancel()
    with pytest.raises(CancelledError):
        ds.dump(path, cancel=token)
    with pytest.raises(ValueError):
        ds.dump(path, compression="unknown")
    assert path.read_bytes() == b"old"
    assert list(tmp_path.iterdir()) == [path]

    ds.dump(path, "nt", from_graph=NamedNode("urn:g"))
    data = gzip.decompress(path.read_bytes())
    assert b"<urn:n>" in data and b"<urn:g>" not in data and b"<urn:s>" not in data
    ds.dump(path, compression="none")
    assert path.read_bytes() == ds.dump(format="nq")
    with pytest.raises(OSError, match="collected output"):
        ds.dump(format="nq", max_bytes=1)


def test_stream_reports_short_writes_and_remains_open():
    ds = Dataset()
    ds.load("<urn:s> <urn:p> 1 .", "ttl")

    class Sink(io.BytesIO):
        def write(self, data):
            if self.tell():
                raise OSError("out of space")
            return super().write(data[:1])

    sink = Sink()
    with pytest.raises(OSError, match="partial output.*out of space"):
        ds.dump(sink, "nt")
    assert len(sink.getvalue()) == 1


@pytest.mark.parametrize("deadline", [False, True])
def test_stream_stop_after_first_write(deadline):
    ds = Dataset()
    ds.load("<urn:s> <urn:p> 1 .", "ttl")
    token = CancelToken()

    class Sink(io.BytesIO):
        def write(self, data):
            n = super().write(data)
            if deadline:
                time.sleep(0.26)
            else:
                token.cancel()
            return n

    sink = Sink()
    error = QueryTimeoutError if deadline else CancelledError
    with pytest.raises(error, match="partial output") as caught:
        ds.dump(sink, "rj", cancel=token, timeout=0.25 if deadline else None)
    assert caught.value.code == ("timeout" if deadline else "cancelled")
    assert sink.getvalue() == b"{"


def test_stream_cancels_and_raises_during_first_write():
    ds = Dataset()
    ds.load("<urn:s> <urn:p> 1 .", "ttl")
    token = CancelToken()

    class Sink(io.BytesIO):
        def write(self, data):
            super().write(data[:1])
            token.cancel()
            raise OSError("first write failed")

    sink = Sink()
    with pytest.raises(CancelledError, match="partial output") as caught:
        ds.dump(sink, "rj", cancel=token)
    assert caught.value.code == "cancelled"
    assert sink.getvalue() == b"{"


def test_rdf_json_stream_groups_and_bounds():
    ds = Dataset(union_default_graph=True)
    ds.load("""
        <urn:d> <urn:p> 0 .
        <urn:g> { <urn:a> <urn:p> 1, 2 ; <urn:q> "hello"@en . }
        <urn:h> { <urn:a> <urn:p> 2 . <urn:b> <urn:p> <urn:o> . }
    """, "trig")
    with pytest.raises(OSError, match="collected output"):
        ds.dump(format="rj", max_bytes=1)
    assert set(json.loads(ds.dump(format="rj"))) == {"urn:d"}
    assert json.loads(ds.dump(format="rj", from_graph="urn:missing")) == {}
    obj = json.loads(ds.dump(format="rj", from_graph=DefaultGraph()))
    assert set(obj) == {"urn:a", "urn:b"}
    assert sorted(i["value"] for i in obj["urn:a"]["urn:p"]) == ["1", "2"]
    assert obj["urn:a"]["urn:q"] == [{"value": "hello", "lang": "en", "type": "literal"}]
    assert obj["urn:b"]["urn:p"] == [{"type": "uri", "value": "urn:o"}]
