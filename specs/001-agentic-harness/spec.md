---
id: "001-agentic-harness"
title: "Agentic engineering harness: session protocol, skills, agents, hooks, and the gate"
status: approved
kind: "governance"
domain: "governance"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 1
depends_on:
  - "000-aicortex-bootstrap"
establishes:
  - "AGENTS.md"
  - "CLAUDE.md"
  - "README.md"
  - "Makefile"
  - "spec-spine.toml"
  - ".mcp.json"
  - "standards/spec/contract.md"
  - "standards/spec/templates/"
  - ".claude/settings.json"
  - ".claude/agents/"
  - ".claude/rules/"
  - ".claude/skills/"
  - ".github/workflows/govern.yml"
  - ".github/workflows/statecraft-ai-review.yml"
  - ".github/workflows/statecraft-ci.yml"
  - ".github/workflows/cargo-deny.yml"
  - ".github/workflows/corpus-attestation.yml"
  - ".github/workflows/spec-dag.yml"
  - ".github/CODEOWNERS"
  - ".github/dependabot.yml"
  - ".statecraft/"
  - ".githooks/"
  - ".gitattributes"
  - ".gitignore"
  - ".gitleaks.toml"
  - "scripts/check-authored-content.sh"
  - "scripts/statecraft/"
  - "scripts/spec-dag.sh"
references:
  - { unit: { kind: file, path: "docs/design/00-lineage.md" }, role: context }
summary: >
  The machinery that turns the corpus into work: AGENTS.md as the
  cross-agent session protocol and backlog discipline, CLAUDE.md as the
  Claude Code overlay, six behavioral rules of which three are path-scoped,
  four subagents, ten skills, the reliance on Statecraft's own hooks, one
  Makefile that is the single definition of the gate and splits its reading
  half from its writing half, and a CI workflow that runs the same targets.
  This spec is complete on arrival: the harness exists before the first line
  of product code.
---

# 001: Agentic engineering harness

## 1. Purpose

The corpus is only a design until something drives it. This spec owns the
surfaces that make a driven session behave the same way every time: where
it starts, how it picks work, what it must not do, and what it must prove
before it stops. It is carried from the harness generation used by `hqgit`,
with the crate map, the invariants, and the taxonomies replaced by this
product's.

## 2. Territory

Every governance surface at the repository root plus `.claude/`,
`.github/`, `scripts/`, and `standards/spec/{contract,templates}`. The
constitution is 000's; this spec owns the operational summary of it.

## 3. Behavior

- **B-1 (protocol location).** `AGENTS.md` is the single source for the
  session-init protocol and the backlog discipline, read by every agent
  runtime through the AGENTS.md standard. The `/prime` skill dispatches to
  it and never carries a second copy of the protocol.
- **B-2 (the gate is the Makefile).** `make ci` is the definition of what
  CI validates. Every target is guarded so the composite is green on a
  specify-only tree, because before spec 010 lands there is no
  `Cargo.toml`. The chain is split: `make gate` reads and never writes,
  `make refresh` is the writing half, and `make spine` is the two in order
  for a session that can commit the regenerated shards. CI runs the same
  chain through the read-only half. The coupling base is resolved from the
  repository, never assumed to be `origin/main`.
- **B-3 (rules).** Three standing rules load at init (orchestrator,
  governed artifact reads, the coherence guard) and three path-scoped rules
  load on touch (`memory-invariants` for the admission, understanding,
  recall, and MCP crates; `build-commands` for anything under `crates/`,
  `apps/`, `eval/`, `docker/`, or `deploy/`;
  `derived-artifacts-are-compiler-output` for `.statecraft/derived/**`). A scoped rule
  reinforces a standing one where the work is; it never replaces it.
- **B-4 (agents).** `architect`, `explorer`, `implementer`, and `reviewer`,
  all self-contained, with the read-only ones actually read-only.
- **B-5 (hooks; amended 2026-12-27, D-24).** This repository carries no
  hooks: `.claude/settings.json` holds permissions and attribution only. The
  local hooks are Statecraft's own. `statecraft-cli home apply` installs them
  once per machine, for every repository that has
  `.statecraft/environment.json`. They report freshness at session start and
  at stop, recompile the registry after a spec edit, check staleness after a
  hashed-input edit, and refuse a `gh pr create` whose tree does not pass and
  a push that would update the default branch. A machine or cloud session
  without `home apply` has no local gate, only CI.
- **B-6 (one spec per session).** A session implements one spec start to
  finish and stops. Territory that cannot fit one session is a signal to
  split the spec, not to run longer.
- **B-7 (decisions).** A choice the spec is silent on is recorded as a
  dated `D-n` entry in that spec's `## 7. Resolved decisions`, with a copy
  in `data/orchestrator/decision-dropbox/` when the session is driven.
- **B-8 (no npm).** There is no `package.json` or `tsconfig.json` at the
  repository root. This is deliberate and is the reason for D-1.

## 4. Functional requirements

- **FR-001.** `make spine` exits 0 on the specify-only tree.
- **FR-002.** `make ci` exits 0 on the specify-only tree and reports each
  cargo target as skipped rather than failing.
- **FR-003.** `scripts/spec-dag.sh` exits non-zero on a cycle and on a
  dependency that names a higher-numbered spec.
- **FR-004.** `make verify SPEC=<id>` runs every `verify:cli` line of that
  spec through `spec-spine verify` and reports the first failing command;
  `--plan` prints the commands and runs none of them.
- **FR-005 (amended 2026-12-27, D-24).** `scripts/check-authored-content.sh`,
  which CI runs, refuses a file that contains U+2014.
- **FR-006.** `make gate` writes nothing. Running it leaves
  `git status --porcelain` unchanged, on a fresh tree and on a stale one.
- **FR-007.** The CLI refuses to run below the pin: `spec-spine.toml [meta]
  required_version` states the same floor `AGENTS.md`, `README.md`, and
  `govern.yml` state.
- **FR-008.** Authored-content enforcement refuses agent attribution and any
  commit whose author or committer address is a known agent identity. The
  identity comparison is case-insensitive and applies to every commit in the
  proposed range, while display names remain unconstrained.

## 5. Acceptance criteria

- **AC-1.** `make ci` exits 0 on a clean checkout with `spec-spine` 0.29.0
  on `PATH`.
- **AC-2.** `scripts/spec-dag.sh` reports the corpus acyclic with every
  dependency lower-numbered.
- **AC-3.** `make gate` exits 0 on a clean checkout and leaves the working
  tree unchanged.
- **AC-4.** The authored-content self-test proves that agent author and
  committer addresses are each refused, a human address passes even with an
  agent-like display name, and `BASE_SHA` activates the identity scan used by
  CI.

## 6. Out of scope

The constitution and the corpus contract's normative content (000). The
orchestrator that drives sessions, which lives in `claude-observatory` and
consumes this repository as a registered target.

## 7. Resolved decisions

- **D-1 (2026-09-03, bootstrap).** No `package.json` or `tsconfig.json` at
  the repository root, even though the orchestrator's build stage probes
  for one to decide its post-session gate. A stub manifest would make a
  Rust repository lie about being a Bun project to satisfy a tool. The
  correct fix is the orchestrator's project gate contract
  (`claude-observatory` spec 041), which reads `make ci` from the registry;
  until it ships, cargo correctness reaches the pipeline through `make ci`
  inside the session and through CI in the shepherd stage.
- **D-2 (2026-09-03, bootstrap).** The harness is copied from `hqgit`'s
  generation rather than written fresh, so that a contributor moving
  between the repositories in this family finds the same protocol, the same
  skill names, and the same failure messages.
- **D-3 (2026-09-05, first CI runs).** The CI mirror of B-2 in
  `govern.yml` guards its cargo jobs with an output of the `spine` job, not
  `hashFiles` in a job-level `if`. GitHub allows `hashFiles` only inside a
  step (a job-level `if` is evaluated before any checkout), and the
  workflow fails at startup with `calling function "hashFiles" is not
  allowed here`, which reports as a run with no checks rather than as a
  failed gate; every govern run on this repository failed that way until
  this fix. The `spine` job probes for `Cargo.toml` and `deny.toml` after
  its checkout and publishes `has_cargo` and `has_deny`; the `cargo` and
  `deny` jobs gate on those. The guard's meaning is unchanged. The same
  review dropped the dependabot `npm` entry for `/web`, which D-1 already
  rules out and which failed on every scheduled run, and replaced the
  hqgit vocabulary the D-2 copy carried into the skills and agents
  (golden vectors, `ledger-guardian`, `trust-reviewer`, L0/L1, `web/`)
  with this product's memory invariants and crates. Learned from rahi's
  001 D-4 and hqgit's 001 D-3, where the identical workflow first failed.

- **D-4 (2026-09-06, pin bump).** The `spec-spine` pin moves from 0.11.0
  to 0.14.0 in every site that states it (`govern.yml`, `AGENTS.md`,
  `README.md`, `/setup`, the architect agent, AC-1). The corpus was
  verified byte-compatible first: 0.14.0's `compile --check` and `index
  check` both report fresh against shards written by 0.11.0. What the bump
  buys: `registry plan` (spec-spine 038, which `/next` reimplemented in
  Python), `--json` verdicts on the gate verbs (037), `layout.state_dir`
  (039), the `depends_on` cycle refusal (033), and the lifecycle fixes
  (041, 044, 045) this specify-first corpus lives inside. `spec-spine
  index` now prints the `W-001` warnings it always recorded; with 26 specs
  pending that is one line per not-yet-written unit (248 today) and is the
  expected state, not a defect. Follow-ons (`registry plan` in the init
  reads, `state_dir`, retiring the Python in `/next`) are their own change.

- **D-5 (2026-09-06, kit adoption).** The fifteen skills under
  `.claude/skills/` are the spec-spine kit's own (spec-spine spec 048),
  taken byte for byte, and the three standing rules are the kit's spec 047
  text. The kit moved every project fact out of the skills into
  `AGENTS.md` and the path-scoped rules, which this repository already
  held (`make spine`, `make ci`, the 0.14.0 pin, `memory-invariants`), so
  nothing was lost in the swap and a future kit update is a copy. This
  also retires the copy residue the audit found: the `build` skill's
  dangling `ledger-invariants` and `trust-invariants` references, the
  `spec` skill's domain enum copied from another corpus (the skill now
  reads `[domains] allowed` from `spec-spine.toml`), and the
  `code-review` heading mismatch. In substance: `/next` wraps
  `spec-spine registry plan` and drops the Python readiness script (the
  D-4 follow-on), `/code-review` uses `compile --check` so a review never
  writes, `/commit` carries the session-link and em-dash bans, and
  `scripts/verify-spec.sh` is the kit's copy. B-5's hooks are unchanged:
  the kit's hooks now read and never write (spec-spine spec 046), and
  porting them changes what B-5 requires of the `PreToolUse` and `Stop`
  hooks, which is an amendment for a human to file, not a mid-build edit.

- **D-6 (2026-09-09, hashed inputs).** Nine of the thirteen `[index]
  extra_hashed_inputs` patterns ended in `**`, which enumerates
  directories and contributes no bytes to any content hash. Six of the
  nine cover directories that exist and hold thirty files between them
  (`standards/`, `.github/workflows/`, `.claude/agents/`,
  `.claude/rules/`, `.claude/skills/`, `docs/design/`), so those files
  were folded into the global scalar by nothing at all: an edit to
  `standards/spec/contract.md`, or to a standing rule, staled no shard
  and passed `index check` clean. The other three (`docker/`, `deploy/`,
  `eval/`) name directories this repository has not created yet, so they
  cost nothing today and would have stayed silently dead on the day they
  arrive, which is the worse failure of the two. The bare filenames in
  the same list (`AGENTS.md`, `CLAUDE.md`, `Makefile`,
  `.claude/settings.json`) were never affected and are unchanged. Every
  glob is rewritten as `**/*`, and `scripts/**/*`, `.mcp.json` and
  `.github/dependabot.yml` are added for the claimed paths that no
  pattern covered at all. `[index.slices]` carried the same defect and is
  fixed with it: `governance` held five dead globs, and `deployment` and
  `evaluation` held `deploy/**` and `eval/**`. Correcting them moves every
  index shard hash even though `deploy/` and `eval/` do not exist and the
  matched file set stays empty, but not because slice patterns are hashed:
  they are not. `spec-spine.toml` is itself a hashed input, folded whole
  into the global scalar every index shard carries, so any edit to that
  file restales every shard, a comment or a whitespace change included.
  Verified at 0.14.0 by appending only a comment, which exits `index
  check` 2. Both tables were almost certainly copied from spec-spine's
  own spec 012 example, which still teaches the dead form. Measured with
  the pinned 0.14.0 binary, which is
  what CI recomputes against: before the change, appending a line to
  `standards/spec/contract.md` left `index check` at exit 0; after it, the
  same edit exits 2. Regenerating rewrites all 30 index shards, which is
  the one-time cost of the patterns finally covering bytes and the
  evidence the hole was real rather than cosmetic. The `spec-spine` pin is
  untouched here, and B-2 is unaffected: `make ci` and CI still run the
  same targets. No spec text names the hashed-input patterns, so this is a
  choice the corpus was silent on and B-7's dated decision entry is the
  right instrument.

- **D-7 (2026-09-09, pin bump and the coverage amendment).** The
  `spec-spine` pin moves from 0.14.0 to 0.17.0 in every site that states
  it (`govern.yml`, `AGENTS.md`, `README.md`, the architect agent). As in
  D-4 the corpus was verified byte-compatible first: 0.17.0's `compile
  --check` and `index check` both report fresh against the shards on
  `main`, and no registry shard other than 000's and this spec's own
  changes here. The `L-008` warnings 0.17.0 reported were the dead globs
  D-6 already fixed, so `lint --fail-on-warn` is clean under the new pin
  without further change.

  One gate step could not be: `index coverage --fail-on-untraced` refuses
  an empty coverage universe (spec-spine 059) rather than passing it
  vacuously, and this corpus has no packages, so under 0.17.0 the step
  could only refuse. The flag was named in the bootstrap spec's section 9
  and in `standards/spec/contract.md`, neither of which is silent, so a
  decision entry could not remove it. The maintainer amended both on
  2026-09-09: coverage runs as a report until the first package carries
  source files, and as a refusal from then on, under the same `Cargo.toml`
  guard the cargo gates already use. `Makefile` and `govern.yml` apply the
  guard; the bare `index coverage` line stays in both so the empty universe
  is reported on every run rather than skipped. The flag comes back on its
  own the day spec 010 lands a workspace. B-2 is unchanged: `make ci` is
  still the definition of what CI validates, and every target is still
  guarded so the composite is green on a specify-only tree, which is
  exactly the property the unguarded flag had broken.

  What the bump buys: `verify` running a spec's declared acceptance (049),
  `index diagnostics` for unresolved units (050), `couple` naming the
  `extends` crossing that cleared a change (052), the `L-008` lint that
  found D-6's dead globs (057), `registry plan` answering blocked as well
  as ready (060), `[meta] required_version` so the CLI can check its own
  floor (062), and a malformed spec id refused rather than panicking (070).
  Setting `required_version` is the obvious follow-on and is its own
  change.

- **D-8 (2026-09-09, kit v18 and the amendment it forced).** The
  `spec-spine` kit moves to v18 and the pin to 0.18.0 in every site that
  states it (`govern.yml`, `AGENTS.md`, `README.md`, the architect agent,
  AC-1), plus `spec-spine.toml [meta] required_version = ">=0.18.0"`, which
  is D-7's named follow-on and is load-bearing now rather than cosmetic: the
  kit's PR gate calls `spec-spine check`, and on a binary below 0.18.0 that
  verb does not exist, so the gate refuses every `gh pr create` and names the
  binary that could not answer. Stating the floor in the config makes the CLI
  say so itself, before any verb runs.

  As in D-4 and D-7 the corpus was verified byte-compatible first, and this
  time the answer is more precise than "fresh". 0.18.0 moves the registry
  shard envelope from `specVersion` 1.1.0 to 1.2.0, so all 29 registry shards
  are rewritten; every `shardHash` in them is unchanged, and no codebase-index
  shard moves from the compile at all. The corpus content the ledger commits
  to is identical, and only the schema stamp on it moved. `lint
  --fail-on-warn` and `compile --check --fail-on-warn` are both clean under
  the new pin without further change.

  What the bump buys, and what forced the amendment. The kit is no longer the
  fifteen skills D-5 adopted: spec-spine's spec 081 cut it to ten, retiring
  `cleanup`, `implement-plan`, `refactor-claude-md`, `research` and
  `validate-and-fix`, none of which the loop ever called, and renaming
  `/init` to `/prime` so the verb the loop starts with is not the verb every
  other tool spells `init`. `scripts/verify-spec.sh` is deleted: spec-spine
  0.15.0 absorbed it into `spec-spine verify`, and a harness carrying a second
  implementation of one protocol is exactly the drift this repository refuses
  elsewhere. `spec-spine check` (spec 075) replaces the `compile --check` plus
  `index check` pair with one verb answering for both committed trees, and it
  keeps the never-writes contract both primitives had. The hooks are rewritten
  to act on the repository the command targets rather than the session's
  project, to resolve the binary and the default branch instead of assuming
  them (specs 051, 072), and to stop regenerating the index at session stop:
  a session that has ended cannot commit what it wrote, so the write left
  `.derived/` dirty and the next run refused to start on it. A fourth rule,
  `derived-artifacts-are-compiler-output`, arrives scoped to `.derived/**` as
  the worked example of the pattern; `governed-artifact-reads` stays
  unconditional, because the mistake it prevents has the shape of *not*
  touching that path.

  This is an amendment, not a decision entry, and the distinction matters.
  B-1, B-2, B-3, B-5, FR-004, AC-1, the `establishes` list and the summary all
  stated things that v18 changes, so none of them was silent and B-7's
  instrument could not reach them. D-5 anticipated exactly this and said so:
  porting the hooks "changes what B-5 requires, which is an amendment for a
  human to file, not a mid-build edit". The maintainer directed the v18
  adoption and approved the amendment on 2026-09-09; the agent authored the
  text and this entry records that authority rather than assuming it. Three
  clauses are additions rather than rewrites and would have been legitimate
  either way: FR-006 and AC-3 assert the read-only property `make gate` now
  has, and FR-007 asserts the version floor.

  Two pieces of the kit are deliberately not taken verbatim. The kit's own
  `Makefile` and `govern.yml` run `check --fail-on-unresolved` and an
  unguarded `index coverage --fail-on-untraced`; on this corpus both can only
  refuse. The first because a repository specified before it is built carries
  an unresolved unit for every pending spec, which is the state spec-spine 050
  made opt-in for precisely this case, and the second because spec-spine 059
  refuses an empty coverage universe, which is the refusal D-7 already
  guarded on `Cargo.toml`. So the kit's gate semantics are folded into this
  repository's targets rather than replacing them: `gate` and `refresh` are
  the kit's names and the kit's split, `spine`, `ci`, `attest`, `deny` and
  `spec-dag` stay, and `--fail-on-warn` is adopted on `check` because it is
  clean here today. Both flags come back on their own terms: coverage the day
  spec 010 lands a workspace, unresolved the day the corpus builds what it
  claims.

  `standards/spec/contract.md` is this spec's, and its "Determinism" and
  "The gate chain" sections both described the old chain, so both are updated
  with it. The bootstrap spec's section 9 describes the same chain and is not
  this spec's to edit: it read `index check`, `compile --check`, and a `make
  spine` that wrote before it judged. The coupling gate cannot catch that,
  because it checks path ownership and not prose, so it was surfaced rather
  than resolved in passing. The maintainer amended section 9 on 2026-09-09,
  the same instrument and the same day as D-7's coverage amendment, and it is
  marked inline there as that one is. The gate chain is not among spec 000's
  `unamendable` clauses; the five that are were untouched.

  The merge driver (`.githooks/`, and the stanza binding it to the shard
  globs in `.gitattributes`) is installed although the kit's own README says
  most adopters do not need it, this repository included: sharding already
  makes two pull requests touching different specs write disjoint files, and
  the loop is one spec per pull request. It is opt-in per clone and inert
  until `./.githooks/enable-merge-driver.sh` runs, it never substitutes for
  the staleness gate that proves a merge is what the corpus compiles to, and
  it is claimed here so the ownership ratchet holds it. `.gitattributes` joins
  `establishes` and the hashed inputs with it.

- **D-9 (2026-09-12, the licence sentence and the README's owner).** The
  README said the chassis and every other product in this family are
  Apache-2.0, so a crate could cross the family without a licence review.
  That is false: at the time of this entry rahi, spec-spine, statecraft-cli,
  and statecrafting declare Apache-2.0 in their `LICENSE` files, while
  Statecraft and hqgit declare AGPL-3.0. The sentence now says so and
  requires a licence review for code crossing that boundary. The maintainer
  directed the correction on 2026-09-12 (revision-4 AI-08) and asked for it
  to travel with the README's owning spec. `spec-spine index owner
  README.md` answered that no spec owned it, although this spec has edited
  it at every pin bump (D-7, D-8). So `README.md` joins `establishes` and
  the hashed inputs here, the same instrument D-8 used for `.gitattributes`,
  and a later README edit is coupled to this record rather than to nothing.
  The claim is the smallest reading of the decision; if the maintainer
  prefers a different owner, moving one `establishes` line is the whole
  change.

- **D-10 (2026-09-17, pin bump to 0.20.0).** The `spec-spine` pin moves from
  0.18.0 to 0.20.0 in every site that states it (`govern.yml`, `AGENTS.md`,
  `README.md`, the architect agent, AC-1) and in `spec-spine.toml [meta]
  required_version`, which becomes `>=0.20.0`. Unlike D-4, D-7 and D-8 this
  bump is not optional for an adopter that has already installed the new
  binary: 0.20.0 and 0.18.0 do not agree on the committed tree, so whichever
  one a session runs, the other calls that tree stale. A repository cannot
  sit between them.

  What moved, measured on an otherwise clean checkout. Every one of the 30
  registry shards is rewritten, and the only line that changes in any of them
  is `specVersion`, 1.2.0 to 1.3.0; every `shardHash` in them is byte
  identical, so the corpus content the ledger commits to did not move. Every
  one of the 31 codebase-index shards is rewritten, and the only line that
  changes in any of them is `shardHash`; `schemaVersion` stays 1.1.0 and no
  other byte moves, so the hashes are recomputed over content that is
  identical. `check --fail-on-warn`, `lint --fail-on-warn` and `couple` are
  clean under the new pin with no further change.

  What forced work beyond the pin. spec-spine's spec 093 wraps four read
  documents in an object carrying its own `schemaVersion`, and one of them,
  `registry list --json`, is the single read `scripts/spec-dag.sh` makes: the
  script parsed the old bare array and died with a `TypeError` on the new
  envelope, which is AC-2 failing outright. It now accepts either shape, so
  the check does not depend on which side of the bump the binary is, and a
  third shape it does not recognise exits `3`, the read that was not
  performed, rather than `1`: the traceback this bump produced was reported
  as a DAG violation, which is the one thing the script had certainly not
  found. Two
  documented facts also move: spec 101 makes a blocking unresolved claim exit
  `1` rather than `2`, which `AGENTS.md`'s freshness table and `CLAUDE.md`'s
  exit-code paragraph now state, and `2` still means staleness and nothing
  else. This corpus calls `check` without `--fail-on-unresolved` (step 6),
  so no pending spec's unresolved units become a refusal.

  What this entry does not do. The release also asks adopters to re-copy
  `.claude/settings.json` from the kit, because the hook fixes of spec-spine
  specs 090, 099 and 104 live in the file rather than behind the version pin;
  until that copy lands, the two session hooks still infer a freshness answer
  from an exit code instead of reading the verdict. That file carries this
  repository's own edits, so reconciling it against the kit is its own change
  with its own review, not a side effect of a pin bump. Nothing else in the
  release reaches this corpus: `index diagnostics --json` and `registry plan
  --next --json` have no consumer here, the new `W-003` near-miss lint
  reports nothing (`lint --fail-on-warn` is clean), and spec 092's judging of
  mode-only and binary changes at the coupling gate changes no verdict on
  this tree.
- **D-11 (2026-09-24, owner decision, pin bump to 0.25.0).** The family
  aligns on `spec-spine` 0.25.0 (050 D-8, and the owner's work order of
  2026-09-24). The pin moves from 0.20.0 to 0.25.0 in every site D-10 names
  (`govern.yml`, `AGENTS.md`, `README.md`, the architect agent, AC-1) and
  `spec-spine.toml [meta] required_version` becomes `>=0.25.0`. As with
  D-10 the two binaries do not agree on the committed tree, so the bump is
  one change.

  What moved, measured on an otherwise clean checkout. Every registry shard
  is rewritten: `specVersion` moves from 1.3.0 to 1.8.0 and each shard gains
  a `sectionDigests` map (one digest per section heading); every existing
  `shardHash` is unchanged. Every codebase-index shard is rewritten and only
  its `shardHash` changes. `check --fail-on-warn`, `lint --fail-on-warn`,
  `couple`, `index coverage --fail-on-untraced`, `attest --with-coupling`
  and `scripts/spec-dag.sh` are clean under the new pin with no further
  change.

  What this entry does not do. It does not move any spec's section 9
  obligations into frontmatter; 0.25.0 accepts the `obligations` key, and
  lifting them is its own change (050 D-8). It does not re-copy
  `.claude/settings.json` from the kit, for the reason D-10 gives.
- **D-12 (2026-09-25, owner decision, exact pin at 0.26.0).** The
  Statecraft CI profile the family is adopting (`github-actions-rust`)
  requires an exact pin, and the owner's work order of 2026-09-25 moves it
  to the latest published release, 0.26.0. `spec-spine.toml [meta]
  required_version` becomes `=0.26.0` (a range no longer), and every site
  D-11 names moves to 0.26.0. The committed tree moves only in the
  codebase-index shards, whose `shardHash` is rewritten; registry shards
  change only where this entry and AC-1 changed 001's text.
  `.tooling/` (the worktree-local pinned binaries the profile installs) is
  gitignored.

- **D-13 (2026-09-26, owner decision, Statecraft CI profile revision 7).**
  The repository adopts the `github-actions-rust` profile rendered from
  statecraft-cli commit `9bb61881ef3ec12b08f00f090bab45d8b3ee81e6`, whose
  setup record is revision 7. The profile enforces coverage, authored-content
  checks over files and pull request text, per-commit gates, signed commits,
  and `@bartekus` code ownership. Corpus attestation, cargo-deny, and the spec
  DAG remain required through reusable workflows declared in
  `ci.extra_required_jobs`; no crate declares feature flags, so there is no
  all-features job. The existing `govern.yml` remains unchanged because this
  completed spec owns it and its current check names protect the transition;
  the owner changes branch protection to `ci-gate` when merging the setup pull
  request. The renderer's generated `specs/000-bootstrap/spec.md` is excluded:
  it collides with this corpus's `000-aicortex-bootstrap`, and the owner work
  order explicitly forbids committing it. The generated profile, policy,
  scripts, authored-content check, reusable workflows, and ownership file join
  this spec's authority so later changes are mechanically coupled here. The
  profile state, `CODEOWNERS`, and `.gitignore` also join the governance slice
  configuration and setup policy also join the governance slice and hashed
  inputs, so changing any of them makes the committed index stale instead of
  leaving an unwitnessed governance edit. Ignored `.statecraft/state/`
  remains ungoverned runtime state and is deliberately excluded.

- **D-14 (2026-09-30, owner decision, agent identity enforcement).** A signed
  commit proves possession of a signing key, not human authorship. Earlier
  pull requests demonstrated that commits carrying Claude author and
  committer addresses could satisfy the signature gate and enter history.
  The affected mainline was subsequently rewritten to tree-identical commits
  under the owner's identity, but prevention still required a separate rule.

  `.claude/settings.json` now disables generated commit attribution, pull
  request attribution, and session URLs at the client source. The repository
  checker remains the hard boundary: when `BASE_SHA` names a commit, its
  ordinary tree mode also checks every author and committer address in
  `BASE_SHA..HEAD`; `--identity` exposes the same check directly. The refused
  address set is matched case-insensitively, while display names are ignored.
  Offline self-tests cover author refusal, committer refusal, the automatic
  CI path, the all-zero push sentinel, invalid bases, and a human whose
  display name is Claude. The Statecraft profile already passes `BASE_SHA`,
  so no generated workflow needs a hand edit for this enforcement to run.

- **D-15 (2026-10-04, owner decision, grouped cargo updates).** Every
  Dependabot cargo pull request has failed `spec-spine check`: ten specs
  extend sections of the root `Cargo.toml`, and spec-spine folds the raw
  bytes of a section's backing file into each such shard, so a workspace
  version bump stales those shards and the bot cannot re-index. Claiming the
  file whole and hashing it through `extra_hashed_inputs` does not help at
  the pinned 0.28.0, which projects only workflow files there and records
  the manifest's raw digest in `inputs.json`. Until spec-spine projects the
  manifest on that path as it does for workflows (its 060 3.1), the cargo
  entry groups every crate outside `rahi-*` into one weekly pull request, as
  spec-spine's own configuration does, so the manual re-index is paid once
  per week rather than once per crate. The `rahi` group stays separate,
  because a chassis bump carries spec work (046).

- **D-16 (2026-10-04, implementation, correcting D-15).** D-15 says a
  grouped cargo pull request needs one added `spec-spine index` commit. It
  cannot pass that way: the governance gate runs `spec-spine check` at each
  commit's own tree in the change, and the bot's bump commit is stale on its
  own. The pull request is instead rebuilt on current main as one signed
  commit carrying the manifest change, the lockfile change cargo derives
  from main's lockfile, and the regenerated index, then force-pushed (#25 was
  merged this way). Copying the bot's lockfile wholesale is wrong when main's
  has moved since, because it can roll back unrelated crates.

- **D-17 (2026-10-05, owner decision, manifest input projection).** The pin
  moves to spec-spine 0.29.0, whose spec 192 folds a hashed `Cargo.toml` as
  its cargo input projection: a dependency's version string is replaced by a
  placeholder and every other field is kept. The ten section extensions of
  the root `Cargo.toml` therefore become file extensions of the same unit,
  and `Cargo.toml` is listed in `extra_hashed_inputs`. A version-only bump
  then leaves every shard and `inputs.json` fresh, and the coupling gate's
  dependency-only waiver accepts it, so a Dependabot cargo pull request
  passes without the rebuild D-16 describes. An added dependency, a feature
  change, or a `git` or `path` source still stales the index. D-15's weekly
  grouping stays, to bound review volume.

- **D-18 (2026-10-30, owner decision, exact pin at 0.31.0).** The pin moves
  from 0.29.0 to spec-spine 0.31.0, together with the Statecraft profile move
  to revision 21 that spec 060 authorizes: revision 21's producer links
  spec-spine-core 0.31.0 and refuses any other pin, so 0.32.0 waits for a
  statecraft-cli release that links 0.32. `spec-spine.toml [meta]
  required_version` becomes `=0.31.0`, and `AGENTS.md`, `README.md`, the
  architect agent and the profile's recorded engine pin move with it. Every
  registry and codebase-index shard is regenerated with 0.31.0; the only
  change is each shard's schema version, and no corpus edit was needed for
  `check` or `lint` to pass at `--fail-on-warn`. A branch cut before this
  entry regenerates its shards with 0.31.0 when it next merges main.

- **D-19 (2026-10-30, owner decision, exact pin at 0.32.0).** The pin moves
  from 0.31.0 to spec-spine 0.32.0, ahead of the Statecraft profile move to
  revision 22 that spec 061 authorizes: revision 22's producer links
  spec-spine-core 0.32.0 and refuses any other pin, and revision 22's policy
  guard keeps a pin move in a pull request of its own, so the pin lands first
  and the profile follows. `spec-spine.toml [meta]
  required_version` becomes `=0.32.0`, and `AGENTS.md`, `README.md`, the
  architect agent move with it, and the profile's recorded engine pin moves
  with the revision 22 re-render. Every registry shard is regenerated with
  0.32.0: each gains `declaresAcceptance`
  and the registry schema moves from 1.10.0 to 1.11.0, and `check` and `lint`
  pass at `--fail-on-warn` with no corpus edit. A branch cut before this entry
  regenerates its shards with 0.32.0 when it next merges main.

- **D-20 (2026-10-31, owner decision, the derived directory).** The committed
  derived directory moves from `.derived/` to `.statecraft/derived/`, as spec
  062 authorizes, so revision 22's policy guard treats the shards as
  generated and a pin move can regenerate them in its own pull request. The
  move lands in three pull requests (spec 062 section 3): tooling that reads
  either location, then `spec-spine.toml` with the regenerated shards alone
  under an owner-approved coupling waiver, then the removal of `.derived/`
  and the documents that name it. A branch cut before the configuration pull
  request regenerates its shards under `.statecraft/derived/` when it next
  merges main.
- **D-21 (2026-11-26, configuration, the 022 hashed inputs).**
  `spec-spine.toml` lists `clients/matrix.toml`, `clients/README.md` and
  `clients/capture-core.mjs` as extra hashed inputs, for spec 022: a matrix
  row or a hook filter rule changes what every client is told, so an edit
  is a governance change (022 D-9), and lint L-008 refuses an unhashed
  governed file. The configuration lands on its own, ahead of the files,
  under policy isolation (spec 044 section 3.3). No requirement changes.
- **D-22 (2026-11-26, the repository's review guide).** `REVIEW.md` is
  the repository guide the profile's reviewer contract reads beside
  `.statecraft/REVIEW.md`. It states what the gate already enforces over
  the whole tree and the review cannot see in hunks (derived shards, which
  the review diff excludes; ownership claims in untouched front matter;
  the policy-isolation split), and names the highest-risk surfaces. It adds
  no rule and changes no gate.

- **D-23 (2026-11-30, the cargo-deny action pin).** Both workflow sites pin
  `EmbarkStudios/cargo-deny-action` back to 2.1.1
  (`3c6349835b2b7b196a839186cb8b78e02f7b5f25`). The dependabot bump to 2.1.3
  (#135) fails before checking anything: its container does not install the
  toolchain `rust-toolchain.toml` pins (`override toolchain
  '1.96.0-x86_64-unknown-linux-musl' is not installed`). A later release
  that installs the pinned toolchain may replace it. The pin lands in its
  own pull request, after the supply-chain policy change it accompanied
  (#166: the RUSTSEC-2026-0620 ignore for curve25519-dalek 4.1.3 and the
  5.1.0 lock, recorded in 010 D-17), because the policy-isolation guard
  (044 section 3.3) keeps `deny.toml` and `Cargo.lock` apart from workflow
  changes. It changes no gate.

- **D-24 (2026-12-27, owner decision, Statecraft's own hooks).** The owner
  decided that Statecraft's own hooks replace the ones this repository
  carried, which were a copy of the spec-spine kit's. spec-spine removed the
  kit in its release 0.23.0, so the copy received no fixes: it selected the engine without
  reading the pin, and it read the engine's exit codes by a table that
  changed in 0.26.0. `.claude/settings.json` loses its `hooks`; permissions
  and attribution stay. B-5 and the summary are amended to match.

  The owner accepted the consequence: a machine or cloud session without
  `home apply` has no local gate, only CI. CI judges the same tree and
  is unchanged.

  FR-005 named an em-dash hook that `.claude/settings.json` did not contain.
  It now names the check that does refuse the character. `make tools` runs
  `scripts/statecraft/install-spec-spine.sh`, which the profile already renders
  and `govern.yml` already runs, to install the pinned engine into `.bin/`,
  because the pull-request hook refuses
  when no engine matches the pin. `AGENTS.md`, `CLAUDE.md` and the `/setup`
  skill no longer point at hooks in this repository, and `AGENTS.md` no longer
  calls the skills a byte-for-byte copy of a kit that is gone.

- **D-25 (2026-12-27, build, one engine for the whole gate).** `make gate` and
  `make spec-dag` give `scripts/spec-dag.sh` the engine that the Makefile
  resolved, the pinned one in `.bin/` where it is installed. The script asked for
  `spec-spine` on `PATH`, which can be another version, and the pin then refuses
  it. Run on its own, the script still takes the one on `PATH`, as CI does. No
  requirement changes.

## Verification

```verify:cli
make gate
make spine
scripts/spec-dag.sh
scripts/check-authored-content.sh --self-test
```

## Profile upgrade record (2026-10-02)

The Statecraft github-actions-rust profile moves to revision 13 before the
spec-spine pin moves to 0.28.0. This bridge keeps the exact 0.26.0 pin while
CI adopts the regular-file commit walk and repository-local `.bin` installer.
Existing required reusable jobs remain declared in the profile parameters.
Local installation derives the version from `spec-spine.toml`.

## Engine upgrade record (2026-10-02)

After the revision 13 bridge, the repository exact pin moves to spec-spine
0.28.0. The registry and index are regenerated with the pinned engine,
including the committed codebase-index input manifest. The CI profile and
required reusable jobs remain revision 13.

## Revision 14 implementation record (2026-10-02)

The scoped migration approved in spec 054 regenerates this spec's managed
authority files with the qualified revision 14 producer. The exact engine
pin remains 0.28.0; ordinary Rust code, corpus attestation, supply chain and
spec DAG checks retain their existing acceptance. Spec 054 records the
concrete producer, renderer and reviewed plan identities. The bridge and
engine upgrade records above remain the history of revision 13 adoption.

## Revision 21 implementation record (2026-10-30)

The scoped migration approved in spec 060 regenerates this spec's managed
authority files with the revision 21 producer and moves the exact engine pin
to 0.31.0 (D-18). Ordinary Rust code, corpus attestation, supply chain and
spec DAG checks retain their existing acceptance, and the derived directory
stays at `.derived/`. Spec 060 records the concrete renderer, producer and
reviewed plan identities. The revision 14 record above remains the history of
that adoption.

## Revision 22 implementation record (2026-10-30)

The scoped migration approved in spec 061 regenerates this spec's managed
authority files with the revision 22 producer, over the exact engine pin
0.32.0 that D-19 moved first. Revision 22 renders its own required
`supply-chain` job, so the project's extra job of that name is retired from
the setup parameters and the profile's job carries the supply chain check;
ordinary Rust code, corpus attestation and spec DAG keep their acceptance,
and the derived directory stays at `.derived/`. Spec 061 records the
renderer, producer and reviewed plan identities.

## Derived directory move record (2026-10-31)

The move D-20 records, authorized by spec 062, landed in four pull requests:
the tooling that read either location (#105), the secret-scan allowlist
`.gitleaks.toml` (#108, spec 062 D-2), `spec-spine.toml` pointing
`derived_dir` at `.statecraft/derived` with the regenerated shards under the
owner-approved coupling waiver (#106), and the cleanup that deletes
`.derived/`, moves every live reference, and claims `.gitleaks.toml` in this
spec's `establishes`. The dated entries above that name `.derived/` record
what was true when they were written.

## Revision 28 implementation record (2026-11-08)

The scoped migration approved in spec 063 regenerates this spec's managed
authority files with the revision 28 producer in one pull request. The exact
engine pin stays 0.32.0, which revision 28's producer still links, and the
profile newly renders `.statecraft/REVIEW.md` inside the `.statecraft/` claim
above. Ordinary Rust code, corpus attestation and spec DAG keep their
acceptance. Spec 063 records the renderer, producer and reviewed plan
identities.

## Revision 29 implementation record (2026-11-26)

The scoped migration approved in spec 064 regenerates this spec's managed
authority files with the revision 29 producer in one pull request. The exact
engine pin stays 0.32.0, which revision 29's producer still links. The
policy-isolation guard newly ignores a new workspace crate that adds no
registry or git package. Ordinary Rust code, corpus attestation and spec DAG
keep their acceptance. Spec 064 records the renderer, producer and reviewed
plan identities, and the two workflow pins kept newer than the render (D-1).

## Revision 49 implementation record (2026-12-25)

The scoped migration of spec 073 regenerates this spec's managed authority
files with statecraft-cli 0.3.0 in one pull request. The exact engine pin
stays 0.32.0. Ordinary Rust code, corpus attestation and spec DAG keep their
acceptance. Spec 073 records the renderer and reviewed plan identities.

## spec-spine 0.33.0 ahead of profile revision 51 (2026-12-26)

The exact engine pin moves from 0.32.0 to 0.33.0, as D-19 moved it for revision
22. Run here before this change, `env upgrade` of the released statecraft-cli
0.4.0 withheld every file of profile revision 51 and answered:

```text
unmet prerequisite(s): an exact spec-spine pin: required_version = "=0.32.0",
which does not admit the linked producer 0.33.0
```

The policy-isolation guard refuses `spec-spine.toml` beside any path other than
its owning spec and the generated records, so the pin lands first and the
profile follows in its own pull request with its own spec. `AGENTS.md`,
`README.md` and the architect agent, which name the version, move with the
profile. `govern.yml` names none: it runs `install-spec-spine.sh`, which reads
the pin. Every shard is regenerated with 0.33.0, and `check` and `lint` pass
with no corpus edit. A branch cut before this entry regenerates its shards when
it next merges main. The comment beside `auto_waive_dependency_only` in
`spec-spine.toml` records the one rule that 0.33.0 widens.

## Revision 51 implementation record (2026-12-26)

The scoped migration of spec 075 regenerates this spec's managed authority
files with statecraft-cli 0.4.0, over the 0.33.0 pin that landed first.
Ordinary Rust code, corpus attestation and spec DAG keep their acceptance.
Spec 075 records the renderer and reviewed plan identities.

## spec-spine 0.34.0 for a published advisory (2026-12-31)

The exact engine pin moves from 0.33.0 to 0.34.0, which fixes the published
advisory GHSA-jhh5-24cv-42xh. `couple` now compares the section that an edit
falls in.

The pin moves alone, as 0.33.0 did, for the same guard. `AGENTS.md`, `README.md`,
the architect agent and `.statecraft/environment.json` name 0.33.0 until profile
revision 54, whose statecraft-cli 0.6.1 links 0.34.0, is adopted in its own pull
request. The shards are regenerated with 0.34.0: only those that this change's own
edits touch differ, and `check` and `lint` pass with no corpus edit.

## Revision 55 implementation record (2027-01-01)

The scoped migration of spec 077 regenerates this spec's managed authority
files with statecraft-cli 0.7.2, over the 0.34.0 pin that landed first. The
steps of `govern.yml`, `spec-dag.yml` and `corpus-attestation.yml` that install
spec-spine get `GH_TOKEN`, which the installer now needs, as does the one of
`eval.yml`, which spec 040 owns. Ordinary Rust code,
corpus attestation and spec DAG keep their acceptance. Spec 077 records the
renderer and reviewed plan identities.
