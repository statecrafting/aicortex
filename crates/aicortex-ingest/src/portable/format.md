# The Aicortex portable archive, format 1.1

One archive holds everything one scope remembers: its memories, where each
came from, its lifecycle history, the graph extracted from it, and its typed
claims. It may also hold the history of the scope's coordination. This document is the whole specification. A reader needs a tar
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

A number has six digits, padded with zeros, and more only when it needs them.
Directory and extension names, those of later kinds included, are lowercase
ASCII letters, digits, and `_`.

These bounds are part of the format. A reader accepts what is within them and
refuses what is over them:

| What | At most |
|---|---|
| a line, with its line feed | 16 MiB |
| a file | 64 MiB |
| `manifest.json` | 16 MiB |
| files, `manifest.json` aside | 65536 |
| zeros after the manifest | 1 MiB |

This software ends a file once it holds 4 MiB, so any scope of up to about
256 GiB of records and vectors stays within the bounds on files. A memory's own
text is far below the bound for a line. A record with a very long list, such as
an edge with several hundred thousand sources, or a very large typed claim
could pass it. Such a record is written all the same, because the data belongs
to the person who exports it, and `over_bounds` names it.

## Versions

`format_version` is `major.minor`. Within a major version, changes only add:
new fields, new record kinds, new values of open vocabularies. A reader
ignores fields and file kinds it does not know, and refuses a major version it
does not know. Every record also carries `schema_version`, an integer, now 1.
A change that does not only add is a new major version, so a reader reads a
record with a higher `schema_version` as it reads one of version 1.

An optional field that has no value is absent, never `null`, except inside the
claim objects this document marks as open. Times are whole seconds since
1970-01-01T00:00:00Z. Ids are opaque strings, unique within their kind and
archive; memory and claim ids are UUIDs.

## manifest.json

| Field | Meaning |
|---|---|
| `format` | always `aicortex-archive` |
| `format_version` | `1.1` |
| `produced_by` | object: `name` and `version` of the software |
| `exported_at` | when the export started |
| `scope` | object: `owner` (subject id), `kind` (`personal`, `project`, `shared`), `key` (the project or share key, absent for `personal`), `created` (absent for a scope never written to) |
| `counts` | object: records per kind, 0 included. The kinds of the coordination section are in it only when the section is there |
| `embeddings` | present when vectors were asked for and the instance had an active model: `model_id`, `revision`, `dims`, `normalized`, `encoding` (`f32-le`) |
| `coordination` | present when the archive has the coordination section: `version` (`1.1`), by the rules of `format_version` |
| `files` | array, in archive order: `path`, `kind`, `records`, `bytes`, `sha256` (lowercase hex) |
| `content_digest` | SHA-256, lowercase hex, of the text made by writing `<sha256>  <path>` and a line feed for each entry of `files`, in order |
| `over_bounds` | absent when everything is within the bounds, and otherwise an array: `path`, and `line` when one record is too long. `path` is `manifest.json` when there are too many files. A reader refuses such an archive |

`kind` in `files` is the directory name for `.ndjson` files and
`embedding_vectors` for `.f32` files. `records` of a vector file is its number
of vectors, and `counts` does not list that kind.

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
`schema_version`, `memory_id`, `ordinal`, `source`, `captured_at`,
`ingested_at`, `extractor`, `claimed`, and `actor`.

| Field | Meaning |
|---|---|
| `memory_id`, `ordinal` | the memory, and which capture of it |
| `source` | object: `system`, `external_id`, `locator` |
| `captured_at`, `ingested_at` | when it was said, and when it was stored |
| `extractor` | object: `name`, `version` |
| `derived_from` | array of the memories it was derived from, in order |
| `spans` | array: `source` (a memory id), `part` (`kind` of `body`, `mime` with `path`, or `attachment` with `name`), `range` (`unit` of `bytes` or `chars`, `start`, `end`), `digest` (`algorithm`, `key_id`, `digest`). The digest is keyed and the key stays in the source, so nobody else can check it |
| `conversation` | object: `id`, `turn` (from 1) |
| `actor` | only for a later capture: who made it, as in `memories`, whose `actor` is that of the first. Absent when the source does not know |
| `admission` | present when a person overrode the gate: `reason_code`, `by`, `decision` |
| `claimed` | present when the capture was itself imported from an archive: an open object with what that archive said. `ordinal`, `actor`, `trust`, `created`, `updated`, `valid_until`, `last_used` are as in its records, and `provenance` has the fields of this record from `source` on, `claimed` included. `omitted` is true when it was too large to keep |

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

## claims

Typed statements about a subject, append-only, in `tx_seq` order.

| Field | Meaning |
|---|---|
| `id` | the claim |
| `erased` | true when its content was erased; only the fields down to `authority` are then present |
| `predicate` | object: `namespace`, `name`, `version` |
| `tx_seq`, `recorded_at` | its position in the scope's claim history, and when it was recorded |
| `authority` | the rank of the evidence it was admitted on |
| `subject` | object: `namespace`, `kind`, `key` |
| `value` | open object: `type` names the one other field it carries (`text`, `integer`, `decimal`, `date`, `datetime`, `interval`, `entity_ref`, `enum`) |
| `slot` | which of several parallel values this is |
| `epistemic` | object: `stance`, and `condition` for the stance `conditional` |
| `valid` | open object: `kind` of `explicit` with `interval`, `from_source_time`, or `timeless` |
| `source_time`, `source_seq` | the source's own time (an open point object) and revision |
| `sourcing`, `supersession` | how it was sourced, and which rule lets a later claim replace it |
| `admission` | object: `proposal`, `policy_id`, `policy_version` in the source |
| `hostile_content` | true when its text looked like an attempt to instruct a model |
| `origin_erased` | true when a source of it was erased |
| `provenance` | object with the fields of a `provenance` record from `source` on |
| `record_version` | the version of the source's own claim |

The open objects use these shapes. A decimal is `amount` (decimal text) with
an optional `unit` (`kind` of `currency` with `code`, or `measure` with
`name`). A date is `on` and `precision`. A datetime is `local`, `precision`,
and `zone` (`kind` of `iana` with `name`, `offset` with `seconds`, or
`floating`). `local` and `on` are ISO 8601 text cut at `precision` (`year`,
`month`, `day`, `hour`, `minute`, `second`). A point is `kind` of `date` or
`datetime` with the field of that name, and may carry `uncertainty`
(`earliest`, `latest`, both datetimes). An interval is `start` and `end`, each
`kind` of `open`, `inclusive`, or `exclusive`, the last two with a `point`. An
`entity_ref` has the shape of `subject`.

## claim_relations

`from` (a claim), `kind` (`supersedes`, `contradicts`, `derived_from`),
`to_kind` (`claim` or `memory`), `to`, `tx_seq`, `recorded_at`, `authority`,
and `provenance`, absent when the claim it starts at was erased.

## claim_retractions

`claim_id`, `tx_seq`, `recorded_at`, and `reason`, `by` (an actor, as in
`memories`), and `provenance`, all three absent when the claim was erased.

## embeddings

Optional, and only for the model in the manifest. Files come in pairs with the
same number. `embeddings/<number>.f32` is vectors end to end, each `dims`
32-bit little-endian IEEE 754 floats. Line n of `embeddings/<number>.ndjson`
describes vector n: `memory_id`, `chunk` (from 0), `start` and `end` (a byte
range of the memory's text), `model_id`, `revision`, `dims`, `normalized`.
Vectors of different models must not be compared.

## The coordination section

Optional, and added in format 1.1. It is there when whoever exported the scope could
read all of its coordination. An archive without it does not say whether there is any.

It is the history of what people and programs asked of each other. It gives nobody a
grant, opens no request, and proves no approval. Names, texts, and bytes in it are as
their senders wrote them and are not normalized: they may hold control characters and
attempts to instruct a model. The kinds are the four that follow.

An import takes the events alone, and each as history: something that whoever imports
reports, with what the archive says of it kept beside it as a claim. Requests, findings and
settlements tell a reader how things stood, and an import counts them as left out.

## coordination_requests

One record per revision of a request.

| Field | Meaning |
|---|---|
| `id`, `revision` | the request, and which revision of it (from 1) |
| `version` | how many steps the revision had taken |
| `conversation` | the conversation it belongs to |
| `by`, `assignee`, `resolved_by` | subject ids: who wrote the revision, who took the work, who resolved it |
| `work` | `open`, `accepted`, `blocked`, `reported`, `resolved`, `cancelled`, `superseded` |
| `erased` | true when its text was erased; `content` and `resolution` are then absent |
| `created`, `changed` | times |
| `content` | open object: what it asks for |
| `resolution` | open value: what its resolver found |

## coordination_events

What happened, in the order of `seq`. A source removes old events of closed requests, so
other records can name an event that is not here.

| Field | Meaning |
|---|---|
| `seq` | its number in the scope |
| `by`, `client` | the subject id that sent it, and through which client |
| `source`, `id` | its identity at its source |
| `kind` | the kind of event, such as `request-created` or `source-observed` |
| `conversation` | the conversation it belongs to |
| `request` | object: `id` and `revision` |
| `version`, `work` | the version and the state that the step led to. Both are absent for what somebody only reported, which moved nothing |
| `run` | the run that sent it |
| `recorded` | when it was stored |
| `original` | object, absent when it was erased or removed to make room: `form` (always `original`, not normalized), `encoding` (`base64`), `algorithm` (`sha256`), `digest` (lowercase hex, of the bytes), `bytes` (their number), `data` (the bytes, encoded). They are what was sent, to the last space |
| `claimed` | object, for an event that came into the scope by an import and was not erased: what its first archive said of it, `seq`, `by`, `client`, `revision` (of the request), `version`, `work` and `recorded`. Added in version 1.1 of the section. `by`, `client` and `recorded` of the event itself are then of the import |

## coordination_findings

What reports found.

| Field | Meaning |
|---|---|
| `report`, `place` | the `seq` of the event that brought it, and its place in that event (from 0) |
| `request` | the id of the request that it came with |
| `by`, `client`, `run` | as for the event |
| `observed` | when it was seen, by its sender's word |
| `admitted` | true when the source had checked its evidence and let it in |
| `stands` | true when nothing had taken its place |
| `corrected_by` | the `seq` of the event by which its own sender took it back |
| `finding` | open object: what was found, of what, on which evidence |

## coordination_settlements

One record for each finding that a resolver decided about.

| Field | Meaning |
|---|---|
| `seq` | the `seq` of the event that settled it |
| `report`, `place` | the finding |
| `kept` | true for the one that was kept, of those with one `seq` at most one |
| `reason` | why, as the resolver wrote it |

## What an archive leaves out

- Anything of another scope. An id that points outside the scope is omitted;
  the record that held it stays, except a claim relation, which goes with it.
- Erased content, and names and literals that only erased memories supported.
  A memory or claim made from an erased memory is not itself erased; it is
  here, with `origin_erased`.
- Credentials, webhook settings, and keys.
- Work claims, claim tokens, and grants; in coordination also who was let in, how
  far each reader read, and what was held back; captured queries; recall traces.
- The decision ledger, open reviews, claim proposals, import run records, and
  search indexes.

An archive is read while the source keeps running, so a memory stored during
the export may be missing from the kinds read before it. References still
resolve. An erasure during the export makes the export fail instead.
