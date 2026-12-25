---
description: Require authentication, terminate TLS, and enforce dataset, graph, branch, endpoint and triple grants before exposing Sparkles.
---

# Access control

Sparkles binds loopback with full local access by default and refuses non-loopback binds
without authentication or `--allow-open-network`. Configure auth and grants before
exposing the server beyond loopback.

```mermaid
flowchart TD
    req["Caller request"] --> auth["Auth (Basic, Bearer, OIDC, mTLS)"]
    auth --> acl["Unioned grants (dataset, graph, triple)"]
    acl --> guard["Policy and outbound guards"]
    guard --> eng["Query and write engine"]
```

## Enabling authentication

With an auth TOML file, anonymous callers keep only `[anonymous]` grants (none by default)
and invalid credentials return `401`.

```sh
sparkles serve --host 0.0.0.0 --port 3030 \
  --data /var/lib/sparkles \
  --auth-config /etc/sparkles/auth.toml
```

Sparkles supports HTTP Basic, scoped bearer tokens, OIDC JWTs, Cloudflare Access headers,
trusted proxy headers and [client certificates](../API.md#client-certificates) over
hot-reloading TLS ([principals](../API.md#principals-and-credentials),
[TLS](../USAGE.md#tls)).

## Grant evaluation

User and role grants combine by union, so a narrower grant never revokes wider role
access. Token scopes narrow an owner's effective rights.

- **Anonymous without grant:** receives a `401` challenge.
- **Signed-in without dataset grant:** receives `404` to hide dataset existence.
- **Read-only on update:** receives `403`.
- **Dataset admin creating dataset:** receives `403`, since creation requires
  `server-admin`.
- **Read-only server:** rejects every write, including admin writes.

Revoking a credential closes its active streams. Audit effective rights via the
[permissions route](../API.md#permissions) before rolling out changes.

## Scoped protections

### Graph and triple grants

Named-graph grants exclude the default graph unless listed explicitly.

```toml
[[users.grants]]
dataset = "books"
level = "read"
graphs = ["urn:catalog:public"]
endpoints = ["query", "gsp-r"]
```

Triple protections filter further by predicate, subject class, graph or caller-bound
pattern, though visible triples can still reference IRIs from hidden facts. Restricted
readers get `403` on dataset validation routes to avoid leaking hidden shapes or counts.

### Replication grants

Replicas need whole-dataset read access on `replication` (graph-restricted grants cannot
replicate), or mutual TLS peer certificates in `--peer-roster-file` or `[[peers]]`.

```toml
[[users.grants]]
dataset = "books"
level = "read"
endpoints = ["replication"]
```

### Views, MCP and metrics

Incremental view grants still require query endpoint access. A protection or a grant
limited to some graphs also restricts [graph views](../querying/incremental-views.md#read-restrictions-and-declassification):
administrators alone read a graph that a view wrote without declassification. Metrics scraping and outbound
federation (`SERVICE`, HTTP `LOAD`) use separate `metrics` and `federate` grants.

HTTP MCP filters tools by caller profile and requires `--mcp-allow-update` plus write
grants for mutations ([MCP over HTTP](../USAGE.md#over-http),
[agent memory grants](../USAGE.md#agent-memory-grants)).

## Network and outbound policy

- **Host allowlist:** open servers reject unknown `Host` headers with `421` unless listed
  in `--public-host`.
- **CORS:** open servers reject cross-origin writes with `403` unless explicitly allowed.
- **Outbound requests:** private IPs are blocked by default. `--outbound-allow` is an
  exclusive allowlist (hostnames resolving to private IPs need the IP or CIDR allowed
  too). `--no-service` blocks `SERVICE` only, not HTTP `LOAD`
  ([outbound policy](../USAGE.md#outbound-requests-service-and-load)).
- **Rate limits:** protect shared endpoints with `--rate-limit` or a config file; trust
  forwarded IPs only from listed proxy CIDRs.

## Next steps

- [Access control and protocols](../server/README.md) details SPARQL, GraphQL, stored
  queries, the resource catalog and linked-data publishing.
- [Backup and restore](backup-and-restore.md) protects data before going live.
