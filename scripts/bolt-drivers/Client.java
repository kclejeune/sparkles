// The checks of client.py with the official Java driver.
// Usage: java -cp DRIVER Client.java URI VERSION

import java.time.*;
import java.util.*;
import org.neo4j.driver.*;
import org.neo4j.driver.exceptions.Neo4jException;

public class Client {
    static final String TOTAL = "UNWIND range(1, 5000) AS x RETURN x";

    static void check(boolean ok, Object what) {
        if (!ok) throw new AssertionError(String.valueOf(what));
    }

    static void fails(String code, Runnable run) {
        try {
            run.run();
        } catch (Neo4jException e) {
            check(e.code() != null && e.code().endsWith("." + code), e.code() + ", not " + code);
            return;
        }
        throw new AssertionError("no " + code);
    }

    static Map<String, Object> v(Object v) {
        return Collections.singletonMap("v", v);
    }

    public static void main(String[] args) {
        try (var driver = GraphDatabase.driver(args[0], AuthTokens.basic("reader", "reader-pw"))) {
            driver.verifyConnectivity();
            var eager =
                    driver.executableQuery("MATCH (p:Person) WHERE p.age > $min RETURN p")
                            .withParameters(Map.of("min", 35))
                            .execute();
            check(eager.records().size() == 1, eager);
            var node = eager.records().get(0).get("p").asNode();
            check(node.elementId().equals("http://example.org/bob") && node.hasLabel("Person"), node);
            check(node.asMap().equals(Map.of("name", List.of("Bob", "Robert"), "age", 41L)), node.asMap());
            var agreed = eager.summary().server().protocolVersion();
            check(agreed.equals(args[1]), "Bolt " + agreed + ", not " + args[1]);
            check(eager.summary().database().name().equals("t"), eager.summary().database());

            try (var session = driver.session()) {
                var values = new ArrayList<Object>();
                values.addAll(Arrays.asList(null, true, Long.MAX_VALUE, Long.MIN_VALUE, 1.5, "text \uD83D\uDE00"));
                values.add(Arrays.asList(1L, "x", null));
                values.add(Map.of("a", Map.of("b", List.of(2.5))));
                values.add(LocalDate.of(1969, 12, 31));
                values.add(LocalTime.of(23, 59, 59, 999_999_999));
                values.add(OffsetTime.of(1, 0, 0, 0, ZoneOffset.ofHours(14)));
                values.add(LocalDateTime.of(2024, 2, 29, 12, 0, 0, 5));
                values.add(ZonedDateTime.of(2024, 2, 29, 12, 0, 0, 5, ZoneOffset.ofHours(-14)));
                for (var v : values) {
                    var back = session.run("RETURN $v AS v", v(v)).single().get("v").asObject();
                    check(Objects.equals(back, v), back + ", not " + v);
                }
                var duration = Values.isoDuration(14, 3, 5, 7);
                check(session.run("RETURN $v AS v", v(duration)).single().get("v").equals(duration), duration);
                var refused =
                        List.of(
                                new byte[] {1},
                                OffsetTime.of(1, 0, 0, 0, ZoneOffset.ofHoursMinutes(14, 1)),
                                OffsetTime.of(1, 0, 0, 0, ZoneOffset.ofHours(-18)),
                                Values.isoDuration(1, -1, 0, 0),
                                Values.point(4326, 1, 2));
                for (var v : refused) {
                    fails("TypeError", () -> session.run("RETURN $v AS v", v(v)).consume());
                }
                var paths = session.run("MATCH p = (:Person {name: 'Carol'})-[:WORKS_FOR]->(c) RETURN p").list();
                var ids = new HashSet<String>();
                for (var p : paths) ids.add(p.get("p").asPath().relationships().iterator().next().elementId());
                check(ids.size() == 2, ids);
                fails("UnsupportedOperationError", () -> session.run("CREATE (n)").consume());
                fails("SyntaxError", () -> session.run("MATCH (").consume());
                check(session.run("MATCH (n:Nope) RETURN n").consume().notifications().size() == 1, "notifications");
                check(session.run("EXPLAIN MATCH (p:Person) RETURN p").consume().hasPlan(), "plan");
            }
            var config =
                    SessionConfig.builder()
                            .withDefaultAccessMode(AccessMode.READ)
                            .withDatabase("t")
                            .withFetchSize(7)
                            .build();
            try (var session = driver.session(config)) {
                check(session.run(TOTAL).list().size() == 5000, "rows");
                fails("AccessMode", () -> session.run("CREATE (n)").consume());
                long n =
                        session.executeRead(
                                tx -> tx.run("MATCH (p:Person) RETURN count(p) AS n").single().get("n").asLong());
                check(n == 4, n);
                check(!session.lastBookmarks().isEmpty(), "no bookmark");
                var limits =
                        TransactionConfig.builder()
                                .withTimeout(Duration.ofSeconds(30))
                                .withMetadata(Map.of("job", "test"))
                                .build();
                try (var tx = session.beginTransaction(limits)) {
                    var first = tx.run(TOTAL);
                    var second = tx.run("RETURN 1 AS x");
                    check(second.list().size() == 1 && first.list().size() == 5000, "rows");
                    tx.commit();
                }
            }
            try (var session = driver.session(SessionConfig.forDatabase("nope"))) {
                fails("DatabaseNotFound", () -> session.run("RETURN 1").consume());
            }
            try (var session = driver.session(SessionConfig.forDatabase("system"))) {
                var names = session.run("SHOW DATABASES YIELD name").list(r -> r.get(0).asString());
                check(names.equals(List.of("t")), names);
            }
        }
        try (var wrong = GraphDatabase.driver(args[0], AuthTokens.basic("reader", "wrong"))) {
            fails("Unauthorized", wrong::verifyConnectivity);
        }
    }
}
