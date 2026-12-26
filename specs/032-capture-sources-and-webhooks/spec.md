---
id: "032-capture-sources-and-webhooks"
title: "Live capture: signed webhooks from chat systems and the browser, quarantined by default"
status: approved
kind: "feature"
domain: "ingest"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: high
wave: 3
depends_on:
  - "031-conversation-and-archive-imports"
establishes:
  - "crates/aicortex-ingest/src/webhook/mod.rs"
  - "crates/aicortex-ingest/src/webhook/verify.rs"
  - "crates/aicortex-ingest/src/webhook/chat.rs"
  - "crates/aicortex-ingest/src/webhook/browser.rs"
  - "crates/aicortex-ingest/src/webhook/binding.rs"
  - "crates/aicortex-ingest/tests/webhook.rs"
  - "crates/aicortex-store/src/webhook_tables.rs"
extends:
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/registry.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/lib.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/lib.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "crates/aicortex-embed/tests/config.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/manifest.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/tests/cell.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/019-untrusted-content-boundary/spec.md" }, role: constraint }
summary: >
  Capture that happens while you work: a message forwarded from a chat
  system, a page clipped from the browser. Both arrive as webhooks, which
  means both are unauthenticated in the OAuth sense and must be treated
  accordingly. Signatures are verified per platform, the external identity
  is bound to a local subject by an explicit linking step, and content from
  a channel other people can write to is quarantined by default rather than
  trusted because it arrived over a verified transport.
---

# 032: Live capture

## 1. Purpose

The predecessor had capture integrations for the major chat systems and a
browser extension, and they were among the most used pieces
(`openbrain://valued-capabilities`). They were also the least defensible: a
webhook that anyone could reach with the shared key wrote directly into the
store.

The distinction this spec insists on is between transport authenticity and
content trust. A verified platform signature proves the message came from
that platform. It proves nothing about whether the person who typed it is
the owner of this memory scope, or whether the text is an attempt to write
an instruction into someone's assistant.

## 2. Territory

The webhook modules inside `aicortex-ingest` and their routes.

## 3. Behavior

- **B-1 (signature verification).** Each platform's documented signature
  scheme is verified with a constant-time comparison and a timestamp window
  against replay. A request that fails verification is dropped with 401 and
  counted; it never reaches the gate.
- **B-2 (identity binding).** An external identity is bound to a local
  subject by a linking flow the subject completes while authenticated: the
  platform user id is stored against the scope. An unbound external
  identity produces no memory, and its attempts are counted and visible so
  the user can see that something is trying.
- **B-3 (explicit capture, not ambient).** Capture is triggered by an
  explicit act in the source platform: a forward to the app, a reaction, a
  slash command, an extension click. There is no mode that ingests a
  channel wholesale, because that would make the memory store a copy of a
  workspace with none of its access controls.
- **B-4 (trust).** A message authored by the bound subject is an
  `Assertion` by a `Human` actor. A message authored by anyone else, or a
  clipped page, is `Public` in the sense of 030 B-7 and is quarantined for
  review (023).
- **B-5 (browser clips).** The extension sends the selection, the page URL,
  the title, and the capture time. It never sends the whole DOM, cookies,
  or any credential visible on the page, and the payload schema is closed
  so it cannot.
- **B-6 (no bodies in acknowledgements).** A webhook response is an
  acknowledgement with an id and a state, never an echo of content, so a
  platform's message log does not become a second copy.
- **B-7 (rate and size).** Per-binding rate limits and payload ceilings,
  enforced before parsing.
- **B-8 (the extension is a client, not a special case).** The browser
  extension authenticates as an OAuth client (022 B-5) when the browser can
  hold a session, and falls back to the signed-webhook path only where it
  cannot.

## 4. Functional requirements

- **FR-001.** A payload with a tampered signature is rejected with 401 and
  writes nothing; a replayed payload outside the window likewise.
- **FR-002.** A payload from an unbound external identity writes no memory
  and increments a visible counter.
- **FR-003.** A message authored by someone other than the bound subject
  lands quarantined.
- **FR-004.** A browser clip payload containing extra fields is rejected
  by the closed schema.
- **FR-005.** The acknowledgement body contains no substring of the
  captured content.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-ingest --locked --test webhook` passes.
- **AC-2.** At least one chat platform is verified end to end against a
  running instance, recorded in the spec's Status note.

## 6. Out of scope

Publishing an extension to a browser store, which is a release concern.
Outbound posting into chat platforms, which this product does not do.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Quarantine by default for anything not
  authored by the bound subject. The alternative, trusting a verified
  transport, is exactly how a memory store becomes an injection vector for
  anyone who can post in a shared channel.

- **D-2 (2026-12-16, owner's ruling, the browser fallback key).** B-8's
  signed fallback for a browser that cannot hold an OAuth session needs a
  signing key, and the only place one can come from is this codebase,
  which thesis 002 section 6 and frozen constitution principle VII
  refuse ("No credential originates in this codebase"). The owner ruled
  that the fallback is built; amendment spec 069 amends VII for it and
  records the matching exception in 002 as D-5. The key is the
  narrowest credential that serves B-8: 32 random bytes minted when the
  authenticated subject creates a browser binding, returned once in that
  response and never again; it verifies only clip requests to its own
  binding (no read, no other route, no other scope); a clip it signs is
  `Public` and quarantined (B-4), so the key cannot admit an active
  memory; deleting the binding revokes it, and erasing the scope erases
  it (014). The OAuth path (022 B-5) stays the primary one.
  The bounds here are 069 B-2's; code that breaks one contradicts VII.
- **D-3 (2026-12-16, build, the first chat platform).** Slack is the
  first platform: its signature scheme is documented and stable
  (`v0=` HMAC-SHA-256 over `v0:<timestamp>:<raw body>` with the app's
  signing secret, `X-Slack-Signature` and `X-Slack-Request-Timestamp`),
  and its explicit acts (a message shortcut, a slash command) match B-3.
  The signing secret is the platform's, not one this codebase mints: it is
  a manifest-declared secret read through the kernel's facade. The replay
  window is 300 seconds either side of the node's clock.
- **D-4 (2026-12-16, build, linking).** B-2's linking flow starts on the
  authenticated side and finishes on the platform's signed side: the
  subject asks the API for a link code (single use, ten minutes, stored as
  a hash, bound to the subject's scope), then sends it from the platform
  (`/aicortex link <code>` in Slack). The verified request's platform user
  and workspace ids are bound to the scope that issued the code. A code
  never travels from the platform to the person, so a platform message
  log never holds one that works.
- **D-5 (2026-12-16, build, what "before parsing" means for B-7).** A
  Slack request names its workspace and user only inside the body, so a
  per-binding limit cannot run before every read of it. The order is:
  the payload ceiling on the raw length, then a per-endpoint limit, then
  the signature over the raw bytes (B-1), then a read of the identity
  fields alone (workspace and user) and the per-binding limit, and only
  then the parse of the content. Nothing a request carries is parsed as
  content before it is verified and inside its binding's limit. A browser
  clip names its binding in a header, so its per-binding limit runs
  before the body is read at all.
- **D-6 (2026-12-16, build, a capture that repeats an active memory).**
  A forwarded message or a clip whose text a memory in the scope already
  holds is a merge under 014 B-2: no new memory, no quarantined row, no
  quarantine Decision, and the acknowledgement's state is `merged` with
  the existing memory's id. Nothing is elevated, because the scope's owner
  already asserted that text. A webhook or clip capture never sets a body
  title or media (a clip's URL and title live in provenance only), so a
  merge cannot copy outside material into an existing memory.
- **D-7 (2026-12-16, build, where things live).** The bindings, link
  codes, browser keys and attempt counters are tables in the store's
  migration list (`crates/aicortex-store/src/webhook_tables.rs`), erased
  with their scope. Attempts from a workspace no scope has bound yet are
  held in a bounded in-process map (at most 4096 identities) and attached
  to the first scope that links in that workspace, because before a link
  there is no owner to persist them for. The rate budgets are per process,
  fixed one-minute windows: per endpoint, per workspace and per identity
  for Slack, per binding for the browser. The signed routes mount outside
  the scope gate through `Api::with_signed_webhooks`, and
  `signed_webhooks_router` builds the same two for a test. The Slack
  signing secret is the manifest's `slack-signing-secret`, read through
  the kernel facade by the `webhooks` service, whose value the cell takes
  from `AICORTEX_SLACK_SIGNING_SECRET`.
- **D-8 (2026-12-17, build, a bot's message).** A Slack message a bot
  posted names a `bot_id` and no `user`. B-4 counts it as authored by
  someone other than the bound subject, so a shortcut on it lands
  quarantined with the author recorded as `bot:<bot_id>`; a message that
  names neither is malformed and refused. The AC-2 run found the gap: the
  first build refused such a message instead of quarantining it.
- **D-9 (2026-12-26, build, tests only).** Tests now hold rules that none held:
  the replay window on both sides of the clock (B-1, D-3); another interaction or
  command captures nothing (B-3); attempts before a workspace's first link are
  shown to who links it (B-2, D-7); the author and the origin of a capture are in
  its provenance (B-4, D-6); a browser binding has a budget of its own (B-7,
  D-5); deleting a binding ends it (D-2); and a client acting for itself starts
  none (B-2). No requirement changes.
- **D-10 (2026-12-26, build, test only).** A test now holds that a capture the
  gate refuses, and one it holds back, each leave one Decision under the person
  the binding names, with the reason and none of the content (013 B-9, D-6). No
  requirement changes.
- **D-11 (2026-12-26, build, test only).** The same test now holds that the key
  of a held capture's Decision names its memory, and that the key of a refused
  one names none (013 B-9). No requirement changes.

## Status

- **2026-12-16, AC-1.** Built: signed Slack slash commands and message
  shortcuts (B-1, B-3, D-3, D-5), the link-code flow (B-2, D-4), the
  trust split (B-4, D-1), browser clips over OAuth and over the signed
  fallback with the minted per-binding key (B-5, B-8, D-2), content-free
  acknowledgements (B-6), and the ceilings and budgets (B-7). Holding in
  `cargo test -p aicortex-ingest --locked --test webhook` (FR-001 to
  FR-005 and the D-6 merges). AC-2 needs a Slack app pointed at a running
  instance, which only the owner can create; `implementation` stays
  `in-progress` until that run is recorded here.
- **2026-12-17, AC-2.** Slack verified end to end against a running
  instance: the cell served on loopback with a live rauthy, reached
  through a public tunnel by a Slack app the owner created (one bot
  scope, `commands`; no events). The owner linked a Slack identity with a
  one-time code (`/aicortex link`), then a slash command and two message
  shortcuts on the owner's own messages each landed `active` as an
  `Assertion` by a `Human`, with team, channel, user and author in the
  provenance. An unsigned request through the tunnel was refused 401. The
  workspace has one member, so the other-author path (FR-003) was driven
  through the same tunnel with requests signed by the app's secret: a
  message by another user landed `quarantined`, and a bot's message
  landed `quarantined` after the D-8 fix (before it, 400).

## Verification

```verify:cli
cargo test -p aicortex-ingest --locked --test webhook
```
