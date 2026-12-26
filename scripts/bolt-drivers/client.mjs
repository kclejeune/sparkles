// The checks of client.py with the official JavaScript driver.
// Usage: node client.mjs URI VERSION
import assert from "node:assert/strict";
import neo4j from "neo4j-driver";

const [uri, version] = process.argv.slice(2);
const { int, types } = neo4j;
const MOVES = "MATCH p = (:Person {name: 'Carol'})-[:WORKS_FOR]->(c) RETURN p";
const COUNT = "MATCH (p:Person) RETURN count(p) AS n";
const TOTAL = "UNWIND range(1, 5000) AS x RETURN x";
const login = (password) => neo4j.driver(uri, neo4j.auth.basic("reader", password));

async function fails(code, run) {
  const e = await run().then(
    () => assert.fail(`no ${code}`),
    (e) => e,
  );
  assert.ok(e.code?.endsWith(`.${code}`), `${e.code}, not ${code}: ${e.message}`);
}

const values = [
  null, true, int("9223372036854775807"), int("-9223372036854775808"), 1.5, "text \u{1F600}",
  [int(1), "x", null], { a: { b: [2.5] } },
  new types.Date(int(1969), int(12), int(31)),
  new types.LocalTime(int(23), int(59), int(59), int(999_999_999)),
  new types.Time(int(1), int(0), int(0), int(0), int(14 * 3600)),
  new types.LocalDateTime(int(2024), int(2), int(29), int(12), int(0), int(0), int(5)),
  new types.DateTime(int(2024), int(2), int(29), int(12), int(0), int(0), int(5), int(-14 * 3600)),
  new types.Duration(int(14), int(3), int(5), int(7)),
];
const refused = [
  new Int8Array([1]),
  new types.Time(int(1), int(0), int(0), int(0), int(14 * 3600 + 60)),
  new types.Duration(int(1), int(-1), int(0), int(0)),
  new types.Point(int(4326), 1, 2),
];

const driver = login("reader-pw");
const info = await driver.getServerInfo();
const got = info.protocolVersion;
const agreed = typeof got === "number" ? got.toFixed(1) : `${got.major}.${got.minor}`;
assert.equal(agreed, version);
const query = "MATCH (p:Person) WHERE p.age > $min RETURN p";
const { records, summary } = await driver.executeQuery(query, { min: int(35) });
assert.equal(records.length, 1);
const node = records[0].get("p");
assert.deepEqual(node.labels, ["Person"]);
assert.equal(node.elementId, "http://example.org/bob");
assert.deepEqual(node.properties, { name: ["Bob", "Robert"], age: int(41) });
assert.equal(summary.queryType, "r");
assert.equal(summary.database.name, "t");

let session = driver.session();
const back = await session.run("RETURN $v AS v", { v: values });
assert.deepEqual(back.records[0].get("v"), values);
for (const v of refused) await fails("TypeError", () => session.run("RETURN $v AS v", { v }));
const paths = (await session.run(MOVES)).records.map((r) => r.get("p"));
const ids = new Set(paths.map((p) => p.segments[0].relationship.elementId));
assert.equal(ids.size, 2);
for (const i of ids) {
  const found = await session.run("MATCH ()-[r]->() WHERE elementId(r) = $i RETURN r", { i });
  assert.equal(found.records[0].get("r").elementId, i);
}
await fails("UnsupportedOperationError", () => session.run("CREATE (n)"));
await fails("SyntaxError", () => session.run("MATCH ("));
assert.equal((await session.run("MATCH (n:Nope) RETURN n")).summary.notifications.length, 1);
assert.ok((await session.run("EXPLAIN MATCH (p:Person) RETURN p")).summary.plan.operatorType);
await session.close();

session = driver.session({ defaultAccessMode: neo4j.session.READ, database: "t", fetchSize: 7 });
const total = await session.run(TOTAL);
assert.deepEqual(total.records.map((r) => r.get("x").toInt()), [...Array(5000)].map((_, i) => i + 1));
await fails("AccessMode", () => session.run("CREATE (n)"));
const n = await session.executeRead(async (tx) => (await tx.run(COUNT)).records[0].get("n"));
assert.ok(n.equals(4));
assert.ok(session.lastBookmarks().length > 0);
const tx = await session.beginTransaction({ timeout: 30_000, metadata: { job: "test" } });
const [first, second] = await Promise.all([tx.run(TOTAL), tx.run("RETURN 1 AS x")]);
assert.deepEqual([first.records.length, second.records.length], [5000, 1]);
await tx.commit();
await session.close();
session = driver.session({ database: "nope" });
await fails("DatabaseNotFound", () => session.run(COUNT));
await session.close();
session = driver.session({ database: "system" });
const names = (await session.run("SHOW DATABASES YIELD name")).records.map((r) => r.get("name"));
assert.deepEqual(names, ["t"]);
await session.close();
await driver.close();
const wrong = login("wrong");
await fails("Unauthorized", () => wrong.getServerInfo());
await wrong.close();
