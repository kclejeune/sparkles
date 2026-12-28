package io.github.kclejeune.sparkles.jena.http;

import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import org.apache.jena.atlas.iterator.Iter;
import org.apache.jena.graph.Node;
import org.apache.jena.query.ResultSet;
import org.apache.jena.riot.Lang;
import org.apache.jena.riot.lang.IteratorParsers;
import org.apache.jena.riot.system.RiotLib;
import org.apache.jena.riot.ResultSetMgr;
import org.apache.jena.riot.resultset.ResultSetLang;
import org.apache.jena.sparql.core.Quad;
import org.apache.jena.sparql.engine.binding.Binding;
import org.apache.jena.sparql.exec.RowSet;

import java.io.FilterInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.math.BigDecimal;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpHeaders;
import java.net.http.HttpRequest;
import java.net.http.HttpRequest.BodyPublishers;
import java.net.http.HttpResponse;
import java.time.Duration;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.StringJoiner;
import java.util.UUID;
import java.util.function.Supplier;

import static java.nio.charset.StandardCharsets.UTF_8;

/** Blocking Java 17 client. The base URI is the server root, including any reverse proxy prefix. */
public final class SparklesHttpClient {
    private static final String JSON = "application/json";
    private static final String RESULTS = "application/sparql-results+json";
    private static final String PREVIEW = "application/vnd.sparkles.update-preview+json";
    private static final int JSON_LIMIT = 16 << 20;
    private final HttpClient client;
    private final String root;
    private final String dataset;
    private final String name;
    private final String branch;
    private final Object capabilitiesLock = new Object();
    private volatile Capabilities cachedCapabilities;

    public enum Execution { AUTO, EAGER, STREAMING }
    public enum Reasoning { TRUE, FALSE, MATERIALIZED, DEMAND, AUTO }
    public enum Storage { MEMORY, PERSISTENT }
    public enum Outcome {
        COMMIT(200), NO_CHANGE(200), REJECTED(422), PRECONDITION_FAILED(412), STORAGE_REFUSED(507);
        final int status;
        Outcome(int status) { this.status = status; }
    }

    /** Null fields inherit server defaults. Timeout is the server's computation budget. */
    public record Options(String at, Execution execution, Reasoning reasoning, Duration timeout, Long maxRows,
                          Long maxRowsProduced, Long memoryMb, Long maxResultMb, boolean noCache, Describe describe) {
        public Options(String at, Execution execution, Reasoning reasoning, Duration timeout, Long maxRows) {
            this(at, execution, reasoning, timeout, maxRows, null, null, null, false, null);
        }
        public static final Options DEFAULT = new Options(null, null, null, null, null);
        public Options {
            if (at != null && at.isBlank()) throw new IllegalArgumentException("empty reference");
            if (timeout != null && (timeout.isNegative() || timeout.isZero()))
                throw new IllegalArgumentException("timeout must be positive");
            for (Long bound : new Long[]{maxRows, maxRowsProduced, memoryMb, maxResultMb})
                if (bound != null && bound < 1) throw new IllegalArgumentException("query limits must be positive");
        }
    }

    public record Describe(String mode, Boolean labels, Boolean reifiers, Long maxTriples, Integer maxDepth) {
        public Describe {
            if ((maxTriples != null && maxTriples < 0) || (maxDepth != null && maxDepth < 0))
                throw new IllegalArgumentException("negative DESCRIBE limit");
        }
    }

    public record Capabilities(Set<String> queryOptions, Set<String> reasoningModes,
                               Set<String> executionModes, boolean preview, boolean updateReceipt,
                               boolean appendReceipt, boolean replaceReceipt) {}
    public record Dataset(String name, String type, long quads) {}
    public record Commit(long seq, String kind, Long inserted, Long deleted, Long quads) {}
    public record ResponseMetadata(int status, HttpHeaders headers, String branch, String branchId) {}
    public record Receipt(String dataset, String datasetId, boolean committed, Commit commit, ResponseMetadata metadata) {}
    public record GraphChange(String graph, long inserted, long deleted) {}
    /** Terms use the RDF syntax returned by the diff endpoint. Graph is null for the default graph. */
    public record QuadChange(boolean added, String graph, String subject, String predicate, String object) {}
    public record Changes(long total, int limit, boolean truncated, List<QuadChange> quads) {}
    public record Preview(String dataset, String datasetId, Outcome outcome, boolean wouldCommit,
                          long head, Commit commit, List<GraphChange> graphs, Changes changes,
                          String storage, String precondition, String validation, String error, ResponseMetadata metadata) {}

    /** The server may have committed the request. Check its state before retrying. */
    public static final class UnknownWriteOutcome extends IOException {
        private static final long serialVersionUID = 1L;
        UnknownWriteOutcome(String target, IOException reason) {
            super("Unknown write outcome for " + target + ". Check the server before retrying. " + reason.getMessage(), reason);
        }
    }

    public static final class HttpError extends IOException {
        private static final long serialVersionUID = 1L;
        private final int status;
        HttpError(int status, String detail) {
            super("HTTP " + status + " " + detail);
            this.status = status;
        }
        public int status() { return status; }
    }

    public SparklesHttpClient(URI root, String dataset) {
        this(HttpClient.newHttpClient(), root, dataset);
    }

    public SparklesHttpClient(HttpClient client, URI root, String dataset) {
        if (client.followRedirects() != HttpClient.Redirect.NEVER)
            throw new IllegalArgumentException("Sparkles requests require redirects disabled");
        if (root.getHost() == null || root.getUserInfo() != null || root.getQuery() != null ||
                root.getFragment() != null || !Set.of("http", "https").contains(root.getScheme()))
            throw new IllegalArgumentException("expected an HTTP(S) server root");
        if (dataset.isBlank() || dataset.equals(".") || dataset.equals("..") || dataset.contains("/"))
            throw new IllegalArgumentException("expected one dataset name");
        this.client = client;
        this.root = root.toASCIIString().replaceFirst("/+$", "");
        String[] target = dataset.split("@", -1);
        if (target.length > 2 || target[0].isBlank() || target.length == 2 && target[1].isBlank())
            throw new IllegalArgumentException("expected dataset or dataset@branch");
        this.dataset = dataset;
        this.name = target[0];
        this.branch = target.length == 2 ? target[1] : "main";
    }

    private static String encode(String s) { return URLEncoder.encode(s, UTF_8).replace("+", "%20"); }

    private HttpRequest.Builder request(Routes route, String params, HttpRequest.BodyPublisher body) {
        String path = route.path.replace("{ds}", encode(dataset));
        URI uri = URI.create(root + path + (params.isEmpty() ? "" : "?" + params));
        return HttpRequest.newBuilder(uri).method(route.method, body);
    }

    private HttpResponse<InputStream> send(HttpRequest.Builder b, String accept) throws IOException, InterruptedException {
        return client.send(b.header("Accept", accept).build(), HttpResponse.BodyHandlers.ofInputStream());
    }

    private static InputStream checked(HttpResponse<InputStream> response, String expected) throws IOException {
        InputStream in = response.body();
        int status = response.statusCode();
        if (status < 200 || status >= 300) {
            try (in) { throw new HttpError(status, new String(in.readNBytes(8192), UTF_8)); }
        }
        return checkType(response, expected, expected.equals(JSON));
    }

    private static InputStream checkType(HttpResponse<InputStream> response, String expected, boolean allowSparklesJson) throws IOException {
        String type = response.headers().firstValue("Content-Type").orElse("").split(";", 2)[0].trim();
        // Server update and Graph Store receipts return application/x-sparkles+json when receipt=true
        // (see crates/sparkles-http/src/commits.rs and docs/API.md).
        if (!type.equalsIgnoreCase(expected) &&
                !(allowSparklesJson && type.equalsIgnoreCase("application/x-sparkles+json"))) {
            response.body().close();
            throw new IOException("expected " + expected + ", got " + type);
        }
        return response.body();
    }

    private static JsonObject json(InputStream in) throws IOException {
        try (in) {
            byte[] data = in.readNBytes(JSON_LIMIT + 1);
            if (data.length > JSON_LIMIT) throw new IOException("JSON response exceeds 16 MiB");
            return JsonParser.parseString(new String(data, UTF_8)).getAsJsonObject();
        } catch (RuntimeException e) {
            throw new IOException("invalid JSON response", e);
        }
    }

    private JsonObject json(HttpRequest.Builder request) throws IOException, InterruptedException {
        return json(checked(send(request, JSON), JSON));
    }

    private static JsonObject object(JsonObject doc, String... keys) {
        for (String key : keys) {
            if (!doc.has(key) || !doc.get(key).isJsonObject()) return new JsonObject();
            doc = doc.getAsJsonObject(key);
        }
        return doc;
    }

    /** Discover advertised parameters, cached per client instance. */
    public Capabilities capabilities() throws IOException, InterruptedException {
        Capabilities cached = cachedCapabilities;
        if (cached != null) return cached;
        synchronized (capabilitiesLock) {
            cached = cachedCapabilities;
            if (cached != null) return cached;
            return fetchCapabilitiesLocked();
        }
    }

    /** Re-fetch `/api/v1/openapi.json` and replace the cached capabilities for this client. */
    public Capabilities refreshCapabilities() throws IOException, InterruptedException {
        synchronized (capabilitiesLock) {
            return fetchCapabilitiesLocked();
        }
    }

    private Capabilities fetchCapabilitiesLocked() throws IOException, InterruptedException {
        var response = send(request(Routes.openapiJson, "", BodyPublishers.noBody())
                .header("Cache-Control", "no-store"), JSON);
        Capabilities discovered;
        if (response.statusCode() == 404 || response.statusCode() == 405) {
            response.body().close();
            discovered = new Capabilities(Set.of(), Set.of(), Set.of(), false, false, false, false);
        } else {
            JsonObject doc = json(checked(response, JSON));
            Set<String> reasoning = new HashSet<>(), execution = new HashSet<>();
            Set<String> options = parameters(doc, Routes.queryPost, reasoning, execution);
            JsonElement media = object(doc, "paths", Routes.update.path, "post", "requestBody", "content").get(PREVIEW);
            discovered = new Capabilities(options, Set.copyOf(reasoning), Set.copyOf(execution),
                    media != null && media.isJsonObject(), receipts(doc, Routes.update),
                    receipts(doc, Routes.gspPost), receipts(doc, Routes.gspPut));
        }
        cachedCapabilities = discovered;
        return discovered;
    }

    private static boolean receipts(JsonObject doc, Routes route) throws IOException {
        return parameters(doc, route, new HashSet<>(), new HashSet<>()).contains("receipt");
    }

    private static Set<String> parameters(JsonObject doc, Routes route, Set<String> reasoning, Set<String> execution)
            throws IOException {
        JsonObject operation = object(doc, "paths", route.path, route.method.toLowerCase(Locale.ROOT));
        Set<String> options = new HashSet<>();
        if (operation.has("parameters")) for (JsonElement entry : array(operation, "parameters")) {
            JsonObject p = row(entry);
            if (p.has("$ref")) {
                String ref = string(p, "$ref");
                if (!ref.startsWith("#/components/parameters/")) continue;
                p = object(doc, "components", "parameters", ref.substring(ref.lastIndexOf('/') + 1));
            }
            if (!p.has("in") || !"query".equals(string(p, "in"))) continue;
            String name = string(p, "name");
            options.add(name);
            JsonObject schema = object(p, "schema");
            if (schema.has("enum") && (name.equals("reasoning") || name.equals("execution"))) {
                for (JsonElement value : array(schema, "enum")) {
                    if (value.isJsonPrimitive() && value.getAsJsonPrimitive().isString())
                        (name.equals("reasoning") ? reasoning : execution).add(value.getAsString());
                }
            }
        }
        return Set.copyOf(options);
    }

    private String params(Options o) throws IOException, InterruptedException {
        if (o.equals(Options.DEFAULT)) return "";
        Capabilities caps = capabilities();
        StringJoiner params = new StringJoiner("&");
        addOption(params, caps, "at", o.at());
        addOption(params, caps, "execution", o.execution() == null ? null : o.execution().name().toLowerCase(Locale.ROOT));
        addOption(params, caps, "reasoning", o.reasoning() == null ? null : o.reasoning().name().toLowerCase(Locale.ROOT));
        addOption(params, caps, "max-rows", o.maxRows() == null ? null : o.maxRows().toString());
        addOption(params, caps, "max-rows-produced", java.util.Objects.toString(o.maxRowsProduced(), null));
        addOption(params, caps, "memory-mb", java.util.Objects.toString(o.memoryMb(), null));
        addOption(params, caps, "max-result-mb", java.util.Objects.toString(o.maxResultMb(), null));
        if (o.noCache()) addOption(params, caps, "nocache", "true");
        if (o.describe() != null) {
            Describe d = o.describe();
            addOption(params, caps, "describe", d.mode());
            addOption(params, caps, "describe-labels", java.util.Objects.toString(d.labels(), null));
            addOption(params, caps, "describe-reifiers", java.util.Objects.toString(d.reifiers(), null));
            addOption(params, caps, "describe-max-triples", java.util.Objects.toString(d.maxTriples(), null));
            addOption(params, caps, "describe-max-depth", java.util.Objects.toString(d.maxDepth(), null));
        }
        if (o.timeout() != null) {
            BigDecimal seconds = BigDecimal.valueOf(o.timeout().getSeconds()).add(BigDecimal.valueOf(o.timeout().getNano(), 9));
            addOption(params, caps, "timeout", seconds.stripTrailingZeros().toPlainString());
        }
        return params.toString();
    }

    private static void addOption(StringJoiner params, Capabilities caps, String name, String value) {
        if (value == null) return;
        if (!caps.queryOptions().contains(name) ||
                name.equals("reasoning") && !caps.reasoningModes().contains(value) ||
                name.equals("execution") && !caps.executionModes().contains(value))
            throw new UnsupportedOperationException("server does not advertise " + name + "=" + value);
        params.add(name + "=" + encode(value));
    }

    private InputStream query(String text, Options options, String accept) throws IOException, InterruptedException {
        return checked(send(request(Routes.queryPost, params(options), BodyPublishers.ofString(text))
                .header("Content-Type", "application/sparql-query"), accept), accept);
    }

    // The parser can finish a JSON value before the HTTP transfer finishes. Keep the
    // body open for the final transport check, but never drain it on an early close.
    private static InputStream parserInput(InputStream body) {
        return new FilterInputStream(body) {
            @Override public void close() {}
        };
    }

    public HttpRows<Binding> select(String text) throws IOException, InterruptedException {
        return select(text, Options.DEFAULT);
    }

    public HttpRows<Binding> select(String text, Options options) throws IOException, InterruptedException {
        InputStream in = query(text, options, RESULTS);
        try {
            ResultSet result = ResultSetMgr.read(parserInput(in), ResultSetLang.RS_JSON);
            return new HttpRows<>(result.getResultVars(), RowSet.adapt(result), in, result::close);
        } catch (RuntimeException e) {
            in.close();
            throw e;
        }
    }

    public boolean ask(String text) throws IOException, InterruptedException { return ask(text, Options.DEFAULT); }

    public boolean ask(String text, Options options) throws IOException, InterruptedException {
        try (InputStream in = query(text, options, RESULTS)) {
            boolean result = ResultSetMgr.readBoolean(parserInput(in), ResultSetLang.RS_JSON);
            HttpRows.finish(in);
            return result;
        }
    }

    /** Read CONSTRUCT and DESCRIBE results, preserving named graphs. */
    public HttpRows<Quad> graph(String text) throws IOException, InterruptedException {
        return graph(text, Options.DEFAULT);
    }

    public HttpRows<Quad> graph(String text, Options options) throws IOException, InterruptedException {
        InputStream in = query(text, options, "application/n-quads");
        try {
            var rows = IteratorParsers.createIteratorNQuads(parserInput(in), RiotLib.dftProfile());
            return new HttpRows<>(List.of(), rows, in, () -> Iter.close(rows));
        } catch (RuntimeException e) {
            in.close();
            throw e;
        }
    }

    public Receipt update(String text) throws IOException, InterruptedException {
        if (!capabilities().updateReceipt()) throw new UnsupportedOperationException("update receipts unavailable");
        return write(request(Routes.update, "receipt=true", BodyPublishers.ofString(text))
                .header("Content-Type", "application/sparql-update"));
    }

    /** Supply a fresh stream for each subscription. The HTTP publisher closes it. */
    public Receipt upload(Supplier<? extends InputStream> input, Lang lang, Node graph, boolean replace)
            throws IOException, InterruptedException {
        String target = "default";
        if (graph != null && !Quad.isDefaultGraph(graph)) {
            if (!graph.isURI() || !URI.create(graph.getURI()).isAbsolute())
                throw new IllegalArgumentException("Graph Store needs an absolute graph IRI");
            target = "graph=" + encode(graph.getURI());
        }
        Capabilities caps = capabilities();
        if (!(replace ? caps.replaceReceipt() : caps.appendReceipt()))
            throw new UnsupportedOperationException("Graph Store receipts unavailable");
        return write(request(replace ? Routes.gspPut : Routes.gspPost, target + "&receipt=true",
                BodyPublishers.ofInputStream(input)).header("Content-Type", lang.getContentType().getContentTypeStr()));
    }

    /** A preview is never retried as an update, including on servers without discovery. */
    public Preview preview(String text, int changes) throws IOException, InterruptedException {
        if (changes < 0 || changes > 10000) throw new IllegalArgumentException("changes must be in 0..10000");
        if (!capabilities().preview()) throw new UnsupportedOperationException("update preview unavailable");
        JsonObject envelope = new JsonObject();
        envelope.addProperty("previewUpdate", text);
        var response = send(request(Routes.update, "dryRun=true&changes=" + changes,
                BodyPublishers.ofString(envelope.toString().replace("&", "\\u0026")))
                .header("Content-Type", PREVIEW).header("Sparkles-Dry-Run", "true"), JSON);
        try (InputStream in = response.body()) {
            var headers = response.headers();
            String wire = headers.firstValue("Sparkles-Dry-Run-Outcome").orElse("");
            Outcome outcome;
            try { outcome = Outcome.valueOf(wire.toUpperCase(Locale.ROOT).replace('-', '_')); }
            catch (IllegalArgumentException e) { throw unconfirmed(response.statusCode(), in); }
            if (!wire.equals(outcome.name().toLowerCase(Locale.ROOT).replace('_', '-')) ||
                    outcome.status != response.statusCode() ||
                    !headers.allValues("Sparkles-Dry-Run").equals(List.of("true")) ||
                    headers.allValues("Sparkles-Dry-Run-Outcome").size() != 1)
                throw unconfirmed(response.statusCode(), in);
            checkType(response, JSON, false);
            JsonObject body = json(in);
            ResponseMetadata metadata = verifyTarget(response, body, body, count(body, "head"));
            return parsePreview(body, outcome, wire, changes, metadata);
        }
    }

    private static HttpError unconfirmed(int status, InputStream body) throws IOException {
        return new HttpError(status, "unconfirmed preview. " + new String(body.readNBytes(8192), UTF_8));
    }

    private static Preview parsePreview(JsonObject body, Outcome outcome, String wire, int requested,
                                        ResponseMetadata metadata) throws IOException {
        boolean would = bool(body, "wouldCommit");
        String storage = status(body, "storage", Set.of("fits", "refused"));
        String condition = body.has("precondition") ? status(body, "precondition", Set.of("passed", "failed")) : null;
        String validation = body.has("validation") ? status(body, "validation",
                Set.of("passed", "warned", "rejected", "skipped", "bypassed")) : null;
        boolean refused = storage.equals("refused");
        boolean failed = "failed".equals(condition);
        boolean rejected = "rejected".equals(validation);
        // A refusal reports the first check to fail. Later checks can also fail.
        boolean consistent = switch (outcome) {
            case PRECONDITION_FAILED -> failed;
            case STORAGE_REFUSED -> refused;
            case REJECTED -> would && !failed && (validation == null || rejected)
                    && !(refused && bool(object(body, "commit"), "bulk"));
            case COMMIT, NO_CHANGE -> would == (outcome == Outcome.COMMIT) && !refused && !failed && !rejected;
        };
        if (!consistent || !bool(body, "dryRun") || bool(body, "committed") || !wire.equals(string(body, "outcome")))
            throw new IOException("inconsistent preview");
        List<GraphChange> graphs = new ArrayList<>();
        for (var item : array(body, "graphs")) {
            JsonObject g = row(item);
            graphs.add(new GraphChange(graphName(g), count(g, "inserted"), count(g, "deleted")));
        }
        return new Preview(string(body, "dataset"), string(body, "datasetId"), outcome, would, count(body, "head"),
                commit(body), List.copyOf(graphs), body.has("changes") ? changes(object(body, "changes"), requested) : null,
                storage, condition, validation, outcome.status == 200 ? null : string(body, "error"), metadata);
    }

    private static Changes changes(JsonObject doc, int requested) throws IOException {
        long limit = count(doc, "limit");
        long total = count(doc, "total");
        JsonArray items = array(doc, "quads");
        boolean truncated = bool(doc, "truncated");
        if (limit > requested || items.size() > limit || items.size() > total || truncated != (items.size() < total))
            throw new IOException("inconsistent preview changes");
        List<QuadChange> quads = new ArrayList<>();
        for (var item : items) {
            JsonObject q = row(item);
            boolean added = switch (string(q, "op")) {
                case "+" -> true;
                case "-" -> false;
                default -> throw new IOException("invalid preview operation");
            };
            quads.add(new QuadChange(added, graphName(q), string(q, "subject"), string(q, "predicate"), string(q, "object")));
        }
        return new Changes(total, (int) limit, truncated, List.copyOf(quads));
    }

    private static String graphName(JsonObject row) throws IOException {
        return row.has("graph") && row.get("graph").isJsonNull() ? null : string(row, "graph");
    }

    private static String status(JsonObject doc, String key, Set<String> allowed) throws IOException {
        String value = string(object(doc, key), "status");
        if (!allowed.contains(value)) throw new IOException("invalid " + key + " status");
        return value;
    }

    private static JsonArray array(JsonObject doc, String key) throws IOException {
        if (doc.has(key) && doc.get(key).isJsonArray()) return doc.getAsJsonArray(key);
        throw new IOException("invalid array " + key);
    }

    private static JsonObject row(JsonElement item) throws IOException {
        if (item.isJsonObject()) return item.getAsJsonObject();
        throw new IOException("invalid response row");
    }

    public List<Dataset> datasets() throws IOException, InterruptedException {
        var body = json(request(Routes.nativeListDatasets, "", BodyPublishers.noBody()));
        List<Dataset> datasets = new ArrayList<>();
        for (JsonElement item : array(body, "datasets")) datasets.add(info(row(item)));
        return List.copyOf(datasets);
    }

    public Dataset dataset() throws IOException, InterruptedException {
        return info(json(request(Routes.nativeGetDataset, "", BodyPublishers.noBody())));
    }

    public Dataset create(Storage storage) throws IOException, InterruptedException {
        String type = storage == Storage.MEMORY ? "mem" : "persistent";
        return info(json(request(Routes.nativeCreateDataset, "dbName=" + encode(dataset) + "&dbType=" + type,
                BodyPublishers.noBody())));
    }

    public void delete() throws IOException, InterruptedException {
        checkedWithoutBody(send(request(Routes.nativeDeleteDataset, "", BodyPublishers.noBody()), JSON));
    }

    private static void checkedWithoutBody(HttpResponse<InputStream> response) throws IOException {
        try (var in = response.body()) {
            if (response.statusCode() / 100 != 2)
                throw new HttpError(response.statusCode(), new String(in.readNBytes(8192), UTF_8));
        }
    }

    private static Dataset info(JsonObject doc) throws IOException {
        return new Dataset(string(doc, "name"), string(doc, "type"), count(doc, "quads"));
    }

    private Receipt write(HttpRequest.Builder request) throws IOException, InterruptedException {
        try {
            var response = send(request, JSON);
            JsonObject doc = json(checked(response, JSON));
            JsonObject r = doc.has("receipt") ? object(doc, "receipt") : doc;
            Commit commit = commit(r);
            boolean committed = bool(r, "committed");
            checkHeader(response.headers(), "Sparkles-Dry-Run", "false");
            if (!response.headers().allValues("Sparkles-Dry-Run-Outcome").isEmpty())
                throw new IOException("unexpected preview outcome on write");
            checkWrite(r, committed, commit);
            if (r != doc) checkWrite(doc, committed, commit);
            var metadata = verifyTarget(response, doc, r, commit.seq());
            return new Receipt(string(r, "dataset"), string(r, "datasetId"), committed, commit, metadata);
        } catch (HttpError e) {
            if (e.status() < 500) throw e;
            throw new UnknownWriteOutcome(dataset, e);
        } catch (IOException e) {
            throw new UnknownWriteOutcome(dataset, e);
        }
    }

    private static void checkWrite(JsonObject doc, boolean committed, Commit expected) throws IOException {
        if (doc.has("dryRun") && bool(doc, "dryRun") || doc.has("wouldCommit") || doc.has("outcome"))
            throw new IOException("unexpected preview on write");
        if (doc.has("committed") && bool(doc, "committed") != committed ||
                doc.has("commit") && !commit(doc).equals(expected))
            throw new IOException("contradictory write receipt");
    }

    private static void checkHeader(HttpHeaders headers, String key, String expected) throws IOException {
        for (String value : headers.allValues(key)) {
            if (!value.equals(expected)) throw new IOException("inconsistent " + key);
        }
    }

    private static String uuid(String value) throws IOException {
        try {
            if (UUID.fromString(value).toString().equals(value)) return value;
        } catch (IllegalArgumentException ignored) {
            // Reject noncanonical and malformed identities alike.
        }
        throw new IOException("invalid dataset or branch UUID");
    }

    private boolean checkName(JsonObject doc) throws IOException {
        boolean qualified = false;
        if (doc.has("dataset")) {
            String actual = string(doc, "dataset");
            qualified = actual.equals(name + "@" + branch);
            if (!qualified && !actual.equals(name)) throw new IOException("inconsistent dataset");
        }
        if (doc.has("branch") && !string(doc, "branch").equals(branch))
            throw new IOException("inconsistent branch");
        return qualified || doc.has("branch");
    }

    // A preview's commit is a prediction. The response headers identify its base head.
    // A no-op can inherit a commit made on a different branch.
    private ResponseMetadata verifyTarget(HttpResponse<?> response, JsonObject doc, JsonObject body, long seq)
            throws IOException {
        HttpHeaders headers = response.headers();
        String id = uuid(string(body, "datasetId"));
        boolean named = checkName(body);
        if (body != doc) named |= checkName(doc);
        if (doc.has("datasetId") && !id.equals(string(doc, "datasetId")))
            throw new IOException("inconsistent dataset identity");
        checkHeader(headers, "Sparkles-Commit", Long.toString(seq));
        checkHeader(headers, "Sparkles-Dataset-Id", id);
        checkHeader(headers, "Sparkles-Branch", branch);
        boolean main = branch.equals("main");
        String branchId = main ? id : headers.firstValue("Sparkles-Branch-Id").orElse(null);
        for (JsonObject part : body == doc ? List.of(body) : List.of(doc, body)) {
            if (!part.has("branchId")) continue;
            String reported = string(part, "branchId");
            if (branchId != null && !branchId.equals(reported)) throw new IOException("inconsistent branch identity");
            branchId = reported;
        }
        if (!main && ((!named && headers.firstValue("Sparkles-Branch").isEmpty()) ||
                branchId == null || branchId.equals(id))) throw new IOException("unconfirmed branch");
        checkHeader(headers, "Sparkles-Branch-Id", uuid(branchId));
        return new ResponseMetadata(response.statusCode(), headers, branch, branchId);
    }

    private static Commit commit(JsonObject doc) throws IOException {
        JsonObject c = object(doc, "commit");
        long seq = count(c, "seq");
        if (c.has("ref") && !string(c, "ref").equals("commit:" + seq)) throw new IOException("inconsistent commit reference");
        return new Commit(seq, string(c, "kind"), c.has("inserted") ? count(c, "inserted") : null,
                c.has("deleted") ? count(c, "deleted") : null, c.has("quads") ? count(c, "quads") : null);
    }

    private static boolean bool(JsonObject doc, String key) throws IOException {
        var v = doc.get(key);
        if (v != null && v.isJsonPrimitive() && v.getAsJsonPrimitive().isBoolean()) return v.getAsBoolean();
        throw new IOException("invalid boolean " + key);
    }

    private static String string(JsonObject doc, String key) throws IOException {
        var v = doc.get(key);
        if (v != null && v.isJsonPrimitive() && v.getAsJsonPrimitive().isString()) return v.getAsString();
        throw new IOException("invalid string " + key);
    }

    private static long count(JsonObject doc, String key) throws IOException {
        var v = doc.get(key);
        if (v != null && v.isJsonPrimitive() && v.getAsJsonPrimitive().isNumber()) {
            try {
                long n = v.getAsBigDecimal().longValueExact();
                if (n >= 0) return n;
            } catch (ArithmeticException | NumberFormatException e) {
                throw new IOException("invalid count " + key, e);
            }
        }
        throw new IOException("invalid count " + key);
    }
}
