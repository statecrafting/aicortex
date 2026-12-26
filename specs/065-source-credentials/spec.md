---
id: "065-source-credentials"
title: "Source credentials: a subject's secret for an outside source, sealed at rest, write-only, and erased with its scope"
status: approved
kind: kernel
domain: ingest
created: "2026-11-30"
authors: ["Bartek Kus"]
implementation: in-progress
risk: critical
wave: 3
depends_on:
  - "010-chassis-adoption-and-workspace"
  - "012-store-schema-and-repositories"
  - "013-write-gate-and-redaction"
  - "014-memory-lifecycle-and-erasure"
  - "020-http-api-and-scopes"
  - "023-review-and-promotion"
  - "030-source-adapter-framework"
  - "041-privacy-and-egress-boundary"
summary: >
  A source adapter that reads the user's own account elsewhere (the first is
  mail over IMAPS, spec 031 B-6, by the owner's decision of 2026-11-27)
  needs a credential the user supplies: an app password for that account.
  No unit in this repository can hold one, and constitution VII forbids
  minting credentials or keeping account rows. This spec adds the narrowest
  store that serves the case: a per-scope credential, named by the source
  it unlocks, sealed with an AEAD under a key-encryption key the chassis
  reads through its governed secrets facade, never returned by any route,
  never written to a log, the decision chain, or a memory, readable only by
  the adapter run that the scope's owner started, and erased with the scope.
  It is not an identity, not a login, and not a key this cell accepts.
establishes:
  - "crates/aicortex-store/src/credential_repo.rs"
  - "crates/aicortex-store/tests/credentials.rs"
  - "crates/aicortex-api/src/credentials.rs"
  - "crates/aicortex-api/tests/credentials.rs"
  - "apps/aicortex/src/credential_key.rs"
  - "apps/aicortex/tests/credential_preflight.rs"
  - "crates/aicortex-ingest/tests/opener.rs"
  - "apps/aicortex/tests/credential_reseal.rs"
extends:
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/src/decision_ref.rs", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/src/decision_outbox.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/scopes.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/tests/authz.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/lib.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/dto.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/route.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/manifest.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "034-curation-workers", unit: "apps/aicortex/tests/grant_taken.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/run.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "apps/aicortex/src/ingest_surface.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "apps/aicortex/tests/ingest.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding.rs", nature: additive }
references:
  - { unit: { kind: file, path: "standards/spec/constitution.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/031-conversation-and-archive-imports/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/041-privacy-and-egress-boundary/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/013-write-gate-and-redaction/spec.md" }, role: constraint }
---

# 065: Source credentials

## 1. Purpose

Spec 031 B-6 imports mail "through the user's own authenticated account
with a query the user supplies". On 2026-11-27 the owner chose the
transport: IMAP over TLS to a host the operator declares, with the user's
app password held as a credential owned by the user's scope. Nothing in the
repository can hold that password today. The kernel's `Governed<Secrets>`
(`rahi://015`) reads deployment secrets by a declared name from the
environment or a mounted file; it has no notion of a subject, and the
chassis has no secret store of its own. The store's key material
(`rahi://011`) belongs to the store. An adapter that needs a per-user
credential has nowhere to keep it, and 031 B-1 says plainly that the
archive imports store none.

The predecessor's importers kept service tokens in configuration and in
plain rows (`openbrain://static-shared-key`), which is the failure this
repository's constitution VII exists to prevent. This spec keeps VII's
three prohibitions intact and says exactly why the new row is none of
them:

- **Mints no credential.** The mail provider issues the app password. This
  repository stores what the user hands it and issues nothing.
- **Keeps no account row.** A source credential authenticates this cell to
  someone else's service on the user's behalf. It never authenticates
  anyone to this cell. The only identity remains the rauthy `sub`, and the
  credential row is owned by a scope like any memory, with no username,
  password hash, or login of its own.
- **Accepts no static shared key.** The credential is per subject, supplied
  by that subject, and never presented to this cell by a client.

Whether that reading of VII holds is the owner's call (D-1). This spec is
drafted on it, and if the owner reads VII otherwise, the path is an
amendment spec, not a quiet exception.

## 2. Territory

- `crates/aicortex-store/src/credential_repo.rs` (new): the
  `source_credentials` table's repository, the sealing and opening of a
  credential under an injected key, and the `SourceSecret` type that holds
  an opened credential in memory.
- `crates/aicortex-store/src/migrations.rs` (012's): one additive migration
  creating `source_credentials`.
- `crates/aicortex-store/src/lib.rs` (012's): the module and its public
  items.
- `crates/aicortex-store/src/erasure.rs` (014's): `erase_scope` deletes the
  scope's credentials in the same transaction as the rest of the scope
  (B-6). Additive; 014's invariant-freeze on digest keys is untouched.
- `crates/aicortex-api/src/credentials.rs` (new) and
  `crates/aicortex-api/src/router.rs`, `lib.rs` (020's): the write-only
  routes of B-4.
- `apps/aicortex/src/credential_key.rs` (new): reads the key-encryption key
  through `Governed<Secrets>` and hands the store a sealing key.
- `apps/aicortex/manifest.toml` (010's): two declared secret names,
  `credential_kek` and `credential_kek_previous` (B-8, D-9), each with a
  comment naming this spec (041 B-2's form for a widening). `apps/aicortex/src/cell.rs` (010's) constructs the facade and
  the key at boot.
- Tests: `crates/aicortex-store/tests/credentials.rs`,
  `crates/aicortex-api/tests/credentials.rs`.

While `draft`, the units other specs own are `references` edges, so the
ratification gate does not freeze them for other work (045 D-18 records
what a draft `extends` edge did to #51). The approving change turns them
into `extends` edges, all `additive`.

Not here: the mail adapter, its IMAP transport, and its egress grant. They
consume this spec and belong to the spec that builds mail import (section
6).

## 3. Behavior

- **B-1 (what a credential is).** A source credential is a tuple of
  (credential id, scope, source id, label, sealed secret, key id, created,
  rotated), where the credential id is a random opaque value (D-8),
  the source id names a registered adapter (030's registry) and the label
  distinguishes two accounts of one source. A scope holds at most one
  credential per (source id, label). It MUST NOT carry a username field for
  this cell, a password hash, or any value this cell compares a presented
  value against.
- **B-2 (sealed at rest).** The secret MUST be sealed with AES-256-GCM
  (`ring`, already a workspace dependency) under a data key derived from the
  key-encryption key by HKDF-SHA256 with the key id as info. Each seal uses
  a fresh random 96-bit nonce. The additional authenticated data binds the
  scope id, the source id, the label, and the key id, so a sealed value
  copied to another row, scope, or source fails to open. The plaintext MUST
  NOT reach the store in any column, the work journal, the outbox, an
  event, or a backup.
- **B-3 (the key is the chassis's to hold).** The key-encryption key is a
  deployment secret read through `Governed<Secrets>` under the declared name
  `credential_kek`, 32 random bytes, base64. The cell MUST NOT generate,
  persist, log, or derive it from anything in the store. When the secret is
  absent, the cell boots, storing a credential answers `503
  credentials_unavailable`, and `preflight` reports it. Listing and deleting
  need no key and work (amended 2026-12-25, D-22). A key id is the
  first 8 bytes of SHA-256 over the key; opening under a different key id
  answers `credential_key_mismatch`, never garbage.
- **B-4 (write-only surface).** The owner of a scope MAY `PUT
  /scopes/{scope}/credentials/{source}` with the label and the secret in the
  body, `GET /scopes/{scope}/credentials` to list (credential id, source id,
  label, key id, created, rotated) and nothing else, and `DELETE
  /scopes/{scope}/credentials/{credential id}`. A label never appears in a
  request path (amended 2026-12-24, D-20). No route, response,
  error body, or event ever contains the secret or any derivative of it. The
  routes are person-only (a delegated agent token is refused, as 023's
  person-only routes are) and require the scope `credential.manage` (020 B-3;
  amended 2026-12-26, D-25).
- **B-5 (opened only for a run).** The secret is opened only by the ingest
  runner, for a run the scope's owner started, against the adapter the
  credential names, and is handed to that adapter as a `SourceSecret` whose
  `Debug` and `Display` print a fixed redaction, which implements no
  `Serialize`, and which zeroes its buffer on drop. It MUST NOT be opened
  for a dry run that makes no network call, and it MUST NOT outlive the run.
- **B-6 (erasure is real).** Deleting a credential, and erasing its scope
  (014 B-9), removes the row in the same transaction. A credential is never
  a memory and is never recalled, embedded, indexed, or exported (042).
- **B-7 (nothing enters the chain).** Each write, rotation, deletion, and
  open is recorded as a Decision that names the scope, source id, credential
  id, and key id, and MUST NOT carry the label, the secret, its length, or a
  digest of any of them (constitution XIII, 013 B-9; amended 2026-12-22, D-8).
- **B-8 (rotation).** A `PUT` over an existing credential replaces it. When
  the operator replaces the key-encryption key, the previous key MAY be
  supplied under `credential_kek_previous`; the cell reseals every
  credential under the new key in bounded batches and reports the count.
  Rotation is resumable: the previous key is accepted on every boot while
  any credential is still sealed under its key id, so a cell stopped
  mid-rotation finishes on its next boot, and a batch already resealed is
  not touched again. The operator withdraws the previous key once
  preflight (AC-3) reports no credential under an old key id. Without the
  previous key, credentials under the old key id answer
  `credential_key_mismatch` until the user supplies them again.

## 4. Functional requirements

- **FR-001.** `credential_repo` takes its sealing key as an injected type,
  so the store tests run without the kernel and without a real secret.
- **FR-002.** A round trip seals and opens a secret; a sealed value moved to
  another scope, source id, or label fails to open with `credential_tampered`;
  a value sealed under another key fails with `credential_key_mismatch`.
- **FR-003.** A test reads every column of `source_credentials`, the work
  journal, and the event stream after a `PUT` and finds no occurrence of
  the plaintext, and the API's response bodies for all four routes contain
  none.
- **FR-004.** `format!("{:?}", secret)` and `format!("{}", secret)` print the
  redaction, and `SourceSecret` is not `Serialize` (a compile-fail test or a
  trait-bound assertion).
- **FR-005.** `erase_scope` over a scope with credentials leaves none, and
  the erasure is one transaction with the rest of 014 B-9's work.
- **FR-006.** With `credential_kek` absent, a `PUT` answers
  `503 credentials_unavailable`; the listing, the deletion and the rest of the
  cell serve (amended 2026-12-25, D-22).
- **FR-007.** A delegated agent token, and a person's token without
  `credential.manage`, are refused on all credential routes, and another
  subject's scope answers as 020's scope check answers (amended 2026-12-26,
  D-25).
- **FR-008.** Rotation with `credential_kek_previous` reseals every row and a
  second boot without the previous key opens them all.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-store --locked --test credentials`
  passes (FR-001, FR-002, FR-003's store half, FR-005, FR-008).
- **AC-2.** `cargo test -p aicortex-api --locked --test credentials` passes
  (FR-003's API half, FR-006, FR-007).
- **AC-3.** `cargo test -p aicortex --locked --test credential_preflight`
  passes: `aicortex preflight` reports whether `credential_kek` is present
  and how many credentials are sealed under a key id other than the
  current one.

## 6. Out of scope

- The mail adapter, its IMAP client, its transport over a `Permit`, and the
  `http.egress` grant for its host. They belong to the spec that builds
  mail import. Because a dependency must be lower-numbered, spec 031 cannot
  depend on this spec: mail moves out of 031 into a later spec that depends
  on both, or 031 waits for an amendment. Which one is the owner's call
  (D-2).
- An operator-declared host without a rebuild. The ceiling is compiled into
  the binary (`include_str!` in `cell.rs`), so a host an operator chooses at
  deploy time needs either a fixed provider list in the repository manifest
  or a manifest overlay in rahi. That is a rahi question and its own spec
  (D-3).
- OAuth-based mail access (XOAUTH2). That is a token this cell would refresh
  on the user's behalf, a larger trust surface, and a later spec.
- A general secret store for any feature. This spec serves source adapters
  only; widening it is a new spec.

## 7. Resolved decisions

- **D-1 (2026-11-30; open, for the approving owner: constitution VII).**
  Section 1 reads VII's three prohibitions as not reaching a credential for
  an outside service that the user supplies and that authenticates nobody
  to this cell. If the owner agrees, approval records that reading here. If
  not, VII needs an amendment spec before this one can be approved, and the
  mail transport falls back to an uploaded mbox or `.eml` export, which
  needs no credential.
- **D-2 (2026-11-30; open, for the approving owner: where mail lives).**
  Recommended: a new spec after this one, "mail import over IMAPS", that
  depends on 031 and this spec and takes `sources/mail.rs` from 031's
  `establishes`. The alternative is to amend 031 to depend on a renumbered
  credential spec, which breaks build order. Moving the claim changes 031,
  which is a human act.
- **D-3 (2026-11-30; open: the host).** Recommended for the first build: a
  short list of well-known IMAPS hosts declared in the repository manifest
  with a 041 B-2 comment each, and the operator selecting one by
  configuration. A free host needs a rahi manifest overlay and is deferred.
- **D-4 (2026-11-30; why AES-256-GCM under HKDF, not a new crate).**
  `ring` is already in the tree under `deny.toml`'s single-version rule, so
  the seal adds no dependency. Rejected: an envelope scheme with a data key
  per row, which adds a wrapped key column and protects against nothing the
  per-row nonce and bound AAD do not, for a table expected to hold a handful
  of rows per scope.
- **D-5 (2026-11-30; a draft claims no unit it does not create).** As
  section 2 says: the seven units of 010, 012, 014, and 020 are
  `references` edges until approval.
- **D-6 (2026-11-30; why wave 3 at ordinal 065).** The contract's
  ordinal ranges stop at 059, and later specs take the wave of the work
  they serve, not of their ordinal (060 to 064 are wave 4). This spec
  serves an intake adapter (031 B-6), so it is wave 3, the intake wave of
  spec 002 section 5; its ordinal is only its place in build order.
- **D-7 (2026-12-12, owner approval).** The owner ratified this spec and
  settled its open decisions on the recommended side. D-1: constitution
  VII's prohibitions do not reach a credential for an outside service
  that the user supplies and that authenticates nobody to this cell; no
  amendment spec is needed. D-2: mail import over IMAPS is a new spec
  after this one, depending on 031 and 065, which takes
  `sources/mail.rs` from 031's `establishes` when it is written. D-3: the
  first build declares a short list of well-known IMAPS hosts in the
  repository manifest, each with a 041 B-2 comment, and the operator
  selects one by configuration; a free host waits for a rahi manifest
  overlay. Per D-5, the seven units of 010, 012, 014 and 020 are now
  `extends` edges, all additive.
- **D-8 (2026-12-22, amendment, the owner's decision of 2026-12-22).** B-7's
  Decisions name an opaque credential id instead of the label. A label
  separates two accounts of one source, so people will write an email address
  in it, and erasure cannot reach the immutable chain. The id is random, not
  derived from the label. The owner decided the ledger entry only. A necessary
  consequence, not part of that decision: B-1 gains the id, and B-4's listing
  returns it, because otherwise nobody could match a ledger entry to a
  credential that still exists. After a deletion the entry points at nothing.
- **D-9 (2026-12-22, amendment, the owner's decision of 2026-12-22).** The
  manifest declares `credential_kek_previous` beside `credential_kek`. B-8
  reads both and the kernel refuses an undeclared name, while section 2 named
  only one. This widens the manifest that 041 will freeze, so it lands before
  041 does.
- **D-10 (2026-12-22, the owner's decision of 2026-12-22).** `zeroize` becomes
  a direct dependency of the store, for B-5's zeroing on drop: a plain
  overwrite may be optimized away, and `unsafe` is forbidden here. It is
  already in the lock file. D-4's "adds no dependency" is about the seal and
  stands. The manifest change lands in its own pull request.

- **D-11 (2026-12-22, build, the dependency check of 048 D-2).** This spec
  starts while 023 is `in-progress` and 041 is `pending`, under the owner's
  decision of 2026-12-22 (048 D-2, pull request 239, not yet merged when this
  was written). The other six dependencies are `complete`.
  - **023: its code is on the default branch.** The one thing used is B-4's
    person-only rule: `require_person` in
    `crates/aicortex-curate/src/routes.rs` over `Caller::is_service` in
    `crates/aicortex-api/src/router.rs`. 023's Status of 2026-12-19 names one
    thing holding it open, its dependency 022, and no clause here names a
    client adapter.
  - **041: ordering only.** Its section 2 says it has no files of its own.
    What this spec takes from it is a rule and not code: the comment form of
    its B-2 for a manifest widening, which 032 already follows in
    `apps/aicortex/manifest.toml`. This spec adds no egress host and does not
    touch `remote.rs`, the two things 041 freezes for egress.

  This spec stays `in-progress` until 023 and 041 are `complete` and its own
  acceptance holds.

- **D-12 (2026-12-22, build, how the build lands and what the store half
  leaves out).** The store half lands first: the table, the seal, the
  repository, the erasure, and their tests, then the reseal of B-8 with
  FR-008's test. It claims none of
  the following, which later parts add:
  - B-7's Decisions. `credential_repo` ledgers nothing. A write or a deletion
    is staged into the caller's transaction so that its Decision can commit
    with it, and no production code calls the module until the Decisions
    exist.
  - B-5's zeroing. `SourceSecret` overwrites its buffer on drop, but safe Rust
    cannot promise that the write survives optimization, so B-5's "zeroes its
    buffer on drop" is not met until the `zeroize` crate is a dependency.
  - B-5's rule that only the ingest runner opens a secret. The store cannot
    enforce who calls it, and no runner calls it yet.
  - Reading `credential_kek` and `credential_kek_previous` (B-3, B-8), the
    boot step that drives the reseal, the routes (B-4, FR-006, FR-007,
    FR-003's API half), and preflight (AC-3).
- **D-13 (2026-12-22, build, choices the spec leaves to the store).**
  - *Schema.* `source_credentials` is the next free migration, 22, and is not
    additive: an older binary would erase a scope and leave its credentials
    (the reason 032's migration gives).
  - *Opaque id.* Each row carries `credential_id`, 16 random bytes in hex,
    from the start. By the owner's decision of 2026-12-22 a ledger entry names
    this id and never the label. A replacement and a reseal keep it; a
    credential deleted and supplied again gets a new one.
  - *Bounds.* A secret is 1 to 4096 bytes. A label is 1 to 128 bytes, not
    padded, with no control character. No refusal quotes either.
  - *`rotated`.* It is the time the owner last replaced the secret, empty until
    then, and `created` keeps the first time. A reseal changes neither: it
    changes the key id, which the listing already shows.
  - *Authenticated data.* A version string, then the scope id, source id,
    label and key id, each preceded by its length, so two rows never share an
    encoding.
  - *Reseal.* A batch is at most 100 rows, which keeps a batch of the longest
    secrets under the engine's 2 MiB log entry. A row the previous key cannot
    open is counted, left as it is, and passed over, so one damaged row does
    not stop the rest. An update names the nonce it read, so a secret replaced
    during the pass is never overwritten with the older one.
  - *Erasure.* The deletion joins the per-batch transaction of `erase_scope`,
    where 032's keys go. A finished scope erasure is replayed rather than run
    again unless something new arrived, so a credential now counts as
    something new; without that, one supplied after an erasure would survive
    the next. The erasure's row totals do not count credentials.
- **D-14 (2026-12-24, build, dependency).** The dependency D-10 decided:
  `aicortex-store` depends on `zeroize`, at the version already locked. It lands
  before the code that uses it (044 section 3.3).
- **D-15 (2026-12-24, build, the zeroing of D-12).** `SourceSecret` keeps its
  bytes in a buffer that `zeroize` overwrites on drop, spare capacity included,
  so B-5's zeroing is met. D-12's other points stay open, and until they are
  closed no production code calls the module.
- **D-16 (2026-12-24, the owner's decision of 2026-12-24, who may open).**
  Opening a secret takes a capability that only the runner can make. This closes
  the third point of D-12.
  - *Built in two parts* (this build's choice). `OpenerGrant` has no public way
    to be built or copied and is given out once in a process, when the cell is
    composed, to the ingest runner. `RunOpener` takes that grant and a run that
    is going on and that the scope's owner started; `CredentialRepo::open` takes
    a `RunOpener`. So a run's id opens nothing without the grant, and the grant
    opens nothing without a run.
  - *The first caller gets it.* `OpenerGrant::take` is public, so the cell must
    be the first to call it. Its first composition in a process takes the grant
    and later ones reuse it. When the first finds it gone, something else has
    it, and the cell does not start: `serve` stops with `opener_grant_taken`.
  - *A runner without the grant fails closed.* The runner's one way to a secret
    is `Runner::run_opener`, which refuses with `credential_no_grant` when it was
    given no grant. This and the boot refusal are two separate guards: routes are
    composed before the boot refuses, and neither guard relies on the other.
  - *What an opener reaches* is its run's scope and source. It is refused with
    `credential_no_run` once the run has ended.
  - *A second guard,* behind the types: a test reads the source and fails when a
    crate other than `aicortex-ingest` asks for an opener, or when anything but
    the cell's composition of the runner takes the grant.
- **D-17 (2026-12-24, build, the key and its preflight check).** A deployment
  sets `credential_kek` as `AICORTEX_CREDENTIAL_KEK` and
  `credential_kek_previous` as `AICORTEX_CREDENTIAL_KEK_PREVIOUS`, each 32 bytes
  in padded base64. The manifest grants both to one service, `credentials`.
  - *The check* is `app.credentials`. It reads the variables itself, after
    checking that the manifest grants them, because a preflight check is given
    no kernel. It counts credentials by key id, one scope at a time (012 B-3),
    and opens none, so the rule of D-12 holds. Credentials under another key, or
    held with no key set, are a warning. So is a count that ran out of time: it
    is a lower bound, and the check says so.
  - *A value that is not a key* is a state of its own and never counts as
    absent, so nothing is sealed or opened as if no key had been meant. The
    check fails and names the secret, not the value or its length. B-3 covers
    only an absent key.
  - *The owner's decision of 2026-12-24:* with a value that is not a key the
    cell boots, preflight fails, and credential operations refuse. It is the
    same for both secrets. Since D-22 listing and deleting are not among them.
- **D-18 (2026-12-24, build, the reseal at boot).** The managed service
  `credential-reseal` runs B-8's pass once at boot, when the deployment set both
  keys, and retries a pass that failed after a minute. With either key absent or
  malformed it touches nothing. It reads the keys through the kernel (B-3).
  - *Its Decisions (B-7).* One for each credential, in the same transaction, of
    kind `credential.reseal` with the reason code `credential_reseal`. It names
    the scope, source id, credential id and both key ids. The actor is
    `aicortex-credentials`, because no person asked for it. It also stands for
    the opening that a reseal needs. A credential its owner replaced meanwhile
    is left alone and gets none. The condition that decides this is fixed text of
    the crate (`&'static str`), and what varies in it is a bound parameter.
  - *The count (B-8)* is `aicortex_credentials_resealed_total`. Credentials the
    previous key could not open are `aicortex_credentials_unopened`.
  - *It opens each secret.* The secret itself is sealed under the key, so a
    reseal opens it and seals it again, one credential at a time, in a
    `SourceSecret` that is zeroed before the next.
  - *What is left of D-12.* The Decisions of a reseal exist; those of a write, a
    deletion and an opening for a run come with the code that does each.
  - *It uses no opener.* The reseal opens for no run, so it takes no `RunOpener`
    (D-16). Its own way to open, `open_for_reseal`, is private to the module and
    returns no secret from the pass.
- **D-19 (2026-12-24, build, a write and a deletion are recorded).** This closes
  the first point of D-12 for what an owner does. `CredentialRepo::put` and
  `CredentialRepo::delete` replace the staging calls, so the store has no way to
  change a credential for its owner without its Decision.
  - *The Decisions (B-7)* are of kind `credential.write`, `credential.replace`
    and `credential.delete`, with the reason codes `credential_write`,
    `credential_replace` and `credential_delete`. Each names the scope, source
    id, credential id and key id, and its actor is the owner. It commits with the
    change or neither does, and a deletion that found nothing leaves none.
  - *A credential is deleted by its id,* which the listing gives.
  - *They outlive the scope,* as its other Decisions do (014 D-24), and hold no
    label.
- **D-20 (2026-12-24, amendment, the owner's decision of 2026-12-24, "065 label:
  out of the URL").** B-4 had the label in the path of a `PUT` and a `DELETE`.
  A label never appears in a request path: a `PUT` carries it in the body beside
  the secret, and a `DELETE` names the opaque credential id that the listing
  returns (D-8).
- **D-21 (2026-12-24, build, the routes).** `crates/aicortex-api/src/credentials.rs`
  answers B-4 for the caller's own scope. The scope in the path is written as
  an export writes it: `personal`, `project:<key>` or `shared:<key>`.
  - *All three need one scope,* the listing included, and a person's token. The
    scope is `credential.manage` (D-25).
  - *A `PUT` answers* the credential id and whether it replaced an earlier
    secret, with 201 or 200. A source that no adapter is registered for is a 404.
    A refused body is never quoted.
  - *Without a key a `PUT` answers 503 (D-22):* `credentials_unavailable` when none
    is set, and `credential_key_malformed` when the value is not a key, so the
    two are never confused (D-17). The key is read through the kernel for each
    request and not kept.
  - *What is left of D-12:* opening for a run records no Decision yet. It comes
    with the first adapter that opens one.
- **D-22 (2026-12-25, amendment, the owner's decision of 2026-12-25, "065 list
  and delete: without the key").** Only storing a credential needs the key. A
  `GET` and a `DELETE` work while the key is absent or is not a key, because
  neither seals nor opens anything. They do not read it. A deletion records its
  Decision as before (D-19), and who may use the routes is unchanged (B-4,
  FR-007). This amends B-3, FR-006 and D-17.
- **D-23 (2026-12-25, build, tests only).** Three rules that no test showed now
  have one. A value sealed outside this program by the words of B-2 and B-3
  opens, so the stored form cannot change unseen. A credential supplied again
  after a deletion has a new id (B-1). A reseal keeps what its owner supplied
  meanwhile, and changes nothing when its Decision cannot be recorded (B-7, B-8).
  No code and no requirement changes.
- **D-24 (2026-12-26, build, tests only).** Three more rules have a test. A path
  names each of a person's scopes, and a credential is reached only in its own
  (B-4, D-21). The routes read the key through the kernel, so one the manifest
  does not grant is refused and not taken for absent (B-3, D-17). The scan of
  D-16 now reads `aicortex-ingest` too: there only the runner asks for an opener,
  and nothing takes the grant. No code and no requirement changes.
- **D-25 (2026-12-26, amendment, the owner's decision of 2026-12-26, a scope of
  its own).** The three routes of B-4 require `credential.manage`, and no other
  scope satisfies it (020 B-3). The owner of a deployment creates the scope in
  rauthy and grants it to the client that people use to manage their
  credentials. The manifest declares it for no native client, so a client that
  registers itself is not granted it, and until the owner grants it no token
  reaches the routes. This amends B-4 and FR-007, and with them D-21.

## Verification

```verify:cli
cargo test -p aicortex-store --locked --test credentials
cargo test -p aicortex-api --locked --test credentials
cargo test -p aicortex --locked --test credential_preflight
```
