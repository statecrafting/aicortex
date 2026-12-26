---
id: "035-agent-coordination"
title: "Agent coordination: per-agent identity, work claims, and a shared working memory"
status: approved
kind: "feature"
domain: "clients"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: in-progress
risk: medium
wave: 3
depends_on:
  - "034-curation-workers"
establishes:
  - "crates/aicortex-api/src/agents.rs"
  - "crates/aicortex-api/src/claims.rs"
  - "crates/aicortex-store/src/claims_repo.rs"
  - "crates/aicortex-api/tests/claims.rs"
  - "crates/aicortex-api/tests/agents.rs"
  - "crates/aicortex-store/tests/work_claims.rs"
  - "crates/aicortex-store/src/working_repo.rs"
  - "crates/aicortex-store/tests/working_notes.rs"
  - "apps/aicortex/src/working_notes_service.rs"
  - "apps/aicortex/tests/working_notes.rs"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/manifest.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/src/scope.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/src/lib.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/tests/model.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/scope_repo.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/memory_repo.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/lib.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/dto.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/capture.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/memories.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
summary: >
  When several agents work in one scope they need to know who did what and
  to avoid doing the same thing twice. Per-agent identity already exists,
  because each client is its own OAuth client; this spec adds the two things
  that build on it. A work claim is a renewable, application-owned hold on a
  named unit of work with its own fencing token, so two agents cannot both
  take it. A working-memory scope
  is a short-lived, high-churn area where agents post what they are doing,
  visible to their siblings and expired automatically, so coordination does
  not pollute durable memory.
---

# 035: Agent coordination

## 1. Purpose

The predecessor's ecosystem contained three independent agent-memory
integrations plus per-agent identity, work claims, and workflow status
schemas, all reinventing the same primitives (`openbrain://valued-capabilities`).
The sibling orchestrator has the same need today and solves it with files
in a working directory.

The primitives are small and the chassis already provides the hard part: a
replicated store with transactions, and a short lease that serializes
contenders. The renewable claim on top of them is a row this product owns
(amended 2026-09-12, D-2).

## 2. Territory

Two API modules, one repository, and the `work_claim` and
`working_memory` tables.

## 3. Behavior

- **B-1 (agent identity; amended 2026-12-22, D-4).** An agent is an OAuth
  client (022 B-5) that signs in with its person's approval. The token's
  subject is that person, who owns the agent, and the agent reaches that
  person's scopes and no others. Its name is its client id; this product keeps
  no other record of it. What it writes through this spec's routes carries an
  `Agent` actor naming the client and, when supplied, the model. `GET /agents` lists the agents active in a scope with their last
  activity.
- **B-2 (work claim).** `POST /claims` takes a scope, a claim key, and a
  requested duration, and returns a claim with its claim token or 409
  naming the current holder and expiry. `PATCH` renews, `DELETE` releases.
  A claim is an application row in `work_claim` (scope, key, holder,
  expiry, claim token, last renewal), not a chassis lease (amended
  2026-09-12, D-2). Every claim change runs under rahi's short lease on the
  claim key, which serializes contenders, and commits the row in one
  transaction. The claim token belongs to the key: it increases on every
  takeover, meaning any acquisition after expiry or release, including one
  by the previous holder, and never on renewal. Rahi's lease fence token
  is never returned as, stored as, or compared with a claim token, because
  every lease acquisition, including a refused competitor's, mints a new
  one. The guarantee is the Raft group's transaction over this row.
- **B-3 (fencing is mandatory).** A write that a claim guards carries the
  claim token, and the token is checked against the `work_claim` row inside
  the same transaction as the write. A stale token or an expired claim
  rejects the write, which is the only correct way to survive a holder that
  paused and resumed after its claim expired.
- **B-4 (claims are visible).** `GET /claims` shows every active claim in a
  scope with holder, key, expiry, claim token, and the last renewal, so an
  operator can see a stuck agent (amended 2026-09-12, D-2).
- **B-5 (working memory).** A `working` scope kind whose memories carry a
  mandatory short time to live (default one hour, maximum one day),
  automatic expiry, no embedding, and no curation. It is for status,
  intent, and hand-off notes between agents in one piece of work.
- **B-6 (separation).** Working memory never enters durable retrieval:
  recall over a durable scope does not return it, and the two are separate
  scope kinds rather than a flag, so the separation is structural.
  Promoting a working note to a durable memory is an explicit capture.
- **B-7 (trust).** Everything here is an `Assertion` by an `Agent` actor.
  Nothing in this spec can produce `Instruction` grade.
- **B-8 (limits).** Claims per scope, working memories per scope, and
  renewal rates are all bounded, so a runaway agent cannot exhaust the
  store.
- **B-9 (claims are coordination state).** The claim routes require
  `coordination.write` to take, renew, or release and `coordination.read`
  to list (020 B-3); `memory.write` alone takes no claim. A claim is live
  state: portable export (042) never includes a claim, a claim token, or a
  grant, and import never restores one (amended 2026-09-12, D-3).

## 4. Functional requirements

- **FR-001.** Two agents requesting one claim key: one succeeds, one gets
  409 naming the holder and the expiry.
- **FR-002.** A write with a stale claim token is rejected after the
  original holder's claim has expired and been taken over.
- **FR-006.** Renewing a claim leaves its claim token unchanged; a takeover
  after expiry or release increases it by exactly one.
- **FR-007.** A competitor's refused `POST /claims` against a held key
  leaves the holder's claim token unchanged, and the holder's next guarded
  write succeeds.
- **FR-008.** A token holding `memory.write` without `coordination.write`
  is refused on `POST /claims` with 403 naming `coordination.write`.
- **FR-003.** A working memory expires automatically at its time to live
  and is absent from every durable recall before and after.
- **FR-004.** Working memories are never embedded, asserted by the absence
  of outbox rows for them.
- **FR-005.** An agent cannot create a memory with `Instruction` trust in
  any route in this spec.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-api --locked --test claims` passes.
- **AC-2.** Two concurrent agent clients coordinate over a claim key end
  to end against a running instance without both proceeding.

## 6. Out of scope

Task scheduling and orchestration, which belong to the orchestrator.
Delegation chains between agent principals, which are a sibling product's
concern and would wrap the subject this product already uses.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Working memory is a scope kind rather
  than a flag on a memory. A flag is forgotten by one query and coordination
  chatter then leaks into recall forever; a separate scope kind cannot be
  forgotten because the query names the scope.
- **D-2 (2026-09-12, amendment, revision-4 AI-02).** B-2 said a claim is a
  chassis lease with renewal. Rahi's lease does not support that: its
  time to live is ten seconds and documented as never configurable, the
  expiry is set once at acquisition and never refreshed, no renew method
  exists, and every acquisition mints a fresh fence token, so a refused
  competitor would supersede the rightful holder's token. The maintainer
  chose application claim rows with their own per-key token, increased on
  takeover and not on renewal, checked inside the guarded transaction, with
  rahi's lease used only to serialize claim changes. Rejected: asking rahi
  for a renewable lease API, which would take a chassis spec and release
  to meet a need an application row already meets. B-2, B-3, B-4, the
  summary, and section 1 change with it; FR-006 and FR-007 pin the two
  properties the chassis token could not give.
- **D-3 (2026-09-12, amendment, revision-4 AI-04).** Claims protect
  coordination work, so they sit behind 020's coordination scopes rather
  than `memory.write`, and as live state they are never exported or
  imported. Working memory stays under the memory scopes: it is memory of a
  `working` kind (B-5), not coordination state. The maintainer adopted D-2
  and D-3 on 2026-09-12; the agent authored the text and these entries
  record that authority rather than assuming it.
- **D-4 (2026-12-22, amendment, the owner's decision of 2026-12-22).** An
  agent signs in through its own OAuth client with its person's approval,
  reaches that person's scopes, and is recorded as an `Agent` named by its
  client id with that person as owner. B-1 had asked for a registered display
  name, which no part of this product holds: constitution VII keeps no
  account row. Known limit, accepted by the owner: the server cannot tell an
  agent's client from a person's own tool, so everything through this surface
  counts as agent work. Rejected: agents with their own credentials and
  owner-granted scopes, a new sharing model against 012 B-9. Routes of other
  specs keep their own actor rule.
- **D-5 (2026-12-24, the owner's decision of 2026-12-24, "035 guard: the caller
  decides").** B-3 speaks of "a write that a claim guards" and does not say which
  writes those are. Any write may carry a claim token. One that does is refused
  when the token is stale or the claim has ended; one that does not is not
  checked. Known limit: an agent that leaves the token out is not stopped. The
  alternatives were a claim for every write to a working scope, and a claim that
  names what it guards.
- **D-6 (2026-12-24, build, the dependency on 034).** This spec starts while 034
  is `in-progress`, because the dependency is ordering-only (048 D-2). Checked
  against both specs and the code: nothing here uses a worker, a run or a review
  item. B-5 asks that a working scope has no curation, and a scope without a
  configuration has none (034 B-8). What is left of 034 is the routes that
  configure a worker and the schedule that runs them. This spec stays
  `in-progress` until 034 is complete.
- **D-7 (2026-12-24, build, the claim row).** `work_claim` has one row per scope
  and key, kept after the claim ends, so that the next holder's token is known.
  - A claim runs for 10 seconds to one hour. A scope has at most 100 at once. A
    claim is renewed at most every 5 seconds (B-8).
  - An agent that asks for a key it holds itself is refused like any other: two
    processes of one client are two contenders. Renewing, releasing and guarding
    take the token and the holder's client id, and both must be right.
  - Of the claims that ended, a scope keeps the 1000 that ended last. A key
    without a row starts at the time of day in seconds. No key changes hands twice
    in one second, so a token from before is always lower, also after the scope was
    erased.
  - That rests on the clocks of the nodes. It holds while they agree to within
    the time a dropped or erased key stays untaken. If a node's clock is behind by
    more, the key can start at a token it had before. The guard asks for the same
    client and the same token, so a stale holder passes it only when its own
    client holds the key again under exactly that token. A key that keeps its row
    does not depend on the clock for its token.
  - *Open item, not built:* one row per scope could keep the highest token its
    dropped claims had, and a key without a row would start above it. That removes
    the assumption for dropped keys. After an erasure it would stay, unless that
    number outlived the scope.
  - The guard goes into the transaction of the write. When the claim does not hold
    it adds a row without a token, which the schema refuses, and the transaction
    with it.
  - A key is free text and may hold content. It enters no Decision, and it is
    erased with the scope.
- **D-8 (2026-12-24, build, the claim routes).** `POST`, `PATCH`, `DELETE` and
  `GET` all answer at `/claims`. The key travels in the body, also for `DELETE`,
  because it is free text and a path is what proxies log. No refusal repeats it.
  - The holder is the client id of the token that was presented, never a name in
    the request. A request without a client takes no claim.
  - The 409 for a held key is a problem document (020 B-7) with two more members,
    `holder` and `expires`. A client that no longer holds its claim gets 409
    `claim_lost`. A bound of B-8 answers 429.
- **D-9 (2026-12-24, build, which routes take a claim).** `POST /capture` and
  `PATCH /memories/{id}` take an optional `claim`, its key and its token, in the
  scope that is written to. The guard of D-7 goes into the transaction that
  stores the row, so a claim that ended or passed on leaves the scope as it was,
  and the answer is 409 `claim_lost`.
  - Each candidate of a capture is a transaction of its own (020 B-4). A claim
    lost midway refuses the rest, and what was stored before it stays.
  - What the gate refuses is answered and recorded as without a claim. It stores
    nothing for a claim to guard, and a lost claim must not hide a refusal from
    the ledger.
  - Not covered yet: erasing a memory, the MCP tools, and review and promotion.
- **D-10 (2026-12-24, build, the working notes).** `working` is a fourth scope
  kind, named by a work key, and its notes are in `working_memory`, never in
  `memory`. Recall, the indexes, the embedding queue, curation and export read
  `memory`, so none of them can meet a note (B-6, FR-003, FR-004). The store
  refuses a memory in a working scope and a note in any other.
  - A note is a memory record that the gate admitted without reserve and that is
    a plain assertion. It lives for an hour unless its writer says otherwise, and
    a day at the most.
  - A read shows no expired note. A managed service removes the rows once a
    minute, over all scopes. A scope holds at most 200 live notes at once (B-8).
  - A working scope has no row in `scope`, because nothing is ever captured into
    it. Erasing it removes its notes and its claims at once.
- **D-11 (2026-12-25, the owner's decision of 2026-12-25, "035 scopes: declare
  both").** The native client `aicortex-cli` declares `coordination.read` and
  `coordination.write`, so that an agent on a deployment can ask for them. By 021
  D-14 every client that registers itself is granted both as well. They allow
  listing, taking, renewing and releasing claims in the scopes of the person who
  signed the client in, and reach no memory. `statecraft-cli` keeps
  `memory.write` alone.
- **D-12 (2026-12-24, build, the notes' routes and the agent list).** `POST` and
  `GET /working` write and read the notes of one work, and `DELETE /working/{id}`
  removes one early. They need the memory scopes (D-3). No other route takes a
  working scope, so promoting a note is a capture of its text (B-6).
  - The writer is the client id of the token, recorded as an `Agent` with the
    model the request names, a label of at most 64 bytes in which the gate's
    detectors find no secret. A request without a client writes no note.
  - A note the gate would hold for review is refused, because nobody reviews what
    is gone tomorrow. The refusal is recorded like any other (013 B-9).
  - A claim can be taken in a working scope: the claim routes take `work` in
    place of `scope`. A note can carry a claim (D-5).
  - `GET /agents` needs `coordination.read`. It lists the clients that took or
    renewed a claim, or wrote a note that is still there, in the last day. A claim
    keeps only who took it last, so an agent whose claims others took since is in
    the list by its notes alone. Agents
    that only captured memories are not in it: those routes keep their own actor
    rule (D-4).
- **D-13 (2026-12-26, build, tests only).** Four rules that no test showed now
  have one. No key changes hands twice in one second (D-7). A claim in a work is
  renewed and released there, and not the one of the same name elsewhere (D-12).
  `GET /agents` lists a client once, with the latest of its claims and notes, the
  latest first (B-1). A request without a client takes no claim and writes no note
  (D-8, D-12): it holds no scope either, so the gate of 020 B-3 refuses it before
  the route does. No code and no requirement changes.

## Verification

```verify:cli
cargo test -p aicortex-api --locked --test claims
```
