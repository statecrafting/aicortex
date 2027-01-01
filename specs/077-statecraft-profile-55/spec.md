---
id: "077-statecraft-profile-55"
title: "Adopt Statecraft profile revision 55 over spec-spine 0.34.0"
status: approved
kind: "tooling"
domain: "governance"
authors: ["Bartek Kus"]
risk: low
wave: 4
implementation: complete
created: "2027-01-01"
summary: >
  Authorizes the migration from Statecraft github-actions-rust revision 51 to
  revision 55. The exact engine pin moved to 0.34.0 first, in its own pull
  request. A change to the text of an approved spec now needs the owner's
  signature, CI installs spec-spine only from its verified release, and no
  recorded setup parameter changes.
amends:
  - "001-agentic-harness"
  - "075-statecraft-profile-51"
depends_on:
  - "001-agentic-harness"
  - "075-statecraft-profile-51"
extends:
  - { spec: "040-retrieval-evaluation", unit: { kind: file, path: ".github/workflows/eval.yml" }, nature: additive }
obligations:
  - id: "R-1"
    kind: requirement
    text: "Profile revision 55 replaces revision 51 over the exact spec-spine pin =0.34.0, the ordinary Rust code gate, corpus attestation and spec DAG remain required, and the derived directory stays at .statecraft/derived/."
    anchor: "3-migration-contract"
---

# 077: Statecraft profile revision 55

## 1. Purpose

Record Aicortex's consent to Statecraft github-actions-rust revision 55. It
amends the revision and engine binding of specs 075 and 001 without rewriting
that approved history. No Aicortex product behavior is added.

## 2. Territory

This amendment owns no product code. The managed files it regenerates stay in
spec 001's authority. It extends the evaluation workflow of spec 040 by one
variable.

## 3. Migration contract

- The engine pin moved first, alone with spec 001 and the regenerated records.
  This pull request is the profile, rendered by `env upgrade` and never edited
  by hand. The `claude-code` adapter pin that the upgrade adds to
  `.statecraft/environment.json` is left out, as before.
- Revision 52 (statecraft-cli spec 205) concerns `review.bump_labels`, which
  this repository does not declare.
- Since revision 53 (statecraft-cli spec 206) a change to the text of an
  approved spec needs the owner's exception and signature. Exempt are the
  section Resolved decisions, the front matter keys `extends`, `establishes`,
  `depends_on` and `implementation`, the front matter's comments and blank
  lines, and a command added to Verification. `governance.spec_records` stays
  unset, because its default is the name this corpus uses. A dated Status note
  is not exempt.
- Since revision 54 (statecraft-cli spec 207) a runner installs spec-spine only
  from the released archive of the pinned version, with its build provenance
  verified. Each step of this repository's own workflows that installs it gets
  `GH_TOKEN`, the job's own read-only token.
- Revision 55 (statecraft-cli spec 215) tells the AI review which owner acts
  the gate already requires, so that a missing one is no finding.
- Every recorded parameter is unchanged. Every required job must still pass
  through the required `ci-gate`, and none is added.
- `AGENTS.md`, `README.md` and the architect agent name spec-spine 0.34.0.

## 4. Acceptance criteria

- **AC-1.** The committed managed profile declares revision 55 and agrees
  with the recorded renderer identity.
- **AC-2.** The engine pin is `=0.34.0`, every site that states it agrees, and
  every shard is fresh.
- **AC-3.** The ordinary Rust code job, corpus attestation and spec DAG jobs
  remain required.
- **AC-4.** `scripts/statecraft/verify-action-pins.sh` reports no finding.

## 5. Out of scope

Any setup parameter change; any remote setting.

## 6. Implementation record

The renderer is the released statecraft-cli 0.7.2, tag `v0.7.2` at
`564109584d36ef2d41df57d44bc0abcb6b49b421`. The rendered profile is revision
55 with identity
`b2cba371f5e75faea4ec8010079b96014ce90a2cb127366d2bc56b6fe1d0159a`. The
reviewed plan is
`setup-upgrade:1ca912a0dfec53c9b11056ac703e602d2a5d94e9cfadefd94af8dc31d7f54f74`.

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
