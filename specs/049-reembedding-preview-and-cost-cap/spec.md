---
id: "049-reembedding-preview-and-cost-cap"
title: "Re-embedding: a dry run that reports counts and cost, and an approved total cap before any remote call"
status: approved
kind: "feature"
domain: "memory"
created: "2026-10-25"
authors: ["Bartek Kus"]
implementation: in-progress
risk: high
wave: 4
depends_on:
  - "015-embedding-pipeline"
  - "041-privacy-and-egress-boundary"
establishes:
  - "crates/aicortex-embed/src/preview.rs"
  - "crates/aicortex-embed/src/spend.rs"
  - "crates/aicortex-embed/tests/preview.rs"
  - "crates/aicortex-store/src/embedding_spend_table.rs"
  - "crates/aicortex-store/tests/embedding_spend.rs"
  - "crates/aicortex-store/src/embedding_pass_table.rs"
  - "crates/aicortex-store/tests/embedding_pass.rs"
extends:
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/lib.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/operator.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/activation.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/worker.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/tests/worker.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/config.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/migrations.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-store/src/embedding_memory.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/src/embedding.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/service.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/deployment.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/provider.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/remote.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/src/embedding_service.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/src/embedding_preflight.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/local.rs", nature: additive }
  - { spec: "018-retrieval-and-recall-trace", unit: "crates/aicortex-recall/tests/common/mod.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/search.rs", nature: additive }
  - { spec: "040-retrieval-evaluation", unit: "crates/aicortex-eval/src/runner.rs", nature: additive }
  - { spec: "040-retrieval-evaluation", unit: "crates/aicortex-eval/tests/runner.rs", nature: additive }
  - { spec: "053-host-library-mode", unit: { kind: crate, id: "aicortex-external-host-fixture" }, nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/src/decision_ref.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/lifecycle.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
amends:
  - "015-embedding-pipeline"
amends_sections:
  - "3-behavior"
references:
  - { unit: { kind: file, path: "docs/design/00-lineage.md" }, role: context }
  - { unit: { kind: file, path: "specs/041-privacy-and-egress-boundary/spec.md" }, role: constraint }
summary: >
  Spec 015 B-9 makes a model change a migration: a new revision is marked
  active and a re-embed pass runs over the scope. With the local provider
  that pass costs CPU time. With a remote provider it sends every chunk of
  a scope out and is billed per token, and nothing in 015 tells the
  operator how much before it starts or stops it at an amount they chose.
  This spec amends 015 B-9: every re-embed pass can be previewed with no
  provider call, reporting the work and its estimated cost, and a pass
  that would call a remote provider is refused until an operator approves a
  finite total cost cap, which admission enforces batch by batch.
---

# 049: Reembedding preview and cost cap

## 1. Purpose

A re-embedding pass is the most expensive operation this product can start
with one call: it touches every chunk of a scope. gbrain, a prior memory
system whose observed behavior this corpus cites as context through the
lineage table in `docs/design/00-lineage.md` (never its code, and never as
an authority over this spec), treats its migration path accordingly
(`gbrain://embedding-migration-consent`): a preview
that reports counts and estimated cost with no provider call, then an
operator-approved finite total cost cap, where consent to run is not a
substitute for the cap and raising the cap authorizes a larger total
rather than resetting what was already spent.

Spec 015 is built and complete, and today its build links no remote
transport (015 D-27), so no pass can spend money yet. That is exactly the
moment to fix the rule: the cap has to exist before the first remote
transport does, or the first remote re-embed will run without one. This
spec serves constitution XV, whose declared ceiling bounds where content
may go but not how much of it, and 041 B-6, which says a batch is bounded
and metered.

## 2. Territory

A `preview` module and a `spend` module in `aicortex-embed`, with tests.
Additive extensions of 015's operator routes (a dry-run form and a cap
parameter on the re-embed verb, a status field), its activation path (a
remote revision enqueues no billable work without a cap), its worker
(admission before each remote batch), its configuration (declared prices),
and its migrations (one table for authorizations and debits, and one that
marks which pending work belongs to a pass; amended 2026-12-23, D-13). 015's
own behavior for the local provider is unchanged.

## 3. Behavior

- **B-1 (amends 015 B-9).** Where 015 B-9 says changing the active model
  "enqueues a re-embed pass over the scope", this spec's B-2 to B-8 govern
  how that pass is previewed, authorized, and admitted. For a local
  provider the pass is enqueued as before; for a remote provider it is
  enqueued only under an authorization (B-4).
- **B-2 (preview).** `POST /operator/embedding/reembed` with `dry_run:
  true` reports, per scope and for the target revision: memories, chunks,
  chunks already embedded under the target revision, chunks to embed,
  estimated input tokens, and estimated cost. It makes no provider call,
  writes nothing, and enqueues nothing. The estimate uses the provider's
  declared token counting and its declared price per unit from
  configuration; when either is missing the preview says `pricing
  unknown` rather than guessing.
- **B-3 (local costs nothing).** A local provider's preview reports a cost
  of zero and needs no cap. Its pass runs as 015 B-9 describes.
- **B-4 (the cap is required for remote work).** A re-embed pass that
  would call a remote provider is refused before any call unless the
  request carries a finite, positive total cost cap approved by an
  authenticated operator. Unknown pricing refuses the pass. The
  authorization is recorded as a ledger Decision naming the operator
  subject, the scope, the target revision, the cap, and the preview it was
  approved against. Confirming the verb is not a cap, and no configuration
  default supplies one.
- **B-5 (admission per batch).** Before each remote batch the worker
  debits a conservative ceiling for that batch (its token count at the
  provider's maximum price, with the declared request overhead) against
  what remains of the authorization. The debit is one atomic
  compare-and-debit in a single store transaction: it reads the authorized
  total and the spent amount and records the debit only if the result stays
  within the cap, so concurrent workers or leaders can never both be
  admitted against the same remainder. A batch that would cross the cap is
  not dispatched; the pass pauses, reports `cap_reached` with the spent and
  remaining amounts, and leaves its outbox rows pending, so no memory is
  lost (constitution XI). After a batch completes, its debit is settled:
  the batch's ceiling debit is replaced by the provider's reported usage
  where it reports one (spent = spent - ceiling + reported), and is kept
  at the ceiling where it reports none. A settled debit is never below
  zero. Settlement records what was actually billed, so a report above the
  batch's ceiling is settled at the reported amount rather than hidden: the
  overrun is recorded as an anomaly naming the batch, the ceiling, and the
  reported usage, and when the settled total reaches or passes the cap the
  pass pauses at `cap_reached` and admits no further batch. The cap is
  therefore a hard bound on what admission authorizes at ceiling prices,
  not on what a provider may bill: a provider that bills above its declared
  maximum price can push settled spend past the cap by the overrun of the
  batches already dispatched, and by nothing more. That exposure is stated
  in the preview and in the status of B-7, and the recorded anomaly names
  its amount.
- **B-6 (the cap is a total).** An authorization covers one `(scope,
  target revision)`. Raising it records a new Decision for a larger total;
  it never resets the amount already spent. The raise is committed in the
  same transaction that clears the pass's `cap_reached` state, and the
  worker's admission reads the current authorized total from the store
  before every batch, so a paused pass resumes on the worker's next
  admission check from its still-pending outbox rows, with no separate
  trigger. A new authorization whose cap
  does not exceed the current authorized total is refused, naming the
  authorized and spent amounts, and records no Decision. Spent amounts survive restarts
  and leader changes because they live in the store.
- **B-7 (visible; amended 2026-12-22, D-3).** `GET
  /operator/embedding/status` reports, per scope with a remote pass, the
  authorized total, the spent amount, the remaining amount, and whether the
  pass is paused at its cap. `preflight` reports deployment-wide totals of
  the same amounts and the number of paused passes, and names no scope.
- **B-8 (ordinary capture is unchanged).** Embedding a newly captured
  memory under the active revision is not a re-embed pass and is not
  governed here; it remains under 015 and 041's metering.
  The worker tells the two apart by a marker, one row per scope, model
  revision and memory (amended 2026-12-23, D-13). The re-embed pass writes it
  in the transaction that stages the work, and only when no queue row exists
  yet for that memory and revision. The marker is removed in the transaction
  that completes the work or ends it as dead, by erasure of the memory or
  the scope, and by a capture that merges into the memory (D-14). Work without
  a marker is ordinary and is never held at a cap.

## 4. Functional requirements

- **FR-001.** A dry run over a fixture scope reports the recorded counts
  and estimate, and a fake remote provider records zero calls.
- **FR-002.** A remote re-embed request without a cap, with a zero,
  negative, or non-finite cap, or with unknown pricing is refused, and the
  fake provider records zero calls.
- **FR-003.** With a cap that covers two of three batches, exactly two
  batches are dispatched, the pass reports `cap_reached`, and the third
  batch's outbox rows remain pending.
- **FR-004.** Raising the cap resumes the pass from where it stopped, and
  the reported spent amount is cumulative across both authorizations and
  across a restart.
- **FR-005.** A local provider's re-embed pass runs with no cap, exactly as
  015's tests describe.
- **FR-006.** Each authorization and each raise appears in the ledger once,
  naming the operator subject; a raise to a cap equal to or below the
  current total is refused and appears nowhere in the ledger.
- **FR-007.** A fake provider that reports usage above a batch's ceiling
  is settled at the reported amount, the anomaly is recorded, and once the
  settled total reaches the cap no further batch is dispatched.
- **FR-008.** Two workers admitting batches concurrently against a cap
  that covers only one of them dispatch exactly one batch.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-embed --locked --test preview` passes.
- **AC-2.** `cargo test -p aicortex-embed --locked` passes, so 015's own
  acceptance still holds.

## 6. Out of scope

A remote transport itself, which 015 D-27 leaves unlinked and a later
spec adds. Cost limits on ordinary capture-time embedding, which belong
with 041's metering. Choosing or recommending a model. Pricing data
fetched from a provider at run time, which would be egress; prices are
operator configuration.

## 7. Resolved decisions

- **D-1 (2026-10-25, this spec).** A new spec with an `amends` edge on
  015 rather than an edit of 015 B-9. 015 is approved and complete; adding
  a requirement to it would make its built code non-conformant to its own
  text without any change to that code. This is the same instrument 048
  used to amend 001.
- **D-2 (2026-10-25, this spec).** Admission debits a conservative ceiling
  before each batch rather than the preview's estimate. The preview is an
  estimate and can be low; the cap is a promise and must not be.
- **D-3 (2026-12-22, amendment, the owner's decision of 2026-12-22).** B-7
  asked `preflight` for per-scope figures, but 015 D-28 keeps scope keys out
  of `preflight`, and it stands. Per-scope figures are in the operator status
  route only; `preflight` carries totals.
- **D-4 (2026-12-22, build, the dependency check of 048 D-2).** This spec
  starts while 041 is `pending`, under the owner's decision of 2026-12-22
  (spec 048 D-2, pull request 239). 041 is ordering-only here: 015, the other
  dependency, is complete, and nothing below uses anything 041 has yet to
  build. B-8 leaves capture-time embedding to "015 and 041's metering" and so
  excludes it; B-5 settles from the usage the provider reports, not from a
  meter of 041; section 1 cites 041 B-6 as a reason only. What a remote pass
  goes through, the governed `RemoteProvider`
  (`crates/aicortex-embed/src/remote.rs`) and the ceiling check of
  `EmbeddingConfig::check`, is 015's and on the default branch. 041's two
  freezes, on that file and on `apps/aicortex/manifest.toml`, constrain this
  spec and supply nothing to it. FR-001 to FR-008 name a fake provider or a
  local one, so no linked transport is needed to test them. This spec stays
  `in-progress` until 041 completes and its own acceptance holds.
- **D-5 (2026-12-22, build, declared prices).** B-2 names a declared token
  counting and a declared price without saying what they are. Both are read
  with the remote provider's configuration:
  `AICORTEX_EMBED_BYTES_PER_TOKEN`, a whole number of UTF-8 bytes per input
  token, applied to each chunk and rounded up; and
  `AICORTEX_EMBED_PRICE_MICROS_PER_MILLION_TOKENS` with
  `AICORTEX_EMBED_PRICE_CURRENCY`, whole millionths of the currency's unit per
  million input tokens and a three-letter code. Money is integer micro-units
  and a cost rounds up. An absent price or counting gives `pricing unknown`;
  a malformed one, or a price with no currency, is a configuration error as
  every other malformed embedding variable is (015 D-23). A price of zero is
  accepted as declared. The maximum price and request overhead of B-5 come
  with admission.
- **D-6 (2026-12-22, build, the preview's target).** A preview is for the
  active revision, the only one 015's pass can be staged for. When the
  configured provider is not the one the active model came from, the counts
  are reported and the price is `pricing unknown`, because the configuration
  speaks only for the model it names. Previewing a model before it is
  activated is not supported: it has no revision until activation records one,
  and whether B-2's "target revision" is meant to include it is left to the
  owner.
- **D-7 (2026-12-22, build, what a preview counts).** The preview walks the
  scope's live memories in bounded pages and splits each one that has no
  vector under the target with the worker's own function, so it counts the
  chunks a pass would send, once each: retries are not estimated. Memories the
  worker would refuse before a provider call (no text, or above its bounds)
  are reported as `refused_memories` and add no chunks. A memory whose job is
  already queued or dead-lettered is still counted as to embed. A dry run
  covers the whole scope, so one that carries a `cursor` or a `limit` is
  refused. A local provider's tokens are counted with its pinned tokenizer,
  and reported as unknown while that artifact is absent; its cost is zero
  either way.
- **D-8 (2026-12-22, build, where the spend record lives).** The one table of
  section 2 is `embedding_spend`, in `aicortex-store` beside every other
  table, and its migration is not additive (046 B-2): an older binary would
  neither erase the rows with a scope nor read the cap. One row with an empty
  batch id is the authorization of a `(scope, target revision)`; every other
  row is the debit of one dispatched batch. The spent amount is not stored:
  it is the sum of the debits. The cap of B-5 is enforced by the single
  statement that inserts a debit, so it holds across processes and leaders.
- **D-9 (2026-12-22, build, what pauses and what resumes).** A refused batch
  and a settlement that brings the settled total to the cap both set the
  pause, in the transaction that decided it. Settled total means the settled
  debits; a debit still in flight counts against admission and does not by
  itself pause the pass. A paused pass admits no batch, including a smaller
  one that would fit and including after a later settlement frees room, and
  only a raise clears the pause.
- **D-10 (2026-12-22, build, amounts and names).** An authorization has one
  currency, that of the declared price (D-5); a raise or a ceiling in another
  one is refused, because the two cannot be added. A cap, a ceiling and a
  report are each at most 10^15 micro-units, so sums stay inside an integer;
  a larger report is refused and the debit keeps its ceiling. A batch id
  names one dispatch and is debited once: a retry is another dispatch. The
  recorded anomaly of B-5 is the debit row itself, which holds the batch, the
  ceiling and the report.
- **D-11 (2026-12-22, build, erasure and spend).** The spec does not say what
  erasing a scope does to spend that has happened. Scope erasure deletes the
  authorizations and the debits with every other row of the scope, so no
  approval outlives the data it was given for; an authorization made
  afterwards starts from nothing spent. A batch in flight during the erasure
  finds no debit to settle. The Decisions about the spending stay in the
  chain, as for any erasure. Keeping the amounts instead would keep data
  about an erased scope. Confirmed by the owner's delegation (decisions item
  97), not by the owner in person.
- **D-12 (2026-12-22, build, no caller yet).** The store operations have no
  production caller. Nothing authorizes, admits or settles until the worker,
  the operator route and the Decision of B-4 are built, and no authorization
  may be exposed without that Decision staged in its transaction. They now are
  (D-17, D-20).

## Status (2026-12-22, in progress)

Built: B-1 to B-8 with FR-001 to FR-008, except the two points below. The build
links no remote transport (015 D-27), so no pass can call a remote provider
yet. This spec stays `in-progress` until 041 completes (D-4).

**Before a remote provider is linked,** a raise must wake the work it frees.
Today held work resumes by itself, up to a day after the raise (D-18). The call
this needs is requested of Rahi.

**Open question for the owner (FR-002, D-20).** FR-002 says that a remote
re-embed request without a cap is refused. A pass over a large scope takes
several requests, one for each page, and each is such a request. As built, a
request without a cap is accepted while an authorization exists for exactly that
scope and revision, in the provider's currency, and the pass is not paused; in
every other case it is refused. A request that carries a cap is always a new
authorization or a raise under B-6, also on a later page: it is refused unless
the cap is larger. What can be spent is the same under either reading, because
the cap is a total (B-6). Read strictly, FR-002 needs a larger cap for every
page. Which reading holds is not settled here.

**Open question for the owner (B-5, D-17).** B-5 says that a batch which would
cross the cap "leaves its outbox rows pending". As built, a held row is in state
`failed` in Rahi's queue table, with the time of its next attempt. It is not
lost, does not become dead, and is counted as held and never as a failure. A
row left in state `pending` would be claimed again before every newer capture,
because the queue serves the oldest first, and that is against B-8. Whether B-5
allows this is not settled here.

- **D-13 (2026-12-23, amendment, the owner's decision of 2026-12-23, decisions
  item 128).** Drafted 2026-12-22 and approved with D-14. B-8 exempts a new capture from the cap,
  but capture work and re-embed work are staged by one function, under one
  key, with nothing that records the origin, and section 2 allowed one table
  only. Section 2 now allows a second table, the marker of B-8. Rejected:
  treating any memory older than the revision as pass work, which needs no
  table but would hold a merge or a review approval of an old memory at the
  cap, against B-8. A marker must not outlive its work, or it would later
  charge the wrong thing. The build proves both directions: a capture made
  while a pass is at its cap is embedded, and work of the pass is held.
- **D-14 (2026-12-23, amendment, the owner's decision of 2026-12-23, decisions
  item 128).** The marker table of D-13 is approved, and a merge releases: a
  capture that repeats a memory whose pass work is pending removes the marker
  in its own transaction. The memory is then embedded as a new capture is, and
  its cost is outside the cap.
- **D-15 (2026-12-23, build, how a marker is written and erased).** The marker
  table is `embedding_pass_marker`, in `aicortex-store`, and its migration is
  not additive (046 B-2): an older binary would end or erase work and leave
  the marker. "No queue row exists yet" is judged for the exact identity under
  which the work is staged and for a row in any state, by the statement that
  writes the marker. That statement comes before the one that stages the work;
  after it, it would see the row just staged and never mark. A retry is not an
  end and keeps the marker; a dead item that is put back later is ordinary
  work. Erasing a scope runs in batches, and each batch removes the markers of
  the memories that are erased or absent. A memory not yet reached keeps its
  marker, because its work is still queued and unmarked it would escape the
  cap. Capture and erasure remove markers now; the worker does not write or
  read them yet, so there are none.
- **D-16 (2026-12-23, build, the worker and the marker).** A pass writes the
  marker of each memory it selects, before the work. The worker removes it in
  the transaction that completes the work, also when there was nothing left to
  embed, or records it as dead: attempts used up, a claim that expired on the
  last attempt, or a memory held in quarantine. Work returned to the queue
  because the model was switched off, or because a quarantine was lifted
  meanwhile, has not ended and keeps it. Nothing reads the marker until
  admission is built, so what is embedded does not change.

- **D-17 (2026-12-23, build, held work).** The worker holds an item of a pass
  when its cap is reached (class `cap_reached`), or when there is no
  authorization in the provider's currency or no declared maximum price (class
  `not_authorized`). Held work keeps its marker, does not count against the
  retry budget, and never becomes dead: a paused pass is checked before the
  budget is, so claims that expired do not end it either. After a raise, the
  budget counts only attempts made since the item was last held and since the
  raise. The worker's report,
  the queue figures, the status route, `preflight` and the metrics count it as
  held, apart from pending and dead, and it does not set the age of the oldest
  pending item. A pass that is paused stages no more work.
- **D-18 (2026-12-23, build, how long held work waits).** The delay starts at
  one hour and doubles to 24 hours; Rahi waits between half of it and all of
  it. Every check of a held item writes one attempt record, which stays until
  its receipt's retention ends. By calculation, not measurement, that is about
  6 records on the first day and 1 to 2 a day after it for each item, so for
  20,000 items about 120,000 and then about 27,000 a day. The number of items
  does not grow during a pause (D-17).
- **D-19 (2026-12-23, build, ceiling and settlement).** A ceiling is the bytes
  of each text divided by the fewest bytes a token stands for, rounded up, plus
  the request's own tokens, at the maximum price. Usage the provider reports in
  tokens is settled at the same price. A call that failed, timed out or
  reported nothing keeps its ceiling, because it may have been billed; so does
  a batch whose worker stopped before settling. The provider says whether its
  calls are billed. The maximum price and the overhead are operator
  configuration (D-21).
- **D-20 (2026-12-23, build, the operator's request).** For a remote provider,
  `POST /operator/embedding/reembed` takes `cost_cap_micros`, a whole number,
  with `currency`. It previews the pass, then records the authorization or the
  raise together with one Decision, `embedding.authorize_spend`, and then
  stages the work. The Decision names the operator's subject, the scope, the
  target, the cap and the preview's counts and estimate. The work is
  staged for the revision that was approved, also when another model becomes
  active meanwhile. A pass is staged in pages. As built, a later page needs no
  cap of its own; whether FR-002 allows that is an open question for the owner
  (Status). If staging fails after the authorization is recorded, the
  authorization stands and the request is repeated without a cap. A cap given to a local provider, or with a dry run, is refused.
- **D-21 (2026-12-23, build, the declared maximum).** The maximum price is
  `AICORTEX_EMBED_MAX_PRICE_MICROS_PER_MILLION_TOKENS`, in the currency of the
  price and not below it, and the overhead is
  `AICORTEX_EMBED_REQUEST_OVERHEAD_TOKENS`. Neither has a default: while one is
  absent the pricing counts as unknown for B-4 and a cap is refused. The
  counting of D-5 serves the estimate and the ceiling, so the declared number
  should be the fewest bytes a token stands for; a larger one makes both low.
- **D-22 (2026-12-23, build, what is shown).** The status route lists each
  remote pass of the scope with its amounts and its state, `open` or
  `cap_reached`. `preflight` prints one line of totals for each currency,
  because amounts in two currencies cannot be added. The exposure B-5 asks for
  is a sentence in the preview and in the status.
- **D-23 (2026-12-23, build, every provider says whether it is billed).** A
  provider must declare whether its calls are billed; the declaration has no
  default, so leaving it out does not compile. A default of "in this process"
  would let a provider that sends text out run a pass without a cap. One that
  wraps another passes on its answer, and the provider recall uses, which
  cannot know, answers that it is billed at an unknown price, so work of a pass
  would be held.
- **D-24 (2026-12-26, build, tests only).** Tests now hold four rules that none
  held: how long held work waits (D-18), a report too large to be an amount,
  which leaves the debit at its ceiling (D-10), a cap refused for a provider in
  this process (B-3, D-20), and a paused pass shown as paused by the status
  route and by `preflight` (B-7, D-22). No requirement changes.

## Verification

```verify:cli
cargo test -p aicortex-embed --locked --test preview
cargo test -p aicortex-embed --locked
```
