# Session handoff

Written 2026-12-12 at the end of an orchestration session. Each session
replaces this file. It records state and next steps; the specs remain the
authority, and `/prime` and `spec-spine registry plan` re-derive anything
stated here.

## State of main

- **Chassis:** rahi `=0.10.2`, all nine crates (spec 066, complete). That
  release carries crates by trusted publishing and images with provenance
  and an SBOM. From rahi 0.9.0, a data directory written by an earlier
  release is refused with exit 2 and has no in-place crossing (066 B-6), so
  any existing deployment starts on a fresh volume.
- **Schema:** version 18. Migration 17 is the ingest run's `expired`
  count (031); migration 18 is the Decision outbox (024).
- **Open pull requests:** none. No dependabot PR is open.
- **Drafts:** none. Spec 065 was ratified with this handoff (065 D-7).

## Landed in the last session

| PR | Spec | What |
|---|---|---|
| #179 | 010 | serde off the yanked 1.0.229, serde_json off three advisories |
| #180 | 031 | import sources run in the cell, wiki links in the graph worker (extractor v2), `expired` in the run report |
| #184 | 024 | Decisions staged in the act's transaction and delivered by the `decision-outbox` worker through `Ledger::append_once`; preflight `app.decision_outbox`; metrics for backlog, append failures and drain errors |
| #185, #187, #188 | 066 | rahi 0.10.2 in three steps; the chassis version test reads the workspace pin |

## Lessons the gates taught

- **The governance check judges every commit at its own tree.** A commit
  whose derived shards are stale fails, even if a later commit refreshes
  them. Run `make refresh` before each commit, or squash onto a fresh
  branch (agent force-push is denied, so open a new PR and close the old).
- **Policy isolation (spec 044 section 3.3).** `Cargo.toml`, `Cargo.lock`
  and `deny.toml` land alone, beside only the spec whose front matter
  names them in quotes. A dependency bump that needs test changes is
  split: tests that work on both versions first, the dependency change
  second, the tests that need the new version third (066 D-4).
- **A migration renumber has three places:** the version constant, the
  `LIST` array's length in `migrations.rs`, and any test that slices the
  list to stop before the newest migrations (`tests/schema.rs`).
- **`statecraft-ai-review` findings** block the merge until fixed, or until
  the owner approves the `statecraft-review-exception` environment. Every
  PR that ratifies a spec also needs that approval.
- **Background test jobs:** a chained `...; echo` reports exit 0 even when
  cargo failed. Read the result lines, not the job status.

## Next work

`spec-spine registry plan` lists 018 and 021 as ready; every other spec
waits on an in-progress dependency. What can move without outside input:

1. **030: candidate for `complete`.** Its last status entry says the
   registry is empty until 031. 031 now registers three sources in the
   cell, so re-check AC-1 and AC-2 and flip it if they hold.
2. **023: the expiry sweep.** `Promoter::expire_due` is not driven on a
   schedule (023 D-8). A managed service like `decision-outbox` is the
   pattern. `GateOverride` still has no producer.
3. **024: the erasure receipt.** Erasure still appends its receipt
   Decision on the request path. Moving it onto the outbox is spec 014's
   change (024 D-8).
4. **065: source credentials.** Approved and pending; its dependency 041
   is pending, so it is not ready by build order. When it is, the mail
   import spec of 065 D-2 follows it and takes `sources/mail.rs` from 031.
5. **Spec 040's corpus** unblocks 018 AC-2 and 025 AC-4.

What waits on outside input:

- **021 AC-2, 022 AC-2, 026, 056:** a real MCP client completing dynamic
  registration needs a token with this resource's audience (020 D-14).
  rahi 0.10.2 answers the anonymous POST with the 401 challenge now, so
  the remaining gap is the audience, in rauthy or rahi.
- **031 AC-2:** a real chat export of 1,000 or more conversations.
- **031 B-6 (mail):** spec 065, then the mail import spec.

## How the last session worked

Claude orchestrated and Codex implemented through `codex-task`, one
worktree per spec under `~/.statecraft/worktrees/aicortex/`. Briefs must
tell Codex to use plain `cargo` (the wrapper assigns the lane) and grant
every file outside the spec's territory explicitly; Claude adds the
`establishes` and `extends` claims and the dated decisions itself.
