# Session handoff

Written 2026-12-14 by the orchestration session that ran 2026-12-12 to
2026-12-14. Each session replaces this file. It records state and next
steps; the specs remain the authority, and `/prime` and
`spec-spine registry plan` re-derive anything stated here. Re-check every
claim below against the repository before acting on it.

## The owner's ratifications (2026-12-14)

The owner approved the `statecraft-review-exception` deployment on all five
parked PRs and authorized merging them, as agreed in the supervisor's
decision table:

| PR | Change | State at handoff |
|---|---|---|
| #194 | 031: mail import moves out to spec 067 (065 D-7) | approved, auto-merge armed, **UNMERGEABLE in the merge queue** (position 5) |
| #197 | 040: takes over 018 AC-2 and 025 AC-4 (D-5) | approved, in the merge queue |
| #199 | 018: drops AC-2 (D-11) | approved, in the merge queue |
| #201 | 025: drops AC-4 (D-11) | approved, in the merge queue |
| #200 | draft spec 067, mail over IMAPS via rahi 059 `net.connect` | approved, in the merge queue, lands as a **draft** |

The ratification is done; do not ask for it again. If one of these five
PRs needs a new commit, its next run waits on the exception environment
again. The owner's approval covers that re-run only when the new commit
is a merge of `origin/main` plus regenerated shards, with no change to the
spec text; say so in the approval comment. For any content change, or any
other PR, ask the owner.

## First tasks, in order

1. **Unstick #194.** It was ejected from the queue as UNMERGEABLE while
   #197, #199, #201 and #200 ran ahead of it. Most likely the committed
   derived shards conflict with what those PRs land. Once they have merged:
   in worktree `~/.statecraft/worktrees/aicortex/031-mail-out`, run
   `git merge -S origin/main`. Stop on any `UU` path, and resolve shard
   conflicts by regenerating with `make refresh`, never by hand. Then run
   `make spine`, commit (signed), push from inside the worktree
   (`git push origin HEAD:031-mail-out`), and `gh pr merge 194`. Merging
   from the main checkout trips the push hook.
2. **Confirm all five merged** (`gh pr view N --json state`). If any of
   #197, #199 or #201 did not, the moved criteria sit in two specs; finish
   the group before anything else.
3. **Flip 018 and 025 to `implementation: complete`**, one PR each with a
   dated status entry. 018 AC-1 holds; 025 AC-1 to AC-3 hold, with the
   fixture committed in #198. Verify with `spec-spine verify <id>` before
   flipping.
4. **Re-run `spec-spine registry plan`** and work the ready set by
   `AGENTS.md` "Working the backlog".

## 067 is a draft on main: the restore rule

067's three `extends` edges (031 `sources/mod.rs`, 010 `manifest.toml` and
`cell.rs`) live in a `# RESTORE ON APPROVAL` comment block in its
frontmatter. A draft owner freezes its paths for every other PR
(`scripts/statecraft/gate.sh` `ratified()`; `extends` counts as
ownership). The change that flips 067 to `approved` MUST:

- settle D-1 (rahi 059 `net.connect`, once released and pinned), D-2
  (`async-imap` and `mail-parser`, in their own dependency PR) and D-3;
- restore the block verbatim as live `extends` entries.

The restore is not machine-enforced (accepted residual; statecraft-cli
spec 158 is the durable fix). The open AI-review finding, wave 3 against
ordinal 067, follows 065's precedent.

## What each in-progress spec still needs

- **031:** #194 merged, then AC-2: a real chat export of at least 1000
  conversations, supplied by the owner.
- **021 AC-2, and with it 022 AC-2, 026 and 056:** rahi spec 052 built and
  released (its parts were landing 2026-12-12), the owner's 052 D-3 ruling
  (rauthy signs dynamic clients' tokens EdDSA; rahi accepts RS256 only;
  recommended: wait two weeks for upstream, then fall back to rahi
  verifying EdDSA), then one human browser sign-in with a real MCP client.
  The audience is not a rauthy gap: rauthy 0.38.2 reflects an RFC 8707
  `resource` into `aud`, and 052 configures it.
- **023:** `GateOverride` has no producer, a real rauthy person token, and
  022.
- **Build order after that:** 032 to 035 wait on 031; 040 on 018, 025 and
  035; 041 on 040; 065 on 041; 067 on 031, 065 and rahi 059.

## Landed 2026-12-12

#189 (065 ratified), #190 (030 complete), #191 (023 promotion-expiry
service), #192 (024 erasure receipt through the outbox), #195 (024
complete), #198 (025 delivery fixture), #202 (014 CLI fixture under rahi
0.10.2), #203 (026 FR-007 flake: fixed clock), #193 and #204 (handoffs).

## State of main

- **Chassis:** rahi `=0.10.2`, all nine crates. **Schema:** version 18.
- **Worktrees to remove after their PRs merge:** `031-mail-out`,
  `040-absorb-acs`, `018-ac2-to-040`, `025-ac4-to-040`, `067-mail-spec`.
  `chore/055-profile-20` is excluded: never delete it. Branch
  `067-mail-import` (closed #196) is kept.

## How to work

- Claude orchestrates; Codex implements through `codex-task`, one worktree
  per spec under `~/.statecraft/worktrees/aicortex/`, created with
  `git -C ~/DevWork/aicortex worktree add <literal path> -b <branch>
  origin/main` (the hook refuses variable paths). Briefs list every file
  Codex may touch outside the spec's territory, forbid `specs/`,
  `.statecraft/` and dependency files, tell it to use plain cargo, and say
  the orchestrator adds the `establishes`/`extends` claims and the dated
  decisions.
- `export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$HOME/.local/bin:$PATH"`
  first; interactive cargo runs use `lane1 cargo ...` inside a worktree.
- Refresh the derived shards before every commit (each commit is gated on
  its own). Dependency files go in a PR of their own.
- Watch every PR in the background by head sha until it merges; ignore
  cancelled superseded runs. A run waiting on the review exception cannot
  be rerun; fix a flake on main and merge main into the branch.
- Stacked PRs are refused (`judge_base`); hand a unit over with a partial
  `supersedes` instead.
- Never return an owning spec to `draft`; it freezes code (see 067 above).
- The AI review is sometimes wrong (#191's arity claim) and sometimes right
  in ways that matter (#200's forged `From`, egress bypass). Fix the real
  findings before asking for an exception.
