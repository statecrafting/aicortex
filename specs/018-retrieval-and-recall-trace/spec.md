---
id: "018-retrieval-and-recall-trace"
title: "Recall: four channels fused into one order, every result explainable, scope in the SQL"
status: approved
kind: "kernel"
domain: "retrieval"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: critical
wave: 1
depends_on:
  - "017-entities-and-typed-edges"
establishes:
  - "crates/aicortex-recall/Cargo.toml"
  - "crates/aicortex-recall/src/lib.rs"
  - "crates/aicortex-recall/src/query.rs"
  - "crates/aicortex-recall/src/channels.rs"
  - "crates/aicortex-recall/src/freshness.rs"
  - "crates/aicortex-recall/src/recall.rs"
  - "crates/aicortex-recall/tests/common/mod.rs"
  - "crates/aicortex-recall/src/fusion.rs"
  - "crates/aicortex-recall/src/trace.rs"
  - "crates/aicortex-recall/src/trace_store.rs"
  - "crates/aicortex-store/src/recall_trace_table.rs"
  - "crates/aicortex-store/tests/recall_trace.rs"
  - "apps/aicortex/src/search_surface.rs"
  - "crates/aicortex-recall/src/filter.rs"
  - "crates/aicortex-recall/tests/fusion.rs"
  - "crates/aicortex-recall/tests/channels.rs"
  - "crates/aicortex-recall/tests/trace.rs"
  - "crates/aicortex-recall/testdata/queries/"
extends:
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/reconcile.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/reconcile.rs", nature: additive }
  - { spec: "034-curation-workers", unit: "apps/aicortex/src/curation_service.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "apps/aicortex/tests/promotion_expiry.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/tests/portable.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/search.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/dto.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/lib.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/api.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/common/mod.rs", nature: additive }
  - { spec: "021-mcp-server", unit: "crates/aicortex-mcp/src/tools.rs", nature: additive }
  - { spec: "021-mcp-server", unit: "crates/aicortex-mcp/tests/tools.rs", nature: additive }
  - { spec: "016-vector-index-and-scan", unit: "crates/aicortex-index/src/lib.rs", nature: additive }
  - { spec: "016-vector-index-and-scan", unit: "crates/aicortex-index/src/scan.rs", nature: additive }
  - { spec: "016-vector-index-and-scan", unit: "crates/aicortex-index/src/text.rs", nature: additive }
  - { spec: "043-packaging-and-operations", unit: { kind: section, file: "docs/operations.md", anchor: "operations" }, nature: additive }
summary: >
  One query, four candidate channels (vector, text, recency, graph), one
  fused order, and a trace that explains it. Fusion is reciprocal rank with
  declared weights and an importance prior, chosen because it needs no score
  calibration between channels that do not share a scale. Every result set
  carries the query, the per-channel candidates and scores, the fusion
  arithmetic, and the reason each returned memory made the cut. A ranking
  that cannot be explained is not shippable, and an evaluation corpus (040)
  is the only way a weight changes.
---

# 018: Recall

## 1. Purpose

Retrieval is where a memory system is judged. The predecessor offered
cosine similarity with an optional JSON containment filter, which cannot
answer a query about a person, cannot prefer what is recent, and cannot say
why it returned what it returned. Its users responded by writing recency
boosts, trigram search, source filtering, and schema-aware routing
themselves.

This spec puts those in the core and adds the thing none of them had: a
trace. An unexplainable ranking cannot be debugged, cannot be evaluated,
and cannot be trusted by the person deciding whether to act on a memory.

## 2. Territory

The `aicortex-recall` crate. It reads through the repositories and the
index and writes nothing except a trace record when asked. It owns no SQL
against the memory tables.

## 3. Behavior

- **B-1 (the query).** `Query { scope, text, filter: Filter, k: usize,
  channels: ChannelSet, budget: Duration, explain: bool }`. `Filter`
  covers memory kind, trust class, status, actor kind, source, entity,
  and a time range. Filters are predicates in the SQL of each channel, not
  a post-pass (constitution VII and 012 B-3).
- **B-2 (channels).** Four, each returning at most `k * overfetch`
  candidates with a channel score: `Vector` (016 B-2, over the active
  revision), `Text` (016 B-5, BM25), `Recency` (a decay over `created`,
  bounded so it can surface but never dominate), and `Graph` (017 B-9,
  memories reached from entities mentioned in the query, scored by inverse
  path length). Channels run concurrently and each is subject to the
  shared budget.
- **B-3 (fusion).** Reciprocal rank fusion: a memory's fused score is the
  weighted sum over channels of `1 / (rank_constant + rank)`, multiplied by
  the decayed importance prior (011 B-9), with weights from configuration
  and a default set recorded in this spec. RRF is chosen because vector
  cosine, BM25, recency decay, and path length have no common scale and
  calibrating them would be a per-corpus tuning exercise that never
  converges.
- **B-4 (chunk to memory).** A memory's score is its best chunk's score
  (015 D-2), and the winning chunk's byte range travels with the result so
  a citation points at a sentence.
- **B-5 (the trace).** `RecallTrace { query_hash, filters, per_channel:
  Vec<ChannelTrace>, fused: Vec<FusedEntry>, weights, budget_used,
  truncated }` where `ChannelTrace` holds the channel's candidates, their
  raw scores, and their ranks. With `explain: false` the trace is still
  computed but summarized to per-channel counts and the winning reasons,
  because the cost of the full trace is memory, not work.
- **B-6 (persisted traces).** A trace may be persisted against a scope for
  later evaluation and debugging, keyed by `query_hash`, with a retention
  window and no memory bodies inside it: it holds ids, scores, and ranks.
  A persisted trace names no erased memory: a read never answers its id, and
  the stored trace loses it in a bounded pass after the erasure (added by D-13).
  Persistence is off by default and on for the evaluation corpus.
- **B-7 (status and quarantine).** Only `Active` memories are candidates.
  `Quarantined`, `Superseded`, `Expired`, and `Erased` are excluded in
  every channel's SQL. A caller may explicitly request superseded or
  expired rows, which is recorded in the trace, and may never request
  quarantined or erased ones.
- **B-8 (determinism).** For a fixed corpus, query, filter, weights, and
  clock, the returned order is identical across runs. The clock is
  injected, so recency is testable.
- **B-9 (budget).** The query budget is shared across channels. A channel
  that exceeds it contributes what it has, marked truncated, and the result
  set is marked truncated. Truncation is always visible in the trace and
  counted in metrics.
- **B-10 (weights change only with evidence).** The default weights are
  recorded here. A change to them, to the rank constant, or to the recency
  half-life requires an evaluation run (040) reported in the pull request.
- **B-11 (freshness signals; added 2026-10-25, D-3).** Every result set
  carries a `Freshness` block in its response metadata, so a client can
  tell the user that the store holds nothing recent about a subject
  without the server writing that sentence (`gbrain://gap-note`). It holds
  two lists. Per entity resolved from the query by the graph channel (017
  B-9): the entity id, the capture time of the newest `Active` memory that
  mentions it, and the count of such memories. Per source among the
  returned results and any source named in the filter: the source kind and
  reference as 011 records them, the capture time of the newest `Active`
  memory from that source, and the count. Both lists are computed in the
  caller's scope with the same status predicates as B-7, so an erased or
  quarantined memory never moves a newest time, and they ignore the
  query's time-range filter, because a gap is only visible against the
  whole scope. The block holds ids, kinds, times, and counts only: no memory
  body, entity name, alias, or generated sentence, which keeps it outside
  019's envelope (019 B-6) and inside the trace rule of B-6. Each list is
  bounded (default 16 entries) in a fixed order, newest time descending
  then id, and is marked truncated when cut. The newest times are read at
  the injected clock, so B-8 holds. The block is copied into the trace.

## 4. Functional requirements

- **FR-001.** Over the committed query fixtures, the returned order matches
  the recorded expectation exactly, with the injected clock.
- **FR-002.** Disabling a channel changes the order in the documented
  direction and never panics; enabling only one channel returns that
  channel's order.
- **FR-003.** A quarantined and an erased memory are absent from every
  channel's candidates, asserted per channel rather than only on the fused
  result.
- **FR-004.** A recall over a scope containing another scope's identical
  content returns nothing from the other scope.
- **FR-005.** The trace's fused arithmetic reproduces the returned order
  when recomputed from the per-channel ranks in the trace.
- **FR-006.** A budget of one millisecond over a large fixture returns a
  non-empty truncated result rather than an error.
- **FR-007.** A persisted trace contains no memory body, asserted by
  searching the serialized trace for a distinctive fixture token.
- **FR-008.** For a fixture entity that the graph channel resolves from
  the query text (B-11), whose newest mentioning memory ranks outside the
  top `k`, the `Freshness` block still reports that memory's capture time
  and the full count; erasing that memory moves the newest time back to
  the next one. A fixture entity that appears only in results and is not
  resolved from the query is absent from the per-entity list.
- **FR-009.** The serialized `Freshness` block of a fixture query contains
  no memory body, entity name, or alias, asserted by searching it for
  distinctive fixture tokens, and the block is byte-identical across runs
  at a fixed clock.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-recall --locked` passes, and it
  contains a test for each of FR-001 to FR-009, the freshness
  requirements FR-008 and FR-009 included.

## 6. Out of scope

How results are framed for a model, which is 019 and is a hard boundary on
this spec's output. Tool and API shapes (020, 021). Reranking with a second
model, which is deferred until evaluation justifies it. Query rewriting and
expansion, likewise.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Reciprocal rank fusion rather than
  normalized score blending. Blending requires per-corpus calibration of
  four incomparable scales and drifts as the corpus grows; RRF depends only
  on rank and is stable.
- **D-2 (2026-09-03, this spec).** The trace is always computed, and
  `explain` controls only its verbosity. A trace computed only on demand
  is a different code path from the one that produced the result, which is
  precisely when explanations start to lie.

- **D-3 (2026-10-25, amendment, pending owner review).** Added B-11 and
  FR-008 to FR-009: freshness signals in the response metadata. The
  observation is `gbrain://gap-note` (`docs/design/00-lineage.md`): the
  answer feature users valued most was a note that the store holds nothing
  about a subject since a given date. The server returns the newest
  capture time per resolved entity and per source, with counts, and leaves
  the sentence to the client, because a server-written sentence would be
  derived content needing an envelope (019 B-5) and a language decision
  this crate does not own. The amendment adds behavior to an approved spec
  that no human has reviewed, so this spec returns to `status: draft`
  (constitution V) until the owner approves it. Not carried: an adapter's
  last successful sync time, the strongest staleness signal, which belongs
  to the source adapter framework (030); 030 may add it to this block
  through an `extends` edge. The evidence unit and token budget observed
  alongside this one are spec 025's, not this spec's: B-4 governs ranking,
  and what text is delivered under a token budget is a packing stage over
  019's framing that section 6 already places outside this spec.

- **D-4 (2026-10-30, owner approval).** The owner reviewed the D-3
  amendment and approved this spec; it returns to `status: approved`.

- **D-5 (2026-11-26, build).** Dependency edges of `aicortex-recall`,
  landed in their own commit apart from the code: `aicortex-index` (vector
  and text channels, 016), `aicortex-embed` (the query embedder and the
  active model revision, 015), `aicortex-graph` (entity walk, 017),
  `aicortex-store` (scope ids, the read seam), `rahi-store` (the store
  handle), `ring` (the SHA-256 `query_hash`), and `tokio` (`join!` runs the
  channels concurrently; no runtime is started here). All are existing
  workspace entries; `tempfile` joins as a dev-dependency. Every edge points
  downward.

- **D-6 (2026-11-26, build).** B-1 requires every filter predicate to be in
  each channel's SQL. Spec 016's scan and search carried only a status list,
  so 018 extends them additively (`extends` edges above): a typed
  `Restriction` (kinds, trusts, actor kinds, source systems, entities, a
  created range) that `Filter::restricted` carries and the scan statement
  and the text statement render as fixed clauses over the `memory` alias,
  every value bound as a parameter, an empty field adding no clause. The
  recency and graph channels render the same `Restriction` in their own
  statements. Nothing is filtered after the fact. Recall owns SQL against
  `memory`, `provenance`, `mention`, and `entity_alias` for the recency
  channel, the graph admission check, importance priors, and B-11, because
  no repository exposes those reads; this refines the Territory sentence
  that recall owns no SQL against the memory tables, it does not widen
  what recall writes (nothing).
- **D-7 (2026-11-26, build).** Choices B-2, B-3, and B-11 left open, and
  the defaults B-3 asks this spec to record. Weights: vector 1.0, text 0.8,
  graph 0.6, recency 0.2. RRF constant 60. Overfetch 4 (candidates per
  channel are `k * 4`). Recency half-life 7 days, scored `0.5^(age /
  half_life)`, admitting only memories younger than 4 half-lives and not
  later than the injected clock, so it can surface but cannot dominate.
  Importance prior: `1 - span/2 + span * decayed` with span 0.5, so it
  ranges over 0.75 to 1.25 and never zeroes a memory; a record with no
  readable importance takes decayed 0.5 (prior 1.0). Because the prior
  multiplies the fused score, enabling one channel returns that channel's
  order (FR-002) when the candidates' priors are equal, and the prior may
  reorder adjacent ranks otherwise; FR-002's test holds importance equal.
  Graph channel: entities are those whose normalized alias occurs in the
  normalized query as whole words (016's `normalize`, at most 16); a memory
  that mentions one scores 1.0 (path length zero), a memory reached by an
  edge walk of `n` hops scores `1 / (1 + n)`; the walk and mention reads are
  followed by one admission statement that applies status and filter. B-11
  reads `provenance.captured_at` as the capture time, bounds it by the
  clock, and keys a source by system plus external id; entities are
  resolved for freshness whether or not the graph channel is enabled. A
  channel that cannot run (no active revision, a provider that is not the
  active model, an embedding failure) is skipped and says why in the trace,
  rather than failing the query. Default budget in `Query::new` is 2 seconds.
- **D-8 (2026-11-26, build).** Part 1 of 018 lands B-1 to B-5, B-7 to B-9,
  and B-11 with FR-001 to FR-009 over the real store, and leaves
  `implementation: in-progress`. Not in part 1: B-6's stored trace (a
  migration, a repository, the retention window, and the evaluation
  corpus switch: the trace serializes to body-free JSON today and FR-007 is
  asserted on that JSON), the metrics counter for truncation (B-9), a search
  route in `aicortex-api/src/search.rs` (020 D-17), and AC-2, which needs
  spec 040's corpus. No ranking change has run an evaluation: the corpus
  does not exist yet (B-10), so the defaults of D-7 are provisional until
  040 reports a baseline. The part's files are claimed in `establishes`
  above: `query.rs` and `channels.rs` (written there when this spec was
  approved), `fusion.rs`, `trace.rs`, `filter.rs`, `freshness.rs`,
  `recall.rs`, and the tests and `testdata/queries/`.
- **D-9 (2026-11-26, build).** A filter that admits superseded memories
  names no successor: recall builds the index filter from the store's
  payload-free `StatusFilter` through `aicortex_index::Filter::status_filters`,
  an additive constructor beside `Filter::statuses` (the D-6 edge on 016's
  `scan.rs`), so no placeholder `MemoryId` is minted.

- **D-10 (2026-11-26, build).** Part 2 of 018 lands B-6, the truncation count
  of B-9, and `POST /search`. Choices the spec left open.
  - **Persistence.** A trace is a row of `recall_trace` (migration version
    `RECALL_TRACE_VERSION`, the one after the conversation columns, so
    `EXPECTED_SCHEMA_VERSION` follows it): the trace's own body-free JSON, its
    query hash, the instant recorded, the instant after which it is not read,
    and, when the query delivered, 025's delivery report in its own column. The
    table is declared non-additive because an older binary would not remove a
    scope's traces when it erases the scope. `aicortex-recall`'s `TraceStore`
    writes and reads it, every statement names its scope, a read is bounded
    (at most 50), and a record removes up to 500 of the scope's expired rows and
    any beyond 10,000 newest. The retention window defaults to thirty days
    when a deployment turns persistence on. A scope erasure deletes the scope's
    traces in its own batch. Erasing one memory does not rewrite traces that
    name its id: a trace holds ids, scores, and ranks and no content, and the
    retention window bounds how long the id survives.
  - **Off by default.** Persistence is a deployment setting
    (`Search::with_trace_retention` in `aicortex-api`), never a request field,
    so a caller cannot fill the table. The evaluation corpus switches it on
    when 040 lands; nothing in this build does.
  - **Metric.** `aicortex_recall_truncated_total`, an integer counter of result
    sets a channel's budget cut short, on the chassis's metrics registry. The
    API takes a hook rather than a registry, so it links no metrics library;
    the cell supplies the counter (`apps/aicortex/src/search_surface.rs`).
  - **The route.** `POST /search` takes `query`, `k` (default 10, at most 50),
    `scope`, `filter` (the kinds, trusts, actor kinds, sources, entities, time
    range, and `include` of `superseded` or `expired` that 018 B-1 and B-7
    name; a quarantined or erased status is a 400), `budget_ms` (1 to 10,000),
    `explain`, and 025's three delivery parameters, and rejects unknown
    fields. It answers 019's framing statement and envelopes, `hits` (id, rank,
    score, chunk range), the recall trace, `trace_id` when persisted, and 025's
    delivery report when delivery was asked for. A request that asked for no
    delivery gets each ranked memory whole in its envelope, in rank order; a
    memory that is gone or no longer admitted is left out of the envelopes and
    stays in `hits`. The query embedder is a seam of `aicortex-api`
    (`QueryEmbedder`); a cell with none, or with a remote provider (015 D-27),
    runs the other three channels and the trace says the vector channel was
    skipped. The cell's embedder is the local provider, booted on first use.

- **D-11 (2026-12-12, amendment at the owner's direction, pending the
  owner's ratification).** AC-2 (the evaluation corpus run recording a
  baseline for recall at 5, 10 and 20) moves to spec 040 as its AC-3 (040
  D-5). It needed 040's corpus and runner, and 040 depends on this spec,
  so it could never be met here and held this spec, and 025 and 040 behind
  it, short of `complete`. B-10 is unchanged: the defaults of D-7 stay
  provisional until 040 reports a baseline. The spec stays `approved`: a draft spec freezes every file it establishes or extends for all other pull requests (the gate's ratification check). The owner ratifies this amendment by approving the review exception on its pull request and merging it.

- **D-12 (2026-12-25, build, what truncated means).** B-9 says that a channel
  over the budget contributes what it has, marked truncated. A channel is
  marked when it left something out. One that finished its whole read after the
  budget ran out left nothing out and is not marked: recency is one bounded
  read, so it never is. `tests/channels.rs` holds this, and behaviours of B-1,
  B-2, B-10 and B-11 that no test held. No behaviour changes.

- **D-13 (2026-12-27, amendment, the owner's decision of 2026-12-27).** The last
  sentence of B-6 is added, and it is built here, so `implementation` stays
  `complete`. It replaces what D-10 says of a trace that names an erased memory.
  This build's choices:
  - **A trace keeps its shape.** `erased` stands where the id stood, in the trace
    and in the delivery report, with the rank and the score. The entry under
    `priors`, where the id is the key, goes.
  - **A table lists the memories each trace names.** It is written with the trace
    and goes with it, so the pass finds the traces of an erased memory without
    reading the others. A trace that an older binary stored is listed by the pass
    first. The migration is additive. A scope erasure removes the list with the
    traces. The erasure of one memory leaves it, because it tells the pass where
    the id is; the pass then removes the entry with the id. An archive (042) holds
    neither the traces nor the list.
  - **The pass runs after each round of the curation schedule,** every five
    minutes when there is nothing to do, on one node at a time, whether or not
    curation is on. A transaction covers 20 traces: the largest trace is about
    280 KB, and 50 of them took more than a second. The counter
    `aicortex_recall_trace_cleared_total` counts the traces changed or removed.
  - **No trace is stored for an erased scope.** The search answers as before,
    without a `trace_id`, and the pass removes such a trace where it finds one. A
    scope that is written to again is no longer an erased one (014 D-24).
  - **Every reader.** `TraceStore::by_hash` is the only one that answers a stored
    trace, and it reads the trace and what is erased in one statement. No route,
    export, debug or operator output shows one. The stale pass of 034 reads the
    ids to find active memories without a recall, and answers none of them.
  - **014 B-12's run** counts the traces that name an erased memory, and takes the
    ids out.
  - **A backup taken between the erasure and the pass** holds the trace as it was
    stored; an instance restored from it answers the id to nobody, and its own
    pass takes it out.

## Status

- **2026-12-14.** `implementation: complete`. D-11 is ratified by the act
  it names: the owner approved the review exception on #199 and it merged
  to `main` as `1793261`; 040 took the criterion as its AC-3 in #197
  (`c16dc2e`). AC-1 is now this spec's whole acceptance. AC-1: `spec-spine verify 018` (`cargo test -p aicortex-recall
  --locked`) passes, 41 tests. The provisional defaults of D-7 (B-10) stay
  provisional until 040 reports its baseline.

- **2026-12-12.** `implementation: in-progress`. AC-2 moved to 040 (D-11).
  AC-1 holds (`cargo test -p aicortex-recall --locked`). Once the owner
  ratifies this amendment, nothing in this spec's acceptance remains
  unmet and it can be flipped to `complete`.

- **2026-11-26.** `implementation: in-progress`. Parts 1 and 2 land B-1 to
  B-11 and FR-001 to FR-009. AC-1 holds (`cargo test -p aicortex-recall
  --locked`), and the route is covered by `cargo test -p aicortex-api --locked
  --test api`. Left: AC-2, the evaluation corpus run that records a baseline
  for recall at 5, 10, and 20, which needs spec 040's corpus and runner, and
  with it the switch that turns trace persistence on for that corpus (B-6).
  Until 040 reports a baseline the defaults of D-7 are provisional (B-10).

## Verification

```verify:cli
cargo test -p aicortex-recall --locked
```
