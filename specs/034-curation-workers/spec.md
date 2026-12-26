---
id: "034-curation-workers"
title: "Curation: atomize, enrich, consolidate, expire, digest, all bounded and reversible"
status: approved
kind: "kernel"
domain: "memory"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: in-progress
risk: high
wave: 3
depends_on:
  - "033-observatory-and-agent-ingestion"
establishes:
  - "crates/aicortex-curate/src/worker.rs"
  - "crates/aicortex-curate/src/expire.rs"
  - "crates/aicortex-curate/src/kinds.rs"
  - "crates/aicortex-curate/src/stale.rs"
  - "crates/aicortex-curate/src/split.rs"
  - "crates/aicortex-curate/src/atomize.rs"
  - "crates/aicortex-curate/src/consolidate.rs"
  - "crates/aicortex-curate/src/undo.rs"
  - "crates/aicortex-curate/src/control.rs"
  - "crates/aicortex-curate/src/enrich.rs"
  - "crates/aicortex-curate/src/edges.rs"
  - "crates/aicortex-curate/tests/edges.rs"
  - "crates/aicortex-curate/tests/cycle.rs"
  - "crates/aicortex-curate/src/digest.rs"
  - "crates/aicortex-curate/src/schedule.rs"
  - "crates/aicortex-curate/tests/curate.rs"
  - "crates/aicortex-curate/tests/conditions.rs"
  - "crates/aicortex-curate/tests/schedule.rs"
  - "apps/aicortex/src/curation_service.rs"
  - "crates/aicortex-curate/tests/enrich.rs"
  - "crates/aicortex-curate/tests/no_promotion.rs"
  - "crates/aicortex-curate/tests/fixtures.rs"
  - "crates/aicortex-curate/tests/common/grant.rs"
  - "apps/aicortex/tests/grant_taken.rs"
  - "crates/aicortex-curate/tests/compile_fail/"
  - "crates/aicortex-curate/testdata/curation/"
  - "crates/aicortex-store/src/curation_tables.rs"
  - "crates/aicortex-store/src/curation_runs.rs"
  - "crates/aicortex-store/tests/curation_tables.rs"
  - "crates/aicortex-store/tests/curation_runs.rs"
extends:
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/Cargo.toml", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/review.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/routes.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/tests/common/", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/tests/routes.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "016-vector-index-and-scan", unit: "crates/aicortex-index/src/scan.rs", nature: additive }
  - { spec: "018-retrieval-and-recall-trace", unit: "crates/aicortex-recall/src/filter.rs", nature: additive }
  - { spec: "018-retrieval-and-recall-trace", unit: "crates/aicortex-recall/tests/trace.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/src/decision_ref.rs", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/tests/audit.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/src/trust.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/src/lib.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/tests/model.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/tests/compile_fail/", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/promotion.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/tests/review.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "apps/aicortex/tests/promotion_expiry.rs", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-curate/tests/history.rs", nature: additive }
  - { spec: "068-operator-gate-override", unit: "crates/aicortex-curate/tests/gate_override.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/tests/portable/import.rs", nature: additive }
  - { spec: "019-untrusted-content-boundary", unit: "crates/aicortex-recall/tests/boundary.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/lifecycle.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/events.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/memories.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/capture.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/api.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/src/embedding_service.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/drive.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/route.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/019-untrusted-content-boundary/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "docs/design/00-lineage.md" }, role: context }
summary: >
  Without curation a memory store becomes a landfill: long notes that match
  nothing, near-duplicates from three sources, facts that stopped being
  true, and no way to see what a week contained. Five workers address that,
  all sharing one discipline: they run under a lease in bounded batches,
  every change they make is a lifecycle transition that is visible and
  reversible, they never delete, and anything they produce inherits the
  lowest trust class of its inputs. A curator can propose; only a human
  promotes.
---

# 034: Curation

## 1. Purpose

The predecessor's users wrote atomizers, consolidation workers, enrichment
passes, and daily and weekly digests, which says that a store which only
accumulates is not enough (`openbrain://valued-capabilities`). Curation is
also the only answer to near-duplicates, which exact fingerprinting cannot
catch (014 B-10).

The danger is a background process that quietly rewrites what the user
said. Every rule here exists to keep that from being possible.

## 2. Territory

Five worker modules, the scheduler, and their fixtures inside
`aicortex-curate`.

## 3. Behavior

- **B-1 (shared discipline).** Every worker acquires a rahi lease per
  `(scope, worker)` with its fencing token, processes a bounded batch,
  commits each unit of work in one transaction with its outbox effects,
  records progress so it is resumable, and reports counts on the event
  stream. No worker deletes anything: they supersede, expire, quarantine,
  or create.
- **B-2 (atomize).** A long memory is split into atomic memories, each a
  single claim, linked to the original by `derived_from`. The original is
  retained and superseded by the set, so a citation to it still resolves.
  Splitting is deterministic on sentence and section boundaries, with a
  minimum and maximum size, and is skipped for memories under the
  threshold.
- **B-3 (consolidate).** Near-duplicates within a scope are found by
  embedding similarity above a high threshold with the same memory kind,
  confirmed by a lexical check to avoid the failure mode where two
  different facts about the same topic look alike. A confirmed group is
  merged into the earliest memory, the others are superseded pointing at
  it, and all provenance rows are preserved. Below the confirmation
  threshold the group becomes a review item instead (023) rather than an
  automatic merge.
- **B-4 (enrich).** Enrichment fills structure the extractor missed:
  entities, edges, valid-until dates stated in text, and kind
  reclassification. It never edits the body. A stated end date and a wrong
  kind each raise a review item (023), and nothing about the memory changes
  until a person answers. A reclassification records the prior value. (Amended
  2026-12-24, D-37.)
- **B-5 (expire).** The expiry pass of 014 B-5 runs here, plus a staleness
  pass that flags memories whose class has a natural half-life and that
  nothing has referenced in a long time, as review items rather than
  automatic expiry. A reference is an appearance in a persisted recall trace
  (018 B-6), and a scope without traces for the whole period has nothing
  flagged (amended 2026-12-22, D-7).
- **B-6 (digest).** A periodic digest per scope summarizes what arrived,
  what changed, what is waiting in review, and what contradicted itself.
  A digest is itself a memory of kind `Reference`, carries an envelope,
  and inherits the minimum trust class of its sources (019 B-5). Digests
  are opt-in per scope and delivered through the API and the event stream,
  never by mail from this product. A digest stores the ids of the memories it
  quotes, never their text, and renders each quote when it is read (amended
  2026-12-22, D-6).
- **B-7 (reversibility).** Every curator action is a lifecycle transition
  with a recorded decision reference (024), and `POST /curation/{run}/undo`
  reverses a run within a retention window by restoring the superseded
  statuses. A curator that cannot be undone will not be trusted enough to
  be enabled.
- **B-8 (off by default, per scope).** Each worker is enabled per scope
  with its thresholds. A new deployment curates nothing until asked.
- **B-9 (no promotion, ever).** No curator can produce an `Instruction`
  memory; the type system prevents it (011 B-5) and a test asserts it.
- **B-10 (cost).** Workers run within a configured budget per scope per
  period, and a scope that exhausts its budget stops and says so rather
  than running unbounded work over a large store.
- **B-11 (retirement valve; added 2026-10-25, D-3).** A retirement is any
  transition a curator makes that removes a memory, an edge, or a derived
  item from active recall: supersede, expire, or quarantine. Each
  `(scope, worker)` has a valve: at most a configured number of
  retirements per window (default 100 per 24 hours), and, above a small
  floor (default 25), at most a configured share of the worker's own live
  outputs in the scope (default 20 percent). A run whose plan would cross
  either limit is held before it commits anything: it writes nothing,
  retires nothing, leaves the previous state live, records the held plan's
  counts, raises a review item (023), and emits an event. A held run is
  released only by the scope owner's decision recorded in the ledger, which
  admits that one plan and does not raise the valve (amended 2026-12-22, D-5). The valve counts
  across runs in the window, so splitting a large retirement into many
  small runs does not pass it. It sits beside B-7's undo: the undo
  repairs a bad run after the fact, and the valve keeps a bad run from
  becoming large (`gbrain://retirement-valve`).
- **B-12 (an empty result is held without proof; added 2026-10-25,
  D-3).** When a worker recomputes what it derives from a source (a
  memory it atomized or enriched, or the inputs of a digest) and the new
  result is empty where the live result is not, the run is held exactly
  as in B-11, unless the source is proven empty. Proven empty means a fact
  in the store, not the absence of output: the source memory is no longer
  `Active`, or its body is normalized-empty, or a source adapter (030)
  recorded an explicit empty listing with its checkpoint, which is a
  completed run that saw zero items (D-8). An extractor
  that failed, timed out, or returned nothing is never proof.
- **B-13 (a partial result retires nothing; added 2026-10-25, D-3).** A
  batch cut short by B-10's budget, by a lease loss, or by an input bound
  is partial. A partial result is applied additively: it creates what it
  produced and retires nothing, because a missing item in a partial result
  says nothing about the source.

## 4. Functional requirements

- **FR-001.** Over the committed curation fixtures, each worker produces
  the recorded transitions and no others.
- **FR-002.** Consolidation of three near-duplicates leaves one active
  memory, two superseded pointing at it, and three provenance rows.
- **FR-003.** A borderline duplicate pair produces a review item and no
  merge.
- **FR-004.** `undo` restores the exact prior statuses for a run and is
  itself recorded.
- **FR-005.** A digest built from `Assertion` sources has trust class
  `Assertion` and carries envelopes for every quoted memory.
- **FR-006.** A worker interrupted mid-batch resumes without repeating
  completed units.
- **FR-007.** No curator path can construct an `Instruction` trust class
  (compile-fail test).
- **FR-008.** A fixture run planning one more retirement than the valve
  allows writes nothing, leaves every prior status unchanged, and raises
  one review item; two runs in one window whose sum crosses the valve are
  treated the same way on the second run; the scope owner's release admits
  that plan once.
- **FR-009.** An enrichment re-run whose extractor returns no entities for
  a memory that still has live edges is held; the same re-run after the
  memory is superseded retires the edges.
- **FR-010.** A run reserves every budget unit it needs before it changes
  anything, or changes nothing: a scope whose budget cannot pay for the run
  keeps every memory as it was, and the run says it is exhausted. A run marked
  partial (B-13) creates what it produced and retires nothing. (Amended
  2026-12-24, D-36.)

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-curate --locked` passes.
- **AC-2.** On a 50000-memory fixture scope, a full curation cycle
  completes within its budget (recall over the cycle is 040 AC-5; D-9).

## 6. Out of scope

Summarization with a remote model, which would be an egress addition and a
separate decision. Cross-scope consolidation, which would breach scope
isolation (012 B-9).

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Consolidation merges only above a high
  confirmed threshold and refers everything else to review. An aggressive
  merge destroys distinctions the user made deliberately, and the user
  cannot tell it happened.
- **D-2 (2026-09-03, this spec).** Digests are pulled, not mailed. Adding
  outbound mail would add an egress host, a template surface, and a
  deliverability problem to a product whose value is local.

- **D-3 (2026-10-25, amendment, pending owner review).** Added B-11 to
  B-13 and FR-008 to FR-010: a retirement valve per worker and window, a
  hold on empty results without proof that the source is empty, and an
  additive rule for partial results. The observation is
  `gbrain://retirement-valve` (`docs/design/00-lineage.md`): a derived
  writer that is held, writing nothing, when one window would retire too
  much, and that never treats an empty result as proof of an empty source.
  B-7's undo already makes a bad run reversible; these rules bound how much
  damage a run can do before a human sees it, which matters most for the
  failure B-7 cannot see, an extractor that silently returns nothing. The
  defaults are guesses to be measured, not tuned values. The amendment adds
  behavior to an approved spec that no human has reviewed, so this spec
  returns to `status: draft` (constitution V).

- **D-4 (2026-12-22, build, the dependency check of 048 D-2).** This spec
  starts while 033 is `in-progress`, under the owner's decision of 2026-12-22.
  033's code is on the default branch (`agent_session.rs`, `decision_feed.rs`
  and the event schema in `aicortex-ingest`, AC-1 passing) and only its AC-2, a
  real producer's run, is missing. Nothing here uses it: no behavior,
  requirement or criterion of this spec names a session event, and the one
  intake reference, B-12's empty listing, is 030's, which is complete. This
  spec stays `in-progress` until 033 completes.
- **D-5 (2026-12-22, amendment, the owner's decision of 2026-12-22).** The
  scope's owner releases a held plan, not the deployment operator (B-11,
  FR-008). It is their memory, and 023's person-only routes already carry
  such decisions.
- **D-6 (2026-12-22, amendment, the owner's decision of 2026-12-22).** A digest
  keeps no copy of quoted text (B-6). A stored quote would survive its
  source's erasure, against constitution XIII. FR-005 holds on the rendered
  digest: an erased source has no quote to render.
- **D-7 (2026-12-22, amendment, the owner's decision of 2026-12-22).** Staleness
  reads recall traces where they are kept (B-5). Recall does not update a
  memory's last use, so without traces a memory recalled daily would look
  stale. Traces are off by default and have a retention window (018 B-6), so
  a period they do not cover flags nothing.
- **D-8 (2026-12-22, the owner's decision of 2026-12-22).** B-12's "explicit
  empty listing" is a completed 030 run that saw zero items. 030 records no
  other such fact and does not change.
- **D-9 (2026-12-22, amendment, the owner's decision of 2026-12-22).** The
  recall half of AC-2 moves to 040 as its AC-5. It needs 040's corpus, and
  040 depends on this spec through 035, so it could never be met here. This is
  what 040 D-5 did for 018 and 025.

- **D-10 (2026-12-22, build, migration 21).** The curation tables are
  migration 21 (`CURATION_VERSION`), in `aicortex-store` beside 023's for
  023 D-3's reason: `curation_worker`, `curation_budget`, `curation_run`,
  `curation_action`, `curation_held_plan`. The same migration rebuilds
  `review_item` to admit three kinds, `near_duplicate`, `stale_memory` and
  `held_run`, and `decision_ref` to admit one, `curate`, because SQLite
  cannot widen a `CHECK`. Every row is copied with its rowid, by which a
  memory's history orders references of the same second. `curate` names a
  worker's change and its undo alike, the Decision telling them apart. The
  history (024 B-4) reads it as an event with no change to its code, and
  nothing writes it until the workers do.
  It is not additive: an older binary fails on a kind it does not know and
  does not erase these tables. Rows hold ids, labels, counts, times and a
  digest of ids; ids and labels are checked for shape, so prose is refused.
  A scope erasure removes the five tables' rows and the items of the three
  new kinds. With the configuration gone every worker is off, so a worker
  the erasure caught can start, spend and record nothing more. These rows can
  arrive without a memory, so a repeated erasure looks for them too (014
  D-17). A test in `erasure.rs` now fails when a table keyed by scope is
  neither looked for nor excused with a reason; writing it showed that claim
  proposals and admissions (051) were missed as well, and they are now
  looked for.
- **D-11 (2026-12-22, build, what the valve counts).** The window slides: it
  holds every retirement made in the last `window_secs`, plus what each open
  run planned and has not yet made, so an admitted plan is reserved in the
  transaction that admits it. A run that ends gives back what it did not
  use. The allowance is the lesser of the count limit and the greater of the
  floor and the share, so a floor at or above the count limit switches the
  share rule off and the count limit still holds. "The worker's own live outputs" are the memories and
  edges its runs recorded creating that are still active. A worker with none
  (consolidation and expiry never create any) has a share of zero, so the
  floor is its whole allowance: 25 per window by default, not 100. That is
  B-11 read literally, and a scope raises it by raising its floor. Rejected:
  counting the scope's active memories instead, which would let such a
  worker retire more than the text allows.
- **D-12 (2026-12-22, build, a held plan and its release).** A plan is
  identified by a digest of its worker, its retirements (action, subject,
  and a successor that exists beforehand), its number of creations and
  whether it is an unproven empty result. A release admits the next run
  whose plan has that digest, consumes itself in that transaction, and stays
  consumed if the run then fails; a plan that changed is judged afresh. What
  a released plan retires counts against the window, because the valve is
  not raised. The same plan held again while it waits raises no second
  review item. The release is the scope owner's: the store refuses another
  subject, and records the subject and the Decision id (`curation.release`).
- **D-13 (2026-12-22, build, what a run records).** An action is staged into
  the transaction of the change it describes and aborts it when the run is
  not open, the plan's retirements or its creations are used up, or the change
  is already recorded. A run marked partial has no retirements left; it may
  still create what it produced, up to the number it planned (B-13). It keeps the prior and new status with any successor id; a
  reclassification keeps kind labels in the same columns.
- **D-14 (2026-12-22, build, the budget).** The budget is per scope and
  shared by its workers (B-10). A unit is one memory examined, spent before
  the work it pays for and only if the whole request fits. A period starts
  at the first spend after the last one ended. The default is 10000 units
  per 24 hours, a guess to be measured, like D-3's.
- **D-15 (2026-12-22, build, the new review kinds).** The queue lists and
  counts the three kinds. A stale item's subject is the memory, shown to the
  reviewer; a held run's is the held plan's id, which names no memory; a
  near-duplicate's is left to the worker that raises it. No resolution of
  023 answers them, and its reconciliation does not withdraw them; both
  arrive with their producers.
- **D-16 (2026-12-24, build, what fences a change).** B-1 asks for a lease with
  its fencing token. Rahi's fenced batch takes `UPDATE` and `DELETE` only, and
  a change also inserts its record, its Decision and its reference. So a pass
  that takes the lease ends every run still open before it plans, and a change
  of a run that has ended aborts its transaction (D-13). A pass that lost its
  lease can therefore change nothing more. What it committed stays and is no
  longer due, so nothing is done twice (FR-006).
- **D-17 (2026-12-24, build, a held plan holds its worker).** While a held plan
  of a worker waits, the worker plans nothing else in that scope. Without this
  an expiry whose list grows would hold a new plan, and raise a new review
  item, at every pass. At each pass the worker makes the plan again at the size
  it was held with; the list is ordered by the time a memory was true until, so
  more memories falling due do not change it. The wait ends in one of these
  ways:
  - the scope's owner releases the plan, and the next pass runs it;
  - the plan is no longer what the worker would make, because one of its
    memories was erased, changed, or given a later end. The held plan and its
    review item are withdrawn, and what is due now is judged afresh;
  - the scope is erased.

  There is no way to decline. The open review item is the notice, and an owner
  who leaves it open says no; the cost is that the worker does nothing in that
  scope until then.
- **D-18 (2026-12-24, build, the Decision of a run).** The changes of one run
  name one Decision, `curation.run`, staged beside each change and stored once,
  so a run that changes nothing records none. Its actor is the subject who last
  configured the worker, as a lapse names who promoted (023 D-5): the run
  follows from that act.
- **D-19 (2026-12-24, build, expiry).** The pass of 014 B-5 as a run: at most
  100 memories, the longest due first, each in its own transaction. A memory
  that changed since it was read, or is no longer due, is left for the next
  pass.
- **D-20 (2026-12-24, build; open, for the owner).** What happens when more
  memories are due than the valve allows. B-11 holds "a run whose plan would
  cross either limit" and does not say how large a plan a worker should make.
  Built as the cautious reading: the plan is everything due, up to 100, and
  one over the allowance is held whole. With the default valve (D-11), 26
  memories due at once wait for the owner and nothing expires until then. A
  released plan uses up the window, so what is still due after it is held
  again. A scope that wants less asking raises its floor.
  Recommended: keep this. B-11 is there so that a person sees a large
  retirement before it happens. The alternative is a plan of at most what the
  window still allows: a backlog then expires 25 a day by itself, and so do
  many wrong dates, without anyone being asked.
- **D-21 (2026-12-24, build; answered, D-38).** Which memories go stale.
  B-5 names memories "whose class has a natural half-life" and does not say
  which. Built as a default that a scope can change:
  `Observation` after 180 days and `Task` after 90, because these two say how
  something was at a time and the other kinds are meant to stay true.
  The alternatives were every kind, which would ask about lasting facts and
  preferences too, or none until a scope names its own. Both periods are guesses to be measured.
  - The worker is off until a scope enables it (B-8), and a flag only opens a
    review item. No memory expires because of this reading.
  - The periods are thresholds of the expiry worker, `observation_stale_days`
    and `task_stale_days`; 0 means never.
  - A memory is stale when it was not changed in the period and no trace of the
    period returned it. A trace that is older than the period and still kept
    shows that the period is covered (D-7). Traces switched off for a while
    within it leave no sign, so a memory recalled only then can be flagged.
  - The pass has the expiry worker's lease and budget.
- **D-22 (2026-12-24, build, answering a stale item).** A person answers `keep`
  or `expire`; the store records a `review.stale` Decision either way. A kept
  memory is not flagged again for another period. Expiring one is a person's
  act on one memory, so it is no run and does not count against the valve. The
  answer is about the memory as the person was shown it: when it changed since
  the item was opened, both answers are refused, in the transaction that would
  record them. Such an item, and one whose memory is no longer active, is
  withdrawn. This is what D-15 left to the worker.
- **D-23 (2026-12-24, build, what the atomizer splits).** An active memory over
  `atomize_over_bytes` (default 1200). Left alone are memories that a split
  would damage: an instruction (B-9), a correction, a conversation turn (its
  neighbours are its context), one with media, one that is due to expire, what
  the atomizer or the digester made, and a memory whose split a person undid. So
  is a memory one of whose parts the gate would not admit, or whose text the
  scope holds in a memory that is no longer active, because the split would take
  that claim out of recall.
  A memory also waits while an open review item or an open contradiction is
  about it: a person is deciding on that text, and the parts would be recalled
  without the question.
  - A text is cut at blank lines, headings, list items and sentence ends. A
    sentence under `atomize_min_bytes` (default 80) joins the next one. A part
    has at most `atomize_max_bytes` (default 600); only a longer sentence is
    cut inside, between words. All three defaults are guesses to be measured.
  - A stop after a title such as "Dr." or after a single capital, as in "U.S.",
    ends no sentence. The titles are a short English list, so another
    abbreviation can still end a part early.
  - A long text gets longer parts, about 32 at most, so that one memory's
    parts fit one transaction.
  - A pass looks at 200 memories at most and the next one goes on after them,
    from a kept position (D-25), and round to the start. So memories that are
    left alone do not hold up a later one. A pass that finds nothing to split
    records a run, for one unit, only when it did not get round the scope.
- **D-24 (2026-12-24, build, a memory superseded by a set).** The record names
  one successor (011), so the original names its first part. The set is the
  memories that name the original in `derived_from`. A part keeps the
  original's kind, actor, source, title, trust class, importance, time and
  `valid_until`, and names `curate.atomize` as its extractor. When the scope
  already holds a part's text in an active memory, no second one is made and
  that memory stays exactly as it is: it gains no source and does not name the
  original. An undo does not retire it, and an erasure of the original neither
  removes nor marks it. What a reader loses is the link: nothing on that memory
  says that the original repeated it, and the set found through `derived_from`
  lacks that part.
  - The parts are erased with the original (014 D-28). They are stored in the
    transaction that supersedes it, which fails unless the original is active
    and unchanged, so no part of an erased memory is stored. A memory is split
    once: a superseded one is not planned, nor one whose split was undone.
  - Each split is one transaction, and a run reserves every unit it needs before
    it writes. A spent budget therefore changes nothing, for this worker as for the
    others (FR-010, D-36).
- **D-25 (2026-12-24, build, a worker's position).** B-1 asks for progress that
  can be resumed. A worker that reads the whole scope keeps how far it came in
  `curation_position` (migration 29), written by its open run. The migration
  is not additive: an older binary would erase a scope and leave its positions.
- **D-26 (2026-12-24, build, the pair as a review item).** The subject of a
  near-duplicate item is the earlier memory's id and the later one's, joined by
  `+`, and both are shown to the reviewer. A person answers `merge`, which
  supersedes the later memory by the earlier one, or `distinct`. The store
  records a `review.duplicate` Decision either way, and the pair is not asked
  about again. A merge by a person is one act on one pair, so it is no run and
  does not count against the valve. As in D-22, both answers are refused, and
  the item withdrawn, when one of the two changed since the person was asked or
  is no longer active. This is what D-15 left to the worker.
  - The answer says only that two texts say the same, so `merge` decides
    nothing else. It is refused, and says why, while the later one is an
    instruction (023 B-6 demotes it first), while either has an open
    contradiction, while a promotion of the later one waits for an answer, and
    when the two are of different kinds (B-3). `distinct` needs none of this.
  - The reviewer sees both texts whole, with their titles, sources, actor
    kinds, trust classes and `valid_until`. Where those differ, the reviewer
    decides whether the earlier one can stand for both.
- **D-27 (2026-12-24, build, what the consolidator compares).** Each active
  memory is compared once with every vector of the scope, in the order the
  vectors were written. Its position (D-25) is written with what the run asked.
  A new embedding model writes new vectors, which are compared again. Only
  memories that fit one vector take part; the atomizer brings longer ones
  there. Left out are instructions (B-9), corrections, conversation turns and
  memories with media. A vector waits a minute before it is compared, so that
  one written in the same second is not passed over.
- **D-28 (2026-12-24, build, when two memories are one).** A pair is looked at
  when both are of one kind and their similarity is at least
  `consolidate_similar_permille` (default 950). It is merged when both have the
  same title, trust class and `valid_until`, and the same words in the same
  order. Every other pair goes to review. That is strict on purpose (D-1):
  "flight to Oslo" and "flight from Oslo" differ by one small word.
  - Two actors do not keep a pair apart. B-3 asks for one kind only, and the
    same fact noted by two clients is the ordinary duplicate. The later memory
    keeps its own actor and source.
  - A word is what stands between whitespace, so the amount and kind of
    whitespace does not count. Not counted either are upper and lower case, the
    words "a", "an" and "the", and these marks at the start or end of a word:
    full stop, comma, semicolon, colon, question and exclamation mark, quotes,
    apostrophes and round brackets. Nothing else is evened out: a sign, a
    currency, a hyphen or a mark inside a word counts, and so do two Unicode
    forms of one letter, which send the pair to review.
    A bare "A" that means something, as in "vitamin A", is dropped with the
    article, so "vitamin A" and "vitamin" count as the same.
  - `consolidate_confirm_permille` (default 1000) is the share of words two
    texts must have in common, in order. Lowering it is configuration of the
    worker, which only the scope's owner may write (B-8); the route that
    writes it must check that. A number or a negation in only one of the texts
    still sends the pair to review. The negations it knows are English only.
  - While an open review item or an open contradiction is about one of the two,
    they are not merged but go to review: a person is deciding on that text.
  - A merge is recorded as an action of its run with the status before and
    after (D-13), which is what B-7's undo reverses
    (D-29).
  - The similarity is a guess to be measured.
- **D-29 (2026-12-24, build, what an undo does).** The scope's owner undoes a
  run, as with a held plan (D-12), within 30 days of its start; the number is a
  guess. Each memory comes back in its own transaction, the last change first,
  so repeating an interrupted undo finishes it. The Decision is
  `curation.undo`, one per run.
  - A memory comes back only while it is as the run left it. One that was
    erased or changed since stays as it is and is named in the answer. When
    the earlier memory of a merge was erased in between, the later one still
    comes back active, with its own text and source: the owner asked for it.
  - Without more, the next pass would do the same again. An expired memory
    that came back therefore expires only at an end later than the undo, and a
    memory a person brought back is never merged automatically: its pairs go to
    review.
  - What a run retired still counts in the valve's window after an undo, so
    the undo of a bad run does not make room for another one.
  - A memory the run created expires, if nobody changed it since, and the answer
    counts it as `withdrawn`.
- **D-30 (2026-12-24, build, the routes to see, release and undo).** This spec
  names what an owner does and no route for it.
  - `GET /curation` shows each worker's configuration and the latest 50 runs;
    `POST /curation/{run}/undo` and `POST /curation/{run}/release` act on one.
    They return ids, labels, numbers and times, and no memory's text.
  - All three are for a person who owns the scope. The chassis refuses a client
    credentials token for the whole prefix; anyone else gets a 404, for the
    scope as for a run of another scope. Who acts is the token's subject, and
    these routes read no body.
  - The read needs `memory.read`. The other two need `memory.admin`, which
    today gates `POST /gate/overrides` (068 B-2): each lets a person set aside
    what an automatic check or worker decided.
  - D-39 has the routes that configure a worker, and D-40 the schedule.
- **D-31 (2026-12-24, build, the digest).** One memory per scope and period, for
  B-6 and FR-005.
  - Its body is the period, four counts and at most 50 memory ids under each of
    arrived, changed, waiting and contradicted. It has no title and no name of
    anything, because names come from text too. A memory in quarantine is
    counted and not named.
  - A period is 7 days, a guess that `digest_period_days` changes, counted from
    the epoch. Only the last whole one is told, and only once. One in which
    nothing arrived, changed, was contradicted or was raised for review gets no
    digest.
  - It names memories of its own scope only, and all of them are in its
    `derived_from`. So a cascade from any of them erases it (014 B-8). A plain
    erase leaves an id that no longer has a quote.
  - `digest::quote` renders each named memory in an envelope of its own when the
    digest is read (FR-005); no route serves it yet. It still reads a digest
    that an undo expired: recall no longer finds that one, and its owner may
    want to see what it said.
  - Its trust class is evidence when one of them is, or when it names none, and
    otherwise assertion. It is never an instruction, though it may name one
    (B-9).
  - Writing one retires nothing, so it does not count in the valve (B-11); the
    period bounds how many there are. It does spend budget, one unit per memory
    it names and at least one.
  - Undoing the run expires the digest (D-29), and the period is not told again.
  - A digest is known by the extractor in its provenance, the one constant
    `DIGESTER`, in search as in the consolidator. The kind alone decides
    nothing.
  - It is embedded like every memory (015), but no search finds it unless the
    query asks for the kind `reference`: a list of ids answers no question, and
    would take the place of a memory that does. Other references are found as
    before.
  - That is a build decision beside 018 B-1, whose filter covers the memory kind
    and does not say what a query that names none admits, and beside 016 B-2,
    which wants such a condition in the SQL. It changes no result in a scope
    without digests.
  - No other worker acts on one by itself. The consolidator passes over it, the
    staleness pass looks at other kinds, and the expiry pass finds no end on it
    unless a person sets one. The atomizer must pass over it too when it lands.
  - Under each heading the oldest memories come first, by the time they were
    created, so the newest are the ones it may leave out (2026-12-24; until then
    they came in the order of their ids).
- **D-32 (2026-12-24, build, dependency).** `aicortex-curate` depends on
  `chrono`, the workspace's entry and the version already locked, to read a date
  that a memory's text states (B-4). It lands before the code that uses it.
- **D-33 (2026-12-24, build, stated ends; what a run does with an end is
  replaced by D-37).** The first part of B-4: the end a
  memory's own text states. Entities and edges, and a change of kind, come
  later.
  - It is off even where the worker is enabled, until the threshold
    `enrich_stated_ends` is 1.
  - Read as an end is only "valid until" or "expires on" right before a date
    written as 2027-03-01, when it is the only such date in the text, the text
    has no negation, and the day is not over. Another wording gives no end.
  - The end is the first second after that day, in UTC. Nothing else about the
    memory changes: not its body, and not the time it last changed.
  - Left alone are an instruction, a conversation turn, a digest, and a memory
    that has an end already.
  - A run records an end as a created item of kind `derived`, `<memory
    id>:end`. It has no date, because the curation tables hold no memory
    content, a stated date included.
  - Undoing the run reads the date again from the text. It removes the end while
    that is still the date, and the answer counts it as `withdrawn`. When the
    text gives none or another, or the end was moved, it stays and is listed
    under `left`. The memory's status stays too, since an expiry is a run of its
    own.
  - No end is set again on a memory where a person removed one. Today that
    means the undo of the run, because no route sets or clears an end. Such an
    undo does not keep the consolidator from merging the memory.
  - Recall does not look at an end. Only an expiry pass acts on it.
  - A memory is read once, and again after it changed. One that an import
    brings in with older times than the last one read is passed over.
  - Two questions were left for the owner, whether a stated date ends the memory
    and whether a change of kind is made or asked for. D-37 has the answers.
- **D-34 (2026-12-24, no promotion).** A worker holds the subject who configured
  it and the id of a Decision, and those two used to be enough to make a
  `Promotion`. By the owner's decision of 2026-12-24 this is closed in the types:
  making one also takes the grant of 011 D-7, which no worker is given. FR-007's
  compile-fail tests show that a worker with that subject and that Decision makes
  none.
  - *What the types do not close:* a stored promotion is read back from JSON, so
    a worker could write one. A test reads the workers' source, every module but
    those that act on a person's decision, and fails on a line that could (B-9):
    one that names the grant or a stored trust class and its parts, in Rust, in
    JSON or in SQL; that sets `trust` to anything but an assertion; or that
    inserts a memory by hand. A second test shows that each form is caught.
  - *What that test cannot see:* a name put together at run time or split over
    lines, a trust class copied from another memory, a call into another module
    or crate that writes one, and SQL that reaches the column without naming it.
    Review is the guard there.
- **D-35 (2026-12-24, build, the fixture).** FR-001's fixture is one scope and,
  for each pass over it, what the run recorded, what changed, which items a
  person has to answer and which memories are new. The test compares all of it,
  so a transition that is not recorded fails too. Each pass has a scope of its
  own.
- **D-36 (2026-12-24, amendment, the owner's decision of 2026-12-24, "amend
  it").** FR-010 said that a batch interrupted by budget exhaustion creates its
  outputs and retires nothing. No batch can be interrupted that way: a run
  spends its units before the work they pay for, and only if the whole request
  fits (D-14). FR-010 now says what holds, in two halves.
  - *A spent budget changes nothing.* The store's
    `b10_a_scope_spends_its_budget_once_per_period_across_workers` shows that a
    request is paid whole or not at all.
    `b10_fr006_a_spent_budget_stops_the_run_and_an_abandoned_run_is_ended` shows
    it for expiry, and `d31_a_digest_that_names_nothing_costs_one_unit` for the
    digest.
  - *A partial run retires nothing.* The store's
    `b12_b13_an_unproven_empty_result_is_held_and_a_partial_one_retires_nothing`
    shows it, and that such a run still creates what it planned. No worker marks
    a run partial yet.
  - B-13 stands as it is, the rule for any batch that is cut short. It also names
    the budget, which cuts no batch short today.
- **D-37 (2026-12-24, amendment, the owner's decision of 2026-12-24, "034
  kinds: ask me; 034 dates: ask me").** B-4 had enrichment set a stated date and
  change a kind by itself. Now each raises a review item, and nothing about the
  memory changes until a person answers. This replaces what D-33 says of the
  threshold, of the item a run records, and of undoing it. How a date is read,
  and which memories are left alone, stay as D-33 has them.
  - *Dates are built.* The item is of kind `stated_end` and names the memory. It
    holds no date, because the curation tables hold no memory content; the listing
    reads the date from the text and shows it as `stated_end` beside the memory.
  - The answers are `set_end`, after which the memory ends at that time, and
    `no_end`, which leaves it as it is. Either is a `review.end` Decision. A
    memory that was answered for is not asked about again, since its text does
    not change.
  - The answer is about the memory as the person was shown it. When it changed
    or got an end since, both answers are refused, in the transaction that would
    record them, and the item is withdrawn. If the memory only changed, the
    worker asks anew.
  - While the question waits, the other workers pass over the memory (D-28).
  - A person's `set_end` is no run, so no undo takes it back, and no route
    clears an end yet.
  - The threshold `enrich_stated_ends` is gone: the worker asks where it is
    enabled. An enrichment run records no change, so there is none to undo. No
    schedule ever ran the worker, so no end that it set is left over.
  - *Kinds came later* (D-43). The store admitted the item kind `wrong_kind`
    from here on, because a new kind means rebuilding
    `review_item` (D-10), and one migration is better than two.
- **D-38 (2026-12-24, the owner's decision of 2026-12-24, "034 backlog: wait for
  me; 034 stale: observations and tasks").** Both keep what is built. A held plan
  waits for the scope's owner, however long that takes (D-17). `Observation` and
  `Task` go stale and no other kind does (D-21); the two periods stay guesses to
  be measured.
- **D-39 (2026-12-24, build, the routes to configure).** For B-8 and B-10.
  - `PUT /curation/workers/{worker}` replaces a worker's configuration whole,
    and what the body leaves out takes its default. `PUT /curation/budget` sets
    what the scope's workers may examine per period. Who may use them is as in
    D-30, with `memory.admin`.
  - A threshold the worker does not read, or one out of range, is refused, so a
    misspelled name is an error and not a silent default. The ranges keep the
    atomizer's smallest part no larger than its largest.
  - The valve's window and share and the budget's period are checked where they
    are stored, so every caller is held to the same range, and one out of range
    is refused as a bad request.
  - Enabling a worker runs nothing at once: the schedule finds it (D-40).
- **D-40 (2026-12-24, build, the schedule).** B-1 names no times. One service of
  the cell, `curation-schedule`, goes round every scope that enabled a worker
  and gives each pass one bounded turn, in this order: atomize, consolidate,
  enrich, expire, stale, edges, digest. Stale is the expiry worker's and edges
  the enrichment worker's.
  - The next round starts five minutes later, a guess to be measured, or one
    second later when a run left work that can be done now. After a round in
    which something failed it is always five minutes. A pass that fails does not
    keep the others from theirs.
  - A pass that ran out of budget rests for an hour, because each attempt
    records a run and the owner may raise the budget before the period ends.
  - Each run is an event named `curation` with the run's id, how it ended, and
    how many items it created and retired. A held plan is one event of state
    `held`, not one per round; a restart tells it again.
  - What the service remembers is in memory only. The lease of B-1 keeps two
    nodes from working on one scope at once.
  - Stopping the cell stops a pass where it stands. What it committed stays, and
    the next pass does the rest (FR-006, D-16).
- **D-41 (2026-12-24, build, edges that nothing backs; FR-009).** The enrichment
  worker has a second pass, over edges. A source backs an edge while it is
  active, or waits in quarantine. The pass retires an active edge that no source
  backs, and its status becomes `superseded`.
  - *With proof.* Every source is superseded, expired or erased. These edges are
    retired within the valve (B-11, B-12).
  - *Without proof.* A source is still there, but the latest extraction of it is
    newer than the edge and found no entity. 017 D-16 keeps such an edge, and
    this pass holds the plan for the scope's owner. A release retires them.
  - The two are never in one plan. Those without proof come first, so while they
    wait no other edge of the scope is retired (D-17). The questions about dates
    do not wait for it: that pass retires nothing.
  - Left alone is an edge in an open contradiction, which a person decides.
  - Undoing the run brings its edges back. So does undoing the run that retired
    the memory, because the same version of the extractor makes no edge twice
    (017 D-14). What the owner released stays retired then, unless the memory
    that came back still backs it. An edge that came back is never retired by
    this worker again. One whose fact another edge states by now stays retired,
    and an undo of this run lists it under `left`.
  - The pass goes from each edge to its sources and reads a memory by its id. The
    store, left to choose, read every active memory for each edge, and the time
    grew with the square of the scope. A test asks for the query plan.
- **D-42 (2026-12-24, build, a whole cycle; AC-2).** A cycle is over when a round
  of the schedule (D-40) runs nothing. `tests/cycle.rs` runs one over a scope in
  which one memory in a hundred repeats another, one states its end and one is
  due to expire, and checks that each was dealt with and that no run was held or
  ran out of budget.
  - It needs about two units per memory, one to compare it and one to read it,
    and one more for what is retired. The test's budget is 2.1 per memory.
  - Measured once on 2026-12-24, in a release build on one Apple laptop, with
    vectors of 256 numbers: 50000 memories took 990 rounds and 20 minutes, not
    counting the pause between rounds. Every other test run has the same cycle
    over 400 memories; the large one is run by hand, as the file says.
  - The default budget of 10000 units a day spreads the first cycle over 50000
    memories across eleven days. Later cycles look only at what is new or
    changed. The owner can raise the budget (D-39).
  - The test raises the valve, so these figures are of the budget alone. At the
    default valve a worker with few live outputs of its own retires 25 in 24
    hours (D-11). A plan beyond that is held, and the worker retires nothing more
    in the scope until the owner releases it (D-17). So a first cycle with more
    to retire takes as long as those answers do, unless the owner raises the
    limits first.
- **D-43 (2026-12-24, build, a wrong kind; the half D-37 left open).** A text that
  opens with the name of a kind and a colon, as in "Decision: we ship on Friday.",
  names its own kind. When the memory is of another, that is a question of kind
  `wrong_kind` (D-37).
  - Read are the names "observation", "fact", "preference", "decision", "task"
    and "todo", in any case, and only at the very start. Nothing else in a text
    is taken for a kind. "Reference", "person note" and "correction" are not
    read: a digest is a reference, and the other two are about something that one
    word does not name.
  - The listing reads the kind from the text and shows it as `named_kind`. The
    answers are `set_kind` and `keep_kind`. Either is a `review.kind` Decision, and
    that of `set_kind` records the kind before and after (B-4).
  - The kind is part of a memory's fingerprint (014 B-1), so `set_kind` computes
    it anew. When the scope has a memory of that kind and text already, the answer
    is refused and names it, and the question stays open: the person keeps the
    kind, or erases one of the two.
  - As with a date, an answer counts only for the memory as it was shown.
  - The enrichment worker asks. Left alone are the memories D-33 leaves alone
    because of what they are, and a correction. A memory that was answered for is
    not asked about again.
  - One memory can raise both questions. Changing its kind withdraws the one
    about its end, and the worker then asks that anew.
- **D-44 (2026-12-25, build, what a person kept apart stays apart).** D-26 says
  that a pair answered `distinct` is not asked about again. It did not say
  whether the consolidator may still merge the two by itself, and it did, when
  it compared them again (D-27) and D-28 held. This entry adds the rule: the
  consolidator does not merge a pair that a person answered with `distinct`. The
  person saw both texts whole, and equal words do not outweigh that answer.
  - The rule is about the pair. Either of the two is still merged with a third
    memory that says the same. When one run would merge both into one memory
    that way, the later of the two is left as it is.
- **D-45 (2026-12-25, build, tests only).** `tests/conditions.rs` holds the
  conditions that rules of this spec turn on and that no test showed from both
  sides: each condition of a merge and what the workers leave alone (D-23, D-27,
  D-28), what a part keeps (D-24), the lease and the open runs of every worker
  (B-1, D-16), the digest's counts (B-6), the periods of D-21, and what makes two
  plans one (D-12). A test of the routes posts the answers of D-22 and D-26. No
  code and no requirement changes.
- **D-46 (2026-12-26, build, tests only).** Two more rules have a test. An undo
  reads every change of a run, also when they fill more than one page (B-7). The
  service that `serve` declares for the schedule expires what a scope's worker
  should, without anybody asking (B-1). No code and no requirement changes.

## Verification

```verify:cli
cargo test -p aicortex-curate --locked
```
