/**
 * A Sätteri HTML plugin that turns a ```mermaid fence into the
 * `<pre class="mermaid">` element that src/scripts/mermaid.ts renders as a
 * diagram in the browser.
 *
 * The plugin runs on the HTML of a page only. The `docs/` sources keep their
 * standard ```mermaid fences, so GitHub renders them, and the Markdown
 * versions, `llms.txt` and `llms-full.txt` carry the same fences as written.
 * The diagram source stays the element's text, which keeps the page readable
 * without JavaScript and lets the search index skip it (`data-pagefind-ignore`).
 *
 * Astro's highlighter runs before this plugin and replaces each code block it
 * highlights, so astro.config.ts excludes `mermaid` from syntax highlighting
 * and the fence reaches the plugin as `<pre><code class="language-mermaid">`.
 */
import type { HastPluginDefinition } from "@cloudflare/nimbus-docs/markdown";

type HastNode = {
  type: string;
  tagName?: string;
  value?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
};

function classNames(node: HastNode): string[] {
  const cn = node.properties?.className;
  if (Array.isArray(cn)) return cn.map(String);
  if (typeof cn === "string") return cn.split(/\s+/).filter(Boolean);
  return [];
}

function textOf(node: HastNode): string {
  if (node.type === "text") return String(node.value ?? "");
  return (node.children ?? []).map(textOf).join("");
}

// Match a distinctive node or participant, so moving a diagram does not
// detach its accessible description. check-dist requires a match for each one.
const summaries = new Map([
  ["Inside a write transaction?", "Execution mode and transaction state determine whether a query can return batches."],
  ["Affected Pattern Filter", "Changes unrelated to a view can skip its update pass."],
  ["Candidate Write State", "Validation checks the proposed state before a write can commit."],
  ["UI or HTTP client", "Bindings open the engine in process. Remote clients use the server."],
  ["HTTP, Fuseki, GraphQL", "The server checks identity and access before granting access to graph data."],
  ["Primary server", "The primary supplies backups, replicas, monitoring data and notifications."],
  ["participant R as Replica", "A read can wait for the replica to reach the requested commit or time out."],
  ["Documents and Agents", "Documents and agent tools supply evidence for retrieval and answers."],
  ["Source revision and passages", "Review connects a proposed claim to the source passages that support it."],
  ["Dataset · Durable UUID", "A branch identifies a series of commits in a dataset. Its graphs contain RDF statements."],
  ["Switch generations", "Compaction replaces a generation. Retention determines which snapshots remain readable."],
  ["MVCC snapshot", "A SPARQL query reads a snapshot subject to the caller’s access."],
  ["Multi-operation or nested LOAD?", "A large eligible load can build a generation instead of using the ordinary write path."],
  ["participant A as Caller", "A preview rolls back. The writer publishes an accepted change after the durability step."],
  ["participant C as Compactor", "Readers keep their snapshots while compaction builds a replacement."],
  ["Cold query", "Prefetching and read hints prepare data for a cold query."],
  ["Raw Run Records", "The catalog identifies the raw records behind generated results and manual reports."],
  ["Asserted Facts (RDF Graphs)", "Asserted RDF facts and OWL axioms feed the reasoner to produce derived facts, proof trees, and contradiction checks alongside SPARQL queries and shape validation."],
  ["Subject<br/>(Source Node)", "An RDF triple links a subject node through a directed predicate label to an object node or literal value."],
  ['checkout["ops:checkout"] -->|"rdf:type"| service["ops:Service"]', "Checkout depends on billing-api, which depends on ledger-db, a PII store. Shared IRIs join the triples into one graph."],
  ["Named graph: ops:telemetry-feed", "The default graph stores the platform catalog while the named graph ops:telemetry-feed isolates the alias link and active incident from live telemetry."],
  ["SPARQL pattern", "Evaluating a triple pattern matches its fixed subject and predicate against stored edges and binds the variable ?dep to each matching target node."],
  ["Asserted facts across graphs", "OWL 2 RL combines the default catalog with the telemetry alias via transitivity to infer ops:RequiresHumanApproval, which then conflicts with an asserted ops:AutoDeployEligible claim."],
  ["Rule closure refresh", "Materialized reasoning writes derived triples ahead of queries, while RDFS on read, demand derivation, and OWL 2 QL rewriting run at query time."],
  ["Reciprocal rank fusion", "Hybrid search merges ranked BM25 full-text hits and HNSW vector hits with reciprocal rank fusion before joining with SPARQL patterns."],
  ["Fuseki config.ttl + shiro.ini", "Fuseki configuration imports into Sparkles server and auth files while TDB2 dumps reload via N-Quads; HTTP clients connect to the server and Java DatasetGraph callers open an embedded store separately via the JVM binding."],
  ["Shared Sparkles Core", "One Sparkles binary supplies the same formatter, linter and query engine to terminals, editors, CI and servers."],
  ["sparkles lsp stdio", "Editors connect either to the stdio language server for diagnostics and completions or to the formatter command on save."],
  ["Exclusive sparkles.lock", "Each packaging target runs one writer process holding sparkles.lock, with optional read replicas following asynchronously."],
  ["Locked defaults and overrides", "Flags and environment variables require a restart, locked settings reload from disk, and dataset settings change via the API."],
  ["Policy and outbound guards", "Requests pass authentication, unioned grants, triple protections and outbound checks before reaching data."],
  ["Commit-pinned manifest", "Backups pair a commit-pinned manifest with deduplicated blobs and verify recovery into a separate directory."],
  ["Async commit stream", "A replica bootstraps from a verified capture, long-polls main commits and requires manual promotion."],
  ["Liveness and readiness probes", "Liveness and readiness routes separate startup from traffic routing alongside metrics, traces, audit logs and alerts."],
  ["Available RAM or cgroup cap", "Memory profiles reserve up to a quarter of available RAM for caches and bound query pools and disk spill."],
  ["Preserve previous copy", "Safe upgrades verify a restore, check formats, migrate with a preserved copy and roll back if checks fail."],
  ["Agent claim and quote", "Agent claims pass schema checks into per-source graphs with PROV-O reifiers, and later replacements invalidate the prior reifier without losing history."],
  ["Patch branch +<br/>dry-run merge", "Advisories trace through transitive dependencies and aliases to owning teams, while patches stage on branches and audit against a pinned pre-patch snapshot."],
  ["Audience named graphs<br/>(RDF 1.2 claims + quotes)", "Redacted documents produce RDF 1.2 claims in audience-scoped graphs, and engine-enforced grants filter local retrieval and GraphRAG answers."],
  ["Ontology edit (.ofn or workbench)", "Ontology edits pass strict OWL 2 classification for satisfiability and separate SHACL metadata checks before a release merge gate."],
  ["Outage coordinate (WKT)", "A single query maps an outage coordinate through the Hilbert R-tree to the faulted substation and computes the shortest weighted feeder path from reserve power."],
  ["Single writer + validation guards", "Writes pass a single writer, validation guards, and WAL sync before advancing the head, while reads pin a snapshot under the caller’s access view."],
  ["participant S as Sparkles (/live or /live/ws)", "A live client subscribes with an optional resume ID, replaces its answer only after the final page of a snapshot or reset, and on error or disconnect resumes from the last complete ID or repeats the original request."],
  ["Three-way merge preview (base / ours / theirs)", "A branch forks zero-copy from main, accumulates isolated commits, fast-forwards or previews a three-way merge (returning 409 on unresolved conflicts by default), and publishes only after protected-branch gates pass."],
  ["Watched graph changed", "Commits touching watched named graphs mark the closure stale, triggering debounced yielding snapshot runs or writer-locked incremental or full updates."],
  ["Rules the axioms need", "OWL 2 classification selects EL, Horn-SHIQ, or bounded DL rules required by the axioms, with one-way budget fallbacks from DL to Horn to EL and strict, partial, default, or complete outcomes."],
  ["Lower Horn bound", "Lower and upper Horn bounds decide subsumptions directly when they agree and escalate undecided cases to a preserving axiom module check."],
  ["Protected-branch gate", "Validation layers apply ad-hoc audits, incremental write-time commit guards, and pinned protected-branch gate suites with receipts."],
  ["Filtered HNSW index", "BM25 text, entity typeahead, filtered HNSW vector, hybrid RRF, path search, graph algorithms, and GeoSPARQL execute over one authorized snapshot."],
  ["participant M as Model provider", "Grounded Ask pins a snapshot, retrieves context, drafts SPARQL through the model provider, checks and repairs empty or failing queries, and saves History."],
  ["Reifier _:r", "An RDF 1.2 annotation expands to an asserted triple plus a reifier node linked via rdf:reifies to the triple term, allowing independent provenance records without re-asserting retired facts."],
  ["Snapshot: before-migration", "A named snapshot preserves the pre-migration graph so audits still see the old dependency, while an atomic DELETE and INSERT commit updates live state and retains the old reifier as history."],
  ["Missing: ops:refund-worker ops:runbook", "Under open-world reasoning, a missing runbook triple means unknown and raises no error. Under closed-world SHACL or ShEx validation, it fails the contract with a focus node and path."],
  ["Affected pattern filter", "Commits pass through an affected pattern filter that skips unrelated views and updates matching Z-set circuits before serving reads."],
  ["Fork branch (zero-copy base)", "Branches fork zero-copy from main, accumulate isolated commits, preview three-way merges when target heads diverge, and pass protected-branch gates before publishing."],
  ["Shared settings file (defaults + locks)", "Flags and environment variables require a restart, shared settings files supply locked defaults with live reloads, and per-dataset settings update through the HTTP API."],
  ["Unioned dataset and route grant", "Open servers apply Host and Origin gates and grant the local principal. Authenticated servers authenticate first, run applicable Origin and CSRF checks, return 401 on invalid credentials or insufficient anonymous grants, return 404 when a signed-in caller lacks dataset visibility on ordinary dataset routes, and return 403 when an action grant is missing before graph, triple, and outbound guards."],
  ["sparkles dataset migrate --keep-old", "Upgrades verify a restore, check on-disk formats, migrate with a preserved copy or reload from a dump, verify readiness, and roll back on failure."],
  ["Dataset directory and sparkles.lock", "HTTP clients talk to sparkles serve while embedded Rust, Python, Node.js, and JVM libraries open the same Rust engine directly under an exclusive sparkles.lock."],
  ["Multi-operation or open write transaction?", "Bulk loads stage in the delta overlay when transactional or restricted, or build a fresh base generation when above the rebuild threshold."],
  ["Evaluate guards and quota on candidate", "A dry-run preview evaluates write guards and quotas on the candidate state and rolls back, while normal writes sync to the WAL before advancing the head."],
  ["participant Comp as Compactor", "Compaction pins a snapshot and catch-up log while readers continue unblocked, builds a replacement generation, catches up new writes, and switches generations atomically."],
  ["1. RDF 1.2 Graphs and Provenance", "Four Semantic Web layers connect RDF 1.2 graphs and RDFS or OWL vocabularies through deterministic reasoning into SPARQL queries and SHACL or ShEx shape validation."],
  ["TBox: Schema & Policy Axioms", "Two-layer operations graph pairing ABox service and database instances with TBox class hierarchies, an existential approval rule, and a disjointness constraint."],
  ["(?service, ops:dependsOn, ?dep)", "Evaluating a basic graph pattern finds every homomorphism mapping query variables to matching triples in the graph."],
  ["Subject (Node)", "An RDF triple connects a subject node through a directed predicate IRI to an object node or literal value."],
  ["[eq-rep-o]<br/>refund-worker<br/>dependsOn billing-api", "A five-rule proof tree combines asserted dependencies, an owl:sameAs alias, transitivity, an existential restriction, and subclass axioms to derive that refund-worker requires human approval."],
  ["No edge link: which date verified which dependency?", "Attaching verification dates directly to ops:billing-api leaves no structural link connecting each date to the ops:dependsOn edge it verified."],
  ['review["ops:review-42"] -->|"rdf:type"| stmt["rdf:Statement"]', "Classic RDF reification fans out into four structural triples (rdf:type, rdf:subject, rdf:predicate, and rdf:object) on top of the asserted dependency before attaching any provenance."],
  ["ops:review-57 (reifier)", "Two distinct RDF 1.2 reifiers, ops:review-42 and ops:review-57, each point through one rdf:reifies edge to the same atomic triple term while keeping their provenance documents and verification dates separate."],
  ["1. Open-world reasoner<br/>(OWL)", "Open-world OWL reasoning derives new types from the asserted graph before closed-world SHACL or ShEx validation accepts or rejects the commit."],
  ["Open-World Assumption (OWL)", "OWL treats a missing triple as unknown under the Open-World Assumption and allows two IRIs to denote the same entity unless separated with owl:differentFrom."],
  ["Generically<br/>Dependent<br/>Continuant", "Basic Formal Ontology splits bfo:Entity into disjoint Continuant and Occurrent branches, placing support ticket records (fin:Incident) under generically dependent continuants and live outages (ops:Incident) under processes, so under naive equivalence both incident classes become unsatisfiable."],
  ["Upper and Bridge<br/>Alignments", "Semantic Web architecture connecting RDF 1.2 graphs, OWL 2 ontologies, and alignment bridges through open-world reasoning into SPARQL queries and closed-world SHACL or ShEx validation."],
  ["Active Default Graph", "SPARQL dataset routing showing FROM merging stored graphs into the active default graph for plain triple patterns and FROM NAMED exposing named graph slots to GRAPH clauses."],
  ["SHACL (targets inside shapes)", "Comparison of SHACL, where target declarations live inside the shapes graph, against ShEx, where one reusable schema pairs with separate ingest and export shape maps."],
  ["Facts and provenance (RDF 1.2)", "Four Semantic Web layers connect facts and provenance to SPARQL queries, logic and inference rules, and SHACL or ShEx validation shapes."],
  ["Same upper-ontology<br/>category?", "Decision tree for choosing an ontology mapping relation from domain predicates and SSSOM metadata up to one-way subclass bridges and vetted OWL equivalence axioms."],
  ["Redaction (redact / refuse / off)", "Uploaded documents pass through sandboxed conversion and redaction that masks matches (redact), rejects matching documents before storage or extraction (refuse), or leaves text unchanged (off). Span-verified extracted triples land in the target branch through review-branch merge or preview approval."],
]);

// Captions change the rendered HTML even when the Markdown is unchanged.
export const diagramCaptionDigest = JSON.stringify([...summaries]);

export function mermaidFence(): HastPluginDefinition {
  return {
    name: "sparkles:mermaid-fence",
    element: {
      filter: ["pre"],
      visit(node) {
        const pre = node as HastNode;
        const code = pre.children?.find((child) => child.type === "element" && child.tagName === "code");
        if (!code || !classNames(code).includes("language-mermaid")) return;
        const source = textOf(code).trimEnd();
        const summary = [...summaries].find(([key]) => source.includes(key))?.[1];
        const diagram = {
          type: "element",
          tagName: "pre",
          properties: { className: ["mermaid"], dataPagefindIgnore: "" },
          children: [{ type: "text", value: source }],
        };
        if (!summary) return diagram as never;
        return {
          type: "element",
          tagName: "figure",
          children: [
            {
              type: "element",
              tagName: "figcaption",
              properties: { className: ["mermaid-caption"] },
              children: [{ type: "text", value: summary }],
            },
            diagram,
          ],
        } as never;
      },
    },
  };
}
