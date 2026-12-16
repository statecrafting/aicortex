# Session handoff

Written 2026-12-15 by the orchestration session that started on
2026-12-14. Each session replaces this file. It records state and next
steps; the specs remain the authority, and `/prime` and
`spec-spine registry plan` re-derive anything stated here. Re-check every
claim below against the repository before acting on it.

## Landed since the last handoff

- **#210:** 068 approved by the owner, its `# RESTORE ON APPROVAL` edges
  restored verbatim.
- **#212:** 068's dependency change on its own (the governance
  policy-isolation guard refuses a `Cargo.toml` mixed with other paths):
  `aicortex-curate` gains `aicortex-gate`, and `aicortex-mcp` as a
  dev-dependency.
- **#211 (`5b44ac4`):** 068 built and `implementation: complete`.
  `POST /api/v1/gate/overrides` (`ApiScope::MemoryAdmin`, interactive
  principals only) admits a refused candidate whose normalized bytes
  reproduce the refusal's keyed digest, once, ledgered, and stages a
  `GateOverride` review item. Schema version 19 (`gate_override`, and the
  index `decision_outbox_decision_id`). Decisions D-4 to D-7 record the
  build's choices; D-4 binds the refusal lookup to the caller as owner,
  not to the request's scope, because B-8 counts a wrong own-scope as a
  mismatch. Verified locally: `spec-spine verify 068`, 11 tests in
  `--test gate_override`, the store schema test, clippy, `make gate`; CI
  green, AI review no findings on the merged head.
- **rahi #250 merged** (2026-12-14): rahi 038 D-15 accepts the dotted
  scope names (`memory.read`) the pinned rauthy accepts in a native
  client. Not yet in a published release: crates.io still has 0.10.2.

## Open decisions for the owner

1. **031 AC-2 cannot be met by the ChatGPT export alone.** The owner's
   entire ChatGPT export is at
   `~/DevWork/aicortex-data/ChatGPT/14391a587ba65ef07d6b953f299189a05f2d8298eb2d2db353a9bb86021b680d-2026-12-14-16-42-02-15702b057de440e7a64c9152f4b83679`
   (outside the repository; never commit it or quote its content). It
   holds **179 conversations**, split across `conversations-000.json`
   (100) and `conversations-001.json` (79), with an
   `export_manifest.json`, conversation summaries, and about 260 `.dat`
   attachments (171 MB in all). AC-2 asks for "a real export of at least
   1000 conversations". The owner chooses: add a Claude export to reach
   1000 (both shapes parse since #208), or amend AC-2 (a spec change the
   owner ratifies). Either way, two build questions follow:
   - The export is sharded. The `flat` parser reads one file (an array of
     conversations, or an object with `conversations`). Importing two
     files as two runs probably satisfies "imports end to end", but
     whether a sharded export is one import (reading
     `export_manifest.json`) is a B-2 question the spec does not settle.
   - Whether the importer touches `conversation_summaries.json` or the
     attachments is likewise unsettled; today it ignores them.
   The counts go in 031's Status note once the run is done.
2. **023's `GateOverride` producer is now met by 068.** Recording that in
   023's status is a change to 023, so the owner decides it.
3. **rahi release:** 021's native-client change (below) needs a rahi
   release carrying #250 (and 052). rahi's own agent publishes; 052 D-3's
   EdDSA wait ends 2026-12-28 (rahi #244). rahi #249 (052 D-7 ruling,
   D-6 verb proposal) is open in rahi.

## What each in-progress spec still needs

- **021:** branch `021-native-scopes` (`22da277`, local only, not pushed;
  its worktree was removed, the branch remains) declares
  `[[auth.native_clients]] id = "aicortex-cli"` with
  `memory.read`, `memory.write`, `memory.delete` in
  `apps/aicortex/manifest.toml`, plus 021 D-14 recording the owner's
  ruling. rahi 0.10.2 rejects the dotted names, so
  `b4_fr003_the_manifest_is_closed...` fails until the rahi pin moves.
  Then: bump the pin in its own PR, rebase this branch, push, and do one
  human browser sign-in with a real MCP client for AC-2 (which also
  unblocks 022 AC-2, 026 and 056).
- **031:** AC-2 only (decision 1).
- **023:** the gate and graph opening items, a real rauthy person token,
  and 022. Its producer is now met (decision 2).
- **Build order:** 032 to 035 wait on 031; 040 on 035; 041 on 040; 065 on
  041; 067 on 031, 065 and rahi 059 (still draft).

## State of main

- **HEAD:** `5b44ac4`. **Chassis:** rahi `=0.10.2`, all nine crates.
  **Schema:** version 19 (`EXPECTED_SCHEMA_VERSION =
  gate_override_table::VERSION`, 19 migrations).
- **Ready set:** 021 and 031, both externally blocked. One draft (067).
  No open aicortex PRs besides this one.
- **Worktrees:** `017-entities-and-typed-edges` (2 commits not on main),
  `020-complete` (5), `021-mcp-server` (2), `030-adapters` (4), all clean.
  Their specs landed through other PRs, so these are probably
  squash-merged history; compare content with main before removing any.
  `chore/055-profile-20` (`profile-20`) is excluded: never delete it.
  Remove `handoff-2026-12-15` once this file merges. Branches
  `067-mail-import` (closed #196) and `021-native-scopes` are kept.

## 067 is a draft on main: the restore rule

A draft owner freezes its paths for every other PR
(`scripts/statecraft/gate.sh` `ratified()`; `extends` counts as
ownership), so 067 keeps its `extends` edges in a
`# RESTORE ON APPROVAL` comment block. The change that flips it to
`approved` MUST restore that block verbatim as live entries, and settle
its D-1 (rahi 059 released and pinned), D-2 (`async-imap` and
`mail-parser` in their own dependency PR) and D-3. The restore is not
machine-enforced (statecraft-cli spec 158 is the durable fix).

## How to work

- Claude orchestrates; Codex implements through `codex-task`, one worktree
  per spec under `~/.statecraft/worktrees/aicortex/`, created with
  `git -C ~/DevWork/aicortex worktree add <literal path> -b <branch>
  origin/main`. One-function fixes stay with Claude (the codex skill's Fit
  rule). Briefs forbid `specs/`, `.statecraft/` and dependency files; the
  orchestrator adds claims and dated decisions. Codex stops at territory
  boundaries; grant the file (an `extends` edge) or decide the question,
  then resume.
- `export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$HOME/.local/bin:$PATH"`
  first; interactive cargo runs use `lane1 cargo ...` inside a worktree.
  Never stash while a background build runs in the same worktree.
- Commit before running `make gate`: `couple` compares `origin/main` to
  `HEAD`, so a spec edit still in the working tree reads as drift (exit 2).
- A dependency change (`Cargo.toml`, `Cargo.lock`) is its own PR; land it
  first, then merge `origin/main` into the feature branch so the files
  drop out of its diff.
- A conflict on a derived shard is resolved by `make refresh`, never by
  hand. Stop on any other `UU` path.
- A migration that adds a schema version breaks tests that pin the end of
  the migration list (`crates/aicortex-store/tests/schema.rs`,
  `apps/aicortex/tests/migrate.rs`); the schema test now locates its cut
  by version.
- A green PR may still sit outside the merge queue: enqueue it with the
  `enqueuePullRequest` GraphQL mutation. The same applies after an
  exception.
- An AI-review failure on a spec PR needs a review exception, which only
  the owner approves; the merge-plus-shards rule covers re-runs of a PR the
  owner already approved. Fix real findings before asking: both of #211's
  findings were fixed rather than excepted.
- Never return an owning spec to `draft`; it freezes code.

## First tasks for the next session

1. Re-check this file: open PRs and the queue, the rahi pin and whether a
   rahi release carries #250, schema version, ready set.
2. Ask the owner for decision 1 (031 AC-2), then run the import the answer
   calls for and record the counts.
3. When rahi publishes a release with #250: pin it in its own PR, then
   rebase and push `021-native-scopes`.
4. Mention decision 2 (023 status) if the owner has not ruled.
