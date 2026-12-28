# C21: Outbound notifications

> **Status:** implemented
>
> **Phases:** Phase 1 is the `notifications` settings kind, the webhook and ntfy
> channels, delivery with retries, deduplication and repeats, a test send, delivery
> status and metrics, the memory review and backup failure events, the model budget
> event, `sparkles notify` and the NixOS documentation. Phase 2 adds an email channel.
> Phase 3 adds a Notifications section to the UI's server page.
>
> **User docs:** [API: Notifications](../API.md#notifications) ·
> [Usage: Sending notifications](../USAGE.md#sending-notifications) ·
> [Features](../FEATURES.md)
>
> This is the design as written before implementation. The [Outcome](#outcome) section at
> the end records how it landed.

This design was written from the public documentation of ntfy's publish API, the
Standard Webhooks specification, the CloudEvents specification's JSON format,
Prometheus Alertmanager's webhook receiver and its `repeat_interval`, RFC 2104 (HMAC),
RFC 9110 on `Retry-After`, and, for Phase 2, RFC 5321, RFC 5322, RFC 3207, RFC 4954,
RFC 6409 and RFC 8314. It builds on layered settings ([C19](C19-layered-settings.md)),
agent memory maintenance ([C18](C18-natural-language-questions-and-ingest/README.md) §8),
backup policies ([F05](F05-snapshot-repositories/README.md)) and the server's outbound policy.

## 1. Summary

Some of what happens in a server needs a person, and nobody is told. A scheduled
consolidation of agent memory proposes facts on a review branch, and the next pass
writes nothing until someone reviews it, so memory stops growing in silence. A backup
policy fails at night, and the only trace is a log line and a metric that nobody
watches. A model provider's daily token budget runs out, and every question fails with
`budget-exceeded` until midnight UTC.

This spec adds outbound notifications. The operator or a server administrator
configures channels, which are a webhook or an ntfy topic, and routes from event types
to channels. The server sends a small JSON envelope for each event, retries a failed
delivery a bounded number of times, and repeats a notification about a condition that
persists at most once per interval, so a stuck review does not flood a phone.

## 2. Goals and non-goals

Goals:

- An operator declares channels and routes in the settings file, and a server
  administrator changes them at runtime unless a field is locked, as for the `models`
  kind of C19 §11.
- Channel credentials are named by secret, never written in the settings.
- Every request goes through the server's outbound policy.
- A delivery that fails for a transient reason is retried with backoff, and one that
  cannot succeed is not.
- A condition that lasts is notified once and then at most once per repeat interval
  until it clears.
- A server administrator can send a test notification and can see, per channel, the
  last success and the last failure.
- Notifications are off until the configuration turns them on.

Non-goals:

- Notifications to dataset users through channels of their own. The recipients of the
  events of §3.1 are the people who run the server, and dataset admins choose the
  thresholds of their dataset's events but not the channels. The one exception is a
  watch on an entity ([U12](U12-ontology-workbench/SPEC.md#watches)), whose owner is
  told through an email channel that a server administrator marks for watchers, at the
  owner's verified address, as the Outcome records.
- A general event bus or a subscription API. The change feed of
  [CI](CI-commit-identity.md) already serves programs that follow commits.
- Chat formats such as Slack's or Discord's message payloads. A webhook relay or ntfy
  covers them.
- Delivery that survives a restart. The queue lives in the process (§6.5).

## 3. Events

### 3.1 Event types

| Type | Scope | Fires when | Repeats |
|---|---|---|---|
| `memory.review.pending` | dataset | The oldest open review branch of the dataset is older than its `memory.review.notifyAfter` | At most every `memory.review.repeatEvery` while the dataset has open review branches |
| `backup.failed` | server | A run of a backup policy ends `failed` or `partial` | At most every `repeatEvery` of the kind for the same policy, until a run of the policy succeeds |
| `models.budget.exceeded` | server | A provider's tokens counted today reach its `budget.tokensPerDay` | Once per provider and UTC day |
| `notification.test` | server | A server administrator asks for a test | Never deduplicated |
| `backup.verify.failed` | server | A verification fails or finds a damaged backup | At most every `repeatEvery` per repository, until the damaged backups and failed verifications are resolved (Outcome) |
| `backup.gc.failed` | server | A GC fails or a policy cannot start one | At most every `repeatEvery` per repository, until a GC that deletes succeeds |
| `backup.overdue` | server | An enabled policy missed two scheduled instants since its last success, or since it was enabled when it has no success yet | At most every `repeatEvery` per policy, until it succeeds |
| `repository.refresh.failed` | dataset | The background refresh of a backup repository that an enabled policy backs the dataset up into fails `backup.refresh.notifyAfterFailures` consecutive times | At most every `repeatEvery` per repository and dataset, until a refresh of the repository succeeds |
| `entity.changed` | dataset | A batch window of a watch owner's matches in a dataset closes ([U12](U12-ontology-workbench/SPEC.md#watches)) | Never deduplicated. It goes only to the owner, through email channels with `watchers`, and no route carries it |

An open review branch is a branch whose name the memory inbox treats as review work
(`ingest.`, `review.`, `consolidation.` and `proposals.` branches) and that has commits
of its own that `main` does not have. Its age is the time since the branch was created.
This is what a scheduled consolidation waits for when it reports `pending-review`.

**`backup.overdue`.** The missed instants are counted from an anchor. The anchor is the
policy's last success when it has one, and otherwise the time from which the policy has
been enabled on its present schedule. The event fires when no run of the policy is going
on and the time is past the second scheduled instant after the anchor. An instant counts
whether its run failed, was skipped or never started, so a new policy whose runs are all
skipped for a full task queue is reported.

- The enabled time is set when the policy is created enabled, when it is enabled again,
  and when its schedule or time zone changes. A disabled policy has none and is never
  overdue. A reload of the backup configuration records the change when it takes effect,
  and a scheduler step that is under way then does not undo it.
  A policy that the server sees for the first time, such as one from the backup
  config file or from a release that did not record the time, counts from that moment.
- The enabled time is kept with the scheduler's state in `policy-state.json`, so a
  restart does not start the count again.
- The condition clears when the policy succeeds, is disabled or removed, or is otherwise
  no longer past the second instant.

**`repository.refresh.failed`.** The server reads each backup repository's marker, totals
and last GC in the background, at the start, after a reload of the backup configuration,
after each backup task into the repository whether it succeeds or fails, after the other
operations that change the repository and when its page is read. One such read is a
refresh. A backup request that is refused before its task starts refreshes nothing.

- A refresh fails when the repository cannot be opened or when its totals or its last GC
  cannot be read. A refresh that a change of the repository's configuration overtakes, even
  after its last read, or that is cancelled, counts neither as a failure nor as a
  success. Refreshes may overlap, and one that started before another whose result is
  already counted is ignored.
- The failures of a repository are counted in the process. A success sets the count to
  zero, and so do a restart and a repository at another location that takes the name.
- The refreshes at the start run while the datasets still open. Their failures count, and
  the event they lead to is raised once the server is ready, unless a repository at
  another location has taken the name by then.
- A repository concerns a dataset when an enabled backup policy selects the dataset and
  names the repository. At each failed refresh the event is raised for every such dataset
  whose `backup.refresh.notifyAfterFailures` (§5.4) is at most the count. A dataset
  without the setting sends none, which is the default.
- The key is `repository.refresh.failed/{repository}/{dataset}`, and the interval is the
  `repeatEvery` of the kind. A success clears the keys of the repository. The minute's
  check clears the key of a dataset that the repository no longer concerns or that no
  longer has the setting.
- The event does not start refreshes of its own, so a repeat comes with the first failed
  refresh after the interval.

Failed maintenance tasks, failed embeddings and replication lag are candidates for
later event types. Each new type needs a name, a scope, a trigger and a repeat rule in
this table.

### 3.2 The envelope

Every channel carries the same envelope. The webhook sends it as the body, and ntfy
gets its text fields (§4.2).

```json
{
  "version": 1,
  "id": "0b4f8a7e-6f53-4a8e-9a43-1f1f5c1f2d7e",
  "type": "memory.review.pending",
  "time": "2026-10-10T09:00:00Z",
  "server": "sparkles-prod",
  "dataset": "org",
  "severity": "warning",
  "title": "Memory review waiting in org",
  "summary": "3 review branches in org wait for review. The oldest, consolidation.20261007-1, was created 3 days ago.",
  "link": "https://sparkles.example.org/ui/memory?ds=org&tab=inbox",
  "data": {
    "open": 3,
    "oldest": { "branch": "consolidation.20261007-1", "kind": "consolidation", "created": "2026-10-07T02:00:00Z" },
    "branches": ["consolidation.20261007-1", "ingest.standup-4", "review.alice.20261009-1"],
    "notifyAfter": "2d",
    "repeatEvery": "1d"
  }
}
```

`version` changes only when a member is removed or changes meaning. New members may be
added at any time, and receivers ignore members they do not know. `id` is unique per
notification and stays the same across the retries of one delivery, so a receiver can
drop a duplicate. The names `id`, `type` and `time` follow CloudEvents, without its
`specversion` and `source`, which a receiver of one server does not need. `server` is
the kind's `server` setting or else the host name. `dataset` is absent for server-wide
events. `severity` is `info`, `warning` or `critical`. `link` is absolute when the kind
sets `baseUrl` and a path under `/ui` otherwise. `data` holds the event-specific
members, listed per type in docs/API.md.

## 4. Channels

A channel has a name, a `type` and the members of its type. Channels are a map keyed by
name in the kind (§5), so a lock can name one channel and the layers merge channel by
channel.

### 4.1 Webhook

```json
{ "type": "webhook", "url": "https://hooks.example.org/sparkles", "signingSecret": { "secret": "hook-signing" } }
```

The server sends `POST url` with the envelope as an `application/json` body. A `2xx`
answer is a success. A URL that carries a credential, which is a user name, a password,
a query or a fragment, is refused, because the settings must not hold credentials.
Such a URL, such as an incoming webhook whose path holds a token, is named by
`urlSecret: { "secret": NAME }` in place of `url`, and the server reads the whole URL
from the secret at each delivery.

With `signingSecret`, the request carries the three headers of Standard Webhooks:

- `webhook-id`, the envelope's `id`;
- `webhook-timestamp`, the time of the attempt in seconds since the Unix epoch;
- `webhook-signature`, `v1,` followed by the Base64 HMAC-SHA256 of
  `{webhook-id}.{webhook-timestamp}.{body}` under the key.

A secret value that starts with `whsec_` is decoded from Base64 after the prefix, as
Standard Webhooks specifies, and any other value is used as bytes. A receiver checks
the signature and rejects a timestamp far from its clock, which stops replays.

### 4.2 ntfy

```json
{ "type": "ntfy", "server": "https://ntfy.sh", "topic": "sparkles-ops", "token": { "secret": "ntfy-token" }, "priority": 4, "tags": ["warning"] }
```

The server publishes with ntfy's JSON publish API, a `POST` of
`{topic, title, message, priority, tags, click}` to the root of `server`. The default
server is `https://ntfy.sh`. `message` is the envelope's `summary`, `title` its
`title`, and `click` its link when the link is absolute. `token` names a secret that
holds an ntfy access token and is sent as `Authorization: Bearer`. The priority is 1
to 5. Without one, the server uses 4 for `warning`, 5 for `critical` and 3 otherwise.
`tags` are added to the event type's own tag. A topic on a public ntfy server can be
read by anyone who guesses its name, so the user docs recommend a token with a reserved
topic or a server of one's own.

### 4.3 Email (Phase 2)

```json
{ "type": "email", "host": "smtp.example.org", "port": 587, "tls": "starttls", "username": "sparkles", "password": { "secret": "smtp" }, "from": "sparkles@example.org", "to": ["ops@example.org"] }
```

The server submits a message on the submission port of RFC 6409 with STARTTLS (RFC
3207), or on port 465 with implicit TLS (RFC 8314), and authenticates with SASL PLAIN
(RFC 4954) when `username` is set. A plain connection without TLS is refused. The
message follows RFC 5322 with the title as the subject and the summary, the link and
the data as a plain-text body. The SMTP host passes the outbound policy's host check
before the server connects. The transaction follows RFC 5321, and a `4xx` reply is
retried as a transient failure while a `5xx` reply is not. Phase 2 picks a mail crate
and records it in PROVENANCE.

## 5. Configuration

### 5.1 The `notifications` kind

Notifications are a server-wide settings kind of C19, next to `models`.

```json
{
  "enabled": true,
  "server": "sparkles-prod",
  "baseUrl": "https://sparkles.example.org",
  "repeatEvery": "1d",
  "channels": {
    "phone": { "type": "ntfy", "topic": "sparkles-ops", "token": { "secret": "ntfy-token" } },
    "ops": { "type": "webhook", "url": "https://hooks.example.org/sparkles", "signingSecret": { "secret": "hook-signing" } }
  },
  "routes": {
    "memory.review.pending": ["phone"],
    "backup.*": ["phone", "ops"],
    "*": ["ops"]
  },
  "delivery": { "attempts": 5, "backoffSecs": 30, "maxBackoffSecs": 1800, "timeoutSecs": 10 }
}
```

The built-in defaults are `enabled: false`, no channels, no routes, a `repeatEvery` of
one day and the delivery values above. With `enabled` false, nothing is sent except a
test.

A route's key is an event type, a prefix ending in `.*`, or `*`. An event goes to the
union of the channels of every key that matches it, so the example sends a backup
failure to `phone` and `ops` once each. A route that names an unknown channel is
refused when the kind is written, as a role that names an unknown provider is refused
in `models`. Routes are a map so that the layers merge them per key and a lock can fix
one route.

`delivery.attempts` counts the first attempt, from 1 to 10. The wait before attempt
`n + 1` is `backoffSecs × 2^(n−1)`, at most `maxBackoffSecs`, or the delivery's
`Retry-After` when that is longer and still within `maxBackoffSecs`.

### 5.2 Layers and locks

The kind uses the layers of C19 §11.1.

1. The built-in defaults.
2. The declared `server.notifications` object of the settings file.
3. The runtime layer in `<dataDir>/notifications.json`.

The settings file's `server` member gains `notifications` next to `locked`, and
`server.locked` accepts fields that start with `notifications`, such as
`notifications.channels.phone` or `notifications.enabled`. A lock on a channel fixes all
of its members and keeps it from being removed. As for providers, `null` for a channel
in a `PATCH` removes a declared channel by storing `null` in the runtime layer.

The settings file is the declared layer because it already reloads on SIGHUP, already
holds `server.locked`, and is already a free-form option of the NixOS module. A
separate `--notify-config` flag would have needed its own reload, its own module option
and its own check.

### 5.3 Secrets

A secret reference is `{ "secret": NAME }`, as in a provider's `apiKey`. The names share
the namespace of C19 §11.2, so a notification secret has the same two sources. The
declared source is `--model-secret NAME=file:PATH` or `NAME=env:VARIABLE`, and the
runtime source is a value stored with `PUT /$/server/secrets/{name}`, which a
`secrets.NAME` lock in `server.locked` turns off. `GET /$/server/secrets` lists the
channels that use each secret next to the providers. A channel member that holds a
credential inline, such as a `token` string, is refused. The server reads a secret at
each delivery, so a rotated file applies without a reload.

### 5.4 Dataset settings

Events that belong to a dataset take their thresholds from that dataset's settings, so a
dataset admin decides how patient the dataset's reviewers are. The `memory` kind gains
`review`.

```json
{ "review": { "notifyAfter": "2d", "repeatEvery": "1d" } }
```

`notifyAfter` is the age of the oldest open review branch at which the event fires.
Without it the dataset sends no memory review event, which is the default. `repeatEvery`
is the shortest time between two notifications about the same dataset and defaults to
the `repeatEvery` of the `notifications` kind. Both are durations such as `12h` or `2d`,
at least one hour. Like every dataset setting, both can be declared in the settings file
for every dataset or one, and locked there.

The dataset kind `backup` holds the threshold of `repository.refresh.failed`.

```json
{ "refresh": { "notifyAfterFailures": 3 } }
```

`notifyAfterFailures` is a whole number from 1 to 1000. Without it the dataset sends no
such event. The event is sent once per dataset, so a value in the settings file's
`defaults` sends one for each dataset that a policy backs up into the failing repository.

## 6. Delivery

### 6.1 Outbound policy

Every request goes through the server's outbound policy, as SERVICE, LOAD and the model
providers do. A channel on a loopback or private address needs
`--outbound-allow-private` or an `--outbound-allow` entry, and a link-local address
needs an `--outbound-allow` entry either way. A refusal by the policy is final, is
never retried, and is reported with the result `refused`.

### 6.2 Retries

A delivery is retried when the connection fails, when it times out, and on `408`,
`429` and `5xx` answers. Any other answer, a refusal by the policy, and a missing or
unreadable secret end the delivery at once. The waits follow §5.1. An attempt's timeout
is `delivery.timeoutSecs`, capped by the outbound policy's own timeout.

### 6.3 Deduplication and repeats

Each event that describes a condition has a key, such as
`memory.review.pending/org` or `backup.failed/nightly`. The server keeps, per key, when
the condition was first notified, when it was last notified and how many times. An
event whose key was notified less than its repeat interval ago is suppressed and
counted. When the condition clears, the key is removed, so the next occurrence is
notified at once. A memory review clears when the dataset has no open review branch,
and a backup failure clears when a run of the policy succeeds.

The keys are kept in `<dataDir>/notifications-state.json`, so a restart does not send
the same notification again. A server without a data directory keeps them in the
process.

The rule follows Alertmanager's `repeat_interval`, which resends an alert that is
still firing after the interval and stays quiet in between.

### 6.4 Evaluation

The server checks the memory review and budget conditions once a minute, in one
background task. The backup event is sent when a policy run ends. An event is routed
when it is raised, and a change to the routes or channels applies to the events raised
after it.

### 6.5 The queue

Deliveries wait in a queue in the process, with at most 1,000 entries. A delivery that
does not fit is dropped with the result `dropped` and a warning in the log. The queue is
lost when the server stops, and the deliveries in it are neither sent nor retried after
a restart. This keeps the design free of a delivery log on disk. A condition that
persists is notified again after the restart, since its key was saved only when a
delivery was queued and its repeat interval runs from then.

### 6.6 Test send

`POST /$/notifications/test/{channel}` sends a `notification.test` envelope to the
channel at once, in one attempt, whether or not `enabled` is set and whatever the
routes say. The answer reports the result, the HTTP status the channel gave and the
time it took. A failure answers `502` with the error, so an administrator can fix a
channel before turning notifications on.

## 7. Status, metrics and audit

`GET /$/notifications` answers whether notifications are enabled, each channel with its
type, its target without credentials, its last success and its last failure with the
error, the length of the queue, the active keys of §6.3, and the last 50 deliveries with
their results and attempts. The counters and the recent deliveries live in the process
and start empty after a restart.

The metrics are:

- `sparkles_notifications_sent_total{channel,event,result}`, a counter of deliveries by
  final result, which is `ok`, `failed`, `refused` or `dropped`;
- `sparkles_notifications_retries_total{channel}`, a counter of retried attempts;
- `sparkles_notifications_suppressed_total{event}`, a counter of events that a repeat
  interval held back;
- `sparkles_notifications_queued`, a gauge of the queue's length.

Changes to the `notifications` kind are logged as `server_settings_changed` under
`sparkles::audit`, as for `models`. A test send is logged there as `notification_test`
with the channel and the principal. Each failed delivery is logged as a warning under
`sparkles::notify` with the channel, the event type and the error, and the error never
contains a secret or a URL read from a secret.

## 8. HTTP

| Method and path | Needs | Effect |
|---|---|---|
| `GET`, `PATCH`, `PUT`, `DELETE /$/server/settings/notifications` | server `admin` | The kind, as in C19 §11.3. |
| `GET /$/notifications` | server `admin` | The status of §7. |
| `POST /$/notifications/test/{channel}` | server `admin` | The test send of §6.6. |

The dataset thresholds of §5.4 are written through `/$/settings/{ds}/memory` with
dataset `admin`.

## 9. CLI

```
sparkles notify status [--json]
sparkles notify test CHANNEL [--json]
```

Both take the target options of `sparkles settings`. The configuration is changed with
`sparkles settings set --global notifications.enabled=true` and the other commands of
C19, which take `--global notifications` where they take a server kind. A secret is
stored with `sparkles secrets set NAME`.

## 10. NixOS module

The module's free-form `services.sparkles.settings` already passes `server` through, so
`settings.server.notifications` declares the kind and `settings.server.locked` locks it.
The secrets are declared with `services.sparkles.models.secrets`, whose entries become
`--model-secret` flags, for example from a sops-nix file. The build's
`sparkles settings check` validates the declared kind. No new module option is needed,
and the option descriptions and the user docs show the example.

## 11. UI (Phase 3)

The server page gets a Notifications section for server administrators, next to Models.
It shows each channel's status from `GET /$/notifications`, edits the kind with the
settings components of C19 §10, and has a Send test button per channel. Phase 1 leaves
it out because the API and the CLI cover the work, and because the server page's Models
section is changing in parallel work.

## 12. Phases

- **Phase 1.** The kind with its layers, locks and secrets, the webhook and ntfy
  channels, the queue with retries and backoff, deduplication and repeats, the test
  send, the status route and metrics, the `memory.review.pending`, `backup.failed` and
  `models.budget.exceeded` events, `sparkles notify`, and the user and NixOS docs.
- **Phase 2.** The email channel of §4.3.
- **Phase 3.** The UI section of §11.

## 13. Rejected alternatives

- **Notifications in Alertmanager only.** Sparkles exports Prometheus metrics, and an
  operator with Alertmanager can alert on them. Many single-server installations do
  not run it, and a metric cannot say which branch waits for review or link to it.
- **A separate configuration file.** See §5.2.
- **Inline tokens and signing keys.** They would end up in the Nix store, in the
  answers of `GET /$/server/settings/notifications` and in backups of API answers.
- **Routes as a list of rules.** A list is one field in C19's layers, so a lock or a
  runtime change would replace all routes at once.
- **Retrying forever.** A channel that is down for a day would collect an unbounded
  queue. Bounded attempts and the repeat of a lasting condition cover the gap.
- **Persisting the queue.** It needs a delivery log with its own recovery, for a channel
  that tells people about conditions the server re-evaluates anyway.
- **Chat-specific payloads.** Each chat service has its own format and its own
  versioning. A webhook relay or ntfy's integrations translate the envelope.
- **Dataset admins choosing channels.** Channels are outbound connections of the
  server, which C19 leaves to server administrators. Watches on entities keep this
  rule. A user does not name a destination, and an administrator decides which email
  channel may carry watches, while the address is the user's own verified one. Webhook
  and ntfy channels have no per-user address and do not carry watches.

## 14. Acceptance examples

- **A1.** With a webhook channel with a signing secret and a route for
  `notification.test`, `POST /$/notifications/test/hook` delivers one request whose
  `webhook-signature` verifies against the secret, and the answer is `200` with
  `result: ok`.
- **A2.** A channel whose server answers `503` twice and then `200` is delivered on the
  third attempt, after waits that double. `GET /$/notifications` shows the success, and
  the metrics count one `ok` and two retries.
- **A3.** A channel whose server answers `400` is tried once, and its last failure
  shows the status.
- **A4.** A webhook at `http://127.0.0.1` on a server without
  `--outbound-allow-private` is never contacted, and the delivery ends `refused`.
- **A5.** A dataset with `memory.review.notifyAfter = 2d` and a consolidation branch
  created three days ago sends one `memory.review.pending`. Evaluations in the next 23
  hours send nothing. The evaluation 24 hours later sends a second one. After the
  branch is merged, the next evaluation sends nothing and clears the key, and a new
  branch notifies again once it is two days old.
- **A6.** With `notifications.channels.phone` locked, a `PATCH` that changes the topic
  is `409` with `locked-by-config`, and a `PATCH` that adds another channel succeeds.
- **A7.** A `PATCH` with a `token` string in place of a secret reference is `400`, and a
  `PATCH` with a route to an unknown channel is `400`.
- **A8.** A backup policy run that fails sends one `backup.failed`, a second failure
  within `repeatEvery` sends none, and after a successful run the next failure sends
  one again.
- **A9.** With `enabled` false, no event is delivered, and the test send still works.
- **A10.** No answer, log line or envelope contains the value of a secret.

## 15. Sources

- ntfy's documentation of publishing, its JSON publish format, priorities, tags,
  click actions and access tokens.
- The Standard Webhooks specification, for the `webhook-id`, `webhook-timestamp` and
  `webhook-signature` headers, the signed content and the `whsec_` key format.
- The CloudEvents specification and its JSON event format, for the `id`, `type` and
  `time` attributes.
- Prometheus Alertmanager's documentation of the webhook receiver and of
  `repeat_interval`.
- RFC 2104, HMAC, and RFC 4231 for its SHA-256 test vectors.
- RFC 9110, section 10.2.3, for `Retry-After`.
- For Phase 2, RFC 5321 (SMTP), RFC 5322 (message format), RFC 3207 (STARTTLS), RFC
  4954 (SMTP AUTH), RFC 6409 (message submission) and RFC 8314 (implicit TLS).
- The Sparkles code and specs C18, C19 and F05.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`C21-outbound-notifications.md`](C21-outbound-notifications.md), written on
  2026-10-10 from:
  - the public documentation of ntfy's publish API, the Standard Webhooks
    specification, the CloudEvents specification and Prometheus Alertmanager's webhook
    receiver and `repeat_interval`;
  - RFC 2104 and RFC 4231 (HMAC), and RFC 9110 on `Retry-After`;
  - for the email channel of Phase 2, RFC 5321, RFC 5322, RFC 3207, RFC 4954, RFC 6409
    and RFC 8314;
  - the Sparkles code and specs C18, C19 and F05.
- **Implementation:** Phase 1, from the spec, docs/API.md and the Sparkles code only
  (2026-10-10). It adds no dependency. HMAC-SHA256 is written on the `sha2` crate the
  server already uses, and checked against the vectors of RFC 4231 and the example of
  the Standard Webhooks reference libraries.
- **Implementation:** Phase 2, the email channel, from §4.3, RFC 5321, RFC 5322, RFC 3207,
  RFC 4954, RFC 6409, RFC 8314, RFC 2045 and RFC 2047 (2026-11-09). It adds no crate to
  the tree. The SMTP client is written in `notify/smtp.rs` on `rustls` and
  `rustls-platform-verifier`, which reqwest already brought in. They became direct
  dependencies of the server, and `rustls` is no longer behind the `tls` feature. The
  `lettre` crate was not taken, since the channel needs only EHLO, STARTTLS, AUTH PLAIN,
  MAIL, RCPT, DATA and QUIT.
- **Rejected** (spec §13):
  - notifications through Alertmanager only;
  - a configuration file of its own;
  - inline tokens and signing keys;
  - routes as a list of rules;
  - retrying forever, and a queue kept on disk;
  - payloads in the formats of chat services;
  - channels chosen by dataset admins.

## Outcome

Phase 1 landed on 2026-10-10, and Phases 2 and 3 landed on 2026-11-09.

The module `crates/sparkles-runtime/src/notify/` holds the settings type, the delivery
queue and worker, the events, the routes and the HMAC signing. It is not behind a cargo
feature, since the model configuration it sits next to is not either. The settings
registry has a second server-wide kind, `notifications`, which resolves through the same
code as `models`, with the settings file's `server.notifications` as its declared layer
and `<dataDir>/notifications.json` as its runtime layer. The routes of C19 §11.3 serve
it, `server.locked` accepts its fields, `GET /$/settings` lists it under `serverKinds`,
and SIGHUP reads its runtime layer again. The memory kind has the `review` member of
§5.4. `GET /$/notifications`, `POST /$/notifications/test/{channel}`,
`sparkles notify status` and `sparkles notify test CHANNEL` work as written, and so do
the metrics and the audit event of §7.

The tests in `crates/sparkles-http/tests/runtime_tests/notify.rs` run a local HTTP receiver and
cover A1 to A10. They verify the Standard Webhooks signature of a test send, check an
ntfy publish with its bearer token, retry two `503` answers with waits of 0.05 and 0.1
seconds, try a `400` once, and refuse a loopback channel without contacting it. They
age a consolidation branch by passing the evaluation time, see one notification, three
held back within the day, a second one a day later, the condition cleared when the
branch is gone, and a new notification for a new branch. They also cover a backup
failure that repeats and clears, the locks of a declared channel, an inline token that
is refused without being quoted, and the route and backoff rules. `sign.rs` checks the
HMAC against RFC 4231 and the signature against the example of the Standard Webhooks
reference libraries.

These points differ from the design or settle what it left open.

- `models.budget.exceeded` is part of Phase 1. The check reads the counts that
  `GET /$/models` reports, so the model code did not change.
- An open review branch is recognized by the prefixes the memory inbox uses. The
  notifier keeps its own copy of that rule instead of calling into the MCP module,
  which is behind the `mcp` feature. Its age is the time the branch was created.
- The backup operations that run in the background raise an event when they fail
  (item 46). A policy run that ends `failed` or `partial` sends `backup.failed` as
  before, and so does a run that ends `ok` with a failed retention, whose
  `retentionError` says why and which does not clear the policy's condition. A policy
  run that stops on an error before it records a result, and a scheduled run that
  cannot start for a reason other than a full task queue or a run still running, send
  `backup.failed` with `stage` `run` or `start` under the same key as the policy's
  runs. A backup started by hand that fails sends `backup.failed` with
  `trigger: "manual"`, keyed by repository and dataset, and any later successful
  backup of that dataset into that repository, by hand or by a policy, clears it. A
  verification that fails or finds a backup with the status `error` sends
  `backup.verify.failed`, keyed by repository. Each damaged backup and each failed
  verification is also kept as a silent condition with its level in the key, and the
  repository's condition clears when the last of them does. A damaged backup, and a
  backup that a failed selected verification asked for, clears when a verification at
  the same or a higher level finds it ok or when a whole verification no longer lists
  it, whatever the level. A failed whole verification clears only when a whole one
  succeeds at the same level, or at `data` for `restore`, which a whole verification
  over HTTP does not offer. The update of these conditions is one step under the
  notifier's lock, so two verifications cannot interleave between the check and the
  clearing, and it saves the conditions file once. A verification that finds only orphan blobs is not a failure. A GC
  that fails, and a GC after retention that a policy cannot start, send
  `backup.gc.failed`, keyed by repository and cleared by a GC that deletes and
  succeeds, since a dry run takes no exclusive lock and does not sweep. `backup.overdue` fires
  for an enabled policy that has missed two scheduled instants since its last success,
  or since it was enabled when it has none, while no run of it is going on, which reads "twice its schedule's interval" as two
  scheduled instants so that a weekday schedule is not overdue over a weekend. It
  clears when the policy succeeds or is no longer overdue. The scheduler checks it at
  each step, at least once a minute, and clears the conditions of policies that are
  gone. A cancelled operation sends nothing. The new failure events are `critical`,
  a retention failure in an `ok` run is a `warning` like a `partial` run, and
  `backup.overdue` is a `warning`. Raising an event saves the conditions file
  synchronously, on the task thread of the operation or on the scheduler's thread.
- Some backup failures still send nothing. Requests that fail at once, such as a
  refused registration, a disk reserve that cannot be met or a full task queue, answer
  the caller instead. A failed restore sends nothing, since the person who asked for it
  sees the failure. Startup recovery runs before the notifier, and the saves of the policy state and run history, and
  a failed SIGHUP reload are only logged. The CLI's offline `sparkles backup` commands
  run outside the server and send nothing.
- `partial` is a `warning` and `failed` is `critical`.
- Secrets have no new flag. The declared source of a notification secret is
  `--model-secret`, and on NixOS `services.sparkles.models.secrets`. A dedicated
  `--secret` flag would be clearer and is left for later.
- Each channel has its own queue and delivery thread (item 46). A channel's queue
  holds its share of the 1,000 deliveries of §6.5, which is 1,000 divided by the number
  of channels and at least 50, and the delivery in flight counts against it. A
  delivery that does not fit ends `dropped`, as §6.5 says for the single queue, and
  only the channel that is full drops. A retry waits in its channel's queue, so a
  channel that times out or fails delays only its own deliveries, and raising an event
  never waits for a delivery. The kind holds at most 32 channels. A channel that is
  removed or renamed keeps its queue and thread until its waiting deliveries are done,
  and at most 64 queues exist at once, so a delivery that would need one more ends
  `dropped`. A channel's thread ends once its queue is empty and the settings no
  longer have the channel, or after 30 seconds with an empty queue otherwise. The
  delivery code reads the kind only when it passes the kind's checks, so a runtime
  layer written with more than 32 channels leaves notifications off. The
  gauges `sparkles_notifications_channel_queued{channel}` and
  `sparkles_notifications_channel_queue_capacity{channel}` show each queue, and the
  channel entries of `GET /$/notifications` gain `queued`, `inFlight` and
  `queueCapacity`. With 32 channels the shares add up to 1,600 deliveries, since the
  floor of 50 is kept. The tests hold one webhook that never answers while another
  channel receives an event raised after the hung one's within a second, and fill a
  hung channel's share of 50 while another channel still delivers.
- A test send is counted in the metrics and the channel status with the event
  `notification.test`.
- The OpenAPI description gained a shared `502` response, `BadGateway`.
- The Notifications section of Phase 3 is
  `ui/src/lib/components/NotificationsSettings.svelte`, on the server page after the
  Models section and shown to server administrators only. It lists each channel with
  its type, target, the secrets it names and whether they have a value, the routes that
  reach it, its delivery counts, its queue and its last delivery, and it has a Send test
  button whose answer or error stays on the channel's row. Forms add a channel of any
  of the three types with the members it requires and add a route, which the section
  calls the subscription of an event type to channels. Removing a channel also takes it
  out of the routes that name it, so that the write is not refused. A runtime route left
  without channels is removed, and a declared route keeps an empty list, since the
  layers do not remove a declared route. Declared routes cannot be removed from the
  section, and a channel that the settings file locks, or that a locked route names,
  cannot be removed either. No route can be added while the settings file locks the
  routes. The section lists the active conditions and the recent deliveries, newest
  first. It polls the status every 10 seconds while a delivery is queued or sending and
  backs off to once a minute while nothing is, and it polls only while the page is
  visible. The kind itself is edited with
  C19's settings panel, whose form is built from the new `NotificationsSettings` and
  `NotificationChannelSettings` schemas of the OpenAPI description. Each channel gets
  the members of its type, each route is a list of channels checked against the
  channels before a save, and a secret member shows whether its secret has a value and
  sets one write-only. A save that switches a webhook from a URL that the settings file
  declares to a URL secret, or back, sends the whole configuration with a `PUT`, since a
  merge patch that empties the declared member only drops its runtime value. A reload, or
  a write from the section's own forms, starts the panel again so that it shows the
  version the section read. A channel's type is not a field, since changing it would leave
  the members of the old type. `GET /$/server/secrets` already named the channels of
  each secret, and the Models section's API keys now list them as users. An
  OpenAPI test checks that the schemas name every member the kind and each channel type
  accept. The mock backend serves the kind, the status and test sends, and Playwright
  tests against it and against a real server add a webhook channel and a route, send
  a test and see the delivery.
- The email channel of Phase 2 is a small SMTP client in `notify/smtp.rs` on rustls,
  without a mail crate. `tls` is `starttls` or `tls`, and a plain value is refused when
  the kind is written. The port defaults to 587 or 465. A channel with `username` needs
  `password`, a secret reference, and authenticates with AUTH PLAIN only when the server
  lists it. The certificate is checked against the platform's roots through the
  verifier reqwest uses, and an internal CA has to be in the system's trust store,
  since the channel has no `caCert` of its own. Any `4xx` reply is retried and any
  `5xx` reply ends the delivery, including a `5xx` to one recipient of several. A `251`
  to RCPT, a recipient the server forwards, is accepted. A failed TLS handshake ends
  the delivery without a retry. One deadline of `timeoutSecs` bounds the whole
  attempt, since every read and write of the socket, those of the TLS handshake
  included, gets only the time left, so a server that answers a byte at a time cannot
  hold the channel. Credentials whose `AUTH PLAIN` command would pass the 512 octets of
  an SMTP command are sent after the server's empty challenge instead of as an initial
  response. A failed `AUTH` is reported as `authentication failed` with the reply code
  and never with the server's text, which could echo the token, and every other error
  has the password and the token replaced before it is cut to 200 characters. The
  client also refuses a reply line without its line end, a line that is not an SMTP
  reply line, and a multi-line reply whose lines change the code. The `To` header has
  one recipient per line, and an encoded subject one encoded word per line, so no
  line passes the limits of RFC 5322 and RFC 2047. The client refuses data that
  a server sends after its STARTTLS reply and before the handshake, which would let a
  man in the middle inject commands. The subject is the title, and the body is the
  summary, the link, the event type, severity, server, dataset, time and id, and the
  data as indented JSON. It is 7-bit when it is ASCII and quoted-printable otherwise,
  and a subject outside ASCII is encoded words in Base64. The `Message-ID` is the
  envelope's `id` at the domain of `from`. A delivery's `status` is the SMTP reply code
  250. The tests run a mail server inside the test process with STARTTLS and with
  implicit TLS on the test certificates of `tls/testdata`, check AUTH PLAIN and the
  message, retry a `451` and not a `550`, refuse a server without STARTTLS and one
  whose certificate is not trusted, refuse a loopback mail server without
  `--outbound-allow-private`, and check that the password appears in no answer.
- The NixOS module needed no new option. Its option descriptions and the user docs show
  `settings.server.notifications` with a secret from sops-nix, and no VM test was added.

- The schema of the kind carries the bounds on channels, recipients, addresses and tags
  (item 785), and its `repeatEvery` pattern takes every spelling that the server's
  duration parser takes and refuses a zero. A test compares the schema with the
  server's validation at each bound. The server alone checks four things that the schema
  does not express, so the schema never refuses a value that the server takes. They are
  the minimum of `1m`, a number too large to represent, a tag of at most 64 characters
  that is longer than 64 bytes, and the rules that join two members, such as an empty
  `to` without `watchers`.
- `backup.overdue` counts from the time a policy was enabled when it has no success
  (item 785), as §3.1 says. The time is an additive member of `policy-state.json`. A
  release that does not know it drops it, and the count then starts again.
- `repository.refresh.failed` is raised by `backup/refresh.rs` in the runtime crate (item
  785). Each refresh takes a ticket when it starts, and an outcome counts only when no
  later refresh has counted and the registry entry it read is still the current one. The
  event names the error of the last refresh, and for an
  encrypted repository only the fixed text that its status shows. The server has no
  periodic refresh, so the event depends on the refreshes that §3.1 lists.
- The threshold is the dataset settings kind `backup` of §5.4, kept in `backup.json` at
  format 1. It is a kind of its own because no existing dataset kind concerns backups.

### Roadmap follow-ups (2026-10-12)

**Email, the UI section, backup coverage and independent delivery** (item 46, Tier 5,
[ROADMAP](../ROADMAP.md)).

* **The email channel (Phase 2).** This part is built, as the Outcome above records.
* **The administration UI (Phase 3).** This part is built, as the Outcome above
  records.
* **Broader backup-failure coverage.** This part is built, as the Outcome above
  records.
* **Delivery that a slow channel cannot delay.** This part is built, as the Outcome
  above records. Each channel has its own queue and thread, and the kind holds at most
  32 channels.


### Mail to the owners of watches (item 619)

The event `entity.changed` tells the owner of a watch on an entity about the commits that
changed it, as §2's exception allows. An email channel takes `watchers: true`, and such a
channel may have an empty `to`, which the routes then cannot name. The route keys
`entity.changed` and `entity.*` are refused, so no route, `*` included, carries the event.
The watch follower hands each new match, without the owner's own commits unless the watch
has `mailOwn`, to a batch per owner and dataset, and the window of `watches.batchSecs`
closes the batch. A closed batch is queued once on each email channel with `watchers`, in
that channel's queue and share and with the kind's `delivery`, next to the envelope
deliveries of the routes. The
job holds only the owner, the dataset and the matched watch and commit references. Each
attempt reads the settings and the watches again, and it builds the envelope from what
the owner can still read, with the owner's current address in `to`. An attempt that has
nothing left to send, because notifications are off, the channel no longer carries
watches, the owner is gone, out of date or without a verified address, or nothing in the
batch is still readable, ends the delivery as `dropped`. The envelope's `data` holds the
watches with their entity, scope, branch, graph, `truncated`, up to 20 commits each and a
count of the rest. The `link` is `/ui/watches`.

The address is the `email` of a configured user, the OIDC `email` claim with
`email_verified`, the `email` of a Cloudflare Access assertion, or the header that
`[proxy] verified_email_header` names. When an ID token has no `email` and the `email`
scope was requested, the sign-in reads both claims from UserInfo. A failure of that read
does not end the sign-in and leaves the owner's address as it was. The auth
layer tells the watches each time a provider or proxy vouches for an OIDC or proxy
identity, so a group taken away on any route reaches the follower's authorization and the
next attempt at once, and the time of that vouching is checked against
`watches.identityMaxAgeDays`. The latest word takes effect from memory even when it
cannot be saved on the watches, and it stays in memory until a later vouching saves it
or the owner has no watches left. The follower keeps a watch whose branch it cannot
find while a dataset is opening, failed to open, is being deleted or renamed, has its
store swapped by a restore in place, including one that starts while it reads the
catalog, or was left closed by a rename or restore whose recovery failed. The tests in `crates/sparkles-http/tests/runtime_tests/watches.rs`
send a batch through the test mail server to the owner alone while `*` routes to the same
channel, and cover a removed watch, a user without an address, a proxy account whose
address header is missing or malformed, an identity older than the bound, groups taken
away by a request to another route, a revocation that cannot be saved, and the refused
route keys. They also cover a watch that mails its owner's own commits.
`crates/sparkles-http/src/router_tests/auth/oidc.rs` covers an address read from UserInfo,
and `idp.rs` beside it covers the address of an Access user and of a service token.

### Durable application delivery

[C26](C26-durable-jobs-and-delivery.md) specifies a separate durable outbox for
dataset applications. It reuses applicable C21 signing, outbound policy and retry
transport but commits delivery intent with the dataset update. C21's current operator
notifications retain their in-process queue and existing event scope. The planned
outbox does not retroactively provide restart durability to that queue.

### Roadmap follow-ups

#### Operations and streaming workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 467, the operations and streaming workstream. Each phase gets its own numbered item when it is ready to start.

**Further operator notification events.** Add events for failed maintenance tasks and embeddings, replication lag, quota pressure, certificate expiry and validation spikes, plus a `--secret` flag. Only three event types exist. It depends on items 46 and 74.

**CDC broker sinks.** Deliver the change feed to Kafka, NATS, Kinesis and Pub/Sub with a Debezium-style envelope and server-side consumer offsets. The change feed supports long-poll and SSE only, and item 339's outbox is about job delivery. It depends on items 52 and 339.

**External index connectors.** Push changes into Elasticsearch or OpenSearch indexes. No connector exists. It depends on item 36.
