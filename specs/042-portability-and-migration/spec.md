---
id: "042-portability-and-migration"
title: "Portability: a documented export anyone can read, and an import path off the system this replaces"
status: approved
kind: "feature"
domain: "ingest"
created: "2026-09-03"
authors: ["Bartek Kus"]
implementation: in-progress
risk: medium
wave: 4
depends_on:
  - "041-privacy-and-egress-boundary"
establishes:
  - "crates/aicortex-ingest/src/portable/mod.rs"
  - "crates/aicortex-ingest/src/portable/export.rs"
  - "crates/aicortex-ingest/src/portable/claims.rs"
  - "crates/aicortex-ingest/src/portable/vectors.rs"
  - "crates/aicortex-ingest/src/portable/read.rs"
  - "crates/aicortex-ingest/src/portable/route.rs"
  - "crates/aicortex-ingest/src/portable/import.rs"
  - "crates/aicortex-ingest/src/portable/import_graph.rs"
  - "crates/aicortex-ingest/src/portable/import_route.rs"
  - "crates/aicortex-ingest/src/portable/format.md"
  - "crates/aicortex-ingest/src/sources/openbrain.rs"
  - "crates/aicortex-ingest/tests/export_route.rs"
  - "crates/aicortex-ingest/tests/import_route.rs"
  - "crates/aicortex-ingest/tests/portable.rs"
  - "crates/aicortex-ingest/tests/portable/read.rs"
  - "crates/aicortex-ingest/tests/portable/import.rs"
  - "crates/aicortex-ingest/tests/portable/import_edges.rs"
  - "crates/aicortex-ingest/tests/portable/import_graph.rs"
  - "crates/aicortex-store/src/import_tables.rs"
  - "crates/aicortex-store/tests/import_tables.rs"
extends:
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/registry.rs", nature: additive }
  - { spec: "020-http-api-and-scopes", unit: "crates/aicortex-api/src/router.rs", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "Cargo.toml", nature: additive }
  - { spec: "010-chassis-adoption-and-workspace", unit: "apps/aicortex/src/cell.rs", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/Cargo.toml", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/lib.rs", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/src/audit.rs", nature: additive }
  - { spec: "024-decision-and-audit-references", unit: "crates/aicortex-store/src/decision_ref.rs", nature: additive }
  - { spec: "001-agentic-harness", unit: "spec-spine.toml", nature: additive }
  - { spec: "030-source-adapter-framework", unit: "crates/aicortex-ingest/src/drive.rs", nature: additive }
  - { spec: "017-entities-and-typed-edges", unit: "apps/aicortex/src/graph_service.rs", nature: additive }
  - { spec: "034-curation-workers", unit: "crates/aicortex-store/src/curation_tables.rs", nature: additive }
  - { spec: "031-conversation-and-archive-imports", unit: "crates/aicortex-ingest/src/upload.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/migrations.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/src/lib.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "crates/aicortex-store/tests/schema.rs", nature: additive }
  - { spec: "012-store-schema-and-repositories", unit: "apps/aicortex/tests/migrate.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/src/erasure.rs", nature: additive }
  - { spec: "014-memory-lifecycle-and-erasure", unit: "crates/aicortex-store/tests/erasure.rs", nature: additive }
  - { spec: "017-entities-and-typed-edges", unit: "crates/aicortex-graph/src/worker.rs", nature: additive }
  - { spec: "017-entities-and-typed-edges", unit: "crates/aicortex-graph/tests/worker.rs", nature: additive }
summary: >
  A memory store that cannot be left is a hostage situation, and a product
  whose pitch is ownership has to prove it. Export writes a documented,
  self-describing archive of a scope: memories, provenance, entities, edges,
  lifecycle history, and optionally embeddings, in a format specified here
  and readable without this software. Import reads it back. The same
  machinery carries the migration path off the system this product replaces,
  as an ordinary source adapter reading a user's own data at their request.
---

# 042: Portability

## 1. Purpose

Two audiences need this. A user deciding whether to trust this product with
ten years of history needs to see the exit before the entrance. And a user
of the predecessor needs a way across, which is also the most credible
argument this product can make to the people best positioned to evaluate
it.

## 2. Territory

The portable format, its reader and writer, and the migration adapter,
inside `aicortex-ingest`.

## 3. Behavior

- **B-1 (the format).** A directory or tar archive with a versioned
  `manifest.json` (format version, produced-by, scope descriptor, counts,
  content digest), newline-delimited JSON files for memories, provenance,
  entities, edges, mentions, lifecycle events, and typed claim history (050
  to 052; D-5), and an optional
  `embeddings/` directory of raw vectors with their model descriptor. The
  format is specified in `format.md` in enough detail to be implemented by
  someone with no access to this code.
- **B-2 (self-describing and stable).** Every record carries its schema
  version. The format is additive within a major version; a reader ignores
  unknown fields and refuses an unknown major version with a clear message.
- **B-3 (export).** `POST /scopes/{id}/export` runs as a job with progress
  on the event stream, streams the archive to the caller, and never includes
  another scope's data. Writing to configured object storage is a later
  addition, not part of the first build (D-6). Embeddings are
  optional because they are large and reproducible.
- **B-4 (import; amended 2026-12-22, D-2, D-3).** Import is a dedicated
  importer, not a source adapter, because an adapter cannot carry a graph or
  a lifecycle state. It keeps dedup, provenance, resumability, and the gate:
  every memory passes the gate before it is stored. Memories arrive with
  their original timestamps and an `Import` actor (B-8), and provenance
  records the original source, the original actor as the archive states it,
  and the import.
- **B-5 (round trip; amended 2026-12-27, D-44).** Export then import into an empty scope reproduces
  the memory set, the graph, and the lifecycle states exactly, with new
  local ids and a mapping table recorded in the import run. The exceptions
  are these and no others (D-4): an erased memory, whose content is gone; a
  memory the target's gate refuses or quarantines; a ledger decision
  reference, which belongs to the source instance; history the source had
  already truncated, which the archive marks as truncated; the actor, the
  trust class, and the name of an extractor, which B-8 and D-33 set; a name or
  a literal that no surviving memory states; a vector, which is computed again;
  what was erased in the target scope, and what derives from it; a memory that
  names an extractor the target keeps for its own curators (D-43); a typed
  claim (D-40); and a record that is invalid or over a limit of the format.
  The actor, the trust class and the extractor's name are set for every memory.
  Each of the others is reported by the import, or is absent from the archive by
  the rules of `format.md`.
- **B-6 (the migration adapter).** `openbrain.rs` reads a user's own data
  from a predecessor deployment they control, over its public HTTP surface,
  with credentials the user supplies for their own instance. It maps rows
  to candidates: content, timestamps, and whatever metadata is present,
  with anything unrecognized preserved verbatim in provenance rather than
  discarded. Embeddings are not carried across, because the model differs;
  memories re-embed locally on arrival.
- **B-7 (clean room).** The adapter is written from the observed public
  HTTP surface, not from that system's source, per 000 §6. Its fixtures are
  recorded responses, and a comment at the top of the module states this.
- **B-8 (trust on migration).** Imported memories arrive as `Assertion` by
  an `Import` actor and never as `Instruction`, regardless of what they
  were. Promotion is a human act in this system (023).
- **B-9 (no lock-in in the other direction).** Export is available to any
  principal with `memory.read` on the scope, is not rate limited beyond the
  general limits, and requires no support request.

## 4. Functional requirements

- **FR-001.** Export then import into an empty scope reproduces counts,
  bodies, timestamps, graph structure, and lifecycle states, keeps each
  original actor in provenance, and reports every memory B-5 excepts.
- **FR-002.** A third-party reader written against `format.md` alone
  parses the archive, asserted by a test that uses only the documented
  fields.
- **FR-003.** An archive with a bumped major version is refused with a
  clear message; one with an unknown minor field imports.
- **FR-004.** The migration adapter maps the recorded fixture responses to
  the expected memories, preserving unrecognized metadata in provenance.
- **FR-005.** Migrated memories are `Assertion` by `Import` and are
  re-embedded under the active local model.
- **FR-006.** An export contains no data from another scope, asserted over
  a two-scope fixture.

## 5. Acceptance criteria

- **AC-1.** `cargo test -p aicortex-ingest --locked --test portable`
  passes.
- **AC-2.** A real migration of at least 1000 rows from a predecessor
  instance completes, with the counts recorded in the spec's Status note.

## 6. Out of scope

Importing from competing commercial memory products, which is a later
adapter if there is demand. Continuous synchronization with another store,
which would create two authorities.

## 7. Resolved decisions

- **D-1 (2026-09-03, this spec).** Embeddings are optional in the export
  and are not carried in the migration. They are large, model-specific, and
  cheaply regenerated locally; carrying them would tie an archive to one
  model forever.
- **D-2 (2026-12-22, amendment, the owner's decision of 2026-12-22).** Every import
  carries an `Import` actor, as B-8 says; B-4 had said original actors. An
  archive is a file anyone can edit, so what it says about authorship is kept
  in provenance as a claim and is never the live actor.
- **D-3 (2026-12-22, amendment, the owner's decision of 2026-12-22).** Import is a
  dedicated importer that still goes through the gate. B-4 had made it a 030
  source adapter, whose candidates carry no status and no graph, so B-5 could
  not be met. B-6's migration adapter stays a source adapter.
- **D-4 (2026-12-22, amendment, the owner's decision of 2026-12-22).** B-5's "exactly"
  names its exceptions, and FR-001 follows.
- **D-5 (2026-12-22, amendment, the owner's decision of 2026-12-22).** The archive
  includes typed claim history. It is the user's content, and an export
  without it would not be the whole exit section 1 promises. Live
  coordination state (035 B-9) and captured queries (041 B-11) stay out.
- **D-6 (2026-12-22, amendment, the owner's decision of 2026-12-22).** The first build
  streams to the caller only. Object storage would put a readable export
  beside encrypted backups and needs its own design.
- **D-7 (2026-12-22, build).** The dependency check 048 D-2 asks for, made
  before 041 is complete. 042's only declared dependency is 041, and it is
  ordering-only: 041 adds the `/api/v1/status` route and tests, and otherwise
  freezes files others own, and no behavior, requirement, or criterion here
  names a route, type, table, or report that 041 adds. What 041 asks of B-6, a declared host that fails at boot (its
  B-3), is already on the default branch, in the registration check of
  `crates/aicortex-ingest/src/registry.rs`. Through 041 this spec reaches 040
  and 035, which are also not built. Nothing here names evaluation,
  curation, or work claims; two rules reach it from outside, 035 B-9 (no
  claim, token, or grant in an archive) and 041 B-11 (no captured query in
  one), and both are exclusions that an export naming the tables it reads
  meets before those tables exist. This spec stays `in-progress` until 041
  completes and AC-2 has its evidence.
- **D-8 (2026-12-22, build).** The container is a tar stream, written with
  the `tar` crate. B-1 allows a directory or a tar archive; B-3 streams to
  the caller, and one HTTP body needs one stream. An unpacked archive is the
  directory form. The crate is already locked through the chassis's
  `rahi-ops`, and the importer must read untrusted archives, which is not a
  parser to write by hand. The crate also gains `aicortex-claims`, which it
  sits above, to read stored claim history.
- **D-9 (2026-12-22, build).** How an archive is laid out. A file header in
  tar states its length first, so a kind of record is cut into numbered files
  of about 4 MiB and the writer never holds more than one per kind. Counts
  and digests are known last, so `manifest.json` is the last entry, and an
  archive without it is incomplete. The content digest covers the list of
  file digests. Bytes depend on the store, the options, and the export time
  alone. Lifecycle events come from 024's `history`, whose signature widens
  from the store handle to the read-only `ReadStore` and changes nothing
  else; the archive marks a memory whose history that read truncated.
- **D-10 (2026-12-22, build).** What erasure means for an archive. An erased
  memory is a record of its id, kind, state, and times, so references resolve
  and an importer can report it (B-5). Erasure (014, 017) removes mentions
  and keeps entity names, aliases, and edge literals, which quote the erased
  text; the archive writes a name only while a memory that is not erased
  still says it, and a literal only while its edge has such a source.
  Memories derived from an erased one stay, marked, as in 014 B-8. Reads go
  through the leader, and an erasure that commits during an export fails the
  export before its manifest.
- **D-11 (2026-12-22, build).** An id that names a memory of another scope is
  left out of the record that holds it, as 012 B-9 makes it unreachable. A
  quarantined memory is exported with its state, because B-5 reproduces
  states and the content is the owner's; `format.md` warns the reader. The
  archive also leaves out import runs, open reviews, recall traces, webhook
  settings, and keys.
- **D-12 (2026-12-22, build).** Claims and vectors in an archive. Typed claim
  history is claims, relations, and retractions (D-5); proposals and
  admission evidence stay behind, and a claim keeps the ids of its proposal
  and policy. An erased claim is a record of its place, and its retraction's
  reason and actor and its relations' provenance are left out,
  whether or not the store has cleared them. A relation to something outside the scope is
  left out whole. Vectors are an option, off by default (B-3), and are those
  of the active model only, as raw little-endian `f32` files beside the lines
  that name their model.
- **D-13 (2026-12-22, build).** The archive's specification,
  `crates/aicortex-ingest/src/portable/format.md`, is a hashed input in
  `spec-spine.toml`, since an edit to it changes a contract others implement.
  The entry lands ahead of the file (spec 044 section 3.3).
- **D-14 (2026-12-23, build).** Reading is two passes. The manifest is last,
  so the first pass reads the whole stream and yields no record; only its
  success gives the value that reads records. The second pass needs a
  seekable copy, reads one kind in file number and line order, checks each
  file against its verified digest before using it, and resumes from a file
  number and line. A position holds for archives of one `content_digest`.
  The reader takes the tar form; an unpacked directory is not read.
- **D-15 (2026-12-23, build).** What the reader refuses where `format.md` is
  silent or says "should". Entries are read without long-name or PAX
  processing, so those headers are refused as not plain files. A path is the
  manifest or `<directory>/<number>.<extension>`; a file of an unknown
  directory or extension is a later kind, verified against the manifest and
  otherwise ignored, and any other path is refused. Only zeros may follow the
  manifest. Line, file, manifest, file count, and trailer are bounded, and
  the bounds are part of the format. The writer splits files far below them.
  A record over the bound for a line is still written, because an export must
  never be withheld, and the manifest's `over_bounds` names it, so a person
  learns at export time that the archive will not import.
- **D-16 (2026-12-23, build).** A record with a `schema_version` above 1 in a
  known major is read as one of version 1, unknown fields ignored, because B-2
  makes a major additive. A record without a version from 1 on is refused.
- **D-17 (2026-12-23, build).** An import is known by its scope and the
  archive's `content_digest`. Its position, its mapping, and its report are
  tables, and every transaction checks that the recorded position is the one
  it started from. The mapping goes from archive, record kind, and original id
  to local id, and says whether the import made the row or found it here. The
  kind lets the graph and typed claims, which are imported later, use it.
- **D-18 (2026-12-23, build).** The mapping is content-bearing for erasure: an
  original id names what was erased. Erasing a memory removes its mapping and
  its report lines; erasing a scope removes those and the runs, which stops an
  import under way.
- **D-19 (2026-12-23, build).** An import does not bring back what was erased
  here. Erasure leaves a marker per mapped memory, a digest of the scope and
  the original id, and holds for every archive with that id. After a whole
  scope is erased, those markers are all that is left of its imports: no run,
  mapping, or report line. The digest is plain SHA-256, not keyed, because an
  erasure destroys the scope's keys and the marker must outlive it. Ids this
  software makes are UUIDv7, with 74 random bits, and cannot be guessed; ids
  another tool wrote into an archive are as hard to guess as it made them, and
  a right guess reveals only that this id was once imported. The original id
  cannot be read out of it, though whoever already has the id can test for
  it; that is needed to refuse it. The tombstone of a local id does the same
  for an archive exported from this scope. Such a memory is
  withheld and reported, also after the erasure of the whole scope, and there
  is no override. The same archive can be imported into another scope. A
  memory derived from one that was erased here is marked as in 014 B-8.
- **D-20 (2026-12-23, build).** Where claims live. The live source is
  `aicortex-archive`, with the original id and the archive's digest. What the
  archive says of actor, trust, source, times, and admission is JSON in
  `memory_source.claimed`, on the capture it belongs to, which erasure already
  removes. 011's provenance type is unchanged. An export writes it as the
  optional field `claimed`, so the original actor survives a second move. A
  claim over 64 KiB is left out and reported.
- **D-21 (2026-12-23, build).** Migration 24 is not declared additive (046
  B-2): an older binary would erase a memory and leave its mapping, with no
  marker. A mapping whose memory is erased or gone therefore counts as a
  marker: every import withholds that memory and reports it, so what such an
  erasure costs is that the original id stays in the mapping.
- **D-22 (2026-12-23, build).** An import runs in four phases: memories, their
  provenance, supersession, lifecycle references. References resolve only
  after every memory has its new id, so their order in the archive does not
  matter. A repeated call goes on after the last commit, a second importer
  stops with a conflict, and a finished import changes nothing. The graph,
  typed claims, vectors, and the route are not imported yet.
- **D-23 (2026-12-23, build).** The gate and the states. The importer is a
  registered adapter to the gate, as 030 treats an export; a memory the
  archive calls quarantined is offered as asserted, so that this instance's
  gate holds it itself, with its own Decision. The archive can neither lift a
  quarantine nor carry an approval: its admission and promotion are claims.
  States other than quarantine apply only to a row the import made and the
  gate admitted. A memory whose content the scope already has is merged (014
  B-2) and keeps the state it has here. A superseded memory is stored as
  expired, in the same transaction, until its successor is linked, so it is
  never recalled as current; one whose successor was not imported, or would
  close a circle, stays expired and is reported. What the gate holds back
  brings nothing into a memory that is already here: as in 032 D-6 its title
  and media are left out and no quarantine Decision is made, and it is
  reported. An imported record is written field by field as the store writes
  its own, because a later merge or supersession compares it as text.
- **D-24 (2026-12-23, build).** Times are kept unless impossible. None but
  `valid_until` may be after the import, `updated` is not before `created`,
  and `valid_until` ends with the year 9999. A time that breaks this is moved
  to the nearest one that does not, the original stays in the claim, and the
  memory is reported. The time of ingestion of a first capture is the import's.
- **D-25 (2026-12-23, build).** What the reader does not check. Of two records
  with one id the first counts. Content on an erased record is not read. A
  reference to a memory that was not imported, to itself, or to no id is left
  out, never invented. Provenance may come in any order and with any ordinal;
  a repeated ordinal is dropped, and later captures take the next free place.
  A record about an unknown memory is dropped. A record with an unknown state
  or kind, no text, or an invalid field is not imported. Each is reported by
  original id, or by file and line when the id is not a UUID, since such an id
  could be anything. No error or report repeats content. A memory is marked
  as in 014 B-8 when any memory its origin names was erased here, by
  derivation or by a span, also when the reference itself is not kept.
  What a cascading erasure removed is D-36.
- **D-26 (2026-12-23, build).** A memory's row, its claims, its mapping, its
  outbox work, and any Decision commit together. A transaction takes records
  until the next would pass 1 MiB of statements. Per memory, 4096 parents and
  64 KiB of spans are kept, so that an origin fits by itself, and more is
  reported. The note for memories without provenance is one statement of
  constant size over the whole import. An extractor or a conversation that is
  not valid is reported and stays in the claim only.
  One transaction must fit the engine's log entry, which takes 8388518 bytes.
  The largest is a merge, which carries the memory's record twice. A test reads
  its size from the engine's log: 1302133 bytes for a record with an origin at
  every limit, and 2164567 bytes for the largest record there can be, because
  the store takes no value above 1 MiB. The test asserts that it stays under a
  third of the limit.
- **D-27 (2026-12-23, build).** An import has six more phases after those of
  D-22: the entities by id, the mentions, the entities by name, the merges, the
  edges, the contradictions. Only after these is it finished. This replaces what
  D-22 says of the graph. Typed claims, vectors, and the route are not imported
  yet. The graph is derived, so a memory must say what the archive says of it:
  one this import stored, not erased and not held back. A memory that was here
  before supports nothing, because the archive brings nothing into it (D-23). A
  mention without support is dropped. An edge keeps the sources that support it,
  and is dropped without any. Each is reported, as erased here when a memory it
  names was. What a person admits later gets its graph from this instance's own
  extraction.
- **D-28 (2026-12-23, build).** A name is content, so the archive only selects
  names and never supplies one. The names of an entity are what its mentions
  point at in the stored text, or for a concept the target of the wiki link
  they point at (017 B-11, 031 B-5). Those of a merged entity may be what mentions of its survivor
  point at, because 017 records them there. A name the archive gives and no
  text says is left out; an entity without any name is dropped with its
  mentions. The literal of an edge must be in the text of each source that is
  kept. The export finds a name in a wiki link of a concept too.
- **D-29 (2026-12-23, build).** Each name is resolved by 017's own resolver. An
  entity all of whose names are unknown here is made. One all of whose names
  mean one entity here is that entity, which gets the mentions and spellings
  that resolve to it already. In any other case the archive would give an
  entity of this scope a new name, or join two, so the entity and its mentions
  are left out and reported as ambiguous. Extraction here reads the memories
  itself. Two entities the archive keeps apart stay apart, also when they
  share a name.
- **D-30 (2026-12-23, build).** A merge is made only between two entities this
  import made, when the merge and the entity agree, neither is merged, and the
  absorbed one has absorbed none, as 017 requires. So there is no circle, no
  chain, and nothing outside the scope. Its window for reversal is at most
  017's. A merge that is not made is reported, and the two stay apart. An import
  that a build without this phase finished makes its merges when it is called
  again; what it reported or left out before stays so. The same holds for the
  edges.
- **D-31 (2026-12-23, build).** What an import reads from a memory is stored
  only if no memory of the scope was erased since. Otherwise the transaction
  stops with a conflict, and the next call goes on.
- **D-32 (2026-12-23, build).** Limits: a name or literal has 512 bytes, an
  entity 256 names, and a memory 500 mentions, as in 017, and an edge 4096
  sources. More is reported. The ids of
  the graph can be any text, so an id that is neither a UUID nor of this
  software's own form is stored as its digest and reported by file and line.
  Local ids are derived from the scope, the archive, and the original id.
  Times follow D-24.
- **D-33 (2026-12-23, build; settled by D-44).** The most careful choice is
  built. The extractor of an imported row is stored as `archive:` and its
  name, or `archive:unnamed` when that is not one word, so no archive can
  claim to be this instance's extractor or a person. B-5 excepts the actor,
  and this is read as one. The alternative keeps the name as it is and needs
  another place for the origin. Extraction here still reads every imported
  memory, after the import is finished or was not called for a day, because an
  archive cannot vouch that its graph is complete. The cost is one extraction
  per memory; the alternative trusts the archive's graph.
- **D-34 (2026-12-23, build).** The ground for importing an archive's graph;
  the import itself is D-27 to D-33. (1) The export
  counts a name as said when a wiki link of a concept holds it, as 017 B-11
  does, and not only when a mention is exactly the name. (2) 017's scheduler
  does not extract a memory that an unfinished import stored, for a day after
  the import was last called: a name extracted first would count as known here
  before the archive's own graph is read. (3) The import tables keep what an
  original id of the graph became, and for a merged entity what it waits for.
  They give the text at a mention only for a memory the same import stored that
  is neither erased nor held back, and a transaction can be made to stop if a
  memory of the scope was erased since the text was read. The import of D-27
  uses them.
- **D-35 (2026-12-24, build).** An edge whose fact is already active here adds
  its sources to that edge. A new active edge is checked against the others as
  017 B-10 does, and at most 100 contradictions are recorded for it; the
  archive's own open ones are added when their edges disagree here. A
  contradiction that a person resolved there is a decision of the source: it is
  reported, and if the edges disagree here it is open here. An edge is stored
  with the extractor version the archive gives, but at most the version this
  instance runs, and a lowered one is reported. 017 B-7 compares versions without
  the extractor's name, so a higher one would outlast this instance's own
  extraction; with this bound the next version supersedes it as it does an edge
  made here. A lower one is superseded by the first extraction of its memory
  here.
  A source of an active edge must also mention both its ends, as every source of
  an edge of 017 does, or it is dropped (D-27); that holds for a fact already
  active here too. A superseded edge is only history, and a later extraction may
  have replaced the mentions it was made from, so its sources are kept without
  them. An edge does not end before it begins: such an end is moved to the
  beginning and reported (D-24).
- **D-36 (2026-12-24, build).** What an import does after a cascade, which 014
  D-23 leaves to this spec. A memory derived from one that a cascading erasure
  removed is not imported. The import learns of an origin only after it stored
  the memory, so it removes the memory again, by the erasure of 014 with its
  receipt and Decision, and reports it as erased here. That holds in any order
  of records, for a cascade between two calls, and through any number of
  derivations. As in 014 D-23 only derivation counts: a memory that names an
  erased one by a span is marked (D-25).
  - Only a memory this import stored is judged. One that was here before is
    merged and derives nothing. The removal cascades, though, so it takes what
    was derived here from the removed memory since, also when this import did
    not store that; the first erasure would have taken it too. If that is more
    than one cascade reaches, the memory alone is removed and the others are
    marked.
  - The marker of D-19 names the Decision of the cascading erasure
    (`cascaded_by`, migration 27), and the removal's Decision names it in turn.
    An archive of this scope names a memory by its id here, and the receipt
    says whether that erasure cascaded.
  - What is read of an origin holds only while no memory of the scope is
    erased. Otherwise the transaction stops with a conflict, and the next call
    goes on.
  - A marker from before migration 27, or left by an older binary, does not say
    whether its erasure cascaded, and nothing can tell: the mapping to the id
    in the receipt was removed with the memory. What an archive derives from
    such a memory is marked and kept. The import reports it as `unresolved`,
    and it carries `origin_erased`.
  - Settled by D-44: whom the Decision of such a removal names. Built is the
    principal who imports, with the reason `cascaded_origin` and the erasure it
    follows, because that principal's import carries it out. The alternative is
    the subject of that earlier erasure, who decided it but did not act now.
- **D-37 (2026-12-24, build).** This instance's own extraction can make an
  entity of a name after the import looked the name up (D-29) and before the
  import stores its entity. The import's transaction then stops with a conflict,
  and the next call finds the entity, so the name has one. 017 D-14 has the same
  rule for the extraction. Entities that the same archive keeps apart still stay
  apart.
- **D-38 (2026-12-24, build).** The export route, where B-3 and B-9 are silent.
  - The `{id}` of the path is `personal`, `project:<key>`, or `shared:<key>`,
    always of the caller: 020 D-4 names a scope by its kind and key, and no
    route gives out an internal id. A scope of someone else cannot be written
    down, so nothing tells one from a scope that holds nothing.
  - The answer is the archive itself. `x-aicortex-export` carries the id under
    which `GET /events` reports `running`, every 16 MiB again, then `completed`
    or `failed`.
  - An export that fails before its first bytes answers with its error. A later
    failure breaks the response off, so a client sees an incomplete download;
    there is no manifest either. The body ends cleanly only when the export has
    said that it is complete, so this holds however late the client reads on.
  - A subject has at most 4 exports under way on a node, the number of streams
    the chassis allows an identity; the next one gets a 429. This build reads
    that as one of the general limits B-9 names. An export whose reader takes
    nothing for 5 minutes ends, so its place comes free.
  - The limit, the reader that stops, and the broken-off download are tested by
    `d38_an_export_ends_with_its_reader_and_a_failed_one_breaks_off` in
    `tests/export_route.rs`. The test says itself when a reader has waited too
    long, so its result does not depend on how fast it runs.
- **D-39 (2026-12-24, build; settled and built by D-43).** Was open: the route
  for an import and who may use it. B-4 describes the import and names neither.
  - Proposed: `POST /scopes/{id}/import` with the id of a file staged through
    031's `POST /uploads`, because the import reads the archive twice (D-14).
    Progress and report as for a run of 030.
  - Who: only the owner of a scope can reach it today (020 D-4), so the
    question is what a client that acts for the owner must hold. An import
    writes, and it can also remove: under D-36 it removes a memory it stored,
    with what was derived from that memory here. Proposed is that the token
    carries both `memory.write` and `memory.delete`. The alternative is
    `memory.write` alone, which would let a client remove memories in this one
    case without the permission to delete. When a later spec grants others
    access to a scope, importing stays with its owner until that spec decides.
  - Proposed for the owner, with the route: an import does not accept a
    provenance that names an extractor the cell keeps for its own curators
    (`curate.digest` today, 034 D-31). Search and the curators know a digest by
    that name alone, so a memory that only claims it would be treated as one.
    - The import does not store such a memory; it is left out.
    - A digest that another cell wrote carries the same name and is left out the
      same way. Little is lost: such a digest holds only counts, and ids that
      mean nothing in this cell.
    - The report counts every memory left out for this reason under
      `reserved_extractor`, and under nothing else. `refused` keeps its one
      meaning, that this cell's gate refused the content. A claimed curator name
      is therefore visible in the report as `reserved_extractor`, which is the
      count to watch for it.
- **D-40 (2026-12-24, build).** An archive with vectors is imported, and the
  vectors are ignored and counted in the report. They are not carried across
  (D-1), and the memories are embedded again by the active local model
  (FR-005). Typed claims are left out and counted the same way for now: 051
  assigns an authority from evidence and never takes one that is supplied, so
  what an imported claim is worth here is open, for the owner.
- **D-41 (2026-12-24, build).** B-3 streams the archive to the caller, and the
  streamed body of axum takes a type that implements `futures-core`'s trait. It
  becomes a direct dependency of `aicortex-ingest`. The chassis's edge and axum
  already lock it, so nothing new is pulled in. The entry lands ahead of the
  route (spec 044 section 3.3).
- **D-42 (2026-12-26, build, tests only).** Three rules had no test and now
  have one: an export fails when a claim of its scope is erased while it runs,
  and an erasure in another scope does not stop it; the route exports vectors
  only when the request asks for them (B-3); and an export reports `running`
  again after 16 MiB (D-38). No code changes.
- **D-43 (2026-12-27, build, on the owner's decision of 2026-12-27).** The route
  for an import, as D-39 proposed it.
  - **Two permissions.** `POST /scopes/{id}/import` asks for `memory.write` and
    `memory.delete`, and each is refused by the chassis's own gate. Only the
    owner of a scope reaches it (020 D-4).
  - **The archive is an upload** of 031, named by `upload_id` and staged for the
    same scope. It is read to its end before the answer. One that is not whole
    or not of the format is refused with 422, and nothing of it is used.
  - **The answer** is 202 with the archive's content digest, which names the
    import, and with how many vectors and typed claims are left out (D-40).
    `GET /events` reports `running`, then `completed` or `failed`.
    `GET /scopes/{id}/import/{archive}` (`memory.read`) answers what is stored,
    what was merged, and each note with its count. It says `stopped` when the
    import is not finished and this node does not run it. It does not list the
    records of a note yet.
  - **An import that stops** keeps what it committed and its upload, and the
    same request goes on from there. One that completes deletes its upload. A
    subject has one import at a time on a node; the next is answered 409.
  - **A reserved extractor.** A memory whose provenance names an extractor of
    this instance's curators, `curate.digest` or `curate.atomize` today, is
    never stored: the import reads the provenance first. It is noted as
    `reserved_extractor` and as nothing else.
- **D-44 (2026-12-27, amendment, the owner's decision of 2026-12-27).** B-5 lists
  every exception. Three open questions are settled as built: an extractor's
  name keeps its `archive:` prefix and every imported memory is extracted again
  (D-33), and the Decision of a removal under D-36 names the person who
  imports. For typed claims (D-40) it is decided that each one waits for a
  review, and that an archive's word is the lowest rank of evidence. That is
  not built; until it is, they are left out and counted.
- **D-45 (2026-12-27, amendment, the owner's decision of 2026-12-27).** The parts
  that the atomizer split a memory into are left out of an import and counted, as
  built: their provenance names `curate.atomize`, a reserved extractor (D-43).

## Verification

```verify:cli
cargo test -p aicortex-ingest --locked --test portable
```
