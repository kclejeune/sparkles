package io.github.kclejeune.sparkles.jena.http;

import org.apache.jena.riot.Lang;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;
import org.junit.jupiter.api.condition.EnabledIfEnvironmentVariable;
import org.junit.jupiter.api.io.TempDir;

import java.io.ByteArrayInputStream;
import java.net.URI;
import java.nio.file.Path;
import java.util.concurrent.TimeUnit;
import java.util.regex.Pattern;

import static java.nio.charset.StandardCharsets.UTF_8;
import static org.junit.jupiter.api.Assertions.*;

/** Set SPARKLES_JVM_HTTP_SERVER to the server binary to exercise the wire contract. */
@EnabledIfEnvironmentVariable(named = "SPARKLES_JVM_HTTP_SERVER", matches = ".+")
class SparklesHttpIntegrationTest {
    @Test @Timeout(40)
    void live_server(@TempDir Path dir) throws Exception {
        var server = new ProcessBuilder(System.getenv("SPARKLES_JVM_HTTP_SERVER"), "serve",
                "--host", "127.0.0.1", "--port", "0", "--data-dir", dir.toString())
                .redirectErrorStream(true).start();
        try (var logs = server.inputReader()) {
            var address = Pattern.compile("listening on (http://127[.]0[.]0[.]1:[0-9]+/)");
            URI root = null;
            for (String line; (line = logs.readLine()) != null;) {
                var match = address.matcher(line);
                if (match.find()) root = URI.create(match.group(1));
                if (line.contains("ready true")) break;
            }
            assertNotNull(root);
            var client = new SparklesHttpClient(root, "books");
            assertEquals("books", client.create(SparklesHttpClient.Storage.MEMORY).name());
            assertTrue(client.datasets().stream().anyMatch(d -> d.name().equals("books")));
            var insert = "INSERT DATA { <urn:a> <urn:p> <urn:b> }";
            if (client.capabilities().preview()) {
                assertEquals(SparklesHttpClient.Outcome.COMMIT, client.preview(insert, 1).outcome());
            } else {
                assertThrows(UnsupportedOperationException.class, () -> client.preview(insert, 1));
            }
            assertFalse(client.ask("ASK { ?s ?p ?o }"));
            assertTrue(client.update(insert).committed());
            var upload = client.upload(() -> new ByteArrayInputStream("<urn:c> <urn:p> <urn:d> .".getBytes(UTF_8)),
                    Lang.NTRIPLES, null, false);
            assertTrue(upload.committed());
            assertEquals(2, client.dataset().quads());
            var opts = new SparklesHttpClient.Options(null, SparklesHttpClient.Execution.STREAMING, null, null, null);
            try (var rows = client.select("SELECT ?s { ?s ?p ?o }", opts)) {
                assertTrue(rows.next().get("s").isURI());
            }
            try (var rows = client.graph("CONSTRUCT WHERE { ?s ?p ?o }", opts)) {
                assertTrue(rows.next().isDefaultGraph());
            }
            client.delete();
        } finally {
            server.destroy();
            if (!server.waitFor(5, TimeUnit.SECONDS)) server.destroyForcibly().waitFor();
        }
    }
}
