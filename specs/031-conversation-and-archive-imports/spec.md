---
id: "031-conversation-and-archive-imports"
title: "Bringing a history in: chat exports, note vaults, and read-later archives"
status: approved
kind: "feature"
domain: "ingest"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: complete
risk: medium
wave: 3
depends_on:
  - "011-memory-model"
  - "012-store-schema-and-repositories"
  - "030-source-adapter-framework"
establishes:
  - "crates/aicortex-ingest/src/sources/mod.rs"
  - "crates/aicortex-ingest/src/sources/chat_export.rs"
  - "crates/aicortex-ingest/src/sources/extract.rs"
  - "crates/aicortex-ingest/rules/"
  - "crates/aicortex-ingest/testdata/extraction/"
  - "crates/aicortex-ingest/src/sources/vault.rs"
  - "crates/aicortex-ingest/src/sources/readlater.rs"
  - "crates/aicortex-ingest/src/upload.rs"
  - "crates/aicortex-ingest/tests/sources.rs"
  - "crates/aicortex-ingest/testdata/exports/"
extends:
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/Cargo.toml", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/registry.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/adapter.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/mapping.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/run.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/drive.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/lib.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/tests/adapter.rs", nature: additive }
  - { spec: "011-memory-model", unit: "crates/aicortex-types/src/provenance.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/lifecycle.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/provenance_repo.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "017-entities-and-typed-edges", unit: "apps/aicortex/src/graph_service.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "apps/aicortex/src/ingest_surface.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "apps/aicortex/src/ingest_preflight.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "apps/aicortex/tests/ingest.rs", nature: additive }
  - { spec: "015-embedding-pipeline", unit: "apps/aicortex/tests/embedding_process.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/tests/run.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-store/src/ingest_tables.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
references:
  - { unit: { kind: file, path: "specs/019-untrusted-content-boundary/spec.md" }, role: constraint }
  - { unit: { kind: file, path: "specs/025-evidence-delivery-and-token-budget/spec.md" }, role: context }
summary: >
  A memory system is worth little on day one and a great deal once it knows
  what you already said. This spec brings a user's existing history in: chat
  exports from the major assistants, a note vault on disk, a read-later
  archive (mail is spec 067), each as an adapter over the framework. A conversation
  is stored as one memory per message, linked by a shared conversation id
  and a turn number in provenance, so each turn keeps its own author and
  trust class and can be redacted or forgotten alone. The interesting work
  is not fetching, it is extracting from those turns the memories worth
  keeping, and doing it without sending the archive anywhere.
---

# 031: Imports

## 1. Purpose

Users of the predecessor built importers for every chat product, note
vault, and read-later service they used, which is the clearest signal in
its ecosystem about what people actually want from a memory store
(`openbrain://valued-capabilities`). Each was a fork; here they are five
modules over one runner.

## 2. Territory

Five adapter modules and the upload path, inside `aicortex-ingest`.

B-9 to B-11 (amended 2026-10-30, D-2) reach units other specs own only
through `extends` edges: 011's `provenance.rs` gains the optional
conversation reference, and 012's migrations and provenance repository
gain its nullable columns, its index, and the scope-predicated read of a
conversation's turns. Spec 025, if it is built first, is to add the same field
exactly as B-9 defines it; 025 is a draft, and its section 2 takes on
that obligation through its own amendment, which is reviewed separately.
Until then this sentence is a requirement on 025, not a description of
it, and FR-010 is what enforces it. This spec's build then uses it
rather than adding it again. The check is concrete: if `Provenance` in
`crates/aicortex-types/src/provenance.rs` already has a `conversation`
field and the store already has `conversation_turns`, this build adds no
field, column, index, or read, and FR-010 and FR-011 must pass against
the existing ones; otherwise this build adds them. 025 is deliberately not a `depends_on`
entry: it is a draft, and a dependency would hold this approved spec back
until 025 is approved and built, although nothing here needs 025 to
exist. It is listed under `references`, and FR-010's fixture is the
mechanical check that the two definitions agree in whichever order they
are built.

## 3. Behavior

- **B-1 (uploads are files, not URLs).** An export is uploaded to a
  scope-owned staging area, processed, and deleted on completion or
  expiry. The archive is never fetched from a third party on the user's
  behalf, so no credential for another service is stored.
- **B-2 (chat exports).** One adapter with per-product parsers for the
  common assistant export formats, each detected by content rather than by
  filename. A conversation becomes one memory per message (B-9), plus
  candidate memories for the durable content inside it (B-3). There is no
  single memory holding the whole thread (amended 2026-10-30, D-2).
- **B-3 (what a transcript yields).** The default extraction keeps
  decisions, corrections, stated preferences, and facts about people and
  projects, and discards pleasantries, restatements, and code blocks
  already in a repository. The rule set is data with a committed fixture
  corpus, and it is deterministic: a model is not required to import.
  Extraction reads one message at a time: each candidate comes from exactly
  one message, names that message's memory in `derived_from` (011 B-8), and
  so has exactly one author. A candidate does not carry the conversation
  reference itself; it reaches its conversation through the message it was
  derived from.
- **B-4 (attribution).** Every memory from a transcript records who said
  it: the user, the assistant, or a named participant. An assistant's claim
  is `Assertion` by an `Agent` actor and never becomes `Evidence` merely by
  being imported.
- **B-5 (note vault).** A directory of markdown with front matter and
  wiki-style links. Files map to memories, front matter maps to typed
  fields, links become graph edges (017), and a re-run reconciles: changed
  files supersede, deleted files expire.
- **B-6 (read-later).** Read-later items import as `Reference` memories
  with highlights as children. Mail, which this behavior also named, is
  spec 067's (D-12).
- **B-7 (progress and dry run).** Imports are the primary consumer of dry
  runs (030 B-10) and of the event stream: a ten-year archive reports
  counts per category before the user commits.
- **B-8 (locality).** Parsing, extraction, and embedding of an import all
  happen in process. An import does not enable any egress the deployment
  did not already have.

### Conversations as messages (amended 2026-10-30, D-2)

- **B-9 (one memory per message).** Every message of an imported
  conversation that has text is stored as its own memory. A message with
  no text (an attachment or tool call alone) is skipped and counted in the
  run report. `Provenance` gains `conversation: Option<ConversationRef>`,
  serialized only when present, so every existing 011 fixture round-trips
  byte-identically (011 FR-001). `ConversationRef { id: ConversationId,
  turn: u32 }`, whose wire form is the provenance key `conversation`
  holding an object with exactly the keys `id` (a string) and `turn` (an
  unsigned integer): `id` is the export's own conversation identifier, or, when
  the export has none, a derived id: the string `d:` followed by the
  lowercase hexadecimal SHA-256 of the UTF-8 bytes of the parser's
  identifier, the conversation's creation time as the export states it
  (or, if it states none, the timestamp of the first message that has
  text) in RFC 3339 UTC, and the text of the first message that has text,
  joined by a single NUL byte. The join is unambiguous: a parser
  identifier and an RFC 3339 time contain no NUL by construction, and the
  text, which may, is the last field. A conversation with no message that
  has text stores nothing and needs no id. Those inputs
  are fixed by the export, so the id is the same on every re-import of
  the same export and on a later export that still holds the
  conversation. Two conversations of one export that derive the same id
  are not merged: the second is refused, counted in the run report, and
  listed in the dry run; `turn`
  is the message's 1-based position in the export's message order,
  assigned before skipping, so a skipped message leaves a gap rather than
  renumbering the turns after it. Two message memories are turns of one
  conversation exactly when they share a scope, a source system (011 D-3),
  and a conversation id; the same id in another scope or from another
  source names a different conversation. Each message's `SourceRef`
  external id is the export's message id, or `<conversation id>/<turn>`
  when the export has none, so 030 B-4 keeps a re-import idempotent per
  message.
- **B-10 (each turn its own author).** Actor and trust class are set per
  message under B-4: an assistant turn is `Assertion` by an `Agent` actor,
  and a user turn is attributed to the user with the verdict 030 B-7 and
  the gate (013 B-7) give an export. No memory ever mixes the turns of two
  authors, so a trust class is never an average over a conversation. The
  write gate, redaction, supersession, and erasure (013, 014) act on one
  message at a time: redacting or forgetting one turn leaves every other
  turn of the conversation untouched. A message longer than 013 B-6's
  ceiling is refused by the gate like any other candidate, with its reason
  code counted in the run report and listed by turn in the dry run.
- **B-11 (rebuilding a conversation).** The store indexes the conversation
  reference by scope, source system, conversation id, and turn, and
  exposes one read, `conversation_turns(scope, source, id, turns)`, that
  returns a conversation's message memories in turn order under the same
  scope and status predicates as every other read (012, 018 B-7), so a
  quarantined, expired, or erased turn is absent from it. `turns` is a
  `TurnRange`: either `All`, or `Between { first, last }`, an inclusive
  range of turn numbers with `first <= last` (a reversed range is a typed
  error, not an empty answer). It selects by turn number, not by count, so
  a range over a gap returns fewer memories than its width; it never
  substitutes a turn from outside the range to fill one. This is the seam
  wider reads use: 025's `Window` returns the turns around a hit and its
  `Record` rebuilds the whole conversation from the shared id. This spec
  adds no route and no tool for it.

## 4. Functional requirements

- **FR-001.** Each committed export fixture imports to the recorded memory
  count, kinds, and attributions.
- **FR-002.** A re-import of the same export produces zero new memories.
- **FR-003.** A vault re-run after editing one file supersedes exactly one
  memory; after deleting one file, expires exactly one.
- **FR-004.** With the local provider configured, an import opens no
  socket.
- **FR-005.** A transcript containing the 019 injection fixture stores it
  as content and returns it only inside an envelope.
- **FR-006.** A committed export fixture of one conversation with user and
  assistant turns, one message with no text, and one message over the body
  ceiling imports to one memory per stored message, each carrying the
  conversation id and its turn, with the skipped and refused turns counted
  and the turn numbers of the others unchanged by the gaps. Every assistant
  turn is `Assertion` by an `Agent` actor, and no stored memory has more
  than one author.
- **FR-007.** Erasing one message memory of an imported conversation
  leaves every other turn's body, chunks, and embeddings intact, and
  `conversation_turns` then returns the remaining turns in order without
  the erased one. The same holds for redacting or superseding one turn.
- **FR-008.** Two fixture conversations with the same conversation id, one
  in another scope and one from another source system, never appear in
  each other's `conversation_turns`, and a re-import of the fixture
  creates no new message memory (FR-002).
- **FR-009.** Every memory fixture of 011 round-trips byte-identically
  after `conversation` is added to `Provenance`: 011's own round-trip test
  (011 FR-001) passes unchanged.
- **FR-010.** A committed fixture pins `ConversationRef`'s wire form
  (B-9): a provenance carrying a conversation reference serializes to that
  fixture byte for byte and deserializes from it, and a provenance with an
  extra, missing, or renamed key under `conversation` is refused with a
  typed error. Whichever of this spec and 025 is built second runs this
  test against the field the first one added, so a divergent definition
  fails the build rather than passing silently.
- **FR-011.** `conversation_turns` with `All` returns every `Active` turn
  in order; with `Between` over a range containing an erased turn returns
  the others in the range and nothing outside it; and with a reversed
  range returns the typed error.
- **FR-012.** For a committed export fixture whose conversations carry no
  identifier, two imports derive the same `d:` ids, each equal to the
  value recorded in the fixture, and two conversations in one fixture that
  derive the same id import as one conversation plus one refusal counted
  in the run report.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-ingest --locked --test sources` passes.
- **AC-2.** The owner's full ChatGPT export imports end to end, with the
  counts recorded in the spec's Status note (amended 2026-12-16, D-14).
- **AC-3.** `cargo test -p aicortex-types --locked` and `cargo test -p
  aicortex-store --locked` pass with the conversation reference added
  (FR-009, B-11).

## 6. Out of scope

Live capture from chat systems (032). Format-specific parsers for products
with no export, which are added as new parsers behind B-2's detection. Mail
import, which is spec 067 (D-12).

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Extraction from transcripts is
  deterministic by default rather than model-driven. An import of ten
  thousand conversations through a model is slow, expensive, non-repeatable,
  and, with a remote provider, a bulk disclosure of the user's entire
  history. A model-assisted pass is available per conversation, on request.
- **D-2 (2026-10-30, owner decision, owner-directed amendment).** Recorded
  from the owner's answer to 025 Q-1 on 2026-10-30, which assigned the
  decision to this spec: "store one memory per message. Link the messages
  with a shared conversation id and a turn number in their provenance."
  The owner's reasons, which this amendment carries: each turn has its own
  author, and a user turn and an assistant turn carry different trust
  classes, which one memory per conversation would blur; the write gate,
  redaction, erasure, and supersession all work on one memory at a time,
  so per-message storage lets one turn be redacted or forgotten without
  touching the whole chat; and wider reads stay available, because 025's
  `Window` can return the turns around a hit and its `Record` can rebuild
  the conversation from the shared id. B-2 is amended, B-3 is narrowed to
  one message per candidate, and B-9 to B-11, FR-006 to FR-012, and AC-3
  are added, with the matching Verification lines. Rejected: one `Reference` memory per thread, which was B-2's
  earlier text. Because the owner directed this amendment, this spec stays
  `status: approved`: constitution V makes approval a human act, and the
  human authority who approves this corpus decided the content of this
  amendment, so it is not a machine-authored change awaiting review.

- **D-3 (2026-11-26, build, the framework seams).** 030's candidate carried a
  kind, a title and a text, and the runner built every actor as the import
  run, so B-4, B-9 and B-10 had nowhere to say who spoke or which turn a
  message is. The additive edges are: `Candidate` gains `author` (`Run` by
  default, `User`, `Assistant`, `Participant(name)`) and `conversation`; the
  runner turns the author into the actor (an assistant is an `Agent` actor,
  every other author an `Import` actor labelled for the speaker) and never
  into a trust class, so a source cannot promote what it delivers; the digest
  covers both only when set, so every 030 item digests as before; the adapter
  context names the run's scope (`AdapterContext::in_scope`), which a
  scope-owned upload needs; and the adapter trait gains `finish`, called once
  when a real run ends, which is where an upload is deleted (only when the run
  `Completed`, so a dry run, a cancelled run and a run that stopped at its item
  budget keep the file for the next run).
- **D-4 (2026-11-26, build, chat export shapes).** Two parsers, `tree` (a
  `mapping` of nodes) and `flat` (a `messages` array), recognised by the keys
  a conversation holds. On a fork of the tree the last child is followed: it
  is the branch the user kept last, and the others are not imported. The
  parser identifier in the derived id of B-9 is `tree` or `flat`. When an
  export states neither a conversation time nor a time on the first message
  with text, the derived id uses `1970-01-01T00:00:00Z`.
- **D-5 (2026-11-26, build, uploads).** An upload is a file under
  `<staging root>/<scope id>/up-<uuid>`, at most 512 MiB, deleted when a run
  completes, by `DELETE /uploads/{id}`, or at the first staging in its scope
  after 24 hours. Its routes, `POST /uploads` and `DELETE /uploads/{id}`
  (`memory.write`), reach the API through its extension seam, as 030's run
  routes do, so `router.rs` is not edited. A run names it with the option
  `upload`. A conversation is read to at most 20,000 messages.
- **D-6 (2026-11-26, build, what the run report counts).** A message with no
  text and a conversation refused for its id (a duplicate in the export, or an
  id that is not a valid key) are delivered to the runner and counted as
  `unmapped`; a message the gate refuses is counted as `refused`, with its
  Decision and reason code in the ledger as for any capture. The report has no
  per-turn listing of either.
- **D-7 (2026-11-26, build, derivatives and the runner).** A derived candidate
  names its message's memory, which the adapter cannot know: the memory id is
  minted by the runner. The additive edge in 030's runner is `Candidate::derived`
  (`Derivation`: the external id of the parent item in the same source, and the
  `ExtractorVersion`), with `Candidate::derived_from_item`. The runner resolves
  the parent to the memory it was stored as (staged earlier in the same page's
  transaction, or committed earlier, through `ingest_item`) and writes it into
  `derived_from` with the extractor (`mapping::memory_parts_from`;
  `memory_parts` is unchanged). A derivative whose parent was not stored (the
  gate refused it, or it was unmapped) is itself counted `unmapped`; in a dry
  run a parent counts as found when an earlier item of the run or the store
  holds it, so the two agree. The chat adapter emits a derivative as its own
  item, id `<message id>#x<n>`, directly after its message, so a page never
  holds a derivative before its parent, and a re-import is idempotent per
  derivative under 030 B-4. The digest covers the derivation only when set. The
  run option `extract` (default true) turns extraction off; part 1's message
  count tests run with it off. The rule set is `rules/transcript.json`
  (version `1`): per rule a kind, the speakers it applies to, phrases a
  sentence starts with or contains at word boundaries; a sentence is dropped
  first if it starts with a pleasantry or a restatement phrase, is under four
  words or over 400 characters, or sits in a fenced code block; the first rule
  that matches keeps it, once per message, at most 12 per message. Derivatives
  carry the message's author (an assistant's remain `Assertion` by an `Agent`)
  and no conversation reference.

- **D-8 (2026-11-26, build, vault and read-later).** Uploads are files (B-1), so
  a vault is uploaded as one JSON bundle a client packs from its directory:
  `{"vault": <name>, "files": [{"path", "content", "modified"?}]}`; only `.md`
  files are notes, and a path that is absolute or climbs out with `..` is
  delivered and counted `unmapped`. A note's external id is `<vault>:<path>`,
  so a changed file supersedes through 030 B-4. Front matter (`key: value`,
  `[a, b]` and `- item` lists, no YAML library) maps to the typed fields the
  record has: `title` (else the file stem), `kind` or `type` (a memory kind
  label, else `observation`), and the time of `modified`, `created` or `date`;
  other keys are not stored. The text is the body under a `# <title>` heading
  unless it already has one. Links: `vault::WikiLinkExtractor` is a 017
  `Extractor` that proposes a `related_to` edge from the heading to each
  `[[target]]` (alias and `#section` dropped, embeds and fenced code ignored);
  the graph worker runs it, and the app's registration of it beside the
  pattern extractor is not built. Deletion: the adapter trait gains
  `reconcile`, a prefix and the external ids the source lists now; a real run
  that `Completed` expires (014's `Lifecycle::expire_ids`, added additively,
  status change only) every memory imported under the prefix and no longer
  listed, and drops its item row. A failed reconciliation fails the run and
  keeps the upload, so the next run finishes it. The run report has no
  `expired` count, and a dry run does not list expirations. Read-later: an
  export is an array or `{"items": [...]}`; an item (`id` or `url`, and a `url`
  or `title`) is a `Reference` memory of title, url and excerpt, never fetched;
  each highlight is an `Observation` naming its reference in `derived_from`
  (D-7) with extractor `read-later-highlight`. Both are `Export` sources
  attributed to the user.
- **D-9 (2026-11-30, dependency edge, landed ahead of the build under policy
  isolation).** `aicortex-ingest` takes `ring` as a normal dependency (it was
  a dev-dependency), for the SHA-256 conversation ids of B-9, and takes
  `aicortex-graph`, for the note vault's wiki links as graph edges (B-5,
  017). Both are workspace crates or already in the tree, so no third-party
  package is added, and the `aicortex-graph` edge points downward (spec 002's
  layering puts intake above understanding). This change carries only the
  manifest and the lockfile, ahead of the code that uses them (spec 044
  section 3.3). No requirement changes.
- **D-10 (2026-12-01, build, escaped source ids).** A source-supplied id
  escapes `%` as `%25` and `#` as `%23` before it becomes an external id
  (`sources::item_id`), so the suffix an adapter appends after a `#` names a
  derivative or a child that no item of the source can also name. Part 1
  (#163) stored chat message ids unescaped; the change reaches only an id
  holding `%` or `#`, and no release carried part 1, so no store holds the
  unescaped form and 030 B-4's idempotency is not broken for anyone.

- **D-11 (2026-12-11, build, the cell runs the imports).** Choices the spec
  left open when the import sources are wired into a served cell.
  - **Staging.** Uploads stage under the chassis's data directory,
    `<data_dir>/uploads`, one `Staging` shared by the upload routes and the
    registered sources, so an upload is readable by the run that names it.
    The preflight check builds the same registry from the same directory.
  - **Wiki links.** The graph worker runs one extractor,
    `pattern-and-wiki-links`, which is 017's pattern extractor followed by
    `WikiLinkExtractor`, their proposals concatenated. Its version is 2, so
    the worker re-reads memories the pattern extractor already read at
    version 1 and their wiki-link edges are proposed too (017 B-7).
  - **Expired count.** `RunCounts.expired` counts the memories a run's
    reconciliation expired. It is outside the six intake counts that sum to
    `seen`, and it is persisted in `ingest_run.expired`, an additive column
    with default 0 (migration 17), so a run report read later keeps it.
- **D-12 (2026-12-12, amendment carrying out 065 D-7; this text is pending
  the owner's ratification).** Mail leaves this spec for 067, "mail import
  over IMAPS". The authority is 065 D-7, the owner's ratified decision on
  main since #189: "mail import over IMAPS is a new spec after this one,
  depending on 031 and 065, which takes `sources/mail.rs` from 031's
  `establishes` when it is written", recommended by 065 D-2. Mail needs a
  credential (065), and 065 depends through 041, 040, 035, 034, 033 and 032
  on this spec being complete, so a mail adapter here could never land.
  `crates/aicortex-ingest/src/sources/mail.rs` leaves `establishes`, which
  067 claims; B-6 keeps read-later and names 067 for mail; out of scope
  names 067. No other requirement changes: B-6's rules for mail (the
  user's own account, a query the user supplies, no sweep, `Public` for
  anything the user did not send) are carried into 067 B-1, B-2 and B-5.
  With this, AC-2 (a real export of at least 1000 conversations) is the
  one item between this spec and `complete`.
  The spec stays `approved`: a draft spec freezes every file it establishes or extends for all other pull requests (the gate's ratification check). The owner ratifies this amendment by approving the review exception on its pull request and merging it.

- **D-13 (2026-12-14, build, a Claude export in the flat parser).** B-2
  asks for the common assistant export formats, and D-4's `flat` parser
  named only a `messages` array, so a claude.ai export, whose
  conversations hold a `chat_messages` array, was refused whole. The
  `flat` parser also recognises `chat_messages`, and a message whose
  `text` is empty reads the `text` blocks of its `content` list, joined
  by newlines; any other block (a tool call, a file) is not text. The
  parser identifier stays `flat`, so no derived id of B-9 changes. The
  fixture is `testdata/exports/claude.json`, pinned by
  `b2_a_claude_export_reads_chat_messages_and_text_blocks`.

- **D-14 (2026-12-16, owner's ruling, AC-2 is the owner's full ChatGPT
  export).** AC-2 asked for a real export of at least 1000 conversations.
  The owner's entire ChatGPT history, exported 2026-12-14, holds 179, so
  no export the owner has could meet it; the owner ruled that AC-2 accepts
  the full ChatGPT export instead. The export is private and never
  committed. It arrives as several files (`conversations-000.json`,
  `conversations-001.json`, beside a manifest, summaries and attachments);
  each conversations file is uploaded and imported as one run, and the
  runs together are the import. The summaries and the attachments are not
  read (B-9 stores text). The run is
  `ac2_the_owners_full_chatgpt_export_imports_end_to_end` in
  `tests/sources.rs`, ignored by default and pointed at the export by
  `AICORTEX_AC2_EXPORT`; it prints counts and never content.
  The owner ratifies this amendment by approving the review exception on
  its pull request and merging it.
- **D-15 (2026-12-16, build, a tree that names only parents).** The real
  ChatGPT export lists no `children` on any node: a node holds only `id`,
  `message` and `parent`, and the conversation names `current_node`. D-4's
  walk followed `children` from the root, so it read the empty root alone
  and every conversation stored nothing. When no node of a conversation
  lists `children`, the branch kept is the path from the root to
  `current_node`, which is the branch the user kept last, as D-4 intends;
  a node off that path is not imported. When nodes list `children`, D-4's
  walk is unchanged. D-5's bound counts messages, not nodes. The parser
  identifier stays `tree`, so no derived id of B-9 changes. Fixture
  `testdata/exports/tree-parents.json`, pinned by
  `d15_a_parent_only_tree_keeps_the_branch_to_its_current_node`.
- **D-16 (2026-12-26, build, defect).** B-9 counts every message with no text. A
  conversation in which no message has text was left out of the run report. Its
  messages are now counted as unmapped, like the others. Nothing of it is
  stored, as before. No requirement changes.
- **D-17 (2026-12-26, build, tests only).** Tests now hold four rules that none
  held: a run that used up its budget keeps its upload, and only one that read
  the file to the end deletes it (B-1); expiry deletes the file, at the scope's
  next upload (B-1); each named participant is an actor of their own (B-4,
  B-10); and one message yields at most the rule set's number of candidates
  (B-3). No requirement changes.

## Status

- **2026-11-26.** `implementation: in-progress`, part 1 of the build. Built:
  the framework seams (D-3), `sources/mod.rs`, the chat export adapter with
  its two parsers (B-2, B-4, B-9, B-10), the upload staging area and routes
  (B-1), the fixtures under `testdata/exports/`, and `tests/sources.rs`. FR-001
  (chat shapes only), FR-002, FR-004 (declared hosts only), FR-006, FR-007,
  FR-008 (scope half), and FR-012 hold in `cargo test -p aicortex-ingest
  --locked --test sources`. The types and store halves of B-9 and B-11 (FR-009
  to FR-011, AC-3) landed with spec 025. Not built: the deterministic
  extraction of B-3, the vault, read-later and mail adapters (B-5, B-6),
  FR-003, FR-005's envelope half (the store half holds), the other-source half
  of FR-008, the app's registration of these adapters, and AC-2, which needs a
  real export of at least 1000 conversations.

- **2026-12-01, part 2a.** Built on top of part 1: the deterministic
  extraction of B-3 (D-7, `sources/extract.rs`, `rules/transcript.json`, the
  corpus in `testdata/extraction/`). Holding in `cargo test -p aicortex-ingest
  --locked --test sources`: the corpus test, derivatives naming their message
  with one author and no conversation reference, a refused message leaving no
  derivative, and a source id shaped like a derivative's never taking its id.
  Not built: the note vault and the read-later adapter (B-5, B-6, FR-003),
  which follow as part 2b, the mail adapter (B-6; its transport, credential
  and egress grant await spec 065), FR-005's envelope half, the other-source
  half of FR-008, the app's registration of these adapters, and AC-2, which
  needs a real export of at least 1000 conversations. `implementation` stays
  `in-progress`.


- **2026-12-01, part 2b.** The note vault (B-5, FR-003, D-8) and the
  read-later adapter (B-6, D-8), registered beside the chat export by
  `Registry::register_imports`, and the reconciliation of deleted items
  (`SourceAdapter::reconcile`, 014's `Lifecycle::expire_ids`). Holding in
  `cargo test -p aicortex-ingest --locked --test sources`: vault edit
  supersedes one and delete expires one, a vault with no notes left expires
  every note, a vault reconciling only itself, wiki links as `related_to`
  edges, read-later references with highlight children, and ids that
  escaping would make too long refused and counted. Not built: the mail
  adapter (B-6; its transport, credential and egress grant await spec 065),
  FR-005's envelope half, the other-source half of FR-008, the app's
  registration of these adapters and of `WikiLinkExtractor` with the graph
  worker, an expired count in the run report, and AC-2, which needs a real
  export of at least 1000 conversations. `implementation` stays
  `in-progress`.
- **2026-12-11, part 2c.** The cell registers the chat export, vault and
  read-later sources and mounts the upload routes (D-11), the graph worker
  turns vault wiki links into `related_to` edges in a served cell, and a run
  report carries `expired`. FR-005's envelope half (an imported injection
  fixture comes back from `POST /search` only inside its envelope) and
  FR-008's other-source half hold, both in `cargo test -p aicortex-ingest
  --locked --test sources`; the cell's registry is asserted in `cargo test -p
  aicortex --locked --test ingest`. Still
  not built: the mail adapter (B-6, awaiting spec 065), and AC-2, which needs
  a real export of at least 1000 conversations. `implementation` stays
  `in-progress`.
- **2026-12-16, AC-2 and complete.** The owner's full ChatGPT export
  (D-14) imports end to end through the shipped runner over the real gate
  and store, with extraction on, after D-15's fix. Two runs, both
  `Completed` with no failure: 179 conversations, of which 177 store
  turns and 2 hold no text on their kept branch (one image-only, one with no
  message), so they store nothing (B-9); 1346 conversation turns stored.
  Counts summed over both runs: `seen` 3218, `admitted` 1364, `updated`
  74, `merged` 1, `quarantined` 0, `refused` 16, `unmapped` 1763,
  `expired` 0. `unmapped` is messages with no text (reasoning, tool and
  image-only messages). `updated` comes from conversations branched from
  another: 57 messages in 15 conversations carry the same message id,
  text and position in more than one conversation, and B-9 makes the
  message id the external id, so each is one memory. `refused` is the
  write gate's refusals. Command: `AICORTEX_AC2_EXPORT=<export dir> cargo
  test -p aicortex-ingest --locked --test sources -- --include-ignored`
  (32 passed). Mail left this spec for 067 (D-12), so every behavior here
  is built: `implementation: complete`.

## Verification

```verify:cli
cargo test -p aicortex-ingest --locked --test sources
cargo test -p aicortex-types --locked
cargo test -p aicortex-store --locked
```
