---
id: "069-browser-clip-key-amendment"
title: "Amend frozen principle VII: one bounded credential, the browser clip key"
status: draft
kind: "governance"
domain: "governance"
created: "2026-12-16"
authors: ["Bartek Kus"]
implementation: pending
risk: critical
wave: 3
depends_on:
  - "002-memory-thesis"
  - "032-capture-sources-and-webhooks"
# RESTORE ON APPROVAL. While this spec is a draft it claims no existing
# file: the gate refuses any change to a path whose owner is a draft
# (scripts/statecraft/gate.sh ratified(); `extends` counts as ownership),
# so this edge would freeze 000's constitution for every other pull
# request. The change that flips `status` to `approved` MUST restore it
# as a live `extends` entry, verbatim, and make the amendment of B-1 in
# the same change:
#   extends:
#     - { spec: "000-aicortex-bootstrap", unit: "standards/spec/constitution.md", nature: additive }
references:
  - { unit: { kind: file, path: "standards/spec/constitution.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/002-memory-thesis/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/032-capture-sources-and-webhooks/spec.md" }, role: context }
summary: >
  Constitution principle VII is frozen: this repository mints no credential
  and accepts no static shared key. Spec 032 B-8 asks for a signed-webhook
  fallback for a browser extension that cannot hold an OAuth session, and
  that fallback needs a signing key no platform supplies. On 2026-12-16 the
  owner ruled that the fallback is built. This amendment states the one
  exception that ruling needs, bounds it, and leaves every other word of
  principle VII standing.
---

# 069: Amend principle VII for the browser clip key

## 1. Purpose

The constitution's amendment section requires a frozen principle to change
only through an amendment spec that states the principle, the change, the
reasoning, and the specs invalidated, with a human approval on the record.
Spec 032 recorded the owner's ruling (032 D-2) and the AI review of its
pull request (#216) correctly refused a decision entry as the vehicle for a
change to a frozen principle. This spec is the vehicle.

## 2. Territory

The text of principle VII in `standards/spec/constitution.md`, owned by
000 and extended here only when this spec is approved, and the matching
refusal in spec 002 section 6.

## 3. Behavior

- **B-1 (the principle).** Principle VII currently reads: "This repository
  mints no credential, keeps no account row, and accepts no static shared
  key in a header, a query string, or a configuration file." The approving
  change appends one sentence to it: "The one exception is the browser clip
  key of spec 032 (069): minted per binding when the subject links a
  browser, returned once, verifying only clip requests to that binding,
  whose clips are always quarantined, revoked with the binding and erased
  with the scope." No other word of VII changes.
- **B-2 (the bound).** The exception holds only while every one of these
  holds, and code that breaks one contradicts VII again: the key is 32
  random bytes minted at the subject's authenticated request; it is shown
  once; it authenticates only `POST /webhooks/browser` for its own binding
  and no read, no other route and no other scope; a clip it signs is
  stored quarantined and never admitted active; deleting the binding
  revokes it; erasing the scope erases it (014).
- **B-3 (the thesis).** Spec 002 section 6 refuses "a static shared key".
  The approving change records in 002 a dated decision naming this
  amendment as the one exception, and section 6's refusal (one key, for
  every user of every deployment) stays refused.
- **B-4 (no second exception).** Any further credential originating in
  this codebase needs its own amendment spec; this one is not a precedent
  that widens.

## 4. Functional requirements

- **FR-001.** After approval, principle VII carries B-1's sentence and no
  other change.
- **FR-002.** Spec 002 carries a dated decision citing this spec.

## 5. Acceptance criteria

- **AC-1.** `spec-spine check --fail-on-warn` and `spec-spine lint
  --fail-on-warn` pass with the amended constitution.

## 6. Out of scope

The fallback's implementation (032). Any change to principles VI, IX, X or
XI. Any credential other than the browser clip key.

## 7. Resolved decisions

- **D-1 (2026-12-16, the owner's ruling).** Asked whether 032 B-8's signed
  fallback should be built, given that it needs a key minted here, the
  owner chose to build it. Reasoning: B-8 names the fallback as a
  requirement for browsers that cannot hold a session; the key is
  narrower than any credential the static-key refusal was written against
  (one key per binding, one route, quarantined output, revocable); and the
  alternative leaves those browsers without capture.
- **D-2 (2026-12-16, specs invalidated).** None. 032 D-2 already records
  the ruling and is consistent with B-2. Spec 002 section 6 is amended by
  B-3, not invalidated.

## Verification

```verify:cli
spec-spine check --fail-on-warn
spec-spine lint --fail-on-warn
```
