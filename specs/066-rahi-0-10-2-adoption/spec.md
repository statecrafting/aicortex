---
id: "066-rahi-0-10-2-adoption"
title: "Move every chassis pin to rahi 0.10.2 together, so an MCP client's anonymous first request is challenged"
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
  - { id: "I-1", kind: invariant, text: "All rahi crates in the resolved tree resolve to one exact version, 0.10.2, the version the workspace pins.", anchor: "3-behavior" }
  - { id: "R-1", kind: requirement, text: "Every chassis-only waiver in deny.toml is re-checked against the 0.10.2 tree: removed when it no longer matches, and kept with its reason updated to name 0.10.2 when it still does.", anchor: "3-behavior" }
  - { id: "R-2", kind: requirement, text: "The test harnesses compose the edge's CSRF exemption with rahi's own predicate, never a hand-written one.", anchor: "3-behavior" }
summary: >
  The nine rahi crates are pinned at `=0.7.1` (spec 059). rahi 0.10.2 is
  the first release with provenance on its crates and both provenance and
  an SBOM on its images. Since 0.7.1 it exempts a cookie-free unsafe
  request on a declared bearer route from the CSRF check (rahi spec 051,
  0.8.0), so an MCP client's anonymous first `POST` is answered 401 with
  the RFC 9728 challenge instead of 403, which is where spec 021's AC-2
  bootstrap stopped. It runs upstream hiqlite and Rauthy (rahi spec 053,
  0.9.0) and refuses a volume an earlier release wrote. This spec moves
  all nine pins in one change, makes spec 046 FR-001's test read the
  pinned version, replaces the test harnesses' hand-written CSRF exemption
  with rahi's predicate, flips the test that pinned the old 403, and
  re-runs the supply-chain revisit spec 010 requires at a chassis bump.
---

# 066: rahi 0.10.2 adoption

## 1. Purpose

Constitution VI makes the chassis a versioned dependency, never a fork, and
spec 010 pins it exactly so that a chassis bump is one reviewable change.
Specs 046, 058 and 059 set the shape: all nine crates move together, the
exact pin is kept, and `deny.toml` is revisited against the new tree.

rahi's CHANGELOG from 0.8.0 to 0.10.2 changes the consumer contract since
0.7.1 as follows. A cell that calls only `rahi_cli::run`, as
`apps/aicortex` does, needs no code change at any of these versions.

- **0.8.0, spec 051.** An unsafe request on a declared bearer route that
  carries no session cookie is exempt from the CSRF check, so it reaches
  the authentication layers and is answered 401 with the
  `WWW-Authenticate` challenge instead of 403 `{"error":"csrf"}`. A
  request with a session cookie is checked as before. New public items:
  `rahi_idp::bearer::csrf_exempt`, `rahi_cli::serve::csrf_exemption`,
  `rahi_cli::serve::with_identity_layers`.
- **0.8.0, spec 054.** An identity provider answer keeps its own
  Content-Security-Policy and the edge appends `frame-ancestors 'none'`.
- **0.9.0, spec 053 (breaking for an operator).** Upstream hiqlite 0.17.0
  and Rauthy 0.38.2 replace the patched copies. A volume or archive any
  release before 0.9.0 wrote is refused with exit `2`; there is no
  in-place crossing. An unclean stop is refused with exit `3` until 048
  B-8's manual procedure runs. `upgrade-cache` is retired. The store syncs
  its log before acknowledging a write.
- **0.10.0, spec 055.** The identity proxy records passkey credentials in
  a new chassis table, created at first open. Nothing in this cell reads
  them.
- **0.10.1 and 0.10.2.** Crates by trusted publishing with provenance;
  images with provenance, and from 0.10.2 a CycloneDX SBOM on each
  platform digest. No code change. 0.10.2 is the version to pin: 0.10.1's
  images carry no usable SBOM (rahi 039 D-33).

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
  `=0.7.1` to `=0.10.2` in one commit, `rahi-harness` included. The
  exact-pin form is kept. Spec 046 FR-001's test asserts that every
  resolved `rahi-*` package is at the one version the workspace pins, so
  on this tree `0.10.2` (D-4).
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
  against the 0.10.2 tree. Each chassis-only advisory ignore and exact
  version skip in `deny.toml` is checked against the new tree: one that no
  longer matches anything is removed, and one that still matches keeps its
  reason, updated to name 0.10.2 and the path that still reaches it.
  Nothing is relaxed.
- **B-6 (a store written before rahi 0.9.0 is refused).** An aicortex
  data directory written on rahi 0.8.x or earlier is refused by every
  store-opening verb with exit `2`, as rahi 053 B-10 sets. This spec adds
  no crossing: such a deployment starts on a fresh volume, as rahi's
  `deploy/README.md` says.

## 4. Functional requirements

- **FR-001.** `fr001_046_every_rahi_package_resolves_to_one_version`
  asserts that every resolved `rahi-*` package is at the workspace's exact
  pin, which B-1 sets to `0.10.2`.
- **FR-002.** `an_anonymous_post_through_serve_is_the_discovery_challenge`
  in `crates/aicortex-mcp/tests/protocol.rs` passes: an anonymous `POST
  /mcp` is 401 with `resource_metadata`, and a cookie without a CSRF token
  is 403.
- **FR-003.** `fr002_no_credential_is_the_discovery_challenge` passes on
  the harness `serve` composes, with no open-bootstrap variant.

## 5. Acceptance criteria

- **AC-1.** `cargo test --workspace --locked` passes on the 0.10.2 tree.
- **AC-2.** `cargo deny check` passes with no unmatched ignore or skip,
  and section 7 records which chassis-only waivers the 0.10.2 tree still
  needs.

## 6. Out of scope

Spec 021's AC-2 as a whole: a real MCP client completing dynamic
registration and authorization against a served cell also needs a token
with this resource's audience for a dynamically registered client (020
D-14), which rahi 0.10.2 does not change. That run is recorded on 021 when
it is made. Spec 043's and 044's operational adoption of rahi's
deployment changes since 0.7.1 (upstream Rauthy, the fresh-volume rule,
image attestations), and any use of 0.10.0's passkey credential read.

## 7. Resolved decisions

- **D-1 (2026-12-11, build trial at 0.8.0).** A build of the full change
  on rahi 0.8.0: `cargo build`, `cargo test --workspace` (560 passed, 2
  ignored), clippy with `-D warnings` and `fmt --check` passed. No
  workspace source outside tests changed.

- **D-2 (2026-12-11, owner approval).** The owner approved this spec at
  0.8.0, to land with its implementation in one change that supersedes
  dependabot's #177.

- **D-3 (2026-12-11, build record at 0.8.0).** On the combined 0.8.0 tree
  `Cargo.lock` resolved each rahi crate once; `cargo deny check` passed
  with no unmatched waiver; `cargo test --workspace --locked` passed (582
  tests, 0 failed) with clippy `-D warnings` and `fmt --check`.

- **D-4 (2026-12-11, owner direction).** The single change of D-2 cannot
  pass CI: the policy-isolation guard (spec 044 section 3.3) refuses a
  pull request that changes `Cargo.toml`, `Cargo.lock` or `deny.toml`
  together with anything but their owning spec, while spec 046 FR-001's
  test wrote the expected version as a literal, so the dependency change
  alone fails it. That is the only test the bump alone fails. The owner
  chose to land the spec in three pull requests, in order: (1) this spec,
  and FR-001's test reading the expected version from the workspace's
  exact pin, which spec 010 B-2's test already proves is one `=x.y.z`
  shared by all nine crates; (2) the manifest, lock and `deny.toml` alone;
  (3) the harness and the B-3 assertions. Implementation is complete when
  (3) lands.

- **D-5 (2026-12-11, owner direction).** rahi 0.10.2 was released with
  crates by trusted publishing and images carrying provenance and an SBOM,
  and is the rahi version to pin. The owner retargeted this unmerged spec
  from 0.8.0 to 0.10.2, skipping 0.8.0. A trial on main's tree with only
  the nine pins at `=0.10.2`: `cargo test --workspace --locked` 564
  passed and 1 failed, the literal of D-4; `cargo deny check` passed, with
  two ignores no longer matched (RUSTSEC-2025-0141 and RUSTSEC-2026-0459,
  both reached before only through the patched hiqlite), which B-5
  removes. D-1 to D-3 stand as the record of the 0.8.0 attempt.

- **D-6 (2026-12-11, build record, step 2).** All nine pins moved to
  `=0.10.2`; `Cargo.lock` resolves each rahi crate once, at 0.10.2, on
  upstream hiqlite 0.17.0. B-5's re-check: the RUSTSEC-2025-0141 and
  RUSTSEC-2026-0459 ignores no longer match and are removed; quick-xml
  0.39 is now reached only through rahi-ledger's s3-simple, age 0.12.1
  and curve25519-dalek 4.1.3 still through rahi-ops, tower-http 0.6.11
  still through reqwest under hiqlite, and chrono through hiqlite's cron
  and rusqlite. Each remaining reason names 0.10.2. `cargo deny check`
  passes with no unmatched ignore or skip.

- **D-7 (2026-12-11, build record, step 3).** The harnesses compose
  `rahi_idp::bearer::csrf_exempt` (B-2), `open_bootstrap` and `boot_open`
  are gone, and the anonymous `POST` tests assert the 401 challenge with a
  cookie-bearing request still refused 403 (B-3). On the 0.10.2 tree:
  `cargo test --workspace --locked` 573 passed, 0 failed, 2 ignored;
  clippy `-D warnings`, `fmt --check` and `cargo deny check` passed. AC-1
  and AC-2 hold, and the spec is complete.

## 8. Open questions

None.

## Verification

```verify:cli
cargo tree --workspace --locked -i rahi-store@0.10.2
cargo test -p aicortex --locked --test cell
cargo test -p aicortex-mcp --locked --test protocol
cargo test -p aicortex-api --locked --test authz
cargo test --workspace --locked
cargo deny check
```
