---
description: Require authentication, terminate TLS, enforce dataset, graph, and triple grants, and restrict outbound network requests.
---

# Access control and security

Sparkles listens on loopback (`127.0.0.1:3030`) with full local access by default and
refuses to bind a non-loopback address unless authentication is configured or
`--allow-open-network` is passed explicitly. Configure authentication, terminate TLS, and
verify effective grants before exposing a server beyond loopback.

```mermaid
flowchart TD
    req["Caller request"] --> mode{"Auth configured?"}
    mode -->|"No (open server)"| open{"Host and Origin gate"}
    open -->|"Refused"| r421["421 or 403 Refused"]
    open -->|"Allowed"| local["Local principal"]
    local --> guard["Graph, triple, and outbound guards"]
    mode -->|"Yes"| auth{"Authenticate caller"}
    auth -->|"Invalid credentials"| r401["401 Unauthorized"]
    auth -->|"Anonymous or verified"| csrf{"Applicable Origin and CSRF check"}
    csrf -->|"Refused"| r403c["403 Forbidden"]
    csrf -->|"Allowed"| grant{"Unioned dataset and route grant"}
    grant -->|"Anonymous, auth required or insufficient grant"| r401
    grant -->|"Signed in, no dataset visibility"| r404["404 Not Found"]
    grant -->|"Signed in, missing action grant"| r403["403 Forbidden"]
    grant -->|"Granted"| guard
    guard --> eng["Query and write engine"]
```

## Authentication and TLS

Starting the server with an auth TOML file denies anonymous access by default (keeping
only explicit `[anonymous]` grants) and returns `401` on invalid credentials.

```sh
sparkles serve --host 0.0.0.0 --port 3030 \
  --data-dir /var/lib/sparkles \
  --auth-config /etc/sparkles/auth.toml
```

Sparkles authenticates callers through HTTP Basic, scoped bearer tokens, OIDC JWTs,
Cloudflare Access headers, trusted proxy headers, or mutual TLS client certificates.
Native TLS (`--tls-cert` and `--tls-key`) checks PEM files once a minute and reloads on
`SIGHUP` without dropping the listener, keeping the active certificate pair if a renewed
file fails validation.

Manage sessions, scoped API tokens, and effective caller permissions over HTTP or in
**Admin > Tokens** (`/ui/admin/tokens`):

```http
GET    /api/v1/auth/me
POST   /api/v1/auth/login
POST   /api/v1/auth/logout
GET    /api/v1/auth/tokens
POST   /api/v1/auth/tokens
DELETE /api/v1/auth/tokens/{id}
```

Inspect effective permissions for a bearer token before rolling out policy changes:

```sh
curl -sS -H "Authorization: Bearer $TOKEN" \
  https://sparql.example.org/api/v1/auth/me
```

Revoking a token or session closes its active streams immediately.

The CLI and Desktop share [saved logins](../USAGE.md#saved-logins) by
deployment URL. Browser sessions remain independent. Server sealing keys
and backup keys stay in their own stores.

## Grants and union semantics

User and role grants combine by union with no deny rules: a narrower grant never revokes
wider access granted by another role. Token scopes narrow an owner's effective rights.

- **Anonymous without grant:** receives `401` with an authentication challenge.
- **Signed-in without dataset grant:** receives `404` so unauthorized callers cannot
  enumerate dataset names.
- **Read-only caller on write:** receives `403`.
- **Dataset admin creating a dataset:** receives `403`, because dataset creation requires
  `server-admin`.
- **Read-only server:** rejects every write and admin mutation globally (dry runs can be
  admitted separately with `--allow-dry-runs`).

### Dataset, graph, and triple scopes

Named-graph grants exclude the default graph unless listed explicitly. This `auth.toml`
snippet grants a reader access to one public graph and allows whole-dataset replication:

```toml
version = 1

[[users]]
name = "catalog-reader"
password = "$argon2id$v=19$m=19456,t=2,p=1$..."  # sparkles auth config hash

[[users.grants]]
dataset = "books"
level = "read"
graphs = ["urn:catalog:public"]
endpoints = ["query", "gsp-r"]

[[users.grants]]
dataset = "books"
level = "read"
endpoints = ["replication"]
```

Triple protections filter further by predicate, subject class, graph, or caller-bound
pattern, though visible triples can still reference IRIs that also appear in hidden facts.
Restricted readers receive `403` on dataset validation routes so shapes and violation
counts cannot reveal hidden triples.

### Views, replication, metrics, and MCP

Replicas need whole-dataset read access on the `replication` endpoint (graph-restricted
grants cannot replicate) or mutual TLS peer certificates in `--peer-roster-file`.

Incremental view queries still require query endpoint access, and any graph restriction or
triple protection blocks non-admin reads on graphs written by a view without explicit
declassification ([Incremental views](../features/incremental-views.md)). Prometheus
scraping and outbound federation use separate `metrics` and `federate` server permissions.

HTTP MCP filters tools by caller profile, advertises RFC 9728 OAuth protected-resource
metadata when OIDC is enabled, and requires `--mcp-allow-update` plus write grants for
mutations ([MCP server and grounded Ask](../features/mcp-and-ask.md)).

## Network, CORS, and outbound guards

Exposed servers enforce browser and outbound SSRF protections by default:

- **Host allowlist:** open servers answer only IP literals, `localhost`, `--host`, and
  `--public-host` names, rejecting any other Host header with status 421 to stop DNS
  rebinding.
- **Cross-origin writes:** browsers receive no CORS headers by default, and open servers
  reject cross-origin writes with status 403 unless the origin is listed in
  `--cors-origin` or `cors.origins`.
- **Outbound `SERVICE` and `LOAD`:** servers block loopback, private, shared, and
  unique-local addresses by default. Link-local addresses (such as cloud metadata
  endpoints) always require an explicit address or CIDR entry in `--outbound-allow`, which
  turns it into an exclusive allowlist; hostnames resolving to private IPs need that IP or
  CIDR allowed too.
- **Disabling federation:** passing `--no-service` disables federated `SERVICE` calls only
  and does not block HTTP `LOAD`.
- **Offline servers:** `--offline` refuses every outbound request, and `--disable-ai` refuses
  requests to model providers alone. Both lock the
  [runtime switch](../API.md#kill-switches) they set.
- **Rate limits and proxies:** protect shared endpoints with `--rate-limit` or
  `--rate-limit-config`, and trust forwarded client IPs only from listed proxy CIDRs or
  `unix`.

## Reference

- **Full auth schema and flags:** [Config, flags, and environment](../reference/configuration.md)
  documents all `auth.toml`, TLS, OIDC, and rate-limit options.
- **Auth endpoints and headers:** [HTTP and protocol API](../reference/http-api.md) covers
  OIDC callbacks, device flow, and token endpoints.
- **Data protection:** [Backup, restore, and replication](backup-and-replication.md)
  configures encrypted backups and authenticated read replicas.
