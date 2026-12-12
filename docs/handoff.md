# Session handoff

Written 2026-12-12 at the end of an orchestration session that ran on
through the evening under an overnight supervisor session. Each session
replaces this file. It records state and next steps; the specs remain the
authority, and `/prime` and `spec-spine registry plan` re-derive anything
stated here.

## Owner decisions waiting (one act each)

Every PR below is green except `statecraft-ai-review`, and waits only on the
`statecraft-review-exception` environment. None is queued. Approve the
exception on the PR's waiting run, then `gh pr merge <n>`.

| PR | What it does | Finding left | Evidence that answers it |
|---|---|---|---|
| #194 | 031: mail leaves 031 for spec 067 (D-12); 031 can then complete on AC-2 alone | medium, ratification: D-12 "defines its own ratification" by merge | 065 D-7, owner-ratified on main since #189: the mail spec "takes `sources/mail.rs` from 031's `establishes`". Your approval is the ratification. |
| #197 | 040: takes 018 AC-2 and 025 AC-4 as AC-3/AC-4, adds depends_on 025 (D-5) | medium, ratification (owner direction not inspectable); low, the criteria sit in two specs until #199 and #201 land | Merge #197, #199 and #201 together. The direction came through the overnight supervisor; your approval ratifies it. |
| #199 | 018: drops AC-2 (moved to 040, D-11); 018 can then flip `complete` (AC-1 holds) | medium, ratification | as #197 |
| #201 | 025: drops AC-4 (moved to 040, D-11); 025 can then flip `complete` (AC-1 to AC-3 hold, fixture committed in #198) | medium, ratification | as #197 |
| #200 | 067: draft spec "mail import over IMAPS", takes `sources/mail.rs` from 031 by a partial `supersedes` | medium: `wave: 3` vs the ordinal table; earlier security finding answered by rewriting D-1 (see below) | 065 (ordinal 65) is wave 3 by content too; lint is clean. Before merging, settle D-1 to D-3 and flip `status: draft` to `approved` on the branch. A draft on main would freeze every file it extends. |

Why the amendments stay `approved` instead of returning to `draft` (040 D-3's
old precedent): `scripts/statecraft/gate.sh` `ratified()` refuses any changed
path whose owning spec is draft, and `spec-spine index owner` counts
`extends` as ownership. A draft 031, 018 or 040 on main would freeze
`erasure.rs`, `search.rs`, recall's `lib.rs` and the ingest crate for every
other pull request.

067's open decisions: D-1, a protocol-neutral rahi egress capability (host,
port and protocol, admitted before the socket opens) instead of stretching
`http.egress` over IMAPS. That is a rahi change and goes to rahi's own
agent. D-2: `async-imap` and `mail-parser`, in their own dependency PR. D-3:
trust follows the `\Sent` mailbox, never the `From` header.

## Landed this session

| PR | Spec | What |
|---|---|---|
| #189 | 065 | ratified source credentials |
| #190 | 030 | `complete` |
| #191 | 023 | `promotion-expiry` managed service (D-12) |
| #192 | 024 | erasure's receipt handed to the outbox (D-9) |
| #193 | docs | the earlier handoff |
| #195 | 024 | `complete` |
| #198 | 025 | the claimed `testdata/delivery/` fixture |
| #202 | 014 | the ignored CLI fixture runs `aicortex migrate --plan` so rahi 0.10.2 writes its era mark; `ledger verify` passes again |
| #203 | 026 | de-flaked the FR-007 byte comparison with a fixed clock |

## State of main

- **Chassis:** rahi `=0.10.2`, all nine crates. **Schema:** version 18.
- **Complete this session:** 024 and 030.
- **Ready by plan:** 018, 021, 031, all in progress, none finishable
  without the items below.

## What each in-progress spec still needs

- **018:** #199 merged, then flip `complete`.
- **025:** #201 merged, then flip `complete`.
- **031:** #194 merged, then AC-2: a real chat export (ChatGPT or Claude
  export zip) of at least 1000 conversations, readable locally.
- **021 AC-2, and with it 022 AC-2, 026 and 056:** not a rauthy audience
  gap, as the rahi session found tonight. rauthy 0.38.2 already puts an RFC
  8707 `resource` into `aud` for a dynamically registered client when the
  resource is on `dynamic_clients.allowed_resources`; the packaged cell
  sets no `DYN_CLIENT_*` key, which approved rahi spec 052 covers (the
  accepted audience is the cell's origin, 052 B-2, D-4). The one upstream
  gap is the signing algorithm: rauthy signs those clients' tokens EdDSA
  and rahi accepts RS256 only (052 D-3; the upstream issue text is ready
  for the owner to post, and fallback (a) is pre-authorized). So 021 AC-2
  waits on rahi 052 built and released, the owner's 052 D-3 ruling, then
  one human browser sign-in with a real MCP client.
- **023:** `GateOverride` has no producer (no spec defines the operator
  override path), a real rauthy person token, and 022.
- **Build order after that:** 032 to 035 wait on 031; 040 on 018, 025 and
  035; 041 on 040; 065 on 041; 067 on 031 and 065.

## Lessons the gates taught

- **Draft specs freeze code.** See above; never land an amendment that
  returns an owning spec to `draft`.
- **Stacked PRs are refused** (`gate.sh` `judge_base`). Use a partial
  `supersedes` to hand over a unit instead of stacking on the PR that
  releases it.
- **Watch by head sha, ignore cancelled runs.** A superseded run's `fail`
  or `waiting` is not the PR's state.
- **A run waiting on the review exception cannot be rerun.** Fix a flake on
  main, then merge main into the parked branch (signed).
- **The PR hook blocks `gh pr create` on a stale index,** before anything in
  the same command runs. Refresh and commit first.
- **The AI review can be wrong** (#191's arity claim) and right in ways that
  matter (#200's forged `From` and egress bypass). Fix the real ones before
  asking for an exception.

## How this session worked

Claude orchestrated and Codex implemented through `codex-task`, one
worktree per spec under `~/.statecraft/worktrees/aicortex/`. Briefs list
every file Codex may touch, forbid `specs/`, `.statecraft/` and the
dependency files, and say the orchestrator adds the claims. Spec text,
claims, decisions and the gate were Claude's. Each PR was watched in the
background until it merged or parked.
