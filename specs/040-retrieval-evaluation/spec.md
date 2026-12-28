---
id: "040-retrieval-evaluation"
title: "Evaluation: a golden corpus, recall and precision at k, and a gate that refuses a silent regression"
status: approved
kind: "kernel"
domain: "ops"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: in-progress
risk: critical
wave: 4
depends_on:
  - "012-store-schema-and-repositories"
  - "014-memory-lifecycle-and-erasure"
  - "018-retrieval-and-recall-trace"
  - "020-http-api-and-scopes"
  - "025-evidence-delivery-and-token-budget"
  - "035-agent-coordination"
establishes:
  - "crates/aicortex-eval/Cargo.toml"
  - "crates/aicortex-eval/src/lib.rs"
  - "crates/aicortex-eval/src/corpus.rs"
  - "crates/aicortex-eval/src/metrics.rs"
  - "crates/aicortex-eval/src/runner.rs"
  - "crates/aicortex-eval/src/report.rs"
  - "crates/aicortex-eval/src/main.rs"
  - "crates/aicortex-eval/tests/metrics.rs"
  - "crates/aicortex-eval/tests/corpus.rs"
  - "crates/aicortex-eval/tests/runner.rs"
  - "crates/aicortex-eval/src/curation.rs"
  - "eval/judge/manifest.toml"
  - "crates/aicortex-eval/tests/curation.rs"
  - "eval/README.md"
  - "eval/golden/"
  - "eval/baselines/"
  - "crates/aicortex-eval/src/external.rs"
  - "crates/aicortex-eval/src/prereg.rs"
  - "crates/aicortex-eval/src/judge.rs"
  - "crates/aicortex-eval/src/contradictions.rs"
  - "crates/aicortex-eval/tests/external.rs"
  - "crates/aicortex-eval/tests/prereg.rs"
  - "crates/aicortex-eval/tests/contradictions.rs"
  - "crates/aicortex-store/src/query_capture.rs"
  - "crates/aicortex-store/src/query_scrub.rs"
  - "crates/aicortex-store/tests/query_capture.rs"
  - "crates/aicortex-api/src/query_capture.rs"
  - "crates/aicortex-api/tests/query_capture.rs"
  - "apps/aicortex/src/query_capture_service.rs"
  - "apps/aicortex/tests/query_capture.rs"
  - "eval/external/"
  - "eval/prereg/"
  - "scripts/eval.sh"
  - ".github/workflows/eval.yml"
extends:
  - { spec: "001-agentic-harness", unit: "Makefile", nature: additive }
  - { spec: "018-retrieval-and-recall-trace", unit: "crates/aicortex-recall/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/search.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/lib.rs", nature: additive }
  - { spec: "018-retrieval-and-recall-trace", unit: "apps/aicortex/src/search_surface.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
  - { spec: "043-packaging-and-operations", unit: "docs/configuration.md", nature: additive }
amends:
  - "010-chassis-adoption-and-workspace"
amends_sections:
  - "3-behavior"
references:
  - { unit: { kind: file, path: "docs/design/00-lineage.md" }, role: context }
  - { unit: { kind: file, path: "specs/041-privacy-and-egress-boundary/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/020-http-api-and-scopes/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/052-bitemporal-claim-history-and-projection/spec.md" }, role: context }
summary: >
  Retrieval quality is the product, and it degrades invisibly. This spec
  builds the instrument: a committed golden corpus of memories and queries
  with judged relevance, a runner that loads it into a temporary instance
  and executes every query, metrics that are the standard ones rather than
  invented, a baseline file per configuration, and a gate that fails a
  change which moves a metric down by more than its tolerance without an
  explicit, justified baseline update. Constitution XIV becomes a command
  with an exit code.
---

# 040: Evaluation

## 1. Purpose

Every parameter in this system is a guess until it is measured: chunk size
and overlap, the fusion weights and rank constant, the recency half-life,
the consolidation thresholds, the entity resolution threshold, and the
choice of embedding model. Without an instrument, each change is argued
from intuition and the system drifts.

The predecessor's community wrote smoke tests, health monitors, and world
model diagnostics for exactly this reason, after the fact and per fork
(`openbrain://valued-capabilities`).

## 2. Territory

The `aicortex-eval` crate and the `eval/` tree. The corpus is committed
data, not generated at run time.

B-11's capture adds a `query_capture` module and its tests to
`aicortex-store`, and reaches units other specs own only through
`extends` edges: 012's store root and migrations (the table), 014's
erasure (capture rows erased with the scope), 018's recall root (the
observation point), and 020's search handler (the HTTP recall path). Each of those files is claimed in its
owner's `establishes`; where the owner is still `implementation:
pending`, the file exists before this spec is built: each owner is
listed directly in this spec's `depends_on`, which `scripts/spec-dag.sh`
enforces.

## 3. Behavior

- **B-1 (the corpus).** `eval/golden/` holds memory sets and query sets in
  a documented format: each query has judged relevant memory ids with a
  graded relevance, and a note on why. It covers, at minimum: exact
  lookup, paraphrase, multi-hop through an entity, temporal preference
  where the newest of several similar memories is correct, negation,
  a query whose answer was superseded and must return the correction, and
  a query with no relevant memory at all where returning nothing is
  correct.
- **B-2 (synthetic scale).** A generator produces a large corpus with known
  structure for latency measurement, seeded and reproducible, kept
  separate from the judged corpus so scale numbers never contaminate
  quality numbers.
- **B-3 (metrics).** Recall at 5, 10, and 20; precision at 5; mean
  reciprocal rank; normalized discounted cumulative gain at 10; the
  no-answer rate on queries whose correct result is empty; and the
  truncation rate. Latency at p50, p95, and p99 per channel and fused.
  Definitions are the standard ones and are stated in `metrics.rs` with
  their formulas.
- **B-4 (the runner).** `aicortex-eval run --corpus <name> --config
  <profile>` boots a temporary instance in process (D-8), imports the corpus, waits for embedding to drain, executes every query, and
  writes a report. It is hermetic: no network, the local provider, a fixed
  seed, and an injected clock.
- **B-5 (baselines).** `eval/baselines/<profile>.toml` records the last
  accepted metrics with the commit and date. `aicortex-eval check`
  compares a fresh run to the baseline and exits non-zero when any metric
  falls by more than its declared tolerance.
- **B-6 (the gate).** `make eval` runs `check` for the default profile.
  CI runs it when any file owned by 015, 016, 017, 018, or 034 changes,
  detected through the spec-spine index rather than a path glob. A change
  that moves a metric down must either be fixed or accompanied by a
  baseline update whose commit message states the tradeoff, which is a
  human decision visible in review.
- **B-7 (reports are diffable).** The report is deterministic text and
  includes per-query deltas against the baseline, so a reviewer sees which
  queries got worse rather than only that the mean moved. Latency is written
  to a separate report, which is not compared byte for byte (D-9).
- **B-8 (the corpus is honest).** Judgments record who made them and when.
  Agents may draft the memories, queries, and judgments; the owner reviews
  the judgments before a baseline rests on them (D-11).
  A query added because it failed is marked as such, so the corpus does
  not silently become a set of things that already pass.

### Method additions (2026-10-25, D-3)

The behaviors below widen the instrument without widening the gate. B-5
and B-6 stay hermetic and are the only gate. B-9 to B-12 produce reports
that are data for a human, and any part of them that needs a model runs
outside the gate, through governed egress, under 041.

- **B-9 (external benchmark adapter).** `aicortex-eval external --suite
  <name> --data <path>` loads a public benchmark into a temporary
  instance and reports its results in the benchmark's own terms, so a
  number can be compared with results published outside this project
  (`gbrain://external-benchmark`). LongMemEval is the reference suite: its
  sessions are imported as memories through the ordinary capture path,
  each question runs as a recall, and the hermetic part of the report is
  retrieval against the benchmark's labelled evidence sessions (recall at
  5, 10, and 20, and the B-3 metrics where they apply). Answer accuracy,
  which needs a reader model and a judge model, is an optional second
  stage under B-12's rules. The dataset is never committed: the operator
  supplies it, the adapter verifies it against a SHA-256 digest pinned in
  `eval/external/<suite>/`, and the report names the suite, its version,
  the digest, the configuration, and the commit. For a suite, the
  repository holds only that digest, the suite's name, version, source
  URL, and licence identifier, and FR-006's fixture, which is written by
  hand for this repository in the suite's file layout and copies no entry
  of the suite (D-4). External results are
  never part of `check` and never update a baseline. A suite runs only on
  the temporary instance, never against a user's scope.
- **B-10 (preregistered sealed confirmation set).** Before any run of a
  confirmation set, a preregistration is committed to `eval/prereg/`: the
  hypothesis, the configurations compared, the primary metric, the sample
  size, the decision rule that maps a result to pass, fail, or
  inconclusive, and the expected headroom below the metric's ceiling. The
  queries and judgments of the set are sealed: they are held outside the
  repository, and only their digest is committed with the
  preregistration. `aicortex-eval confirm <prereg>` refuses to run when
  the preregistration was committed after the set's first recorded run,
  when the digest does not match, or when the set has already been run for
  that preregistration. The outcome is appended to the preregistration,
  including a fail, and the append is committed to the default branch,
  whose history is protected (merge queue only, no force push). A run
  record is that commit. "Committed after" is decided by ancestry on the
  default branch's first-parent history, never by an author or committer
  timestamp: the preregistration must be reachable from the commit before
  the earliest run record. `confirm` reads both from that history, never
  from the working copy, so a later commit that deletes or rewrites the
  record does not erase it. Once a set has been run it is unsealed and may
  only be
  used as development data afterwards. The rationale is
  `gbrain://sealed-confirmation-set`: a gain on development data that a
  sealed set does not confirm is a hypothesis, and a set whose baseline is
  already near its ceiling cannot confirm anything, which is why the
  expected headroom is part of the design.
- **B-11 (opt-in capture of real queries).** A scope's owner may enable
  capture of the queries recalled in that scope (`gbrain://eval-capture`).
  Capture is off by default. A captured row holds the query text after
  scrubbing, the filter, the time, and the trace's ids, ranks, and scores
  (018 B-6), never a memory body. Scrubbing is on by default and removes
  email addresses, telephone numbers, payment card numbers, and the
  shapes 013's secret detectors recognize; a query containing a detected
  credential is not captured at all. Scrubbing is pattern-based and is
  not general redaction: personal names, booking or order references,
  identity-document numbers, and other free-form identifiers can survive
  it. An operator may declare additional scrub patterns in configuration
  for identifiers specific to a deployment's domain; they apply in
  addition to the defaults and never replace them. Enabling capture therefore states that captured text may still hold
  personal data of the owner and of third parties, and the retention
  window is configurable down to one day. Capture never extends what the
  scope already holds to anyone new: the rows stay in the owner's own scope,
  under the same access and erasure as the owner's memories. Captured rows live in their own
  table in the scope's store, are never mixed with `eval/golden/`, are
  bounded by a retention window (default 30 days), and are erased with the scope
  (014). A captured query enters the judged corpus only by a human adding
  it with a judgment under B-8, after review of the scrubbed text. A
  capture failure is counted and never fails the recall it observed.
  Captured rows never leave the instance except by an explicit operator
  export to a local file; 041 governs this.
- **B-12 (contradiction probe).** `aicortex-eval contradictions --sample
  <n>` samples queries from the judged corpus or from captured queries,
  takes the top `k` of each recall, and asks a judge model whether any
  pair of returned memories contradicts on a claim relevant to the query
  (`gbrain://contradiction-probe`). The verdict is one of: no
  contradiction, contradiction, change over time, and not comparable; a
  change over time needs two different valid or capture times. Pairs
  already linked by a recorded supersession or correction (014), a
  surfaced contradiction (017 B-10), or a claim relation in one slot
  (052 B-5, B-6) are excluded, so the probe measures only contradictions
  the store has not recorded. The report gives the rate of queries with
  at least one contradiction, a Wilson 95% interval, and a small-sample
  note below 30 queries, as data and never as a gate. The probe writes
  nothing to the memory store. Every judgment records the judge model and
  version, the prompt version, and the time (B-8). The memory text sent to
  the judge is framed with 019's envelope, and the call goes through the
  kernel's governed egress facade, off by default (041). In the first build
  the judge sees only the temporary instance and the judged corpus, never a
  user's scope or captured queries (D-12).
- **B-13 (the probe complements 052).** 052 gives typed claims an explicit
  history, so a superseded value is known to be superseded. Prose memories
  outside 050 to 052 carry no such structure, and nothing tells the
  operator how often recall puts two incompatible statements side by side.
  The probe measures that rate. A high rate is evidence for moving more of
  a scope's content into typed claims or for curating it (034); a low rate
  says the explicit history and supersession already carry the load.

## 4. Functional requirements

- **FR-001.** `aicortex-eval run` on the committed corpus is deterministic:
  two runs produce identical quality reports (B-7).
- **FR-002.** `check` fails when fusion weights are perturbed enough to
  move recall at 10 below tolerance, and passes when they are unchanged.
- **FR-003.** Metric implementations match hand-computed values on a small
  fixture, asserted in `tests/metrics.rs`.
- **FR-004.** The runner completes the judged corpus within its time
  budget on CI hardware and reports latency percentiles.
- **FR-005.** A no-answer query scores zero when anything is returned for it.
  Recall is not required to abstain (amended 2026-12-22, D-7).
- **FR-006.** The external adapter refuses a dataset whose digest does not
  match the pinned one, and over a committed miniature synthetic fixture in
  the LongMemEval layout (written by hand for this repository, copying no
  LongMemEval entry, question, answer, or session) reports the recorded
  retrieval metrics with no network.
- **FR-007.** `confirm` refuses a preregistration committed after the
  set's first run, a set whose digest differs, and a second run of the same
  preregistration.
- **FR-008.** With capture disabled, a recall writes no capture row. With
  it enabled, a query containing an email address is stored scrubbed, a
  query containing a fixture credential is not stored, no captured row
  contains a memory body, and erasing the scope removes every captured row.
- **FR-009.** With the judge disabled, the probe refuses to run and opens no
  socket. With a fake judge on a governed loopback host, every judgment
  records model, prompt version, and time; pairs already linked by a
  recorded supersession are never sent; and the memory store is unchanged
  after the run.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-eval --locked` passes.
- **AC-2.** `make eval` exits 0 against the committed baseline, and the
  baseline for the default profile is populated from a real run.
- **AC-3.** The corpus runs against 018's recall, with 018 B-6's trace
  persistence switched on for the corpus, and records a baseline for recall
  at 5, 10, and 20 (formerly 018 AC-2; D-5).
- **AC-4.** The corpus reports 025's `Chunk`, `Window`, `Record`, and
  `Auto` evidence units side by side, with tokens delivered per query,
  before any change to 025 B-3's default is proposed (formerly 025 AC-4;
  D-5).
- **AC-5.** After a full curation cycle (034) over the corpus's memories, the
  corpus shows recall at 5, 10, and 20 no worse than before the cycle
  (formerly the recall half of 034 AC-2; D-6).

## 6. Out of scope

End-to-end quality of an assistant using this store, which depends on the
client. Benchmarking against other memory products, which is marketing
rather than a gate; B-9 runs a public dataset against this product so its
own results are comparable, and makes no claim about any other product.
Sending captured queries anywhere, which 041 B-4 forbids. Resolving a
contradiction the probe finds, which is review (023) or curation (034).

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** The corpus is committed rather than
  generated. A generated corpus measures the generator's assumptions;
  judged data is the only thing that can contradict a design belief.
- **D-2 (2026-09-03, this spec).** The gate is triggered by ownership in
  the spec index rather than by a path glob, so a new file in a
  retrieval-owning spec is covered on the day it lands.

- **D-3 (2026-10-25, amendment, pending owner review).** Added B-9 to
  B-13 and FR-006 to FR-009: an external benchmark adapter, a
  preregistered sealed confirmation set, opt-in capture of real queries,
  and a contradiction probe, from four gbrain observations recorded in
  `docs/design/00-lineage.md`. The gate (B-5, B-6) is unchanged and stays
  hermetic; everything that needs a model is a report outside it, through
  governed egress under 041. Two parts of the observed system are not
  carried because they conflict with 041 B-4 (no telemetry): contributors
  shipping captured queries to a separate evaluation repository, and any
  capture path that leaves the instance. The amendment adds behavior to an
  approved spec that no human has reviewed, so this spec returns to
  `status: draft` (constitution V). 041 is amended in the same series for
  the egress and retention terms. The miniature fixture of FR-006 is
  synthetic, authored here in the benchmark's file layout and holding none
  of its content, so FR-006 does not depend on the dataset's licence; the
  dataset itself is never committed. Open for the owner: whether
  LongMemEval's licence allows its digest to be committed and results over
  it to be reported (resolved 2026-10-30, D-4).
- **D-4 (2026-10-30, owner decision, resolves D-3's open question).** The
  owner answered on 2026-10-30: "commit only the digest and a fixture we
  write ourselves." The owner's reasons, which this entry carries: a
  SHA-256 digest of a file is not a copy of the file, and reporting
  results on a public benchmark is normal practice; the only real risk is
  the small FR-006 fixture, which is written by hand in LongMemEval's
  layout instead of copying any of its entries, so the licence question is
  off the gate; and the real dataset stays operator-supplied, as B-9
  already says. B-9 now lists exactly what the repository holds for a
  suite, and FR-006 says the fixture copies no entry. The owner recalled
  that LongMemEval's code and dataset are MIT-licensed and asked for the
  dataset card to be checked before that is relied on. Checked on
  2026-10-29: the Hugging Face dataset card of the current release,
  `https://huggingface.co/datasets/xiaowu0162/longmemeval-cleaned`
  (repository revision `98d7416c24c778c2fee6e6f3006e7a073259d48f`, files
  `longmemeval_s_cleaned.json`, `longmemeval_m_cleaned.json`, and
  `longmemeval_oracle.json`), declares the licence tag `mit` and carries
  no further licence text. The earlier card,
  `https://huggingface.co/datasets/xiaowu0162/longmemeval`, also declares
  `mit` and marks itself deprecated in favour of the cleaned release. The
  code repository, `https://github.com/xiaowu0162/LongMemEval`, carries
  an MIT `LICENSE` file. The MIT terms would permit committing the data
  with its notice, but this spec does not rely on that: it commits none of
  the data, and the digest, the identifiers, and the hand-written fixture
  need no licence from the benchmark. The licence identifier recorded in
  `eval/external/longmemeval/` is `MIT`, with the card URL and the date it
  was read, so a later change to the card is visible against it.
  Rejected: committing a sample of real entries as the fixture, which
  would make FR-006 depend on the licence and on keeping its notice.

- **D-5 (2026-12-12, amendment at the owner's direction, pending the
  owner's ratification).** 018 AC-2 (a corpus run recording a recall
  baseline at 5, 10 and 20) and 025 AC-4 (the four evidence units side by
  side with tokens per query) both need this spec's corpus and runner,
  while this spec depends on 018 and so cannot be built before 018 is
  complete: neither criterion could ever be met where it was written. They
  move here as AC-3 and AC-4, because a criterion belongs to the spec that
  builds the instrument measuring it. The edge to 018 stays, so the runner
  lands only against a complete recall contract, and an edge to 025 is
  added for the same reason, since AC-4 measures 025's units. 018 and 025
  each drop the criterion in their own amendment. The spec stays `approved`: a draft spec freezes every file it establishes or extends for all other pull requests (the gate's ratification check). The owner ratifies this amendment by approving the review exception on its pull request and merging it.

- **D-6 (2026-12-22, amendment, the owner's decision of 2026-12-22).** The
  recall half of 034 AC-2 moves here as AC-5, for D-5's reason: it needs this
  spec's corpus, and this spec depends on 034 through 035, so it could not be
  met where it was written. 034 keeps the budget half on its 50000-memory
  fixture and drops this half in the same change (034 D-9). The measure here is
  over the judged corpus, because a generated scale fixture has no judgments
  (B-2).
- **D-7 (2026-12-22, amendment, the owner's decision of 2026-12-22).** FR-005 is a
  scoring rule only. Recall has no relevance floor, so an unrelated query in a
  scope that holds anything returns results, and the metric records that as
  zero. A relevance floor changes recall and gets its own later spec.
- **D-8 (2026-12-22, amendment, the owner's decision of 2026-12-22).** The runner boots
  its instance in process with a fixed clock (B-4). Rahi's harness spawns the
  built binary and cannot inject a clock.
- **D-9 (2026-12-22, amendment, the owner's decision of 2026-12-22).** Latency goes in a
  report of its own. It differs on every run, so it could not sit in a report
  FR-001 requires to be identical.
- **D-10 (2026-12-22, amendment of 010 B-1, the owner's decision of 2026-12-22).** Where
  010 B-1 allows `float_arithmetic` only in `aicortex-index` and
  `aicortex-recall`, it is also allowed in `aicortex-eval`, through the same
  one documented `allow` at the crate root. The metrics of B-3 and B-12 need
  it.
- **D-11 (2026-12-22, the owner's decision of 2026-12-22).** Agents draft the judged
  corpus and the owner reviews the judgments. Each judgment says which.
- **D-12 (2026-12-22, the owner's decision of 2026-12-22).** In the first build the
  judge model sees only the temporary instance and the judged corpus.
  Sampling captured queries (B-12) waits for a setting that lets a scope's
  owner enable it (041 B-10).

- **D-13 (2026-12-22, build, the dependency check of 048 D-2).** This spec
  starts while 035 is `pending`, under the owner's decision of 2026-12-22.
  Every other direct dependency (012, 014, 018, 020, 025) is `complete`.
  - **035 is ordering-only.** No behavior, requirement or criterion here names
    an agent listing, a work claim or a working scope; "claim" in B-12 and B-13
    is 052's typed claim. None of 035's files exists yet, and nothing here
    calls one. If 035 lands first, B-11 must say whether a working scope may
    enable capture.
  - **034, reached through 035, is ordering-only today.** B-6 only looks up
    who owns a file, and B-13 names 034 as a remedy. If the recall half of 034
    AC-2 moves here, the part that measures it waits until 034's workers are
    on the default branch.
  - **033, 023 and 022, reached through 034,** have their code on the default
    branch and lack outside evidence or an item nothing here uses.

  This spec stays `in-progress` until 035 completes.

- **D-14 (2026-12-22, build, the corpus format of B-1).** A corpus is a
  directory of `memories.toml`, `queries.toml` and `judgments.toml`, documented
  in `corpus.rs`. TOML, because a person reviews the judgments. Memory ids are
  fixed UUIDv7 values, so two imports hold the same ids.
  - **Judgments.** One per query, no-answer queries included, with who made it
    (`agent` or `owner`, and a name), the day, the day the owner reviewed it if
    they have, a note, and the grades. A query's `origin` is `authored` or
    `failure` (B-8).
  - **Grades** are 3, 2, 1 and 0. Grade 0 records a memory that looks relevant
    and is not; it scores exactly as an unjudged one.
  - **Refused:** unknown keys, dangling or repeated ids, two memories with the
    same text (014 B-2 would merge them, and one id would never exist), a
    relevant memory that is superseded (018 B-7 never returns it), and a query
    whose judgment does not fit its category.
  - **Reported, not refused:** categories no query covers, and judgments the
    owner has not reviewed, so that drafts and fixtures load. The parts that
    commit the golden corpus and its baseline must require both lists empty.
- **D-15 (2026-12-22, build, the metric definitions B-3 leaves open).**
  - A metric with nothing to divide by is undefined and leaves the mean, never
    zero. A query with no relevant memory therefore counts only in the
    no-answer rate, and precision at 5 leaves it out too.
  - Precision divides by 5 even when fewer results came back.
  - nDCG uses the gain `2^grade - 1` and the discount `log2(position + 1)`.
  - MRR has no cutoff of its own, so a report states how many results it asked
    for.
  - Means are over queries, each weighing the same, added in query id order.
  - The truncation rate is the share of all queries whose result set recall
    marked truncated (018 B-9).
  - Latency percentiles are nearest-rank, so each is a measured value.

- **D-16 (2026-12-22, build, what the runner of B-4 depends on).** The crate
  takes the crates it drives (the gate, the store, embedding, the graph and
  recall), rahi's store and types, and `tempfile` and `tokio` for a temporary
  instance. Each was already a workspace dependency; none is a new third-party
  package.
- **D-17 (2026-12-22, build, the temporary instance of B-4).** A single-voter
  rahi node in a temporary directory, on loopback, with the migration sets the
  cell declares. The clock stands one day after the corpus's newest memory, so
  it needs no field in the corpus. Nothing in a run is random, so there is no
  seed to fix.
  - **Import** is the write gate and then 014's capture, the two steps of
    `POST /capture`, oldest memory first. A superseding memory supersedes in
    the same transaction and names the older one in `derived_from`.
  - **Both workers are drained,** embedding and then 017's extraction with the
    pattern extractor alone. The wiki-link extractor of 031 reads imported
    vault notes, which the corpus does not hold.
  - **A run stops** on a memory the gate does not admit, a merge, a failed or
    quarantined job, or a skipped channel. Each would measure less than the
    corpus without the metrics saying so.
- **D-18 (2026-12-22, build, the profile of B-4).** One built-in profile,
  `default`: recall as it ships, 20 results per query, a channel budget of
  600 seconds so that machine speed cannot truncate a result, and a time
  budget of 300 seconds for a run (FR-004). The time budget is a guess until
  the judged corpus has run on CI hardware.
- **D-19 (2026-12-22, build, per-channel latency of B-3).** 018's trace holds
  no time per channel, so a channel's latency is the wall time of a recall
  restricted to it. It includes the work every recall does around the channel.
- **D-20 (2026-12-22, build, the reports and baseline of B-5 and B-7).** TOML,
  holding ids and numbers, never a body or a query's text. The quality report
  is followed by the comparison when there is a baseline.
  - **A baseline** records the commit, date, corpus, profile, `k`, model, the
    means, each query's values, and a tolerance for every mean. A new one
    starts at 0.01 for recall, precision, MRR and nDCG and 0 for the no-answer
    and truncation rates; these are guesses.
  - **The truncation rate** is the one metric that is worse when it rises.
  - **A mean that stops being defined** is a regression.
  - **Not comparable, so an error:** another corpus, profile or `k`, another
    set of queries, or a mean the baseline does not have. Another model or
    other weights are what a comparison measures, and are compared.
- **D-21 (2026-12-22, build, the command line).** `run`, `check` and
  `baseline`. `baseline` prints a new baseline and writes no file, so
  accepting one stays a person's edit. `check` and `baseline` refuse a corpus
  with an uncovered category or an unreviewed judgment (D-14). The model is
  the local provider the `AICORTEX_EMBED_*` variables configure. Exit codes: 0
  pass, 1 a regression or an overrun time budget, 3 nothing was measured.
- **D-22 (2026-12-25, the judged corpus and the first baseline).** The corpus of
  B-1 is `eval/golden/team/`: 84 memories and 35 queries, five of each category.
  An agent drafted it. The owner reviewed the judgments (D-11): "040 judgments:
  reviewed, accept all 35 as drafted." The baseline of B-5 is measured on it with
  the `default` profile and `potion-base-8M`, which `eval/README.md` says how to
  repeat. The owner accepts its figures by merging the change that adds them.
  - **The no-answer rate is 0.** Every query without an answer still returned
    memories (D-7). The baseline records it, so that a check can compare; it is an
    open finding about search and not a value to keep.
  - **The corpus is small.** One query is a fifth of its category, so a category's
    mean moves by up to 0.20 with a single query.
  - **Added later:** `make eval` and its run in CI (B-6, AC-2) with D-23, the
    evidence units side by side (AC-4) with D-24, and the run after a curation
    cycle (AC-5) with D-26.
- **D-23 (2026-12-26, `make eval` and its run in CI, B-6 and AC-2).** By the
  owner's decision of 2026-12-26, CI fetches the model from Hugging Face at the
  pinned revision, checks both digests and caches it, and the check is advisory
  until its figures on CI hardware are seen to match the baseline. Making it a
  required check is then the owner's setting. The rest is this build's choice:
  - **The model** is fetched by its own target, `make eval-model`. `make eval`
    uses no network (B-4). A missing or altered model is a failure and never a
    skip, and a cached one is checked like a new one.
  - **What needs a run** is asked of the index for each changed file: any claim
    by 015, 016, 017, 018 or 034 counts, an `extends` too. Two additions: the
    files of this spec, because a new corpus or baseline is a change to measure,
    and the text of these specs, because a deleted file loses its claim there.
  - **Once a week** it runs anyway, for what no claim shows, such as a dependency.
- **D-24 (2026-12-26, the evidence units side by side, AC-4; this build's
  choices, measured on 2026-12-25).** A run delivers each query's results once as `chunk`, `window`,
  `record` and `auto`, with the counter and the token budget that ship and the
  window radius a request gets when it names none. The quality report has one line
  per unit, as means and for each query:
  - **What a line says:** the tokens of the whole payload, the results in it, how
    many of those the budget made smaller, how many it left out, and the share of
    the relevant memories that is in the payload.
  - **Reported and not judged.** The baseline does not record these figures and
    `check` does not compare them. They are for whoever proposes another default
    (025 B-3).
  - **A corpus memory may name its conversation turn,** because `window`, `record`
    and `auto` treat a turn differently (025 B-2).
  - **On the judged corpus the four are equal.** Its longest memory is 118 bytes,
    so each is one chunk, and none is a conversation turn. The figures therefore
    say nothing for or against a default until the corpus has long memories and
    conversations, with judgments the owner has reviewed (D-11).
- **D-25 (2026-12-26, build, two dependencies for AC-5).** AC-5 measures recall
  over a curation cycle, so `aicortex-eval` depends on `aicortex-curate`, whose
  workers it runs, and on `aicortex-api`, for the event stream their schedule
  reports on. Both are crates of this workspace, and no registry package is
  added. Neither depends on `aicortex-eval`, and no crate does, so nothing that
  ships gains a dependency. The measurement follows in its own change.
- **D-26 (2026-12-26, recall over a curation cycle, AC-5; this build's choices,
  measured on 2026-12-25).**
  `aicortex-eval cycle` imports the corpus, recalls every query, runs 034's
  schedule with every worker on and the settings that ship until no pass has
  anything left to do, and recalls every query again. It exits 1 when the mean
  recall at 5, 10 or 20 is lower than before.
  - **A replaced memory is found through what replaced it.** The cycle may merge a
    judged memory into another or split it, and then its id cannot be returned. A
    returned memory counts for each memory merged into it and for the one it is a
    part of. Any part counts for the whole memory, also one without the answer, so
    the figure after a split is an upper bound.
  - **One clock for both sides,** later than the whole cycle, so that the cycle is
    the only difference between them.
  - **A pass that failed, was held or ran out of budget is an error,** because it
    is no full cycle.
  - **On the judged corpus recall does not change:** 0.86, 0.92 and 0.98 on both
    sides. The cycle retired nothing there, because the corpus has no two memories
    that say the same and none long enough to split. AC-5 therefore holds on it
    and is not put to a test by it; the fixture in `tests/curation.rs` has both.
  - It is not part of `check` or of the baseline.
- **D-27 (2026-12-26, twenty more queries without an answer).** By the owner's
  decision of 2026-12-26 there is no relevance floor for now, and the corpus gains
  more queries that nothing in it answers. An agent drafted twenty: ten name
  people, boats or places of the corpus, ten have nothing to do with it. The owner
  accepted their judgments as drafted (D-11). The corpus of D-22 is now 55 queries,
  25 of them without an answer. The others are unchanged, and so are their figures.
  - **The baseline is measured again** on this corpus. The owner accepts it by
    merging the change that adds it.
  - **What a floor would do** is in `eval/README.md`. No threshold on the best
    similarity tells the ten that name something in the corpus from questions that
    have an answer.
- **D-28 (2026-12-26, build, captured queries in the store, B-11 and FR-008).**
  The first part of B-11: three tables, the repository over them and the scrubbing.
  Nothing captures yet. The route that turns it on and the search that offers its
  queries follow in their own change. Where B-11 is silent, this build chose:
  - **There is no way to turn scrubbing off.** B-11 has it on by default and names
    nobody who may change that.
  - **A number goes by how many digits it has.** Seven or more, with spaces,
    hyphens, dots, slashes or brackets between them, are removed, also when they
    are no telephone or card number. A date such as 2026-12-26 stays when the
    number starts with it. Keeping too little costs only a query to measure with.
  - **An added pattern is not a regular expression.** `#` is a digit, `@` a
    letter, `*` either, and `+` means one or more. Such a pattern is matched in
    one pass, so none can make a search slow, and it needs no new dependency.
    Every rule reads the original text, and all that any of them covers goes, so
    a pattern never saves the rest of an address or a number it cuts.
  - **The filter is treated like the query.** Its texts are scrubbed, and a
    credential in one keeps the whole query out. A UUID in `entities` is
    checked but not scrubbed, because that member holds ids by contract. In every
    other member it is text like any other: some services issue keys of that form.
  - **Of the trace, a row holds the id, rank and score of each result** and no
    query hash: the hash of a short query says what the scrubbing removed. The
    results have a table of their own, so that erasing a memory removes it from
    every row that found it (014 B-7). The ranks of the others stay as they were.
  - **The window is 1 to 366 days.** A shorter one also ends the rows already
    kept sooner, a longer one prolongs none. A scope keeps at most 10000 rows, and
    the oldest go first, never the one just written.
  - **Turning capture off removes nothing.** Removing the rows is a request of its
    own (041 B-11).
  - **The setting is read where the row is written,** so a search that is still
    running when capture is turned off, or the scope erased, leaves no row.
  - **A working scope cannot turn capture on,** which D-13 left open. No search
    reads one (035 B-6).
- **D-29 (2026-12-26, build, who turns capture on and what a search does, B-11).**
  The second part of B-11. What is left of it is the operator's export (041 B-11).
  - **The owner decides through `/query-capture`,** which names a scope as
    `/memories` does. `GET` (`memory.read`) answers whether capture is on, for how
    many days a row is kept, and how many are held. `PUT` (`memory.admin`) changes
    the first two. `DELETE` (`memory.delete`) removes every row and leaves the
    setting. No route shows a captured query.
  - **Only a person,** and only for a scope of their own. The chassis refuses a
    client credentials token on the path, and the handler refuses it again. A
    scope of somebody else is answered as one that does not exist.
  - **A search offers its query last,** when it has its answer. The capture is
    given one second. What fails or takes longer is counted, and the search is
    answered as it would have been. The MCP search tool sends its call to the same
    route, so its queries are captured too.
  - **The counter** is `aicortex_query_capture_total`, by outcome: `kept`,
    `credential` or `failed`. A search in a scope with capture off counts nothing.
  - **A deployment's own patterns** (D-28) are in `AICORTEX_QUERY_SCRUB_PATTERNS`,
    separated by semicolons, 64 at most. `serve` does not start when one cannot be
    read. It names the pattern by its place and does not repeat it.
  - **Rows whose window ended are removed** by a service of the cell, once a
    minute and at most 500 at a time. No read shows them before that.
- **D-30 (2026-12-27, build, two dependencies for B-9 and B-10).** An external
  dataset and a sealed confirmation set are each held to a SHA-256 digest, and
  the reference suite of B-9 is JSON. So `aicortex-eval` depends on `ring` and
  `serde_json`. Both are dependencies of this workspace already, at the versions
  it pins, and nothing that ships depends on `aicortex-eval`. The code follows in
  its own changes.
- **D-31 (2026-12-27, build, the confirmation run, B-10 and FR-007).**
  `aicortex-eval confirm` runs a sealed set once for a preregistration, and
  `aicortex-eval seal` prints a set's digest. There is no preregistration and no
  sealed set yet. `prereg.rs` documents the file. Where B-10 is silent, this build
  chose:
  - **A set has the corpus's three files.** Its digest covers each file's name,
    length and bytes. As for a baseline, the owner has reviewed every judgment
    (D-11), or the run is refused.
  - **A changed preregistration is a new one.** It counts from the last commit that
    changed its text. So one that is edited after its set's first run is refused.
  - **Two preregistrations may share a set** when both were on the branch before
    its first run: then neither was written knowing a result. B-10 refuses only
    one that came later.
  - **The branch is `origin/main`** unless `--branch` names another. Nothing is
    fetched, so a run sees the history the clone has. A shallow clone is refused.
  - **The working copy can only stop a run.** The text comes from the branch. When
    the file differs from it, a run may have been made and not committed.
  - **A rule is two numbers** on candidate minus baseline: `pass_at` and `fail_at`,
    with an inconclusive result between them. When the baseline is so close to 1
    that no candidate could pass, the result is inconclusive and not a fail. A
    preregistration that expects less headroom than the gain it asks for is
    refused.
  - **The sample size is the number of queries that have the metric,** and it is
    checked before the run. For `no_answer_rate` those are the queries without an
    answer, for every other metric the rest.
  - **The outcome holds two means,** the verdict, the date, two commits and the
    model, and nothing of a single query. The date must be a day of the calendar.
    It is written before it is shown.
    Committing it is a person's act, whatever it says.
- **D-32 (2026-12-27, build, the external benchmark adapter, B-9 and FR-006).**
  `aicortex-eval external` reads a file of a public benchmark, imports each
  question's sessions, recalls the question and reports which sessions came back.
  It has run on the hand-written fixture only: nobody has downloaded LongMemEval
  for this repository, and there is no result on it. Where B-9 is silent, this
  build chose:
  - **The digests of LongMemEval's three files are those its source lists** for the
    cleaned release (D-4), read on 2026-12-27. A file with any other digest is
    refused, so a wrong one could only refuse the right file.
  - **One instance, and a scope for each question.** A question is asked over its
    own sessions only, as the benchmark has it.
  - **A session is one memory,** its turns one after the other. A session of more
    than 48 KiB is several, and any of them counts for it.
  - **A question's clock is its own date,** or its newest session's when that is
    later, so that recency means what it means in the benchmark.
  - **A question without an answer is not asked.** The benchmark leaves those out of
    its retrieval figures too. The report counts them.
  - **What is not stored is counted, not hidden.** A memory the write gate does not
    admit cannot be found, and the report says how many there were. One whose
    content is there already stands for both sessions.
  - **Beside the metrics of B-3 it reports `recall_all` and `recall_any`:** the
    share of questions with all of the evidence, or any of it, in the first `k`
    sessions. These are the benchmark's own. Its nDCG is not ours: it discounts the
    second place by nothing and the third by as much as B-3 does the second. So
    nDCG is not comparable with its published figures.
  - **The report quotes nothing of the suite** but the ids of questions and
    sessions and the names of its question types. The second stage of B-9, with a
    model that answers and one that judges, is not built.

- **D-33 (2026-12-27, build, the dependencies of the contradiction probe, B-12).**
  `aicortex-eval` names `rahi-kernel`, `rahi-ledger` and `reqwest`, at the versions
  the workspace has. B-12 sends the judge's call through the kernel's governed
  egress; a kernel boots over a ledger; and the kernel admits a call but ships no
  client to make it. No crate is new to the lock file. This change adds the names
  alone: the probe comes after it, and nothing here calls out. No requirement
  changes.

- **D-34 (2026-12-27, build, the contradiction probe, B-12).**
  `aicortex-eval contradictions` recalls a sample of the judged corpus's queries in
  a temporary instance and puts every pair among the first `k` results to a judge,
  one call for each pair. No model has been asked: the tests use a fake on
  loopback, and there is no rate yet. Where B-12 is silent, this build chose:
  - **The probe has a ceiling of its own,** `eval/judge/manifest.toml`, and as it
    ships it names no host. The kernel then denies the judge before anything is
    loaded, which is what off by default means here. Turning it on is a reviewed
    change of that file. The application's ceiling does not change.
  - **The kernel admits the host and the client sends the request,** as for the
    fetch of the embedding model (015 D-32): the facade hands out a permit and
    ships no client. The transport takes the host from the permit alone, follows
    no redirect and uses no proxy. So `judge.rs` is a governed egress call site in
    the sense of 010 B-8, and the test of that rule names this one file. Its
    requests are not in the count of 041 B-7, which is about a running instance.
  - **The kernel's ledger is a throwaway.** The chassis mints its key for the run
    and loads it (024 FR-001), and the probe passes the loaded signer to the
    ledger. The key files are removed before anything is sent. The kernel's
    decisions about the judge go with the temporary instance, so the report is
    the only lasting record of a run. Both directories are the user's alone and
    are removed on an error too; a run that is killed leaves the instance's.
  - **The first client speaks Anthropic's Messages API,** with the verdict as a
    closed set in the answer's schema. Another judge is another implementation of
    the `Transport` trait. The request and the stop reasons were checked against
    the provider's documentation on 2026-12-27 (API version `2026-10-21`), and
    **not against the real API**: that is open until a first real run. It asks for
    adaptive thinking and an effort level, so it needs a model that takes both.
  - **"Two different times" is decided here, not by the judge.** The corpus has
    capture times only. For two memories of one time the judge is not offered a
    change over time, and an answer that says so ends the run.
  - **A pair the judge declines is counted as unjudged,** and so is one where it
    stops for any reason but the end of its answer. No other model is asked in its
    place, so that the rate is one model's. A query with such a pair and no
    contradiction is left out of the rate, and the report says how many there were.
  - **The sample is the same every time:** the queries in the order of their ids'
    digests.
  - **The report holds ids and no text.** Each judgment has the model as it names
    itself, the prompt's version and the time.
  - *Not yet built:* captured queries as the source of the sample (D-12).

- **D-35 (2026-12-28, build, one more dependency of the contradiction probe,
  B-12).** `aicortex-eval` also names `rahi-ops`. The kernel of D-33 boots over a
  ledger, a ledger needs a key, and no signing key is handled in this workspace
  (024 FR-001). So the chassis mints the key of the probe's temporary ledger and
  loads it. It is the version that the lock file already has, and nothing uses it
  before the probe lands.

## Verification

```verify:cli
cargo test -p aicortex-eval --locked
```
