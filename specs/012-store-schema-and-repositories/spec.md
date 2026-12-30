---
id: "012-store-schema-and-repositories"
title: "Schema and repositories: versioned migrations, scope in the predicate, counters instead of scans"
status: approved
kind: "kernel"
domain: "memory"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: critical
wave: 1
depends_on:
  - "011-memory-model"
establishes:
  - "crates/aicortex-store/Cargo.toml"
  - "crates/aicortex-store/src/lib.rs"
  - "crates/aicortex-store/src/migrations.rs"
  - "crates/aicortex-store/src/memory_repo.rs"
  - "crates/aicortex-store/src/provenance_repo.rs"
  - "crates/aicortex-store/src/scope_repo.rs"
  - "crates/aicortex-store/src/counters.rs"
  - "crates/aicortex-store/src/cursor.rs"
  - "crates/aicortex-store/tests/schema.rs"
  - "crates/aicortex-store/tests/repo.rs"
  - "crates/aicortex-store/tests/common/"
  - "apps/aicortex/tests/migrate.rs"
  - "apps/aicortex/src/notification_service.rs"
  - "apps/aicortex/tests/notifications.rs"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding.rs", nature: additive }
  - { spec: "043-packaging-and-operations", unit: { kind: section, file: "docs/operations.md", anchor: "operations" }, nature: additive }
constrains:
  - { flavor: invariant-freeze, unit: "crates/aicortex-store/src/memory_repo.rs", note: "every statement carries a scope predicate; no post-filtering" }
summary: >
  The tables and the only code allowed to touch them. Schema arrives as an
  ordered list of rahi migrations with versions, never as SQL a user pastes
  from a guide. Every repository call takes a scope and puts it in the SQL,
  so an unscoped read is not expressible. Aggregates are maintained
  counters updated in the writing transaction, because the predecessor's
  statistics call read every row's metadata into memory. Listing is
  keyset-paged; there is no offset pagination and no unbounded select.
---

# 012: Schema and repositories

## 1. Purpose

Two of the predecessor's defects were properties of its persistence layer
rather than of its ideas. It had no migrations at all: the schema was SQL
pasted from a document, so every deployment was a different shape and every
later extension had to guess the prior state (`openbrain://no-schema-management`).
And its statistics endpoint loaded every row's metadata to count things
(`openbrain://stats-loads-everything`). Both are cheap to prevent at the
start and expensive to fix once data exists.

The third defect was structural: functions ran as the database service role
and bypassed row security entirely, so isolation depended on every call
site remembering to filter (`openbrain://service-role-everywhere`). This
spec answers that with a repository API in which the scope is a parameter of
every call, not a condition someone might append.

## 2. Territory

The `aicortex-store` crate: the migration list, the repositories, the
counters, and the cursor. It is the only crate that writes SQL against the
memory tables, with one exception (amended 2026-12-26, D-11): `aicortex-curate`
updates rows of `memory` that exist. Later specs that add tables (embeddings,
entities, edges, ingest state) own their own migrations and repositories and
declare an `extends` edge on `migrations.rs` to register them in order.

## 3. Behavior

- **B-1 (migrations).** `migrations() -> &'static [rahi_store::Migration]`,
  each with a monotonic `version`, a stable `name`, and idempotent SQL.
  They are run by rahi's `migrate` verb, never at boot; `serve` refuses to
  start behind the schema and says which command to run (`rahi://030`).
  A migration is never edited after it ships: a mistake is a new
  migration.
- **B-2 (tables).** `memory` (the record of 011, one row, body inline),
  `provenance` (one row per memory, with `derived_from` as a child table
  `memory_derivation`), `scope` (owner subject, kind, key, created), and
  `scope_counter` (per scope, per kind, per status). `memory` carries
  `scope_id`, `status`, `kind`, `trust`, `created`, `updated`, a
  `fingerprint` (see 014), and `schema_version`. Indexes: `(scope_id,
  status, created desc)`, `(scope_id, fingerprint)` unique among non-erased
  rows, and `(status, updated)` for the curators.
- **B-3 (scope in the predicate).** Every repository method takes a
  `&Scope` and emits `WHERE scope_id = ?` in the statement. There is no
  method that returns memories across scopes, and no method that takes a
  raw SQL fragment from a caller. A test greps the crate for a `SELECT`
  against `memory` without `scope_id` in the same statement and fails on a
  match.
- **B-4 (write path).** `MemoryRepo::insert(txn, &Memory, &Provenance,
  &Outbox work)` appends every statement to one rahi `TxnBuilder`, so the
  memory, its provenance, its derivation rows, its counter updates, and its
  outbox row commit together or not at all (constitution XI). The
  repository never opens its own transaction and never calls `execute`
  directly on a path that also stages outbox work.
- **B-5 (read consistency).** Reads that decide admission or uniqueness use
  `query_consistent`; list and detail reads use `query` on the local
  replica. Every call site states which and why in a comment, per rahi's
  store discipline.
- **B-6 (counters, not scans).** `scope_counter` is updated in the same
  transaction as the row that changes it. `stats(scope)` is a bounded read
  of that table. No aggregate in this system is computed by reading bodies,
  and a test asserts `stats` issues exactly one statement whose plan
  touches only the counter table.
- **B-7 (keyset paging).** `list(scope, filter, Cursor)` orders by
  `(created desc, id desc)` and pages by the last seen pair. `Cursor` is an
  opaque, signed, base64url string carrying the pair and the filter hash,
  so a cursor cannot be replayed against a different filter or scope.
  Offset paging does not exist.
- **B-8 (body size).** A body larger than the configured ceiling (default
  64 KiB of text and title together, amended 2026-12-26, 068 D-9) is rejected by the gate (013) before reaching here;
  the repository asserts the ceiling again and returns
  `Error::Validation`, because a second check at the storage boundary costs
  nothing and catches a future caller that bypassed the gate.
- **B-9 (no cross-scope join).** Scopes are isolated in SQL. A future
  sharing feature is a spec that adds an explicit grant table and its own
  predicate; it is not a relaxation of B-3.

## 4. Functional requirements

- **FR-001.** Against rahi's single-voter test harness: `migrate` from
  empty applies every migration in order and reports the final version;
  running it twice is a no-op.
- **FR-002.** An insert of a memory, its provenance, two derivation rows,
  a counter update, and an outbox row commits atomically; a forced failure
  on the last statement leaves no trace of the first.
- **FR-003.** A read for scope A never returns a row of scope B, asserted
  over a fixture with two scopes and identical content.
- **FR-004.** `list` over 5000 rows returns every row exactly once across
  pages, with no duplicates at page boundaries when a concurrent insert
  lands.
- **FR-005.** A cursor from filter X is rejected when presented with
  filter Y.
- **FR-006.** `stats` cost does not grow with the number of memories,
  asserted by statement count and by plan inspection.
- **FR-007.** The B-3 grep test fails when an unscoped `SELECT` is added.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-store --locked` passes.
- **AC-2.** `aicortex migrate` on an empty data directory reports the
  expected schema version, and `aicortex serve` against a stale directory
  refuses with the rahi stale exit code.

## 6. Out of scope

Admission rules (013), lifecycle transitions (014), and every table owned
by a later spec: embeddings (015), the vector index (016), entities and
edges (017), ingest state (030), review queue (023).

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Bodies live inline in the `memory` row
  rather than in a separate table. The ceiling is small, the row is almost
  always read with its body, and hiqlite replicates statements, so a
  second table would double the statement count on the hot path without
  reducing the replicated bytes.
- **D-2 (2026-09-17, build session).** B-4 gives `insert` a `&Provenance`
  beside the `&Memory`, and the record of 011 carries its provenance
  inline, so two values could disagree about where one memory came from.
  The parameter is kept as B-4 writes it and a mismatch is
  `Error::Validation`: the row that is written is always the record's own.
  Rejected: dropping the parameter, which would change the signature B-4
  states; and writing the passed value, which would make it possible to
  store a memory whose row and record name different origins.
- **D-3 (2026-09-17, build session).** The `memory` row stores the record
  as its canonical serde JSON in a `record` column, plus one column per
  value a predicate, an index, or a counter needs (`scope_id`, `status`,
  `superseded_by`, `kind`, `trust`, `fingerprint`, `schema_version`,
  `body_bytes`, `created`, `updated`). Every column is projected from the
  record by one function in one statement, so the two cannot diverge, and
  the record is the only source of truth on read. This is not the
  predecessor's JSON bag (`openbrain://json-bag-schema`): that bag was
  free-form and its shape lived in a prompt, while this is the
  serialization of a closed type 011 already round-trips byte for byte.
  Rejected: a column per leaf field, which would need a hand-written
  mapping kept in step with 011 on every field it adds, would still store
  `Vec<MediaRef>` and the promotion as documents, and cannot rebuild a
  `Memory` at all, because 011 made the struct `#[non_exhaustive]` and
  left deserialization as the only way back to one from another crate.
- **D-4 (2026-09-17, build session).** The `fingerprint` column is
  computed here over the memory's kind and its body text as written. B-2
  names the column and says "see 014", and 014 owns `fingerprint.rs` and
  the normalization that goes into the digest; what 012 owns is the
  column, the partial unique index over the memories that still exist, and
  that a duplicate is refused at the storage boundary. 014 replaces the
  function and carries the migration that re-digests the existing rows.
  Rejected: leaving the column empty until 014, which would make the
  unique index of B-2 untestable and admit duplicates for a whole spec.
- **D-5 (2026-09-17, build session).** The cursor signing key is a
  parameter of `list`, not a field of the repository, and it is
  deployment-wide rather than per-process. A key minted at boot would
  refuse every cursor after a restart and every cursor issued by another
  replica, which is a correctness bug in a three-node deployment rather
  than a inconvenience. Where the bytes are custodied is the surface's
  business (spec 020); this crate owns only that a cursor without them
  cannot be minted or read.
- **D-6 (2026-09-17, build session).** `scope_id` is the SHA-256 of the
  owner, the kind's label and the key, separated by `0x1f`, rendered as
  lowercase hex, rather than a generated identifier. A writer therefore
  knows a scope's id without reading the scope table first, which is what
  lets the scope row, the memory and its outbox work be staged into one
  transaction (B-4). Rejected: a generated id, which would make the first
  capture into a scope two round-trips and a lost race.
- **D-7 (2026-09-17, build session).** Registering this crate's migrations
  with the cell (B-1) makes `Aicortex::migrations()` non-empty, and spec
  010 FR-003, as amended on 2026-09-13, states that `tests/cell.rs` "finds
  `Aicortex::migrations()` empty, which is schema version 0". That clause
  was true of a tree in which no crate owned schema, which 010 itself
  anticipated would change ("later specs extend this file additively as
  they add routes and migrations"). This session declared `extends` edges
  on `apps/aicortex/Cargo.toml` and `apps/aicortex/tests/cell.rs` and
  replaced the emptiness assertion with the property 010 B-1 states for
  this seam: the list is exactly the one the crates that own schema
  assembled, and its versions ascend. **010 FR-003's wording still says
  "empty" and wants a human amendment**; a driven session has no authority
  to amend a complete spec's acceptance, so the contradiction is recorded
  here rather than resolved there. Rejected: editing 010 FR-003, which is
  an amendment reserved to a human; and leaving the assertion, which would
  have made 010's own acceptance fail against the tree.
- **D-8 (2026-09-17, build session).** The `## Verification` block declared
  only `cargo test -p aicortex-store`, which cannot reach AC-2: the verbs
  AC-2 names live on the binary, and `CARGO_BIN_EXE_aicortex` exists only
  in that package's tests. `apps/aicortex/tests/migrate.rs` runs
  `first-boot`, then `serve` against the unmigrated store (exit 2), then
  `migrate` twice, and the block now runs it. A green command is not
  evidence for a criterion it does not exercise. The file is claimed by
  this spec rather than by 010, because it proves 012's acceptance.
- **D-9 (2026-09-25, owner work order; `$n` placeholders).** SQLite reads
  `$1` as a named parameter and numbers named parameters by their first
  appearance, while hiqlite binds positionally (rahi 045 D-23), so a
  statement whose `$n` first appear out of order binds the wrong values
  silently. The owner's work order of 2026-09-25 converts every statement
  that reuses a `$n`, or whose `$n` do not first appear in ascending order,
  to SQLite's explicit `?NNN`. Scan: every plain string literal in
  `crates/` and `apps/` holding a `$n` (35 literals: 24 in
  `crates/aicortex-store/src`, 11 in its tests), each checked for reuse and
  for first-appearance order. None was out of order; two reused a
  placeholder, `ADJUST_SQL` in `counters.rs` (`$4`) and `PARENTS_SQL` in
  `provenance_repo.rs` (`$1`). Because each reuse first appeared in order,
  both bound correctly and no stored data was affected; they are converted
  so the hazard cannot arrive with a later edit. `tests/schema.rs` gains
  `d9_no_statement_reuses_or_reorders_a_dollar_placeholder`, over the
  crate's sources with the FR-007 scanner, and
  `d9_the_check_refuses_the_statements_it_replaced`, which refuses both old
  texts. Rejected: converting every statement to `?NNN`, which changes 22
  correct statements for no behavioral gain.
- **D-10 (2026-10-30, test harness).** A store open that loses its port is
  retried. The fixtures choose ports by binding `127.0.0.1:0` and releasing
  the listener before hiqlite binds, so under a parallel run another socket
  can take the port in between and the open fails with `Address already in
  use`. `tests/common/mod.rs` routes every fresh open (`open`,
  `migrated_for_cell`, and `recover_snapshot`) through one helper that
  retries only that error, at most five attempts, each in a fresh directory
  on fresh ports, with the snapshot bytes placed again for a recovery.
  `apps/aicortex/tests/migrate.rs` reruns a whole scenario in a fresh data
  directory on fresh ports, at most five times, when a child or an
  in-process open reports the collision, because the ports are persisted in
  the deployment. A reopen of an existing node keeps its persisted
  addresses and is not retried. No requirement or acceptance criterion
  changes; rahi takes no port 0, so the fix stays in the test helpers.
- **D-11 (2026-12-26, amendment, the owner's decision of 2026-12-26, what
  curation writes).** Curation and review (034, 023) change memories in the
  transactions that settle their own tables, with statements of their own.
  `aicortex-curate` may update a row of `memory` that exists: its status, kind,
  trust, supersession, fingerprint, record and time of change. It inserts and
  deletes no row there, and it changes the counters through this crate's
  `Counters`. Every other crate writes to the memory tables through this crate.
  No code changes.
- **D-12 (2026-12-26, build, tests only).** Tests now hold three rules: no
  migration that shipped is edited (B-1), where the first eight were pinned
  before; a scope's id keeps its value (D-6); and a listing filtered by kind
  holds that kind alone (B-7). No requirement changes.
- **D-13 (2026-12-29, build, publishing what a write staged, B-4).** Every write
  stages a notice of itself in the chassis's outbox, and the application has to run
  the loop that publishes it (`rahi://012`). Nothing ran it, so the notices stayed in
  the table. The managed service `notifications` now runs `Outbox::drain`: when the
  cell starts, and then each minute, for notices of every kind, until none waits.
  - **At least once.** A notice is published and then removed. One that was not removed
    is published again by the next pass, and with several nodes two may publish the
    same one. It names a kind, a scope, a resource and a revision, and nothing that
    they hold; whoever gets it reads the store, so late or twice is safe.
  - **What piled up before** goes with the first pass.
  - **Nobody listens for them in this product today.** `GET /events` is fed by the
    node's own bus (020 B-6) and shows none of them. No correctness rests on them:
    consumers read the store.
  - **Seen from outside:** how many the last pass left, whether two passes in a row
    left the same first one, and the passes that failed, on `/metrics`; how many wait,
    in the preflight check `app.notifications`, which does not warn, because the table
    keeps no time. No requirement changes.
- **D-14 (2026-12-29, build, how often it is published, B-4).** This changes how often
  D-13 says that the service makes a pass: every 5 seconds and not each minute.
  - **Why.** A notice is a hint to look now. One that is a minute late is no better
    than looking each minute.
  - **The cost** while nothing waits is one consistent query every 5 seconds on each
    node. It reads at most one batch and writes nothing.
  - **What is left is counted once a minute,** in the pass of that moment, so an idle
    cell does not count every 5 seconds. Whether something is stuck is judged between
    two such counts: a failure that is over within the minute is only in the counter
    of failed passes. No requirement changes.
- **D-15 (2026-12-30, build, tests only, follows D-10).** A cluster of three test nodes is
  opened again as soon as one of them has lost its port. A node opens only once its cluster
  stands, so the other two wait without end, and the fixture waited for all three before it
  tried again. Each attempt has its own secrets: what it leaves running is let in by no other
  test's node. A test takes a port on purpose and gets its three nodes. No requirement or
  acceptance criterion changes.

## Verification

```verify:cli
cargo test -p aicortex-store --locked
cargo test -p aicortex --locked --test migrate
```
