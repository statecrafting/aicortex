---
id: "013-write-gate-and-redaction"
title: "The write gate: refuse secrets, cap size, establish origin, quarantine the rest"
status: approved
kind: "kernel"
domain: "memory"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: critical
wave: 1
depends_on:
  - "012-store-schema-and-repositories"
establishes:
  - "crates/aicortex-gate/Cargo.toml"
  - "crates/aicortex-gate/src/lib.rs"
  - "crates/aicortex-gate/src/candidate.rs"
  - "crates/aicortex-gate/src/normalize.rs"
  - "crates/aicortex-gate/src/rules.rs"
  - "crates/aicortex-gate/src/secrets.rs"
  - "crates/aicortex-gate/src/limits.rs"
  - "crates/aicortex-gate/src/verdict.rs"
  - "crates/aicortex-gate/tests/gate.rs"
  - "crates/aicortex-gate/tests/capture.rs"
  - "crates/aicortex-gate/tests/common/"
  - "crates/aicortex-gate/tests/compile_fail/"
  - "crates/aicortex-gate/testdata/corpus/"
  - "crates/aicortex-store/src/decision_key.rs"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/src/provenance.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/Cargo.toml", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/memory_repo.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/provenance_repo.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/repo.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/common/", nature: additive }
constrains:
  - { flavor: invariant-freeze, unit: "crates/aicortex-store/src/memory_repo.rs", note: "no insert path exists that has not passed a Verdict" }
references:
  - { unit: { kind: file, path: "specs/014-memory-lifecycle-and-erasure/spec.md" }, role: evidence }
summary: >
  Everything that enters the store passes one gate, and the gate runs before
  the transaction opens. It refuses credentials rather than redacting them,
  because a redacted secret is still a secret that was transmitted, stored
  in a log, and possibly embedded. It caps size, requires an establishable
  origin, and quarantines rather than admits when origin is doubtful. Every
  refusal is a ledgered Decision with a reason code and never the offending
  content. The rule set is data, the corpus of fixtures is committed, and
  the gate is a pure function so its verdicts are reproducible in review.
---

# 013: The write gate

## 1. Purpose

A memory store is a place people paste things. Some of those things are API
keys, private keys, session cookies, and passwords, pasted by a human in a
hurry or by an agent summarizing a terminal buffer. Once such a value is
stored it is also embedded, indexed, backed up, and returned by recall, and
every one of those is a copy. The only safe moment is before the write.

The gate is also where origin is established. Constitution IX says a memory
without provenance is not stored; this spec is the code that enforces it and
decides what happens to content whose origin is merely asserted by the
caller rather than attested.

## 2. Territory

The `aicortex-gate` crate: the rule engine, the secret detectors, the
limits, and the verdict type. It has no I/O and no async; it is a pure
function from a candidate to a `Verdict`, which makes it exhaustively
testable against a committed corpus. It freezes on the store's insert path
the property that no write happens without a verdict.

B-9's digest keys are not the gate's: they are minted where the Decision is
appended and held in the application store under 012's schema, so the gate
stays pure. The property that erasure destroys those keys was frozen here on
014's erasure path (amended 2026-09-12, D-2) and now lives with spec 014,
which establishes that unit and which carries the invariant verbatim in its
own `constrains` list, as its B-11 and its FR-007 (amended 2026-09-17,
D-11). What stays here is FR-008: no surface and no document of this
repository claims that erasure reaches refusal and quarantine records until
014's FR-007 shows it.

## 3. Behavior

- **B-1 (position).** `Gate::evaluate(&Candidate) -> Verdict` runs before
  any transaction opens. `MemoryRepo::insert` takes an `Admitted` value
  that only `Verdict::Admit` can produce, so an insert without a verdict
  does not typecheck.
- **B-2 (verdicts).** `Verdict` is `Admit(Admitted)`,
  `Quarantine(Admitted, Reason)`, or `Refuse(Reason)`. `Reason` is a closed
  enum with a stable code and a human sentence: `SecretDetected`,
  `TooLarge`, `EmptyAfterNormalization`, `OriginUnestablished`,
  `UnsupportedMedia`, `RateExceeded`, `PolicyDenied`.
- **B-3 (secrets are refused, never redacted).** A detected credential is
  a refusal of the whole candidate. The response names the reason and the
  offset, and contains neither the value nor a masked form of it. Redaction
  is rejected because it still stores a record that a secret existed at a
  place, still transmitted the value to this process, and still tempts a
  later reader into reconstructing it.
- **B-4 (detectors).** Prefix detectors for the well-known token shapes,
  PEM block detectors for private keys, a URL detector for embedded
  credentials, a JWT detector for three base64url segments with a
  decodable header, and a Shannon-entropy detector over long unbroken
  tokens with a configurable threshold. Every detector is data-driven from
  `rules.rs` so adding one is a table row and a fixture, not a code path.
- **B-5 (false positives are an operator decision).** A refusal can be
  overridden per candidate by an operator-authenticated call carrying the
  reason code and a justification. The override is a ledgered Decision
  naming the subject who made it, and the memory is admitted with
  `trust: Assertion` and a marker in its provenance. An override lifts only
  the check it names: every other check still runs, and the candidate must pass
  them (amended 2026-12-26, 068 D-9). There is no
  configuration flag that disables the gate globally.
- **B-6 (limits).** Text longer than the ceiling (default 64 KiB), a
  candidate with more than the configured media references, and a
  normalized-empty body are refused. The ceiling is configurable downward
  only.
- **B-7 (origin).** A candidate carries a `SourceRef` and the authenticated
  actor. When the source is one the deployment trusts (an authenticated
  client, a registered adapter), the verdict may be `Admit`. When the
  source is asserted but unverifiable (a pasted export, an unauthenticated
  webhook that passed a shared-secret check only), the verdict is
  `Quarantine`, which stores the memory with `Status::Quarantined`,
  invisible to retrieval until a human or a curator promotes it.
- **B-8 (normalization).** Before evaluation, content is normalized: Unicode
  NFC, trailing whitespace stripped, zero-width and bidirectional control
  characters removed. The last is a safety property, not tidiness: those
  characters are used to hide instructions inside text that will be shown
  to a model.
- **B-9 (ledger).** Every `Refuse` and every `Quarantine` appends a
  Decision through rahi's ledger with the reason code, the scope, the
  actor, and a keyed digest of the normalized content, never the content
  and never an unkeyed hash of it (amended 2026-09-12, D-2). The digest is
  HMAC-SHA-256 under a key minted for that one Decision. The Decision
  carries the digest, the algorithm identifier, and the key id; the key
  lives only in an application-store row naming the scope and, for a
  quarantine, the memory id. There is no shared or permanent digest key.
  Erasure destroys a key together with the object it covers: erasing a
  quarantined memory (014 B-7) destroys its Decision's key, and erasing a
  scope (014 B-9) destroys every key in the scope. A destroyed key leaves
  the chained digest as an opaque value that cannot be confirmed against a
  guessed body, which is what lets an append-only chain and constitution
  XIII both hold. The request path does not await the append.
- **B-10 (determinism).** The gate is pure and has no clock, no randomness,
  and no network. The same candidate and rule set always yield the same
  verdict, so a fixture corpus is a regression suite.

## 4. Functional requirements

- **FR-001.** Every fixture in `testdata/corpus/` yields its recorded
  verdict and reason code. The corpus contains at minimum: a plain note, a
  note containing each detector's positive case, a note with a
  high-entropy but benign identifier that must be admitted, an oversize
  note, a note with bidirectional control characters, and an
  origin-unverifiable note.
- **FR-002.** A refusal response contains no substring of the offending
  value, asserted by searching the serialized error for the fixture's
  secret.
- **FR-003.** An operator override admits exactly one candidate and emits
  exactly one Decision naming the operator subject.
- **FR-004.** A compile-fail test asserts `MemoryRepo::insert` cannot be
  called with a candidate that has not been through the gate.
- **FR-005.** The entropy detector's false-positive rate on a committed
  corpus of benign identifiers is zero at the shipped threshold.
- **FR-006.** A refusal's Decision carries the keyed digest, the algorithm
  identifier, and the key id. Neither the SHA-256 of the fixture body nor
  any substring of it appears in the serialized Decision; recomputing the
  keyed digest with the stored key reproduces it.
- **FR-007.** Two refusals of the same candidate mint two keys and two
  different digests, so a replayed candidate never recovers an earlier
  Decision's key. After a key row is destroyed, no store operation
  recomputes or returns that Decision's digest input.
- **FR-008.** No surface or document claims that erasure reaches refusal
  and quarantine records until 014's erasure tests show the key destroyed,
  a backup taken after the erasure holding no key, and no replay (capture,
  outbox, or import) restoring it. A backup taken before the erasure still
  holds the key until that backup is discarded; the erasure result says so
  rather than implying otherwise.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-gate --locked` passes over the whole
  corpus.
- **AC-2.** A capture of a fixture containing an API key is refused end to
  end, the store holds no row, and the ledger holds one Decision.

## 6. Out of scope

Redaction for display, which does not exist here. Rate limiting, which is
the chassis's (`rahi://020`, `rahi://025`). Promotion out of quarantine
(023). What the client is told, beyond the reason code (020, 021).

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Refuse rather than redact. Rejected
  alternative: store with the secret replaced by a placeholder, which was
  attractive because it preserves the surrounding note. It loses because
  the secret has already been transmitted and logged by then, and because
  a stored placeholder invites a future feature to "recover" the original.
- **D-2 (2026-09-12, amendment, revision-4 AI-03).** B-9 appended an
  unkeyed content hash for every refusal and quarantine. For a short or
  predictable body that hash can be confirmed by guessing, and because the
  chain is append-only it can never be erased, which contradicts
  constitution XIII's "memory content never enters the decision chain" in
  effect if not in letter. Draft 045 surfaced the conflict when its own
  erasure rule refused to keep digests of erased bodies. The maintainer
  chose keyed digests with an erasure-scoped key lifecycle in the
  application store, for memories and coordination alike. Rejected: one
  deployment-wide digest key, which would make every digest confirmable
  for as long as the deployment exists and so defeat per-object erasure;
  and keeping the unkeyed hash while narrowing 045's rule, which leaves the
  guessing problem in place for memories. HMAC-SHA-256 and a key per
  Decision are this amendment's concrete choice; a later decision may
  change the construction only by recording the new algorithm identifier
  beside new digests and never by reinterpreting old ones. Erasure is not
  claimed for these records until key destruction, backups, and replay are
  tested (FR-008). The maintainer adopted this on 2026-09-12; the agent
  authored the text and this entry records that authority rather than
  assuming it.

- **D-3 (2026-09-17, build session).** B-8 says "zero-width and
  bidirectional control characters"; this session had to say which
  codepoints that is. The table in `normalize.rs` is the zero-width family
  (`U+200B`..`U+200D`, `U+2060`, `U+FEFF`, `U+00AD`, `U+180E`), the
  bidirectional marks, embeddings and overrides (`U+200E`, `U+200F`,
  `U+202A`..`U+202E`), and the isolates (`U+2066`..`U+2069`). Rejected: a
  Unicode category test on `Cf`, which also deletes every unassigned future
  addition to the category and the interlinear annotation characters; and
  `default_ignorable`, which deletes the variation selectors that carry
  meaning in an emoji sequence. The known cost of the table as written is
  that a zero-width joiner inside an emoji sequence is deleted with the
  rest, so a joined sequence normalizes to its components. That is a
  deliberate trade: B-8's stated purpose is that what the detectors scan is
  what a reader sees, and the joiner is the character that concatenates a
  hidden token onto a visible word.
- **D-4 (2026-09-17, build session).** The Shannon-entropy detector of B-4
  is integer arithmetic in Q16 fixed point, not floating point. Two reasons,
  and either would be enough. Spec 010 B-1 denies
  `clippy::float_arithmetic` outside `aicortex-index` and
  `aicortex-recall`, and this crate is neither; and B-10 requires the same
  candidate to yield the same verdict always, which an integer comparison
  gives on every target rather than approximately. The shipped threshold is
  4.50 bits per character over tokens of at least 24 characters that mix
  upper case, lower case and digits. That last guard is most of FR-005 in
  one condition: a hex digest, a ULID and a dashed UUID all fail it and are
  never measured. This entry records the numbers so a later change to them
  is visible as a change rather than as a tweak.
- **D-5 (2026-09-17, build session).** `Admitted` lives in
  `aicortex-gate`, and `aicortex-store` depends on `aicortex-gate` for it.
  B-1 requires `MemoryRepo::insert` to take a value only `Verdict::Admit`
  can produce, so the type must be private to the gate and nameable at the
  store's seam, which is exactly a store-to-gate edge. It is acyclic: the
  gate depends on `aicortex-types` and nothing else in this workspace, and
  spec 002 section 4 places both crates in one layer rather than ordering
  them. Rejected: putting `Admitted` in `aicortex-types`, where a public
  constructor would make it forgeable by anyone and a private one would
  leave the gate unable to mint it, so the type would prove nothing; and a
  runtime check inside `insert`, which is not a type-level property and so
  could not be asserted by FR-004's compile-fail case.
- **D-6 (2026-09-17, build session).** B-9's key row lives in
  `crates/aicortex-store/src/decision_key.rs`, a file this spec establishes
  inside spec 012's crate, with its own migration at schema version 3
  declared through an `extends` edge on `migrations.rs`. Section 2 puts the
  keys "in the application store under 012's schema" while keeping the gate
  pure, and the store is where a table lives. Related and smaller: the
  `provenance` projection table gains no column for B-5's override marker,
  so `ProvenanceRepo::get` returns `admission: None`. That is the
  projection behaving as 012 D-3 describes every column, with the record as
  the single source of truth; the marker is on the record and round-trips
  through `MemoryRepo::get`, which the FR-003 test asserts. If a surface
  later needs to *query* for overridden memories, that is a column a later
  spec adds with its own migration.
- **D-7 (2026-09-17, build session).** AC-2 is a claim about a capture, not
  about the gate: gate, store and ledger together. The composition lives in
  `crates/aicortex-gate/tests/capture.rs`, with `aicortex-store` and
  `rahi-ledger` as development-only dependencies of this crate. That is a
  dependency cycle in the development graph, which Cargo permits and
  resolves, and it keeps AC-1's declared command (`cargo test -p
  aicortex-gate`) the command that also proves AC-2. Rejected: a capture
  module in `apps/aicortex`, which would put product code in the cell's
  territory for spec 020 to replace; and writing the composition inline in
  the test, which would assert about code nothing else runs.
- **D-8 (2026-09-17, build session).** `Override` carries the id of the one
  candidate it admits, and `Gate::evaluate_overridden` refuses an override
  that names another. B-5 says "per candidate", and without the binding the
  phrase would describe an intention rather than a property: the same
  override value would admit any candidate refused for the same code, which
  is a switch with extra steps. FR-003's "admits exactly one candidate" is
  now a compile-time-shaped fact asserted at run time rather than a
  description.
- **D-9 (2026-09-17, build session).** The `## Verification` block also
  runs `cargo test -p aicortex-store`. This spec changes
  `MemoryRepo::insert`'s signature under an `extends` edge, so a
  verification of 013 that did not run 012's tests would be green on a tree
  where 012's acceptance had silently stopped holding. A green command is
  not evidence for a criterion it does not exercise. Related: spec 012's
  own B-8 test no longer offers a body over the default ceiling, because
  there is no `Admitted` for one; the gate carries the same 64 KiB ceiling
  and refuses first. The test now asserts that the gate refuses it and
  keeps the storage-boundary check against a narrowed repository, so B-8's
  claim ("a second check at the storage boundary ... catches a future
  caller that bypassed the gate") is proved at both layers rather than one.

- **D-10 (2026-09-17, build session; resolved the same day by D-11).**
  Every acceptance criterion of this spec holds and is verified on this
  tree: `cargo test -p aicortex-gate --locked` is green over the whole
  corpus (AC-1), and `capture.rs` refuses an API-key fixture end to end,
  leaving no row in `memory`, `provenance`, `memory_derivation`, `scope`,
  `scope_counter` or `outbox` and one Decision in the chain (AC-2). The
  lifecycle flip was nevertheless blocked, by a corpus-level contradiction
  the build session had no authority to resolve.

  Section 2 froze an invariant on a file spec 014 will create:
  `constrains: { flavor: invariant-freeze, unit:
  "crates/aicortex-store/src/erasure.rs", note: "erasure destroys the B-9
  digest key of every Decision about the erased memory or scope" }`, added
  by the D-2 amendment. That file is spec 014's to establish and does not
  exist yet. The corpus contract (`standards/spec/contract.md`, "Lifecycle
  in a specify-first corpus") makes an unresolved *owned* unit an error
  rather than a warning once a spec is `approved` + `complete`, and
  `constrains` is an owning edge there (`references` is named as the only
  non-owning one). Flipping this spec to `complete` therefore turned
  `I-004` into a blocking diagnostic and `spec-spine check` into exit 1.

  The build session held the spec at `in-progress` and reported the
  contradiction rather than take any of the three edits that would have
  cleared it, because each was reserved: retargeting or dropping the edge
  changes what this spec requires of 014; a `Spec-Drift-Waiver:` is a human
  instrument a driven session never self-approves; and amending the
  contract's lifecycle table is a standards change. D-11 records what the
  maintainer authorized.
- **D-11 (2026-09-17, amendment, human-authorized).** The maintainer
  authorized one narrowly scoped corpus amendment to resolve D-10: place
  the erasure constraint with spec 014, which establishes `erasure.rs`,
  preserving the security requirement whole and its traceability to this
  spec. The authorization was explicit that this is that amendment and not
  a general relaxation of `constrains`-edge validation, and that a
  placeholder `erasure.rs`, an early implementation of 014, a suppression
  of validation, and a waiver were all out of bounds.

  What was done. The invariant-freeze moved to spec 014's `constrains`
  list, on the same unit, with its note carried across verbatim. Spec 014
  gained B-11, which makes destroying the keys a behavior it owns, and
  FR-007, which makes the three things FR-008 below demands (the key
  destroyed, a backup taken after the erasure holding none, and no replay
  restoring one) into evidence 014's acceptance must produce. Spec 014
  gained `references: { unit: specs/013-write-gate-and-redaction/spec.md,
  role: constraint }`, the corpus's existing idiom for "bound by that
  spec", which spec 045 already uses against this one; this spec gained the
  matching `references` edge to 014's spec so the deferred obligation is
  reachable from here. Spec 014 records the same authorization as its D-2.

  Why this is not a weakening. A `constrains` note is prose the registry
  carries and the coupling gate resolves as authority over a unit; the
  mechanical check is the same whichever spec declares it, because it is
  the unit that is frozen, not the declarer. What the move *adds* is
  enforcement the note alone could never give: a constrains edge cannot
  compel a test, and FR-007 can, so `spec-spine verify 014` now fails if
  `erase` and `erase_scope` leave a key behind. The one thing given up is
  that an edit to `erasure.rs` no longer surfaces this spec as an
  authority; the `references: role: constraint` edge on 014 restores that
  signal in the direction that matters, from the spec being built to the
  spec that constrains it. FR-008 is untouched and still lives here.

- **D-12 (2026-09-17, build session, from independent review).** The
  entropy detector of B-4 measures each maximal run of credential-alphabet
  characters inside a token, not the token as a whole. The first
  implementation asked whether the *whole* token was made of
  [`Charset::Token`] characters and skipped it otherwise, which review
  defeated by writing `this:<secret>!`: the colon and the bang are neither
  token boundaries (the boundary table holds the quotes and brackets prose
  puts *around* a value) nor members of any credential alphabet, so the
  guard answered "not a credential shape" and the value was **admitted**.
  Confirmed by restoring the old predicate against the new fixture, which
  admits the credential; `secret-high-entropy-token-glued` is the committed
  regression case. The published-prefix detectors were never affected,
  because they only require `min_tail` admitted characters after the
  literal prefix; the gap was specific to the no-published-prefix catch-all
  that B-4 justifies as the backstop for exactly this shape. The URL and
  JWT detectors keep their whole-token view, because a URL and a JWT are
  built from the characters this split separates on. Rejected: adding the
  punctuation to the boundary table, which would have split
  `scheme://user:password@host` into pieces and blinded the URL detector.

- **D-13 (2026-10-06, implementation).** The AC-2 test fixture opens its
  single-voter store through a bounded retry on fresh ports, each attempt in a
  fresh directory. Its free-port probe releases the listener before the store
  binds, so a parallel test can take the port in between; CI failed on that
  race with "Address already in use". Any other open failure still fails the
  test. The store crate's own fixture already retries this way.
- **D-14 (2026-10-25, decision, no change to behavior).** Where the gate
  stands on durable memory versus runtime state. The observation is
  `gbrain://memory-boundaries` (`docs/design/00-lineage.md`): preferences,
  corrections, decisions, commitments, and facts belong in shared memory;
  task progress, tool output, local paths, enabled plugins, connection
  settings, credentials, and activation state do not. The gate's answer
  per class, with nothing in B-1 to B-10 changed:
  - **Refused:** credentials, and connection settings that carry one (a
    URL with embedded credentials, a token, a key, a connection string with
    a password). B-3 and B-4 already refuse these; no new rule is needed.
  - **Quarantined:** nothing new. B-7 quarantines by origin, and a runtime
    class says nothing about origin.
  - **Documented only:** task progress, tool output, local paths, which
    plugins, servers, or hooks are active, and connection settings that
    carry no secret. Spec 022 keeps them out at the capture side, where the
    session's structure is known.
  The gate does not classify these because it is a pure structural
  function (B-10), and recognizing "task progress" or "tool output" in
  free text is a semantic judgment that a rule table would get wrong in
  both directions, which is the same reason 019 D-1 rejects injection
  detection. 011 B-4's kinds already carry the durable classes:
  `Preference`, `Correction`, `Decision`, `Fact`, and `Task` for a
  commitment. A `Task` memory states what someone committed to, never how
  far a session got. A remembered preference never installs, authorizes,
  or activates anything, which 019 B-4 already guarantees. This entry
  records a choice the spec was silent on; it changes no requirement, so
  the spec stays approved and complete.
- **D-15 (2026-12-22, build, titles).** B-6 names the text and is silent on
  the title, which had no limit. The normalized title counts toward the same
  ceiling, so the two together are at most 64 KiB by default. The refusal is
  `too_large`, as for the text.
- **D-16 (2026-12-26, build, tests only).** Tests now hold B-8 whole: exactly
  the characters D-3 lists are deleted, from the text and from the title; the
  result is NFC, also where a deleted character stood between a letter and its
  accent; and no line ends in whitespace. No requirement changes.

## Verification

```verify:cli
cargo test -p aicortex-gate --locked
cargo test -p aicortex-store --locked
```
