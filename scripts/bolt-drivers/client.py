"""The checks of the Bolt listener with the official Python driver.

Usage: client.py URI VERSION, where VERSION is the Bolt version that the driver must agree
on. The other clients in this directory make the same checks.
"""
import sys
import traceback

import neo4j
import pytz
from neo4j.exceptions import AuthError, ClientError, Neo4jError
from neo4j.time import Date, DateTime, Duration, Time

uri, version = sys.argv[1:]
MOVES = "MATCH p = (:Person {name: 'Carol'})-[:WORKS_FOR]->(c) RETURN p"


def fails(code, run):
    try:
        run()
    except Neo4jError as e:
        assert e.code.endswith("." + code), (e.code, code)
    else:
        raise AssertionError(f"no {code}")


def report(kind, error, trace):
    """Name the lines of this file alone, since a trace quotes the source of the driver."""
    for frame in traceback.extract_tb(trace):
        if frame.filename == __file__:
            print(f"{frame.filename}:{frame.lineno}: {frame.line}", file=sys.stderr)
    print(f"{kind.__name__}: {error}", file=sys.stderr)


sys.excepthook = report
sys.unraisablehook = lambda _: None


VALUES = [
    None, True, 2**63 - 1, -(2**63), 1.5, "text \U0001F600", [1, "x", None], {"a": {"b": [2.5]}},
    Date(1969, 12, 31), Time(23, 59, 59, 999_999_999), Time(1, 0, 0, 0, tzinfo=pytz.FixedOffset(14 * 60)),
    DateTime(2024, 2, 29, 12, 0, 0, 5), DateTime(2024, 2, 29, 12, 0, 0, 5, tzinfo=pytz.FixedOffset(-14 * 60)),
    Duration(months=14, days=3, seconds=5, nanoseconds=7),
]
REFUSED = [
    bytearray(b"x"), Time(1, 0, tzinfo=pytz.FixedOffset(14 * 60 + 1)), Time(1, 0, tzinfo=pytz.FixedOffset(-18 * 60)),
    Duration(months=1, days=-1), neo4j.spatial.WGS84Point((1, 2)),
]

with neo4j.GraphDatabase.driver(uri, auth=("reader", "reader-pw")) as driver:
    driver.verify_connectivity()
    records, summary, keys = driver.execute_query(
        "MATCH (p:Person) WHERE p.age > $min RETURN p", min=35)
    (record,) = records
    node = record["p"]
    assert node.labels == {"Person"} and node.element_id == "http://example.org/bob"
    assert dict(node) == {"name": ["Bob", "Robert"], "age": 41}, dict(node)
    assert summary.query_type == "r" and summary.database == "t"
    assert summary.server.agent.startswith("Neo4j/"), summary.server.agent
    got = ".".join(map(str, summary.server.protocol_version))
    assert got == version, f"Bolt {got}, not {version}"

    with driver.session() as session:
        assert session.run("RETURN $v AS v", v=VALUES).single()["v"] == VALUES
        for v in REFUSED:
            fails("TypeError", lambda: session.run("RETURN $v AS v", v=v).consume())
        back = session.run("RETURN $v AS v", v=Duration(seconds=90_000)).single()["v"]
        assert back == Duration(days=1, seconds=3600), back
        paths = [r["p"] for r in session.run(MOVES)]
        ids = {p.relationships[0].element_id for p in paths}
        assert len(ids) == 2 and all(p.start_node["name"] == "Carol" for p in paths)
        for i in ids:
            found = session.run("MATCH ()-[r]->() WHERE elementId(r) = $i RETURN r", i=i)
            r = found.single()["r"]
            assert r.element_id == i and r.type == "WORKS_FOR"
        # a session has no access mode of its own, and only a write is refused
        fails("UnsupportedOperationError", lambda: session.run("CREATE (n)").consume())
        fails("SyntaxError", lambda: session.run("MATCH (").consume())
        notes = session.run("MATCH (n:Nope) RETURN n").consume().notifications
        assert notes, "no notification"
        plan = session.run("EXPLAIN MATCH (p:Person) RETURN p").consume().plan
        assert plan["operatorType"], plan

    count = "MATCH (p:Person) RETURN count(p) AS n"
    with driver.session(default_access_mode=neo4j.READ_ACCESS, database="t", fetch_size=7) as session:
        total = "UNWIND range(1, 5000) AS x RETURN x"
        assert [r["x"] for r in session.run(total)] == list(range(1, 5001))
        # a result that is not read to its end
        assert session.run(total).peek()["x"] == 1
        fails("AccessMode", lambda: session.run("CREATE (n)").consume())
        n = session.execute_read(lambda tx: [tx.run(count).single()["n"] for _ in range(2)])
        assert n == [4, 4]
        assert session.last_bookmarks().raw_values
        with session.begin_transaction(timeout=30, metadata={"job": "test"}) as tx:
            first, second = tx.run(total), tx.run("RETURN 1 AS x")
            assert second.single()["x"] == 1 and len(list(first)) == 5000
    with driver.session(database="nope") as session:
        fails("DatabaseNotFound", lambda: session.run(count).consume())
    with driver.session(database="system") as session:
        assert [r["name"] for r in session.run("SHOW DATABASES YIELD name")] == ["t"]
try:
    with neo4j.GraphDatabase.driver(uri, auth=("reader", "wrong")) as driver:
        driver.verify_connectivity()
except (AuthError, ClientError):
    pass
else:
    raise AssertionError("a wrong password is accepted")
