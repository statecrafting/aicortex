---
id: "045-durable-coordination-protocol"
title: "Coordinate repository work through durable requests, replies, and reconciled evidence"
status: approved
kind: "feature"
domain: "protocol"
created: "2026-09-11"
authors: ["Bartek Kus"]
implementation: in-progress
risk: critical
wave: 4
depends_on:
  - "035-agent-coordination"
  - "042-portability-and-migration"
establishes:
  - "docs/design/01-coordination-and-local-integration.md"
  - "crates/aicortex-types/src/coordination.rs"
  - "crates/aicortex-types/src/coordination_evidence.rs"
  - "crates/aicortex-types/src/coordination_finding.rs"
  - "crates/aicortex-types/src/coordination_handback.rs"
  - "crates/aicortex-types/src/coordination_request.rs"
  - "crates/aicortex-types/tests/coordination.rs"
  - "crates/aicortex-types/tests/coordination_finding.rs"
  - "crates/aicortex-types/tests/coordination_handback.rs"
  - "crates/aicortex-store/src/coordination_attention.rs"
  - "crates/aicortex-store/src/coordination_erasure.rs"
  - "crates/aicortex-store/src/coordination_grants.rs"
  - "crates/aicortex-store/src/coordination_handback.rs"
  - "crates/aicortex-store/src/coordination_history.rs"
  - "crates/aicortex-store/src/coordination_plans.rs"
  - "crates/aicortex-store/src/coordination_read.rs"
  - "crates/aicortex-store/src/coordination_refusal.rs"
  - "crates/aicortex-store/src/coordination_repo.rs"
  - "crates/aicortex-store/src/coordination_report.rs"
  - "crates/aicortex-store/src/coordination_room.rs"
  - "crates/aicortex-store/src/coordination_tables.rs"
  - "crates/aicortex-store/src/coordination_wakeups.rs"
  - "crates/aicortex-store/src/coordination_findings.rs"
  - "crates/aicortex-store/src/coordination_fold.rs"
  - "crates/aicortex-store/src/coordination_settling.rs"
  - "crates/aicortex-store/tests/coordination.rs"
  - "crates/aicortex-store/tests/coordination_recovery.rs"
  - "crates/aicortex-store/tests/coordination_recovery/attention.rs"
  - "crates/aicortex-store/tests/coordination_recovery/findings.rs"
  - "crates/aicortex-store/tests/coordination_recovery/history.rs"
  - "crates/aicortex-store/tests/coordination_recovery/reading.rs"
  - "crates/aicortex-store/tests/coordination_recovery/refusals.rs"
  - "crates/aicortex-store/tests/coordination_recovery/settling.rs"
  - "crates/aicortex-store/tests/coordination_recovery/reports.rs"
  - "crates/aicortex-store/tests/coordination_recovery/room.rs"
  - "crates/aicortex-store/tests/coordination_erasure.rs"
  - "crates/aicortex-store/tests/coordination_support/mod.rs"
  - "crates/aicortex-api/src/coordination.rs"
  - "crates/aicortex-api/src/coordination_admin.rs"
  - "crates/aicortex-api/src/coordination_changes.rs"
  - "crates/aicortex-api/src/coordination_findings.rs"
  - "crates/aicortex-api/src/coordination_handback.rs"
  - "crates/aicortex-api/src/coordination_ingest.rs"
  - "crates/aicortex-api/src/coordination_packet.rs"
  - "crates/aicortex-api/src/coordination_read.rs"
  - "crates/aicortex-api/src/coordination_settle.rs"
  - "crates/aicortex-api/tests/coordination.rs"
  - "crates/aicortex-api/tests/coordination/handbacks.rs"
  - "crates/aicortex-api/tests/coordination/nine.rs"
  - "crates/aicortex-api/tests/coordination/packets.rs"
  - "crates/aicortex-api/tests/coordination/rebuild.rs"
  - "crates/aicortex-api/tests/coordination_packet.rs"
  - "apps/aicortex/tests/coordination_live.rs"
  - "crates/aicortex-recall/tests/coordination_lines.rs"
  - "apps/aicortex/src/coordination_service.rs"
  - "crates/aicortex-ingest/src/sources/coordination.rs"
  - "crates/aicortex-ingest/tests/coordination.rs"
  - "crates/aicortex-ingest/src/portable/coordination.rs"
  - "crates/aicortex-ingest/src/portable/import_coordination.rs"
  - "crates/aicortex-ingest/tests/coordination_portable.rs"
  - "crates/aicortex-ingest/tests/coordination_portable/importing.rs"
  - "specs/045-durable-coordination-protocol/fixtures/"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/notifications.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/common/mod.rs", nature: additive }
  - { spec: "043-packaging-and-operations", unit: "crates/aicortex-store/src/operator_reads.rs", nature: additive }
  - { spec: "043-packaging-and-operations", unit: "apps/aicortex/tests/operator.rs", nature: additive }
  - { spec: "043-packaging-and-operations", unit: "docs/operations.md", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/common/mod.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/src/decision_ref.rs", nature: additive }
  - { spec: "019-untrusted-content-boundary", unit: "crates/aicortex-recall/src/envelope.rs", nature: additive }
  - { spec: "019-untrusted-content-boundary", unit: "crates/aicortex-recall/src/lib.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/lib.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/scopes.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/events.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/error.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/lib.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/registry.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/export.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/import.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/format.md", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/import_route.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/mod.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/read.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/route.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/tests/portable.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/002-memory-thesis/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/013-write-gate-and-redaction/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/019-untrusted-content-boundary/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/024-decision-and-audit-references/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/033-observatory-and-agent-ingestion/spec.md" }, role: context }
summary: >
  Generalize repository handoff packets and handbacks into a durable,
  scoped coordination protocol. Requests, acknowledgment, replies,
  evidence observations, explicit resolutions and corrections retain
  their identity and revision. Inbox and outbox are projections, not
  another broker or hash chain. The same hiqlite store holds records,
  recipient state and consumer cursors transactionally; chassis events
  only wake consumers. Statecraft-cli supplies local session and Git/provider
  observations and keeps execution authority. A recalled request cannot
  authorize an action, a session report cannot approve its own specification,
  and an interrupted or disconnected consumer can reconcile what it missed.
---

# 045: Durable coordination

## 1. Purpose

The September 11 Statecraft-family work used nine repository packets,
separate working sessions, returned handbacks, a central reconciliation and
revised packets. It worked, but filenames carried revision identity,
copying carried delivery, prose mixed proposals with observed facts, and
PR status could change before the handback was read. The process needed
repeated source checks and could not answer which recipient had accepted
which version, what remained unanswered, or which decision unblocked work.

Existing specs provide the pieces but not this protocol: 033 admits four
kinds of session memory; 035 has leases and short-lived working notes; 030
resumes imports; 020 streams progress. A durable unanswered contract request
must outlive 035's one-day maximum TTL without becoming an instruction a
model may obey. This feature adds structured coordination records, separate
from both working notes and semantic memory, within the same application
store. Human-readable packets are a portable view of those records.

This is a proposed implementation work order, not an implemented record.
Approval would authorize the territory above, not sibling CLI/provider work
or any product's thesis adoption. No frozen constitutional principle is
changed. The sequencing implications are explicit in section 7.

On 2026-09-12 the maintainer adopted revision 4's aicortex decisions AI-01
to AI-08, which settle most of this draft's open design questions and amend
010, 013, 020, 035, 002, and 001 to match (section 7). Adopting those
decisions did not approve this spec: it stays `draft` until a human flips it.
(Approved since: D-18.)

## 2. Territory

The frontmatter lists new modules and the existing seams they extend.
Types contain no I/O. The store owns the pure transition reducer, transactions,
record repository and cursors. The API exposes scoped reads and submissions.
Intake validates portable/provider-observation submissions. Erasure and
portable export include the new records. No new crate, server, store,
credential, hash chain or general-purpose task runner is introduced.

Statecraft-cli owns agent execution, its existing journal and action broker,
provider credentials/adapters and the local UI. It is an external producer
and consumer. This spec does not modify that repository. The coordination
HTTP surface is sufficient for the first CLI consumer; the seven MCP tools
of 021 remain unchanged. Model-facing packet content follows 019.

## 3. Behavior

### B-1. Five concepts remain distinct

- A **request** asks a named recipient to supply work, information or a
  decision. It has acceptance criteria but supplies no execution authority.
- An **event** records a submitted occurrence about a request or external
  subject. It is attributable data, not a command to run its text.
- An **observation** names evidence seen at a source revision and time. Its
  authenticity, subject binding and verification limits remain explicit.
- An **authorization** is a separately checked grant held by the executor or
  effect broker. Copying, recalling or acknowledging it is not issuance.
- A **view** is a reproducible projection of scoped records: inbox, outbox,
  open decisions, blockers, evidence changes or the packet for one repo.

Only an authenticated, authorized API operation can change coordination
state. Its structured fields are checked independently of any attached
natural-language body. The body is never parsed as an authority grant.

### B-2. Envelope and identity

The boundary uses a CloudEvents 1.0 JSON structured envelope, pinned to the
1.0.2 specification, with `specversion: "1.0"`. Required `source`, `id`,
`type` and versioned `dataschema` identify the occurrence and payload.
This is a transport convention, not a trust mechanism. Routing recipients
live in the coordination payload, not in CloudEvents' meaning of `subject`.

The version-1 payload has: scope ID; conversation/case ID; request ID and
request revision when applicable; event kind; producer identity/version;
authenticated actor reference; run/session instance ID when applicable;
recipient scope/repository/role references; correlation and causation
references; expected request version for state-changing operations;
optional explicit supersedes references; evidence references; and an
optional body object reference. The server binds scope and principal from
its authenticated context and refuses contradictions in submitted fields.
`observedAt` and optional source `occurredAt` are distinct from server
`recordedAt`. Times do not resolve authority conflicts.

The closed v1 kind set is `request-created`, `request-revised`,
`delivery-acknowledged`, `delivery-declined`, `work-accepted`, `work-blocked`,
`work-reported`, `request-resolved`, `request-cancelled`, `executor-stopped`,
`source-observed`, `observation-corrected`, and `content-erased`. The envelope
type is `aicortex.coordination.<kind>.v1` and must agree with the payload.
The proposed schema identifier is `urn:aicortex:coordination:1`; it is a
versioned identifier, not a claimed published endpoint. State-derived events
such as `request-resolved` are emitted only after the corresponding checked
transition. Importing an occurrence with that name records historical data
and cannot invoke the transition. Transport-delivery attempts and reading
cursors are operational rows, not repeated work-state events.

Producer names and a client/model/session ID are attribution, not a new
identity. The authenticated rauthy subject and client remain the authority
boundary. Unknown producer software may submit under valid permission;
an unknown scope or self-asserted human actor cannot acquire permission.

Event identity is `(scope, authenticated source binding, source, id)`.
A duplicate with identical original payload bytes returns its original
receipt. The same identity with different bytes is `identity-conflict`,
never an overwrite. Unknown core payload fields, kinds and schema versions
are rejected with named errors. CloudEvents extension attributes are kept
separate from the closed application schema and cannot affect authority.

Original admitted payloads are retained as bytes, with an explicit digest
algorithm and byte digest; foreign evidence is never reserialized to check
its original digest. Source authentication material and credentials are
excluded from storage. Secret-bearing input is refused under 013, not
stored to preserve a hash. Bodies are separately erasable (B-11).
Retained original bytes are an opaque object used only for digest checks
and portable export. Every API body, packet, inbox view, and model-facing
rendering uses the 013 B-8 normalized body inside 019's envelope, so
bidirectional and zero-width controls never reach a rendered view; an
export labels which of the two it carries (D-8).

### B-3. Requests, recipients and revisions

A request records owner, intended recipient roles/repositories, subject
and baseline revision, requested result, acceptance criteria, priority,
optional deadline, dependencies on exact request revisions and evidence
needed. Recipient roles resolve through an explicit scope membership map;
a repository path or a mention in text grants no access. That map is the
explicit grant table 012 B-9 requires any sharing to add (D-11). A case and
its requests live in one coordination scope, whose owner grants principals
(a `sub`, optionally narrowed to one client) roles in it: owner, recipient,
or resolver. Delivery is same-scope only. A recipient outside the scope
receives at most a reference it cannot resolve (C13), and a delegated
resolver is an explicit grant row, never inferred from text (C06). Whether
033 B-5's shared scopes reuse this table is deferred.

Its work state is one of `open`, `accepted`, `blocked`, `reported`,
`resolved`, `cancelled`, `superseded`. Delivery is a separate per-recipient
state: `pending`, `delivered`, `acknowledged`, `declined`. Storage acceptance,
transport delivery, reading and accepting work are distinct acknowledgments.

| Operation | Precondition | Result |
|---|---|---|
| submit request | authorized sender, valid recipients | open revision with pending recipients |
| acknowledge | exact delivered revision and recipient | recipient acknowledged; work not started |
| accept | eligible recipient, current revision/version | accepted; executor still needs its own grant |
| block / report | assigned recipient and current version | blocked or reported, with reasons/evidence |
| resolve | designated resolver, current revision/version, acceptance disposition | resolved or a named refusal |
| cancel | owner/delegated cancellation authority, current version | cancelled; cancellation event queued |
| revise | owner, current version | new revision; old superseded; affected acknowledgments reset |

`reported` is a recipient claim of completion; it is not `resolved`.
Resolution records accepted criteria, unresolved exceptions and the
resolver. Imported text saying "approved" changes none of these states.
Each affected recipient must acknowledge a revision whose obligations
changed. A late reply to an old revision remains visible but cannot resolve
the current one. Reopening a terminal request creates an explicit successor,
not an invisible state rewrite. A scope migration does not auto-transfer
membership or approvals.

Dependencies are typed blockers, not natural-language guesses. Resolution
of one exact dependency may make a request eligible for attention, never
authorize execution. Cycles and references to unknown dependencies are
visible, with cycles refused on a state-changing dependency update.

### B-4. Atomic storage and recoverable delivery

Store admitted event metadata, original payload/body references, the
request transition, per-recipient delivery work and the chassis notification
outbox entry in one rahi transaction. Either all are committed or none are.
Refusals cannot advance an ingestion cursor. Durable indexes cover scope,
request revision, recipient/state and per-scope sequence.

Rahi's `Outbox::stage` and `drain` publish key-only notifications, then delete
the published outbox rows. They do not carry consumer acknowledgments.
Coordination records, per-recipient delivery rows and cursors therefore
remain application tables in the same hiqlite group. No correctness
property relies on receiving every notification. A disconnected consumer
polls the durable ordered records using a scope/filter-bound cursor.

A consumer acknowledgment includes the last successfully applied position;
it cannot advance beyond delivery or past an unapplied required record.
Consumers use stable effect/request IDs and idempotent application. Crashes
before acknowledgment cause redelivery. Stale or expired cursors return an
explicit reset/snapshot requirement and a retention watermark, never an
empty "caught up" result. Snapshot plus position is read consistently.
Unauthorized scopes leak neither entries nor counts/cursor positions.

Retries use bounded exponential backoff and jitter with an attempt ceiling.
Dead deliveries remain visible and can be requeued by an authorized operator.
A maximum age never silently converts an unanswered request into success.
Queue limits, payload limits and per-scope quotas apply before admission.
Per-scope ordering describes accepted records, not global real-world time.

### B-5. Single authority, fencing and cancellation

One configured coordination authority owns transitions for a workspace.
Mutations use a compare-and-set of request version and the relevant current
claim/fencing token where a claim protects the operation. Losing a race
returns conflict with a readable current revision, not a last-write-wins
merge. Two agents sharing an OAuth client remain distinct run instances
for attribution, but receive no permissions from that distinction alone.

Aicortex's work claim protects coordination writes only. It is 035's
application claim row with its own per-key token, as amended by 035 D-2,
and never rahi's lease fence token (D-7). The first slice's transitions
need no claim at all: one authority and the compare-and-set on request
version protect them. It does not fence GitHub or an arbitrary process. The CLI executor/action broker must check
its own current grant and cancellation/lease status at the actual effect.
A cancellation request is not confirmation that execution has stopped.
That confirmation is a separate executor outcome.

Offline clients may durably queue reports in the CLI's existing local
journal/export path. They cannot claim global work or resolve a shared
request while disconnected from its authority. Replay after reconnect must
pass current authorization and revision checks. Two local aicortex cells do
not provide globally exclusive claims merely because their records sync.
Authority migration requires quiescence, a transferred cursor/snapshot and
new lease epoch; old tokens are invalid. Active-active authority is outside
this spec.

### B-6. Git and provider observations

The first integration consumes explicit, scoped observations supplied by
statecraft-cli, using a documented protocol rather than reading private
client transcripts. The existing four-kind session path of 033 stays
compatible. Coordination kinds use the new versioned endpoint rather than
silently widening its closed enum or changing 030's update semantics.

Git evidence names canonical repository identity, object algorithm, full
commit and tree IDs, path and blob ID where relevant, and observed branch
state. Uncommitted evidence names the checkout/run and is labelled mutable;
a branch name or local absolute path alone is not portable subject identity.

Provider evidence names provider host, immutable repository/resource IDs,
object kind, current resource revision or response digest, relevant PR head
and base, check-run/review identity, fetch time and authorization scope.
URLs are locators, not primary identities. An edited comment is a new
observation revision; it does not overwrite an old occurrence. Forks and
repositories with the same display name remain distinct. Token-bearing
URLs are rejected or sanitized before the producer constructs the record.

Webhooks are change hints with deduplication and transport verification,
followed by permitted authoritative fetch/reconciliation where supported.
They are not ordered truth. Polling reconciles missed notifications and
also supports a local machine without an inbound listener. ETags/cursors
and overlapping time windows may optimize reads, but cannot create a gap
at a pagination boundary. Exact provider support belongs to the CLI adapter
contract, not an assumed property of every provider.

A provider 403/404 or lost permission means inaccessible/unknown unless an
explicit deletion observation establishes deletion. PR merged, spec
approved, implementation complete, released, deployed and independently
verified remain separate propositions. A check result is bound to its
actual tested head; a changed head invalidates its use for a later head.

No inbound text, issue, PR comment or webhook causes an outbound comment,
merge, approval or agent launch. Outbound effects remain the CLI/Statecraft
broker's authorized operations. Echoed provider events retain causation and
external IDs so a broker action is not reissued from its own notification.
For ambiguous remote outcomes, reconcile before retrying; do not promise
exactly-once remote effects when the provider supplies no such primitive.

### B-7. Reconciliation is proposition-specific

A handback separates assertions, proposed decisions, requested contracts,
evidence references and unresolved issues. Each proposition names subject,
revision, observer, observation time and evidence coverage. The reconciler
compares like propositions, not documents as a whole. A newer report does
not erase an older report about a different commit.

Example: a session says a PR is open at time A; a provider fetch shows it
merged at time B. The current PR-state projection changes, retaining A as
historical. It does not mark the draft spec approved or its feature built.
Two contradictory reports about the same subject/revision remain conflict
until evidence or an authorized resolution explains the discrepancy.

Evidence assessment follows the family contract G-05 and G-06 (D-14). Four
dimensions are recorded separately, each with its own closed outcome set:
`integrity` (`pass`, `fail`, `unknown`), `signature` (`pass`, `fail`,
`unsigned`, `unknown`), `issuerTrust` (`pass`, `fail`, `unknown`), and
`subjectBinding` (`pass`, `fail`, `unknown`, `not-applicable`). `unsigned`
belongs to `signature` only, `not-applicable` only to a subjectless record
type, and a missing expected subject is `unknown`. `admission` (`admit`,
`refuse`, with reason codes) is a separate result, and incomplete required
evidence refuses admission with a reason. Trust comes from roots supplied
independently of the evidence: an absent key is `unknown`, a positively
revoked or excluded key is `fail`, and `issuerTrust` passes only after a
passing `signature` against an eligible root. A signed observation cannot
upgrade the evidence it observed, and an unperformed check is `unknown`.

Each assessment keeps the verifier's raw value beside the normalized one,
with the verifier's identity and version, the root-set identity, coverage
and stop reasons. A raw value with no mapping normalizes to `unknown` and
stays recorded as it was emitted. A verifier reference names the subject
repository with full commit and tree, the verb and its output schema
version, the check time, and a digest of the verifier's emitted bytes.
`spec-spine verify` maps from `report.outcome`, never from the exit code,
because `not-declared` exits 0: `passed` is `pass`, `failed` is `fail`, and
`not-declared` is `unknown`. CLI 132 freezes the concrete schema version
and serialization; this spec follows it rather than defining its own. This
is an adapter mapping, not a new signature implementation here. Aicortex
references independent verifier results and applies memory trust rules; it
does not reimplement spec-spine, the CLI bundle verifier or Rahi's chain
verification.

### B-8. Query views and bounded attention

Expose inbox, outbox, request detail/history and changes-since-cursor as
scoped indexed API reads under `/api/v1/coordination`. Separate read/write
permissions are mapped from rauthy-issued scopes; `memory.write` alone does
not grant coordination resolution or outbound effects. The implementation
must document route DTOs and action-specific role checks before coding.

The minimum route contract is `POST /ingest` (attributed external occurrences,
including historical reports), `POST /requests` (checked creation),
`POST /requests/{id}/transitions` (checked action with expected revision and
version), `GET /inbox`, `GET /outbox`, `GET /requests/{id}`, and
`GET /changes`, relative to that prefix. Ingest returns an event receipt
and mapped disposition, never a claim that work or an external effect ran.
An external occurrence may feed reconciliation but cannot call the transition
route internally with stronger privilege. The scope permissions are
`coordination.read` and `coordination.write`, as 020 B-3 now lists them
(020 D-2, D-12 here); owner, recipient, and resolver grants apply in
addition to token scope. Resolving or cancelling a request whose acceptance
names a human decision requires an interactive principal, whose token also
carries `coordination.admin` (amended 2026-12-29, D-34). A
client-credentials principal resolves only a request its owner marked
machine-resolvable at creation.

Under 042 B-9 a scope export needs `memory.read`. The coordination section
is included only when the caller also holds `coordination.read`, and it
never carries credentials, cursors, live claims, grants, or erased bodies.
Importing coordination history needs `coordination.write` and produces
`Import`-actor historical records only; an imported open request becomes
actionable only when a current owner creates it again (D-10).

Inbox groups actionable requests, changed evidence, unanswered decisions
and conflicts. Outbox shows each recipient's delivery/acknowledgment, work
state, retry status and age. Filters include repo, role, request revision,
blocking status, due state and producer. Attention is driven by explicit
subscriptions/assignments, not broadcast to every agent. Status heartbeats
may be coalesced; requests, corrections, cancellations and resolutions may
not be dropped. Notifications contain IDs and state, not private bodies.

Semantic recall may supply labelled related context. Ranking cannot hide a
required assigned request, acknowledge it, close it or decide precedence.
Consumers render deterministic action/status lists before optional recalled
context. A digest lists omitted/truncated items and its source watermark.

### B-9. Packets remain portable, versioned views

A rendered packet names case/request/revision, source scope, target repo and
role, baseline commit/tree, purpose, acceptance, dependencies, evidence,
unknowns, authorization references (if any), generated-at time and source
watermark. It explicitly labels historical quoted instructions as data.
A handback references the exact packet revision and distinguishes what was
inspected, changed, executed, skipped, reported and independently verified.

Manual Markdown handoffs remain supported without aicortex. Importing one
requires explicit source binding and preview, never ambient discovery of
all documents on a machine. A packet's text claiming human approval remains
an assertion until the approving authority is separately verified.
Git publication is selective and explicit: reviewed decisions/contracts may
be committed, but live inbox state, credentials, raw transcripts and private
provider content are not committed by default. A content change creates a
new exported revision. Generated views identify themselves as generated;
reviewed authored corpus records remain Markdown under spec-spine governance.

### B-10. Semantic memory remains a separate projection

Durable requests outlive short working-note TTLs, but their routing and
state are not embedded or curated by default. An explicit capture can turn
a resolved decision or lesson into a memory under 011/013/014/033. It retains
provenance and the original assertion grade. A summary never inherits a
human authorization merely because it quotes one. Instruction-grade promotion
still requires 023's human decision; coordination has no alternate promotion
path. A promoted memory is not an executor permit by itself.

### B-11. Retention, erasure and access revocation

Store message bodies and imported content as erasable objects in the same
store. Immutable occurrence identity does not mean immortal payload.
Erasure removes authorized body copies, derivatives, search material and
pending delivery payloads; tombstones retain only the minimal opaque IDs,
transition metadata and required decision references. Content hashes of
erased bodies are not kept by default because low-entropy content can be
guessed from a hash. Pending consumers receive a tombstone/reset rather
than the erased body. Reimport cannot resurrect an erased source item
without an explicit authorized restoration operation and new provenance.

Capture minimal duplicate-suppression identity under a documented retention
policy; where erasure removes it too, report that replay deduplication is
no longer assured and require a fresh import decision. No body, raw payload,
credential or unkeyed digest enters Rahi's immutable decision chain. A
refusal or quarantine of coordination input carries 013 B-9's keyed digest,
as amended by 013 D-2, whose per-Decision key lives in the application
store and is destroyed with the body or scope it covers (D-9). Erasure of
these records is not claimed until key destruction, backups, and replay
are tested (013 FR-008).
Source-access revocation suspends new delivery and invalidates cached views;
retained data follows the configured authorization/retention policy, not
an assumption of perpetual provider access. Export 042 gains a separately
versioned coordination section, never live credentials, grants, cursors or
claims. Import does not restore permissions, membership, resolved authority
or active work claims from an untrusted archive. It creates
provenance-labelled historical records pending reauthorization.

### B-12. Local product integration

The supported composition proposal is one Rahi-based aicortex instance per
configured local installation/workspace authority, shared by CLI and agent
clients over the existing authenticated HTTP surface. CLI can manage its
lifecycle and show its UI, but is not reimplemented inside it. No per-client
stdio server or auth-bypassing embedded database is added. Pure typed client
libraries do not instantiate another store.

Local means no mandatory Statecraft-hosted account or remote memory service.
It does not mean skipping Rauthy or inventing a static local token. Local
identity provisioning, renewal, Rahi distribution and supported OS packaging
must be proven before this composition is called installable. Aicortex being
unavailable must not erase CLI execution evidence or prevent existing local
operations unrelated to shared claims. The CLI reports coordination pending
or offline and replays through its existing durable journal seam.

The CLI side of the integration is adopted as a design and deferred as work
(D-15). A separate least-privilege process publishes from the CLI journal or
export, never from inside the daemon's full environment. Queued submissions
are a journal record kind carrying the envelope `id`, not a second chain. A
documented observation adapter comes before any reliance on the ship stage's
`gh` read seam. Coordination entries feed CLI 123's handoff capsule as
enveloped data rather than a second resume format, and CLI 131's report
shows reported against verified. CLI handbacks are admitted as `Assertion`
with `signature: unsigned`; signing does not block coordination. None of
this is implemented until the CLI's safety and local slice exists.

## 4. Functional requirements

The following fixture IDs are acceptance obligations, not claims about
existing code. The Markdown matrix in `fixtures/scenarios.md` defines the
smallest representative histories; implementations add machine fixtures
under their owned test modules without silently changing expected outcomes.

- **FR-001.** C01/C02: duplicate deliveries and identity conflicts preserve
  one original event; modified bytes never overwrite it.
- **FR-002.** C03/C04: crash boundaries preserve atomic transition/delivery
  and replay; cursor loss returns a scoped reset, not false success.
- **FR-003.** C05/C06: late replies cannot resolve a revised request; two
  competing resolvers yield one accepted CAS and one conflict.
- **FR-004.** C07/C08: producer-authenticated claims and quoted approvals
  cannot promote memory, launch a session or authorize a provider mutation.
- **FR-005.** C09/C10: stale PR observations and head changes change only
  the propositions they establish; missing access produces unknown.
- **FR-006.** C11/C12: offline handbacks reconcile without acquiring shared
  authority; cancellation requires an executor acknowledgment to mean stopped.
- **FR-007.** C13/C14: cross-scope reads/writes and forged actor mappings
  fail without leaking counts; erasure removes pending/derived content.
- **FR-008.** C15/C16: cyclic blockers fail explicitly; high-volume heartbeats
  cannot starve control records and overflow remains observable.
- **FR-009.** C17/C18: webhook/poll duplicates and self-echoes create no
  repeated broker action; ambiguous remote outcomes remain unresolved.
- **FR-010.** C19/C20: portable round-trip preserves permitted original
  bytes and provenance; import cannot restore live claims or authority.
- **FR-011.** C21/C22: two runs under one OAuth client are attributable
  separately; transport success, acknowledgment, acceptance and resolution
  are separately rendered and queried.
- **FR-012.** A deterministic nine-repository fixture renders one packet
  per recipient, incorporates a later site update, and produces only changed
  or unanswered work on the second dispatch. No duplicate source entry and
  no historical approval may alter the current authority state.
- **FR-013.** C23 to C28: rendered views carry only normalized text; a
  renewal or a refused competitor leaves a claim token valid and a takeover
  invalidates it; a refused body cannot be confirmed from the chain once
  its key is destroyed; the export's coordination section needs
  `coordination.read`; a client-credentials principal cannot resolve a
  human-decision request; and a consumer that acknowledged ahead of applying
  is served its records again.

## 5. Acceptance criteria

- **AC-1.** The named type/store/API/intake tests below execute and pass.
  Missing crates, filtered-out tests or skipped suites are not success.
- **AC-2.** A temporary single-node Rahi instance with authenticated fixture
  subjects demonstrates request, acknowledgment, report and resolution across
  two clients, a restart and a disconnected consumer. Retain exact binaries,
  fixtures and results. A stubbed identity result is labelled as such.
- **AC-3.** One statecraft-cli producer publishes a local handback and a
  Git/provider observation through the documented endpoint; its UI distinguishes
  reported from verified and refuses action without a grant. This is a sibling
  integration prerequisite, not permission to edit that repo here, and it
  cannot run before the CLI's safety and local slice exists (D-15).
- **AC-4.** Rebuilding projections from retained events and a versioned
  checkpoint yields identical visible states at the same watermark. An expired
  retention window is explicitly reported; erased content never reappears.
- **AC-5.** The scope-bound queries use bounded pagination and indexes;
  two-scope, duplicate, out-of-order, crash, stale-fence and erasure fixtures
  run. Embedding/model availability is not a prerequisite for inbox correctness.

## 6. Out of scope

A general message broker, event-sourcing every application concern, active-active
leases, full workflow execution, hosted billing, a new identity service,
provider credential storage in aicortex, GitHub comments or PR mutation,
reading vendor-private session files, redefining the seven MCP tools,
and changing existing memory trust classes. No hqgit dependency is needed.
No production deployment, draft approval or external posting is authorized
by authoring this specification.

## 7. Resolved decisions

The September 11 analysis and the September 12 reconciliation proposed P-1
to P-16, with alternatives and evidence in
`docs/design/01-coordination-and-local-integration.md` (§8, §11). On
2026-09-12 the maintainer adopted revision 4's aicortex decisions AI-01 to
AI-08 (grand-refactor `07-revision-4-decision-package.md` §3, aicortex
table). Each adopted proposal is recorded below as the decision with the
same number, so a `P-n` citation in the design record names the `D-n` here.
P-2 and P-3 are not among the adopted decisions and stay proposals. The
maintainer adopted these decisions; the agent authored the text, and these
entries record that authority rather than assuming it. None of them
approves this spec, which stays `draft`. (Approved since: D-18.)

- **D-1 (2026-09-12, AI-01; was P-1).** Durable structured coordination
  lives in the existing application store, with inbox and outbox as
  projections and chassis notifications as wakeups. Mailbox folders are not
  the primary runtime authority, and the first slice adds no external
  broker. D-5 states the transaction and notification mechanics.
- **P-2 (open).** CLI-managed local Rahi cell, not an embedded
  unauthenticated database. If a true library-only embedding is required,
  amend the frozen chassis and identity principles explicitly before
  designing that different product.
- **P-3 (open).** Keep execution and effect authority in CLI/Statecraft.
  Aicortex is authoritative for its own coordination state, never for
  Git/provider facts it has not verified or for an executor's permission.
- **D-4 (2026-09-12, AI-07; was P-4).** This spec stays in wave 4 at its
  current ordinal, after its declared prerequisites. D-16 records the
  sequencing choice.
- **D-5 (2026-09-12, AI-01; was P-5).** Coordination uses durable
  application transactions with outbox wakeup hints. Rahi at `444bcf8`
  supports B-4's single transaction: `Outbox::stage` appends to the
  caller's `TxnBuilder` with a key-only envelope (kind, tenant, name,
  revision), and `Outbox::drain` notifies and then deletes, at least once,
  with no consumer acknowledgment. Durable application work is staged in
  the same transaction, and no correctness property depends on receiving a
  notification. Chassis changes belong in Rahi.
- **D-6 (2026-09-12, AI-01; was P-6).** 010 now pins all nine rahi crates,
  `rahi-cli` included, and keeps its published-crate policy (010 B-2, D-2),
  matching rahi's RH-05. 010 may be prepared before the release; its
  bootstrap acceptance waits for the published nine-crate release. A Git
  revision useful for a spike does not satisfy 010 D-1, and there is no
  Git dependency waiver.
- **D-7 (2026-09-12, AI-02; was P-7).** Renewable claims are application
  rows with key, holder, expiry and their own per-key token, which
  increases on takeover and never on renewal, checked inside the guarded
  transaction (035 B-2 to B-4, D-2). Rahi's ten-second lease serializes
  claim changes only. Its fence token cannot serve as a claim token: every
  acquisition mints a new one, including a refused competitor's, which
  would supersede the rightful holder. 035's HTTP contract (requested
  duration, `PATCH` renewal, `DELETE` release, 409 naming the holder)
  stands.
- **D-8 (2026-09-12, AI-03; was P-8).** Admitted original payload bytes
  are kept as an opaque object for digest checks and portable export only.
  Every rendered view uses the 013 B-8 normalized body inside 019's
  envelope, and export labels both (B-2).
- **D-9 (2026-09-12, AI-03; was P-9).** Refusal and quarantine Decisions
  carry a keyed digest whose per-Decision key lives in the application
  store and is destroyed by the erasure that covers it, for memories and
  coordination alike (013 B-9, D-2). A shared permanent key would defeat
  per-object erasure. Key destruction, backups and replay are tested before
  erasure of these records is asserted (013 FR-008, B-11 here).
- **D-10 (2026-09-12, AI-04; was P-10).** The export's coordination section
  requires `coordination.read` in addition to 042 B-9's `memory.read`, and
  never includes credentials, cursors, live claims, grants or erased
  bodies. Importing coordination history requires `coordination.write` and
  produces `Import`-actor historical records only (B-8, B-11).
- **D-11 (2026-09-12, AI-04; was P-11).** The coordination scope's
  membership map is the explicit grant table 012 B-9 requires. Delivery is
  same-scope only; a recipient outside the scope receives a reference it
  cannot resolve (C13). Reuse of the table by 033 B-5's shared scopes is
  deferred (B-3).
- **D-12 (2026-09-12, AI-04; was P-12).** `coordination.read` and
  `coordination.write` are separate OAuth scopes (020 B-3, D-2), not
  `memory.write`. Resolvers are explicit grants. Resolving or cancelling a
  request whose acceptance names a human decision requires an interactive
  principal; a client-credentials principal resolves only requests their
  owner marked machine-resolvable at creation (B-8).
- **D-13 (2026-09-12, AI-05; was P-13).** The three missing ownership edges
  are declared: 020's `events.rs` for wakeups on `GET /events`, 020's
  `error.rs` for named errors with stable RFC 9457 types, and 030's
  `registry.rs` for registering the intake. The gate does not detect a
  missing, mistyped or misattributed `extends` unit while the code is
  absent (design record §11.5, N3 and N4), so review has to.
- **D-14 (2026-09-12, AI-05; was P-14).** Evidence assessment uses the
  family contract G-05 and G-06 with each verifier's raw value preserved
  beside the normalized one (B-7). An unmapped raw value is `unknown`.
  `spec-spine verify` maps from `report.outcome`, never the exit code. The
  earlier open question (CLI 132's `subject` and `issuer`, hqgit's
  signature validity, Statecraft 015's `incomplete`) is closed by G-05's
  dimensions and its separate `admission` result.
- **D-15 (2026-09-12, AI-06; was P-15).** The CLI integration design is
  adopted: a least-privilege publisher, a journal record kind rather than a
  second chain, a documented observation adapter, CLI 123's handoff capsule
  instead of a second resume format, and CLI 131's report for reported
  against verified. Its implementation is deferred until the CLI's safety
  and local slice exists (B-12, AC-3). Unsigned handbacks are assertions,
  and signing does not block coordination.
- **D-16 (2026-09-12, AI-07; was P-16).** Option A: this spec stays after
  its current prerequisites and joins 002's `sequencing-plan` targets (002
  D-4). Ordinal 025 is not allocated. The family's local slice and this
  repository's bootstrap come before early coordination; an earlier core is
  reopened only for a concrete adoption need, with a revised dependency
  plan.
- **D-17 (2026-09-12, AI-08).** Two items outside this spec's territory
  were routed rather than resolved here. The README's blanket licence claim
  is corrected under its owning spec (001 D-9). The spec-spine observations
  N2 (a draft appears in `registry plan`'s ready set) and N6 (an `I-004`
  refusal exits through the staleness code, and a draft marked complete
  compiles) are reported to spec-spine's ongoing work as findings, not
  blockers, and no resolution of that work is asserted. `registry plan`
  listing a spec as ready is never its approval.
- **D-18 (2026-10-04, owner decision, ratification).** The maintainer
  approves this spec. Its draft `extends` edges on
  `crates/aicortex-store/src/lib.rs` and
  `crates/aicortex-store/src/erasure.rs` made it a draft owner of both
  files, and the ratification gate refuses any change to a path a draft
  spec owns, which blocked the 015 embedding-staging fix (#51). Approval
  authorizes the territory of section 2 and nothing more: implementation
  stays `pending`, the spec keeps its wave 4 place in the build order, and
  P-2 and P-3 remain proposals.

- **D-19 (2026-10-10, owner decision, F-12 direction).** aicortex ingests
  Statecraft DecisionBundles and statecraft-cli receipts one-way and
  read-only, as untrusted evidence verified by digest. aicortex never
  writes into Statecraft and holds no decision authority over it: a
  recalled bundle or receipt is data under 019, never an approval, a merge
  instruction, or a launch (P-3 stands). Local agent recall of that
  evidence goes through MCP (021); machine intake goes through HTTP (020,
  033). The wire contract (field set, digest algorithm, and the bundle
  identity this spec records) waits until Statecraft spec 005 is complete,
  and no schema for it is written here before then.

- **D-20 (2026-12-28, the owner's decision of 2026-12-28; build, the dependency
  check of 048 D-2).** The owner decided that the build starts now. D-18 had kept
  `implementation` at `pending`. **The types of D-21 were written on 2026-12-27,
  before that decision, which was the wrong order.** Their pull request was held
  until the owner had decided, and the decision covers them. The build starts
  while 035 and 042 are `in-progress`, which was checked against both specs and
  the code:
  - **035: only outside evidence is missing.** Its claims, working scopes and
    agent listing are on the default branch. Its AC-2 needs two agents on a
    running instance, and 034 is ordering-only for it (035 D-6). The first slice
    here takes no claim (B-5).
  - **042: what is used is there.** The archive, its import and its format are on
    the default branch, and the coordination section extends them. Its AC-2 needs
    a real migration, and the import of typed claims, which is not built, is
    nothing this spec uses.
  - This spec stays `in-progress` until both are complete and its own acceptance
    holds on real evidence. AC-3 also waits for the CLI (D-15).
- **D-21 (2026-12-27, build, the types of version 1).** Where B-2 and B-6 are
  silent, this build chose:
  - **An event about a request names its revision.** Only `source-observed`,
    `observation-corrected` and `content-erased` may come without one. An
    observation names evidence, and a correction names what it replaces.
  - **`expectedVersion` is optional in an event.** A historical report may not
    know it. The transition route is where it is required.
  - **CloudEvents' `time` and `subject` are kept as sent and read by nothing.** The
    payload's times are Unix seconds, like every other time here.
  - **An extension is refused when its name is not lowercase letters and digits,
    is repeated, or is one of the envelope's own.**
  - **Object ids are full ones,** of the length their algorithm gives. Content
    that was not committed is a kind of its own and says that it can change.
  - **A URI with a user or password in it is refused,** and the refusal does not
    repeat it. A credential elsewhere in a text is for the gate (013) to find.
  - Limits: 64 recipients, replaced events or extensions, 256 evidence
    references, 128 bytes for an identifier and 2048 for other text.
  - *Not yet built:* the content of a request (B-3), the assessment of evidence
    and the reference to a verifier's result (B-7), and everything in the store,
    the API and the intake.
- **D-22 (2026-12-28, owner decision, a correction).** Sections 1 and 7 were
  written before the ratification and say that this spec stays `draft`. D-18
  approved it on 2026-10-04. Where they differ, the header and D-18 hold.
- **D-23 (2026-12-28, the content of a request and the rules by which it moves,
  B-3).** The rules are one function without I/O. The store hands it what it has
  established about the caller.
  - **The owner's decision of 2026-12-28.** A designated resolver may resolve a
    request that is open, accepted, blocked or reported; no prior report is
    required. The first eligible recipient to accept becomes the one assignee, and
    a second accept is a conflict that names the first. Work for several
    repositories is one request each, so recipients in two repositories are
    refused. The assignee is the recipient and the subject that accepted: only it
    may report on the work, and another subject of the same repository cannot in
    its place; if it is gone, the owner of the request revises or cancels. The
    assignee may also resolve its request when the owner of the scope granted it
    both roles; the grants decide.
  - **Read from B-3 and B-5.** Block and report need the assignee. Resolved,
    cancelled and superseded are final, and a request that takes a closed one up
    again names it. A cancelled request does not say that the executor stopped;
    the executor does.
  - **Chosen: a revision resets every recipient.** B-3 says "affected" recipients
    and has no rule for who is not. A narrower rule needs an amendment.
  - **Chosen: accepting needs an acknowledged revision.** This adds a
    precondition to the accept row of B-3's table. B-3 keeps receipt and accepting
    work apart and has a changed revision acknowledged by whom it binds, so nobody
    takes on work that they have not said they have. A recipient may decline until
    it has the work; the table has no row for that.
  - **Chosen: only work moves the version.** Delivery is each recipient's own and
    compares the revision alone, so that one acknowledgment makes no other step
    stale.
  - **Chosen: no program gets round a person.** A client-credentials owner cannot
    revise away the criterion that a person decides, and no revision can mark a
    request machine-resolvable, since D-12 has that done at creation.
  - **Chosen: a circle of dependencies is looked for between requests,** not
    between exact revisions. The update that closes one makes a new revision, which
    no older dependency names. An unknown dependency is reported and not refused.
  - **Chosen: an exception gives its reason.** An empty one is refused. What a
    block or a report rests on is in its event, which the store keeps.
  - **What the later parts owe these rules.** The store calls the check for circles
    when a request is created and when it is revised, since the rules see one
    request alone. It applies what an executor says about an older revision, such
    as that it stopped, to that revision's own state, which a revise hands back.
    That a revision was delivered is no action a caller can ask for, and no route
    may offer it: only the store's own transport records it.
  - *Not yet built:* the tables, the grants, erasure, the routes and the intake. No
    requirement or criterion of sections 4 and 5 is claimed.
- **D-24 (2026-12-28, build, the tables, B-3, B-4, D-11).** The tables of requests,
  their deliveries and dependencies, events, grants and texts, and their erasure
  with the scope. No code writes them yet.
  - **Texts are in one table,** so that erasure has one place to look (B-11). An
    erasure of the scope removes all of its coordination, grants included.
  - **The migration is not additive** (046 B-2). An older binary would erase a scope
    and leave its coordination, so it refuses to start on this schema.
  - **An event with a version is a step that this store took.** One without is what
    somebody reported (B-8), and moves nothing.
  - **Each scope has a head:** a number that moves with every write to its
    coordination, and an epoch that is new after an erasure. A write will commit
    only while both are what it read.
  - *Not here:* who may grant, who owns a request that exists, and who may cancel
    it. Those rules come with the code that grants. The tables hold what they need:
    who granted, who created, and leave to cancel.
- **D-25 (2026-12-28, build, the one transaction, B-2 to B-5, D-11).** A request is
  created and moved in the store.
  - **One guard on the scope:** a write commits only while the head (D-24) is what
    it read. A guard on the request alone
    would miss a grant that was taken away meanwhile, and two requests that would
    come to wait for each other.
  - **The price:** writes to one scope take turns. A lease lets them queue, and
    nothing rests on it.
  - **When the head has moved, all is read and decided again,** five times at most.
    So whoever lost a race is told by the rules what is current. After the fifth
    time the caller gets `Busy`: nothing was written, and the same submission may
    be sent again.
  - **A repeat is looked for before the version is compared.** Who lost the answer
    sends the same bytes and gets the first receipt, not "stale". The identity is
    the sender's subject and client with the event's source and id (B-2), so
    nobody else gets that receipt. The bytes are those of the whole submission,
    because the event does not hold what the request asks for.
  - **Coordination lives in project scopes.** A grant opens coordination and none of
    the scope's memories.
  - **A recipient is somebody here.** An entry that names another scope or another
    role than recipient, or a repository that nobody was granted, is refused by its
    position. A grant names a repository exactly, and one that names a client is for
    that client alone.
  - **Every text passes the detectors of 013,** normalized, before anything is
    staged. What they hold back is not stored. The Decision of D-9 comes with the
    routes.
  - **Limits:** 256 KiB for a submission and 1,000 requests of a scope that are not
    closed. Beyond either the caller gets `Limit`, which names it and is not
    retryable as it is.
  - **What a refusal leaves:** nothing. A late report about an older revision is kept
    by the intake (B-8), as history, and not by a step.
  - **Not here:** who may grant, who owns a request that exists, and who may cancel
    any of them. So no code writes a grant, and nobody revises. Leave to cancel is
    read from the grant.
  - *Not yet built:* reading by position, cursors, recording a delivery, retries and
    retention (B-4), the erasure of one body (B-11), the routes and the intake. No
    requirement or criterion of sections 4 and 5 is claimed.
- **D-26 (2026-12-28, who grants, who owns and who cancels, B-3, B-5, D-11).**
  - **The owner's decision of 2026-12-28.** Only the owner of the scope grants and
    revokes, and only as a person, never with a client-credentials token. A request
    is owned by the subject that created it, while that subject holds the owner's
    grant; another holder of that grant neither revises nor cancels it without
    leave to cancel. The owner of the scope may cancel any request in it, as a
    person.
  - **The owner of the scope needs a grant for everything else,** its own requests
    included.
  - **A change to the grants moves the head** (D-24), so a step that was decided
    before it does not commit. What a subject did stays when its grant is gone.
  - **Each change is recorded** as `coordination_grant` or `coordination_revoke`, in
    the same transaction. The Decision names the subject, the role and leave to
    cancel. It says whether the grant is for one client, and names neither that
    client nor a repository, because no erasure reaches the chain. Asking for what
    is so already records nothing.
  - **At most 256 grants in a scope.** Beyond that the caller gets `Limit`; taking
    one away makes room.
  - **A revision closes the one before,** whose content still says what it waited
    for. The dependencies of the request are then those of the new revision, and are
    checked for circles as at creation.
  - *Not yet built:* the routes to grant and to see the grants. No requirement or
    criterion of sections 4 and 5 is claimed.
- **D-27 (2026-12-29, who sees what and how long events stay, B-4, D-11).**
  - **The owner's decision of 2026-12-29.** Whoever holds the owner's or a
    resolver's grant sees every request of the scope, and so does the owner of the
    scope, as a person. A recipient sees the requests in which one of its
    repositories was addressed, and what a revision asks for only when that
    revision was addressed to it. Events are kept until the owner sets a period:
    what removes them is built, and nothing calls it.
  - **What a recipient can still tell:** that a later revision replaced its own,
    without its content or whom it is for; and, from gaps in the numbers, that
    something else was written in the scope.
- **D-28 (2026-12-29, build, reading and catching up, B-2, B-4).** A consumer takes
  a snapshot, reads the changes after its position, fetches what concerns it and
  confirms what it applied.
  - **A position is for one reader.** It names the scope's epoch, a number and what
    its reader could see. In another scope, after an erasure, beyond the head,
    below the watermark, or once the reader's grants are others, it is answered
    with `Reset` and the watermark, and a snapshot gives a new one. An empty page
    always means that there is nothing new. Without a grant the answer is `NoGrant`
    and nothing more.
  - **A snapshot** holds every visible request that is not closed, and its
    position, from one moment. A request that is absent is closed.
  - **Fetched is delivered.** Listing a request delivers nothing. The content handed
    to a subject that stands for the recipient does, and that is recorded before
    the content is read. Neither this nor a cursor moves the head: they are
    operational rows (B-2).
  - **When the answer to a fetch is lost,** the row says `delivered` and nothing was
    applied. The consumer has not confirmed, so its next poll serves the same
    changes, and fetching again returns the same content. The snapshot shows whoever
    asked each delivery with its state and since when, so one that stays `delivered`
    is seen.
  - **What confirming refuses:** more than the consumer was served, and going past a
    revision that is for it and that nobody fetched. The store cannot tell that
    fetched content was not applied. A consumer that confirmed too early reads again
    from where it was (C28).
  - **Removing events** takes those of requests that were closed before a time, with
    the bytes they arrived in, and raises the watermark for every consumer. One
    that was served a page and had not confirmed it gets `Reset` when it does.
    Requests and what they ask for stay, so an id is not used twice; a repeat of a
    removed submission is refused and no longer gets its receipt.
  - **Limits:** 100 changes a page, and 16 named consumers for one subject and
    client. Forgetting one makes room.
  - **The migration is not additive** (046 B-2): an older binary would erase a scope
    and leave its cursors.
  - *A limit:* after a restore, a position from before is recognised only while it
    is beyond the head.
  - *Not yet built:* repeated wakeups and dead deliveries (B-4), the erasure of one
    body (B-11), the routes, which render normalized text (D-8), and the intake. No
    requirement or criterion of sections 4 and 5 is claimed.
- **D-29 (2026-12-29, build, retries and dead deliveries, B-4).**
  - **A retry is a repeated wakeup,** because consumers poll. A pass finds the
    deliveries that are due and that nobody fetched, and stages one wakeup for each
    scope. It takes 64 deliveries at most and says when there may be more.
  - **The waits:** one minute after the request is recorded, then twice as long each
    time, a day at most, and up to a quarter more so that they spread out.
  - **After 12 wakeups,** over three to five days, the delivery is dead: nobody is
    woken for it any more. It is read and fetched as before, the snapshot shows it
    with its number of wakeups, and fetching it ends that. The request stays open:
    age closes nothing.
  - **Requeuing** starts over with a dead delivery of a request that is not closed.
    Who may do it is for the operator's route to decide.
  - **The migration is additive** (046 B-2): its columns have defaults and are in rows
    that an older binary erases. A request that one writes is not woken for again.
  - *Not yet built:* what starts the pass, and the operator's route. No requirement
    or criterion of sections 4 and 5 is claimed.
- **D-30 (2026-12-29, the erasure of what one request says, B-11, C14).**
  - **The owner's decision of 2026-12-29.** Erasing an open request also cancels it,
    in the same transaction. Only the owner of the scope erases, as a person.
  - **The unit is a request,** because a text is often carried from one revision to the
    next. What every revision asks for, what a resolver found and the bytes of every
    event go, with their digests. An object's id is random and not made from its
    bytes, so the rows that still name it say nothing of them.
  - **What stays goes only with the scope:** states, versions, times and subjects; and
    what a sender chose as a name, which is the ids of the request, its conversation,
    its events, their sources and runs, and the repositories it was addressed to. The
    rows by which other requests wait for it stay too, and find it closed.
  - **Nothing outside the table of texts holds one today:** a wakeup carries the scope
    and a number, and nothing indexes or embeds coordination. A test takes every
    table and column from the schema and looks for the texts and their digests, so a
    copy that is added later fails it.
  - **What others get:** a `content-erased` event in the changes, with the state the
    request is in then. Fetching, a repeat of an old submission, a further step and
    another request of the same id are answered with `Erased`. So an executor cannot
    record any more that it stopped, and a cancelled request does not say that it did.
  - **The Decision** says that a request of the scope was erased and whether that
    cancelled it. It does not name the request, whose id is the sender's text.
  - **A memory that was captured from a request** is a memory of its own and is erased
    as one (B-10).
  - **The migration is not additive** (046 B-2): an older binary would take a request
    without its text for one that does not exist.
  - *Not yet built:* what keeps an erased item from being imported again, which comes
    with the intake, and the route. No requirement or criterion of sections 4 and 5 is
    claimed.
- **D-31 (2026-12-29, build, the routes that submit, B-2, B-3, B-8).**
  - **Creating** is `POST /requests` with the project scope, the event and the content.
    **A step** is `POST /requests/{id}/transitions` with the scope and the event, whose
    kind says which step. Acknowledging, declining and accepting also name a
    recipient, resolving brings a disposition and revising a content; anything else
    that comes along is refused.
  - **Both need `coordination.write`,** which only lets a client reach them. The roles
    are checked in the store against the grants of the scope: creating and revising
    need the owner's grant, a recipient's steps that of the repository, resolving a
    resolver's, cancelling the owner's or leave to cancel.
  - **A scope may be somebody else's here,** because its grants decide (D-11).
    Without one, the answer is the same 404 as for a scope or a request that does not
    exist.
  - **A request id is a UUID,** in lower case and with hyphens, in the path and
    wherever a submission names a request.
  - **A repeat is compared by all the bytes of the body.** It gets its receipt with
    200 and `repeated`; what is recorded for the first time gets 201, or 200 for a step.
  - **Every refusal has a code of its own.** Whoever was late is told the current
    revision and version. An unknown version, kind or field is named as such, without
    repeating what was sent. A limit is 422, because the same bytes do not pass later;
    a busy scope is 503 with `Retry-After`.
  - *Not yet built:* the routes to read, to grant and to erase, so a delivery cannot
    yet be fetched over HTTP. No requirement or criterion of sections 4 and 5 is
    claimed.
- **D-32 (2026-12-29, build, the inbox, the outbox and one request, B-8, D-8).**
  - **All three need `coordination.read`** and a grant in the scope, or to be its
    owner as a person. Without either the answer is the same 404 as in D-31.
  - **The inbox** holds the open requests that the caller is a recipient of, as `work`,
    and, for whoever holds a resolver's grant, those that are reported, as `decide`.
    One that names a human decision is among them for a client too, and resolving it
    stays a person's (D-34). **The outbox**
    holds the open requests whose current revision the caller wrote, with each
    delivery, its wakeups and whether it is dead.
  - **Each view says how many more** open requests the caller may see and it leaves
    out, and the position of the moment. A filter by repository or by state changes
    what is shown, and so that number.
  - **`GET /requests/{id}` with a revision** hands out the text, and that is what
    delivers it (D-28). It is a GET that writes. The answer is `no-store`; an
    intermediary that prefetches or retries delivers too, which is why `delivered`
    never means that anything was applied.
  - **What participants wrote is normalized and inside an envelope of 019,** after its
    framing sentence, with the trust class of an assertion. That holds for the names
    that they chose as well: the conversation and the repositories. Bare are only ids
    of requests, numbers, times, states and authenticated subjects.
  - *Not yet built:* filters by role, revision, due date,
    blocking and producer; changed evidence and conflicts, which come with the
    intake. No requirement or criterion of sections 4 and 5 is claimed.
- **D-33 (2026-12-29, build, catching up over HTTP, B-4, B-8).**
  - **`GET /changes`** serves what happened after a position, or after what the
    consumer confirmed last: 50 at a time, or as many as asked for, at most 100. A
    position comes from the inbox, the outbox or the page before.
  - **A position that cannot be read on from** is answered with 409, the code
    `position_reset` and the watermark. An empty page means that nothing is new.
  - **`POST /cursor`** confirms a position and **`DELETE /cursor`** forgets a consumer.
    Both need only `coordination.read`: they move the caller's own cursor and nothing
    that anybody else sees.
  - **In a change,** the source and id of the event, its conversation and its run are
    in the envelope, as in D-32.
  - No requirement or criterion of sections 4 and 5 is claimed.
- **D-34 (2026-12-29, amendment, the owner's decision of 2026-12-29, who is a
  person, B-8, D-12, D-26, D-30).** A person decides through a token that is not a
  client's own (client credentials) and that carries the scope `coordination.admin`
  (020 D-28). No native client declares that scope; the operator gives it to one
  client in rauthy.
  - A person is needed to resolve or cancel a request whose acceptance names a human
    decision, to revise that decision away, to give or take a grant, to erase what a
    request says, and for what the owner of the scope may do without a grant: cancel
    any request and see them all.
  - A client that somebody signed in, without that scope, works for them. It does
    what its grants allow, and resolves a request that needs no human decision and
    is not marked machine-resolvable. A program with client credentials still
    resolves only what is marked for it, whatever scopes its token carries.
  - The scope is no grant. Who has it and has no part in the scope is told nothing.
  - The limit: whoever holds such a token decides as that person. The operator
    chooses the client that gets the scope with that in mind.
- **D-35 (2026-12-29, build, the routes that grant and erase, B-3, B-11).**
  - **`GET`, `PUT` and `DELETE /grants`** show who takes part in a scope, let a subject
    in or change its leave to cancel, and take a part away. **`POST
    /requests/{id}/erase`** erases what a request says (D-30). Asking for what is so
    already answers 200 with `changed: false`.
  - **All four need `coordination.admin`** and no other scope of the token. That the
    caller owns the scope and is no program is checked in the store; everybody else
    gets 403, whether or not the scope exists. `scopes_supported` lists the scope from
    now on.
  - **A grant is shown as it was given,** without an envelope, because only the owner of
    the scope writes one and only they read it, and because it is named by the same
    words when it is taken away. So a grant is refused when a name in it is changed by
    normalization or holds a control character.
- **D-36 (2026-12-29, build, who is woken, by what, and starting over, B-4, D-13).**
  - **The first wakeup is staged with the write,** in the transaction that records the
    request, and so is that of every later step. It is published within seconds
    (012 D-14). **The repeats of D-29** come from a service that makes a pass each
    minute, and at once while more is due. Every node runs it.
  - **On `GET /events`** a wakeup is the event `coordination`. It names the scope by the
    id that the inbox shows, and no request and no kind of change. It goes to the owner
    of the scope, and only when their token holds `coordination.read` beside the
    `memory.read` that the stream asks for. Nobody else who holds a grant gets one:
    they poll.
  - **With several nodes,** a wakeup is published on the node that took it from the
    outbox, so a stream on another node does not show it. Nothing rests on it, because
    consumers poll.
  - **`POST /operator/coordination/requeue`** starts over with the dead deliveries of a
    scope, 200 at most, or with those of one revision. It takes the id of any scope,
    and the operator's role is its only gate, as for `/dead-letters/requeue`. It
    changes the state of deliveries and nothing else, and answers counts and the id
    that it was given. `GET /operator/scopes` counts the dead deliveries of each scope.
  - No requirement or criterion of sections 4 and 5 is claimed.
- **D-37 (2026-12-29, build, what is reported, B-2, B-8, B-11).**
  - **`POST /ingest`** keeps an event as it was said. It needs `coordination.write` and
    any grant in the scope. Whatever its kind, it has no version (D-24) and moves
    nothing: a report that a request was resolved resolves none. `content-erased` is
    refused, because only this store says that.
  - **It is kept once,** by the rule of D-25. The bytes of a step are no report, nor
    the other way round.
  - **The receipt says how the request stands** when it is answered: `current`,
    `earlier_revision`, `closed`, `unknown_request` or `no_request`. A request that the
    sender may not see is unknown to it, and the report is kept.
  - **Who is shown a report:** whoever sees the request that it names (D-27). One about
    no request, or an unknown one, is for whoever sees the whole scope. Its sender, by
    subject and client, is shown it too.
  - **An erased request is not reported on again.** That is `erased` to anybody with a
    grant, as at a step. After an erasure of the whole scope a
    repeat is not recognised any more and is a new report.
  - **A scope keeps 10,000 reports.** The next one is refused as `limit_reached`, and
    `aicortex_coordination_reports_refused_total` counts it. Requests and steps have no
    part in that limit, so a flood of reports takes the place of none (C16). No kind of
    version 1 is a heartbeat, so nothing is coalesced.
  - **Nothing makes room yet.** A scope that is full keeps what it has and refuses every
    further report. `GET /operator/scopes` counts the reports of each scope, so that
    this is seen. Who may remove any, and when, is the owner's to decide. (Decided on
    2026-12-30: D-49.)
  - **The migration is additive** (046 B-2): it is an index.
  - *Not yet built:* what a report found, evidence and its assessment (B-7), conflicts,
    the Decision for a refusal (D-9) and the portable section. No requirement or
    criterion of sections 4 and 5 is claimed.
- **D-38 (2026-12-29, build, what the gate held back is on record, B-11, D-9).**
  - **A request, a step or a report that the gate holds back** is answered as before,
    and leaves a Decision of the kind `coordination.gate.refuse`: who sent it, to which
    scope, which detector it was, and a digest. No request, event, source or text is
    named. Nothing else of it is stored.
  - **The digest** is that of 013 B-9, under a key made for this one Decision. It is
    taken over the whole body with every text in it normalized, since a detector may
    find something in any of them. The same body sent twice leaves two digests.
  - **The key is a row of the scope** and goes when the scope is erased. There is no
    narrower erasure for it, because nothing was stored that could be erased. A refusal
    that is recorded only after the scope was erased gets no key.
  - **When the record cannot be written, the answer is that error** and not the refusal,
    as for a memory. Nothing of what was sent is stored in either case.
  - **Other refusals leave nothing,** and neither does whoever has no grant.
  - C25 and the part of C08 about the gate are shown in the store. The erasure of these
    records is not claimed (013 FR-008), and no requirement or criterion of sections 4
    and 5 is.
- **D-39 (2026-12-29, build, the types of a finding and its assessment, B-6, B-7,
  D-14).** Types alone; nothing sends, stores or reads one yet.
  - **A finding is one proposition:** of one subject, one aspect has one value. It will
    come beside the event, as the content of a request does (D-31), because the payload
    of version 1 has no place for it.
  - **Chosen: eight aspects,** each with its own closed values and `unknown`: existence,
    pull request, spec status, implementation, release, deployment, check and
    verification. Merged, approved, implemented, released, deployed and verified are
    thus never read from each other.
  - **Chosen: four of them are of one commit,** which the finding names in full: spec
    status, implementation, check and verification. One about another commit neither
    replaces nor contradicts it, and evidence of another commit does not support it. So
    an approval that was seen on a branch says nothing of the main line.
  - **The other four are of a thing that goes on while commits come and go.** A pull
    request is one through all its heads, so that it is merged replaces that it was
    open. A release or a deployment is named by its own id, and what changes is whether
    it is out or running. Existence is of whatever is named. The commit that such a
    finding was made at is in its evidence.
  - **Two findings are compared** when subject, aspect and commit are the same. What is
    unknown contradicts nothing. Losing access is `unknown`; `deleted` is a value that
    somebody has to have seen.
  - **An assessment** has the four dimensions of B-7 with their own closed outcomes, the
    verifier's word beside each, the admission, and who checked with what. It is refused
    when trust in the issuer passes without a signature that passed and without named
    roots, when it admits what failed, and when a refusal gives no reason. An absent
    assessment means that nobody checked.
  - **The form is ours until CLI 132 has frozen its own** (B-7), and there is no schema
    for a bundle or a receipt (D-19).
  - *Not yet built:* the intake of findings, the latest one of each kind, conflicts and
    their settling. No requirement or criterion of sections 4 and 5 is claimed.
- **D-40 (2026-12-29, build, which findings stand, B-7, B-11).**
  - **A report may bring up to 64 findings** beside its event at `POST
    /coordination/ingest`, each about another thing and each pointing only at evidence
    of that event. One that does not fit refuses the whole report.
  - **Every finding is a row that holds the finding itself,** who sent it, when it was
    seen and the number of its report. So it stands on its own when that report is gone,
    and then says that it is. Nothing removes a report yet; making room is designed
    later (the owner's decision of 2026-12-29).
  - **Chosen: which of two stands.** Of what can change, the one that was seen last, in
    whatever order they came. A time after now is read as now. Two that were seen at the
    same time and differ both stand, and so do one whose evidence was let in and a later
    one that nobody checked. Of what a commit fixes (spec status, implementation,
    verification), two values both stand whenever they were seen. Unknown contradicts
    nothing, and is news only of what can change.
  - **Several that stand about one thing are a conflict.** None is dropped for another.
  - **So anybody with a grant can change what stands by saying so,** also what another
    sender said before: a later finding is news, not a correction. Two guards hold. A
    time after now is read as now, and a later finding that nobody checked does not take
    the place of one whose evidence was let in; both stand. Every finding names its
    sender and client, and one whose place was taken is kept and can be read. The view
    of what stands will show when it came from another sender than the one before.
  - **Whether evidence was let in is what the sender says,** and so is when it was seen.
    This store checks neither; the assessment names who checked the evidence.
  - **Erasing a scope or a request removes its findings,** and the store's schema
    enforces that. What the findings of a request had replaced is decided anew.
  - **A finding is seen** by who sees its request and by its own sender.
  - **The migration is not additive,** since it adds to what a deletion does. An older
    binary refuses to start on a store that has it (046 B-2, FR-003), so the way back is
    a backup from before.
  - *Not yet built:* a route that reads what stands, conflicts in the inbox, and their
    settling. C09, C10 and C17 are shown in the store for what is reported to it. No
    requirement or criterion of sections 4 and 5 is claimed.

- **D-41 (2026-12-29, build, what is known, conflicts and changed evidence, B-7, B-8).**
  - **`GET /findings`** answers what stands, of what the caller sees, and with
    `conflicts=true` only what several findings contradict each other about. **`GET
    /findings/history`** answers all that was found about one thing, the latest report
    first. Both need `coordination.read`. B-8 calls its list of routes the minimum.
  - **The inbox shows conflicts and changed evidence** beside the requests. They wait for
    whoever has the request that they came with in this inbox, and a conflict also for a
    resolver, not for everybody who may see them. At most 20 of each are named, the
    latest first, and the rest are counted. The filters narrow only the requests.
  - **Chosen: what changed evidence is.** B-8 does not say, and this is the build's
    reading: the last that a request says about a thing, once something else stands
    about it with another value. The same value seen again is no change, nor is what
    the request itself brought.
  - **Each finding says whether another sender or client had said the one before it,**
    as D-40 promised. Nobody is told that of a finding that they do not see.
  - **The names in a finding leave only inside the envelope** of 019, normalized. Outside
    it are closed words, commit ids, times, numbers and the authenticated sender.
  - **FR-005 is met:** C09 and C10 pass through the routes. No criterion of section 5 is
    claimed.
  - *Not yet built:* correcting and settling, and the other filters of B-8.
- **D-42 (2026-12-29, build, correcting and settling, B-7, B-8, B-11).** Who may do
  which is the owner's decision of 2026-12-29: a sender corrects its own report, a
  resolver settles any, with a reason, both as events, and nothing is overwritten.
  - **Correcting one's own** goes through `POST /ingest` with `observation-corrected`.
    Its findings take the place of what the same subject and client said about the same
    thing in the events that it supersedes, whatever time either was seen. One that
    brings findings and names an event that is not the sender's own is refused in the
    same words as one that names an event nobody sent. Without findings it is recorded
    and corrects nothing, as before.
  - **Settling is a route of its own, `POST /coordination/findings/settle`.** B-8 calls
    its list the minimum, and forbids that an occurrence from outside settles anything.
    It takes an `observation-corrected` event about no request, which finding is kept,
    or that none is, a reason of at most 2,000 bytes, and the reports of all the
    findings that the resolver saw standing. When others stand by now it answers 409
    and writes nothing. The event supersedes only reports whose finding is not kept.
  - **It needs a resolver's grant and `coordination.write`.** Where a request that one of
    those findings came with names a human decision, in any of its revisions, it needs a
    person, by the token of D-34.
  - **What comes later is weighed against the finding that was kept.** The value that
    lost, reported again, opens the conflict again. The views say who settled last,
    when and which was kept, and of each finding whether it came after that. The reason
    leaves only inside the envelope of 019. Where none was kept, the thing is unknown:
    it is not among what is known, and its history has the settlement. Nobody is told of
    a settlement about a finding that they do not see.
  - **An erasure takes a settlement with any finding that it was about,** with its
    reason and the bytes that brought it, and takes back a correction that it erases.
    What is left is decided as if these had never come. The schema itself removes the
    settlement and those bytes with the scope, and with any of those findings, whatever
    statement deletes these.
  - **Schema version 42 is not declared additive** (046 B-2), because what stands depends
    on it.
  - *Not yet built:* the other filters of B-8.
- **D-43 (2026-12-29, build, the filters of the inbox and the outbox, B-8).** B-8 names
  repository, role, request revision, blocking status, due state and producer. The first
  was there, and so was the state of the work. What a filter leaves out is counted in
  `omitted`, and the filters do not narrow conflicts and changed evidence (D-41).
  - **`role`,** in the build's reading, is the one in which the request is there for the
    caller: `recipient` to work on it, `resolver` to decide, `owner` for what it sent.
    The role that a request names for a recipient is no filter, because it can be no
    other than `recipient`.
  - **`due`** is a time, and lets through what asks for its result before then. A
    request without a deadline is never due.
  - **`blocked`,** in the build's reading, is a request whose work is blocked, or that
    waits for a revision that is not resolved. One that was cancelled or replaced will
    not be, so waiting for it is being blocked. A revision that the caller does not see
    counts as not resolved, whatever it is, so that the answer tells nothing of it.
  - **`blocking`** is a request that an open one waits for, of those that the caller
    sees. Both take `true` or `false`, and both are shown on each request.
  - **`producer`** is the name in the event that wrote the revision. It is what a sender
    says of itself, so it filters and proves nothing, and it is not shown.
- **D-44 (2026-12-29, build, the coordination section of an export, B-8, B-11, D-10).**
  042 B-1 lists the kinds of its first build. The four new ones are later kinds in the
  sense of 042 D-15, which a reader of 1.0 verifies and ignores, so nothing of 042 is
  amended. The format is now 1.1 and the section has a version of its own, 1.0.
  - **The section is there** when the caller holds `coordination.read` besides
    `memory.read` and sees the whole scope as D-27 says: its owner in person, whom
    `coordination.admin` tells from a client that works for them (D-34), or whoever has
    an owner's or a resolver's grant. An operator's browser session carries no scopes,
    so what it exports has no section. It names other senders by their
    subjects, which is what seeing the whole scope shows already. Any other export
    succeeds without it, and nothing in the archive says that there could be one. The
    counts leave its kinds out, which a reader takes for an archive without the section.
  - **It holds** every revision of a request, every event with the bytes that it arrived
    in, every finding and every settlement. The bytes are labelled `original` (D-8), and
    `format.md` says that nothing here is normalized. Findings and settlements are kinds
    of their own, so that a reader need not know this software's events.
  - **It leaves out** grants, deliveries, cursors, wakeups and refusals, and the text of
    what was erased. An erasure in the scope's coordination that commits during the
    export makes it fail, as 042 D-10 does for a memory.
  - **An archive made before an erasure is a copy** that no erasure here reaches. The
    runbook says so, and so does the answer to the erasure of a request:
    `copies_remain` names what it does not reach, as C14 asks of an old export.
  - **C26 passes.** No requirement or criterion of sections 4 and 5 is claimed.
  - *Not yet built:* the import of the section, which `left_out` counts until then.
- **D-45 (2026-12-29, build, how imported history is kept, B-3, B-8, B-11, D-10).** The
  import itself is D-46.
  - **An archived event is kept as history:** an event without a version, whose sender is
    whoever imports it, under a client name that is `archive:` and a digest of the claimed
    sender and client, so that two claimed senders may use one source and id. It moves no
    request, and no request, finding, settlement, grant or delivery is made of it. Its
    bytes are those of the archive. What the archive says of its sender, time, revision,
    version and state is a claim, in `coordination_history`.
  - **It is known again** by its claimed sender, its source and its id, whichever archive
    it is in and whoever imports, and also when this scope recorded it itself. With the
    same bytes it is here already; with others it is left out.
  - **The gate reads it** as it reads a report, and what it holds back is on record as
    D-38 says.
  - **Erasure.** The claim goes with the bytes of its event and with the scope's head, by
    the schema. What a request's erasure removed is not taken again. A request that only
    events tell of can be erased like any other: the events lose their bytes and their
    claims, and its id does not come back.
  - **Its own bounds:** a scope keeps 100,000 events of history and 256 MiB of their bytes.
    The 10,000 reports of D-37 do not count them.
  - **Told apart:** `GET /changes` marks history as `archived`, with the claim inside the
    envelope. The mark is on the event, so it outlives an erasure. Nothing wakes anybody
    for history, and no other view shows it.
  - **The migration is not additive** (046 B-2): an older binary would take history for
    what was reported here.
  - No requirement or criterion of sections 4 and 5 is claimed.
- **D-46 (2026-12-29, build, the import of the coordination section, B-8, B-11, D-10).**
  - **Who may import it:** whoever may import into the scope, with `coordination.write` as
    well. Without that, `left_out` counts all of the section and the rest is imported; the
    same archive later brings the section for somebody who may.
  - **Only the events are read,** and each becomes history (D-45). The archive's requests,
    findings and settlements are left out and counted. So an archive opens no conflict and
    settles none, and a request is open again only when a current owner creates it (B-8).
    It may have its old id, because history holds none.
  - **An event is judged by its bytes.** They have to be those that its digest names, and
    to say what the record says. What is left out is noted by its place in the archive,
    and the others are imported. The same archive again changes nothing, except that an
    event beyond a bound of D-45 comes in once there is room.
  - **After the erasure of the scope** nothing of it is recognised (B-11), so the section
    is left out, and `coordination` in the answer that starts the import is `scope_erased`.
    `"coordination": "again"` in the request is the fresh decision: a person makes it
    (D-34), the answer is `imported_again`, and the first transaction that stores an event
    records it as `coordination.import`. An import that stores none records no such
    Decision, also when it notes what it refused. The ledger gets a digest of the
    archive's own under a key that goes with the scope (D-9), and not the archive's.
  - **`again` is about the erasure that was there when it was said.** One that comes after
    the answer, and before the coordination is written, stops the import with `conflict`,
    whether `again` was said or not. Where nothing was erased `again` decides nothing: the
    answer is `imported`, as without it, and no Decision is recorded.
  - **The section is now in version 1.1:** an event that was imported carries the archive's
    word on it as `claimed`. Imported from there, it keeps the claim of its first archive.
  - **C19 and C20 pass, and with them FR-010.**
- **D-47 (2026-12-30, build, what a packet is, B-1, B-9, D-8).**
  - **One packet is one revision of a request for one recipient,** with the recipient's
    role when the request names one. It is a view of the records and never a source.
  - **Its fields are the contract.** The Markdown beside them says the same for people,
    and its layout is no contract.
  - **It says that it is generated,** when, and up to which position in the scope. The same
    records give the same packet but for that time.
  - **What participants wrote is data.** It is normalized and stays inside the envelope of
    019, in the Markdown too, where it is a block of code with one line for each value. No
    text can end its line, the block or the envelope, and none is a link or a picture.
  - **Authorization is always `none_held_here`.** This store holds and issues none (B-1),
    and a request has no field that names one. A text that claims one is only a text.
  - **Unknown is what the store itself cannot tell:** a baseline without a commit and tree,
    that what blocks the work or what it waits for is over, and evidence that was asked
    for while no report has come. Nothing is guessed from a text.
    A finding that stands with the value `unknown` is named by its report (D-48).
  - The handback is D-51.
  - *Not yet built:* B-9's import of a Markdown handoff. No requirement or criterion of
    sections 4 and 5 is claimed.
- **D-48 (2026-12-30, build, the dispatch of packets, B-4, B-8, B-9, D-28).**
  - **`GET /packets`** answers the packets of one repository: one for each recipient there
    of each open request. It needs `coordination.read` and a grant. B-8 calls its list of
    routes the minimum.
  - **Handing a packet to a recipient delivers the request,** as `GET /requests/{id}` does,
    and by the same function. To an owner or a resolver it delivers nothing.
  - **With the position of the last dispatch** there is a packet only for what moved after
    it and for what is not answered. The other open requests are listed as `unchanged`. One
    that is in no list is closed, as in a snapshot.
  - **The kind of an event about a request says whether it moves it,** as a step or as a
    report, and whoever sent it. These are answers and move nothing:
    `delivery-acknowledged`, `delivery-declined`, `work-accepted`, `work-blocked`,
    `work-reported` and `executor-stopped`. These move it: `request-created`,
    `request-revised`, `request-resolved`, `request-cancelled`, `source-observed`,
    `observation-corrected` and `content-erased`. A kind that is added later moves it until
    it is listed as an answer, so that nothing new is withheld in silence. Imported history
    moves nothing.
  - **A request that it waits for** moves it by a step of such a kind.
  - **What stands about a thing that was found about it** moves it: a finding that came with
    no answer, whatever request that names; a conflict, also when an answer opened it; and a
    settlement, which names no request.
  - **What a caller does not see is not told:** neither another request nor a finding, and so
    no conflict of which it sees one half and no settlement of it (D-41, D-42).
  - **A revision is answered** when its recipient acknowledged or declined it.
  - **An answer has the text of 20 requests at most.** The others are named in
    `omitted` and stay undelivered: the caller still owes the fetch of each, by `request`,
    before it uses the position.
- **D-49 (2026-12-30, what the limit of reports counts, B-8, B-11).**
  - **The owner's decision of 2026-12-30.** Room is made by removing the bytes of old
    reports, and never the line that says who reported what and when. The owner of the
    scope does it, in person: the oldest from before a time, at most 1,000 in a call, with
    one Decision that has the count. The event of a settlement stays whole, and so do a
    report about a request that is not closed and one under a conflict that is open. The
    report under a finding that stands otherwise may go. The finding stays, but what its
    evidence pointed to cannot be told any more.
  - **The limit of 10,000 (D-37) counts the reports whose bytes are there.** So the erasure
    of a request makes room at once, because it takes the bytes of the reports about it.
  - **A second limit of 100,000 is for the lines,** with bytes or without. It is refused as
    `limit_reached` with the limit `lines of reports`, and the same counter has it. Only
    the erasure of the scope makes room there.
  - **`GET /operator/scopes` has both:** `reports` with their bytes, and `report_lines`.
    `reports` has changed its meaning: before this it counted every line. So a number from
    before is compared with `report_lines`.
  - The route that removes the bytes is D-50.
- **D-50 (2026-12-30, the route that makes room for reports, B-11).**
  - **`POST /coordination/reports/remove`** with the scope and `before`, a time. It removes
    what D-49 lets go, by when this store recorded it and not by when anything was seen.
    It answers how many went, whether there are more, and where copies remain.
  - **Whose:** the owner of the scope in person, with `coordination.admin`, as for the
    erasure of a request (D-30).
  - **A report about a request that this store does not hold may go** (the owner's decision
    of 2026-12-30). Nothing here tells whether that request is closed. The price: the request
    can still arrive and open, with what the report found, and the evidence in the report's
    bytes is then gone. `before` is the protection: a time far enough back leaves a late
    request the time to arrive.
  - **What a finding says afterwards:** `report_removed`, which now means that the bytes
    are gone and no longer that the line is.
  - **The same report sent again** is refused as `identity_conflict`, because its bytes can
    no longer be compared (D-25). It is not kept as a new one.
  - **An export** has the event without `original`, as after an erasure, and an import counts
    it under `erased` and leaves it out.
  - **The Decision** has the scope, the time that was given and the count. It names no
    report, because an id is its sender's text and no erasure reaches the chain. A call
    that removes nothing records none.
- **D-51 (2026-12-30, build, what comes back for a packet, B-7, B-9, D-19).**
  - **`handback` beside the event,** at `POST /ingest` and at the step `work-reported`, and
    only with an event of that kind.
  - **No field for the revision that it answers,** because the event names it already, and a
    second one could contradict the first.
  - **It keeps apart** the commit and tree that were looked at (`lookedAt`), what was
    `inspected`, `changed`, `executed` with its outcome and the commit it ran on, `skipped`
    with the reason, and `reported` by somebody else. What has no commit was not committed.
    A list has at most 64 entries. A field that is none of these is refused.
  - **It moves nothing more than its event does.** At `/ingest` that is nothing.
  - **Nobody verifies their own work.** The handback has no field for it. The list shows as
    `verified` what another subject reported: a finding about the same request that stands,
    whose aspect is `verification`, whose assessment admits it and names the verifier, and
    whose commit the handback names. The subject decides and not the verifier's name,
    because an assessment names a program and is the word of who sent it. Without any the
    handback is only reported.
  - **`GET /requests/{id}/handbacks`** lists the reports of work about a request, 20 in a
    page and 50 at most, for whoever sees the request. It needs `coordination.read`, and it
    delivers nothing. A request that the caller does not see is answered as one that is not
    there. All that the sender wrote is inside the envelope of 019, as in D-47.
  - **It is in the bytes of its event and in no table.** So the erasure of the request and
    the removal of old reports (D-50) take it too. The list then says `removed` and claims
    no handback, because nothing is left that tells whether there was one. A step
    keeps its bytes until it is pruned or erased.
  - **Bytes belong to one event** (D-50). Each event has a row of its own for them, also when
    two have the same bytes, so removing one report leaves the other whole. That one row has
    one user holds by the two writers of `coordination_object`, which make a new id for each,
    and not by a constraint of the schema.
  - **What an archive brought** is shown as `archived`, and nothing counts as verified there,
    because its subject is who imported it (D-45). An import does not check a handback, so
    one that does not read is `unreadable`.
  - **This form is aicortex's own** until the CLI's is frozen (D-19). It is no schema for
    others to build on.
  - The fixture of FR-012 is D-52.
  - *Not yet built:* B-9's import of a Markdown handoff. No requirement or criterion of
    sections 4 and 5 is claimed.
- **D-52 (2026-12-30, build, FR-012 is claimed).**
  - **The test is `fr012_nine_repositories_are_asked_again_only_for_what_changed`,** over
    HTTP, with the nine requests of `fixtures/scenarios.md` under made-up names.
  - **The first dispatch** has nine packets, and each request that is sent twice is one.
    Ten handbacks come back, two of them from the site.
  - **The second** has two: the site, because a provider's observation about its request
    moved it (D-48), and the one recipient that did not answer. The site's own second
    handback does not ask it again.
  - **An owner's decision** makes a second revision for three. The third dispatch has those
    three, only their deliveries start over, and the other six are unchanged.
  - **The approval that a handback tells of changes no authority.** Every packet says
    `none_held_here`, the grants are what they were, no request moved, and what stands is
    what was said: the record is approved at a commit of the branch, its implementation is
    `n-a` and the pull request is open. Nothing is merged, released, deployed or verified.
- **D-53 (2026-12-30, the names in the dispatch fixture).** The nine-repository fixture in
  `fixtures/scenarios.md` has neutral names, and `hazel` is the site. What it expects is
  unchanged.
- **D-54 (2026-12-30, the design document).** §11 of design document 01 lists fewer
  sources. Nothing that this spec requires is changed.
- **D-55 (2026-12-31, build, the order of a view).** The requests of a view are in the
  order of the events that wrote their current revisions. Before, they were in the order
  of the second of recording and then of the id, so two of one second could change places.
  Every open request has that event, because only those of closed requests are removed.
- **D-56 (2026-12-31, build, AC-4).** A rebuild is a test and no command. A state and its
  event commit together, so a rebuild finds a fault of the program and repairs no damage.
  - *The versioned checkpoint* is a copy of the store as a backup has it: with the version
    of its schema, the scope's epoch and its number. The events after that number are sent
    to it again, in the bytes they arrived in, each as its own sender.
  - *Shown:* from a copy in the middle, and from the grants alone, every view is the same
    at the same number, in the same order. An event that is left out makes the views that
    it changed differ. When events after the copy were removed, the reader is told the
    watermark and nothing is rebuilt. What was erased is in no table of the copy.
  - *An input, not shown:* the grants, that a revision reached its recipient (D-28), and
    the row of an event whose bytes an erasure took.
  - *Not compared:* the states of the transport, the times of recording, and the id of an
    erasure's own event.
  - *One answer differs:* a request that was written and erased after the copy is not known
    in it, where the store says that it was erased. Its bytes are gone, so it cannot be
    sent again.
  - *A consumer's own checkpoint,* what it saw and the changes after it, leads to which
    requests are open and how they stand. A change has no text, no recipient and no
    finding, so it leads to no more.
- **D-57 (2027-01-01, build, a run for AC-2).** `apps/aicortex/tests/coordination_live.rs`
  starts the real `aicortex serve` beside a real Rauthy, which signs each token after a
  login with PKCE. No identity is stubbed.
  - *Shown,* with two people and a client each: request, acknowledgment, acceptance, report
    and resolution are an event each. After the acceptance the process ended and began
    again. The worker was away when each of two requests was written, and from its old
    position it got every change once and in order. An acknowledgment that was sent again
    after the restart got its first receipt.
  - *Refused:* to accept what was not fetched, to confirm past it, and a resolution by the
    worker.
  - *What ran:* a debug build of commit 4b2e4d42 on macOS arm64, SHA-256
    `de048eb71188e0d27d277787ccbb3c93f885a873b54ccb5bf8fcaf7a7cbcd09f`, and Rauthy 0.38.4 by the digest in
    `scripts/live-rauthy.sh`. The binary and the answers are kept outside this repository.
  - *Not shown:* the release image; a crash, since the process was stopped in order; and a
    resolver who is not the asker, since one person owned the scope, asked and resolved.
  - It is run by hand. Without a Rauthy it skips.
- **D-58 (2027-01-01, build, AC-5's indexes).** None of the 28 reads that a test
  explains scans a whole table. Several that ask about one thing or one request walked
  every finding or settlement of the scope, because SQLite took the order of the answer
  for the better use of an index. They now name the index, and one join names its order.
  No index is added: all of them came with the tables. A store without one would refuse
  the read, and no supported store is: each gets them from the same migrations, whichever
  schema it comes from.
  - *Shown:* the test asks each of the 28 in a store, has SQLite explain it, and refuses a
    scan of a table and a walk of a scope's findings or settlements. It fails for a read
    that it did not see and for one that nobody named. The attention and what is known
    weigh all that stands in the scope, and may walk the index of that alone.
  - *Not explained:* the other reads of grants, wakeups, room, imported history, the head,
    the number of reports and the beginning of an erasure, and what a statement that writes
    reads.

## Verification

These are implementation acceptance, deliberately not run successfully by
this documentation-only authoring session. The corpus gate validates the
draft; it cannot validate the absent runtime.

```verify:cli
cargo test -p aicortex-types --locked --test coordination
cargo test -p aicortex-types --locked --test coordination_handback
cargo test -p aicortex-store --locked --test coordination
cargo test -p aicortex-store --locked --test coordination_recovery
cargo test -p aicortex-store --locked --test coordination_erasure
cargo test -p aicortex-api --locked --test coordination
cargo test -p aicortex-api --locked --test coordination_packet
cargo test -p aicortex-ingest --locked --test coordination
cargo test -p aicortex-ingest --locked --test coordination_portable
```
