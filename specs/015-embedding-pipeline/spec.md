---
id: "015-embedding-pipeline"
title: "Embeddings: a local default, a governed provider trait, an outbox worker that cannot lose a memory"
status: approved
kind: "kernel"
domain: "memory"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: critical
wave: 1
depends_on:
  - "014-memory-lifecycle-and-erasure"
establishes:
  - "crates/aicortex-embed/Cargo.toml"
  - "crates/aicortex-embed/src/lib.rs"
  - "crates/aicortex-embed/src/provider.rs"
  - "crates/aicortex-embed/src/local.rs"
  - "crates/aicortex-embed/src/remote.rs"
  - "crates/aicortex-embed/src/chunk.rs"
  - "crates/aicortex-embed/src/worker.rs"
  - "crates/aicortex-embed/src/registry.rs"
  - "crates/aicortex-embed/src/migrations.rs"
  - "crates/aicortex-embed/src/static_model.rs"
  - "crates/aicortex-embed/src/config.rs"
  - "crates/aicortex-embed/src/activation.rs"
  - "crates/aicortex-embed/src/service.rs"
  - "crates/aicortex-embed/src/operator.rs"
  - "crates/aicortex-embed/src/deployment.rs"
  - "apps/aicortex/src/embedding_preflight.rs"
  - "apps/aicortex/src/embedding_service.rs"
  - "apps/aicortex/src/embedding.rs"
  - "apps/aicortex/src/embedding_fetch.rs"
  - "apps/aicortex/tests/embedding_fetch.rs"
  - "crates/aicortex-embed/src/wordpiece.rs"
  - "apps/aicortex/tests/embedding.rs"
  - "apps/aicortex/tests/embedding_process.rs"
  - "crates/aicortex-embed/tests/worker.rs"
  - "crates/aicortex-embed/tests/chunk.rs"
  - "crates/aicortex-embed/tests/static_model.rs"
  - "crates/aicortex-embed/tests/config.rs"
  - "crates/aicortex-embed/testdata/vectors/"
  - "crates/aicortex-store/src/embedding_memory.rs"
  - "crates/aicortex-store/tests/embedding_staging.rs"
extends:
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lifecycle.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/memory_repo.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/manifest.toml", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/Cargo.toml", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/common/mod.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/lifecycle.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/repo.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
  - { spec: "013-write-gate-and-redaction", unit: "crates/aicortex-gate/tests/common/mod.rs", nature: additive }
  - { spec: "013-write-gate-and-redaction", unit: "crates/aicortex-gate/Cargo.toml", nature: additive }
  - { spec: "013-write-gate-and-redaction", unit: "crates/aicortex-gate/src/lib.rs", nature: additive }
  - { spec: "013-write-gate-and-redaction", unit: "crates/aicortex-gate/tests/capture.rs", nature: additive }
  - { spec: "013-write-gate-and-redaction", unit: "crates/aicortex-gate/tests/compile_fail/", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/main.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "053-host-library-mode", unit: { kind: crate, id: "aicortex-external-host-fixture" }, nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/src/decision_outbox.rs", nature: additive }
  - { spec: "043-packaging-and-operations", unit: { kind: section, file: "docs/operations.md", anchor: "operations" }, nature: additive }
  - { spec: "043-packaging-and-operations", unit: "docker/compose.model.yml", nature: additive }
constrains:
  - { flavor: invariant-freeze, unit: "crates/aicortex-embed/src/worker.rs", note: "a memory is never left unembedded and unreported; constitution XI" }
summary: >
  The predecessor captured a memory in two non-atomic calls: insert the row,
  then update the embedding. A failure between them produced a memory that
  search could never reach and nothing ever retried. This spec makes the
  second half a durable job: capture stages outbox work in the same
  transaction as the row, a worker drains it idempotently with backoff and a
  dead letter state that preflight reports, and every stored vector names
  the model, dimension, and normalization it was produced under so a model
  change is a migration rather than a silent reinterpretation.
---

# 015: Embeddings

## 1. Purpose

Two defects of the predecessor meet here. The first is the orphaned
embedding (`openbrain://orphaned-embedding`): a row that exists but cannot
be found, produced by a two-call capture with no retry. The second is the
unversioned vector (`openbrain://unversioned-embeddings`): a fixed
dimension hard-coded in ten SQL files and a model name in forty-two source
files, so changing either meant re-embedding blind.

A third concern is new. If this product's claim is that the user owns their
memory, then sending every captured sentence to a third-party embedding API
by default contradicts the claim. Local inference is the default; remote
providers exist, are opt-in, and are visible in the manifest ceiling.

## 2. Territory

The `aicortex-embed` crate and the `embedding`, `chunk`, and
`embedding_model` tables. Extends 012's migration list and 010's manifest,
which gains its first egress entry only when a remote provider is enabled.

## 3. Behavior

- **B-1 (staged in the write).** Capture stages an outbox row naming the
  memory id and the active model revision, in the same rahi `txn` as the
  memory (012 B-4). There is no code path that inserts a memory without
  staging its embedding work.
- **B-2 (the worker).** A single worker per node drains the outbox under a
  rahi lease with its fencing token, in batches, and is idempotent per
  `(memory_id, model_revision)`: a repeated delivery overwrites rather than
  duplicating. Failures retry with exponential backoff and jitter to a
  configured attempt ceiling, then move to `DeadLetter` with the error
  recorded.
- **B-3 (dead letters are loud).** `preflight` reports the dead-letter
  count and the oldest pending age, `/metrics` exposes both, and a
  non-zero dead-letter count is a readiness warning. A memory that cannot
  be embedded is a visible defect, never a silent one.
- **B-4 (the trait).** `trait EmbeddingProvider { fn id(&self) ->
  ModelId; fn dims(&self) -> u16; fn normalized(&self) -> bool; async fn
  embed(&self, batch: &[&str]) -> Result<Vec<Vector>>; }`. Providers are
  selected by configuration and resolved once at boot.
- **B-5 (local is the default; amended 2026-10-10, D-32).** `LocalProvider`
  runs a bundled sentence-embedding model in-process on CPU, with the
  weights supplied by the image or the operator, or fetched to `models/`
  once by `serve`, before the worker binds, from a configured URL through
  the kernel's `Governed<Egress>` facade and verified against a pinned
  digest. `preflight` reports an absent artifact and never fetches. The
  shipped manifest declares no egress host, and once its artifacts are in
  place the local provider makes no outbound call at all, which is what
  makes the privacy claim provable (041). A deployment that fetches grants
  the artifact host in its own ceiling, which is a reviewable diff.
- **B-6 (remote is governed).** `RemoteProvider` calls a configured
  endpoint through the kernel's `Governed<Egress>` facade
  (`rahi://015`). Enabling it requires adding the host to the manifest
  ceiling, which is a reviewable diff. A remote provider that is
  configured but absent from the ceiling fails at boot, not at first use.
- **B-7 (chunking).** Bodies above the chunk threshold are split into
  overlapping chunks on sentence boundaries with a configured target and
  overlap. Each chunk carries its ordinal and byte range, and each is
  embedded separately. A memory's score is the best chunk's score, and the
  matching chunk is reported in the recall trace so a citation points at
  the sentence, not the document.
- **B-8 (the model registry).** `embedding_model` records every model
  revision ever used: `model_id`, `dims`, `normalized`, `revision`,
  `first_seen`, `active`. `embedding` rows reference it. A query embedding
  is compared only against rows of the same revision (constitution XII),
  enforced by a predicate, not by convention.
- **B-9 (re-embedding is a migration).** Changing the active model does not
  invalidate old vectors. It marks a new revision active and enqueues a
  re-embed pass over the scope, which runs in bounded batches under a
  lease; both revisions are queryable during the transition and the old
  revision is dropped by an explicit operator verb once coverage is
  complete. `preflight` reports coverage per revision.
- **B-10 (vector form).** A `Vector` is `f32` little-endian, L2-normalized
  when the provider says so, stored as a BLOB through rahi's binary values
  (`rahi://016`), with `dims` recorded beside it. Storage never guesses the
  layout from the byte length.
- **B-11 (the first activation; added 2026-12-27, D-45).** Where a store has
  never had a model revision and holds no vector, `serve` activates the
  configured local model itself once its files match their pins. It does so also
  when memories were stored before, and logs how many wait for a re-embedding
  pass. A Decision, `embedding.first_activation`, commits with it. Once any
  revision exists, active or not, `serve` activates nothing; a change of model
  stays an operator's act. A remote model is never activated this way.

## 4. Functional requirements

- **FR-001.** A capture followed by an induced worker crash before commit
  leaves the outbox row present; the next drain embeds it exactly once.
- **FR-002.** Two concurrent workers on one outbox produce one embedding
  row per `(memory, revision)`, asserted under rahi's lease.
- **FR-003.** A provider that always errors moves the row to
  `DeadLetter` after the configured attempts, and `preflight` reports a
  non-zero count.
- **FR-004 (amended 2026-10-10, D-33).** With the local provider selected,
  a test asserts that booting the provider and embedding opens no socket,
  and that the shipped manifest contains no egress host. The whole-process
  form, a capture through a booted `serve`, is 020 FR-009.
- **FR-005.** A remote provider configured but absent from the manifest
  ceiling fails `preflight` with a named capability error.
- **FR-006.** A query embedded under revision 2 never matches rows stored
  under revision 1, asserted by a fixture holding both.
- **FR-007.** Chunking a 40 KiB body produces chunks whose ranges cover the
  body with the configured overlap and reassemble to the original.
- **FR-008 (added 2026-12-27, D-45).** Two nodes that start together on an empty
  store activate one revision and record one Decision, whether they name the same
  model or not.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-embed --locked` passes.
- **AC-2.** `aicortex preflight` reports the active model revision, the
  pending and dead-letter counts, and coverage per revision.

## 6. Out of scope

Similarity search itself (016), ranking (018), and semantic
deduplication (034). The choice of a specific local model, which is
configuration with a pinned digest rather than a spec-level commitment.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Local inference is the default and the
  weights are fetched by `preflight` rather than baked into the image. The
  image stays small and multi-arch, and the fetch is a verified,
  one-time, reportable step rather than a hidden runtime download.
- **D-2 (2026-09-03, this spec).** A memory's score is its best chunk's
  score rather than a pooled document vector. Pooling dilutes a long note
  until nothing in it matches, which is the failure users describe as the
  system forgetting things it was told.
- **D-3 (2026-09-26, implementation).** The durable-work statement carries the
  model identity selected through the leader, and an in-transaction guard
  aborts staging if activation changes or the named revision is absent before
  commit. Capture does not call this primitive until the application owns
  provider configuration, initial activation, and the managed worker
  lifecycle. Existing capture therefore remains available while the spec is
  in progress.
- **D-4 (2026-09-28, implementation).** Each model revision has its own Rahi
  processor identity. Activating a new revision therefore cannot make its
  worker claim old-revision work, and an old worker can drain its partition to
  a terminal no-op without dead-lettering memories after a model switch.
- **D-5 (2026-09-28, implementation).** Re-embedding leases serialize normal
  scheduler passes, while the durable processing identity supplies correctness
  if an expired holder overlaps its successor. Rahi 0.4.0 does not expose a
  fenced transaction that accepts the scheduler's insert statements, so both
  holders may attempt the same staging operation and the unique processing key
  reduces it to one durable job.
- **D-6 (2026-09-28, implementation).** Chunk boundary preference recognizes
  ASCII sentence terminators and newlines. UTF-8 byte ranges remain exact and
  all scripts are covered without splitting a code point, while language-aware
  segmentation and its CJK corpus remain owned by spec 040.
- **D-7 (2026-09-28, implementation).** Model revisions increase
  monotonically. A rollback is a new revision with the former artifact rather
  than reactivating an older number, which preserves the meaning of durable
  work and stored-vector identities.
- **D-8 (2026-09-28, implementation).** The unreleased migration 9 creates the
  derivative tables with the chunk identifier, model foreign key, and
  vector-length constraints in their final shape. No repair migration or
  table rebuild is needed before the first release of this schema.
- **D-9 (2026-09-29, implementation).** Quarantined content is not eligible
  for embedding. Its staged durable job moves directly to the chassis dead
  letter so the same processing identity remains available to `Work::requeue`;
  spec 023's governed admission must activate the memory and requeue that
  identity in one transaction. Re-embedding and coverage exclude it until
  then. This keeps content with unestablished origin out of both local
  derivatives and remote provider calls without making later admission a
  silent no-op against a terminal `done` row.
- **D-10 (2026-09-29, implementation).** Queue health is deployment-wide and
  includes unfinished work for inactive revisions. Activating a replacement
  revision must not hide the prior partition: its revision-bound worker drains
  those jobs to a terminal no-op, and preflight remains loud until that drain
  occurs.
- **D-11 (2026-09-29, implementation).** Migration 9 is non-additive because
  an older binary cannot erase the chunk, vector, or embedding-queue rows it
  does not know about. Rollback across this schema version must therefore be
  refused.
- **D-12 (2026-09-29, implementation).** A failed per-item derivative commit
  consumes the durable work retry budget unless it is a claim conflict. This
  keeps deterministic store-limit failures from blocking the rest of a batch.
- **D-13 (2026-09-29, implementation).** Worker reports count quarantined work
  separately from exhausted failures, matching queue health and readiness.
- **D-14 (2026-09-29, implementation).** One worker item refuses raw vector
  payloads above 1 MiB before opening the derivative transaction. This leaves
  headroom below the pinned engine's 2 MiB WAL ceiling, so the queue can record
  a retry instead of submitting an entry the store cannot accept.
- **D-15 (2026-09-29, implementation).** A model deactivation that races an
  already-held claim atomically records the deferred attempt and requeues the
  same processing identity through Rahi's public work API. The row does not
  wait for claim expiry or become an observable dead letter, so temporary
  deactivation cannot consume the configured provider-failure budget. The
  worker offsets recorded deactivation and quarantine attempts when applying
  that budget after either identity is requeued.
- **D-16 (2026-09-29, implementation).** Embedding erasure now stages Rahi
  receipt and processing-row deletion, and the worker uses Rahi's coordination
  tables. The standalone cell must therefore declare the pinned chassis's
  `rahi.receipts` and `rahi.coordination` migration sets. This extends the
  migration seam without moving product migrations out of
  `Aicortex::migrations()`: spec 010 FR-003's application-list assertion is
  still governed by spec 012 D-7, while spec 012 D-8 owns the binary migration
  test changed here. The coordination SQL intentionally appears in both the
  legacy application list and the named chassis set; it is byte-identical and
  idempotent, and the test asserts that compatibility until a governed
  migration removes the legacy copy.
- **D-17 (2026-09-29, implementation).** The embedding pipeline reaches the
  memory table only through the storage crate's scoped adapter. Worker input,
  re-embedding selection, lifecycle guards, coverage, and queue classification
  therefore remain inside spec 012's SQL scope-predicate ratchet. Live totals
  come from the maintained scope counters rather than scanning memory rows.
- **D-18 (2026-09-29, implementation).** Product preflight queue health is
  scope-bound across every model revision. This narrows D-10's deployment-wide
  wording to preserve the storage isolation invariant: an operator-wide metric
  requires a separately authorized surface and cannot be inferred by a scoped
  preflight read.
- **D-19 (2026-09-29, implementation).** Each worker drain runs the chassis
  work sweep for the embedding namespace before claiming new work. The sweep
  closes expired attempts without applying its namespace-global terminal
  ceiling; after reclaim, the worker applies the row-specific ceiling that
  excludes recorded deactivation and quarantine attempts, and dead-letters an
  exhausted claim before calling the provider. This covers failures that
  killed or hung a prior worker without letting an administrative deferral
  consume the provider-failure budget.
- **D-20 (2026-10-03, implementation).** D-3 defers capture staging until the
  application owns provider configuration, initial activation, and the worker
  lifecycle; it is silent on host-library mode (053), where the host owns all
  three. Removing the capture call from `MemoryRepo::insert` (02d282a, merged
  in #41) therefore left host captures without embedding work even when the
  host had activated a model. A host now captures through
  `MemoryRepo::insert_with_embedding`, which takes the `ActiveEmbedding` the
  host read through the leader and stages the memory and its durable job,
  under the same processing identity as `stage_embedding`, in the host-owned
  transaction (053 B-9). `MemoryRepo::insert` is unchanged and remains the
  standalone capture primitive under D-3 until the application wiring lands.
  Whether 053 B-10's host staging surface should name the new seam instead of
  `MemoryRepo::insert` is left to the owner.
- **D-21 (2026-10-04, implementation).** Every memory write stages its
  embedding work, superseding D-3's deferral of capture staging and D-20's
  separate host seam: `MemoryRepo::insert_with_embedding` is removed.
  `MemoryRepo::insert`, the host-library path of spec 053, and
  `Lifecycle::capture` take an `EmbeddingTarget`: the caller's leader read of
  the active model. With a model active, the write stages that revision's job
  under D-3's activation guard. With none active, it stages no job and a guard
  aborts the write if a model became active before commit. A memory therefore
  never commits beside an active model without its job, capture stays
  available before first activation, and the re-embedding pass that follows
  activation (B-9) covers memories written while no model was active.
- **D-22 (2026-10-05, implementation).** The concrete `LocalEngine` runs a
  static sentence-embedding model (the Model2Vec family): a WordPiece
  tokenizer plus a token embedding table whose mean is the sentence vector,
  optionally L2-normalized. The weights are one pinned safetensors file with a
  single `embeddings` tensor, and the tokenizer is a second pinned artifact,
  both verified through `WeightArtifact`. A transformer runtime was weighed
  and refused: the candle stack pulls `paste` (RUSTSEC-2024-0436,
  unmaintained), which `deny.toml` rejects and which this spec may not
  waive, and `tokenizers` pulls it too, so the WordPiece subset the family
  needs (`BertNormalizer`, `BertPreTokenizer`, `WordPiece`) is implemented
  here and anything else in a `tokenizer.json` is a configuration error. The
  normalizer follows BERT exactly: after NFD it drops Unicode category Mn,
  splits on ASCII symbols and category P (not category S), and drops control (Cc)
  and format (Cf) characters, using the `unicode-general-category` tables. All
  float arithmetic is `ndarray`'s: the module contains no float operator, so
  the workspace `float_arithmetic` ratchet takes no exception. Tokens outside
  the vocabulary are dropped from the mean, and a text with no embeddable
  token is a validation error that follows the normal retry and dead-letter
  path. Real-model verification is an ignored test keyed to
  `AICORTEX_TEST_MODEL_DIR`; no test touches the network.
- **D-23 (2026-10-05, implementation).** Provider configuration is read from
  `AICORTEX_EMBED_*` variables through rahi's `EnvReader` and resolved once by
  `EmbeddingConfig::boot`. With no provider selected and no model named the
  configuration is `Disabled`, not an error: the deployment captures with no
  embedding work until a model is configured (D-21), and B-5's "local is the
  default" governs which provider a named model uses, not whether a model
  must exist. The service name that holds embedding egress grants is
  `embedding`. `EmbeddingConfig::check` answers the B-5 and B-6 ceiling
  question from the manifest alone (`Manifest::covers`), opens no socket, and
  returns a `CapabilityFailure` naming the check (`embedding.remote.egress`,
  `embedding.weights.egress`, or `embedding.tokenizer.egress`, or the
  matching `.endpoint` name for a malformed URL, which is never looked up in
  the manifest), the service, and the host; it converts to `Error::Denied`.
  Present artifacts need no egress; `check` also verifies them against their
  pins and reports a mismatch as an integrity error, not a missing grant. It is a plain function so a chassis preflight extension
  can mount it unchanged; until one exists the application cannot make
  `preflight` call it.
- **D-24 (2026-10-05, implementation).** Activation is `activate_provider`:
  the first provider becomes revision 1; an identical identity keeps the
  active revision so a restart is a no-op; any other identity becomes the
  latest recorded revision plus one (D-7). Activation does not enqueue the
  re-embedding pass, because that pass is bound to one scope (D-17, D-18) and
  the pipeline holds no scope inventory outside the storage crate's scoped
  adapter; the per-scope pass stays the explicit `stage_reembedding_batch`
  step an operator or a scope owner's surface drives.
- **D-25 (2026-10-05, implementation).** The worker lifecycle is
  `run_worker(worker, store, settings, shutdown)`: a future that drains, idles,
  retries store errors after a backoff, and returns a `ServiceReport` when the
  caller's `shutdown` future resolves. It spawns nothing and holds no handle,
  so a managed-service host mounts and joins it and no untracked task can
  outlive its owner. A drain in progress at shutdown may finish for a bounded
  grace; past it the drain is dropped, which is the induced-crash case the
  durable queue and its fenced claims already make safe (FR-001).
- **D-26 (2026-10-05, implementation).** The B-8 revision predicate is
  `ModelRegistry::vectors`: the caller passes the `ModelRevision` its query
  embedding was produced under, and the statement matches revision, model
  identity, width, and normalization together. A vector of another revision
  is not returned, so it cannot be compared; spec 016's recall must read
  vectors only through it.
- **D-27 (2026-10-05, implementation).** The operator verbs of B-9 are routes
  on the cell's operator surface, not new argv verbs: spec 010 B-3 gives the
  chassis every verb and the `Cell` trait offers no verb hook, while
  `operator_routes` is mounted behind the operator role. They are
  `GET /operator/embedding/status`, `POST .../activate`, `.../reembed`, and
  `.../drop`, each naming its scope explicitly (D-24). The provider
  configuration is read from the process environment when the router is
  built; a malformed configuration is held and reported by each route,
  because a `Cell` cannot fail while building routes. Activation of a remote
  provider checks the ceiling and then reports that this build links no remote
  transport, rather than activating a model nothing can call. Queue gauges in
  the chassis `/metrics` registry are not wired: D-18 makes queue health
  scope-bound, and a collector would have to read every scope, which needs the
  separately authorized operator-wide surface D-18 names.
- **D-28 (2026-10-10, implementation).** Operator-wide embedding figures are a
  sum of scoped reads, and `preflight` and the `/metrics` collector are the
  separately authorized surfaces D-18 requires. `preflight` is an operator
  verb run on the host with the data directory, the key set, and the
  deployment environment; no tenant, token, or route reaches it. The
  collector reports bare aggregates on the chassis scrape endpoint, a probe
  outside tenant authorization, with no label that names a scope. Neither
  adds a storage method that reads memories across scopes (012 B-3):
  `scope_keys_after` reads the `scope` table's keys and nothing else, and
  every statement that touches `memory` keeps its scope predicate because the
  walk calls the existing scoped readers once per scope. The walk runs inside
  a time budget (three seconds in `preflight`, which the chassis bounds at
  five; ten in the collector) and reports `complete = false` and a "lower
  bound" line when the budget ends it, never a silently partial total. The
  scoped routes of D-27 are unchanged. Only counts and ages leave: no scope
  key, memory identifier, or content. The report readers take the
  `aicortex_store::ReadStore` trait (query and query_consistent) instead of a
  `StoreHandle`, so the chassis's query-only `StoreView` can drive them and
  no reader can write by construction; the application wraps the view in a
  newtype because the trait and the view are both foreign to it.
- **D-29 (2026-10-10, implementation).** Worker lifecycle policy. The
  `embedding-worker` managed service is mounted when the configuration is not
  `Disabled`. It never returns before `serve` stops it, because the chassis
  treats an early `Ok` as a stop (rahi 047 B-7) and an `Err` as a failure:
  every store, boot, or provider error is retried after a pause. With no
  model active it idles and polls the registry every five seconds, so a fresh
  deployment captures without jobs (D-21) and the worker binds when an
  operator activates a model. It binds only when the configured provider
  produces the active model's vectors (id, width, normalization); the
  configuration is read once per process, so an active model the
  configuration does not serve (another node activated it, or the
  environment changed without an activation) leaves the worker idle and the
  rows pending, which `preflight` shows. When the active model changes at
  runtime the bound `run_worker` is stopped, its drain given the bounded
  grace of D-25, and the service rebinds to the new revision. That grace is
  five seconds, inside the chassis's ten-second service join. Work staged
  under a replaced revision is not drained by this process, which retains no
  provider for the old model; it stays visible as pending (D-10), and the
  re-embedding pass (D-24) covers the memories under the new revision. A
  remote provider is never booted, because this build links no remote
  transport (D-27); the worker idles for it.
- **D-30 (2026-10-10, implementation).** Boot and preflight policy. `serve`
  reads the provider configuration in `Cell::services` and runs
  `EmbeddingConfig::check` against the manifest before any service starts, so
  a malformed configuration, a remote provider absent from the ceiling, or a
  local artifact that fails its pin refuses to start with the named error
  (B-6, FR-005 at boot), superseding D-23's closing sentence. The
  `app.embedding` check fails on a configuration or ceiling error or an
  unreadable store, and warns on a non-zero dead-letter count, any readiness
  warning of the report, a partial walk, or an absent local artifact. "Readiness
  warning" is a preflight warning and a gauge, not a `/readyz` failure: a
  dead letter must be loud but must not take a serving cell out of rotation.
  The chassis skips application checks when the store did not open, so the
  process-boundary form of FR-005 and AC-2 holds for a deployment that has
  run `first-boot` and `migrate`.
- **D-31 (2026-10-10, implementation).** Metrics. The `embedding-metrics`
  service is mounted whether or not a provider is configured, because dead
  work outlives the configuration that produced it. It registers
  `aicortex_embedding_dead_letters`, `aicortex_embedding_pending`, and
  `aicortex_embedding_oldest_pending_age_seconds` on the chassis registry and
  refreshes them every thirty seconds from the D-28 walk; a failed refresh
  keeps the previous values. This supersedes D-27's statement that queue
  gauges are not wired.

- **D-32 (2026-10-10, owner decision).** The one-time model fetch moves
  from `preflight` to `serve`, superseding D-1's "fetched by `preflight`".
  Rahi's `preflight` never mutates (`rahi://030` B-3) and its application
  checks receive no kernel (`rahi://049`), so a fetch there could be neither
  written nor adjudicated. `serve` has both. When a local artifact is absent
  (corrected 2026-12-26, D-40), `Cell::services` builds the `embedding` service's
  `Governed<Egress>` facade and the worker, before it binds, admits each
  artifact's host through the kernel and downloads it with the HTTPS client
  of `apps/aicortex/src/embedding_fetch.rs`, the cell's one governed egress
  call site (spec 010 B-8). That client refuses redirects and proxies, ends
  the download at the 1 GiB artifact bound, and is shown the kernel's
  `Permit` rather than a URL, so a request reaches only the admitted host.
  The bytes are verified against the pin before the rename (`ensure_weights`).
  A failed fetch is written to the process log and retried, the pause
  doubling from the worker's five-second error backoff to a five-minute cap,
  so a wrong pin does not re-download on a fixed beat. Until it succeeds
  nothing binds and `preflight` keeps warning that the artifact is absent.
  Because redirects are refused, the configured URL must name the host that
  serves the bytes, not one that redirects to a CDN. The privacy claim is unchanged: the shipped manifest grants no host,
  so a deployment that has not widened its ceiling makes no outbound call, and
  `serve` refuses to start when an absent artifact's host is not granted
  (D-30). D-1's reasons stand: the image stays small and the fetch remains a
  verified, one-time, reportable step.
- **D-33 (2026-10-10, owner decision).** FR-004's whole-process form moves
  to 020 as its FR-009. A capture route is what that test drives, and 020
  creates the first one. Under the build order of 020 D-3, 020 depends on
  this spec, so keeping that form here would leave 015 open with nothing
  able to close it. This spec keeps the embedding-path probe and the
  manifest assertion.
- **D-34 (2026-10-30, test harness).** The embedding tests' store fixtures
  retry two setup races. `crates/aicortex-embed/tests/worker.rs`,
  `apps/aicortex/tests/embedding.rs`, and `apps/aicortex/tests/embedding_fetch.rs`
  treat the open and the fixture schema as one attempt, at most five, each in
  a fresh directory on fresh ports, retried only when the open fails with
  `Address already in use` (the free-port probe releases its listener before
  hiqlite binds) or a setup statement fails with hiqlite's ambiguous
  `request timed out` (the node's own client lost its first connection).
  `apps/aicortex/tests/embedding_process.rs` reruns a scenario in a fresh
  deployment on fresh ports, at most five times, when a child reports the
  collision. Any other failure still fails the test. The shared store
  fixture this spec extends follows 012 D-10. No requirement or acceptance
  criterion changes.
- **D-35 (2026-11-25, implementation).** `aicortex-embed` takes
  `aicortex-index` as a normal dependency, and `aicortex-index` takes the
  workspace `unicode-general-category` and `unicode-normalization`, for spec
  016's text channel: the embedding worker writes a memory's text terms
  beside its vectors through the index crate, and the index tokenizes with
  NFKC and the Unicode general categories (016 B-6). The manifests land on
  their own, ahead of the code that uses them, under policy isolation (spec
  044 section 3.3), the same split as 055's #128 and #119. No requirement or
  acceptance criterion changes.

- **D-36 (2026-12-01, toolchain maintenance).** The owner directed that the
  family's repositories build with the newest stable Rust, 1.100.1. Its
  clippy refuses three things in `aicortex-embed` that 1.96.0 accepts, and
  they are rewritten before the pin moves (spec 010), so `main` is never red
  under the toolchain it names. `provider.rs` and `static_model.rs` read
  fixed-width cells with `as_chunks` instead of `chunks_exact`
  (`clippy::chunks_exact_to_as_chunks`); the cells arrive as arrays, so the
  conversion that could not fail, and its `Integrity` message, are gone.
  `worker.rs` boxes the claim in the private `ProcessError::Item`
  (`clippy::result_large_err`). The same bytes decode to the same values and
  the worker takes the same path on every outcome: no test is added, changed
  or removed, and the existing suites are the evidence. The rewrites pass
  clippy under 1.96.0 as well. No requirement changes.
- **D-37 (2026-12-22, fix).** A configured endpoint can carry a credential
  in its userinfo, path, query, or fragment, so no error or debug output
  repeats the configured text. A configuration error, a
  `CapabilityFailure` under an `.endpoint` check, and the `Debug` form of the
  configuration show the scheme, host, and port only, and `[redacted]` where
  those cannot be told apart from a credential with certainty. A failed
  model fetch names the origin it asked and drops the client's copy of the
  URL. No requirement or acceptance criterion changes.
- **D-38 (2026-12-22, fix).** The worker reads a memory's status before it
  records a quarantined job as dead, and an admission can commit in between:
  its staging and requeue both leave a claimed job alone. The transaction
  that records the dead letter therefore also requires the memory to still be
  quarantined. When it is not, the worker returns the same processing
  identity to pending under the quarantine class, so the raced attempt does
  not count against the provider budget (D-15). No requirement or acceptance
  criterion changes.
- **D-39 (2026-12-22, fix).** A dead letter reports a memory that could not
  be embedded (B-3). A dead embedding row of a replaced revision whose memory
  has a vector under the active revision no longer describes one, so queue
  health counts it neither as dead nor as quarantined. The row stays. It
  still counts while the memory has no active vector, and a dead row of the
  active revision counts as before. This narrows D-18's "across every model
  revision" for dead rows only; unfinished work of every revision is still
  counted (D-10).
- **D-40 (2026-12-26, amendment, the owner's decision of 2026-12-26, a file that
  fails its pin).** D-30 has `serve` refuse to start on a local artifact that
  fails its pin, and D-32 had it download the file. D-30 holds, and so does the
  code: a file that is present and has another digest was changed or pinned
  wrongly, and a person has to look at it. D-32 now covers an absent file only.
  Whoever wants a new download removes the file. No code changes.
- **D-41 (2026-12-26, build, defects in two reports).** D-28 rules out a
  silently partial total, and the metrics gave one: a refresh that ran out of
  time set the gauges to what it had read. The gauge
  `aicortex_embedding_partial` is now 1 after such a refresh and 0 otherwise.
  For an absent model file, `preflight` said that the build cannot fetch it.
  `serve` does, when the ceiling grants its host (D-32), and the line now says
  so. No requirement changes.
- **D-42 (2026-12-26, build, tests only).** Tests now hold two rules that none
  held: the running worker follows a model that is activated later (D-21, D-29),
  and the reported figures are those of every scope together, with the age of the
  oldest work among them (D-28). No requirement changes.
- **D-43 (2026-12-26, build, tests only).** Tests now hold two more: a query
  reads no vector made with another width or another normalization than its own
  (B-8), and a store error does not end the running worker, which counts it and
  finishes the work once the store answers again. No requirement changes.
- **D-44 (2026-12-26, build, tests only).** Tests now hold two rules of the
  model fetch: the pause between failed fetches doubles (D-32), and the fetch
  goes to the admitted host, not to a proxy the environment names (B-5). The
  five-minute cap is not run, because it would take that long. No requirement
  changes.

## Status (2026-10-10, complete)

Implemented and locally verified on rahi 0.6.0: the provider contracts,
bounded chunking, the monotonic model registry, the revision-partitioned
durable worker, erasure integration and capture staging, the re-embedding
scheduler, artifact verification, the governed remote boundary, the operator
routes (D-27), the chassis hooks (D-29, D-30, D-31), and the governed model
fetch at `serve` boot (D-32).

- **Worker lifecycle (B-2).** `Cell::services` mounts `embedding-worker` as a
  managed service when a provider is configured, with its stop wired to the
  chassis `ServiceShutdown` (D-25, D-29). A test starts it with no model
  active, activates the configured model, stages a memory, sees the vector
  committed, and sees `Ok` only after the stop.
- **Product preflight (B-3, AC-2, FR-003, FR-005).** `Cell::preflight_checks`
  contributes `app.embedding` (D-30): the configuration against the ceiling
  with the named capability error, the active revision, pending, dead-letter,
  and quarantined counts, the oldest pending age, and coverage per revision,
  warning on a dead letter. Through the real binary, a remote provider missing
  from the ceiling fails `preflight` and `serve` with
  `embedding.remote.egress`.
- **Metrics (B-3).** The dead-letter, pending, and oldest-pending-age gauges
  are on the chassis `/metrics` registry (D-31).
- **Model fetch (B-5, D-32).** `apps/aicortex/tests/embedding_fetch.rs` boots
  a real kernel and a loopback TLS mirror. Absent artifacts are fetched once
  through the admitted host and verified, and a second pass fetches nothing.
  Bytes that miss the pin are not installed, and an ungranted host is denied
  before any request. The transport refuses a redirect and an oversized body,
  and a worker given absent artifacts fetches them before it binds.
- **FR-004 (D-33).** The shipped manifest declares no egress, and booting the
  local provider and embedding opens no socket. The whole-process form is
  020 FR-009.

Requirement status: B-2, B-3, B-5, AC-1, AC-2, and FR-001 to FR-007 are
satisfied and tested, and since 2026-12-27 B-11 and FR-008 (D-45). One limit is known: work staged under a replaced
revision is not drained by the process that replaced it (D-29), and stays
visible as pending.

Every memory write, standalone capture and host insert alike, stages embedding
work whenever a model is active (D-21). Until a
model is active a deployment captures without jobs, and the re-embedding pass
for each scope covers the memories written before. A local model becomes active
at the first `serve` (B-11); a remote one when an operator activates it.

- **D-45 (2026-12-27, amendment, the owner's decision of 2026-12-27, B-11 and
  FR-008).** Until now every activation was an operator's act (D-21, D-24,
  D-29). An operator's rule protects vectors that exist; an empty store has none,
  and a first run could not search by meaning before someone signed in as an
  operator and sent a request by hand.
  - *The condition is in the write.* The row and the Decision are one
    transaction, and the insert itself asks that no revision and no vector exist.
    The second of two nodes changes nothing, reads the registry and goes on as
    after any restart. A vector refers to its revision, so the second half of the
    condition follows from the first; it is stated all the same.
  - *Where.* The embedding worker does it at its start, after the fetch of absent
    files (D-32), and tries again while the store or a file fails.
  - *What the Decision holds.* The model's name, revision, width, normalization
    and the digests of both files. Its actor is `aicortex-serve`, no person.
  - *Memories stored before* get no vector by this. They need the operator's
    re-embedding pass (B-9), as after D-21's first activation. Recall by words
    and by meaning covers what is stored from then on.

- **D-46 (2026-12-27, build, work that an operator puts back).** The ceiling of
  D-19 also excludes the attempts made before given up work was last put back, so
  such work has its configured attempts again (043 D-14). No requirement changes.

## Verification

```verify:cli
cargo test -p aicortex-embed --locked
cargo test -p aicortex --locked --test embedding --test embedding_fetch --test embedding_process
```
