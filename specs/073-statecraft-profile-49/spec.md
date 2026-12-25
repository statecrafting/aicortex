---
id: "073-statecraft-profile-49"
title: "Adopt Statecraft profile revision 49 with spec-spine staying at 0.32.0"
status: approved
kind: "tooling"
domain: "governance"
authors: ["Bartek Kus"]
risk: low
wave: 4
implementation: complete
created: "2026-12-25"
summary: >
  Authorizes the migration from Statecraft github-actions-rust revision 29 to
  revision 49 in one pull request. The judging jobs take their tools from the
  base commit or a verified release, and the owner's reserved acts carry their
  signature. The exact engine pin does not move. Both rendered workflows are
  again exactly the profile's render.
amends:
  - "001-agentic-harness"
depends_on:
  - "001-agentic-harness"
  - "064-statecraft-profile-29"
obligations:
  - id: "R-1"
    kind: requirement
    text: "Profile revision 49 replaces revision 29 while the exact spec-spine pin stays =0.32.0, the ordinary Rust code gate, corpus attestation and spec DAG remain required, and the derived directory stays at .statecraft/derived/."
    anchor: "3-migration-contract"
---

# 073: Statecraft profile revision 49

## 1. Purpose

Record Aicortex's consent to Statecraft github-actions-rust revision 49. It
amends the revision 29 binding of specs 064 and 001 without rewriting that
approved history. No Aicortex product behavior is added.

## 2. Territory

This amendment owns no product code and grants no implementation claim. The
managed files it regenerates stay in spec 001's authority.

## 3. Migration contract

- The move is one pull request, rendered by statecraft-cli 0.3.0
  `env upgrade`. No engine pin moves.
- Both workflows are first put back to the bytes the manifest records, so the
  upgrade replaces them. Revision 49 renders `actions/checkout` 7.0.1 and
  `actions/upload-artifact` 7.0.2, the versions spec 064 D-1 kept by hand, so
  that exception ends and nothing moves back.
- `governance.owner_signers` is recorded, which the profile requires since
  revision 37. Every other recorded parameter is unchanged.
- Every required job must still pass through the required `ci-gate`. A
  reserved act needs the owner's signature over the pull request's head,
  beside the environment approval.

## 4. Acceptance criteria

- **AC-1.** The committed managed profile declares revision 49 and agrees
  with the recorded renderer identity.
- **AC-2.** The engine pin is unchanged at `=0.32.0` and every shard is fresh.
- **AC-3.** The ordinary Rust code job, corpus attestation and spec DAG jobs
  remain required.
- **AC-4.** `scripts/statecraft/verify-action-pins.sh` reports no finding.

## 5. Out of scope

Any other setup parameter change; any remote setting.

## 6. Implementation record

The renderer is the released statecraft-cli 0.3.0, tag `v0.3.0` at
`24e859d1a4d3943ae3a831446cb954bc3264417c`. The rendered profile is revision
49 with identity
`041f78eff1cd5794d5bdc76c38729de217c49cee2599f75d19d9070392a6c7bb`. The
reviewed plan is
`setup-upgrade:053d0868e1ac04acecad2223a0b773e58b80bde36d6786bc140dae4ea585c9d9`.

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
