---
description: Require authentication, terminate TLS, and enforce dataset, graph, branch, endpoint and triple grants before exposing Sparkles.
---

# Access control

Sparkles binds loopback with full local access by default and refuses non-loopback binds
unless authentication is configured or `--allow-open-network` is passed. Configure
authentication and grants before exposing the server to shared networks.

```mermaid
flowchart TD
    req["Caller request"] --> auth["Auth (Basic, Bearer, OIDC, mTLS)"]
    auth --> acl["Unioned grants (dataset, graph, triple)"]
    acl --> guard["Policy and outbound guards"]
    guard --> eng["Query and write engine"]
```

## Enabling authentication

Pass an authentication TOML file at startup. With authentication active, anonymous callers
receive only the grants under `[anonymous]` (none by default), and invalid credentials
return `401`.

```sh
sparkles serve --host 0.0.0.0 --port 3030 \
  --data /var/lib/sparkles \
  --auth-config /etc/sparkles/auth.toml
```

Sparkles accepts HTTP Basic, scoped bearer tokens, OIDC JWTs, Cloudflare Access headers
and trusted proxy headers over hot-reloading TLS. See
[principals and credentials](../API.md#principals-and-credentials) and
[TLS setup](../USAGE.md#tls).

## Grant evaluation

User and role grants combine by union, so adding a narrower grant never revokes wider
access already granted through a role. Token scopes narrow an owner's effective rights.

- **Anonymous caller without a grant:** receives `401` challenge.
- **Signed-in caller without a dataset grant:** receives `404`, hiding the dataset name.
- **Read-only caller on an update:** receives `403`.
- **Dataset administrator creating a dataset:** receives `403`, since creation requires
  `server-admin`.
- **Read-only server:** rejects all writes, even from administrators.

Revoking a credential closes its active streams. Check effective rights with the
[permissions route](../API.md#permissions) before rolling out policy edits.

## Scoped protections

### Graph and triple grants

Limit a reader to a named graph by adding a grant block under the relevant user or role.
Named-graph grants exclude the default graph unless the default graph is listed
explicitly.

```toml
[[users.grants]]
dataset = "books"
level = "read"
graphs = ["urn:catalog:public"]
endpoints = ["query", "gsp-r"]
```

Triple protections narrow visibility further by predicate, subject class, graph or
caller-bound pattern. Visible triples can still mention IRIs that appear in hidden facts.
Graph- or triple-restricted readers receive `403` from dataset validation routes to avoid
leaking hidden shapes or counts.

### Replication grants

Asynchronous replicas need whole-dataset read access on the `replication` endpoint.
Graph-restricted grants cannot replicate. Alternatively, authenticate replicas with mutual
TLS peer certificates configured in `--peer-roster-file` or `[[peers]]`.

```toml
[[users.grants]]
dataset = "books"
level = "read"
endpoints = ["replication"]
```

### Views, MCP and metrics

Named incremental view grants do not open query endpoints on their own; callers still need
endpoint access. Metrics scraping and outbound federation (`SERVICE` and HTTP `LOAD`) use
separate `metrics` and `federate` grants.

HTTP MCP endpoints filter tools by caller profile and require `--mcp-allow-update` plus
write grants before allowing mutations. See [MCP over HTTP](../USAGE.md#over-http) and
[agent memory grants](../USAGE.md#agent-memory-grants).

## Network and outbound policy

Protect against unauthorized cross-origin writes and server-side request forgery before
allowing untrusted queries.

- **Host allowlist:** open servers reject unrecognized `Host` headers with `421` unless
  listed with `--public-host`.
- **CORS:** open servers reject cross-origin writes with `403` unless explicitly allowed.
- **Outbound requests:** private IP addresses are blocked by default.
  `--outbound-allow` acts as an exclusive allowlist, and listed hostnames that resolve to
  private addresses also need that address or network allowed. `--no-service` refuses
  `SERVICE` only (not HTTP `LOAD`). See
  [outbound requests](../USAGE.md#outbound-requests-service-and-load).
- **Rate and concurrency limits:** protect shared endpoints with `--rate-limit` or a
  rate-limit configuration file, trusting forwarded IP headers only from listed proxy
  CIDRs.

## Next steps

- [Access control and protocols](../server/README.md) details SPARQL, GraphQL, stored
  queries, the resource catalog and linked-data publishing.
- [Backup and restore](backup-and-restore.md) protects data before going live.
