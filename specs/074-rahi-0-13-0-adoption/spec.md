---
id: "074-rahi-0-13-0-adoption"
title: "Move every chassis pin to rahi 0.13.0 together"
status: approved
kind: "tooling"
domain: "chassis"
created: "2026-12-26"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 4
depends_on:
  - "071-rahi-0-12-0-adoption"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "deny.toml", nature: additive }
references:
  - { unit: { kind: file, path: "specs/010-chassis-adoption-and-workspace/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/071-rahi-0-12-0-adoption/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/020-http-api-and-scopes/spec.md" }, role: context }
obligations:
  - { id: "I-1", kind: invariant, text: "All rahi crates in the resolved tree resolve to one exact version, 0.13.0, the version the workspace pins, and action-gate-core resolves once, at the version the workspace pins.", anchor: "3-behavior" }
  - { id: "R-1", kind: requirement, text: "Every chassis-only waiver in deny.toml is re-checked against the 0.13.0 tree: removed when it no longer matches, and kept with its reason updated to name 0.13.0 when it still does.", anchor: "3-behavior" }
  - { id: "R-2", kind: requirement, text: "The manifest's schema_version stays one the pinned chassis reads: the same major as rahi_types::MANIFEST_SCHEMA_VERSION and no newer (070 B-4).", anchor: "3-behavior" }
summary: >
  The nine rahi crates are pinned at `=0.12.0` (spec 071). rahi 0.13.0 adds
  three operator verbs for Rauthy's IP blocks and users, bounds the size of
  one transaction, stores cache values under a reserved key prefix, sends
  Rauthy one observed client address, and disables Rauthy's profile pictures
  by default. This spec moves all nine pins in one change, keeps the manifest
  at schema 1.0.0, and re-runs the supply-chain revisit spec 010 requires at
  a chassis bump. A trial of the bump needed no code change.
---

# 074: rahi 0.13.0 adoption

## 1. Purpose

Constitution VI makes the chassis a versioned dependency, never a fork, and
spec 010 pins it exactly so that a chassis bump is one reviewable change.
Specs 046, 058, 059, 066, 070 and 071 set the shape: all nine crates move
together, the exact pin is kept, and `deny.toml` is revisited against the
new tree.

What rahi 0.13.0 changes, and what each change means here:

- **Operator verbs (rahi 058).** `idp blocks`, `idp unblock` and
  `idp delete-user`. `apps/aicortex` calls only `rahi_cli::run`, so the
  binary gains them with no code here.
- **`rahi_cli::Verb` is `#[non_exhaustive]` (rahi 030 D-12).** Nothing here
  matches on it.
- **The cache's reserved key prefix (rahi 012 D-12).** A value cached by an
  earlier build is not read by this one. aicortex caches two things: the
  key that signs listing cursors (020 D-11) and the answers remembered for
  an `Idempotency-Key` (020 B-8). B-4 states the effect. rahi does not
  support a downgrade across this change: going back means restoring a
  backup taken before the upgrade.
- **A bound on one transaction (rahi 064).** A transaction whose encoded
  size exceeds `rahi_store::MAX_TRANSACTION_BYTES`, 7.75 MiB, is refused
  with `Error::Validation`. The batch limits this workspace already keeps
  were chosen for a smaller log entry and do not change.
- **One observed client address (rahi 061).** On an `https` origin the
  `/auth/*` proxy sends Rauthy the address rahi observed and drops the
  client's own address headers. A deployment behind trusted proxies sets
  `RAHI_TRUSTED_PROXY_HOPS` to their number. `IdpConfig` gains a field for
  it, and nothing here builds an `IdpConfig`.
- **Profile pictures are disabled by default (rahi 065).** aicortex uses
  none.

## 2. Territory

No new file. The nine `rahi-*` lines of the workspace manifest (spec 010),
`deny.toml` for the revisit, and `Cargo.lock`, which moves with the manifest.

## 3. Behavior

- **B-1 (one version, nine crates).** All nine chassis crates move from
  `=0.12.0` to `=0.13.0` in one commit. `action-gate-core` stays at
  `=0.3.1`, the version rahi-kernel 0.13.0 pins. The exact-pin form is kept.
- **B-2 (no test moves).** The version tests read the workspace pin (066
  D-4, 070 B-2), so no test is edited for this bump.
- **B-3 (the manifest stays at schema 1.0.0).** `manifest.toml` keeps
  `schema_version = "1.0.0"`, so its hash does not move and no deployment
  needs `migrate --adopt-manifest` for this bump.
- **B-4 (what the upgrade forgets).** The first start on 0.13.0 mints a new
  cursor key, so a listing in progress starts again, as 020 D-11 already
  allows for a cleared cache. An `Idempotency-Key` answered before the
  upgrade is not replayed after it: the request is handled as new, and
  014 B-2's fingerprint merge keeps identical content from becoming a second
  memory. No stored memory changes.
- **B-5 (no new chassis setting is made here).** This cell sets no new
  environment variable and overrides no new `Cell` method. The number of
  trusted proxies is the operator's to declare.
- **B-6 (the supply-chain revisit runs again).** `cargo deny check` runs
  against the 0.13.0 tree. Each chassis-only advisory ignore and exact
  version skip in `deny.toml` is checked: one that no longer matches is
  removed, and one that still matches keeps its reason, updated to name
  0.13.0. Nothing is relaxed.

## 4. Functional requirements

- **FR-001.** `fr001_046_every_rahi_package_resolves_to_one_version`
  passes with every resolved `rahi-*` package at `0.13.0`.
- **FR-002.** Spec 059's FR-003 holds: its test, whose name carries that
  spec's numbering (`fr003_059_action_gate_core_resolves_once`), passes
  against the workspace pin.
- **FR-003.** `b4_fr003_the_manifest_is_closed_and_the_migrations_are_assembled`
  passes with the manifest at `1.0.0` against the 0.13.0 chassis constant.

## 5. Acceptance criteria

- **AC-1.** `cargo test --workspace --locked` passes on the 0.13.0 tree.
- **AC-2.** `cargo deny check` passes with no unmatched ignore or skip,
  and section 7 records which chassis-only waivers the 0.13.0 tree still
  needs.

## 6. Out of scope

Any deployment's own upgrade and its backup. Documentation of the new
operator verbs and of `RAHI_TRUSTED_PROXY_HOPS` in the deployment guide
(spec 044). New uses of the transaction bound.

## 7. Resolved decisions

- **D-1 (2026-12-26, wave).** Wave 4. The contract maps waves to ordinals
  only through 059, so no range names 074. Every chassis adoption before it is
  in wave 4 for the reason 070 D-5 gives: it belongs with the packaging whose
  CI it must pass, not with a product wave.

- **D-2 (2026-12-26, the trial of the bump).** rahi `v0.13.0` is a signed
  tag, and all nine crates are on crates.io at 0.13.0 with trusted-publishing
  data. On a local branch from `273a021c`, never pushed, only the nine pins
  and `Cargo.lock` moved. No code and no test needed a change. Clippy over
  the workspace with warnings denied is clean, and `cargo test --workspace
  --locked` passed 1038 with 0 failed and 4 ignored. Eight rahi crates
  resolve once each, at 0.13.0; `rahi-harness` is a pin no member depends on
  (071 D-5). `MANIFEST_SCHEMA_VERSION` is `1.1.0` and `action-gate-core` is
  `=0.3.1`, both as before. `cargo deny check` passes with no unmatched
  ignore or skip, so every chassis-only waiver is still needed (quick-xml
  0.39.4, age 0.12.1 with basic-toml and crypto-bigint 0.5, curve25519-dalek
  4.1.3 beside 5.1.0, tower-http 0.6.11 beside 0.7.1).

- **D-3 (2026-12-26, approval).** Approved by the owner's decision of
  2026-12-26, with D-2's facts, B-4's effects and the missing downgrade in
  front of them. Q-1 of the draft is settled as recommended: this approval
  lands alone, then `Cargo.toml`, `Cargo.lock` and `deny.toml` with the build
  record, as 071 D-3. The spec is complete when the second lands.

- **D-4 (2026-12-26, build record, step 2).** All nine pins moved to `=0.13.0`.
  `Cargo.lock` resolves eight rahi crates once each, at 0.13.0, from crates.io;
  no member depends on the ninth, `rahi-harness` (071 D-5). `action-gate-core`
  stays at 0.3.1. No code and no test was edited (B-2), and the manifest stays at
  `1.0.0` (B-3). B-6's re-check on this tree found what D-2 did: every
  chassis-only ignore and skip still matches, so none is removed, and each reason
  names 0.13.0. `cargo deny check` passes with no unmatched ignore or skip.
  Clippy with `-D warnings` is clean, and `cargo test --workspace --locked`
  passes (1066 passed, 0 failed, 4 ignored). AC-1 and AC-2 hold, and the spec is
  complete.
  - *An earlier run failed one test* on an overloaded machine: 016's scan of
    20,000 chunks ran out of its 2 second budget. The two versions then ran that
    test in turn, ten times each, under that load: 0.12.0 failed four times and
    0.13.0 six. So the load fails it with either version.
  - *Is 0.13.0 slower?* Ten runs could not say, so the scan was timed without a
    budget: twenty rounds, each with 20 scans on each version, in alternating
    order on the same loaded machine. The median scan took 1.34 s on 0.12.0 and
    1.39 s on 0.13.0, and the fastest 0.74 s and 0.69 s. The median ratio of the
    rounds, new to old, is 1.04 (95% bootstrap interval 0.93 to 1.11). That shows
    no slowdown, and one of more than about a tenth is unlikely.

## 8. Open questions

None. D-3 settles Q-1 of the draft.

## Verification

```verify:cli
cargo tree --workspace --locked -i rahi-store@0.13.0
cargo test -p aicortex --locked --test cell
cargo test --workspace --locked
cargo deny check
```
