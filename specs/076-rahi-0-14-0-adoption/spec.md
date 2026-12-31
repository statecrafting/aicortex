---
id: "076-rahi-0-14-0-adoption"
title: "Move every chassis pin and the runtime image to rahi 0.14.0 together"
status: approved
kind: "tooling"
domain: "chassis"
created: "2026-12-31"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 4
depends_on:
  - "074-rahi-0-13-0-adoption"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "deny.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: { kind: file, path: "apps/aicortex/Cargo.toml" }, nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: { kind: file, path: "crates/aicortex-store/tests/erasure.rs" }, nature: additive }
  - { spec: "041-privacy-and-egress-boundary", unit: { kind: file, path: "apps/aicortex/src/egress_status.rs" }, nature: additive }
  - { spec: "041-privacy-and-egress-boundary", unit: { kind: file, path: "apps/aicortex/tests/egress_status.rs" }, nature: additive }
  - { spec: "041-privacy-and-egress-boundary", unit: { kind: file, path: "crates/aicortex-api/src/status.rs" }, nature: additive }
  - { spec: "041-privacy-and-egress-boundary", unit: { kind: file, path: "crates/aicortex-api/tests/status.rs" }, nature: additive }
  - { spec: "043-packaging-and-operations", unit: { kind: file, path: "apps/aicortex/tests/configuration.rs" }, nature: additive }
  - { spec: "043-packaging-and-operations", unit: { kind: file, path: "docker/Dockerfile" }, nature: additive }
  - { spec: "043-packaging-and-operations", unit: { kind: file, path: "docs/configuration.md" }, nature: additive }
  - { spec: "043-packaging-and-operations", unit: { kind: file, path: "docs/operations.md" }, nature: additive }
  - { spec: "072-live-rauthy-upstream", unit: { kind: file, path: "scripts/live-rauthy.sh" }, nature: additive }
references:
  - { unit: { kind: file, path: "specs/010-chassis-adoption-and-workspace/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/041-privacy-and-egress-boundary/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/043-packaging-and-operations/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/072-live-rauthy-upstream/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/074-rahi-0-13-0-adoption/spec.md" }, role: context }
obligations:
  - { id: "I-1", kind: invariant, text: "All rahi crates in the resolved tree resolve to one exact version, 0.14.0, the version the workspace pins, the runtime image is that version's, pinned by digest, and action-gate-core resolves once, at the version the workspace pins.", anchor: "3-behavior" }
  - { id: "R-1", kind: requirement, text: "Every chassis-only waiver in deny.toml is re-checked against the 0.14.0 tree: removed when it no longer matches, and kept with its reason updated to name 0.14.0 when it still does.", anchor: "3-behavior" }
  - { id: "R-2", kind: requirement, text: "The app.egress check admits the storage of a backup only when the manifest grants the service rahi-backup the host the chassis will ask for.", anchor: "3-behavior" }
  - { id: "R-3", kind: requirement, text: "The operator documents say what an operator does before, right after and since this upgrade, and what limits going back.", anchor: "3-behavior" }
summary: >
  The nine rahi crates are pinned at `=0.13.0` (spec 074). rahi 0.14.0 seals
  backups to a post-quantum key and refuses the old one until the operator
  replaces it, asks the manifest before a backup goes to a bucket, and stops a
  running process from serving a schema it does not know. This spec moves all
  nine pins and the runtime image in one change, makes this cell's own egress
  check ask what the chassis asks, writes the operator's steps down, and
  re-runs the supply-chain revisit of spec 010.
---

# 076: rahi 0.14.0 adoption

## 1. Purpose

Constitution VI makes the chassis a versioned dependency, never a fork, and
spec 010 pins it exactly so that a chassis bump is one reviewable change.
Specs 046, 058, 059, 066, 070, 071 and 074 set the shape: all nine crates move
together, the exact pin is kept, and `deny.toml` is revisited against the new
tree. Since spec 043 the runtime image moves with them.

**This bump asks the operator of an instance to act.** What rahi 0.14.0
changes, and what each change means here:

- **Backups are sealed to a post-quantum key (rahi 056, 063).** An instance
  first started on 0.13.0 or earlier holds a classic `keys/backup.key`. After
  the upgrade it serves, but every backup refuses and `preflight` fails until
  the operator runs `aicortex backup rekey` once. An archive taken before that
  opens only with the classic key, on 0.13.0 or earlier.
- **A backup to a bucket asks the manifest (rahi 072).** Without a grant to the
  service `rahi-backup` for the host it contacts, `aicortex backup --to s3://`
  exits 1 and uploads nothing. B-4 and B-5 are the effect here.
- **A running process serves only a schema it knows (rahi 075).** When a
  migration that is not declared additive lands, a process of this release that
  lacks it answers 503 until it is replaced. Processes on 0.13.0 have no such
  check, so this upgrade itself is not affected. The same change makes
  `VACUUM` through the store handle an error; nothing here uses it.
- **Rauthy's fixed settings apply at every start (rahi 071).** Rauthy no longer
  asks a public host for its latest version. That was the one request of the
  image that 041 D-9 recorded.
- **Sign-in and service tokens (rahi 052, 074).** The origin with and without a
  trailing slash is one resource. A service client's token names its client. On
  a route that is not declared callable by a service, the answer to such a token
  is 403 where it was 401.
- **New and not used here.** `Cell::readiness_checks` (rahi 073) and
  `BearerRoutes::service_route_exact` (rahi 025). Specs of their own may.
- **A new setting (rahi 062).** `RAHI_IDP_REGISTRATION_INTERVAL` says how often
  one address may register a client. Unset keeps one hour.

## 2. Territory

No new source file. The nine `rahi-*` lines of the workspace manifest and
`deny.toml` (spec 010), `Cargo.lock`, the `RAHI_RUNTIME` line of
`docker/Dockerfile`, the two operator documents and the test of their settings
(spec 043), the egress check of `apps/aicortex` with its test and that crate's
`Cargo.toml` (spec 041), the comment of `scripts/live-rauthy.sh` that names the
rahi version (spec 072), and the table list of the scope erasure test (spec 014,
D-2 below). The change that edits a file of another spec records it there as a
dated decision or declares the edge.

This repository ships no Kubernetes file and no split cell, so the parts of the
release about them change nothing here.

## 3. Behavior

- **B-1 (one version: nine crates and the image).** All nine chassis crates
  move from `=0.13.0` to `=0.14.0`, and `RAHI_RUNTIME` to the 0.14.0 image by
  its index digest, in one commit. `action-gate-core` stays at the version
  rahi-kernel 0.14.0 pins. The exact-pin form is kept.
- **B-2 (the live fixture).** Rauthy stays at 0.38.4, the image
  `scripts/live-rauthy.sh` already pins; only its comment moves (072 I-1).
- **B-3 (the shipped manifest does not change).** `manifest.toml` stays at
  schema 1.0.0 with no egress host (041 B-1). A bucket is each operator's own,
  so its grant is described in the documents and not shipped. An operator who
  adds one changes the manifest's hash; the container adopts it at its start.
- **B-4 (`app.egress` asks what the chassis asks).** When the storage of a
  backup is configured (041 D-10), the check holds the host that the chassis
  will ask for to the grants of the service `rahi-backup`, and to no other
  service's:
  - *With path-style addressing* that is the endpoint's host, exactly.
  - *Without it*, which is the default, that is `<bucket>.<endpoint host>`. The
    bucket is named only on the command line of a backup, so the check cannot
    know it. It passes when `rahi-backup` is granted a name under the endpoint's
    host, or a wildcard that covers such names, as `*.<endpoint host>` does, and
    it prints what is granted. **The endpoint's host alone fails**, because the
    chassis would refuse every bucket. The backup itself still asks for the
    exact name of its bucket.
  - *An endpoint that cannot carry a bucket in its name*, such as an IP address,
    fails without path-style addressing and names the setting.

  The host is computed by the chassis's own function, so the two cannot drift
  apart. What `GET /api/v1/status` reports for this feature follows the same
  rule.
- **B-5 (the operator's documents).** `docs/operations.md` and
  `docs/configuration.md` say, in the order an operator needs it:
  1. *Before:* take a backup on the version that runs, copy it off the volume,
     and keep that instance's `backup.key` offline for as long as its archives.
     An instance that backs up to a bucket adds the grant.
  2. *Right after:* run `aicortex backup rekey` once in the running container,
     copy the kept classic key offline and remove it from the volume, then take
     a backup to the bucket at once and look for it there.
  3. *From then on:* a version that brings a migration that is not additive can
     answer 503 for a while, so it is started in a quiet hour.
  4. *Going back:* what 074 and 043 say of the way back stays the rule here, a
     restore of the backup taken before. The documents name the key and the
     version each archive needs.

  `RAHI_IDP_REGISTRATION_INTERVAL` gets its row. This cell sets no default for
  it.
- **B-6 (the supply-chain revisit runs again).** `cargo deny check` runs
  against the 0.14.0 tree. Each chassis-only advisory ignore and exact version
  skip in `deny.toml` is checked: one that no longer matches is removed, and one
  that still matches keeps its reason, updated to name 0.14.0. Nothing is
  relaxed.

## 4. Functional requirements

- **FR-001.** `fr001_046_every_rahi_package_resolves_to_one_version` passes
  with every resolved `rahi-*` package at `0.14.0`, and the packaging test that
  holds the image to the lockfile's version passes.
- **FR-002.** Spec 059's FR-003 holds: its test
  (`fr003_059_action_gate_core_resolves_once`) passes against the workspace pin.
- **FR-003.** `b4_fr003_the_manifest_is_closed_and_the_migrations_are_assembled`
  passes with the manifest at `1.0.0` against the 0.14.0 chassis constant.
- **FR-004.** A test of `app.egress` covers B-4: with path-style addressing the
  granted endpoint passes; without it a granted bucket name passes, a granted
  wildcard passes, and the granted endpoint alone fails; a grant to another
  service fails; an IP address without path-style addressing fails. In each case
  with a usable endpoint the verdict agrees with the chassis's own `backup_egress`
  check.
- **FR-005.** `RAHI_IDP_REGISTRATION_INTERVAL` is in the list of chassis settings
  that 043's FR-002 test holds to `docs/configuration.md`, and has its row there.
- **FR-006.** `b9_a_scope_erasure_leaves_exactly_this` passes with
  `rahi_schema_guard` in its list of tables that hold nothing of a scope, and
  nothing else in that test changes.

## 5. Acceptance criteria

- **AC-1.** `cargo test --workspace --locked` passes on the 0.14.0 tree.
- **AC-2.** `cargo deny check` passes with no unmatched ignore or skip, and
  section 7 records which waivers went and which stay.
- **AC-3.** The image builds on the 0.14.0 runtime and passes `docker/smoke.sh`
  in CI.
- **AC-4.** On an instance first started on the 0.13.0 image and then on this
  one, the documented steps work as written: a backup refuses, `aicortex backup
  rekey` succeeds, and the next backup succeeds. Section 7 records the run.

## 6. Out of scope

Any deployment's own upgrade. A readiness check of this cell (rahi 073) and an
exact service route (rahi 025). A setting that names the bucket of a backup.

## 7. Resolved decisions

- **D-1 (2026-12-31, wave).** Wave 4, for the reason of 074 D-1.

- **D-2 (2026-12-31, the trial of the bump).** rahi `v0.14.0` is a signed tag,
  and all nine crates are on crates.io at 0.14.0 with trusted-publishing data
  that names its commit. The provenance of the runtime image verifies, and names
  the same tag. On a local branch from `1cdde298`, never pushed:
  - *Code.* No product code needed a change. Clippy over the workspace with
    warnings denied is clean.
  - *Tests.* `cargo test --workspace --locked` with only the pins moved: 1414
    passed, 2 failed, 4 ignored. One failure is the packaging test, which asks
    for the image of the locked version (B-1). The other is the test that lists
    every table a scope erasure can leave, which did not know the chassis's new
    table `rahi_schema_guard`. That table never holds a row: the one insert
    offered to it is made to fail. With the image moved and the table listed,
    both test files pass. The whole suite was not run again after that.
  - *Supply chain.* `cargo deny check` passes with two ignores unmatched, so
    they go: RUSTSEC-2026-0387 (crypto-bigint 0.5) and RUSTSEC-2026-0620
    (curve25519-dalek 4.1.3). age 0.13.0 carries neither. Those for quick-xml
    0.39.4 and basic-toml stay, and so does the skip of tower-http 0.6.11.
  - *Not run.* The image was not built, and no instance was upgraded. AC-3 and
    AC-4 ask for both.

- **D-3 (2026-12-31, two pull requests).** As 074 D-3: the approval lands
  alone, then the pins, the image, the check and the documents with the build
  record.

- **D-4 (2026-12-31, approval).** The owner approves this spec by signing the
  head of the pull request that brings it, and it lands only with that
  signature. In front of them are D-2's facts, the operator's steps of B-5, and
  what the approval includes beyond the pins: the egress check of B-4. AC-4's
  upgrade run may come after the second pull request. The spec stays
  `in-progress` until it is recorded, and the run precedes the upgrade of any
  instance.

- **D-5 (2026-12-31, why the front matter lists files).** The policy guard admits a
  dependency change together with other files only when a spec approved before it
  lists them. The pins cannot land without the image and the erasure test's list
  (D-2), so `extends` names every file of the second pull request that another spec
  owns. The dated decisions in 014, 041, 043 and 072 follow in a text-only one.

- **D-6 (2026-12-31, build record, step 2).** All nine pins are `=0.14.0` and the
  image is 0.14.0's at the digest whose provenance D-2 verified. Eight rahi crates
  resolve once each; no member depends on the ninth, `rahi-harness` (071 D-5).
  `action-gate-core` stays at 0.3.1 and the shipped manifest at 1.0.0.
  - *Code.* The one product change is B-4's. `apps/aicortex` now
    depends on `rahi-ops`, which was a dependency of its tests.
  - *Waivers.* RUSTSEC-2026-0387 and RUSTSEC-2026-0620 are gone from `deny.toml`.
    RUSTSEC-2026-0194, RUSTSEC-2026-0195, RUSTSEC-2026-0374 and the skip of
    tower-http 0.6.11 stay and name 0.14.0. `cargo deny check` passes with no
    unmatched ignore or skip (AC-2).
  - *Tests.* Clippy with `-D warnings` is clean, and `cargo test --workspace
    --locked` passes: 1421 passed, 0 failed, 4 ignored (AC-1).
  - *Open.* AC-3 is CI's. AC-4's run is not done, so the spec stays
    `in-progress` (D-4).

- **D-7 (2026-12-31, the run of AC-4).** One throwaway instance on linux/arm64, with
  images built from `04b39fb9` (rahi 0.13.0) and `c257c04a` (rahi 0.14.0), followed
  `docs/operations.md`. Only the port, the image tag and the project name in
  `docker/compose.yml` differed.
  - *AC-4 holds.* After the upgrade the instance served and kept its data, a backup
    refused (exit 3), `aicortex backup rekey` succeeded, and so did the next backup.
  - *Interrupted.* Killed after the key was switched and before the proving backup
    was done, the instance kept serving and a plain backup succeeded. The repeated
    `rekey` took its own backup and finished. Another one after that changes nothing
    and exits 1.
  - *Restores.* The new archive opens with the new key on 0.14.0. With the old key it
    is refused, and so is the old archive on 0.14.0. The old archive opens with the
    old key on 0.13.0, once that version is built (043 D-19).
  - *Not covered.* linux/amd64, a bucket, more than one node, a mounted secret, and
    the image with a model.
  - *AC-3.* The image job passed on #522 for amd64 and arm64, with the smoke test. All
    criteria hold, so the spec is `complete`.

## 8. Open questions

None.

## Verification

```verify:cli
cargo tree --workspace --locked -i rahi-store@0.14.0
cargo test -p aicortex --locked --test cell
cargo test -p aicortex --locked --test egress_status
cargo test --workspace --locked
cargo deny check
```
