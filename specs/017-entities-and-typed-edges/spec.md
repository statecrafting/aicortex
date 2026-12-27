---
id: "017-entities-and-typed-edges"
title: "Entities and typed edges: a closed predicate vocabulary, derived facts that never outrank their source"
status: approved
kind: "kernel"
domain: "memory"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 1
depends_on:
  - "016-vector-index-and-scan"
establishes:
  - "crates/aicortex-graph/Cargo.toml"
  - "crates/aicortex-graph/src/lib.rs"
  - "crates/aicortex-graph/src/entity.rs"
  - "crates/aicortex-graph/src/resolve.rs"
  - "crates/aicortex-graph/src/edge.rs"
  - "crates/aicortex-graph/src/vocabulary.rs"
  - "crates/aicortex-graph/src/extract.rs"
  - "crates/aicortex-graph/src/walk.rs"
  - "crates/aicortex-graph/src/migrations.rs"
  - "crates/aicortex-graph/src/worker.rs"
  - "crates/aicortex-graph/src/preflight.rs"
  - "crates/aicortex-graph/tests/common/mod.rs"
  - "crates/aicortex-graph/tests/extract.rs"
  - "crates/aicortex-graph/tests/worker.rs"
  - "crates/aicortex-store/src/graph_tables.rs"
  - "crates/aicortex-store/tests/graph_erasure.rs"
  - "crates/aicortex-graph/tests/resolve.rs"
  - "crates/aicortex-graph/tests/edge.rs"
  - "crates/aicortex-graph/tests/limits.rs"
  - "crates/aicortex-graph/testdata/extraction/"
  - "apps/aicortex/src/graph_preflight.rs"
  - "apps/aicortex/src/graph_service.rs"
  - "apps/aicortex/tests/graph.rs"
  - "crates/aicortex-api/tests/entities.rs"
extends:
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "016-vector-index-and-scan", unit: "crates/aicortex-index/tests/text.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/lifecycle.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/worker.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding_process.rs", nature: additive }
  - { spec: "031-conversation-and-archive-imports", unit: "crates/aicortex-ingest/src/sources/vault.rs", nature: additive }
  - { spec: "031-conversation-and-archive-imports", unit: "crates/aicortex-ingest/tests/sources.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/tests/portable/import_edges.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/import_graph.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/entities.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/Cargo.toml", nature: additive }
summary: >
  Similarity alone answers "what looks like this", not "what do I know about
  this person". Entities give recall a second axis: people, projects,
  organizations, places, and artifacts, resolved to canonical records with
  aliases, connected by typed edges from a closed vocabulary. Every entity
  and every edge names the memory it was derived from and the extractor
  version that produced it, and a derived assertion never outranks the
  memory it came from. Extraction is a job on the same outbox as embedding,
  so it inherits the retry and dead-letter discipline rather than inventing
  its own.
---

# 017: Entities and typed edges

## 1. Purpose

The predecessor's users built entity wikis, typed reasoning edges,
authorship edges, and provenance chains on top of a flat table, which is
evidence that the flat table was not enough
(`openbrain://valued-capabilities`). Those capabilities belong in the core,
because a graph built by six independent forks is six graphs.

The risk of putting a model-driven extractor in the core is that inferred
structure starts to look like recorded fact. This spec keeps the two
separable at every point: an entity or edge is derived, carries its source
and extractor, and is always weaker evidence than the memory it came from.

## 2. Territory

The `aicortex-graph` crate and the `entity`, `entity_alias`, `edge`, and
`mention` tables. Extends 012's migration list and 015's worker, which
gains an extraction job kind.

## 3. Behavior

- **B-1 (entity).** `Entity { id, scope, kind: EntityKind, canonical:
  String, aliases: Vec<String>, first_seen, last_seen, mention_count }`.
  `EntityKind` is closed: `Person`, `Organization`, `Project`, `Place`,
  `Artifact`, `Concept`, `Event`. An entity belongs to exactly one scope.
- **B-2 (resolution).** A mention resolves to an entity by exact alias
  match, then by normalized-form match, then by embedding similarity above
  a high threshold within the same kind. Below the threshold a new entity
  is created. Resolution is never destructive: merging two entities is an
  explicit operation that records both prior ids and is reversible for a
  retention window.
- **B-3 (mention).** `mention(memory_id, entity_id, byte range, confidence,
  extractor)` links a memory to an entity at a position, so recall can show
  why an entity matched.
- **B-4 (edge).** `Edge { id, scope, subject: EntityId, predicate:
  Predicate, object: EntityRef, derived_from: Vec<MemoryId>, confidence,
  extractor, valid_from, valid_until, status }`. `EntityRef` is another
  entity or a literal.
- **B-5 (closed vocabulary).** `Predicate` is a closed enum with a stable
  string form: `works_on`, `works_at`, `member_of`, `located_in`,
  `authored`, `depends_on`, `part_of`, `related_to`, `prefers`,
  `decided`, `caused`, `supersedes`. An extractor that proposes an unknown
  predicate has its edge rejected and counted, not stored as free text. A
  new predicate is a migration and a spec amendment, which is what keeps
  the graph queryable.
- **B-6 (derived, never authoritative).** Every edge and entity records
  `derived_from` and `extractor`. Retrieval treats an edge as a routing
  hint that surfaces memories, never as an answer in itself: the result of
  a graph walk is a set of memories with the path that reached them, and
  the memories carry their own trust class (constitution IX).
- **B-7 (extraction as a job).** Extraction runs on the outbox alongside
  embedding, idempotent per `(memory_id, extractor_version)`, with the same
  backoff and dead-letter behavior. Re-extraction with a new version
  supersedes the prior version's edges for that memory rather than
  duplicating them. A re-extraction that finds no entity changes nothing: what
  an earlier version found stays, and retiring it is curation's to do, under
  the valve and the hold of 034 (amended 2026-12-24, D-16).
- **B-8 (the extractor).** The default extractor is deterministic and
  local: pattern and gazetteer based for people and projects seen before,
  plus the entities already known in the scope. A model-based extractor is
  a configured alternative that runs through the governed egress facade and
  is subject to the same manifest ceiling as remote embedding. Its output
  passes the same vocabulary check and the same confidence floor.
- **B-9 (walk).** `neighbors(entity, depth, filter) -> Vec<(MemoryId,
  Path)>` with a bounded depth (default 2) and a bounded fan-out per hop.
  A walk is always bounded and always returns its path, which becomes part
  of the recall trace.
- **B-10 (contradiction is surfaced, not resolved).** Two edges with the
  same subject and predicate and different objects, both active and
  overlapping in validity, are recorded as a contradiction and surfaced to
  the review queue (023). The system does not silently pick a winner.
- **B-11 (a name goes with its last memory; added by D-12).** A name, an alias,
  or an edge's literal is text a memory contained. When an erasure leaves no
  memory that is not erased stating it, that text is removed in the same
  transaction. A memory states a name when one of its mentions of the entity,
  or of the entity that absorbed it, says exactly that, or is a wiki link that
  holds it (031 B-5); only a concept is named by a link. A name that the erased
  memory does not hold stays. A proposal whose range does not say its surface
  in this way is not stored. In a run that holds a scope to the rules in force
  (014 B-12), a name goes when no remaining memory states it (D-23).
  What stays is the row: its id, kind, times and status, so that an edge, a
  merge or a trace still resolves. An entity whose name goes takes a remaining
  alias as its name: the one that most memories still state, counted to one
  hundred, and among equals the first in byte order; with none left its name
  is empty. An entity's vector is the embedding of the
  text around one mention (D-4) and does not say which, so it goes when any
  memory that mentions the entity is erased. The next mention that has an
  embedding gives the entity a new one, and until then the entity is matched by
  its names alone; the vector is used for nothing else. Extraction and
  resolution never match a removed name.

## 4. Functional requirements

- **FR-001.** Over the committed extraction fixtures, entities and edges
  match the recorded expectation exactly, including the rejected unknown
  predicate.
- **FR-002.** Two memories mentioning the same person under two aliases
  resolve to one entity, and a third mentioning a different person of the
  same name above the threshold does not.
- **FR-003.** Re-extraction with a bumped version supersedes the prior
  edges for that memory and leaves the count unchanged.
- **FR-004.** A walk of depth 2 from an entity returns memories with a
  path, respects the fan-out bound, and terminates on a cyclic graph.
- **FR-005.** Two contradicting edges produce exactly one contradiction
  record and neither is deleted.
- **FR-006.** Erasing a memory (014 B-7) removes its mentions and reduces
  the `derived_from` of its edges; an edge whose last source is erased is
  marked `origin_erased`. No table then holds a name, alias or literal that
  only erased memories stated, or a vector taken from one (B-11).

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-graph --locked` passes.
- **AC-2.** `aicortex preflight` reports entity and edge counts per scope
  and the extraction dead-letter count.
- **AC-3.** Tests in `aicortex-store` prove FR-006's second half over a scope
  with names that several memories state and names that one states: over an
  entity that loses its name and keeps several aliases, over a merge that was
  reversed, and over a cascade (added by D-12).

## 6. Out of scope

Ranking and how graph proximity is weighed against similarity (018). The
review queue that resolves contradictions (023). A general-purpose query
language over the graph, which no consumer needs.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** The predicate vocabulary is closed. A
  free-text predicate is unqueryable in practice: the predecessor's typed
  edge recipes each invented their own strings and no two were joinable.
  Adding a predicate is deliberately a small amendment.
- **D-2 (2026-09-03, this spec).** The default extractor is deterministic
  and local. A model-based default would make every capture an outbound
  call, contradicting 015 D-1 and the privacy boundary.
- **D-3 (2026-11-24, build).** Resolution is scoped to the mention's kind at
  every step, so a `Project` and an `Organization` of one name stay two
  entities. B-2 and FR-002 read together say that a same-name mention is
  the same entity (exact alias) and that a different person is not; the
  build reads "a different person of the same name above the threshold" as
  a different person with a similar name whose context falls below the
  threshold (cosine 0.92, `SIMILARITY_THRESHOLD`). A true homonym with an
  identical surface resolves to one entity and is separated by an explicit
  split, which is out of scope here; a missed merge is cheaper than a wrong
  one.
- **D-4 (2026-11-24, build).** The vector for step three of B-2 is the
  embedding of the chunk covering the mention, at the active model
  revision, read from the table 015 writes; no provider is called. An
  entity stores the vector of its first mention with the model, revision,
  width, and normalization, and a query compares only against the same
  four. A memory without an embedding yet resolves by alias and normalized
  form only.
- **D-5 (2026-11-24, build).** Extraction jobs are staged by a scheduling
  pass over live memories without an `extraction` row at the extractor's
  version, and drained by their own worker, under processor
  `extract.r{version}` in the same Rahi namespace as embedding. The
  embedding worker is not changed, so the declared `extends` edge on
  `crates/aicortex-embed/src/worker.rs` is not exercised by this build; a
  version bump reaches existing memories through the same pass.
- **D-6 (2026-11-24, build).** B-10 is applied literally: two active edges
  with one subject and predicate, different objects, and overlapping
  validity are a contradiction for every predicate. Per-predicate
  cardinality is a later amendment.
- **D-7 (2026-11-24, build).** The tables are created by `aicortex-store`
  (migration 11, not additive), beside 015's and 016's, because erasure
  lives there. `derived_from` is the `edge_source` table. `mention_count`
  is computed, never stored. A merge marks the absorbed entity and every
  read follows the pointer one hop; nothing is moved or deleted, the
  reversal window is 30 days, and an entity that absorbed others cannot
  itself be merged. Confidence is an integer in permille with a floor of
  500, because float arithmetic is denied outside the index and recall
  crates. A superseded edge keeps its source rows; erasing the last of them
  marks it `origin_erased` like any other edge.
- **D-8 (2026-11-24, build).** Landing is split. This change delivers the
  crate, the schema, extraction, resolution, the walk, contradiction
  records, and erasure (FR-001 to FR-006, AC-1). AC-2 (the `app.graph`
  preflight check and the extraction service in the cell) and the
  `GET /entities` routes of 020 D-3 follow in a second change on top of 020,
  so this spec stays `in-progress` until then.

- **D-9 (2026-11-25, build).** The entity routes are mounted under
  `memory.read` like the other reads, and a scope the caller cannot reach is
  the same 404 as everywhere (020 D-4). Entity names come from stored text, so
  both responses carry 019's framing statement beside them and a `derived:
  true` marker; a walk returns memory ids and their paths and never a body,
  which leave only through the envelopes of `/memories`. The listing cursor is
  the last entity id, unsigned, because it only positions a read inside a
  scope the caller already owns. `neighbors` of an id absent from the scope is
  a 404. The wire types live in `entities.rs`, not `dto.rs`, so 020's `dto.rs`
  is untouched; `aicortex-api` gains the dependency on `aicortex-graph`.
- **D-10 (2026-11-25, build).** The cell runs one `extraction-worker` managed
  service, always on, because the default extractor is local and opens no
  socket (D-2). Each pass stages jobs for every scope (`schedule_deployment`,
  100 memories per scope) and drains one batch; it pauses two seconds when
  idle and five after an error, and returns `Ok` only on shutdown. The
  `app.graph` check warns on a dead letter or an open contradiction, and on a
  partial read, and fails only when the store cannot be read. AC-2's report is
  the check's verdict line and its report lines, deployment totals in the
  verdict and one line per scope.

- **D-11 (2026-11-26, spec 056 build).** `serde_json` moves from this crate's
  `[dev-dependencies]` to `[dependencies]` (the workspace entry is unchanged):
  spec 056's entity page decodes the stored memory record of a mentioning
  memory, exactly as `aicortex-store` does for a read. No requirement of this
  spec changes.
- **D-12 (2026-12-23, amendment and build, the owner's decision of 2026-12-23,
  decisions item 128).** B-11 and AC-3 are added and FR-006 extended: erasing a
  memory removes the names and values no remaining memory states (constitution
  XIII). The row stays for the reason 014 D-1 keeps a
  memory's tombstone. A mention keeps a byte range and no text, so the erasure
  reads what the remaining mentions say from their memories. It runs where every
  write waits, so it passes over a mention that cannot state the name before it
  reads the memory, stops at the first that states it, and fixes the order of
  its joins. It needs no new column. Measured on one machine, on the store, in
  an optimised build, the removal of names adds most in two cases. For a
  concept with a short name and 20,000 mentions, an erasure took 260 ms instead
  of 15 ms: a link can hold the name in any longer range, so each memory is
  read, and the time grows with the mentions. Another entity took at most 125
  ms, when the name is as long as the other names. A cascade of 500 memories,
  the cap (014), took 280 to 320 ms and 220 to 230 ms without B-11, so there
  the cap is what costs. Rahi's maintainers advise less than 100 ms for one
  apply, well inside the engine's election timeout of 250 to 500 ms; it is
  guidance and not yet a Rahi spec. These cases exceed it. A smaller cascade
  batch, or forgetting names as work after the erasure, would bring them under
  it if that is ever needed. A memory
  whose record does not read states nothing, so it cannot stop an erasure. A
  mention that matches an entity stages its alias every time, because an
  erasure can remove the alias after resolution read it. Rejected: a column
  naming the memory a vector came from, which needs a migration to spare an
  entity one missing vector. The repair verb the same decision asks
  for is 014's and has its own change.
- **D-13 (2026-12-23, build, dropped mentions are counted).** A mention that
  is not stored because its range does not say its surface (B-11) is counted,
  like a rejected edge: per drain in the worker's report, per memory and
  extractor version in `extraction.dropped_mentions`, and per scope in
  `aicortex preflight`. The shipped extractors give none. An extractor that
  changes the case or the spaces of a name would lose every such mention, and
  this is where it shows. A second name for one range is not counted. The
  column is an additive migration (046 B-2).
- **D-14 (2026-12-24, build, the owner's decision of 2026-12-23, decisions item
  128).** New entities and new edges get random ids. Nothing needs these ids to
  be repeatable: a claim commits once, a mention finds an entity by its name,
  and the table allows one active edge per fact. A run does not make an edge
  again that it made earlier for the same memory and version, even when that
  edge has ended since. The inserting statement decides both cases, so runs that
  plan the same fact at the same time all commit, and each memory becomes a
  source of the one edge. A name that got an entity since a run looked for it
  stops the run's transaction, and the run reads again. Runs of one version do
  not overlap, but two versions can, and so can an import. The ids of merges are
  still made from the ids of the two entities and the time, and those of
  imported rows from the archive's digest and the original ids (042).
- **D-15 (2026-12-24, build).** An extractor can fail: `Extractor::extract`
  returns a `Result`, and an error takes the job to the retry and dead letter of
  B-7, while what an earlier version found stays.
- **D-16 (2026-12-24, amendment and build, the owner's decision of 2026-12-24,
  "017 empty: keep the old").** A re-extraction that found nothing used to
  remove a memory's mentions and end its edges. Finding nothing is no proof that
  nothing is there (034 B-12), so it now leaves both as they are. The run is
  recorded, so the same version does not read the memory again, and a later
  version that finds something replaces them as before.
  - Empty means that no mention can be stored: the extractor gave none at or
    above the floor, or every one was dropped (D-13). An edge needs a mention of
    its subject, so an empty run has no edge either.
  - A run that finds a name and no edge is not empty. It ends the earlier
    version's edges, as B-7 says.
- **D-17 (2026-12-25, build, tests only).** `tests/limits.rs` holds the
  conditions that rules of this spec turn on and that no test showed from both
  sides: the retry of B-7, the names the extractor is told (B-8), the threshold,
  kind and model of the last step of B-2, a fact another memory still states
  when a new version reads one of its memories (B-7), each condition of a
  contradiction (B-10), a walk after a merge and an absorber that is not merged
  (D-7), the bounds of a walk (B-9), one name in two scopes (B-1), and a memory
  erased while it is being read (FR-006). No code and no requirement changes.
- **D-18 (2026-12-25, build, a dead letter holds up no other memory).** The
  scheduling pass of D-5 takes the first memories, by id, without an
  `extraction` row, and a job that is a dead letter never writes one. So the
  dead letters of a scope took places in every pass, and as many of them as a
  pass stages (100, D-10) took all: later memories got no job, against B-7. The
  pass now leaves out a memory whose job at the extractor's version is a dead
  letter. A job that still waits keeps its place. Leaving those out
  too would let every pass queue the next memories while the first still wait,
  until a whole scope is queued; as it is, a scope has about one pass of jobs.
  A dead letter is still warned of (D-10) and is not tried
  again at that version; a newer version tries the memory afresh.
- **D-19 (2026-12-25, build, names after a memory is read again).** When a new
  version of the extractor reads a memory again, it replaces the memory's
  mentions (B-7). B-11 now holds there as it does in an erasure: a name goes
  with the last mention that states it. One that is found again stays with the
  entity that had it, also when another has absorbed that entity, and an entity
  stays shown under the same name while it has it. The entity's row and id stay.
  - As in an erasure, the vector of an entity that the memory mentioned goes, and
    the next mention that has an embedding gives it a new one.
- **D-20 (2026-12-26, build, a contradiction follows a merge).** D-7 says that
  every read follows a merge, but the check of B-10 compared the ids an edge
  holds. After a merge, a new fact about the survivor was not held against the
  facts of the entity it absorbed, and one fact told of both ids was recorded as
  a contradiction. The check now takes a merged entity as the one that absorbed
  it, on both ends of an edge. `edges_of` gives the same for either id.
  - **An import** (042 D-35) checks its edges as B-10 does, in its own statement,
    and makes its merges first. It had the same defect and has the same change.
  - **Limit.** The check runs when an edge is added. A merge adds none: it does not
    search the two entities' existing facts, so two that come to disagree by it are
    recorded when another fact arrives, and a reversal withdraws nothing. A test
    pins this. It is owed when a merge gets a route or a worker of its own; none
    makes one today but an import.
  - The warning of an open contradiction in `app.graph` now has a test.
- **D-21 (2026-12-26, build, two merges at once).** D-7 says that an entity that
  absorbed others cannot itself be merged, which keeps every pointer one hop
  long. `merge` checked that before its transaction, so two merges at once could
  both pass and make a chain. The transaction now checks it too, and the later
  one is a conflict. An import already did (042 D-30).
- **D-22 (2026-12-26, build, the merge's transaction can be staged).**
  `stage_merge` holds the transaction of `merge`, unchanged, so that a test can
  commit another merge between what was read and what is decided. It shows each
  of the three conditions refused there: the survivor is merged, the absorbed
  one is merged, or it has absorbed another. No requirement changes.
- **D-23 (2026-12-27, amendment, the owner's decision of 2026-12-27).** The last
  sentence of B-11 is added. Such a run is not the erasure of one memory, so it
  asks only whether a remaining memory states the name. It is built with 014
  D-35, and `implementation` stays `complete`.
- **D-24 (2026-12-27, build, a dead letter that an operator puts back).** It is
  tried again at the same version, and its attempts count from then (043 D-14).
  The scheduling pass still leaves dead letters out (D-18). No requirement
  changes.

## Status

- **2026-11-25.** `implementation: complete`. FR-001 to FR-006 and AC-1 hold
  from the first change (D-8). AC-2 holds: `aicortex preflight` prints
  `app.graph` with entity and edge counts per scope and the extraction
  dead-letter count (`apps/aicortex/tests/embedding_process.rs` runs the real
  binary; `tests/graph.rs` covers per-scope counts, the dead-letter warning,
  and the extraction service staging, extracting, and returning on shutdown).
  The `GET /entities` routes of 020 D-3 are mounted and tested in
  `crates/aicortex-api/tests/entities.rs`.

## Verification

```verify:cli
cargo test -p aicortex-graph --locked
```
