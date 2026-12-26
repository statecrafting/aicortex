---
id: "068-operator-gate-override"
title: "The operator gate override: one refused candidate admitted by a person, bound to its refusal, ledgered, and queued for acknowledgement"
status: approved
kind: feature
domain: memory
created: "2026-12-14"
authors: ["Bartek Kus"]
implementation: complete
risk: critical
wave: 2
depends_on:
  - "013-write-gate-and-redaction"
  - "014-memory-lifecycle-and-erasure"
  - "020-http-api-and-scopes"
summary: >
  Spec 013 B-5 says a refusal can be overridden per candidate by an
  operator-authenticated call, and 013 FR-003 and D-8 bind an override to
  exactly one candidate, but no surface calls `Gate::evaluate_overridden`,
  and spec 023 D-4 leaves the producer of its `GateOverride` review item to
  the spec that defines the operator override path. This is that spec. A
  person holding `memory.admin` on a scope resubmits a refused candidate
  naming the refusal's Decision; the content must reproduce that Decision's
  keyed digest, so the override admits exactly the bytes that were refused
  and nothing else. A refusal is overridden at most once, the admission
  appends exactly one Decision naming the operator, and a `GateOverride`
  review item is opened so a second look is on record.
establishes:
  - "crates/aicortex-curate/src/gate_override.rs"
  - "crates/aicortex-curate/tests/gate_override.rs"
  - "crates/aicortex-store/src/gate_override_table.rs"
extends:
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/memory_repo.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/repo.rs", nature: additive }
  - { spec: "013-write-gate-and-redaction", unit: "crates/aicortex-store/src/decision_key.rs", nature: additive }
  - { spec: "013-write-gate-and-redaction", unit: "crates/aicortex-gate/src/lib.rs", nature: additive }
  - { spec: "013-write-gate-and-redaction", unit: "crates/aicortex-gate/tests/capture.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/lib.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/routes.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/src/review.rs", nature: additive }
  - { spec: "023-review-and-promotion", unit: "crates/aicortex-curate/Cargo.toml", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/013-write-gate-and-redaction/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/023-review-and-promotion/spec.md" }, role: context }
---

# 068: The operator gate override

## 1. Purpose

The write gate (013) refuses a candidate that looks like a secret, an
injection, or an oversized body, and it is right to be strict: a refusal
stores nothing but a keyed digest (013 B-9), and there is no flag that turns
the gate off (013 B-5). Strict detectors have false positives, though: a
long identifier the entropy detector reads as a token, a PEM header quoted
in a runbook. 013 B-5 answers that with a per-candidate override by an
operator, and 013 D-8 made "per candidate" a property: `Override` names the
one memory it admits and `Gate::evaluate_overridden` refuses any other. What
was never written is the path that produces an `Override`: who may ask, how
the request is tied to the refusal it answers, and what record it leaves.
Spec 023 D-4 left its `GateOverride` review item without a producer for the
same reason. This spec supplies both, and it serves the thesis's admission
responsibility (spec 002) and constitution XIII: memory content never enters
the decision chain, an override included.

The hard part is the binding. Capture mints a memory id per request
(`MemoryId::now_v7`), and a refused candidate is not stored, so there is no
row an override can point at. What a refusal does leave is its Decision,
carrying a digest of the normalized content under a key minted for that one
Decision. Resubmitting the content and reproducing that digest proves the
override is for exactly the bytes that were refused.

## 2. Territory

`crates/aicortex-curate/src/gate_override.rs` holds the override service
and its route handler; the route is mounted beside 023's review routes
through the API's extension seam, so no router of 020 is edited. The override
record table is `crates/aicortex-store/src/gate_override_table.rs`, added to
012's migrations. 013's `decision_key.rs` gains one verifying read: given a
key id, a scope and normalized bytes, whether the digest matches, without
ever returning the key or the bytes. 023's `review.rs` gains the producer
that opens a `GateOverride` item. Tests are
`crates/aicortex-curate/tests/gate_override.rs`.

## 3. Behavior

- **B-1 (the route).** `POST /gate/overrides` takes a scope, the id of the
  refusal Decision, the reason code being overridden, a justification, and
  the candidate in the shape `POST /capture` takes (020 `CandidateIn`). It
  answers with the admitted memory's id, the override Decision's id, and the
  review item's id. The route is HTTP only: the MCP surface (021) MUST NOT
  expose it, so no assistant can override the gate.
- **B-2 (who may override).** The caller MUST be an interactive principal (a
  person's token; a client credentials token is refused, as 023 B-5 refuses
  one for promotion) holding `memory.admin` on the scope. The subject is the
  only identity: the operator recorded is the token's `sub`.
- **B-3 (the binding).** The refusal Decision MUST be a gate refusal in the
  same scope, for the reason code the request names. The candidate is
  normalized as the gate normalizes it (013 B-8), and the digest under the
  refusal's key MUST equal the digest the Decision carries, compared in
  constant time. Then the service mints the memory id, builds the
  `Override` for that id, and calls `Gate::evaluate_overridden`, which
  re-evaluates the candidate and refuses unless it is still refused for the
  named code (013 D-8) and passes every other check (amended 2026-12-26, D-9).
  A refusal whose key is gone (erased with its scope,
  014) cannot be overridden.
- **B-4 (once).** A refusal Decision is overridden at most once. The override
  record holds the refusal Decision's id under a unique constraint, and the
  admission, the record, the review item, and the Decision's outbox entry
  commit in one transaction (the capture rule).
- **B-5 (what is admitted).** The memory is stored `Active` with
  `trust: Assertion`, whatever the candidate claimed, and carries the
  override marker in its provenance (013 B-5). Its source is the candidate's,
  and its actor is the operator.
- **B-6 (the Decision).** A successful override appends exactly one Decision
  of kind `gate.override`, naming the operator subject, the scope, the
  refusal Decision, the reason code, and the new memory id. It carries
  neither the content nor the justification: the justification is operator
  prose that may quote what was refused, so it lives in the override record,
  which erasure of the memory or the scope destroys.
- **B-7 (the review item).** A successful override opens one `GateOverride`
  review item (023 B-1) whose subject is the admitted memory. It resolves by
  `acknowledge` (023 D-4), which appends 023's `review.acknowledge` Decision.
  An unacknowledged item does not hold the memory back: the override admits,
  and the item is the record that a second person looked.
- **B-8 (not an oracle).** A digest comparison tells the caller whether their
  bytes are the refused bytes, which makes a mismatch an answer to a guess.
  A mismatch is answered with one problem type that does not say which check
  failed among digest, scope and reason code, and it is counted on the
  refusal. After three mismatches the refusal is locked: every further
  request for it is refused without a comparison.
- **B-9 (refused overrides are ledgered).** A request refused at B-3 or B-8
  appends a refusing Decision of kind `gate.override_refused` naming the
  operator, the scope and the refusal Decision, so an attempt is on record
  even when nothing was admitted. A request refused at B-2 is the API's
  ordinary authorization refusal and appends nothing.

## 4. Functional requirements

- **FR-001.** An override admits exactly one candidate and appends exactly
  one `gate.override` Decision naming the operator subject (013 FR-003,
  through a served route).
- **FR-002.** An override whose content differs from the refused content by
  one byte after normalization is refused, and nothing is stored.
- **FR-003.** A second override of the same refusal Decision is refused,
  including two concurrent requests, of which exactly one succeeds.
- **FR-004.** A client credentials token, a token without `memory.admin` on
  the scope, and a token for another scope are each refused, and the refused
  content is not echoed in any response.
- **FR-005.** After three mismatches a correct resubmission is refused too,
  and four refused attempts leave four `gate.override_refused` Decisions.
- **FR-006.** No Decision appended by this path contains the content or the
  justification, asserted by searching the serialized chain for both
  fixtures' strings.
- **FR-007.** Erasing the admitted memory destroys the override record and
  its justification; erasing the scope makes the refusal impossible to
  override (its key is gone).
- **FR-008.** The MCP tool list contains no tool that reaches this path.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-curate --locked --test gate_override`
  passes, covering B-1 to B-9 and FR-001 to FR-008 against a served cell.
- **AC-2.** A full round on a served cell: a capture refused by the entropy
  detector, its override by a person's token, the memory returned by
  recall with the override marker, the `GateOverride` item acknowledged, and
  `Ledger::verify()` green over the chain that holds all of it.

## 6. Out of scope

- An override of a quarantine. A quarantined memory is stored and resolved
  by 023 B-3 (`Admit`); it needs no override.
- Bulk override, or an override that names a reason code rather than one
  refusal. 013 B-5 forbids anything that acts as a switch.
- An operator console. The route is the surface; a dashboard is later work.
- Changing a detector or its threshold. That is 013's rule data, with its
  own corpus (013 FR-005).

## 7. Resolved decisions

- **D-1 (2026-12-14, draft, the binding is the refusal's digest).** The
  override names the refusal Decision and must reproduce its keyed digest.
  Rejected: storing refused content for later override, which 013 B-9 and
  constitution XIII forbid; and binding to a client-chosen memory id, which
  capture does not have.
- **D-2 (2026-12-14, draft, `memory.admin` and a person).** The operator is
  a person holding `memory.admin` on the scope, on the product router. 020
  D-6 reserved `memory.admin` with no route using it; this is its first.
  Rejected: the chassis's operator surface (043 B-3), which is gated by an
  operator role rather than a scope owner's grant, and which would make an
  override of a user's memory something a deployment operator does without
  the scope owner.
- **D-3 (2026-12-14, draft, no dependency on 023).** This spec extends 023's
  units without depending on 023. 023 cannot reach `complete` while its
  `GateOverride` item has no producer, and a spec that depended on 023 could
  not be built before 023 was complete, so each would wait on the other.
  When this spec lands, 023's status records the producer as met here.

- **D-4 (2026-12-14, build, reading the refusal).** The refusal Decision is
  read from the decision outbox by id, an indexed read
  (`decision_outbox_decision_id`, which this spec's migration adds), and,
  when the outbox no longer holds it, by a linear walk of
  `Ledger::records()`, because the chassis exposes no read by id. The walk
  is proportional to the chain; overrides are rare operator acts, so the
  cost is accepted until rahi offers a lookup. A refusal that only an
  archived segment holds is not found, and is refused like any other
  unbound request. Both reads are bound to the caller as owner: the outbox
  read keeps only a row whose Decision names a scope the caller owns, and
  the walk applies the same test, so a refusal recorded in another
  subject's scope is never read and is refused as not found. The binding
  is to the owner, not to the request's scope, because a request naming
  the wrong one of the caller's own scopes is a mismatch that B-8 counts.
- **D-5 (2026-12-14, build, where AC-2 sees the marker).** Recall envelopes
  carry no provenance (019), so AC-2 asserts that recall returns the
  overridden memory by id and reads the override marker from the stored
  memory itself. The recall envelope is not widened.
- **D-6 (2026-12-14, build, an override that would merge).** When the
  admitted content is already held in the scope, capture merges into the
  existing row, which keeps that row's actor and provenance. An override
  then would record an admission it did not make, so it is refused and the
  refusal stays open (B-5).
- **D-7 (2026-12-14, build, scope and record).** The refusal's scope is
  rebuilt only among the caller's own scopes and must equal the request's
  scope, so `memory.admin` on a scope reaches only refusals in it (B-2,
  B-3). The override record is erased with its memory as a 014 derivative,
  and with its scope through the key it names (`ON DELETE CASCADE` to
  `decision_key`). The new table is schema version 19, not additive:
  an older binary could not erase it. Curate gains `aicortex-gate` to
  build the `Override`, and `aicortex-mcp` as a dev-dependency for FR-008.
- **D-8 (2026-12-25, build, what the digest covers).** An override is bound
  to the whole refused submission, its title and media included; a refusal
  captured with a title is captured again before it can be overridden. The
  gate's digest material therefore holds the normalized text, the normalized
  title and every media reference, each behind its length. A submission of
  text alone keeps the material it had, so its refusals need nothing. The two
  forms differ from their first byte: the longer one opens with U+001F before
  the scope, the other with the scope's owner, so a text that begins with
  U+001F, which normalization keeps, cannot make one read as the other. The
  route takes no media (020 `CandidateIn`), so a refusal of a submission with
  media is captured again without it, or is not overridden through this route.
- **D-9 (2026-12-26, amendment, the owner's decision of 2026-12-26, what an
  override lifts).** An override lifts only the check it names, and the remaining
  checks still run. A candidate that another check refuses or would quarantine is
  refused, and counts as a mismatch (B-8). The store counts the title toward its
  ceiling as the gate does (013 D-15), and no override lifts the store's own
  ceiling. The shape of an override does not change. This amends B-3, 013 B-5
  and 012 B-8. An override that names a later refusal while an earlier one
  stands is refused by the same walk, so the gate no longer compares the two
  codes first; a test holds every such pair.
- **D-10 (2026-12-26, build, tests only).** Tests now hold two rules that none
  held: an override that would only merge into a memory the scope already holds
  is refused and changes nothing in it (B-5), and what a caller sends as a
  refusal's id is recorded only when it is one (B-6, B-9). No requirement
  changes.

## Status

- **2026-12-14.** `implementation: complete`. B-1 to B-9 and FR-001 to
  FR-008 hold in `cargo test -p aicortex-curate --locked --test
  gate_override` (10 passed, `spec-spine verify 068`), against a served
  cell: AC-1. AC-2 is
  `ac2_entropy_override_recall_acknowledge_and_verify`: a capture the
  entropy detector refuses, its override by a person's token, recall
  returning the memory with the marker on the stored row (D-5), the
  `GateOverride` item acknowledged, and `Ledger::verify()` green. The
  workspace's tests pass (`cargo test --workspace --locked`). Two tests
  that pinned the migration list's end were made to follow it (D-7).

- **2026-12-14.** `status: approved` by the owner. The six `extends` edges
  held in the draft's `# RESTORE ON APPROVAL` block are restored verbatim.
  `implementation: pending`.

## Verification

```verify:cli
cargo test -p aicortex-curate --locked --test gate_override
```
