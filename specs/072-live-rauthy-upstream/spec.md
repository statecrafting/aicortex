---
id: "072-live-rauthy-upstream"
title: "Run the live identity fixture on the upstream Rauthy the chassis packages, not the retired patched fork"
status: approved
kind: "tooling"
domain: "chassis"
created: "2026-12-19"
authors: ["Bartek Kus"]
implementation: complete
risk: medium
wave: 4
depends_on:
  - "020-http-api-and-scopes"
establishes:
  - "scripts/live-rauthy.sh"
extends:
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/common/live.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/020-http-api-and-scopes/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/071-rahi-0-12-0-adoption/spec.md" }, role: context }
obligations:
  - { id: "I-1", kind: invariant, text: "The live fixture's Rauthy image is the one rahi's docker/Dockerfile pins for the rahi version the workspace pins, pinned by digest.", anchor: "3-behavior" }
  - { id: "R-1", kind: requirement, text: "Every test the live workflow runs passes against the new image with AICORTEX_REQUIRE_RAUTHY=1, so none of them can pass by skipping.", anchor: "3-behavior" }
summary: >
  `scripts/live-rauthy.sh` (020 D-14) starts the Rauthy that every live test
  signs in against. It still pins `rauthy-patched:0.36.2-patched.3`, a fork
  rahi retired in its spec 053; rahi now packages upstream Rauthy 0.38.4
  (0.11.0 and the 0.12.0 candidate). 020 D-14 says the fixture's image is the
  one rahi ships its cell with, so the fixture has drifted from its own
  rule. This spec moves the pin to the image rahi's Dockerfile names,
  rewrites the fixture's Rauthy environment for the 0.38 configuration
  names, and keeps every live test the workflow runs (020 AC-2, 020 FR-009,
  023 AC-2) passing against it.
---

# 072: the live fixture on upstream Rauthy

## 1. Purpose

020 D-14 made the live fixture run "the one rahi ships its cell with, pinned
by digest ... Bump it here when rahi's pin moves." rahi moved: its spec 053
replaced the patched fork with upstream Rauthy 0.38.2, and 053 D-30 moved
the pin to 0.38.4 (rahi `docker/Dockerfile`,
`ghcr.io/sebadob/rauthy:0.38.4@sha256:59681c63...`). The fixture did not
move, so the live tests sign in against a Rauthy no deployment of this cell
runs.

What the patched fork gave, and where each part stands upstream (rahi 053
section 1):

| The fork's repair | Upstream |
|---|---|
| Rauthy built on the repaired hiqlite (lock-handler panic, crash-recovery readiness, terminal node failure) | Rauthy 0.38.0 is built on hiqlite 0.17.0, which carries all three |
| nothing the fixture itself relied on | the fixture uses only dynamic registration, a bootstrap administrator, a bootstrap API key and PKCE login, all upstream features |

What upstream adds that the fixture now needs to state: Rauthy 0.38.4's
`DYN_CLIENT_DEFAULT_TOKEN_ALG` (rahi 052 D-18). The fixture's own client
asks for `RS256` explicitly (`live.rs`), so it does not depend on the
default. A client that registers itself without naming an algorithm, as
021 AC-2's real MCP client does, does depend on it.

## 2. Territory

`scripts/live-rauthy.sh` (the image pin and the Rauthy environment it
writes), and `crates/aicortex-api/tests/common/live.rs` (020's driver), only
if a 0.38 change to registration, login or the proof of work requires it.
`.github/workflows/live.yml` is not changed: it already runs every live test
with `AICORTEX_REQUIRE_RAUTHY=1`.

## 3. Behavior

- **B-1 (the pin follows rahi).** `IMAGE` is the Rauthy image rahi's
  `docker/Dockerfile` names for the pinned rahi version, by digest. The
  digest check of `up` stays.
- **B-2 (the environment speaks 0.38).** The fixture's `rauthy.env` uses the
  configuration names Rauthy 0.38 reads. Where a name the fixture writes was
  renamed between 0.36 and 0.38, the fixture writes the new one; rahi's
  `rahi-ops` `rauthy.env.template` (v0.12.0) is the reference for the names
  a 0.38.4 node is given (for example `LISTEN_PORT_HTTP`,
  `HQL_LISTEN_ADDR_API` and `HQL_LISTEN_ADDR_RAFT`, and
  `BOOTSTRAP_ADMIN_EMAIL` and `BOOTSTRAP_ADMIN_PASSWORD_PLAIN`). A variable
  0.38 no longer reads is removed rather than left inert.
- **B-3 (registration is signed RS256 by default).** The fixture sets
  `DYN_CLIENT_DEFAULT_TOKEN_ALG=RS256`, as the chassis does under its default
  registration mode (rahi 052 D-18), so a client that registers itself
  against the fixture is treated as it would be by a packaged cell.
- **B-4 (what the fixture still is).** Everything else in 020 D-14 holds: a
  throwaway Rauthy on loopback whose registration token, administrator and
  API key are the fixture's own, the `AICORTEX_TEST_RAUTHY_*` variables
  printed by `up`, and the product minting no credential.

## 4. Functional requirements

- **FR-001.** `scripts/live-rauthy.sh up` starts the new image and becomes
  healthy, and `down` removes it.
- **FR-002.** The live workflow's steps pass against it:
  `cargo test -p aicortex-api --locked --test live`,
  `cargo test -p aicortex --locked --test serve_capture`, and
  `cargo test -p aicortex --locked --test review_ledger` once 023 AC-2's
  step is on main.

## 5. Acceptance criteria

- **AC-1.** The `live` workflow passes on the pull request that moves the
  pin, with `AICORTEX_REQUIRE_RAUTHY=1`.
- **AC-2.** `grep -c rauthy-patched scripts/live-rauthy.sh` is 0.

## 6. Out of scope

The chassis's own Rauthy (rahi owns it). 021's AC-2 run (071, then 021).
Any change to what the live tests assert.

## 7. Resolved decisions

- **D-1 (2026-12-19, wave).** The contract maps waves to ordinals only
  through 059, so no range names 072. This spec takes wave 4, the proof and
  packaging wave whose live workflow it serves, as every chassis adoption
  numbered past 059 does (066 and 070 both declare wave 4, 070 D-5).

- **D-2 (2026-12-21, approval).** Approved, with D-3 settling every open
  question to the recommendation the draft carried. Who approved it is
  recorded by the merge of the change that adds this entry.

- **D-3 (2026-12-21, the draft's open questions, as recommended).** None of
  the four needed a choice the draft had not already written down, so each is
  settled to its recommendation. (Q-1) The fixture pins rahi's digest now:
  rahi `v0.12.0` (`47e1195`), which this workspace pins since 071 (#229),
  names `ghcr.io/sebadob/rauthy:0.38.4@sha256:59681c630b6665947a28561fd25267741c6163663eb5ec7acd048bb2846fe51c`
  in `docker/Dockerfile`, the same digest 0.11.0 named, so no later move is
  pending. (Q-2) This spec keeps its `establishes` claim on
  `scripts/live-rauthy.sh`, so the next pin move is a change to an owned
  unit. (Q-3) An additive change to `live.rs` is allowed if 0.38 needs one,
  recorded as a dated decision here; a change to what any live test asserts
  goes back to the owner. (Q-4) `AICORTEX_LIVE_IMAGE` stays, under the same
  digest rule.

- **D-4 (2026-12-21, what the live tests run against).** The live workflow
  starts one Rauthy with `scripts/live-rauthy.sh up` and runs three tests
  against it with `AICORTEX_REQUIRE_RAUTHY=1`: 020 AC-2 (`aicortex-api`
  `--test live`), 020 FR-009 (`aicortex` `--test serve_capture`) and 023
  AC-2 (`aicortex` `--test review_ledger`, on main since #225, so FR-002's
  condition for it is met). Before this spec all three run against
  `ghcr.io/bartekus/rauthy-patched:0.36.2-patched.3@sha256:d75cac0f708f3e238c458b622fea2f0b7dda9b67e9435eeafa37698d88a2a3c8`;
  after it, against the upstream 0.38.4 digest of D-3. No test loses a
  behaviour it relied on. The fork's repairs were all inside hiqlite (rahi
  053 section 1: the lock-handler panic, readiness after crash recovery,
  terminal node failure), none of which a single-node throwaway fixture
  exercises. The driver uses only upstream endpoints: `clients_dyn`, the
  administrator's `PUT /clients/{id}` with `default_aud`, `access_token_alg`
  and `challenges`, `/scopes`, and the login of `/oidc/session`, `/pow`,
  `/oidc/authorize` and `/oidc/token`. rahi 0.12.0 drives the same
  endpoints against 0.38.4 (`rahi-harness`, `rahi-idp` `native.rs` for
  `default_aud`), and 021's AC-2 run of 2026-12-21 signed a person in
  through the same login on a packaged 0.38.4. Whether the 0.36 environment
  names still start a 0.38.4 node is what B-2 settles in the build, and AC-1
  proves it.

- **D-5 (2026-12-21, how the image is pinned).** By the digest of its
  multi-architecture OCI index, as rahi pins it. The digest is what `up`
  checks (B-1), so a moved tag cannot change what runs: on 2026-12-21 the
  tag `0.38.4` resolves to that same digest. The index holds `linux/amd64`
  and `linux/arm64` images. Each has a BuildKit attestation manifest with
  SLSA provenance (`https://slsa.dev/provenance/v0.2`), and no cosign
  signature is published for it. The fixture does not verify that
  provenance at run time, and neither does rahi's build. The digest pin
  is the guarantee, and following rahi's pin is the review. These facts were
  read with an anonymous registry token, no stored login.

- **D-6 (2026-12-21, B-2's example corrected before approval).** The
  draft's example, `LISTEN_PORT` and `HQL_LISTEN_ADDR` from `rauthy_env.rs`,
  named the placeholder keys rahi fills into its template, not Rauthy
  variables. With them in place of the fixture's names, Rauthy 0.38.4 did not
  read the administrator's password: its first start logged a new random
  password for `admin@localhost`. With the names rahi's
  `rauthy.env.template` (v0.12.0) writes, it read them. Those are the names the
  fixture already writes, so the build renames nothing. Its environment change
  is B-3's `DYN_CLIENT_DEFAULT_TOKEN_ALG=RS256` added and
  `DYN_CLIENT_RATE_LIMIT_SEC=0` removed. Rauthy 0.38 does not read that name
  (rahi 052 D-16 removed the same line from its own fixture). In 0.38 the
  registration rate limit is `DYN_CLIENT_RATE_LIMIT_REG`, a duration, default
  one registration per address per hour. Rauthy applies it only when
  registration needs no token (rahi 052 D-13 and D-16; Rauthy's source is not
  read here). The fixture requires a token, so no rate limit applies to its
  registrations. Only B-2's example and its citation changed; its rule did not.

- **D-7 (2026-12-22, health means storage).** The fixture also sets
  `HEALTH_CHECK_DELAY=0s`, as rahi's template does (rahi 053 B-8). Without
  it Rauthy answers its health endpoint 200 unconditionally for a while after
  start, so `up` could report a node healthy before its store is, and FR-001
  would not mean what it says. No behavior of B-1 to B-4 changes.
- **D-8 (2026-12-26, the pin at rahi 0.13.0).** This workspace pins rahi 0.13.0
  since 074. The `RAUTHY_IMAGE` line of rahi's `docker/Dockerfile` was compared
  at the tags `v0.12.0` and `v0.13.0` (`3407ce50`): both name
  `ghcr.io/sebadob/rauthy:0.38.4` at the digest that `IMAGE` has, so B-1 holds
  with `IMAGE` unchanged. The script's comment now names 0.13.0.
- **D-9 (2026-12-31, the pin at rahi 0.14.0).** This workspace pins rahi 0.14.0
  (076). Its `docker/Dockerfile` names the same Rauthy as 0.13.0's, 0.38.4 at the
  same digest, so I-1 holds with `IMAGE` unchanged. The script's comment now names
  0.14.0.

## 8. Open questions

None open. The draft's four are kept as written below; D-3 settles each.

- **Q-1 (which pin: 0.38.4 now, or whatever 0.12.0 names).** rahi 0.11.0
  and the 0.12.0 candidate both pin 0.38.4 at the same digest.
  **Recommendation: pin that digest now**, independent of 071, so the
  fixture is right on the current chassis and stays right through 0.12.0;
  B-1 then only moves again when rahi's Dockerfile does.
- **Q-2 (where the rule lives).** The fixture had no owning spec in
  `establishes` (020 D-14 names it in prose). This draft establishes
  `scripts/live-rauthy.sh`, so the next pin move is a governed change with
  an owner. **Recommendation: keep that claim.** The alternative, leaving
  the script unowned and the rule a sentence in 020, means nothing refuses
  a pin that drifts again.
- **Q-3 (a 0.38 driver change).** If 0.38 changed the login form, the proof
  of work or the registration response, `live.rs` must follow.
  **Recommendation: allow an additive change to `live.rs`** (the `extends`
  edge above) and record it as a dated decision. A change to what any live
  test asserts goes back to the owner.
- **Q-4 (local runs).** A developer's mirror can still override the image
  with `AICORTEX_LIVE_IMAGE`. **Recommendation: keep it**, with the same
  digest rule.

## Status

- **2026-12-22.** `implementation: complete`. AC-1: the `live` workflow
  passed on #234, the pull request that moved the pin, in run
  51014944443 on its merged head
  `39e82364147f69f56c34b1bc396773bc6b7ba68a`, with
  `AICORTEX_REQUIRE_RAUTHY=1`. 020 AC-2, 020 FR-009 and 023 AC-2 each ran and
  passed against upstream Rauthy 0.38.4 at D-3's digest. AC-2: the script
  names no `rauthy-patched`. `live.rs` and the tests' assertions are
  unchanged.

## Verification

```verify:cli
bash -n scripts/live-rauthy.sh
test "$(grep -c rauthy-patched scripts/live-rauthy.sh)" = 0
```
