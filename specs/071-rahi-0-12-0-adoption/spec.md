---
id: "071-rahi-0-12-0-adoption"
title: "Move every chassis pin to rahi 0.12.0 together, so a self-registered client's token is admitted"
status: approved
kind: "tooling"
domain: "chassis"
created: "2026-12-19"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 4
depends_on:
  - "070-rahi-0-11-0-adoption"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "deny.toml", nature: additive }
references:
  - { unit: { kind: file, path: "specs/010-chassis-adoption-and-workspace/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/070-rahi-0-11-0-adoption/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/021-mcp-server/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/020-http-api-and-scopes/spec.md" }, role: context }
obligations:
  - { id: "I-1", kind: invariant, text: "All rahi crates in the resolved tree resolve to one exact version, 0.12.0, the version the workspace pins, and action-gate-core resolves once, at the version the workspace pins.", anchor: "3-behavior" }
  - { id: "R-1", kind: requirement, text: "Every chassis-only waiver in deny.toml is re-checked against the 0.12.0 tree: removed when it no longer matches, and kept with its reason updated to name 0.12.0 when it still does.", anchor: "3-behavior" }
  - { id: "R-2", kind: requirement, text: "The manifest's schema_version stays one the pinned chassis reads: the same major as rahi_types::MANIFEST_SCHEMA_VERSION and no newer (070 B-4).", anchor: "3-behavior" }
summary: >
  The nine rahi crates are pinned at `=0.11.0` (spec 070). rahi 0.12.0 is
  the first release in which a client that registered itself and named no
  signing algorithm receives an RS256 token, the one algorithm the chassis's
  resource server verifies (rahi 052 B-3, D-18). That is the last chassis gap
  in front of spec 021's AC-2, a real MCP client completing the bootstrap
  against a running instance. The release also makes a bearer principal's
  `issued_at` the token's `iat` (rahi 025 D-13), adds the operator verb
  `idp registration-token` (rahi 060), and makes `preflight` fail a Rauthy
  older than 0.38.4 while registration is advertised (rahi 052 D-19). This
  spec moves all nine pins in one change, keeps the manifest at schema
  1.0.0, and re-runs the supply-chain revisit spec 010 requires at a chassis
  bump. It is drafted before the tag exists so it can be approved the hour
  the tag is cut; section 8 lists what must be checked against the tag.
---

# 071: rahi 0.12.0 adoption

## 1. Purpose

Constitution VI makes the chassis a versioned dependency, never a fork, and
spec 010 pins it exactly so that a chassis bump is one reviewable change.
Specs 046, 058, 059, 066 and 070 set the shape: all nine crates move
together, the exact pin is kept, and `deny.toml` is revisited against the
new tree.

rahi `main` at `ffe9a15` carries everything this spec adopts. What changes
for a consumer, from the merged rahi changes since `v0.11.0`:

- **052 B-3 and D-18 (#259).** Under `RAHI_IDP_REGISTRATION` `token` (the
  default) and `open`, the supervisor sets Rauthy's
  `DYN_CLIENT_DEFAULT_TOKEN_ALG=RS256`, so a self-registered client that
  requests no algorithm is signed RS256 and its token is admitted. A client
  that explicitly asks for EdDSA is still refused on the algorithm. This is
  what spec 021's AC-2 waits for.
- **052 D-19 (#259).** While registration is advertised, `preflight`'s
  `registration` check fails a Rauthy, answering or pinned, older than
  0.38.4. The image rahi 0.12.0 packages is 0.38.4.
- **025 D-13 (#265).** A bearer principal's `issued_at` is the token's
  `iat`, not the validation instant. Which tokens are admitted does not
  change. No aicortex source reads `issued_at`.
- **060 (#263, #264).** A new operator verb, `idp registration-token`, that
  prints the derived registration token. `apps/aicortex` calls only
  `rahi_cli::run`, so the binary gains the verb with no code here.

## 2. Territory

No new file. The nine `rahi-*` lines (and the `action-gate-core` line, if
0.12.0 moves it) of the workspace manifest (spec 010), `deny.toml` for the
revisit, and `Cargo.lock`, which moves with the manifest. The two tests
070 made read their expected version from the workspace pin
(`apps/aicortex/tests/cell.rs`) need no edit.

## 3. Behavior

- **B-1 (one version, nine crates).** All nine chassis crates move from
  `=0.11.0` to `=0.12.0` in one commit. If rahi 0.12.0 pins a different
  `action-gate-core`, the workspace pin moves with it in the same commit,
  because the workspace may resolve it only once (spec 059 FR-003). The
  exact-pin form is kept.
- **B-2 (no test literal moves).** The rahi and action-gate-core version
  tests read the workspace pin (066 D-4, 070 B-2), and the schema test
  asserts 070 B-4's same-major, no-newer rule, so no test is edited for
  this bump unless the tag contradicts section 8's expectations.
- **B-3 (the manifest stays at schema 1.0.0).** `manifest.toml` keeps
  `schema_version = "1.0.0"`, so its hash does not move and no deployment
  needs `migrate --adopt-manifest` for this bump.
- **B-4 (no new chassis behavior is turned on).** This cell sets no new
  environment variable and overrides no new `Cell` method. The RS256
  default is the chassis's own setting under the default registration
  mode, so it is in force without any aicortex change.
- **B-5 (the supply-chain revisit runs again).** `cargo deny check` runs
  against the 0.12.0 tree. Each chassis-only advisory ignore and exact
  version skip in `deny.toml` is checked against the new tree: one that no
  longer matches anything is removed, and one that still matches keeps its
  reason, updated to name 0.12.0. Nothing is relaxed.

## 4. Functional requirements

- **FR-001.** `fr001_046_every_rahi_package_resolves_to_one_version`
  passes with every resolved `rahi-*` package at `0.12.0`.
- **FR-002.** Spec 059's FR-003 holds: its test, whose name carries that
  spec's numbering (`fr003_059_action_gate_core_resolves_once`), passes
  against the workspace pin.
- **FR-003.** `b4_fr003_the_manifest_is_closed_and_the_migrations_are_assembled`
  passes with the manifest at `1.0.0` against the 0.12.0 chassis constant.

## 5. Acceptance criteria

- **AC-1.** `cargo test --workspace --locked` passes on the 0.12.0 tree.
- **AC-2.** `cargo deny check` passes with no unmatched ignore or skip,
  and section 7 records which chassis-only waivers the 0.12.0 tree still
  needs.

## 6. Out of scope

Spec 021's AC-2 run itself (a real MCP client registering, authorizing,
capturing and retrieving against a running instance), which is recorded on
021 after this lands. Spec 022's AC-2, which follows 021's. The live-rauthy
fixture's image pin (`scripts/live-rauthy.sh`, draft spec 072; D-3). Spec 043's and 044's operational adoption of the
registration-token verb.

## 7. Resolved decisions

- **D-1 (2026-12-19, wave).** Wave 4, as every chassis adoption before it
  (070 D-5).

- **D-2 (2026-12-19, approval, by the owner's delegation of 2026-12-18).**
  Approved by the owner's delegation of 2026-12-18, under the owner's
  instruction of 2026-12-19 to proceed with the recommended options, and
  only once the v0.12.0 tag existed, as the draft's Q-3 required.

- **D-3 (2026-12-19, the draft's open items, as recommended).**
  (Q-1) The live-rauthy fixture stays out of this spec; its move to
  upstream Rauthy 0.38.4 is drafted separately as spec 072. (Q-2) Two pull
  requests, as 070 D-3: this approval alone, then `Cargo.toml`,
  `Cargo.lock` and `deny.toml` alone with the build record; implementation
  is complete when the second lands. (Q-3) Approval is conditional on the
  tag, and D-4 records the check. (Q-4) This spec edits no line of 021; the
  AC-2 run records its own entry there.

- **D-4 (2026-12-19, the tag checked).** rahi `v0.12.0` is a signed tag on
  `47e1195`, whose tree is identical to the release preparation `a69b5e8`
  on top of `ffe9a15`, the commit this draft was written from. Its
  CHANGELOG entry names exactly section 1's four changes and says a cell
  that calls only `rahi_cli::run` needs no code change. (a)
  `MANIFEST_SCHEMA_VERSION` is `1.1.0`, unchanged from 0.11.0, so the
  manifest stays at `1.0.0` and 070 B-4 holds. (b) rahi-kernel pins
  `action-gate-core` `=0.3.1`, the workspace's pin, so B-1 moves no
  `action-gate-core` line. (c) No required environment variable and no
  `Cell` method is added. A dry run of the bump against `a69b5e8` (a local
  path override, never committed) built with clippy `-D warnings` clean;
  `cargo test --workspace --locked` passed 611 with 3 ignored, and its one
  failure was 010 B-2's guard refusing the override itself; `cargo deny
  check` passed with no unmatched ignore or skip.

- **D-5 (2026-12-20, build record, step 2).** rahi 0.12.0 is on crates.io
  for all nine crates with trusted-publishing data. All nine pins moved to
  `=0.12.0`. `Cargo.lock` resolves eight rahi crates once each, at
  0.12.0; the ninth, `rahi-harness`, is a workspace pin no member depends
  on, so nothing resolves it, exactly as at 0.11.0 (main's lock holds no
  `rahi-harness` entry either). The pin moves with the other eight because
  066 B-1 moves all nine together, `rahi-harness` included; whether to drop
  it is not this spec's question. `action-gate-core` stays at 0.3.1. No test was edited (B-2) and the
  manifest stays at `1.0.0` (B-3). B-5's re-check: every chassis-only
  ignore and skip still matches the 0.12.0 tree (quick-xml 0.39.4, age
  0.12.1 with basic-toml and crypto-bigint 0.5, curve25519-dalek 4.1.3
  beside 5.1.0, tower-http 0.6.11 beside 0.7.1), so none is removed and
  each reason names 0.12.0. `cargo deny check` passes with no unmatched
  ignore or skip; `cargo test --workspace --locked` passes (612 passed, 0
  failed, 3 ignored) with clippy `-D warnings`. AC-1 and AC-2 hold, and
  the spec is complete.

## 8. Open questions

None. D-3 settles Q-1 to Q-4 of the draft.

## Verification

```verify:cli
cargo tree --workspace --locked -i rahi-store@0.12.0
cargo test -p aicortex --locked --test cell
cargo test --workspace --locked
cargo deny check
```
