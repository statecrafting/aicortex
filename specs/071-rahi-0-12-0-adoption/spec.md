---
id: "071-rahi-0-12-0-adoption"
title: "Move every chassis pin to rahi 0.12.0 together, so a self-registered client's token is admitted"
status: draft
kind: "tooling"
domain: "chassis"
created: "2026-12-19"
authors: ["Bartek Kus"]
implementation: pending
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
fixture's image pin (`scripts/live-rauthy.sh`, spec 020), unless Q-1 is
settled otherwise. Spec 043's and 044's operational adoption of the
registration-token verb.

## 7. Resolved decisions

- **D-1 (2026-12-19, wave).** Wave 4, as every chassis adoption before it
  (070 D-5).

## 8. Open questions

Each carries the recommendation the drafter would build if the owner
approves the spec as written.

- **Q-1 (the live fixture's rauthy).** `scripts/live-rauthy.sh` still pins
  `rauthy-patched:0.36.2-patched.3`, older than the 0.38.4 the chassis now
  packages and older than D-19's floor. The fixture backs 020's AC-2, 020
  FR-009 and 023's AC-2, none of which registers a client dynamically.
  **Recommendation: leave the fixture out of this spec.** 021's AC-2 is
  run against a packaged instance whose Rauthy the rahi 0.12.0 supervisor
  starts and configures, which is where B-3's setting lives. Moving the
  fixture to upstream 0.38.4 is its own change under 020, because it
  changes what three live tests run against.
- **Q-2 (how many pull requests).** The policy-isolation guard (spec 044
  section 3.3) refuses a pull request that changes `Cargo.toml`,
  `Cargo.lock` or `deny.toml` with anything but their owning spec (066
  D-4, 070 D-3). **Recommendation: two, as 070 D-3:** (1) this spec's
  approval with nothing else, since B-2 needs no test edit; (2) the
  manifest, lock and `deny.toml` alone, with the build record.
  Implementation is complete when (2) lands.
- **Q-3 (checks against the tag).** This draft was written from rahi
  `main` at `ffe9a15`, before 0.12.0's CHANGELOG entry and tag existed.
  **Recommendation: approve it on the condition that the tag's CHANGELOG
  names no consumer-contract change beyond section 1.** At approval the
  drafter checks that the tag: (a) keeps `MANIFEST_SCHEMA_VERSION` at major
  1 (070 B-4 then holds with no edit); (b) names the `action-gate-core`
  version rahi-kernel pins (B-1); (c) adds no required environment
  variable or `Cell` method. If any of these fails, the spec goes back to
  draft with the difference written in, rather than being widened at build.
- **Q-4 (021's status after the bump).** **Recommendation: this spec
  touches no line of 021.** Its 2026-12-17 status entry already says AC-2
  is run when 0.12.0 is pinned; the AC-2 run records its own entry, with
  the client and version used, as 021 AC-2 requires.

## Verification

```verify:cli
cargo tree --workspace --locked -i rahi-store@0.12.0
cargo test -p aicortex --locked --test cell
cargo test --workspace --locked
cargo deny check
```
