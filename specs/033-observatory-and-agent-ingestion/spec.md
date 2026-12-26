---
id: "033-observatory-and-agent-ingestion"
title: "Machine intake: session decisions from the orchestrator and memories written by agents"
status: approved
kind: "feature"
domain: "ingest"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: in-progress
risk: medium
wave: 3
depends_on:
  - "032-capture-sources-and-webhooks"
establishes:
  - "crates/aicortex-ingest/src/sources/agent_session.rs"
  - "crates/aicortex-ingest/src/sources/decision_feed.rs"
  - "crates/aicortex-ingest/src/schema/"
  - "crates/aicortex-ingest/tests/agent_session.rs"
  - "crates/aicortex-ingest/testdata/sessions/"
  - { kind: section, file: "clients/session-events.md", anchor: "session-events" }
extends:
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/registry.rs", nature: additive }
  - { spec: "031-conversation-and-archive-imports", unit: "crates/aicortex-ingest/src/sources/mod.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/manifest.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/019-untrusted-content-boundary/spec.md" }, role: constraint }
summary: >
  The most valuable memories in a software team are the decisions made
  inside driven sessions and then forgotten when the session ends. This spec
  accepts them: a generic session-event ingestion contract that any
  orchestrator or agent runtime can post to, with statecraft-cli as its
  first producer, and a decision feed that turns sealed session decisions
  into memories. It is deliberately not Claude-specific, and it is
  deliberately a push into a documented schema rather than a reader of any
  particular tool's private files.
---

# 033: Machine intake

## 1. Purpose

The sibling orchestrator drives spec-bounded sessions and seals the
decisions they make. Those decisions are exactly the memories a team needs
next month: what was chosen, what was rejected, and why. Today they live in
one project's working directory and nothing recalls them across projects.

The design constraint is provider neutrality (002 §3). A reader that
watches one vendor's transcript directory is a Claude feature; a documented
event schema that any runtime posts to is a product.

## 2. Territory

Two adapter modules and one JSON schema inside `aicortex-ingest`.

## 3. Behavior

- **B-1 (the contract).** `session-event.schema.json` defines the posted
  event: producer id and version, session id, project, spec or task
  reference, event kind (`decision`, `correction`, `outcome`,
  `blocker`), actor (human or agent with model), timestamp, body, and
  optional links. It is versioned, additive, and validated on ingest;
  unknown producers are accepted, unknown event kinds are not.
- **B-2 (push, not scrape; amended 2026-12-23, D-6).** Producers post to
  `POST /api/v1/ingest/sessions` with the `memory.write` scope, either with
  their own OAuth client credentials or with a token the person obtained for
  the producer by device sign-in, through a native client limited to
  `memory.write`. This product reads no other tool's private files.
- **B-3 (trust).** A `decision` produced by a human in a session is an
  `Assertion` by a `Human` actor. Everything produced by an agent is an
  `Assertion` by an `Agent` actor. Nothing from this path is ever
  `Evidence` about the world; it is evidence about what a session decided,
  which is recorded as such in the memory kind (`Decision`).
- **B-4 (mapping, amended 2026-12-17, D-3).** A session decision maps to a
  `Decision` memory whose provenance names the producer, the session, the
  project, and the spec or task. Its entities are what extraction (017)
  finds in its text, as for every memory. Corrections map to
  `Correction` memories that supersede what they correct (014 B-4) when the
  prior memory is identified.
- **B-5 (cross-project recall).** Session memories are scoped to a project
  scope by default and may be captured into a shared scope, so an
  orchestrator working in one repository can recall the decision another
  repository made. This is the feature that makes the family cohere.
- **B-6 (idempotency).** Events carry a producer-unique id; a replay is a
  no-op (030 B-4).
- **B-7 (the agent is not privileged).** An agent-produced memory is
  subject to the gate, cannot be promoted by its producer, and is returned
  under the same envelope as anything else. A driven session recalling its
  own prior decisions is reading untrusted data, and the framing says so.
- **B-8 (first producer; amended 2026-12-22, D-5).** The first producer is
  statecraft-cli, posting plain session events, and the interface it uses is
  documented in `clients/`. A second producer needs no change here.

## 4. Functional requirements

- **FR-001.** Events in the committed fixture set validate and map to the
  recorded memory kinds and actors.
- **FR-002.** An event with an unknown kind is rejected with a named
  error; one from an unknown producer is accepted and recorded.
- **FR-003.** A replayed event creates no second memory.
- **FR-004.** A memory produced by this path cannot be promoted by a
  client-credentials token, asserted end to end.
- **FR-005.** A cross-scope recall returns a decision captured from another
  project when the shared scope is reachable, and nothing when it is not.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-ingest --locked --test agent_session`
  passes.
- **AC-2 (amended 2026-12-22, D-5).** A real producer posts the decisions
  of one real session and they are recallable, recorded in the spec's Status
  note with the producer's name and version.

## 6. Out of scope

Any change to the orchestrator, which is a separate repository. Reading
transcript files from a client's home directory, which this product refuses
as a design position.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** A push contract rather than a watcher.
  A watcher couples this product to one vendor's private file layout, which
  changes without notice and is unavailable for three of the four target
  clients.

- **D-2 (2026-10-10, owner decision, F-12 direction).** Statecraft
  DecisionBundles and statecraft-cli receipts are a producer of this spec's
  push contract, one-way and read-only: aicortex accepts them over
  this spec's ingest routes under `/api/v1/ingest` as untrusted evidence whose
  content digest is verified on ingest, and never writes back into
  Statecraft. A bundle's decisions map under B-3 and B-7: evidence about
  what a session decided, never authority, and never promotable by its
  producer. Agents recall them through MCP (021). The wire contract waits
  until Statecraft spec 005 is complete; until then no Statecraft-specific
  schema enters `session-event.schema.json`, and claude-observatory stays
  the first producer (B-8).

- **D-3 (2026-12-17, owner ruling on B-4).** B-4 asked that a session
  memory's entities include its project and spec. Entities attach to a
  memory only as mentions 017's extractor finds in the body text, with a
  byte span, and a session event's project and spec are usually not in its
  body. The owner chose to amend B-4 rather than extend 017's graph with
  span-free asserted entities: the project and the spec or task ride in the
  memory's provenance (the source's locator), and entities come from
  extraction as for any memory.

- **D-4 (2026-12-17, build: shapes the spec left open).** The route takes
  one event or an array of at most 100, at most 256 KiB, bounded while the
  body is read; every event and its scope is validated before any write,
  so a malformed batch writes nothing. `outcome` maps to an `Observation`
  and `blocker` to a `Task`, so no memory kind is added. A `corrects` is
  accepted only on a `correction`, and supersedes only a memory in the same
  scope that is not erased, and only when the gate admits the correction:
  a quarantined correction must not remove an active claim from recall.
  The idempotency key is the producer id and event id, recorded in the
  ingest item map (030) under the reserved source `session-events` in the
  same transaction as the memory, so a concurrent replay loses the unique
  insert and answers with the winner's id. Each event is acknowledged with
  its memory id and one of `admitted`, `merged`, `quarantined`, `refused`
  or `duplicate`, never with any of its text. An actor the producer names
  is the actor it asserts, never a promotion authority. The contract is
  claimed as the `src/schema/` directory and the producer guide by its
  top section: a whole-file claim on a JSON or Markdown file is in no
  content hash (`L-008`), and a directory under `clients/` must be a client
  with a matrix row (022). The directory holds only this contract; a
  second schema there would need its own claim.
  Text lengths count characters, as the schema's `maxLength` does; the
  identifier types' own byte ceilings are marked `x-maxUtf8Bytes`.

- **D-5 (2026-12-22, amendment, the owner's decision of 2026-12-22).** AC-2
  asks for a real producer instead of naming claude-observatory, which does
  not exist (see the Status note). statecraft-cli takes its place in B-8: it
  posts plain session events under B-1, not receipts. D-2 does not bar
  that: D-2 holds the wire contract for DecisionBundles and receipts until
  Statecraft spec 005 is complete, and it still does. This entry replaces only
  D-2's closing clause that claude-observatory stays the first producer. No
  schema, route or trust rule changes, and statecraft-cli's side needs a spec
  of its own in that repository. The implementation state is unchanged until a
  real run is recorded.
- **D-6 (2026-12-23, amendment, by the owner's delegation of 2026-12-23,
  decisions item 88).** A producer may use the person's own device sign-in,
  for writing only. A client that uses its own credentials is its own subject,
  so under B-2 as first written the person whose sessions are recorded could
  not recall them. Client credentials stay allowed. The manifest will declare
  a native client for statecraft-cli with `memory.write` and no other product
  scope, in its own change; it adds nothing to what a self-registered client
  is granted, because 021 D-14 already includes that scope. The producer can
  neither read, delete nor promote with that token. What it posts is still an
  assertion by the actor it names (B-3).
- **D-7 (2026-12-23, build, the native client of D-6).** The manifest
  declares `statecraft-cli` with `device_code`, `refresh_token` and
  `memory.write`. The lifetimes are rahi's defaults (038 B-4). A native client
  is part of the declared ceiling, so the manifest's hash moves and an existing
  deployment adopts it when it migrates (046 B-4).
- **D-8 (2026-12-26, build, defect).** B-6 makes a replay a no-op, and a
  replayed event that the gate refused staged another refusal Decision and
  another digest key each time. The first refusal now also writes an
  `ingest_item` row, in the same transaction, under a source name of its own.
  The row holds a digest of the producer's id and the event id, the reason
  code, and the id that the Decision's id carries. It holds no content, and
  not the event id, which is the producer's own text. The event is still judged
  each time, so one that passes later is admitted; only a second refusal of the
  same event for the same reason writes nothing. A scope erasure deletes the
  row with the scope's other `ingest_item` rows. No table or column is added.
- **D-9 (2026-12-26, build, test only).** A test now holds what B-1 and B-4 say
  an event leaves in its memory: the agent's model and client in the actor, and
  the task and the links in the provenance. No requirement changes.
- **D-10 (2026-12-26, build, test only).** A test now holds that the key of a
  refused event's Decision names no memory (013 B-9). An event's origin is always
  authenticated, so none is held back for its origin. No requirement changes.

## Status

- **2026-12-17, AC-1.** Built: the contract and its published schema
  (B-1), the push route under `memory.write` (B-2), the trust and kind
  mapping (B-3, B-4), the project default and reachable shared scopes
  (B-5), replay as a no-op (B-6), the gate on every event (B-7), and the
  producer guide in `clients/session-events.md` (B-8). Holding in
  `cargo test -p aicortex-ingest --locked --test agent_session` (FR-001 to
  FR-005). AC-2 needs a real producer posting one real session: the
  claude-observatory named in B-8 does not exist yet, so `implementation`
  stays `in-progress` until a real producer's run is recorded here.

## Verification

```verify:cli
cargo test -p aicortex-ingest --locked --test agent_session
```
