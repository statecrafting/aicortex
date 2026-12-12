---
id: "066-rahi-0-8-0-adoption"
title: "Move every chassis pin to rahi 0.8.0 together, so an MCP client's anonymous first request is challenged"
status: approved
kind: "tooling"
domain: "chassis"
created: "2026-12-11"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 4
depends_on:
  - "059-rahi-0-7-1-adoption"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "deny.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/common/mod.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/authz.rs", nature: additive }
  - { spec: "021-mcp-server", unit: "crates/aicortex-mcp/tests/protocol.rs", nature: additive }
  - { spec: "021-mcp-server", unit: "crates/aicortex-mcp/tests/support/mod.rs", nature: additive }
  - { spec: "021-mcp-server", unit: "crates/aicortex-mcp/tests/live.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/010-chassis-adoption-and-workspace/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/059-rahi-0-7-1-adoption/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/021-mcp-server/spec.md" }, role: context }
obligations:
  - { id: "I-1", kind: invariant, text: "All rahi crates in the resolved tree resolve to one exact version, 0.8.0.", anchor: "3-behavior" }
  - { id: "R-1", kind: requirement, text: "Every chassis-only waiver in deny.toml is re-checked against the 0.8.0 tree: removed when it no longer matches, and kept with its reason updated to name 0.8.0 when it still does.", anchor: "3-behavior" }
  - { id: "R-2", kind: requirement, text: "The test harnesses compose the edge's CSRF exemption with rahi's own predicate, never a hand-written one.", anchor: "3-behavior" }
summary: >
  The nine rahi crates are pinned at `=0.7.1` (spec 059). rahi 0.8.0
  exempts a cookie-free unsafe request on a declared bearer route from the
  CSRF check (rahi spec 051), so an MCP client's anonymous first `POST` is
  answered 401 with the RFC 9728 challenge instead of 403, which is where
  spec 021's AC-2 bootstrap stopped. It also lets Rauthy's own pages keep
  their policy (rahi spec 054). This spec moves all nine pins in one
  change, replaces the test harnesses' hand-written CSRF exemption with
  rahi's predicate, flips the test that pinned the old 403, and re-runs the
  supply-chain revisit spec 010 requires at a chassis bump. It replaces
  dependabot's #177, which moved eight of the nine crates.
---

# 066: rahi 0.8.0 adoption

## 1. Purpose

Constitution VI makes the chassis a versioned dependency, never a fork, and
spec 010 pins it exactly so that a chassis bump is one reviewable change.
Specs 046, 058 and 059 set the shape: all nine crates move together, the
exact pin is kept, and `deny.toml` is revisited against the new tree.

Dependabot's #177 moved eight crates to `=0.8.0` and left `rahi-harness`
at `=0.7.1`. This spec is the governed path forward.

rahi `v0.8.0` (CHANGELOG "0.8.0") changes the consumer contract since
0.7.1 as follows:

- **Spec 051.** An unsafe request on a declared bearer route that carries
  no session cookie is exempt from the CSRF check, so it reaches the
  authentication layers and is answered 401 with the `WWW-Authenticate`
  challenge instead of 403 `{"error":"csrf"}`. A request with a session
  cookie is checked as before. New public items:
  `rahi_idp::bearer::csrf_exempt`, `rahi_cli::serve::csrf_exemption`,
  `rahi_cli::serve::with_identity_layers`.
- **Spec 054.** The composer mounts the Rauthy proxy with
  `rahi_edge::EdgeBuilder::mount_identity_provider`; an identity provider
  answer keeps its own Content-Security-Policy and the edge appends
  `frame-ancestors 'none'`. Every other answer keeps the fixed floor.
- The pinned toolchain moves to Rust 1.100.1, which this workspace already
  uses; the hiqlite and Rauthy pins are unchanged. A cell that calls only
  `rahi_cli::run`, as `apps/aicortex` does, needs no code change.

## 2. Territory

No new file. The nine `rahi-*` lines of the workspace manifest (spec 010),
`deny.toml` for the revisit, the binary test that asserts the resolved
chassis version (`apps/aicortex/tests/cell.rs`, spec 046 FR-001), the
API test harness that composes the edge the way `serve` does
(`crates/aicortex-api/tests/common/mod.rs`, spec 020) and its
authorization test, and spec 021's protocol, support and live tests.
`Cargo.lock` moves with the manifest.

## 3. Behavior

- **B-1 (one version, nine crates).** All nine chassis crates move from
  `=0.7.1` to `=0.8.0` in one commit, `rahi-harness` included. The
  exact-pin form is kept. Spec 046 FR-001's test asserts `0.8.0` for every
  resolved `rahi-*` package.
- **B-2 (the harness composes rahi's exemption).** The test edge's CSRF
  exemption is `rahi_idp::bearer::csrf_exempt` with the deployment's cookie
  scheme, which is what `serve` composes through
  `rahi_cli::serve::with_identity_layers`. The `open_bootstrap` switch that
  stood in for a chassis which did not yet exempt an anonymous request is
  removed.
- **B-3 (the old 403 is no longer pinned).** The test that pinned rahi
  0.7.1's 403 on an anonymous `POST /mcp` becomes a test that the same
  request through the composed edge is the 401 discovery challenge, and
  that a request presenting a session cookie without a CSRF token is still
  refused 403. 020's capture test asserts the same 401 challenge on an
  anonymous `POST /api/v1/capture`, with nothing stored.
- **B-4 (no new chassis behavior is turned on beyond the exemption).** This
  cell sets no new environment variable and overrides no new `Cell`
  method.
- **B-5 (the supply-chain revisit runs again).** `cargo deny check` runs
  against the 0.8.0 tree. Each chassis-only advisory ignore and exact
  version skip in `deny.toml` is checked against the new tree: one that no
  longer matches anything is removed, and one that still matches keeps its
  reason, updated to name 0.8.0. Nothing is relaxed.

## 4. Functional requirements

- **FR-001.** `fr001_046_every_rahi_package_resolves_to_one_version`
  asserts `0.8.0` for every resolved `rahi-*` package.
- **FR-002.** `an_anonymous_post_through_serve_is_the_discovery_challenge`
  in `crates/aicortex-mcp/tests/protocol.rs` passes: an anonymous `POST
  /mcp` is 401 with `resource_metadata`, and a cookie without a CSRF token
  is 403.
- **FR-003.** `fr002_no_credential_is_the_discovery_challenge` passes on
  the harness `serve` composes, with no open-bootstrap variant.

## 5. Acceptance criteria

- **AC-1.** `cargo test --workspace --locked` passes on the 0.8.0 tree.
- **AC-2.** `cargo deny check` passes, and section 7 records which
  chassis-only waivers the 0.8.0 tree still needs.

## 6. Out of scope

Spec 021's AC-2 as a whole: a real MCP client completing dynamic
registration and authorization against a served cell also needs a token
with this resource's audience for a dynamically registered client (020
D-14), which rahi 0.8.0 does not change. That run is recorded on 021 when
it is made. Spec 043's and 044's operational adoption of rahi 0.8.0's
deployment changes.

## 7. Resolved decisions

- **D-1 (2026-12-11, build trial).** A build of the full change on the
  0.8.0 tree: `cargo build`, `cargo test --workspace` (560 passed, 2
  ignored), clippy with `-D warnings` and `fmt --check` passed. No
  workspace source outside tests changed. `cargo deny check` failed only on
  serde 1.0.229 (yanked) and three serde_json advisories, which are not
  chassis-only and are fixed on main by #179; B-5's waiver re-check is the
  build's to record once that lands.

- **D-2 (2026-12-11, owner approval).** The owner approved this spec, to
  land with its implementation in one change that supersedes #177.

- **D-3 (2026-12-11, build record).** All nine pins moved to `=0.8.0`;
  `Cargo.lock` resolves each rahi crate once, at 0.8.0. The B-5 re-check
  ran on the tree with #179's serde move: `cargo deny check` passes with no
  unmatched ignore or skip, so every chassis-only waiver still matches,
  none is removed, and each reason now names 0.8.0. No waiver was added.
  AC-1: `cargo test --workspace --locked` passed (582 tests, 0 failed),
  with clippy `-D warnings` and `fmt --check`. No workspace source outside
  tests changed.

## 8. Open questions

None.

## Verification

```verify:cli
cargo tree --workspace --locked -i rahi-store@0.8.0
cargo test -p aicortex --locked --test cell
cargo test -p aicortex-mcp --locked --test protocol
cargo test -p aicortex-api --locked --test authz
cargo test --workspace --locked
cargo deny check
```
