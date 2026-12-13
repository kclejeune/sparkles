"""Publication, cancellation and ownership of RDF dump destinations."""

import gzip
import io

import pytest

from sparkles import CancelledError, CancelToken, Dataset, NamedNode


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
