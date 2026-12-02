---
id: "010-chassis-adoption-and-workspace"
title: "The cell: a Cargo workspace, pinned rahi crates, a declared manifest, and one line of main"
status: approved
kind: "kernel"
domain: "chassis"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: critical
wave: 1
depends_on:
  - "002-memory-thesis"
establishes:
  - "Cargo.toml"
  - "rust-toolchain.toml"
  - "deny.toml"
  - "apps/aicortex/Cargo.toml"
  - "apps/aicortex/src/main.rs"
  - "apps/aicortex/src/cell.rs"
  - "apps/aicortex/manifest.toml"
  - "apps/aicortex/tests/cell.rs"
extends:
  - { spec: "001-agentic-harness", unit: "spec-spine.toml", nature: additive }
summary: >
  The workspace and the seam to the chassis. rahi crates are pinned to one
  exact version in the workspace manifest and are never vendored or patched.
  The application is a `Cell`: it returns a manifest, a migration list, a
  router, and an operator router, and `main` hands it to rahi's runner,
  which owns argument parsing, boot, the verbs, and the exit codes. The
  manifest is the capability ceiling, and it starts closed: no egress host
  is declared until a spec needs one.
---

# 010: The cell

## 1. Purpose

Everything this product does happens inside a chassis that already exists.
This spec is the seam: it fixes how rahi is depended on, what the
application owes it, and what the application is forbidden from
reimplementing. Constitution VI is frozen here in buildable form.

The failure this forecloses is the one that killed the predecessor's
architecture: each capability became a copy of the whole server, so a fix
in one never reached the others (`openbrain://fork-per-feature`). If the
application is a `Cell` and nothing else, there is nowhere for a fork to
start.

## 2. Territory

The workspace root manifests, the toolchain pin, the supply-chain policy,
and the binary crate under `apps/aicortex`. Later specs extend `cell.rs`
additively as they add routes and migrations; each such spec declares an
`extends` edge on it.

Operator prerequisite (amended 2026-09-12, D-2): the nine rahi crates of
B-2, `rahi-cli` included, published to a registry at one exact version with
a matching release tag. Preparing this spec's code may begin before that
release exists; its acceptance cannot pass, and the spec cannot flip to
`implementation: complete`, until it does.

## 3. Behavior

- **B-1 (workspace).** A virtual workspace at the root with
  `[workspace.dependencies]` as the single place any third-party or rahi
  version is written. Crate manifests inherit with `workspace = true`.
  Rust edition 2024, toolchain pinned in `rust-toolchain.toml`, `unsafe`
  forbidden workspace-wide, clippy lints denied at the workspace level
  (`unwrap_used`, `expect_used`, `indexing_slicing`, `panic`), with
  `float_arithmetic` allowed only in `aicortex-index` and
  `aicortex-recall` through one documented `allow` at each crate root.
- **B-2 (rahi is pinned, never forked).** `rahi-types`, `rahi-store`,
  `rahi-ledger`, `rahi-kernel`, `rahi-idp`, `rahi-edge`, `rahi-ops`,
  `rahi-harness`, and `rahi-cli` are declared with one exact `=x.y.z`
  version, the same for all nine (amended 2026-09-12, D-2: `rahi-cli` was
  missing although B-3's `main` calls it). No `[patch]` section, no `path`
  dependency, no `git` dependency, no vendored copy, no fork. A test asserts
  the manifest contains no `[patch]` table, no rahi dependency with a `path`
  or `git` key, and all nine rahi crates at one version.
- **B-3 (the Cell).** `struct Aicortex` implements rahi's `Cell`:
  `manifest()` returns the embedded `manifest.toml`; `migrations()` returns
  the ordered migration list assembled from every crate that owns schema;
  `routes(state)` returns the merged product router; `operator_routes(state)`
  returns the operator surface. `main` is `rahi_cli::run(Aicortex)` and
  contains no argument parsing, no logging setup, and no listener.
- **B-4 (manifest starts closed).** `manifest.toml` declares identity,
  services, resources, and a capability catalog. `egress` is an empty list
  in this spec: the first host is added by the spec that needs it, with
  the reason in that spec's Behavior. Deny by default is the chassis's
  (`rahi://015`), and the ceiling being empty at the start is what makes
  additions visible in review.
- **B-5 (state, amended 2026-09-17, D-9).** The chassis constructs
  `rahi_edge::AppState` once and supplies it to the cell's routers for
  cloning into handlers. Later specs define how product handles reach
  handlers. No global or lazy static holds a connection.
- **B-6 (exit codes and errors).** The product's error type maps onto
  rahi's `Error` variants and inherits its exit codes; no new top-level
  exit code is invented.
- **B-7 (supply chain).** `deny.toml` refuses unmaintained and yanked
  crates, restricts licences to a permissive allowlist compatible with
  Apache-2.0 distribution, and denies duplicate major versions of the
  cryptographic and HTTP stacks.
- **B-8 (no reimplementation).** A test greps the workspace and fails on
  an `axum::Router::new()` outside `cell.rs` and the surface crates that
  spec 020 and 021 own, on any direct `hiqlite::` use, and on any
  `reqwest::Client::new()` outside the governed egress call sites.

## 4. Functional requirements

- **FR-001.** `cargo build --workspace --locked` succeeds with only the
  binary and no library crates yet.
- **FR-002.** `aicortex --help` lists rahi's verbs (`serve`, `preflight`,
  `migrate`, `backup`, `restore`, `ledger verify`) without the application
  declaring any of them.
- **FR-003 (amended 2026-09-13, D-3).** `tests/cell.rs` parses the
  embedded manifest with the chassis's `Manifest::parse`, computes its
  hash, and finds `resources.egress` empty; it finds `Aicortex::migrations()`
  empty, which is schema version 0. `aicortex preflight` against an empty
  temporary data directory prints every chassis check by name, in the
  chassis's order, and fails exactly one of them, `keys`.
- **FR-004.** The B-2 and B-8 grep tests fail when a `[patch]` table or a
  stray router is introduced.
- **FR-005.** The B-2 test fails when any of the nine rahi crates is
  missing, carries a `git` or `path` key, or is pinned to a version that
  differs from the other eight.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex --locked` passes.
- **AC-2.** `cargo deny check` passes.
- **AC-3 (amended 2026-09-13, D-3).** `aicortex preflight` on an empty
  temporary data directory exits 1 with `keys` as its only failing check,
  names every other check, and starts no network listener.

## 6. Out of scope

Every table (012), every route (020, 021), and every capability the
manifest will eventually declare. The reference deployment (044).

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** rahi is consumed from a registry by
  exact version rather than as a path dependency in a shared workspace,
  even during co-development. A path dependency makes the chassis
  contract mutable from inside the product, which is precisely the
  coupling that constitution VI forbids. The cost is a publish step per
  chassis change; the benefit is that a chassis bug cannot be hidden by a
  local edit.
- **D-2 (2026-09-12, amendment, revision-4 AI-01 with rahi RH-05).** B-2
  named eight rahi crates while B-3 requires `rahi_cli::run`, so the
  workspace could not build as specified; `rahi-cli` joins the pinned set.
  At the time of this amendment rahi has nine crates at `0.1.0`, no tags and
  no publication. The maintainer kept D-1's published-crate policy rather
  than relaxing it: rahi's RH-05 chooses registry publication of all nine
  crates with matching release tags, and this spec waits for that release.
  A Git revision is useful for a local spike and does not satisfy D-1;
  there is no Git dependency waiver, stated or implied. A session may
  prepare the workspace before the release (AGENTS.md step 7 keeps the
  spec `in-progress` with a dated Status note naming the missing release),
  but no acceptance criterion is reported as passed against anything other
  than the published crates. The maintainer adopted this on 2026-09-12
  through revision 4's aicortex decisions; the agent authored the text and
  this entry records that authority rather than assuming it.
- **D-3 (2026-09-13, amendment of FR-003 and AC-3).** FR-003 and AC-3 were
  written before the chassis's preflight existed, and they contradict it.
  At rahi `444bcf8`, preflight reports nine named checks (`config`,
  `data_dir`, `keys`, `restore_env`, `hiqlite`, `engine`, `rauthy`,
  `ledger`, `disk`) as PASS, FAIL, or SKIP and exits 1 on any failure. On
  an empty data directory the key set is missing, so `keys` fails and the
  store, engine, rauthy, and ledger checks are skipped: exit 1, never 0.
  Its report prints no manifest hash, no egress list, and no schema
  version. The chassis's own binary showed exactly this against an empty
  scratch directory on 2026-09-12. Because `main` is one line (B-3), the
  application cannot add to that output. The maintainer chose to amend
  this spec to the chassis. The manifest hash, the empty egress list, and
  schema version 0 are asserted in `tests/cell.rs` from the embedded
  manifest and the migration list, and the preflight criterion becomes the
  report it actually gives on an empty directory. Rejected: asking rahi to
  print those values and pass on a fresh volume, which would add a chassis
  spec and release to a bootstrap already waiting on one; and dropping the
  preflight criteria, which would leave the verb untested here. A preflight
  that exits 0 needs `first-boot` and a rauthy on loopback, which 002 §5
  places in wave 2, so it is not this spec's acceptance. The maintainer
  decided this on 2026-09-13; the agent authored the text and this entry
  records that authority rather than assuming it.
- **D-4 (2026-09-13, build: where the cell and its state live).** The
  chassis's `Cell` trait (rahi `444bcf8`, `rahi-cli`) has associated
  functions and no receiver, and it hands every router the chassis's own
  `rahi_edge::AppState`, which the chassis builds at boot around the store,
  the ledger, and the kernel. So `Aicortex` is a unit struct, and in this
  spec `cell.rs` builds no state: there are no product handles yet, and the
  one state value is cloned into handlers by the chassis, with no global
  and no lazy static holding a connection. B-5's sentence that `cell.rs`
  constructs `AppState` describes a chassis API that was not built that
  way; its invariant holds, and a later spec that adds product handles
  decides how they reach handlers. `cell.rs` is also the package's library
  root, with `main.rs` as the one-line binary, so `tests/cell.rs` can hold
  `Aicortex` to its declarations without a file outside this spec's
  territory. Rejected: a separate `lib.rs`, which adds a file to
  establish for no behaviour, and `#[path]` includes from the test, which
  compile the cell twice. B-6 has nothing to map yet: no product error
  type exists, and the first spec with fallible product code defines one.
- **D-5 (2026-09-13, build: the first source files meet the hash lint).**
  With the workspace present, `spec-spine lint --fail-on-warn` refuses the
  whole-file claims on files no content hash covers (`L-008`), the corpus
  being silent on it. The two pins, `rust-toolchain.toml` and `deny.toml`,
  join `[index] extra_hashed_inputs`, so a pin change restamps every shard
  as a governance change should. Rust sources and app manifests go to
  `[lint] unwitnessed_allowed`, the spec-spine 057 instrument rahi uses for
  the same case: hashing source would stale every shard on every edit, the
  coupling gate and `require_ownership` still refuse an unowned or uncoupled
  edit, and `check` keeps reporting the count. `spec-spine.toml` is 001's,
  hence this spec's `extends` edge on it.
- **D-6 (2026-09-13, build: what B-7 can refuse on the chassis's tree).**
  `cargo deny check` against the chassis's dependency tree found three
  things this workspace cannot fix without patching rahi, which B-2 and
  constitution VI forbid. The Mozilla root store (`webpki-root-certs`,
  under hiqlite's TLS stack) is CDLA-Permissive-2.0, a permissive data
  licence, so it joins the allowlist. `bincode` 2 (RUSTSEC-2025-0141,
  unmaintained, under hiqlite and cryptr) and `quick-xml` 0.39
  (RUSTSEC-2026-0194 and 0195, under s3-simple) are ignored by id with the
  path each arrives by. `unmaintained` stays `all`, so any new unmaintained
  crate is still refused. Duplicate versions are refused for the entry
  crates of both stacks (`ring`, `rustls`, `aws-lc-rs`, `ed25519-dalek`,
  `http`, `hyper`, `h2`, `axum`, `tower`, `tower-http`, `reqwest`), none of
  which is duplicated today. The chassis already carries two copies of
  `aws-lc-sys` and of the primitives `digest`, `curve25519-dalek`,
  `chacha20`, `block-buffer`, and `crypto-common`, so those stay warnings
  and are recorded in `deny.toml` as rahi's to converge. MPL-2.0 is not
  allowed, because nothing in the tree needs it. Every ignore and gap is
  revisited at the version bump that names the published release.
- **D-7 (2026-09-17, build: the ceiling names its schema version).** The
  published chassis refuses a manifest that does not say which manifest
  schema it was written for, and refuses a different major outright
  (`rahi://039` B-8; `rahi_types::MANIFEST_SCHEMA_VERSION` is `1.0.0` at
  rahi `0.1.0`). D-2's spike ran against rahi `main` at `52ad1a7`, which did
  not require it, so `manifest.toml` named only `ledger.schema_version` and
  `Manifest::parse` refused it at the release. B-4 lists what the ceiling
  declares and says nothing about the document's own schema, so the field is
  added rather than any requirement changed: `schema_version = "1.0.0"` at
  the top of `manifest.toml`, asserted in `tests/cell.rs` against the
  chassis's own constant so a chassis bump that moves the major fails in
  this test rather than at boot. `rahi-types` joins the crate's
  dev-dependencies for that constant, inheriting the workspace pin like the
  other eight. Rejected: asserting a literal `"1.0.0"` in the test, which
  lets the ceiling and the chassis drift apart silently.
- **D-8 (2026-09-17, build: D-6 revisited at the published release).** D-6
  requires every ignore and gap to be revisited when the pins name a
  published release. rahi `0.1.0` is published for all nine crates, none
  yanked, with a matching `v0.1.0` tag, and the nine pins already read
  `=0.1.0`, so no version moved and the revisit runs against the tree
  `Cargo.lock` resolves (509 packages). Every waiver still earns its place:
  removing the three advisory ignores fails the check again (RUSTSEC-2025-0141
  for `bincode` under hiqlite and cryptr, RUSTSEC-2026-0194 and
  RUSTSEC-2026-0195 for `quick-xml` under s3-simple), and removing
  CDLA-Permissive-2.0 rejects `webpki-root-certs`. Each arrives by the path
  D-6 recorded and none is reachable except through the chassis. The
  duplicate pairs D-6 named are unchanged (`aws-lc-sys` 0.39.1 and 0.45.0,
  and `digest`, `curve25519-dalek`, `chacha20`, `block-buffer`,
  `crypto-common`), and no entry crate of either refused stack is
  duplicated, so no `deny-multiple-versions` entry fires. `cargo deny check`
  reports advisories, bans, licences, and sources ok. Nothing was relaxed to
  get there; the next revisit is the next chassis bump.
- **D-9 (2026-09-17, amendment of B-5).** B-5 said `AppState` holds the
  product's own handles and "is constructed once by `cell.rs`". The chassis
  was not built that way, and at rahi `0.1.0` cannot be: `Cell` is a trait of
  associated functions with no receiver, and `routes` and `operator_routes`
  each *receive* an `AppState` the chassis built at boot around the store,
  the ledger, and the kernel. So `cell.rs` constructs nothing and there is no
  seam at which it could. D-4 recorded that discrepancy at build time but did
  not authorize changing an approved requirement, and the code shipped
  against a clause it does not satisfy as written. B-5 now states what the
  seam actually is: the chassis constructs the one state value and supplies
  it to the cell's routers, later specs decide how product handles reach
  handlers, and the invariant the clause exists for, that no global and no
  lazy static holds a connection, is unchanged and still binding. The
  enumeration of what `AppState` holds is dropped with it: that type is the
  chassis's, `rahi://015` specifies its contents, and restating them here
  would be a second description of someone else's structure to drift from.
  Rejected: leaving B-5 as approved and letting D-4 stand as a note on an
  unsatisfied clause, which leaves the corpus asserting something the code
  contradicts; and holding the product handles clause for a later spec to
  delete, which would amend B-5 twice for one fact. The maintainer approved
  this wording on 2026-09-17 and directed the amendment; the agent applied
  the approved text and this entry records that authority rather than
  assuming it.

- **D-10 (2026-10-10, dependency maintenance, PR 63).** Update safetensors
  to 0.8 with default features disabled and only `alloc` enabled. The
  embedding loader consumes in-memory `SafeTensors::deserialize`; it needs
  no file serialization API. Disabling `std` excludes safetensors' tempfile
  dependency and file-writing implementation. safetensors still declares
  a macOS-specific `libc` dependency independently of its features; the
  lockfile reuses the workspace's existing libc 0.2.189. Rejected: enabling the
  default feature set and relying solely on callers avoiding that API.
  Refresh tokio to 1.53.2 and uuid to 1.28.0 in the same grouped lockfile
  update, without changing the chassis pins or supply-chain policy.
- **D-11 (2026-10-29, dependency maintenance, PR 85: D-6 applied to four
  new advisories).** `cargo deny check` began refusing an unchanged tree on
  four advisories published after the last green run. Two are fixed in the
  lockfile: `rustls-webpki` moves 0.103.15 to 0.103.16 (RUSTSEC-2026-0382)
  and `webpki-root-certs` 1.0.9 to 1.0.11 (RUSTSEC-2026-0383); the
  resolver also points `tempfile` at the `getrandom` 0.3.4 already in the
  tree. The other two cannot be fixed here without patching the chassis,
  which B-2 forbids: `basic-toml` (RUSTSEC-2026-0374, unmaintained) arrives
  only at build time through `rahi-ops -> age 0.12 -> i18n-embed-fl ->
  i18n-config`, and `crypto-bigint` 0.5 (RUSTSEC-2026-0387) only through
  `rahi-ops -> age 0.12 -> p256 -> elliptic-curve 0.13`, whose patched line
  (0.7) `elliptic-curve` 0.13 cannot take. No P-256 operation runs on
  secret material here: rahi-ops keys backups with `age::x25519` only
  (`backup_identity`, `backup_recipient`, and the archive's encryptor and
  decryptor), and age reaches `p256` only through its tag recipients, which
  nothing in the tree constructs. Both are ignored by id in
  `deny.toml` with the path each arrives by, exactly as D-6 handles
  chassis-only advisories, and come out when rahi moves off `age` 0.12.
  `unmaintained` stays `all`. Rejected: a workspace `[patch]` of `age` or
  its dependencies, which forks the chassis.

  The same PR restores the rahi pins to `=0.6.0`. A grouped dependency
  update (PR 72) had moved seven of the nine to `=0.7.1` and left
  `rahi-idp` and `rahi-harness` at `=0.6.0`, which breaks B-2 (one exact
  version for all nine) and spec 058 FR-001 (every rahi package resolves to
  0.6.0); `tests/cell.rs` refuses it on both counts. A chassis move is its
  own adoption spec, as 046 and 058 were, so the pins go back to the
  version 058 approved rather than forward to one no spec has adopted.
  `action-gate-core` 0.2.0 returns beside the workspace's 0.3.0, the copy
  `rahi-kernel` 0.6.0 carries, as 058 records. Both advisory paths above
  hold at 0.6.0: `age` 0.12 arrives through `rahi-ops` 0.6.0, which also
  keys backups with `age::x25519` only.

- **D-12 (2026-11-24, dependency maintenance, PR 124 and the 020 manifest
  PR; owner approval 2026-11-24).** Two records. First, PR 124 applied D-6
  to six advisories published in November 2026: `quinn-proto` 0.11.19
  (RUSTSEC-2026-0523, 0524), `quinn-udp` 0.5.16 (RUSTSEC-2026-0538) and
  `url` 2.5.9 (RUSTSEC-2026-0592) are lockfile fixes; `chrono`
  (RUSTSEC-2026-0543) and `chrono-tz` (RUSTSEC-2026-0555) are unmaintained
  notices with no successor and are ignored by id. Unlike the earlier
  ignores they are not chassis-only: `aicortex-claims` names both (052's
  valid-time parsing), and the chassis reaches `chrono` through hiqlite's
  `cron` and `openraft`. They come out when `aicortex-claims` moves to a
  maintained time crate and a rahi bump does the same. PR 124 carried a
  `Spec-Drift-Waiver` because profile revision 22 refused this entry beside
  a policy file; revision 28 (063) allows it, so it is recorded here.
  Second, `apps/aicortex` takes the workspace's `base64` as a
  dev-dependency for 020's live rauthy harness (020 D-14), split from the
  020 code under policy isolation.
- **D-13 (2026-11-25, dependency edge, the 017 manifest PR).**
  `apps/aicortex` takes the workspace's `aicortex-graph` for 017's
  `app.graph` preflight check and extraction service (017 D-10). The crate
  sits below the app in spec 002's graph, so the edge points downward. It
  lands on its own, ahead of the code, under policy isolation (spec 044
  section 3.3). No requirement or acceptance criterion changes.
- **D-14 (2026-11-26, dependency edge, the 023 manifest commit).** The
  workspace declares `aicortex-curate`, the crate spec 023 founds (review
  queue, promotion, and the review route handlers), beside the other
  workspace libraries, with a path and an exact version so `cargo deny` sees a
  requirement, and `apps/aicortex` takes it, so the cell can hand the crate's
  routes to the API's extension seam (023 D-2). The edge points downward: the
  app sits above every crate (spec 002 section 4), and `aicortex-api` takes no
  dependency on `aicortex-curate`, which depends on it instead. The crate
  itself and its own `Cargo.lock` entry landed with it; this change adds the
  workspace declaration and the app's edge, and no third-party package. No
  requirement or acceptance criterion changes.

- **D-15 (2026-11-26, dependency edge, the 026 manifest commit).** The
  workspace declares `tracing` 0.1 and `aicortex-api` takes it as a
  dev-dependency, so 026's FR-006 can install a capturing subscriber under
  the fully assembled router and show that a search asking for entity
  pointers adds no occurrence of its query to any log line or span. The
  chassis already locks `tracing` 0.1.44, so `Cargo.lock` gains one
  dependency line on `aicortex-api` and no package, and `cargo deny` sees no
  new crate. It lands on its own, ahead of the code, under policy isolation
  (spec 044 section 3.3). No requirement or acceptance criterion changes.

- **D-16 (2026-11-26, dependency edge, the 030 manifest commit).** The
  workspace declares `aicortex-ingest`, the crate spec 030 founds (the source
  adapter trait, the runner, the cursor, the registry, and the run route
  handlers), beside the other workspace libraries, with a path and an exact
  version so `cargo deny` sees a requirement, and `apps/aicortex` takes it, so
  the cell can hand the crate's routes to the API's extension seam and report
  its registered sources in `aicortex preflight` (030 B-9, AC-2). The edge
  points downward: intake sits below the cell and above the surfaces in spec
  002's layering, and nothing below the app depends on it. The crate landed
  before this change with a manifest of workspace dependencies only, so this
  change adds the workspace declaration and the app's edge, and no third-party
  package. It lands on its own, ahead of the cell's wiring, under policy
  isolation (spec 044 section 3.3). No requirement or acceptance criterion
  changes.

- **D-17 (2026-11-30, supply chain, RUSTSEC-2026-0620).** The advisory
  is an arithmetic bug in curve25519-dalek's AVX-512 backend, patched only
  in 5.1.0. Two copies are in the tree. The 5.x copy, under `rahi-ledger ->
  attest-ledger-core -> ed25519-dalek 3`, moves 5.0.0 to 5.1.0 in the
  lockfile, so it is fixed rather than ignored. The 4.1.3 copy, reached only
  through the chassis's `rahi-ops -> age 0.12 -> x25519-dalek`, has no fixed
  4.x, and `deny.toml` ignores the advisory for it, dated 2026-11-30. On
  4.0.0 to 4.1.3 the backend is selected automatically whenever the crate
  is compiled on nightly and the CPU has `avx512ifma` and `avx512vl`; on
  stable it is never compiled in. The ignore rests on the assumption that
  every build uses the stable toolchain `rust-toolchain.toml` pins (B-1),
  never nightly; a nightly build, or a toolchain change away from stable,
  voids it. Removal trigger: the chassis moves to curve25519-dalek >= 5.1.0,
  checked at every chassis bump (D-6, D-11). No requirement changes.

- **D-18 (2026-12-01, toolchain).** The owner directed that the family's
  repositories build with the newest stable Rust. `rust-toolchain.toml`
  moves from 1.96.0 to 1.100.1 (B-1). Clippy 1.100.1 refuses code that
  clippy 1.96.0 accepts; that code was rewritten first, in PR 172 (015
  D-36, 016 D-14), and the rewrites pass under both toolchains, so no
  commit of `main` is red under the toolchain it names. Under 1.100.1,
  `cargo clippy` with warnings denied and `cargo fmt --all --check` are
  clean, and the workspace tests pass. `rust-version`, the floor a consumer needs,
  stays 1.96. The pin is still a stable release, so D-17's assumption
  holds. On this day the chassis repository still pins 1.96.0; the crates
  this workspace consumes are published sources and are built by this
  workspace's compiler either way. `deny.toml`'s comment still spells the
  old number: `deny.toml` is a policy file and changes in a pull request of
  its own. No requirement changes.

## Status (2026-09-17, complete: the chassis release landed)

rahi published all nine crates at `0.1.0`, none yanked, tagged `v0.1.0`. The
pins already read `=0.1.0`, so no version moved: `Cargo.lock` resolves and is
committed, the workspace builds, the seven tests pass, `cargo deny check` is
green, and D-6 was revisited in D-8. The three acceptance criteria hold on
the published crates, which is what D-2 required before any of them could be
reported as passed.

B-5 was the one clause the code did not satisfy as written, and the
maintainer amended it on 2026-09-17 (D-9) rather than leaving D-4's note
standing against an approved requirement. It now describes the seam the
chassis actually offers; the invariant it exists for is unchanged, and
`cell.rs` holds no state.

## Verification

```verify:cli
cargo test -p aicortex --locked
cargo deny check
```
