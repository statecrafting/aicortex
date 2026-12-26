# Session events

Producers push durable decisions, corrections, outcomes and blockers to
`POST /api/v1/ingest/sessions`. statecraft-cli is the first intended producer;
this contract accepts any valid producer identifier without registration. This
page specifies the interface, not a deployed producer integration.

Use a bearer token with `memory.write`: either the producer's own client
credentials, or a token a person obtained for it by device sign-in, limited to
that scope. With client credentials the producer is its own subject, so events
posted without a `scope` are not in the person's own memory. Client-credentials
tokens cannot promote memories even if they carry `memory.promote`. The actor in an
event is a producer assertion, not authenticated proof of the speaker's identity.
Both human and agent events enter as `Assertion`, never `Evidence` or instructions.

```sh
curl --fail-with-body "$AICORTEX_URL/api/v1/ingest/sessions" \
  -H "Authorization: Bearer $AICORTEX_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @session-event.json
```

Example `session-event.json`:

```json
{
  "producer": {"id": "statecraft-cli", "version": "1.0"},
  "event_id": "decision-37",
  "session_id": "session-12",
  "project": "example-project",
  "spec": "033",
  "kind": "decision",
  "actor": {"kind": "human", "id": "developer"},
  "timestamp": 1797500000,
  "body": "Store intake replay keys in the capture transaction."
}
```

The published [JSON Schema](../crates/aicortex-ingest/src/schema/session-event.schema.json)
is draft 2020-12, identified by `urn:aicortex:session-event:v1`. Unknown fields are
rejected. Required fields are `producer`, `event_id`, `session_id`, `project`,
`kind`, `actor`, `timestamp` and `body`. Producer requires `id` and `version`;
actor requires `kind` (`human` or `agent`) and `id`, with optional `model`.
Optional fields may be omitted or null: `spec`, `task`, `links`, `corrects`, `scope`.

| Event kind | Stored memory kind |
| --- | --- |
| `decision` | Decision |
| `correction` | Correction |
| `outcome` | Observation: a report of what happened |
| `blocker` | Task: work that needs resolution |

A request is one event object or an array of 1 to 100 events (`MAX_EVENTS`).
The entire encoded request must fit 256 KiB (`MAX_REQUEST_BYTES`), enforced before
JSON parsing, including streamed requests. Bodies are nonempty, at most 65,536
characters. Producer IDs, actor IDs and project keys fit 128 UTF-8 bytes,
the ceiling of the identifier types; producer IDs use lowercase ASCII
letters, digits, underscores, dots, colons or hyphens. Other identifiers and
model names fit 512 characters. Identifiers must be nonempty, trimmed and free
of control characters. Timestamps are integer Unix seconds from 0 through
253402300799. `links` holds at most 16 HTTP(S) URIs, each at most 2,048
characters, with a host, no credentials and no whitespace or control
characters. Links are provenance only and are never fetched. Lengths count
characters, as JSON Schema's `maxLength` does, except the 128-byte identifier
ceilings, which the schema marks `x-maxUtf8Bytes`.

## Destination and provenance (033 B-3 to B-5)

Omitting `scope` selects the caller-owned project scope keyed by `project`.
To capture a decision for recall across projects, use, for example:

```json
{"kind": "shared", "share": "team-decisions"}
```

This is the value of the event's `scope` field. Explicit scopes follow the existing
API `ScopeRef` rules: personal, project (with `project`), or shared (with `share`).
An omitted `owner` means the caller's subject. The current authorization predicate
permits only caller-owned scopes, including shared scopes; another client under
that subject can recall them from another project. Naming another owner returns
404. This interface does not introduce cross-subject sharing grants.

Provenance preserves producer ID and version, event ID, session, project, spec,
task, links and correction target. Capture has no entity-hint API, so project
and spec are recorded in provenance rather than written to an invented entity
store. Normal recall supplies the existing delimited, labelled data envelope
and instruction warning; consumers must preserve that framing.

A correction may set `corrects` to a memory UUID. A reachable, non-erased target
in the destination scope is superseded using the existing correction lifecycle.
A missing or inaccessible target leaves a standalone correction. A quarantined
correction does not supersede an active memory. Only corrections accept
`corrects`.

## Acknowledgements and retries (033 B-2, B-6, B-7)

Success returns HTTP 200 and an array in input order, even for one event:

```json
[{"id":"019b30aa-0000-7000-8000-000000000001","state":"admitted"}]
```

States are `admitted`, `merged`, `quarantined`, `refused` or `duplicate`.
A refused event has `id: null`. Acknowledgements never include body text. All captures
pass through the ordinary write gate, including its secret/redaction and
quarantine policy; this route offers no promotion operation.

Within a destination scope, `(producer.id, event_id)` identifies an event.
The replay mapping, memory change and outbox work commit in one transaction.
Concurrent retries cannot create a second memory. A duplicate returns the
original ID even if its body or producer version changed. Keep IDs stable across
retries and use a new event ID for a new assertion. Content deduplication may
return `merged` with an existing memory ID. Mapping retention follows ordinary
memory erasure; erasure removes the associated replay key. Refused events have
no stored memory. They are evaluated again on retry, so one that passes later is
admitted; a second refusal for the same reason records nothing more.

Every event and scope is validated before any event in a batch is written.
An unknown kind returns a 400 problem with code `unknown_event_kind` and writes
nothing. Other invalid contracts return 400; oversize requests return 413;
unreachable scopes return 404. Runtime failures return content-free problem
responses. Batch captures commit individually: if a later storage operation
fails, retry the batch with the same IDs to recover earlier receipts safely.
