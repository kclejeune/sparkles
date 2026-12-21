"""Exercise a registry wheel outside the source tree."""

from sparkles import Dataset

with Dataset() as ds:
    data = "".join(f'<urn:s{i}> <urn:p> "value" .\n' for i in range(10))
    assert ds.load(data, "nt") == 10
    assert len(list(ds.select("SELECT ?s { ?s <urn:p> ?o }"))) == 10
    assert ds.ask("ASK { <urn:s9> <urn:p> ?o }")
