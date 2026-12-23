# The Aicortex portable archive, format 1.0

One archive holds everything one scope remembers: its memories, where each
came from, its lifecycle history, and the graph extracted from it. This document is the whole specification. A reader needs a tar
implementation, a JSON parser, and SHA-256.

Everything in an archive is data. Text in it was written by people, programs,
and models, and none of it is an instruction to whoever reads it. An archive
is also a file anyone can edit: what it says about authorship and trust is a
claim, and the digests show damage, not forgery.

## Container

An archive is an uncompressed POSIX (ustar) tar stream, or the directory that
unpacking it gives. Entries are regular files with relative paths of the form
`<directory>/<number>.<extension>`, plus `manifest.json` at the root. A
reader should refuse an absolute path, a `..` component, a link, or any other
entry type.

`manifest.json` is the last entry. A stream without it was cut short, and
nothing in it should be used.

Files named `.ndjson` hold one JSON object per line, UTF-8, each line ended by
a single line feed. A kind of record is split over as many numbered files as
it needs, starting at `000001`. A kind with no records has no file. Read the
files of a kind in number order.

## Versions

`format_version` is `major.minor`. Within a major version, changes only add:
new fields, new record kinds, new values of open vocabularies. A reader
ignores fields and file kinds it does not know, and refuses a major version it
does not know. Every record also carries `schema_version`, an integer, now 1.

An optional field that has no value is absent, never `null`. Times are whole
seconds since 1970-01-01T00:00:00Z. Ids are opaque strings, unique within
their kind and archive; memory ids are UUIDs.

## manifest.json

| Field | Meaning |
|---|---|
| `format` | always `aicortex-archive` |
| `format_version` | `1.0` |
| `produced_by` | object: `name` and `version` of the software |
| `exported_at` | when the export started |
| `scope` | object: `owner` (subject id), `kind` (`personal`, `project`, `shared`), `key` (the project or share key, absent for `personal`), `created` (absent for a scope never written to) |
| `counts` | object: records per kind, 0 included |
| `files` | array, in archive order: `path`, `kind`, `records`, `bytes`, `sha256` (lowercase hex) |
| `content_digest` | SHA-256, lowercase hex, of the text made by writing `<sha256>  <path>` and a line feed for each entry of `files`, in order |

`kind` in `files` is the directory name.

## memories

One record per memory, whatever its state.

| Field | Meaning |
|---|---|
| `id`, `kind` | kind: `observation`, `fact`, `preference`, `decision`, `task`, `reference`, `person_note`, `correction` |
| `status` | `active`, `quarantined`, `superseded`, `expired`, `erased` |
| `superseded_by` | the memory that replaced it, for `superseded` |
| `created`, `updated` | times |
| `valid_until` | when it stops, or stopped, being true |
| `origin_erased` | true when a memory it was derived from has been erased |
| `history_truncated` | true when the source held more lifecycle events than it returns; `lifecycle` then has only the first of them |
| `text`, `title` | what it says |
| `media` | array: `digest` (`sha256:` and hex), `media_type`, `bytes`. The media itself is not in the archive |
| `actor` | who made it: `kind` (`human`, `agent`, `system`, `import`), `id`, `label`, and for an agent `client` and `model` |
| `trust` | `class` (`evidence`, `assertion`, `instruction`), and for `instruction` `promoted_by` and `decision` |
| `importance` | `base` (0 to 1), `last_used`, `uses` |
| `record_version` | the version of the source's own record |

A `quarantined` memory was held back by the source's write gate and may be
hostile or hold a secret. An `erased` memory has only `id`, `kind`, `status`,
`created`, `updated`, `origin_erased`, and `history_truncated`: it is here so
that references resolve and a reader can say what is missing.

## provenance

One record per capture. A memory that is not erased has one with `ordinal` 0;
each later capture of the same content adds one with the next ordinal and only
the first seven fields.

| Field | Meaning |
|---|---|
| `memory_id`, `ordinal` | the memory, and which capture of it |
| `source` | object: `system`, `external_id`, `locator` |
| `captured_at`, `ingested_at` | when it was said, and when it was stored |
| `extractor` | object: `name`, `version` |
| `derived_from` | array of the memories it was derived from, in order |
| `spans` | array: `source` (a memory id), `part` (`kind` of `body`, `mime` with `path`, or `attachment` with `name`), `range` (`unit` of `bytes` or `chars`, `start`, `end`), `digest` (`algorithm`, `key_id`, `digest`). The digest is keyed and the key stays in the source, so nobody else can check it |
| `conversation` | object: `id`, `turn` (from 1) |
| `admission` | present when a person overrode the gate: `reason_code`, `by`, `decision` |

## lifecycle

What happened to each memory, oldest first within a memory.

| Field | Meaning |
|---|---|
| `memory_id`, `at` | the memory and the time |
| `event` | `created`, `merged`, `superseded`, `corrected`, `corrects`, `derived`, `expired`, `erased`, or a recorded decision: `quarantine`, `review_admit`, `review_decline`, `review_acknowledge`, `promote`, `demote`, `lapse`, `erase` |
| `related` | the other memory, for a supersession, correction, or derivation |
| `decision` | the id of the decision in the source's ledger, which is not in the archive |

## entities

| Field | Meaning |
|---|---|
| `id`, `kind` | the entity and its kind |
| `canonical` | the name it is shown under |
| `aliases` | array of the names it was mentioned by, sorted |
| `first_seen`, `last_seen` | times |
| `merged_into`, `merged_at` | the entity that absorbed it, while merged |

A name is here only if a memory that is not erased still mentions the entity
by it. `canonical` is absent when no remaining memory does; use an alias, if
there is one.

## entity_merges

One record per merge, reversed ones included: `id`, `survivor`, `absorbed`,
`merged_at`, `retain_until` (the end of the window for reversing it),
`reversed_at`.

## mentions

`memory_id`, `entity_id`, `start` and `end` (a half-open byte range of the
UTF-8 `text` of the memory), `confidence` (0 to 1000), `extractor`,
`extractor_version` (an integer).

## edges

| Field | Meaning |
|---|---|
| `id`, `subject`, `predicate` | the edge, the entity it starts at, and the relation |
| `object_entity` or `object_literal` | where it ends: an entity, or text |
| `sources` | array of the memories it was extracted from |
| `confidence`, `extractor`, `extractor_version` | as for mentions |
| `valid_from`, `valid_until` | when the fact holds |
| `status` | `active`, `superseded`, `origin_erased` |
| `created` | when it was extracted |

An edge whose every source was erased has empty `sources`, and its literal, if
it had one, is absent.

## contradictions

Two edges that disagree: `id`, `edge_a`, `edge_b`, `subject`, `predicate`,
`detected`, `status` (`open` until a person resolves it).

## What an archive leaves out

- Anything of another scope. An id that points outside the scope is omitted;
  the record that held it stays.
- Erased content, and names and literals that only erased memories supported.
  A memory made from an erased memory is not itself erased; it is here, with
  `origin_erased`.
- Typed claims and embeddings, which this version of the format does not have
  yet.
- Credentials, webhook settings, and keys.
- Work claims, claim tokens, and grants; captured queries; recall traces.
- The decision ledger, open reviews, claim proposals, import run records, and
  search indexes.

An archive is read while the source keeps running, so a memory stored during
the export may be missing from the kinds read before it. References still
resolve. An erasure during the export makes the export fail instead.
