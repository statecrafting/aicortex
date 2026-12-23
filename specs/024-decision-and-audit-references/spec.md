---
id: "024-decision-and-audit-references"
title: "One chain, referenced: decisions live in rahi's ledger and memories point at them"
status: approved
kind: "feature"
domain: "memory"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 2
depends_on:
  - "023-review-and-promotion"
establishes:
  - "crates/aicortex-store/src/audit.rs"
  - "crates/aicortex-store/src/decision_ref.rs"
  - "crates/aicortex-store/tests/audit.rs"
  - "crates/aicortex-curate/tests/history.rs"
  - "crates/aicortex-store/src/decision_outbox.rs"
  - "apps/aicortex/src/decision_outbox_service.rs"
extends:
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/capture.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/memories.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/review.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/promotion.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding_process.rs", nature: additive }
  - { spec: "017-entities-and-typed-edges", unit: "apps/aicortex/tests/graph.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/common/mod.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/tests/common/mod.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/tests/review.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/drive.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/tests/common/mod.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/tests/run.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
constrains:
  - { flavor: invariant-freeze, unit: "crates/aicortex-store/src/decision_ref.rs", note: "one chain per deployment; this product appends, never chains" }
summary: >
  There is exactly one hash chain in a deployment and it belongs to the
  chassis. This product appends Decisions to it and stores references to
  them; it never builds a second chain, and it never puts memory content
  into the one that exists. The audit view is a join: a memory's history is
  its lifecycle rows plus the decisions that reference it, rendered in one
  timeline. This also fixes the vocabulary, because the sibling product in
  this family has its own object called a ledger and two things called
  ledger in one deployment would be a permanent source of confusion.
---

# 024: Decisions and audit

## 1. Purpose

Three specs already append Decisions: the gate on refusal, the review queue
on resolution, and erasure. Without one place that says how, each would
invent its own record shape and its own retention story, and one of them
would eventually put a memory body into the chain, which would make erasure
impossible to honor (constitution XIII).

This spec also draws a boundary that matters across the family. `hqgit`'s
central object is a per-repository evidence DAG that it calls a ledger. The
chassis's decision chain is a different thing: an operational record of
governed choices in one deployment. This product uses the second and never
the first, and says so in its own vocabulary so that a shared deployment
cannot confuse them.

## 2. Territory

Two modules and one test in `aicortex-store`, plus a `decision_ref` table.

## 3. Behavior

- **B-1 (one chain).** Every Decision this product writes goes to rahi's
  ledger through its API. This repository contains no hash-linking, no
  parent-hash column, and no verification routine of its own; a grep test
  asserts it.
- **B-2 (the record shape).** A Decision carries the capability, the actor
  subject, the scope id, the affected memory or entity ids, a reason code
  from a closed enum, and an optional short justification supplied by a
  human. It never carries a memory body, a chunk, an embedding, or a
  reconstructible hash preimage of content.
- **B-3 (references).** `decision_ref(memory_id, decision_id, kind,
  created)` records the link in the application store, so a memory's
  audit history is a bounded indexed read rather than a scan of the chain.
  The chain remains the authority; the table is an index into it.
- **B-4 (the audit view).** `history(scope, memory_id)` returns a merged
  timeline: creation, merges, supersessions, corrections, promotions,
  demotions, quarantine transitions, and erasure, each with its decision
  id where one exists, ordered by time. It is served by the API under
  `GET /memories/{id}/history`.
- **B-5 (erasure and the chain).** An erased memory keeps its
  `decision_ref` rows and its tombstone, so the history remains readable
  and says what happened, while the content is gone. The chain is never
  rewritten, and `ledger verify` is unaffected by erasure.
- **B-6 (vocabulary).** In this repository the word ledger always means
  rahi's decision chain. The application never uses it for anything else,
  and documentation that mentions the sibling product's evidence DAG names
  it explicitly.
- **B-7 (no blocking append).** The request path never awaits a ledger
  append; failures are retried by the outbox and surfaced by preflight and
  metrics, per the chassis's discipline.

## 4. Functional requirements

- **FR-001.** A grep test asserts no parent-hash column, no chain
  verification, and no signing key handling exists in this workspace.
- **FR-002.** Every Decision emitted by the gate, the review queue, and
  erasure validates against the closed reason-code enum.
- **FR-003.** A Decision serialized from an erasure contains no substring
  of the erased body.
- **FR-004.** `history` for a memory with ten lifecycle events issues a
  bounded number of statements independent of the chain's length.
- **FR-005.** `aicortex ledger verify` passes after a suite that exercises
  every Decision-emitting path.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-store --locked --test audit` passes.
- **AC-2.** `GET /memories/{id}/history` returns the full timeline for a
  memory that was captured, merged, corrected, promoted, and erased.

## 6. Out of scope

The chain's implementation, sealing, and archive, which are the chassis's
(`rahi://013`, `rahi://014`). Cross-deployment attestation, which belongs
to the sibling product.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** A `decision_ref` index table rather
  than querying the chain by content. The chain is append-only and grows
  without bound, is sealed and archived, and is not indexed by application
  concerns; an index in the application store keeps the audit view cheap
  while leaving the chain authoritative.
- **D-2 (2026-11-26, build, migration 15).** The `decision_ref` table is
  migration 15, the next free version after 023's review tables (14), and is
  additive: an older binary never reads it. `EXPECTED_SCHEMA_VERSION` follows
  it. The table is keyed `(scope_id, memory_id, decision_id)` and its `kind`
  column is a closed set (`quarantine`, `review_admit`, `review_decline`,
  `review_acknowledge`, `promote`, `demote`, `lapse`, `erase`), which is what
  the history names an event by. A replay of the same Decision against the
  same memory is the same row.
- **D-3 (2026-11-26, build, the closed reason-code set).** B-2's enum is
  `ReasonCode` in `decision_ref.rs`: the gate's seven codes, the erasure
  codes (`subject_request`, `user_request`, `retention_policy`,
  `legal_hold_lift`, `review_reject`), the review and promotion codes, and
  `act_not_committed` for the refusing Decision that follows an act that did
  not commit. `append_decision` validates before it appends, and every
  emission site of the gate, the review queue and promotion calls it. Erasure
  validates the Decision it builds, in both its memory and scope forms, before
  it stages anything, so an `Authority::because` code outside the set makes the
  erasure refuse. A payload names a `scope`, a `reason_code`, no key that
  names content at any depth, and an optional `justification` of at most 280
  bytes. The reviewer's `reason` text on a review Decision predates this spec
  and is bounded by 023's own limit; it is not renamed here. (2026-12-23: since
  023 D-13 a review Decision carries the reason code only.)
  A Decision is validated before its act is staged. An erasure receipt that
  014 delivers after the commit is appended as recorded and never refused
  again, so a receipt written before this closed set existed still reaches
  the chain.
- **D-4 (2026-11-26, build, references commit with the act).** A reference is
  staged into the transaction that carries the act it records: the gate's
  quarantine with the memory row, review admit, decline and acknowledge with
  the item's close, promotion, demotion and lapse with the memory update, and
  erasure with the tombstone and the receipt. The gate's Decision id is
  derived from the candidate, so the reference is known before the Decision is
  appended; a failed append after the commit leaves an index row for a Decision
  the chain does not hold, which the chain, as the authority, resolves. Review
  decline and acknowledge now append the refusing Decision on a failed commit,
  as admit already did. A scope erasure writes no per-memory references,
  because its Decision names the scope.
- **D-5 (2026-11-26, build, what an erased history keeps).** B-5 keeps the
  tombstone and the references. Erasure also removes the memory's source log
  and derivation rows (014 B-7), so an erased memory's history lists its
  creation, the Decisions that referenced it, and the erasure, and no longer
  its merges or the memory it corrected. The history is one bounded statement
  over the memory row, the source log, the derivation rows and
  `decision_ref`, capped at 500 events with a `truncated` flag, and it reports
  how many statements it issued (FR-004).
- **D-6 (2026-11-26, build, where the route and its proof live).**
  `GET /memories/{id}/history` is in `aicortex-api`'s memory routes under
  `memory.read`, with the same scope resolution as `GET /memories/{id}`. AC-2
  needs promotion, which is 023's and sits above the API, so its test is
  `aicortex-curate/tests/history.rs`, which also runs the gate refusal, the
  review, promotion and erasure paths through FR-002 and FR-005. The gate's
  quarantine path is not reachable through the API (a capture's origin is
  always authenticated there), so its reference is staged by the same code
  but not exercised end to end.
- **D-7 (2026-11-26, build, B-7 is not delivered here).** B-7 asks that the
  request path never await a ledger append and that failures be retried.
  This build keeps each path's existing order (the gate and erasure append
  after the act commits; review and promotion append before it and refuse on
  failure) and adds no retry for Decisions. B-7 therefore remains open.

- **D-8 (2026-12-11, build, B-7 through a Decision outbox, owner
  direction).** The owner directed B-7 be built as an outbox. Supersedes
  D-7 for every path but erasure.
  - **Staging.** Each emission site (the gate's quarantine in capture, review
    admit, decline, acknowledge and contradiction, promotion, demotion and
    lapse, and an import's Decisions) stages its validated Decision into
    `decision_outbox` in the transaction that carries its act and its
    `decision_ref` row. The act and its Decision commit or roll back
    together, so the refusing `act_not_committed` Decision after a failed
    commit is no longer emitted; the code stays in the closed set, because
    chains written before this change hold it. A ledger outage no longer
    refuses an act. `append_decision` is removed.
  - **Table.** Migration `DECISION_OUTBOX_VERSION`, additive: `(scope_id,
    decision_id)` keyed, the serialized Decision, `pending`, `appended` or
    `dead`, attempts, next attempt and an error class label, never content.
  - **Delivery.** The `decision-outbox` managed service drains at most 100
    due rows per pass with `Ledger::append_once`, which lands a Decision in
    the chain exactly once by its id, so a crash between the append and the
    state update is safe. A failure backs off exponentially from 1 second to
    5 minutes; the twentieth failure, or a row that does not decode, marks
    it `dead`. Appended rows older than 7 days are pruned, 500 per pass. A
    scope erasure deletes the scope's `appended` and `dead` rows and keeps
    `pending` ones, which may carry the erasure's own Decision.
  - **Surfacing.** Preflight check `app.decision_outbox` warns on a dead row
    or a pending row older than 15 minutes; metrics
    `aicortex_decision_outbox_pending` and
    `aicortex_decision_append_failures_total`, and a drain pass that fails
    on the store counts in `aicortex_decision_outbox_errors_total`. The
    status read is the one cross-scope aggregate and returns counts and an
    age only.
  - **Left.** Erasure still delivers its receipt Decision on the request
    path (014 B-7's durable receipt, D-3); moving that delivery to a worker
    is 014's change. B-7 holds for every other path.

- **D-9 (2026-12-12, build, erasure's receipt through the outbox, owner
  direction).** D-8 left erasure's receipt Decision on the request path. The
  owner directed that the move land under this spec, with 014 staying
  `complete`. 014's destructive commit and its durable `erasure_receipt` row
  are unchanged (014 D-12), and the final Decision is still built from the
  journal's totals after that commit. What changes is the delivery: in one
  transaction the eraser stages that Decision into `decision_outbox` and
  marks the receipt `delivered`, which now means handed to the outbox, and
  the `decision-outbox` service appends it with `Ledger::append_once`. A
  crash between the destructive commit and the hand-off leaves the receipt
  ready and undelivered, and a retry of the same erasure hands it off, as a
  retry delivered it before. A retry after the hand-off returns the same
  `Erased` without touching the ledger. The receipt is staged as recorded,
  through `DecisionOutbox::stage_receipt`, without `validate_decision`,
  because a receipt written before the closed reason codes must still reach
  the chain (D-3). The request-path resident scan (`decision_resident`) is
  removed with the append it guarded, and with it the diagnostic
  `pinned_archive_failure_is_not_proven_absence`, whose subject it was;
  exactly-once delivery across sealing is now `append_once`'s guarantee,
  asserted by the rewritten archived-retry and concurrent-seal tests. A scope
  erasure still deletes the scope's `appended` and `dead` rows and keeps
  `pending` ones, so its own completion receipt survives. The public
  signatures of `erase` and `erase_scope` keep their `ledger` parameter.
  B-7 now holds on every path.

## Status

- **2026-12-12.** `implementation: complete`. B-7 holds on every path:
  erasure's receipt joined the outbox in D-9 (#192), the last path that
  appended on a request. AC-1: `cargo test -p aicortex-store --locked --test
  audit` passes (15 tests). AC-2: `cargo test -p aicortex-curate --locked
  --test history` passes, and
  `ac2_the_history_route_returns_the_full_timeline_of_a_memory` drives
  `GET /memories/{id}/history` through capture, correction, merge,
  promotion and erasure on a served cell.

## Verification

```verify:cli
cargo test -p aicortex-store --locked --test audit
```
