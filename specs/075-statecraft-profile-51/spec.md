---
id: "075-statecraft-profile-51"
title: "Adopt Statecraft profile revision 51 over spec-spine 0.33.0"
status: approved
kind: "tooling"
domain: "governance"
authors: ["Bartek Kus"]
risk: low
wave: 4
implementation: complete
created: "2026-12-26"
summary: >
  Authorizes the migration from Statecraft github-actions-rust revision 49 to
  revision 51. The exact engine pin moved to 0.33.0 first, in its own pull
  request. The gate also admits the owner's signature over the content of a
  change, and no recorded setup parameter changes.
amends:
  - "001-agentic-harness"
  - "073-statecraft-profile-49"
depends_on:
  - "001-agentic-harness"
  - "073-statecraft-profile-49"
obligations:
  - id: "R-1"
    kind: requirement
    text: "Profile revision 51 replaces revision 49 over the exact spec-spine pin =0.33.0, the ordinary Rust code gate, corpus attestation and spec DAG remain required, and the derived directory stays at .statecraft/derived/."
    anchor: "3-migration-contract"
---

# 075: Statecraft profile revision 51

## 1. Purpose

Record Aicortex's consent to Statecraft github-actions-rust revision 51. It
amends the revision and engine binding of specs 073 and 001 without rewriting
that approved history. No Aicortex product behavior is added.

## 2. Territory

This amendment owns no product code and grants no implementation claim. The
managed files it regenerates stay in spec 001's authority.

## 3. Migration contract

- The engine pin moves first, alone with spec 001 and the regenerated records,
  because the released statecraft-cli 0.4.0 links spec-spine-core 0.33.0 and
  withholds the profile under any other pin, and the policy-isolation guard
  refuses `spec-spine.toml` beside other paths. This pull request is the
  profile, rendered by `env upgrade` and never edited by hand.
- Since revision 50 a reserved act also passes with the owner's signature over
  the content of the change (statecraft-cli spec 169), so a rebase that keeps
  the change keeps the signature. A signature over one head stays valid.
- Revision 51 adds `review.bump_labels` (statecraft-cli spec 196), which this
  repository does not declare. Every recorded parameter is unchanged.
- Every required job must still pass through the required `ci-gate`, and none
  is added.
- `AGENTS.md`, `README.md` and the architect agent name spec-spine 0.33.0.

## 4. Acceptance criteria

- **AC-1.** The committed managed profile declares revision 51 and agrees
  with the recorded renderer identity.
- **AC-2.** The engine pin is `=0.33.0`, every site that states it agrees, and
  every shard is fresh.
- **AC-3.** The ordinary Rust code job, corpus attestation and spec DAG jobs
  remain required.
- **AC-4.** `scripts/statecraft/verify-action-pins.sh` reports no finding.

## 5. Out of scope

Any other setup parameter change; any remote setting.

## 6. Implementation record

The renderer is the released statecraft-cli 0.4.0, tag `v0.4.0` at
`a9decfdfe4a85893aa83091634db70c537567761`. The rendered profile is revision
51 with identity
`832b33119b0193d584c5188042b8fa203e8303e9aee2353ce95b60fe66b5b723`. The
reviewed plan is
`setup-upgrade:fd84e5c4c628e16c33c9a0af66a12a69c121bc7da2283b6d105d1662beb855ae`.

## 7. Approval basis

This spec grants only this scoped migration. It lands together with the
migration, and the owner's approval of the pull request that carries both is
its ratification.

## Verification

```verify:cli
make gate
scripts/spec-dag.sh
sh scripts/statecraft/verify-action-pins.sh
```
