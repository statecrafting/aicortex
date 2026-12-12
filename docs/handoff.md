# Session handoff

Written 2026-12-12 at the end of an orchestration session. Each session
replaces this file. It records state and next steps; the specs remain the
authority, and `/prime` and `spec-spine registry plan` re-derive anything
stated here.

## State of main

- **Chassis:** rahi `=0.10.2`, all nine crates (spec 066, complete). From
  rahi 0.9.0, a data directory written by an earlier release is refused with
  exit 2 and has no in-place crossing (066 B-6), so any existing deployment
  starts on a fresh volume.
- **Schema:** version 18, unchanged this session (migration 17 is the ingest run's
  `expired` count, migration 18 the Decision outbox).
- **Open pull requests:** none (opened by this session); no dependabot PR.
- **Drafts:** none. 065 was ratified in #189 and is approved and pending.
- **Cell services:** `embedding`, the graph extraction worker,
  `decision-outbox` and, new, `promotion-expiry` (023 D-12).

## Landed in this session

| PR | Spec | What |
|---|---|---|
| #189 | 065 | ratified source credentials; the previous handoff |
| #190 | 030 | `implementation: complete`: AC-2 holds with the three import sources 031 registers |
| #191 | 023 | `promotion-expiry` managed service drives `Promoter::expire_due` across scopes (D-12) |
| #192 | 024 | erasure's receipt Decision is handed to the outbox in one transaction with the receipt's `delivered` flag; no request path appends to the ledger (D-9) |

## Lessons the gates taught

- **The governance check judges every commit at its own tree.** Run
  `make refresh` before each commit.
- **Policy isolation (spec 044 section 3.3).** `Cargo.toml`, `Cargo.lock`
  and `deny.toml` land alone. Nothing this session needed them.
- **`statecraft-ai-review` can be wrong.** On #191 it claimed
  `Promoter::new` takes one argument (it takes two, `promotion.rs:94`)
  beside a real finding (a full batch of failing scopes retried every
  second). Fixing the real one and pushing re-ran the review, which then
  returned no findings, so no exception was needed.
- **Watch by head sha.** A superseded commit's run stays `waiting` on the
  review-exception environment after a push; a watcher that does not filter
  on the PR's current head reports a phantom park. Do not edit a watcher
  script while instances of it run: bash reads scripts incrementally.
- **Codex and ownership.** A brief that forbids `specs/` must also say the
  orchestrator adds the `establishes` claims, or Codex stops on the
  ownership ratchet before writing anything.

## Next work

`spec-spine registry plan` lists 018, 021 and 031 as ready (031 became
ready when 030 completed). None of them can finish without outside input:

- **018 AC-2** needs spec 040's corpus and runner; 040 is blocked by 035
  (pending), so it is not buildable by build order.
- **021 AC-2, 022 AC-2, 026, 056:** a real MCP client completing dynamic
  registration needs a token with this resource's audience (020 D-14), in
  rauthy or rahi.
- **031 AC-2:** a real chat export of 1,000 or more conversations.
  **031 B-6 (mail):** spec 065, then the mail import spec of 065 D-2, which
  takes `sources/mail.rs` from 031.
- **023** remaining before `complete`: the gate and graph do not open review
  items themselves (D-4, reconciliation covers them), `GateOverride` has no
  producer, a real rauthy person token is not exercised by the routes, and
  022 is `in-progress`.
- **024:** B-7 now holds on every path. Check what else its status needs
  before flipping; it depends on 023.
- **065:** approved and pending; its dependency 041 is pending.

A known pre-existing gap: the ignored CLI fixture test in
`aicortex-store`, run explicitly, exits before erasure because rahi 0.10.2
refuses its fixture volume (066 B-6). The fixture needs regenerating.

## How this session worked

Claude orchestrated and Codex implemented through `codex-task`, one
worktree per spec under `~/.statecraft/worktrees/aicortex/`. Briefs tell
Codex to use plain `cargo`, list every file it may touch, and forbid
`specs/`, `.statecraft/` and the dependency files through
`CODEX_TASK_FORBID`; Claude adds the claims and the dated decisions, runs
`make spine`, commits signed, and watches each PR in the background until
it merges.
