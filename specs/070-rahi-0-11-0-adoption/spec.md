---
id: "070-rahi-0-11-0-adoption"
title: "Move every chassis pin to rahi 0.11.0 together, so native client scopes may be dotted"
status: approved
kind: "tooling"
domain: "chassis"
created: "2026-12-17"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 4
depends_on:
  - "066-rahi-0-10-2-adoption"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "deny.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/010-chassis-adoption-and-workspace/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/066-rahi-0-10-2-adoption/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/021-mcp-server/spec.md" }, role: context }
obligations:
  - { id: "I-1", kind: invariant, text: "All rahi crates in the resolved tree resolve to one exact version, 0.11.0, the version the workspace pins, and action-gate-core resolves once, at the version the workspace pins.", anchor: "3-behavior" }
  - { id: "R-1", kind: requirement, text: "Every chassis-only waiver in deny.toml is re-checked against the 0.11.0 tree: removed when it no longer matches, and kept with its reason updated to name 0.11.0 when it still does.", anchor: "3-behavior" }
  - { id: "R-2", kind: requirement, text: "The manifest's schema_version is one the pinned chassis reads: the same major as rahi_types::MANIFEST_SCHEMA_VERSION and no newer.", anchor: "3-behavior" }
summary: >
  The nine rahi crates are pinned at `=0.10.2` (spec 066). rahi 0.11.0 is
  the first release whose native client accepts a dotted scope such as
  `memory.read` (rahi 038 D-15), which spec 021's native-client change
  waits for. It also adds governed TLS connections (`net.connect`, manifest
  schema 1.1.0), post-sign-in landing, dynamic client registration served
  by Rauthy, and Rauthy 0.38.4, and it takes action-gate-core 0.3.1. This
  spec moves all nine pins and action-gate-core in one change, makes the
  two tests that wrote a chassis-coupled literal read it from its source,
  keeps the manifest at schema 1.0.0, and re-runs the supply-chain revisit
  spec 010 requires at a chassis bump.
---

# 070: rahi 0.11.0 adoption

## 1. Purpose

Constitution VI makes the chassis a versioned dependency, never a fork, and
spec 010 pins it exactly so that a chassis bump is one reviewable change.
Specs 046, 058, 059 and 066 set the shape: all nine crates move together,
the exact pin is kept, and `deny.toml` is revisited against the new tree.

rahi's CHANGELOG for 0.11.0 says a 0.10.2 volume opens unchanged, a
manifest naming `schema_version = "1.0.0"` hashes exactly as before (no
`migrate --adopt-manifest`), and a cell that calls only `rahi_cli::run`,
as `apps/aicortex` does, needs no code change. What changes for a consumer:

- **038 D-15 (#250).** A native client's scope may contain `.` and
  uppercase letters, as Rauthy accepts. This is what spec 021 waits for.
- **059 (#251, #252).** A second egress kind, `net.connect`, and manifest
  schema `1.1.0`, which a manifest using `net.connect` must name. This
  cell declares no `net.connect` grant (spec 067 is the first that would).
- **057 (#257).** `Cell::landing()` (default `/`); the default post-sign-in
  `Location` is `<origin>/`, not `<origin>`.
- **052 (#233, #238, #245).** Under the default `RAHI_IDP_REGISTRATION`,
  Rauthy serves `/auth/v1/clients_dyn`; `preflight` gains a
  `registration` check. A self-registered client that requests no
  algorithm is still signed EdDSA until 052 B-3 ships (rahi 0.12.0).
- **053 D-30 (#258).** Upstream Rauthy 0.38.4; access tokens also carry
  `auth_time` and `amr`.
- **Dependencies.** `action-gate-core` 0.3.1, which rahi-kernel 0.11.0
  requires exactly.

## 2. Territory

No new file. The nine `rahi-*` lines and the `action-gate-core` line of
the workspace manifest (spec 010), `deny.toml` for the revisit, and the
binary test that asserts the resolved chassis and the manifest's schema
(`apps/aicortex/tests/cell.rs`). `Cargo.lock` moves with the manifest.

## 3. Behavior

- **B-1 (one version, nine crates).** All nine chassis crates move from
  `=0.10.2` to `=0.11.0` in one commit, and `action-gate-core` from
  `=0.3.0` to `=0.3.1` with them, because rahi-kernel 0.11.0 pins it
  exactly and the workspace may resolve it only once (spec 059 FR-003).
  The exact-pin form is kept.
- **B-2 (the action-gate-core test reads the pin).** Spec 059 FR-003's
  test asserts that `action-gate-core` resolves once, at the version the
  workspace's exact pin names, read from `Cargo.toml` as spec 066 D-4 made
  FR-001 read the rahi pin. The literal `"0.3.0"` goes.
- **B-3 (the manifest stays at schema 1.0.0).** `manifest.toml` keeps
  `schema_version = "1.0.0"`: it declares no `net.connect` grant, rahi
  0.11.0 reads it unchanged, and its hash does not move, so no deployment
  needs `migrate --adopt-manifest` for this bump. The spec that first
  declares a `net.connect` grant moves it to `1.1.0` with that grant.
- **B-4 (the schema test asserts what 010 D-7 meant).** 010 D-7 put the
  manifest's `schema_version` beside the chassis's constant "so a chassis
  bump that moves the major fails in this test rather than at boot". The
  test asserts exactly that: the manifest's major equals the chassis
  constant's major, and the manifest's version is no newer than the
  constant. Equality is no longer required, since a chassis minor that
  adds a schema feature this cell does not use must not force a manifest
  hash change.
- **B-5 (no new chassis behavior is turned on).** This cell sets no new
  environment variable and overrides no new `Cell` method; `landing` keeps
  its default.
- **B-6 (the supply-chain revisit runs again).** `cargo deny check` runs
  against the 0.11.0 tree. Each chassis-only advisory ignore and exact
  version skip in `deny.toml` is checked against the new tree: one that no
  longer matches anything is removed, and one that still matches keeps its
  reason, updated to name 0.11.0. Nothing is relaxed.

## 4. Functional requirements

- **FR-001.** `fr001_046_every_rahi_package_resolves_to_one_version`
  passes with every resolved `rahi-*` package at `0.11.0`.
- **FR-002.** `fr003_059_action_gate_core_resolves_once` passes, reading
  the expected version from the workspace pin (B-2).
- **FR-003.** `b4_fr003_the_manifest_is_closed_and_the_migrations_are_assembled`
  passes with the manifest at `1.0.0` against a chassis constant of
  `1.1.0`, and `fr003_070_a_schema_is_readable_within_its_major_and_no_newer`
  shows the rule refuses another major and a newer minor (B-4).

## 5. Acceptance criteria

- **AC-1.** `cargo test --workspace --locked` passes on the 0.11.0 tree.
- **AC-2.** `cargo deny check` passes with no unmatched ignore or skip,
  and section 7 records which chassis-only waivers the 0.11.0 tree still
  needs.

## 6. Out of scope

Spec 021's native-client scopes and its AC-2 run, which land on 021 after
this. A `net.connect` grant and schema 1.1.0 (spec 067). The live-rauthy
fixture's image pin, and spec 043's and 044's operational adoption of
Rauthy 0.38.4 and the registration endpoint.

## 7. Resolved decisions

- **D-1 (2026-12-17, owner approval).** The owner approved this spec as
  written: the manifest stays at schema 1.0.0, the schema test asserts the
  major and no-newer rule of B-4, and the bump lands in the two pull
  requests of D-3.

- **D-2 (2026-12-17, build trial).** A trial on main's tree with the nine
  pins at `=0.11.0` and action-gate-core at `=0.3.1`: `Cargo.lock`
  resolves each rahi crate once, at 0.11.0; clippy `-D warnings` passed;
  `cargo deny check` passed with no unmatched ignore or skip; two tests
  failed, the action-gate-core literal (B-2) and the schema equality
  (B-4). With those two satisfied, `cargo test --workspace --locked
  --no-fail-fast` passed: 592 passed, 0 failed, 3 ignored.

- **D-3 (2026-12-17, two pull requests).** The policy-isolation guard
  (spec 044 section 3.3) refuses a pull request that changes `Cargo.toml`,
  `Cargo.lock` or `deny.toml` together with anything but their owning
  spec, as 066 D-4 found. So this spec lands in two, in order: (1) this
  spec and the two test changes of B-2 and B-4, which pass on the 0.10.2
  tree; (2) the manifest, lock and `deny.toml` alone, with the build
  record. Implementation is complete when (2) lands.

- **D-5 (2026-12-17, wave).** The contract maps waves to ordinals only
  through 059, so no range names 070. This spec takes wave 4, as every
  chassis adoption before it did (046, 058, 059 and 066 all declare wave 4
  whatever their ordinal): a chassis bump belongs with the proof and
  packaging wave whose CI it must pass, not with a product wave.

- **D-6 (2026-12-17, build record, step 2).** All nine pins moved to
  `=0.11.0` and action-gate-core to `=0.3.1`; `Cargo.lock` resolves each
  rahi crate once, at 0.11.0, and action-gate-core once, at 0.3.1. B-6's
  re-check: every chassis-only ignore and skip still matches (quick-xml
  0.39.4, age 0.12.1 with basic-toml and crypto-bigint 0.5,
  curve25519-dalek 4.1.3 beside 5.1.0, tower-http 0.6.11 beside 0.7.1),
  so none is removed and each reason names 0.11.0. `cargo deny check`
  passes with no unmatched ignore or skip; `cargo test --workspace
  --locked` passes (593 passed, 0 failed, 3 ignored) with clippy
  `-D warnings`. AC-1 and AC-2 hold, and the spec is complete.

## 8. Open questions

None.

## Verification

```verify:cli
cargo tree --workspace --locked -i rahi-store@0.11.0
cargo test -p aicortex --locked --test cell
cargo test --workspace --locked
cargo deny check
```
