# Session handoff

Written 2026-12-14 by the orchestration session of that day, which worked
the previous handoff's first tasks. Each session replaces this file. It
records state and next steps; the specs remain the authority, and `/prime`
and `spec-spine registry plan` re-derive anything stated here. Re-check
every claim below against the repository before acting on it.

## Landed 2026-12-14

- **The five ratified PRs:** #197 (040 takes 018 AC-2 and 025 AC-4), #199
  (018 drops AC-2), #201 (025 drops AC-4), #200 (draft spec 067), and #194
  (031 mail import moves to 067). #194 was ejected as UNMERGEABLE on a
  derived-shard conflict; merging `origin/main` and regenerating with
  `make refresh` fixed it, and the exception re-run was approved under the
  owner's merge-plus-shards rule.
- **#206, #207:** 018 and 025 are `implementation: complete`. Both
  `spec-spine verify` runs passed (018: 41 tests; 025: 14, 17, 13). The AI
  review flagged the D-11 ratification as unverifiable; citing the
  ratifying merge commits (`1793261`, `e66b136`) cleared it on #207 but not
  on #206, which merged on a new owner-approved exception.
- **#208:** 031 D-13. A claude.ai export (`chat_messages`, and `content`
  text blocks when `text` is empty) was refused whole; the `flat` parser now
  reads it. Fixture `testdata/exports/claude.json`, checked against the
  documented shape only, as no real Claude export was available.
- **#209:** draft spec 068, the operator gate override (below).

## Open decisions for the owner

1. **Approve or amend draft 068** (`068-operator-gate-override`). It gives
   013 B-5 its route and 023 D-4 its `GateOverride` producer: a person with
   `memory.admin` on the scope resubmits the refused candidate naming the
   refusal Decision, and the content must reproduce that Decision's keyed
   digest. Points to check: D-2 (a scope owner's `memory.admin`, not 043's
   operator role) and D-3 (no `depends_on` 023, which would deadlock).
   The approving change MUST restore the six `extends` edges in its
   `# RESTORE ON APPROVAL` block verbatim. After 068 lands, 023's status
   records the producer as met there (a 023 change, the owner's call).
2. **rahi 052 D-3:** rahi #244 sets the EdDSA wait to end 2026-12-28.
3. **031 AC-2:** a real export of at least 1000 conversations; ChatGPT and
   Claude shapes both parse now.

## What each in-progress spec still needs

- **031:** AC-2 only (above).
- **021 AC-2, and with it 022 AC-2, 026 and 056:** rahi 052 built and
  released (approved, in progress; parts #233, #238, #239 merged), the D-3
  ruling, then one human browser sign-in with a real MCP client.
- **023:** the gate and graph opening items themselves, a `GateOverride`
  producer (068), a real rauthy person token, and 022.
- **Build order:** 032 to 035 wait on 031; 040 on 035; 041 on 040; 065 on
  041; 067 on 031, 065 and rahi 059 (still draft); 068 on its approval.

## State of main

- **Chassis:** rahi `=0.10.2`, all nine crates. **Schema:** version 18.
- **Ready set:** 021 and 031, both externally blocked. Nothing is buildable
  by an agent until one of the decisions above moves.
- **Worktrees:** this session removed every worktree whose PR merged.
  Older ones remain, not inspected here: `017-entities-and-typed-edges`
  (#126 closed), `020-complete` (#125 closed), `021-mcp-server` (#127
  closed), and `030-adapters` (no PR); check for unmerged work before
  removing any. `chore/055-profile-20` (`profile-20`) is excluded: never
  delete it. Remove `handoff-2026-12-14` once this file merges.
  Branch `067-mail-import` (closed #196) is kept.

## 067 and 068 are drafts on main: the restore rule

A draft owner freezes its paths for every other PR
(`scripts/statecraft/gate.sh` `ratified()`; `extends` counts as
ownership), so both drafts keep their `extends` edges in a
`# RESTORE ON APPROVAL` comment block. The change that flips either to
`approved` MUST restore its block verbatim as live entries. 067 must also
settle its D-1 (rahi 059 released and pinned), D-2 (`async-imap` and
`mail-parser` in their own dependency PR) and D-3. The restore is not
machine-enforced (statecraft-cli spec 158 is the durable fix).

## How to work

- Claude orchestrates; Codex implements through `codex-task`, one worktree
  per spec under `~/.statecraft/worktrees/aicortex/`, created with
  `git -C ~/DevWork/aicortex worktree add <literal path> -b <branch>
  origin/main`. One-function fixes stay with Claude (the codex skill's Fit
  rule). Briefs forbid `specs/`, `.statecraft/` and dependency files; the
  orchestrator adds claims and dated decisions.
- `export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$HOME/.local/bin:$PATH"`
  first; interactive cargo runs use `lane1 cargo ...` inside a worktree.
- Commit before running `make gate`: `couple` compares `origin/main` to
  `HEAD`, so a spec edit still in the working tree reads as drift (exit 2).
- A conflict on a derived shard is resolved by `make refresh`, never by
  hand. Stop on any other `UU` path.
- `gh pr merge N` arms auto-merge, but a PR whose advisory
  `statecraft-ai-review` check failed may not enter the queue on its own
  after an exception: enqueue it with the `enqueuePullRequest` GraphQL
  mutation.
- An AI-review failure on a spec PR needs a review exception, which only
  the owner approves; the merge-plus-shards rule covers re-runs of a PR the
  owner already approved. The review is sometimes wrong (068's wave claim,
  #206's repeat of a finding #207 dropped) and sometimes right; fix real
  findings before asking.
- Never return an owning spec to `draft`; it freezes code.
