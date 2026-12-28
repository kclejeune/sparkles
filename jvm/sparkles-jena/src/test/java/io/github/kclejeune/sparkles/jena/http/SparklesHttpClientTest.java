package io.github.kclejeune.sparkles.jena.http;

import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import org.apache.jena.graph.NodeFactory;
import org.apache.jena.riot.Lang;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.URI;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

import static java.nio.charset.StandardCharsets.UTF_8;
import static org.junit.jupiter.api.Assertions.*;

@Timeout(20)
class SparklesHttpClientTest {
    static final String JSON = "application/json";
    static final String RESULTS = "application/sparql-results+json";
    static final String DOC = """
        {"paths":{"/{ds}/data":{"put":{"parameters":[{"name":"receipt","in":"query"}]}},
        "/{ds}/update":{"post":{"parameters":[{"name":"receipt","in":"query"}],"requestBody":{"content":{
        "application/vnd.sparkles.update-preview+json":{}}}}},
        "/{ds}/query":{"post":{"parameters":[{"$ref":"#/components/parameters/mode"},
        {"in":"query","name":"timeout"},{"in":"query","name":"at"}]}}},
        "components":{"parameters":{"mode":{"name":"execution","in":"query","schema":{"enum":["streaming"]}}}}}
        """;
    static final String PREFIX = """
        {"head":{"vars":["s","absent"]},"results":{"bindings":[
        {"s":{"type":"uri","value":"urn:s"}}
        """;
    static final String COMMIT = """
        "commit":{"seq":9007199254740993,"kind":"update","inserted":1,"deleted":0}
        """;
    static final String RECEIPT = """
        {"dataset":"demo","datasetId":"01234567-89ab-4cde-8123-456789abcdef","committed":true,
        """ + COMMIT + "}";
    static final String INFO = """
        {"name":"demo","type":"mem","quads":1}
        """;
    interface Reply { void send(HttpExchange exchange) throws IOException; }
    private volatile Reply reply;
    private volatile String discovery = DOC;
    private volatile String path, method, request, contentType;
    private final AtomicInteger calls = new AtomicInteger();
    private final AtomicInteger discoveryCalls = new AtomicInteger();
    private HttpServer server;
    private SparklesHttpClient client;

    @BeforeEach void open() throws IOException {
        server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/prefix/", exchange -> {
            try (exchange) {
                if (exchange.getRequestURI().getPath().equals("/prefix/api/v1/openapi.json")) {
                    discoveryCalls.incrementAndGet();
                    send(exchange, 200, JSON, discovery);
                    return;
                }
                calls.incrementAndGet();
                path = exchange.getRequestURI().toString();
                method = exchange.getRequestMethod();
                contentType = exchange.getRequestHeaders().getFirst("Content-Type");
                request = new String(exchange.getRequestBody().readAllBytes(), UTF_8);
                reply.send(exchange);
            }
        });
        server.start();
        client = new SparklesHttpClient(URI.create("http://127.0.0.1:" + server.getAddress().getPort() + "/prefix/"), "demo");
    }

    @AfterEach void stop() { server.stop(0); }

    private static void send(HttpExchange ex, int status, String type, String text) throws IOException {
        ex.getResponseHeaders().add("Content-Type", type + "; charset=utf-8");
        byte[] bytes = text.getBytes(UTF_8);
        ex.sendResponseHeaders(status, bytes.length);
        ex.getResponseBody().write(bytes);
    }

    @Test void negotiates_options_and_keeps_unbound_variables() throws Exception {
        reply = ex -> send(ex, 200, RESULTS, PREFIX + "]}}");
        var options = new SparklesHttpClient.Options("commit:7", SparklesHttpClient.Execution.STREAMING,
                null, Duration.ofMillis(125), null);
        try (var rows = client.select("SELECT ?s ?absent { ?s ?p ?o }", options)) {
            assertEquals(List.of("s", "absent"), rows.variables());
            var row = rows.next();
            assertEquals("urn:s", row.get("s").getURI());
            assertNull(row.get("absent"));
            assertFalse(rows.hasNext());
        }
        assertEquals("/prefix/demo/query?at=commit%3A7&execution=streaming&timeout=0.125", path);
        assertEquals("application/sparql-query", contentType);
        assertEquals("POST", method);
        reply = ex -> send(ex, 200, RESULTS, "{\"head\":{},\"boolean\":true}");
        assertTrue(client.ask("ASK {}"));
        reply = ex -> send(ex, 200, "application/n-quads", "<urn:a> <urn:b> <urn:c> <urn:g> .\n");
        try (var graph = client.graph("CONSTRUCT WHERE { ?s ?p ?o }", SparklesHttpClient.Options.DEFAULT)) {
            assertEquals("urn:g", graph.next().getGraph().getURI());
            assertFalse(graph.hasNext());
        }
    }

    @Test void unsupported_options_and_preview_send_no_operation() throws Exception {
        var unsupported = new SparklesHttpClient.Options(null, SparklesHttpClient.Execution.EAGER, null, null, null);
        assertThrows(UnsupportedOperationException.class, () -> client.ask("ASK {}", unsupported));
        assertThrows(UnsupportedOperationException.class, () -> client.upload(
                () -> { throw new AssertionError("opened unsupported upload"); }, Lang.NTRIPLES, null, false));
        assertEquals(1, discoveryCalls.get());
        discovery = "{}";
        client.refreshCapabilities();
        assertEquals(2, discoveryCalls.get());
        assertThrows(UnsupportedOperationException.class, () -> client.update("CLEAR ALL"));
        assertThrows(UnsupportedOperationException.class, () -> client.preview("CLEAR ALL", 0));
        assertEquals(2, discoveryCalls.get());
        assertThrows(IllegalArgumentException.class, () -> client.preview("CLEAR ALL", 10001));
        assertEquals(0, calls.get());
    }

    @Test void preview_requires_matching_headers_status_body_and_envelope() throws Exception {
        String refused = """
            {"dryRun":true,"committed":false,"wouldCommit":true,"outcome":"rejected","head":1,
             "dataset":"demo","datasetId":"01234567-89ab-4cde-8123-456789abcdef","error":"guard","storage":{"status":"fits"},
             "graphs":[{"graph":null,"inserted":1,"deleted":0}],
            """ + COMMIT + "}";
        reply = ex -> {
            ex.getResponseHeaders().add("Sparkles-Dry-Run", "true");
            ex.getResponseHeaders().add("Sparkles-Dry-Run-Outcome", "rejected");
            send(ex, 422, JSON, refused);
        };
        var preview = client.preview("INSERT DATA { <urn:x> <urn:p> \"&update=CLEAR ALL\" }", 2);
        assertEquals(SparklesHttpClient.Outcome.REJECTED, preview.outcome());
        assertEquals("guard", preview.error());
        assertEquals(1, preview.graphs().get(0).inserted());
        assertEquals("application/vnd.sparkles.update-preview+json", contentType);
        assertTrue(request.contains("\"previewUpdate\""));
        assertFalse(request.contains("&"));
        reply = ex -> send(ex, 200, JSON, RECEIPT);
        assertThrows(IOException.class, () -> client.preview("CLEAR ALL", 0));
        assertEquals(2, calls.get());
    }

    @Test void preview_checks_storage_and_bounds_changed_quads() throws Exception {
        String success = """
            {"dryRun":true,"committed":false,"wouldCommit":true,"outcome":"commit","head":1,
             "dataset":"demo","datasetId":"01234567-89ab-4cde-8123-456789abcdef","storage":{"status":"fits"},
             "graphs":[{"graph":null,"inserted":1,"deleted":0}],
             "changes":{"total":1,"limit":1,"truncated":false,
               "quads":[{"op":"+","subject":"<urn:s>","predicate":"<urn:p>","object":"<urn:o>","graph":null}]},
            """ + COMMIT + "}";
        reply = confirmed(success);
        var preview = client.preview("INSERT DATA { <urn:s> <urn:p> <urn:o> }", 1);
        assertEquals("demo", preview.dataset());
        assertEquals(1, preview.changes().total());
        assertEquals(new SparklesHttpClient.QuadChange(true, null, "<urn:s>", "<urn:p>", "<urn:o>"),
                preview.changes().quads().get(0));
        assertThrows(IOException.class, () -> client.preview("CLEAR ALL", 0));
        reply = confirmed(success.replace("fits", "refused"));
        assertThrows(IOException.class, () -> client.preview("CLEAR ALL", 1));
        reply = confirmed(success.replace("graphs", "unknown"));
        assertThrows(IOException.class, () -> client.preview("CLEAR ALL", 1));
    }

    private static Reply confirmed(String body) {
        return ex -> {
            ex.getResponseHeaders().add("Sparkles-Dry-Run", "true");
            ex.getResponseHeaders().add("Sparkles-Dry-Run-Outcome", "commit");
            send(ex, 200, JSON, body);
        };
    }

    @Test void update_graph_store_and_admin_use_typed_reports() throws Exception {
        reply = ex -> send(ex, 200, JSON, RECEIPT);
        var r = client.update("INSERT DATA {}");
        assertEquals(9007199254740993L, r.commit().seq());
        assertEquals("/prefix/demo/update?receipt=true", path);
        assertTrue(r.committed());
        var closed = new AtomicBoolean();
        reply = ex -> send(ex, 201, JSON, "{\"receipt\":" + RECEIPT + "}");
        String triples = "<urn:a> <urn:b> <urn:c> .";
        var uploaded = client.upload(() -> new ByteArrayInputStream(triples.getBytes(UTF_8)) {
            @Override public void close() { closed.set(true); }
        }, Lang.NTRIPLES, NodeFactory.createURI("urn:g#x"), true);
        assertTrue(closed.get());
        assertEquals(triples, request);
        assertEquals("PUT", method);
        assertEquals("/prefix/demo/data?graph=urn%3Ag%23x&receipt=true", path);
        assertEquals(r.commit(), uploaded.commit());
        assertEquals(r.datasetId(), uploaded.datasetId());
        assertEquals(201, uploaded.metadata().status());
        reply = ex -> send(ex, 201, JSON, INFO);
        var info = client.create(SparklesHttpClient.Storage.MEMORY);
        assertEquals("/prefix/api/v1/datasets?dbName=demo&dbType=mem", path);
        assertEquals(info, client.dataset());
        reply = ex -> send(ex, 200, JSON, "{\"datasets\":[" + INFO + "]}");
        assertEquals(List.of(info), client.datasets());
        reply = ex -> ex.sendResponseHeaders(204, -1);
        client.delete();
        assertEquals("DELETE", method);
        assertEquals("/prefix/api/v1/datasets/demo", path);
    }

    @Test void contradictory_write_confirmations_are_unknown_and_never_replayed() {
        for (String body : List.of(
                RECEIPT.replace("demo", "other"),
                RECEIPT.replace("demo", "demo@other"),
                RECEIPT.replace("\"committed\"", "\"branch\":\"other\",\"committed\""),
                RECEIPT.replace("\"committed\"", "\"dryRun\":true,\"committed\""),
                RECEIPT.replace("\"kind\"", "\"ref\":\"commit:8\",\"kind\""),
                "{\"dryRun\":true,\"receipt\":" + RECEIPT + "}",
                "{\"dataset\":\"other\",\"receipt\":" + RECEIPT + "}")) {
            reply = ex -> send(ex, 200, JSON, body);
            int before = calls.get();
            assertThrows(SparklesHttpClient.UnknownWriteOutcome.class, () -> client.update("CLEAR ALL"));
            assertEquals(before + 1, calls.get());
        }
        for (String header : List.of("Sparkles-Commit", "Sparkles-Branch", "Sparkles-Dataset-Id",
                "Sparkles-Branch-Id", "Sparkles-Dry-Run", "Sparkles-Dry-Run-Outcome")) {
            reply = ex -> {
                if (header.equals("Sparkles-Commit")) ex.getResponseHeaders().add(header, "9007199254740993");
                ex.getResponseHeaders().add(header, "true");
                send(ex, 201, JSON, RECEIPT);
            };
            int before = calls.get();
            assertThrows(SparklesHttpClient.UnknownWriteOutcome.class, () -> client.upload(
                    () -> new ByteArrayInputStream(new byte[0]), Lang.NTRIPLES, null, true));
            assertEquals(before + 1, calls.get());
        }
    }

    @Test void branch_target_and_identity_are_verified_on_receipts() throws Exception {
        var target = new SparklesHttpClient(URI.create("http://127.0.0.1:" +
                server.getAddress().getPort() + "/prefix/"), "demo@dev");
        String id = "fedcba98-7654-4321-8123-456789abcdef";
        String branch = RECEIPT.replace("\"committed\"", "\"branch\":\"dev\",\"branchId\":\"" + id + "\",\"committed\"");
        reply = ex -> {
            ex.getResponseHeaders().add("Sparkles-Branch", "dev");
            ex.getResponseHeaders().add("Sparkles-Branch-Id", id);
            ex.getResponseHeaders().add("Sparkles-Commit", "9007199254740993");
            send(ex, 200, JSON, branch);
        };
        var receipt = target.update("CLEAR ALL");
        assertEquals("dev", receipt.metadata().branch());
        assertEquals(id, receipt.metadata().branchId());
        assertEquals("9007199254740993", receipt.metadata().headers().firstValue("Sparkles-Commit").orElseThrow());
        assertThrows(SparklesHttpClient.UnknownWriteOutcome.class, () -> client.update("CLEAR ALL"));
        reply = ex -> {
            ex.getResponseHeaders().add("Sparkles-Branch-Id", "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa");
            send(ex, 200, JSON, branch);
        };
        assertThrows(SparklesHttpClient.UnknownWriteOutcome.class, () -> target.update("CLEAR ALL"));
        reply = ex -> send(ex, 200, JSON, RECEIPT);
        assertThrows(SparklesHttpClient.UnknownWriteOutcome.class, () -> target.update("CLEAR ALL"));
    }

    @Test void preview_checks_target_head_and_preserves_bounded_error_detail() throws Exception {
        String body = """
            {"dryRun":true,"committed":false,"wouldCommit":true,"outcome":"commit","head":1,
             "dataset":"demo","datasetId":"01234567-89ab-4cde-8123-456789abcdef",
             "graphs":[],"storage":{"status":"fits"},
            """ + COMMIT + "}";
        reply = ex -> {
            ex.getResponseHeaders().add("Sparkles-Commit", "1");
            confirmed(body).send(ex);
        };
        assertEquals(1, client.preview("CLEAR ALL", 0).head());
        reply = ex -> {
            ex.getResponseHeaders().add("Sparkles-Commit", "9007199254740993");
            confirmed(body).send(ex);
        };
        assertThrows(IOException.class, () -> client.preview("CLEAR ALL", 0));
        reply = confirmed(body.replace("demo", "other"));
        assertThrows(IOException.class, () -> client.preview("CLEAR ALL", 0));
        reply = confirmed(body.replace("demo", "demo@dev"));
        assertThrows(IOException.class, () -> client.preview("CLEAR ALL", 0));
        reply = ex -> send(ex, 400, JSON, "bad SPARQL " + "x".repeat(8192) + "end-marker");
        var error = assertThrows(SparklesHttpClient.HttpError.class, () -> client.preview("oops", 0));
        assertEquals(400, error.status());
        assertTrue(error.getMessage().contains("bad SPARQL"));
        assertFalse(error.getMessage().contains("end-marker"));
        assertEquals(5, calls.get());
    }

    @Test void status_wrong_media_and_truncated_body_are_failures() {
        reply = ex -> send(ex, 429, JSON, "{\"error\":\"busy\"}");
        assertEquals(429, assertThrows(SparklesHttpClient.HttpError.class, () -> client.select("SELECT * {}")).status());
        reply = ex -> send(ex, 200, "text/html", "login");
        assertThrows(IOException.class, () -> client.ask("ASK {}"));
        reply = ex -> send(ex, 200, RESULTS, PREFIX + ",{\"s\":");
        assertThrows(RuntimeException.class, () -> {
            try (var rows = client.select("SELECT * {}")) { rows.forEachRemaining(row -> {}); }
        });
    }

    @Test void aborted_transfer_after_complete_json_is_not_success() {
        reply = ex -> {
            byte[] complete = (PREFIX + "]}}").getBytes(UTF_8);
            ex.getResponseHeaders().add("Content-Type", RESULTS);
            ex.getResponseHeaders().add("Connection", "close");
            ex.sendResponseHeaders(200, complete.length + 1);
            ex.getResponseBody().write(complete);
            ex.getResponseBody().flush();
        };
        assertThrows(RuntimeException.class, () -> {
            try (var rows = client.select("SELECT * {}")) { rows.forEachRemaining(row -> {}); }
        });
    }

    @Test void early_close_cancels_an_unfinished_response() throws Exception {
        CountDownLatch disconnected = new CountDownLatch(1);
        reply = ex -> {
            ex.getResponseHeaders().add("Content-Type", RESULTS);
            ex.sendResponseHeaders(200, 0);
            var out = ex.getResponseBody();
            out.write(PREFIX.getBytes(UTF_8));
            var block = ",{\"s\":{\"type\":\"uri\",\"value\":\"urn:s\"}}".repeat(2048).getBytes(UTF_8);
            try {
                for (int i = 0; i < 1024; i++) { out.write(block); out.flush(); }
            } catch (IOException closed) { disconnected.countDown(); }
        };
        var rows = client.select("SELECT * {}");
        try (rows) { assertEquals("urn:s", rows.next().get("s").getURI()); }
        assertFalse(rows.hasNext());
        assertTrue(disconnected.await(5, TimeUnit.SECONDS));
    }

    @Test void concurrent_capabilities_and_refresh_serialize_without_stale_overwrite() throws Exception {
        var pool = java.util.concurrent.Executors.newFixedThreadPool(4);
        var srv = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        srv.setExecutor(pool);
        var firstEntered = new CountDownLatch(1);
        var releaseFirst = new CountDownLatch(1);
        var hits = new AtomicInteger();
        var body = new java.util.concurrent.atomic.AtomicReference<>(DOC);
        srv.createContext("/api/v1/openapi.json", ex -> {
            try (ex) {
                int n = hits.incrementAndGet();
                if (n == 1) {
                    firstEntered.countDown();
                    try {
                        assertTrue(releaseFirst.await(5, TimeUnit.SECONDS));
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        throw new IOException(e);
                    }
                    send(ex, 200, JSON, DOC);
                } else {
                    send(ex, 200, JSON, body.get());
                }
            }
        });
        srv.start();
        try {
            var local = new SparklesHttpClient(URI.create("http://127.0.0.1:" + srv.getAddress().getPort()), "demo");
            var initialA = pool.submit(local::capabilities);
            assertTrue(firstEntered.await(5, TimeUnit.SECONDS));
            var initialB = pool.submit(local::capabilities);

            body.set("{}");
            var refresh = pool.submit(local::refreshCapabilities);
            Thread.sleep(100);
            assertEquals(1, hits.get(), "concurrent miss and refresh must wait on capabilitiesLock");

            releaseFirst.countDown();
            assertTrue(initialA.get(5, TimeUnit.SECONDS).preview());
            initialB.get(5, TimeUnit.SECONDS);
            assertFalse(refresh.get(5, TimeUnit.SECONDS).preview());
            assertFalse(local.capabilities().preview(), "newer refresh must not be overwritten by older discovery");
            assertEquals(2, hits.get(), "two initial misses share one fetch, followed by one explicit refresh");
        } finally {
            srv.stop(0);
            pool.shutdownNow();
        }
    }
}
