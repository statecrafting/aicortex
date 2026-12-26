---
id: "016-vector-index-and-scan"
title: "The index: a paged cosine scan, an application-owned text index, and no SQLite extension"
status: approved
kind: "kernel"
domain: "retrieval"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 1
depends_on:
  - "015-embedding-pipeline"
establishes:
  - "crates/aicortex-index/Cargo.toml"
  - "crates/aicortex-index/src/lib.rs"
  - "crates/aicortex-index/src/vector.rs"
  - "crates/aicortex-index/src/scan.rs"
  - "crates/aicortex-index/src/topk.rs"
  - "crates/aicortex-index/src/text.rs"
  - "crates/aicortex-index/src/tokenize.rs"
  - "crates/aicortex-index/src/migrations.rs"
  - "crates/aicortex-index/tests/scan.rs"
  - "crates/aicortex-index/tests/text.rs"
  - "crates/aicortex-index/benches/scan.rs"
  - "crates/aicortex-index/tests/alloc.rs"
  - "crates/aicortex-index/tests/common/mod.rs"
  - "crates/aicortex-store/src/text_postings.rs"
extends:
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/lifecycle.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/Cargo.toml", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/worker.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/registry.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/tests/worker.rs", nature: additive }
summary: >
  Similarity is computed in this process. Vectors are BLOBs read through
  rahi's paged read, scored by dot product against a normalized query, and
  reduced by a bounded top-k heap, with the scope predicate in the SQL so a
  scan never leaves its scope. The text channel is an application-owned
  inverted index rather than FTS5, because FTS5 is not compiled into
  hiqlite's SQLite build and a loadable extension is refused by the chassis.
  A trait boundary exists so an approximate index can replace the scan when
  the evaluation corpus says it must, and not before.
---

# 016: The index

## 1. Purpose

The obvious way to do similarity search in SQLite is to load `sqlite-vec`.
The chassis refuses loadable extensions (`rahi://016`), because hiqlite
replicates statements and an engine that differs between nodes diverges
silently. The obvious way to do text search is FTS5, and hiqlite's rusqlite
is not built with the `fts5` feature, so it is not available either.

Both constraints point the same way: the index is application code over
ordinary tables and binary values. At personal and team scale this is not a
compromise. A scope of twenty thousand memories at 384 dimensions is about
thirty megabytes of vectors and scores in single-digit milliseconds, and the
implementation has no operational surface at all.

## 2. Territory

The `aicortex-index` crate and the `chunk_token` and `token_df` tables.
Extends 012's migration list. It owns no ranking policy: it returns
per-channel candidates with scores, and 018 decides the order.

## 3. Behavior

- **B-1 (vector layout).** `Vector` is a length-prefixed `f32`
  little-endian BLOB written by 015. Decoding validates the length against
  the recorded `dims` and returns a typed error on mismatch rather than
  reinterpreting bytes.
- **B-2 (the scan).** `scan(scope, revision, query, k, filter) ->
  Vec<Candidate>` reads `chunk_embedding` rows through rahi's
  `query_paged`, in pages of a configured size, scoring each page and
  retaining a bounded min-heap of size k. Peak memory is one page plus k,
  independent of scope size. The scope, the model revision, and the status
  filter are predicates in the SQL, never a post-pass.
- **B-3 (the metric).** Both sides are L2-normalized, so cosine similarity
  is a dot product. The kernel is written to be auto-vectorizable, with a
  scalar fallback, and a test asserts the two agree to within 1e-6 over a
  fixture.
- **B-4 (determinism).** Ties break by `(score desc, chunk_id asc)` so the
  same query and corpus always yield the same order. Floating point
  accumulation order is fixed by page and row order.
- **B-5 (the text channel).** `text.rs` maintains an inverted index:
  `chunk_token(chunk_id, token, tf)` and `token_df(token, df)`, updated in
  the same transaction as the chunk. Scoring is BM25 with the standard
  parameters, computed in process over the posting lists for the query's
  tokens, with the scope predicate in the SQL.
- **B-6 (tokenization).** Unicode-aware lowercase, word segmentation,
  optional light stemming for the configured language, a stop-word list,
  and a maximum token length. Tokenization is a pure function with a
  committed fixture set, because changing it changes every stored posting
  and is therefore a migration.
- **B-7 (the seam).** `trait VectorIndex { fn search(...) }` with
  `ScanIndex` as the only implementation. An approximate implementation may
  be added by a later spec only with an evaluation run (040) showing the
  recall it costs and the latency it buys, on a corpus at least ten times
  the size where the scan first exceeds its latency budget.
- **B-8 (budget).** The scan carries a soft deadline. Exceeding it returns
  the best candidates found so far, marked `truncated: true`, which 018
  records in the recall trace and 040 counts. Silent truncation does not
  exist.
- **B-9 (no extension, no custom function).** No `load_extension`, and no
  rusqlite scalar function registration: a function present on one node and
  not another is the same divergence hazard as an extension. A grep test
  asserts both.

## 4. Functional requirements

- **FR-001.** Over a 20000-chunk fixture, `scan` returns the same top-20 as
  a naive reference implementation, in the same order.
- **FR-002.** Peak allocation during a scan does not exceed one page plus
  k candidates, asserted with a counting allocator.
- **FR-003.** A scan for scope A returns no chunk of scope B, and a scan at
  revision 2 returns no chunk of revision 1.
- **FR-004.** BM25 scores match a reference implementation on a committed
  corpus to within 1e-6.
- **FR-005.** Tokenizer fixtures cover CJK text, accented Latin, hyphenated
  compounds, and code identifiers; a change to the tokenizer that alters
  any fixture fails the test.
- **FR-006.** A scan that exceeds its deadline returns `truncated: true`
  and a non-empty result.
- **FR-007.** The benchmark records scan latency at 1000, 20000, and
  200000 chunks, and the test asserts the 20000 case is under the budget
  on the CI machine.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-index --locked` passes.
- **AC-2.** `cargo bench -p aicortex-index` completes and writes the
  latency table that 040 consumes as a baseline.

## 6. Out of scope

Fusion and ranking policy (018). Graph proximity (017). Approximate
indexes, which are gated on evidence by B-7. Cross-encoder reranking,
which would require a second model and is deferred until evaluation shows
the need.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** The text channel is an
  application-owned inverted index rather than FTS5. Verified: hiqlite
  builds rusqlite with `backup`, `bundled`, `cache`, `chrono`,
  `modern_sqlite`, `column_decltype`, `csvtab`, `functions`,
  `load_extension`, `serde_json`, `series`, `url`, `uuid`, and `vtab`, and
  no `fts5`. Depending on FTS5 would mean depending on a hiqlite build
  change, which is a dependency this product cannot control. Rejected
  alternative: `LIKE` matching, which cannot rank.
- **D-2 (2026-09-03, this spec).** Brute-force scan first, with a trait
  seam. An approximate index adds an index-build lifecycle, a staleness
  question, and a recall cost, none of which are justified before the
  evaluation corpus exists and shows the scan failing its budget.
- **D-3 (2026-10-29, implementation).** The scan reads spec 015's
  `embedding` table (B-2's `chunk_embedding`), joined to `chunk` for the
  chunk id B-4 breaks ties on and to `memory` for the status filter, in one
  statement through `query_paged`. B-1's "length-prefixed" BLOB is 015
  B-10's layout: the length is the `dims` column beside the BLOB, never a
  prefix inside it, and decoding refuses a byte count that disagrees with
  it. The statement carries 015 D-26's comparability predicate verbatim
  (revision, model identity, width, and normalization together, as the
  `Comparable` key) rather than calling `ModelRegistry::vectors`, because
  that function pages by its own keyset outside `query_paged`, returns no
  chunk id, and has no status predicate, so B-2 could not be met through
  it; `aicortex-index` also depends only on the store and types crates.
  Rejected: a status post-pass over `ModelRegistry::vectors` pages, which
  B-2 forbids.
- **D-4 (2026-10-29, implementation).** Paging is keyset paging through
  `query_paged`: each page asks for the rows after the previous page's
  last `(memory_id, chunk_ordinal)` with no offset, in that order, which
  the embedding primary key serves. A page therefore costs its own rows,
  and a concurrent insert cannot shift a row across a page boundary.
  Rejected: `Page::next` offsets, whose cost grows with the page number
  and which skip or repeat rows under concurrent writes.
- **D-5 (2026-10-29, implementation).** The query vector is always
  L2-normalized by the scan. A revision whose model does not declare
  normalized vectors has each decoded row normalized in process, so the
  metric is cosine either way; a zero row of such a model has no direction
  and matches nothing. Rejected: refusing non-normalized revisions, which
  would leave a remote provider's vectors unsearchable.
- **D-6 (2026-10-29, implementation).** The default budget is 2 s, checked
  after each full page, so a scan always scores at least one page before it
  can stop (FR-006). It is a ceiling: an optimized 20000-chunk scan at 384
  dimensions measures about 60 ms on the development machine, and the
  margin is for the unoptimized `cargo test` build FR-007 is asserted in on
  a shared CI runner (about 0.5 s locally). Spec 018 passes its own
  per-query budget. A last page that is exactly full and exhausts the
  budget is reported truncated: a false "truncated" is honest, a false
  "complete" is not (B-8).
- **D-7 (2026-10-29, implementation).** FR-002 is asserted on the scan
  over a synthetic `PageSource` in its own test binary, with the
  `peak_alloc` counting allocator (a dev-dependency: `unsafe` is forbidden
  workspace-wide and a global allocator is an `unsafe impl`). The bound is
  the measured footprint of one page plus `k` candidates and a fixed
  allowance for the query copy and the decode buffer, and the peak at
  20000 rows must not exceed the peak at one page by more than that. The
  store's own buffers are bounded by the same page size through
  `query_paged`. Rejected: measuring through a live node, whose background
  threads allocate independently of the scan.
- **D-8 (2026-10-29, implementation).** The benchmark writes its latency
  table as TOML to `aicortex-index/scan-latency.toml` under the cargo
  target directory (or `AICORTEX_SCAN_LATENCY_OUT`): the width, page size,
  `k`, budget, and profile, and per size the run count and p50, p95, and
  max in milliseconds. Spec 040 reads it from there; this spec writes
  nothing under `eval/`, which 040 owns.
- **D-9 (2026-10-29, implementation).** The text tables carry more than
  B-5 lists: `chunk_token(chunk_id, scope_id, memory_id, model_revision,
  token, tf)` and `token_df(scope_id, model_revision, token, df, cf)`.
  `scope_id` and `memory_id` are the columns spec 014's erasure sweep
  deletes by (014 `PLANNED`); scope and revision key the frequencies
  because chunks exist per revision and BM25's statistics must not cross a
  scope (a global `df` would let one scope's content move another's
  scores). The reserved empty token gives every chunk a posting whose `tf`
  is its length, so its `token_df` row is the chunk count (`df`) and total
  length (`cf`) BM25 needs without a third table. The idf is the
  non-negative `ln(1 + (N - df + 0.5) / (df + 0.5))`, with `k1 = 1.2` and
  `b = 0.75`, and repeated query tokens count once. Rejected: a global
  `token_df(token, df)`, which leaks across scopes.
- **D-10 (2026-10-29, implementation).** The tables and the statements
  that release postings live in `aicortex-store` (`text_postings.rs`, a
  migration at version 10), for the reason spec 015's do: erasure is in
  that crate and the crate graph points downward. Every path that removes a
  chunk releases its postings in the same transaction, `token_df` first
  while the postings still exist: the embedding worker before it replaces a
  memory's chunks, `drop_revision` with its chunks, and the erasure sweep,
  where `chunk_token` moves from 014's `PLANNED` into `DERIVATIVES`. A
  frequency row that reaches zero is deleted, so erasure forgets a token
  only the erased memory held. The migration is not additive, as 015's
  version 9 is not (015 D-11): an older binary would not release postings.
  SQLite triggers would have kept `token_df` in step automatically, but
  rahi's migration splitter does not support statements containing `;`.
- **D-11 (2026-10-29, implementation).** The embedding worker writes a
  chunk's postings itself, through `aicortex_index::text::stage_chunk`, in
  the transaction that writes the chunk (B-5), so `aicortex-embed` depends
  on `aicortex-index` and not the reverse; the two sit on the same tier of
  spec 002's crate graph. A chunk's postings travel as one JSON object
  expanded by SQLite's built-in `json_each`, so each chunk adds two bounded
  statements to the replicated entry whatever its vocabulary. `json_each`
  is part of the engine every node runs, not a registered function, so B-9
  is unaffected. Postings use the default tokenizer configuration
  (English, light stemming, 64 characters); making the language an operator
  setting is a migration of every posting and is left to a later spec.
  Rejected: a derivative hook the host wires into the worker, which a host
  could forget, leaving chunks with no postings.
- **D-12 (2026-10-29, implementation).** Tokenization (B-6): NFKC, then
  words as runs of letters, digits, and combining marks; an apostrophe
  between letters is dropped and a trailing possessive removed; every other
  character separates, so hyphenated compounds and `snake_case` split. Han
  ideographs and kana are one token per character, as UAX #29 segments
  ideographs; Hangul and other spaced scripts keep their words. A word with
  camel-case boundaries is emitted whole and then by part. Lowercasing is
  Unicode-aware without diacritic folding. English stop words and an
  `s`/`es`/`ies` plural stemmer apply for `Language::English`; tokens over
  64 characters are dropped. `TOKENIZER_VERSION` is 1. Text search pages
  postings in `(token, chunk_id)` order and accumulates each chunk's terms
  in that order, so its sums are deterministic (B-4), and it honours the
  same budget as the scan (B-8). Rejected: dictionary segmentation for CJK,
  which would need a data dependency and is spec 040's to justify.
- **D-13 (2026-11-25, implementation).** The text channel's manifests land
  ahead of its code, under policy isolation (spec 044 section 3.3):
  `aicortex-index` takes the workspace `unicode-general-category` and
  `unicode-normalization` for tokenization (B-6), and `aicortex-embed` takes
  `aicortex-index` so the embedding worker writes text terms beside its
  vectors (015 D-35). No requirement or acceptance criterion changes.

- **D-14 (2026-12-01, toolchain maintenance).** The owner directed that the
  family's repositories build with the newest stable Rust, 1.100.1. Its
  clippy refuses `chunks_exact` with a constant size
  (`clippy::chunks_exact_to_as_chunks`), so `dot` in `vector.rs` takes its
  eight-value chunks and its tail from `as_chunks`. The lanes accumulate and
  sum in the same order and the tail is still added through `dot_scalar`, so
  the same inputs give the same bits (B-4); the existing tests of `dot`
  against `dot_scalar` are the evidence, and none is added, changed or
  removed. The rewrite passes clippy under 1.96.0 as well, so it lands
  before the pin moves (spec 010). No requirement changes.

- **D-15 (2026-12-26, build, tests only).** Three rules that no test held now
  have one. A text score is relative to the caller's scope alone (B-5). The text
  channel stops at the budget and says so (B-8). The vectors of a model that does
  not normalize are compared by direction, and a zero vector is similar to
  nothing (B-3, D-5). No code and no requirement changes.
- **D-16 (2026-12-26, build, test only).** The 20000-chunk test compared the
  results before it asked whether the scan had stopped at its budget (B-8), so a
  slow machine read as a wrong ranking. It now asks that first, for the seam
  too. Every assertion it made is still there.

## Verification

```verify:cli
cargo test -p aicortex-index --locked
```
