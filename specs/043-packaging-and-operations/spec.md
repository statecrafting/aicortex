---
id: "043-packaging-and-operations"
title: "Packaging: one image on the chassis, the operator surface, the runbook"
status: approved
kind: "tooling"
domain: "ops"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: in-progress
risk: high
wave: 4
depends_on:
  - "042-portability-and-migration"
establishes:
  - "docker/Dockerfile"
  - "docker/Dockerfile.dockerignore"
  - "docker/compose.yml"
  - "docker/compose.model.yml"
  - "docker/smoke.sh"
  - "docker/acceptance.sh"
  - "docker/acceptance_client.py"
  - "apps/aicortex/src/operator.rs"
  - "apps/aicortex/tests/operator.rs"
  - "crates/aicortex-store/src/operator_reads.rs"
  - { kind: section, file: "docs/operations.md", anchor: "operations" }
  - "apps/aicortex/src/product_metrics.rs"
  - "apps/aicortex/tests/metrics.rs"
  - "apps/aicortex/src/readiness.rs"
  - "apps/aicortex/tests/readiness.rs"
  - "crates/aicortex-store/src/deployment_counts.rs"
  - "crates/aicortex-api/src/verdicts.rs"
  - "crates/aicortex-api/tests/verdicts.rs"
  - "crates/aicortex-ingest/tests/verdicts.rs"
  - { kind: section, file: "docs/configuration.md", anchor: "configuration" }
  - "apps/aicortex/tests/configuration.rs"
  - "apps/aicortex/tests/packaging.rs"
  - ".github/workflows/image.yml"
extends:
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "041-privacy-and-egress-boundary", unit: "apps/aicortex/src/egress_status.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/src/worker.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/tests/worker.rs", nature: additive }
  - { spec: "017-entities-and-typed-edges", unit: "crates/aicortex-graph/src/worker.rs", nature: additive }
  - { spec: "017-entities-and-typed-edges", unit: "crates/aicortex-graph/tests/worker.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/src/embedding_service.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/src/embedding_fetch.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding_fetch.rs", nature: additive }
  - { spec: "018-retrieval-and-recall-trace", unit: "crates/aicortex-recall/src/recall.rs", nature: additive }
  - { spec: "018-retrieval-and-recall-trace", unit: "apps/aicortex/src/search_surface.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/lib.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "034-curation-workers", unit: "crates/aicortex-curate/src/control.rs", nature: additive }
  - { spec: "034-curation-workers", unit: "crates/aicortex-curate/src/schedule.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/capture.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/memories.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/search.rs", nature: additive }
  - { spec: "035-agent-coordination", unit: "crates/aicortex-api/src/agents.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/drive.rs", nature: additive }
  - { spec: "032-capture-sources-and-webhooks", unit: "crates/aicortex-ingest/src/webhook/mod.rs", nature: additive }
  - { spec: "033-observatory-and-agent-ingestion", unit: "crates/aicortex-ingest/src/sources/decision_feed.rs", nature: additive }
  - { spec: "042-portability-and-migration", unit: "crates/aicortex-ingest/src/portable/import.rs", nature: additive }
summary: >
  The chassis already owns the image shape, the volume, the supervision, the
  four verbs, the probes, and the metrics. This spec adds only what is this
  product's: the build that produces the binary and fetches or embeds the
  local model, the operator routes the cell mounts, the configuration
  reference, and the runbook for the handful of things that can go wrong.
  It is deliberately thin, because a packaging spec that grows is a sign the
  chassis is being reimplemented.
---

# 043: Packaging and operations

## 1. Purpose

Everything structural about deployment is inherited (`rahi://031`,
`rahi://030`). What remains is this product's own operational surface: what
an operator can see and do, what the knobs mean, and what to do when the
dead-letter count is not zero.

## 2. Territory

The image build, the compose file for local use, the operator module, and
two documents.

## 3. Behavior

- **B-1 (the image).** A multi-stage build producing the chassis's
  single-container shape: the `aicortex` binary and the rauthy release
  binary, one volume, one origin, die-together supervision, multi-arch.
  This spec adds no second process.
- **B-2 (model weights).** The image ships without weights by default and
  `serve` fetches them once to the volume against a pinned digest (015 B-5,
  D-32). A build argument produces a fat variant with weights embedded for
  air-gapped installs, and both variants report which they are.
- **B-3 (operator routes; amended 2026-12-27, D-15).** Mounted on the chassis's operator surface,
  gated by its operator role: dead-letter listing and requeue, re-embed
  start and status, curator run and undo, source run control, scope
  listing with counts, export trigger, and the effective privacy state of
  041 B-7. Every one of them is an existing capability exposed to an
  operator, not new behavior. Curation runs and source runs are started,
  stopped and undone only in scopes that the operator owns; those of other
  scopes are shown by id, worker or source, state and counts.
- **B-4 (configuration reference).** `docs/configuration.md` documents
  every setting with its default, its range, whether it can be changed at
  run time, and which spec owns it. A setting absent from this document is
  a defect, asserted by a test that compares the document against the
  config type.
- **B-5 (metrics; amended 2026-12-27, D-12).** Product metrics on the chassis's
  endpoint: memories by status, capture rate, gate verdicts by reason, embedding
  queue depth and dead letters, recall latency by channel, truncation
  rate, curator run outcomes, review queue depth, and outbound calls by
  host. Names are stable and documented. No label names a scope: the memories
  of each scope are counted on B-3's scope listing, for an operator only.
- **B-6 (readiness).** The product contributes to the chassis's readiness
  probe: schema current, active embedding model resolvable, dead-letter
  count under threshold. A degraded state is reported rather than hidden.
- **B-7 (the runbook).** `docs/operations.md` covers first boot, adding a
  user, connecting a client, backup and restore through the chassis verbs,
  changing the embedding model, draining dead letters, undoing a curator
  run, and reading the privacy state. Each entry is a command and an
  expected output, not prose.
- **B-8 (upgrade).** An upgrade is a new image and `migrate`. The chassis
  version is a pinned dependency, so a chassis upgrade is a version bump
  with its own release note.
- **B-9 (the registration setting; added 2026-12-22, D-2).** Each
  deployment states `RAHI_IDP_REGISTRATION`; none relies on an unstated
  default. `docker/compose.yml` sets `open` and publishes its port on the
  loopback address only, so connecting a client is a URL and a sign-in (021
  B-4, 022 B-2). The image sets nothing, so an instance started without the
  setting has the chassis default, `token`, under which a client that
  registers itself also needs the instance's registration token (021 D-15).
  Publishing beyond loopback is the operator's edit, and
  `docs/operations.md` states the choice beside it: `open` lets anyone who
  can reach the origin register a client, though never sign in as a person;
  `token` refuses that and costs the URL-only connection. It also states
  the chassis's limit on registrations under `open` (D-2).
  `docs/configuration.md` documents the setting (B-4).

## 4. Functional requirements

- **FR-001.** The image builds for both architectures in CI and the
  resulting container passes `preflight` on an empty volume.
- **FR-002.** `docs/configuration.md` covers every field of the config
  type, asserted by test.
- **FR-003.** Every operator route requires the operator role and is
  absent from the public router.
- **FR-004.** `/metrics` exposes every documented product metric after the
  integration suite runs.
- **FR-005.** The fat image variant runs with no network route and no
  weights fetch.
- **FR-006.** A test asserts that `docker/compose.yml` sets
  `RAHI_IDP_REGISTRATION` to `open` and publishes only on loopback, and that
  `docs/configuration.md` names the setting and its three values.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex --locked` passes.
- **AC-2.** `docker compose up` yields a working instance: sign in,
  connect a client, capture, recall.
- **AC-3.** The default image, run with no network route and with the pinned
  weights already on the volume, serves capture and recall end to end
  (formerly 041 AC-2; D-3).

## 6. Out of scope

Cluster topology and the reference deployment (044). Everything the
chassis owns: the volume layout, key handling, supervision, backup
mechanics, and the verbs themselves.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Two image variants rather than one fat
  image. The default image stays small enough to pull quickly, and the
  air-gapped case is a documented build argument rather than a fork.

- **D-2 (2026-12-22, amendment, the owner's decision of 2026-12-22).** 021
  D-15 leaves each deployment's registration setting to this spec. The
  compose deployment runs `open`, published on loopback, because AC-2's
  "connect a client" and 021 B-4 both promise a URL and a sign-in, and only
  the machine's own users can reach it. The image keeps the chassis default,
  so an instance exposed without a decision is closed to strangers. The
  reference deployment (044) states its own value when it is built.
  Known limit: under `open`, rahi 0.12.0 fixes registration at one new client
  per address per hour, and a deployment cannot change that, so a second
  client connected soon after the first is refused with 429 (observed on
  2026-12-22 with two clients on one machine). The owner decided to ask rahi
  to make the limit configurable, as rahi's own change; nothing here works
  around it. Rejected: `open` in the image, which would open registration on
  an exposed instance nobody configured; `token` in compose, which breaks the
  URL-only connection for the deployment most users run; and `off`, under
  which no client can register itself. Added B-9 and FR-006.
- **D-3 (2026-12-22, amendment, the owner's decision of 2026-12-22).** AC-3 is 041's
  former AC-2, moved because it needs the image this spec builds (041 D-4).
  The weights are on the volume beforehand, because the default image ships
  without them (B-2).
- **D-4 (2026-12-22, amendment, the owner's decision of 2026-12-22).** B-2 says `serve`
  fetches the weights (015 D-32). It still said `preflight`.
- **D-5 (2026-12-27, build, the start before 042 completes).** 048 D-2 lets a
  spec start while a dependency is open, when it uses nothing the dependency has
  yet to build. Open in 042 are the typed claims of an import (042 D-44) and a
  migration run on a real instance. This spec uses the export and the import,
  which are on `main`, and neither of those. It stays `in-progress` until 042
  completes and its own acceptance holds.
- **D-6 (2026-12-27, build, the configuration reference).** B-4 and FR-002 speak
  of the config type, and there is not one type: the product reads its settings
  in several crates, and the chassis has its own. The test therefore compares the
  document with what the code reads.
  - Every quoted `AICORTEX_` name in the sources of the app and its crates has a
    row, and every such row is read by the sources.
  - The chassis's settings are named by its public constants, and the fields of
    its `Config` by a pattern without a rest, so a new field stops the test from
    compiling. A new setting outside `Config` is not noticed by itself: whoever
    raises the rahi version compares the list.
  - The chassis's settings for its own tests are left out.
  - Each row states a default, what is accepted, when a change takes effect, and
    the owning spec. Settings are read once at the start, so "while running" is a
    restart, or the next run of a command.
  - The document is claimed as a section, whose text is hashed, so a change to it
    makes this spec's record stale. The claim covers the whole document.

- **D-7 (2026-12-27, build, the image and the compose file).**
  - *The runtime.* The image stands on rahi's published runtime image, pinned by
    the digest of its multi-architecture index, instead of a copy of rahi's
    recipe. The user, the volume, the port, the entry point and rauthy come from
    there; rahi's build pins rauthy by digest and checks the binary's hash. A
    test holds the image's version to the rahi version in `Cargo.lock`, so B-8's
    version bump moves both.
  - *The name.* The chassis's entry point runs `rahi`, so the binary has that
    name; `aicortex` is a link to it.
  - *The variants.* The builder of the variant with weights supplies the model's
    two files and their digests. The build checks the files and fetches nothing,
    and this repository names no model (015 section 6). An image says which
    variant it is in the label `ing.statecraft.aicortex.weights`; `preflight`
    names the model it uses.
  - *The port.* Compose publishes 8460, because 8080 and 8443 are often taken.
  - *FR-001's empty volume.* `preflight` writes nothing, so it cannot pass on a
    volume nobody has started on: the keys are missing. `docker/smoke.sh` starts
    the image on an empty volume, waits until it is ready, stops it, and then
    runs `preflight` on what the start left, with rauthy running alone and
    registration `off`. It does so without a network, for either variant.
  - *Known limit.* The bundled identity provider looks up its latest version
    online shortly after it starts (041 D-9). Without a network the lookup fails
    and the container works.
  - *Not yet shown.* FR-001's build of both architectures in CI, and capture and
    recall on the image (FR-005, AC-2, AC-3).

- **D-8 (2026-12-27, build, the image workflow).** `image.yml` builds the
  default image on an amd64 and an arm64 runner, not under emulation, and runs
  `docker/smoke.sh` on each. It publishes nothing and has no permission to.
  A pull request runs it when it touches `docker/`, the workspace manifest, the
  lockfile, the toolchain pin or the workflow; a weekly run covers the rest, since
  a release build on two machines for every source change costs more than it finds. The variant with
  weights is not built here, because CI would have to fetch a model.

- **D-9 (2026-12-27, build, the metrics read from the store).** Of B-5's list,
  this adds memories by status, the review queue's depth by kind, curation runs
  by state and outbound calls by host. The embedding queue, truncation and the
  curators' errors were there.
  - The three counts are the sum of one scoped read per scope within a time
    budget, every 30 seconds, as 015 D-28 does. Memories come from the maintained
    counters (012 B-6), so no memory row is read. A read cut short is shown.
  - The outbound calls are the count that `GET /api/v1/status` shows (041 B-7).
    The counter takes the kernel's permit and no name, so the `host` label holds
    only hosts that a setting names and the manifest admits, and never one from a
    request or a redirect.
  - `docs/operations.md` lists every metric of the product. A test serves a cell
    and compares its page with the list, names and types, in both directions.
  - *Open: "by scope".* `/metrics` asks for no sign-in, and a scope label would
    say who keeps memories here and how many. Memories are counted by status
    until the owner has decided on that part of B-5. D-12 closes this.
  - *Not yet built:* the capture rate, gate verdicts by reason, and recall
    latency by channel.

- **D-10 (2026-12-27, build, compose with a model).** AC-2 asks for a recall that
  finds what was captured, and without an active model recall does not search by
  the words of a question (018, 016). `docker/compose.model.yml` is an addition
  to the compose file that builds the variant with weights from a model the
  person has fetched and checked. It names the model of 040's evaluation, and a
  test holds its revision and digests to `scripts/eval.sh`, so there is one pin.
  The default compose file and the image still name no model (D-7).
  AC-2 is shown only with a model active. Activating one needs an operator's
  browser session, and that path is untested end to end; the runbook says so.

- **D-11 (2026-12-27, build, verdicts and channel times).** The rest of B-5's
  list: gate verdicts by reason, the capture rate and recall latency by channel.
  - *Verdicts* are counted where something from outside is judged: captures,
    corrections, notes, ingest runs, imports, webhooks and the decision feed. A
    dry run is not counted, since nothing was offered for keeping. Neither is
    what a curator derives from memories that were judged before, nor a release
    from quarantine, which is a person's act. A judgement counts, also when the
    text turns out to be stored already or the write fails. The labels are the
    gate's verdict and reason codes (013).
  - *The capture rate* is the rate of the same counter, so it has no metric of
    its own.
  - *Latency* is measured around each channel inside one recall. The vector
    channel's time includes embedding the query. A channel that was skipped has
    no time, or a missing model would look like a fast one. The times are beside
    the trace and not in it: two equal queries have equal traces (018).

- **D-12 (2026-12-27, amendment, the owner's decision of 2026-12-27).** B-5 asked
  for memories "by scope and status" on `/metrics`, which asks for no sign-in. The
  owner decided that no scope is named there, and that the counts of each scope
  belong on the operator's scope listing, which B-3 already asks for "with
  counts". This closes what D-9 left open. `/metrics` does not change; the
  listing is not built yet.

- **D-13 (2026-12-27, build, the runbook).** `docs/operations.md` has the entries
  of B-7 that a command can answer today, and the choice of B-9: first boot with
  the administrator's passkey, registration, adding a user, connecting a client,
  calling an operator route, changing the model, backup, restore, upgrade and the
  privacy state.
  - *Not yet there:* draining dead letters and undoing a curation run, which come
    with their operator routes (B-3). Staging a memory again does not start its
    dead work again, so a re-embedding pass is no way to drain.
  - *Run on the image,* on an empty volume: the first start and what it prints,
    readiness, the second start with `applied: none`, and `preflight` with the
    instance stopped. There the check of rauthy fails, because rauthy is stopped
    too, and the runbook says so.
  - *Not run for this entry:* what needs a sign-in, and the backup and the restore.
    What those two print is taken from the source of the chassis.
  - *Backups.* The runbook judges a scheduled backup by a recent archive in the
    bucket, not by the status of its job. The host of the storage must be declared
    in the manifest (041 D-10), and `docs/configuration.md` says so.
  - A test holds every `aicortex` command of the runbook to the chassis's parser,
    and the registration section to B-9.

- **D-14 (2026-12-27, build, the scope listing and the dead letters).** Two of
  B-3's routes, and the runbook's entry for draining (B-7).
  - `GET /operator/scopes` lists the scopes with memories by status, open reviews
    by kind, curation runs by state and dead letters (B-5, D-12). A scope is shown
    by its id, its owner's subject and its kind. Its name is left out, because a
    person chose it. The counts are those that `/metrics` sums.
  - `GET /operator/dead-letters` lists the dead work of one scope with the class
    of the last error. The work has an id of its own, so no memory is named. What
    is listed is what the metrics count: work of a memory in quarantine and of a
    replaced model whose memory has a newer vector are left out.
  - `POST /operator/dead-letters/requeue` puts back one piece, or up to 200 of a
    scope. Work of a model or an extractor that is not in use stays, because no
    worker would take it.
  - *Attempts.* The chassis goes on counting the attempts of work that was put
    back, and both workers gave up an attempt past their limit without trying it.
    They now count from the last time that given up work was put back. Work put
    back after a quarantine or a change of model counts as before (015 D-15).
  - No Decision is written: nothing a person stored changes, and the work is what
    the instance would have done.
  - *Not yet built:* running and undoing a curation run, source runs, and the
    export. D-15 builds the runs.

- **D-15 (2026-12-27, amendment, the owner's decision of 2026-12-27).** B-3 did
  not say whose runs an operator controls. The owner decided: only those in scopes
  that the operator owns. A run changes a person's memories, and 034 D-5 and D-29
  leave that to the scope's owner. 034 stays as it is.
  - *Own scopes.* `GET /operator/curation`, `POST /operator/curation/run`,
    `POST /operator/curation/{run}/undo` and `/operator/sources/{id}/runs` are the
    handlers of the API (034 D-30, 030 B-9), without its token scopes, which a
    browser session does not have. They resolve a scope as the API does, so
    another person's is a 404.
  - *A pass on request* gives each worker that the scope enabled the bounded pass
    that the schedule gives it, under the same valve and budget.
  - *Other scopes.* `GET /operator/runs` lists the latest runs of any scope by id,
    worker or source, state, start and counts.
  - *Known limit.* A dry run of a source is known only to the surface that started
    it. A run that writes is seen, and stopped, from both.
  - *Not yet built:* the export. D-16 builds it.

- **D-16 (2026-12-27, build, the export and the privacy state).** The last of B-3's routes.
  - `POST /operator/scopes/{id}/export` is the handler of 042 B-9, for the
    operator's own scopes. An archive holds no captured query (042).
    That it serves no other scope is this build's reading of 042, whose export is
    the owner's alone, and of B-3, which adds no new behavior; it is not a separate
    decision of the owner.
  - `POST /operator/query-capture/export` is the export that 041 B-11 asks for,
    under the owner's decision of 2026-12-27: only from scopes that the operator
    owns. It answers one JSON object to a line, as a file for the browser to save;
    the instance sends it nowhere. A Decision, `query_capture.export`, names the
    operator and the number of rows, and is committed before a row leaves.
  - `GET /operator/status` is the handler of 041 B-7. It answers what the instance
    may reach and what it has called, and the capture state of the operator's own
    scopes only (041 D-6). `preflight` counts the capture of all scopes.

- **D-17 (2026-12-29, build, the runbook on an upgrade of several nodes).** By the
  owner's decision of 2026-12-29, "Upgrade" in `docs/operations.md` says that every
  node is stopped before a version with a migration that is not additive
  (046 B-2) is started.

- **D-18 (2026-12-31, build, the documents at rahi 0.14.0).** By 076 B-5,
  `docs/operations.md` says how an instance with a backup key of the old kind is
  upgraded and what each archive needs, and `docs/configuration.md` how the
  manifest lets a backup reach a bucket. `RAHI_IDP_REGISTRATION_INTERVAL` has its
  row, and `RAHI_RUNTIME` is the 0.14.0 image.
- **D-19 (2026-12-31, build, a restore builds its version first).** The run of 076
  AC-4 went back to the older version as "Restore" said, and was refused: with the
  older version checked out, `compose run` still used the newer image, since both
  have one tag. The runbook now builds before it restores, and the run then passed.
- **D-20 (2026-12-31, build, readiness).** B-6 is built on `rahi://073`: a check
  that fails is named under `degraded`, in the log and in a gauge, and `/readyz`
  stays 200.
  - *Schema:* no check of the product. The chassis refuses to start on a schema it
    may not serve, and answers 503 `schema_ahead` once a running process is behind
    its store (`rahi://075`).
  - *`embedding_model`:* fails when a model is active and this process cannot serve
    it, by the rule the embedding worker binds with, or when a file of a local
    model is absent. No active model passes: the default image has none, and
    `preflight` warns about memories that wait for one.
  - *`dead_letters`:* B-6 names a threshold and no number. This build takes any dead
    letter, with no setting: `preflight` warns at one, and the runbook drains them
    to none.
  - Only a dead letter that an operator can put back counts (`can_requeue`): work
    of the active embedding model and of the running extractor. Work of an earlier
    one cannot be put back and can outlast every remedy: its extraction runs anew
    at the running version, and a re-embedding pass skips a memory in quarantine.
    It would hold the instance degraded with no way out. Nothing outlives its
    memory, because an erasure removes the memory's work with it.
  - `aicortex_embedding_dead_letters` keeps its meaning and counts the work of a
    replaced model too, so it can be above zero while the check passes.
    `aicortex_extraction_dead_letters` is new and counts the running extractor.
  - `/readyz` asks for no sign-in, so the check starts no walk over the scopes. It
    reads what a service counted last, every 30 seconds. A count that did not
    reach every scope is a lower bound: above zero it fails, and at zero it changes
    nothing. When no count has reached every scope for five minutes, from the start
    on, the check fails.

- **D-21 (2026-12-31, build, capture and recall on the image).** `docker/acceptance.sh`
  starts one throwaway instance and its client, `docker/acceptance_client.py`, goes
  the way of any client: refused at `/mcp`, it registers itself, signs in with PKCE
  at the instance's own rauthy, captures over MCP and searches.
  - *What counts as recall:* the question shares no word with the memory, and the
    vector channel ranks that memory first.
  - *Shown,* on arm64, with the model of `docker/compose.model.yml`: AC-2, started
    by both compose files on loopback; FR-005, the image with weights and no
    network; AC-3, the default image with the two files on its volume and no
    network. The instance counted no outbound call in any of them.
  - *The counter-check:* the default image as it is, without a network, captures and
    does not recall by meaning, and the client says so.
  - A default image that is given the model's settings but not its files, and no
    grant to fetch them, does not start, as 015 D-32 says.
  - *Not shown:* amd64. AC-2's client is this script; a person's own client was
    verified on an instance without a model (022 D-18).
  - It is run by hand, because CI fetches no model (D-8).

## Verification

```verify:cli
cargo test -p aicortex --locked
```
