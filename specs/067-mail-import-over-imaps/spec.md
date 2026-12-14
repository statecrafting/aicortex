---
id: "067-mail-import-over-imaps"
title: "Mail import over IMAPS: the user's own account, a query the user supplies, quarantined by default"
status: draft
kind: feature
domain: ingest
created: "2026-12-12"
authors: ["Bartek Kus"]
implementation: pending
risk: high
wave: 3
depends_on:
  - "031-conversation-and-archive-imports"
  - "065-source-credentials"
summary: >
  Spec 031 B-6 names mail as an import source, and spec 065 D-2 and D-7 place
  it in a spec of its own after the credential store, because mail needs a
  secret 031 cannot hold and 065 depends, through 041, on 031 being complete.
  This spec takes the mail adapter from 031: a source adapter over the 030
  framework that reads the user's own mailbox over IMAPS with an app password
  held by 065, runs only the search query the user supplies, maps each
  message to a memory with its thread as conversation provenance, treats
  every message the user did not send as a `Public` source that lands
  quarantined, and reaches only a host the repository manifest declares.
establishes:
  - "crates/aicortex-ingest/src/sources/mail.rs"
  - "crates/aicortex-ingest/tests/mail.rs"
  - "crates/aicortex-ingest/testdata/mail/"
# RESTORE ON APPROVAL. While this spec is a draft it claims no existing
# file: the gate refuses any change to a path whose owner is a draft
# (scripts/statecraft/gate.sh ratified(); `extends` counts as ownership),
# so these edges would freeze 010's and 031's files for every other pull
# request. The change that flips `status` to `approved` MUST restore them
# as live `extends` entries, verbatim:
#   extends:
#     - { spec: "031-conversation-and-archive-imports", unit: "crates/aicortex-ingest/src/sources/mod.rs", nature: additive }
#     - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/manifest.toml", nature: additive }
#     - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
# The `establishes` entries above name files that do not exist yet and
# freeze nothing; they stay live.
supersedes:
  - { spec: "031-conversation-and-archive-imports", scope: partial, unit: "crates/aicortex-ingest/src/sources/mail.rs", note: "065 D-7: mail import over IMAPS is its own spec and takes this file from 031" }
references:
  - { unit: { kind: file, path: "specs/031-conversation-and-archive-imports/spec.md" }, role: context }
  - { unit: { kind: file, path: "specs/065-source-credentials/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/041-privacy-and-egress-boundary/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/030-source-adapter-framework/spec.md" }, role: constraint }
---

# 067: Mail import over IMAPS

## 1. Purpose

Spec 031 B-6 imports mail "through the user's own authenticated account
with a query the user supplies, never a full mailbox sweep by default", and
treats it as a `Public` source in the sense of 030 B-7 for anything the user
did not send. Reading an account elsewhere needs a credential, which 065
holds, and an outbound connection, which 041 governs. 031 cannot depend on
065 without a cycle through 041, 040 and 035, so on 2026-12-12 the owner
directed that mail leave 031 for this spec (065 D-2, D-7; 031 D-12).

Mail is the riskiest import: it is mostly written by other people, it is
the commonest carrier of injected instructions, and the account behind it
is the user's. Everything below follows from treating it that way.

## 2. Territory

`crates/aicortex-ingest/src/sources/mail.rs` (the adapter, taken from
031 by a partial `supersedes` of that one unit, as 065 D-7 directs), its
tests in `tests/mail.rs`, and recorded IMAP
sessions and messages under `testdata/mail/`. Additive edges: registering
the adapter in `sources/mod.rs` (031), declaring the IMAPS hosts in the
cell's manifest and composing the adapter in the cell (010). The
credential, its seal and its routes are 065's; the runner, cursor, pacing,
dry run and trust defaults are 030's; the gate is 013's.

## 3. Behavior

- **B-1 (the user's own account).** The adapter connects to one IMAPS host
  (port 993, TLS from the first byte; no STARTTLS and no plaintext IMAP),
  logs in with the account name from the run's configuration and the
  secret 065 opens for the run (065 B-5), and reads read-only (`EXAMINE`,
  never `SELECT`). It MUST NOT set a flag, move, delete, or append.
- **B-2 (the user's query, never a sweep).** A run names one mailbox and one
  search the user supplies. A run without a query is refused at
  configuration time with `mail_query_required`. The adapter MUST NOT
  enumerate other mailboxes or widen the search. A run fetches at most
  `max_messages` (default 500, ceiling 5000) per run; the cursor (030) holds
  the mailbox's `UIDVALIDITY` and the highest UID imported, so the next run
  continues and a changed `UIDVALIDITY` restarts the cursor with a warning
  in the run report.
- **B-3 (declared hosts only).** The host is one of the IMAPS hosts the
  repository manifest declares, each with a comment naming this spec and
  041 B-2, selected by configuration (065 D-3). A host outside the list is
  refused before any socket opens. The connection is rahi's governed
  `net.connect` egress (rahi spec 059, D-1): the manifest grants the host
  pattern with `constraints.protocol = "imaps"` and `constraints.port =
  993` (manifest schema 1.1.0), and `Governed<Egress>::connect` admits the
  request before DNS, resolves once, pins the address (refusing loopback
  and link-local; `allow_private` stays off), and returns a TLS stream
  verified against the declared host. The adapter opens no socket of its
  own.
- **B-4 (what a message becomes).** Each message maps to one memory: the
  plain-text body (the `text/plain` part, or the `text/html` part reduced
  to text with no script, style or link targets), the subject as the
  title, and provenance naming the source, the mailbox, the UID and the
  `Message-ID`. The thread (`Message-ID`, `In-Reply-To`, `References`) maps
  to 031 B-9's conversation provenance, one conversation per thread root.
  Attachments are not imported; the memory lists their names and sizes.
  Headers other than these are not stored.
- **B-5 (trust).** A header is not evidence of authorship: `From` is
  written by whoever sent the message and is trivially forged. Trust
  therefore follows where the message lives, never what it claims. A run
  over the mailbox the user designates as their sent mail (the server's
  `\Sent` special-use mailbox, RFC 6154, or one the user names) admits
  its messages as 030 B-7's `Export`, because only the account holder's
  own client places mail there. Every message read from any other mailbox
  is `Public` and lands quarantined by default (030 FR-005), whatever its
  `From` says. The gate (013) makes the final call. Recalled mail is
  framed as untrusted on every path (019), as every memory is.
- **B-6 (dry run).** A dry run (030 B-10) reports the count of matching
  messages and their total size without fetching a body and without
  opening the credential when the server needs no login for that count;
  otherwise it opens the credential for that run only and still fetches no
  body.
- **B-7 (failure is reported, not retried blind).** An authentication
  failure ends the run with `mail_auth_failed` and is not retried; a
  transient network failure is retried under 030's pacing; a malformed
  message is skipped and counted, never fatal to the run.

## 4. Functional requirements

- **FR-001.** The IMAP session sits behind a transport trait, so the tests
  drive the adapter over recorded sessions in `testdata/mail/` with no
  network and no real account.
- **FR-002.** A run against a recorded session issues `EXAMINE`, never
  `SELECT`, `STORE`, `COPY`, `MOVE`, `EXPUNGE`, or `APPEND` (asserted on the
  transport's command log).
- **FR-003.** A run without a query is refused; a run never issues `LIST`
  or a search other than the configured one.
- **FR-004.** A host not declared in the manifest is refused before the
  transport is asked to connect.
- **FR-005.** A message in a non-sent mailbox lands quarantined even when its
  `From` is the account's own address, and a message in the designated sent
  mailbox admits as `Export`.
- **FR-006.** An injection fixture message comes back from `POST /search`
  only inside its envelope (031 FR-005's rule for this source).
- **FR-007.** The cursor resumes from the highest UID, and a changed
  `UIDVALIDITY` restarts it and says so in the run report.
- **FR-008.** The credential's plaintext appears in no log line, run
  report, event, memory, or Decision produced by a run (065 B-2, B-7).

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-ingest --locked --test mail` passes.
- **AC-2.** A run against a real IMAPS account of the owner's, with an app
  password stored through 065's routes and a query the owner supplies,
  imports the matching messages, quarantines the ones the owner did not
  send, and a second run imports nothing new.

## 6. Out of scope

Sending mail, any write to the mailbox, OAuth to a mail provider (an app
password is what 065 holds), attachments as memories, POP3, plaintext IMAP
or STARTTLS, a mail host not declared in the manifest (a free host waits
for a rahi manifest overlay, 065 D-3), and scheduling recurring runs (030).

## 7. Resolved decisions

- **D-1 (2026-12-12; open, for the approving owner: the egress capability
  for a non-HTTP protocol).** rahi's `http.egress` admits a host and hands
  back a `Permit` whose transport the caller owns; spending that on a raw
  TLS socket would make the manifest say less than the cell does
  (constitution XV, 041 B-2). Recommended: rahi spec 059
  (governed-tls-connect, statecrafting/rahi#231), whose `net.connect` kind
  declares host, port and protocol and returns the verified TLS stream
  itself, as B-3 describes. 059 is a rahi draft awaiting the owner's
  approval, not built or released; this spec is not buildable until a rahi
  release carries it and the workspace pins that release (a 066-style
  adoption). The chassis is consumed, never forked, so the capability is
  rahi's. Rejected: stretching an `http.egress` grant over IMAPS, which the
  AI review of this draft flagged as a bypass of the governed facade, and
  opening a socket without any permit, which 041 forbids.
- **D-2 (2026-12-12; open, for the approving owner: the IMAP and MIME
  crates).** Recommended: `async-imap` over the `tokio-rustls` and `rustls`
  already in the lock file, and `mail-parser` for MIME, each added under
  `[workspace.dependencies]` in a pull request of its own (spec 044
  section 3.3) with its `deny.toml` review. Rejected: a hand-written IMAP
  client, which is a protocol implementation this repository has no reason
  to own.
- **D-3 (2026-12-12; open: which mailbox is the user's own).** Recommended:
  the server's `\Sent` special-use mailbox (RFC 6154) by default, or one
  the user names in the run's configuration; B-5 trusts placement, not
  headers. Rejected: a configured list of own `From` addresses, which a
  forged header defeats (the AI review of this draft found it), and
  checking DKIM, SPF or DMARC results, which the receiving server records
  in headers this adapter cannot authenticate either.

## Verification

```verify:cli
cargo test -p aicortex-ingest --locked --test mail
```
