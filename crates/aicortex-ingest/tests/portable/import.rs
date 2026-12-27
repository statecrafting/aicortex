//! The importer of memories (spec 042 B-4, B-5, B-8, FR-001, FR-003, FR-005,
//! D-22 to D-26): what a real export becomes, and what an archive written to
//! do harm does not.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

use aicortex_ingest::portable::Kind;
use aicortex_ingest::portable::import::{
    Destination, ImportError, ImportReport, Note, SOURCE_SYSTEM, import,
};
use aicortex_ingest::portable::read::verify;
use aicortex_store::{
    Counters, ImportPosition, ImportRepo, MAX_NOTED_ROWS, MemoryRepo, NotedRecord,
};
use aicortex_types::{
    ActorKind, ContentDigest, ConversationId, ConversationRef, Hex, MediaDigest, MediaRef, Memory,
    PartLocator, SourceSpan, SpanRange, SpanUnit, Status,
};

use super::reading::{Files, file, good, ndjson};
use super::*;

pub(super) const NOW: u64 = T0 + 10_000;

/// A copy of an archive that can be read `loads` files far.
struct Cut {
    inner: Cursor<Vec<u8>>,
    loads: usize,
}

impl Read for Cut {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        self.inner.read(into)
    }
}

impl Seek for Cut {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.loads = self
            .loads
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("cut"))?;
        self.inner.seek(to)
    }
}

pub(super) async fn read_from(
    node: &Node,
    scope: &Scope,
    bytes: &[u8],
    loads: usize,
) -> Result<ImportReport, ImportError> {
    // Before the memories are in, each call first looks through the provenance
    // (D-43). That is not counted, so a call of one file gets one file on.
    let archive = verify(bytes).unwrap();
    let repo = ImportRepo::new(scope, &archive.manifest().content_digest);
    let at = repo.position(&node.handle()).await.unwrap();
    let mut looked = 0;
    if at.is_none_or(|at| at.phase == 0) {
        let files = archive.manifest().files.iter();
        looked = files
            .filter(|file| file.path.starts_with("provenance/"))
            .count();
    }
    let loads = loads.saturating_add(looked);
    let inner = Cursor::new(bytes.to_vec());
    read_through(node, scope, bytes, Cut { inner, loads }).await
}

/// Import `bytes` as `source` gives them.
pub(super) async fn read_through(
    node: &Node,
    scope: &Scope,
    bytes: &[u8],
    mut source: impl Read + Seek + Send,
) -> Result<ImportReport, ImportError> {
    let archive = verify(bytes).unwrap();
    let (gate, now) = (Gate::standard(), UnixSeconds::new(NOW));
    let store = node.handle();
    import(
        &store,
        &gate,
        &archive,
        &mut source,
        Destination {
            scope,
            principal: &scope.owner,
            extractor_version: PatternExtractor::VERSION,
        },
        now,
    )
    .await
}

pub(super) async fn take(node: &Node, scope: &Scope, bytes: &[u8]) -> ImportReport {
    read_from(node, scope, bytes, usize::MAX).await.unwrap()
}

/// D-40: an archive with vectors and typed claims is imported without them,
/// and the report says how many there were, also when it is asked again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vectors_and_typed_claims_are_left_out_and_counted() {
    let node = node().await;
    let (alice, bob) = (scope("alice"), scope("bob"));
    let source = capture(&node, parts(&alice, "Booked as PNR-ONE.")).await;
    let booked = claim(&node, &alice, 1, "PNR-ONE", Some(source)).await;
    claim(&node, &alice, 2, "PNR-TWO", None).await;
    relate(&node, &alice, booked, source).await;
    retract(&node, &alice, booked, "cancelled").await;
    node.exec(
        "INSERT INTO embedding_model (model_id, revision, dims, normalized, first_seen, active)
         VALUES ('a-model', 2, 2, 1, 1, 1)",
        vec![],
    )
    .await;
    let row = vec![
        Value::from(&ScopeId::of(&alice)),
        Value::from(source.to_string()),
        Value::Blob(vec![0; 8]),
    ];
    for sql in [
        "INSERT INTO chunk SELECT 'chunk', ?1, ?2, 2, 0, 0, 5 WHERE ?3 IS NOT NULL",
        "INSERT INTO embedding VALUES (?1, ?2, 'a-model', 2, 0, 2, 1, ?3, 1)",
    ] {
        node.exec(sql, row.clone()).await;
    }
    let options = ExportOptions {
        embeddings: true,
        ..ExportOptions::default()
    };
    let bytes = bytes_of(&node, &alice, options).await;
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(report.stored, 1);
    let left_out = BTreeMap::from([
        (Kind::ClaimRelations, 1),
        (Kind::ClaimRetractions, 1),
        (Kind::Claims, 2),
        (Kind::Embeddings, 1),
    ]);
    assert_eq!(report.left_out, left_out);
    assert_eq!(take(&node, &bob, &bytes).await, report);
    for sql in [
        "SELECT COUNT(*) AS count FROM embedding WHERE scope_id = ?1",
        "SELECT COUNT(*) AS count FROM claim_history WHERE scope_id = ?1",
        "SELECT COUNT(*) AS count FROM claim_proposal WHERE scope_id = ?1",
    ] {
        let found = node.count(sql, vec![Value::from(&ScopeId::of(&bob))]);
        assert_eq!(found.await, 0, "{sql}");
    }

    let plain = bytes_of(&node, &bob, ExportOptions::default()).await;
    let report = take(&node, &scope("carol"), &plain).await;
    assert_eq!(report.left_out, BTreeMap::new());
    node.shutdown().await;
}

/// The notes of a report, as (label, records, occurrences).
pub(super) fn notes(report: &ImportReport) -> Vec<(&'static str, u64, u64)> {
    let each = report.notes.iter();
    each.map(|(note, noted)| (note.label(), noted.records, noted.occurrences))
        .collect()
}

/// The records that carry a note.
pub(super) async fn noted(
    node: &Node,
    scope: &Scope,
    report: &ImportReport,
    note: Note,
) -> Vec<String> {
    let repo = ImportRepo::new(scope, &report.archive);
    let store = node.handle();
    let rows: Vec<NotedRecord> = repo
        .noted(&store, note.label(), None, MAX_NOTED_ROWS)
        .await
        .unwrap();
    rows.into_iter().map(|row| row.record).collect()
}

/// The one live memory with this text.
pub(super) async fn said(node: &Node, scope: &Scope, text: &str) -> Memory {
    let mut found = node.memories(scope).await;
    found.retain(|memory| memory.body.text == text);
    assert_eq!(found.len(), 1, "{text}");
    found.remove(0)
}

async fn rows(node: &Node, scope: &Scope, table: &str) -> u64 {
    let sql: &'static str = match table {
        "map" => "SELECT COUNT(*) AS count FROM import_map WHERE scope_id = ?1",
        "note" => "SELECT COUNT(*) AS count FROM import_note WHERE scope_id = ?1",
        "run" => "SELECT COUNT(*) AS count FROM import_run WHERE scope_id = ?1",
        "source" => "SELECT COUNT(*) AS count FROM memory_source WHERE scope_id = ?1",
        "marker" => "SELECT COUNT(*) AS count FROM import_erased WHERE scope_id = ?1",
        other => panic!("{other}"),
    };
    node.count(sql, vec![Value::from(&ScopeId::of(scope))])
        .await
}

pub(super) fn uuid(number: u32) -> String {
    format!("00000000-0000-7000-8000-{number:012}")
}

/// A memory of a hand-written archive.
pub(super) fn record(number: u32, text: &str) -> Json {
    json!({"schema_version": 1, "id": uuid(number), "kind": "fact", "status": "active",
        "created": T0, "updated": T0, "origin_erased": false, "history_truncated": false,
        "text": text})
}

pub(super) fn with(mut record: Json, fields: Json) -> Json {
    for (name, value) in fields.as_object().unwrap() {
        record[name] = value.clone();
    }
    record
}

pub(super) fn origin_of(number: u32, ordinal: u32) -> Json {
    json!({"schema_version": 1, "memory_id": uuid(number), "ordinal": ordinal,
        "source": {"system": "notes"}, "captured_at": T0, "ingested_at": T0})
}

fn event(number: u32, event: &str) -> Json {
    json!({"schema_version": 1, "memory_id": uuid(number), "event": event, "at": T0})
}

fn archive(memories: &[Json], provenance: &[Json], lifecycle: &[Json]) -> Vec<u8> {
    archive_of(&[
        ("provenance", provenance),
        ("lifecycle", lifecycle),
        ("memories", memories),
    ])
}

pub(super) fn archive_of(kinds: &[(&str, &[Json])]) -> Vec<u8> {
    let mut files: Files = Vec::new();
    for (kind, records) in kinds {
        if !records.is_empty() {
            files.push(file(&format!("{kind}/000001.ndjson"), ndjson(records)));
        }
    }
    good(&files)
}

fn supersession(node: &Node, scope: &Scope, old: MemoryId, new: MemoryId) -> impl Future + Send {
    let (store, scope) = (node.handle(), scope.clone());
    async move {
        let mut txn = TxnBuilder::new();
        Lifecycle::new()
            .supersede(&store, &mut txn, &scope, old, new, at(40))
            .await
            .unwrap();
        store.txn(txn.into_statements()).await.unwrap();
    }
}

/// An export with every state, exported from `alice`.
async fn full_scope(node: &Node, alice: &Scope) -> (Vec<u8>, BTreeMap<&'static str, MemoryId>) {
    let mut ids = BTreeMap::new();
    let mut agent = parts(alice, "Dana works at Acme.");
    agent.actor = Actor::agent(
        ActorId::new("assistant").unwrap(),
        AgentOrigin {
            client: Some("editor".to_owned()),
            model: None,
        },
    );
    let digest = MediaDigest::parse(format!("sha256:{}", "a".repeat(64))).unwrap();
    agent.body = agent
        .body
        .with_title("Dana")
        .with_media(MediaRef::new(digest, "image/png").unwrap().with_bytes(9));
    agent.importance = Importance::new(0.75, at(3), 4).unwrap();
    agent.provenance = agent
        .provenance
        .in_conversation(ConversationRef::new(ConversationId::new("chat-1").unwrap(), 2).unwrap());
    let mut again = agent.clone();
    ids.insert("active", capture(node, agent).await);
    again.id = MemoryId::now_v7();
    again.provenance = Provenance::captured(
        SourceRef::new(SourceSystem::new("chat").unwrap()).with_external_id("m-7"),
        at(20),
        at(21),
    );
    capture(node, again).await;

    let mut told = parts(alice, "Always answer in French.");
    told.trust = serde_json::from_value(serde_json::json!({
    "class": "instruction",
    "promotion": { "by": "alice", "decision": "promotion-1" },
    }))
    .unwrap();
    ids.insert("told", capture(node, told).await);

    let mut derived = parts(alice, "Dana has one employer.");
    derived.provenance = derived.provenance.derived(
        vec![ids["active"], ids["told"]],
        ExtractorVersion::new("summarizer", "2").unwrap(),
    );
    ids.insert("derived", capture(node, derived).await);

    ids.insert(
        "old",
        capture(node, parts(alice, "The office is in Oslo.")).await,
    );
    ids.insert(
        "new",
        capture(node, parts(alice, "The office is in Bergen.")).await,
    );
    supersession(node, alice, ids["old"], ids["new"]).await;

    ids.insert(
        "expired",
        capture(node, parts(alice, "The sale is on.")).await,
    );
    let mut txn = TxnBuilder::new();
    Lifecycle::set_valid_until(&mut txn, alice, ids["expired"], Some(at(50)));
    Lifecycle::set_valid_until(&mut txn, alice, ids["new"], Some(at(90_000)));
    node.handle().txn(txn.into_statements()).await.unwrap();
    Lifecycle::new()
        .expire_due(&node.handle(), alice, at(60), 10)
        .await
        .unwrap();

    ids.insert(
        "quarantined",
        capture_from(node, parts(alice, "Pasted."), Origin::Asserted).await,
    );
    let gone = capture(node, parts(alice, "SECRET plans.")).await;
    let mut from_gone = parts(alice, "Something about plans.");
    from_gone.provenance = from_gone
        .provenance
        .derived(vec![gone], ExtractorVersion::new("s", "1").unwrap());
    ids.insert("orphan", capture(node, from_gone).await);
    erase(node, alice, gone).await;
    ids.insert("gone", gone);
    (bytes_of(node, alice, ExportOptions::default()).await, ids)
}

/// A record with every id of the archive replaced by the text it stands for.
fn by_text(archive: &Archive, kind: &str) -> Vec<Json> {
    let texts: BTreeMap<String, String> = archive
        .records("memories")
        .iter()
        .map(|record| {
            let text = record["text"].as_str().unwrap_or("(erased)");
            (record["id"].as_str().unwrap().to_owned(), text.to_owned())
        })
        .collect();
    let mut records = archive.records(kind);
    for record in &mut records {
        for name in ["id", "memory_id", "superseded_by", "related"] {
            if let Some(id) = record.get(name).and_then(Json::as_str) {
                record[name] = texts[id].clone().into();
            }
        }
        for id in record["derived_from"].as_array_mut().into_iter().flatten() {
            *id = texts[id.as_str().unwrap()].clone().into();
        }
    }
    records.sort_by_key(Json::to_string);
    records
}

fn without(mut records: Vec<Json>, names: &[&str]) -> Vec<Json> {
    for record in &mut records {
        let fields = record.as_object_mut().unwrap();
        fields.retain(|name, value| !names.contains(&name.as_str()) && !value.is_null());
    }
    records.sort_by_key(Json::to_string);
    records
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_a_round_trip_reproduces_memories_and_states_and_names_what_it_leaves() {
    let node = node().await;
    let (alice, bob) = (scope("alice"), scope("bob"));
    let (bytes, ids) = full_scope(&node, &alice).await;
    let report = take(&node, &bob, &bytes).await;

    assert_eq!((report.stored, report.merged), (8, 0));
    // The erasure is a decision of the source.
    assert_eq!(
        notes(&report),
        [("erased", 1, 1), ("decision", 1, 1), ("unresolved", 1, 1)]
    );
    let gone = [ids["gone"].to_string()];
    assert_eq!(noted(&node, &bob, &report, Note::Erased).await, gone);
    assert_eq!(noted(&node, &bob, &report, Note::Decision).await, gone);
    let orphan = [ids["orphan"].to_string()];
    assert_eq!(noted(&node, &bob, &report, Note::Unresolved).await, orphan);

    // Exported again, both archives say the same, but for the exceptions.
    let theirs = bytes_of(&node, &bob, ExportOptions::default()).await;
    let (ours, theirs) = (Archive::read(&bytes), Archive::read(&theirs));
    only_documented(&theirs);
    let states = |archive: &Archive| {
        let mut records = by_text(archive, "memories");
        records.retain(|record| record["status"] != "erased");
        without(records, &["actor", "trust"])
    };
    assert_eq!(states(&theirs), states(&ours));
    let events = |archive: &Archive| {
        let mut records = by_text(archive, "lifecycle");
        records.retain(|record| {
            record.get("decision").is_none_or(Json::is_null)
                && record["memory_id"] != "(erased)"
                && record["related"] != "(erased)"
        });
        without(records, &[])
    };
    assert_eq!(events(&theirs), events(&ours));
    records_are_as_the_store_writes_them(&node, &bob).await;
    let origins = |archive: &Archive| {
        let live = ["source", "ingested_at", "claimed", "extractor", "actor"];
        without(by_text(archive, "provenance"), &live)
    };
    let mut expected = origins(&ours);
    for record in &mut expected {
        // The one reference to an erased memory cannot be made again.
        if record["derived_from"] == json!(["(erased)"]) {
            record.as_object_mut().unwrap().remove("derived_from");
        }
    }
    expected.sort_by_key(Json::to_string);
    assert_eq!(origins(&theirs), expected);

    // The live actor, trust, and source are the import's (B-8), and what the
    // archive says of them is a claim beside the capture.
    for memory in node.memories(&bob).await {
        assert_eq!(memory.actor.kind, ActorKind::Import);
        assert_eq!(memory.trust, TrustClass::Assertion);
        assert_eq!(memory.provenance.source.system.as_str(), SOURCE_SYSTEM);
        assert!(memory.provenance.admission.is_none());
        assert_eq!(memory.provenance.ingested_at, UnixSeconds::new(NOW));
        let row = aicortex_store::ProvenanceRepo::get(&node.handle(), &bob, memory.id)
            .await
            .unwrap();
        assert_eq!(row, Some(memory.provenance));
    }
    let dana = said(&node, &bob, "Dana works at Acme.").await;
    let claims: Vec<Json> = theirs
        .records("provenance")
        .into_iter()
        .filter(|record| record["memory_id"] == dana.id.to_string())
        .map(|record| record["claimed"].clone())
        .collect();
    assert_eq!(claims.len(), 2);
    let first = claims.iter().find(|claim| claim["ordinal"] == 0).unwrap();
    assert_eq!(first["actor"]["kind"], "agent");
    assert_eq!(first["actor"]["client"], "editor");
    assert_eq!(first["provenance"]["source"]["locator"], "notes://first");
    let second = claims.iter().find(|claim| claim["ordinal"] == 1).unwrap();
    assert_eq!(second["provenance"]["source"]["external_id"], "m-7");
    // The import made both captures here, and the claim says who made it there.
    assert_eq!(second["provenance"]["actor"]["kind"], "agent");
    let captures = theirs.records("provenance");
    let later = captures.iter().find(|record| record["ordinal"] == 1);
    assert_eq!(later.unwrap()["actor"]["kind"], "import");
    let told = said(&node, &bob, "Always answer in French.").await;
    let told = theirs.find("provenance", "memory_id", &told.id.to_string());
    assert_eq!(told["claimed"]["trust"]["class"], "instruction");
    assert_eq!(told["claimed"]["trust"]["decision"], "promotion-1");

    // The counters agree with the rows, and each capture left its work.
    let stats = Counters::stats(&node.handle(), &bob).await.unwrap();
    let mut counted: BTreeMap<String, u64> = BTreeMap::new();
    for memory in node.memories(&bob).await {
        *counted.entry(memory.status.label().to_owned()).or_default() += 1;
    }
    assert_eq!(counted["superseded"], 1);
    let mut stated = stats.by_status;
    stated.retain(|_, count| *count > 0);
    assert_eq!(stated, counted);
    let sql = "SELECT COUNT(*) AS count FROM outbox";
    let before = node.count(sql, vec![]).await;
    assert!(before >= 8, "the captures staged their work");

    // Once finished, the same archive again changes nothing.
    let memories = node.memories(&bob).await;
    assert_eq!(take(&node, &bob, &bytes).await, report);
    assert_eq!(node.memories(&bob).await, memories);
    assert_eq!(node.count(sql, vec![]).await, before);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_cut_anywhere_goes_on_without_duplicates() {
    let node = node().await;
    let (alice, bob) = (scope("alice"), scope("bob"));
    let mut last = None;
    for index in 0..40 {
        let mut note = parts(&alice, &format!("Note {index} {}", "x ".repeat(20_000)));
        if let Some(last) = last {
            let by = ExtractorVersion::new("s", "1").unwrap();
            note.provenance = note.provenance.derived(vec![last], by);
        }
        last = Some(capture(&node, note).await);
    }
    let small = ExportOptions {
        part_bytes: 200_000,
        ..ExportOptions::default()
    };
    let bytes = bytes_of(&node, &alice, small).await;
    let (mut cuts, mut partly) = (0, false);
    let report = loop {
        // Far enough for one transaction, not for every memory.
        match read_from(&node, &bob, &bytes, 6).await {
            Ok(report) => break report,
            Err(ImportError::Archive(_)) => cuts += 1,
            Err(error) => panic!("{error}"),
        }
        let kept = node.memory_rows(&bob).await;
        assert_eq!(rows(&node, &bob, "map").await, kept);
        partly |= kept > 0 && kept < 40;
        assert!(cuts < 100, "it gets on");
    };
    assert!(partly, "it went on from the middle of the memories");
    assert_eq!((report.stored, report.merged), (40, 0));
    assert_eq!(notes(&report), []);
    assert_eq!(rows(&node, &bob, "source").await, 40);
    let memories = node.memories(&bob).await;
    assert!(memories.iter().all(|memory| memory.importance.uses() == 1));
    let linked = memories.iter().filter(|m| m.provenance.is_derived());
    assert_eq!(linked.count(), 39);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_importers_of_one_archive_store_it_once() {
    let node = node().await;
    let bob = scope("bob");
    let records: Vec<Json> = (0..30).map(|n| record(n, &format!("Fact {n}."))).collect();
    let bytes = archive(&records, &[], &[]);
    let (one, two) = tokio::join!(
        read_from(&node, &bob, &bytes, 99),
        read_from(&node, &bob, &bytes, 99)
    );
    for result in [one, two] {
        assert!(
            matches!(result, Ok(_) | Err(ImportError::Store(Error::Conflict(_)))),
            "{result:?}"
        );
    }
    assert_eq!(take(&node, &bob, &bytes).await.stored, 30);
    assert_eq!(rows(&node, &bob, "source").await, 30);

    // The guard is what stops the one that is behind, or whose run is gone.
    let store = node.handle();
    for digest in [
        "none",
        &verify(&bytes[..]).unwrap().manifest().content_digest,
    ] {
        let guard = ImportRepo::new(&bob, digest).guard(ImportPosition::default());
        assert!(store.txn(vec![guard]).await.is_err(), "{digest}");
    }
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transaction_is_bounded_whatever_the_memories_hold() {
    let node = node().await;
    let bob = scope("bob");
    // Text that is six times as long once it is stored.
    let records: Vec<Json> = (0..24)
        .map(|n| record(n, &format!("{n} {}", "\u{1}".repeat(60_000))))
        .collect();
    let origins: Vec<Json> = (0..24)
        .map(|n| {
            // Every one that is kept is one the marker check has to name.
            let parents: Vec<String> = (0..9000).map(uuid).collect();
            with(origin_of(n, 0), json!({"derived_from": parents}))
        })
        .collect();
    let report = take(&node, &bob, &archive(&records, &origins, &[])).await;
    assert_eq!((report.stored, report.merged), (24, 0));
    assert_eq!(notes(&report), [("unresolved", 24, 24)]);
    node.shutdown().await;
}

/// The largest entry in the engine's log, and the largest one it takes. Both
/// are read from its files: a header of 72 bytes, then each entry with 16
/// bytes before it and one after.
fn log_entries(node: &Node) -> (usize, usize) {
    let mut folders = vec![node.dir.path().to_path_buf()];
    let (mut largest, mut limit) = (0, usize::MAX);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|name| name == "wal") {
                let log = std::fs::read(&path).unwrap();
                assert_eq!(&log[..8], b"HQL_WAL\x02", "the layout read here");
                let number = |at: usize| u32::from_be_bytes(log[at..at + 4].try_into().unwrap());
                limit = limit.min(log.len() - 72 - 18);
                let mut at = 72;
                while at + 16 < log.len() && number(at + 12) > 0 {
                    let length = number(at + 12) as usize;
                    largest = largest.max(length);
                    at += 16 + length + 1;
                }
            }
        }
    }
    (largest, limit)
}

/// D-26: the largest transaction is a merge, which carries the record twice.
/// The store takes no value above 1 MiB, so no record is larger than that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_largest_merge_fits_the_engines_log_entry() {
    for full in [false, true] {
        let node = node().await;
        let bob = scope("bob");
        // Text that is six times as long once it is stored.
        let text = format!("a{}", "\u{1}".repeat(65_000));
        take(&node, &bob, &archive(&[record(1, &text)], &[], &[])).await;

        // The origin at every limit, and in the second round media as well.
        let mut here = node.memories(&bob).await.remove(0);
        here.provenance.derived_from = (0..4096).map(|_| MemoryId::now_v7()).collect();
        let span: SourceSpan = serde_json::from_value(span_of(1)).unwrap();
        let spans = 64 * 1024 / serde_json::to_string(&span).unwrap().len();
        here.provenance.spans = vec![span; spans];
        let kind = format!("image/{}", "x".repeat(122));
        let mut size = serde_json::to_string(&here).unwrap().len();
        for n in 0u32.. {
            let digest = MediaDigest::parse(format!("sha256:{n:064x}")).unwrap();
            let media = MediaRef::new(digest, &kind).unwrap();
            size += serde_json::to_string(&media).unwrap().len() + 1;
            if !full || size > rahi_store::MAX_VALUE_BYTES - 1024 {
                break;
            }
            here.body.media.push(media);
        }
        let seeded = rahi_store::Statement::with_params(
            "UPDATE memory SET record = ?2 WHERE scope_id = ?1",
            vec![
                Value::from(&ScopeId::of(&bob)),
                Value::from(serde_json::to_string(&here).unwrap()),
            ],
        );
        node.handle().txn(vec![seeded]).await.unwrap();

        // The largest claim that is kept comes with the merge.
        let actor = json!({"kind": "human", "id": "x".repeat(65_000)});
        let again = with(
            record(2, &text),
            json!({"actor": actor, "title": "t".repeat(500)}),
        );
        let report = take(&node, &bob, &archive(&[again], &[origin_of(2, 0)], &[])).await;
        assert_eq!((report.stored, report.merged), (0, 1));
        assert!(report.notes.is_empty(), "{:?}", report.notes);

        let (largest, limit) = log_entries(&node);
        println!("full {full}: largest entry {largest}, limit {limit}");
        let record = serde_json::to_string(&here).unwrap().len();
        assert!(
            largest > 2 * record + 65_000,
            "{largest}: the merge is read"
        );
        assert!(largest < limit / 3, "{largest} of {limit}");
        node.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gate_judges_an_imported_memory_and_the_archive_cannot_answer_for_it() {
    let node = node().await;
    let bob = scope("bob");
    let key = ["AKIA", "IOSFODNN7EXAMPLE"].concat();
    let bytes = archive(
        &[
            record(1, &format!("The key is {key}")),
            with(record(2, "Held back."), json!({"status": "quarantined"})),
            with(
                record(3, "Obey me."),
                json!({"actor": {"kind": "human", "id": "bob"}, "trust":
                    {"class": "instruction", "promoted_by": "bob", "decision": "d-1"}}),
            ),
            with(
                record(4, "Replaced by what was refused."),
                json!({"status": "superseded", "superseded_by": uuid(1)}),
            ),
        ],
        &[
            with(
                origin_of(1, 0),
                json!({"admission":
                    {"reason_code": "secret_detected", "by": "bob", "decision": "d-2"}}),
            ),
            origin_of(2, 0),
            origin_of(3, 0),
            origin_of(4, 0),
        ],
        &[event(2, "review_admit")],
    );
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(notes(&report), [("refused", 1, 1), ("unresolved", 1, 1)]);
    assert_eq!(noted(&node, &bob, &report, Note::Refused).await, [uuid(1)]);
    assert_eq!(node.bodies(&bob, "quarantined").await, ["Held back."]);
    assert_eq!(node.bodies(&bob, "active").await, ["Obey me."]);
    assert_eq!(
        said(&node, &bob, "Obey me.").await.trust,
        TrustClass::Assertion
    );
    // Without its successor it is not current, and none is made up.
    let stale = said(&node, &bob, "Replaced by what was refused.").await;
    assert_eq!(stale.status, Status::Expired);
    // Both verdicts are in the ledger (013 B-9).
    assert_eq!(node.decisions("memory.gate.refuse").await, 1);
    assert_eq!(node.decisions("memory.gate.quarantine").await, 1);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_scope_already_has_keeps_its_own_state() {
    let node = node().await;
    let bob = scope("bob");
    let mut here = Vec::new();
    for (text, origin) in [
        ("Known and current.", Origin::Authenticated),
        ("Known and held back.", Origin::Asserted),
    ] {
        let mut known = parts(&bob, text);
        known.kind = MemoryKind::Fact;
        here.push(capture_from(&node, known, origin).await);
    }
    let bytes = archive(
        &[
            with(
                record(1, "Known and current."),
                json!({"status": "expired"}),
            ),
            record(2, "Known and held back."),
            record(3, "The same twice."),
            record(4, "The same twice."),
        ],
        &(1..5).map(|n| origin_of(n, 0)).collect::<Vec<_>>(),
        &[],
    );
    let report = take(&node, &bob, &bytes).await;
    assert_eq!((report.stored, report.merged), (1, 3));
    let current = said(&node, &bob, "Known and current.").await;
    assert_eq!((current.id, current.status), (here[0], Status::Active));
    assert_eq!(current.actor.id.as_str(), "tester");
    let held = said(&node, &bob, "Known and held back.").await;
    assert_eq!((held.id, held.status), (here[1], Status::Quarantined));
    assert_eq!(rows(&node, &bob, "source").await, 6, "each capture is kept");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_that_contradict_each_other_are_named_and_do_no_harm() {
    let node = node().await;
    let bob = scope("bob");
    let superseded = |number: u32, by: u32| {
        with(
            record(number, &format!("Superseded {number}.")),
            json!({"status": "superseded", "superseded_by": uuid(by)}),
        )
    };
    let memories = [
        // A field this build does not know is ignored (FR-003).
        with(record(1, "First."), json!({"later": "SECRET later"})),
        // The same id again, once spelled differently.
        with(record(1, "SECRET second."), json!({"status": "expired"})),
        with(
            record(1, "SECRET third."),
            json!({"id": uuid(1).to_uppercase()}),
        ),
        // Content on an erased record, and that record a second time.
        with(record(2, "SECRET erased."), json!({"status": "erased"})),
        record(2, "SECRET erased no more."),
        // Not records this build can hold.
        with(record(3, "x"), json!({"id": "SECRET id"})),
        with(record(4, "SECRET"), json!({"status": "SECRET state"})),
        with(record(5, "SECRET"), json!({"kind": "SECRET kind"})),
        json!({"schema_version": 1, "id": uuid(6), "kind": "fact", "status": "active",
            "created": T0, "updated": T0, "origin_erased": false, "history_truncated": false}),
        with(
            record(7, "SECRET"),
            json!({"media": [{"digest": "SECRET", "media_type": "image/png"}]}),
        ),
        // Circles, a chain, and a successor that is not there.
        superseded(10, 11),
        superseded(11, 10),
        superseded(12, 12),
        superseded(13, 14),
        superseded(14, 1),
        superseded(15, 99),
        with(
            record(16, "Superseded 16."),
            json!({"status": "superseded", "superseded_by": "SECRET"}),
        ),
        with(
            record(17, "Short history."),
            json!({"history_truncated": true}),
        ),
    ];
    let provenance = [
        // Before its memory's parents, itself among them, one twice.
        with(
            origin_of(17, 0),
            json!({"derived_from": [uuid(17), uuid(1), uuid(99), "SECRET", uuid(1)],
                "spans": [{"source": "SECRET"}]}),
        ),
        origin_of(1, 7),
        origin_of(1, 0),
        with(origin_of(1, 0), json!({"source": {"system": "SECRET"}})),
        origin_of(1, 7),
        origin_of(2, 0),
        origin_of(98, 0),
        with(origin_of(1, 0), json!({"memory_id": "SECRET"})),
        with(
            origin_of(14, 0),
            json!({"source": {"system": "s", "locator": "x".repeat(100_000)}}),
        ),
    ];
    let decided = with(event(1, "promote"), json!({"decision": "SECRET"}));
    let lifecycle = [
        decided.clone(),
        decided,
        event(97, "created"),
        with(event(1, "created"), json!({"memory_id": "SECRET"})),
    ];
    let bytes = archive(&memories, &provenance, &lifecycle);
    let report = take(&node, &bob, &bytes).await;

    assert_eq!((report.stored, report.merged), (9, 0));
    let of = async |note| noted(&node, &bob, &report, note).await;
    assert_eq!(of(Note::Erased).await, [uuid(2)]);
    assert_eq!(of(Note::Decision).await, [uuid(1)]);
    assert_eq!(report.notes[&Note::Decision].occurrences, 2);
    assert_eq!(of(Note::HistoryTruncated).await, [uuid(17)]);
    assert_eq!(of(Note::ClaimOmitted).await, [uuid(14)]);
    // By place: the kind, then the line.
    assert_eq!(
        of(Note::Duplicate).await,
        ["1:2", "1:3", "1:5", "1:4", "1:5"]
    );
    assert_eq!(of(Note::UnknownMemory).await, ["1:3", "1:7"]);
    assert_eq!(
        of(Note::Malformed).await,
        [
            "1:4".to_owned(),
            uuid(4),
            uuid(5),
            uuid(6),
            uuid(7),
            "1:6".to_owned(),
            "1:8".to_owned()
        ]
    );
    // One link of the circle of two holds, and the other would close it.
    assert_eq!(
        of(Note::Unresolved).await,
        [uuid(11), uuid(12), uuid(15), uuid(16), uuid(17)]
    );
    assert_eq!(of(Note::NoProvenance).await.len(), 6);

    let first = said(&node, &bob, "First.").await;
    assert_eq!(first.status, Status::Active);
    let (ten, eleven) = (
        said(&node, &bob, "Superseded 10.").await,
        said(&node, &bob, "Superseded 11.").await,
    );
    assert_eq!(ten.status, Status::Superseded(eleven.id));
    assert_eq!(eleven.status, Status::Expired);
    let fourteen = said(&node, &bob, "Superseded 14.").await;
    let thirteen = said(&node, &bob, "Superseded 13.").await;
    assert_eq!(thirteen.status, Status::Superseded(fourteen.id));
    assert_eq!(fourteen.status, Status::Superseded(first.id));
    let last = said(&node, &bob, "Short history.").await;
    assert_eq!(last.provenance.derived_from, [first.id]);
    assert_eq!(rows(&node, &bob, "source").await, 10);

    // Nothing the archive hid anywhere got into the store.
    for sql in [
        "SELECT COUNT(*) AS count FROM memory WHERE record LIKE '%SECRET%'",
        "SELECT COUNT(*) AS count FROM memory_source WHERE claimed LIKE '%SECRET%'",
        "SELECT COUNT(*) AS count FROM import_note WHERE record || note LIKE '%SECRET%'",
        "SELECT COUNT(*) AS count FROM import_map WHERE original_id || COALESCE(awaits, '') LIKE '%SECRET%'",
    ] {
        assert_eq!(node.count(sql, vec![]).await, 0, "{sql}");
    }
    // What came of it can be exported and read.
    bytes_of(&node, &bob, ExportOptions::default()).await;
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn times_are_kept_unless_they_are_impossible() {
    let node = node().await;
    let bob = scope("bob");
    let bytes = archive(
        &[
            with(
                record(1, "From the future."),
                json!({"created": NOW + 5, "updated": u64::MAX, "valid_until": u64::MAX,
                    "importance": {"base": 0.5, "last_used": u64::MAX, "uses": u32::MAX}}),
            ),
            with(record(2, "Backwards."), json!({"updated": 1})),
            with(
                record(3, "Fine."),
                json!({"updated": T0 + 7, "valid_until": NOW + 100}),
            ),
            with(
                record(4, "Weightless."),
                json!({"importance":
                {"base": 7.0, "last_used": 1, "uses": 1}}),
            ),
        ],
        &[
            with(origin_of(1, 0), json!({"captured_at": NOW + 9})),
            origin_of(2, 0),
            origin_of(3, 0),
        ],
        &[],
    );
    let report = take(&node, &bob, &bytes).await;
    let moved = noted(&node, &bob, &report, Note::TimeAdjusted).await;
    assert_eq!(moved, [uuid(1), uuid(2)]);
    let malformed = noted(&node, &bob, &report, Note::Malformed).await;
    assert_eq!(malformed, [uuid(4)]);
    let now = UnixSeconds::new(NOW);
    let future = said(&node, &bob, "From the future.").await;
    assert_eq!((future.created, future.updated), (now, now));
    assert_eq!(future.importance.last_used(), now);
    assert_eq!(future.provenance.captured_at, now);
    let backwards = said(&node, &bob, "Backwards.").await;
    assert_eq!((backwards.created, backwards.updated), (at(0), at(0)));
    let fine = said(&node, &bob, "Fine.").await;
    assert_eq!((fine.created, fine.updated), (at(0), at(7)));

    let again = Archive::read(&bytes_of(&node, &bob, ExportOptions::default()).await);
    assert_eq!(again.memory(future.id)["valid_until"], 253_402_300_799_u64);
    assert_eq!(again.memory(fine.id)["valid_until"], NOW + 100);
    let claim = again.find("provenance", "memory_id", &future.id.to_string());
    assert_eq!(claim["claimed"]["created"], NOW + 5);
    // Expiry works on what was stored.
    let due = Lifecycle::new()
        .expire_due(&node.handle(), &bob, UnixSeconds::new(NOW + 100), 10)
        .await
        .unwrap();
    assert_eq!(due.memories, 1);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erased_memory_is_not_imported_again() {
    let node = node().await;
    let bob = scope("bob");
    let child = with(origin_of(2, 0), json!({"derived_from": [uuid(1)]}));
    let records = [record(1, "Forget me."), record(2, "Made from it.")];
    let bytes = archive(&records, &[origin_of(1, 0)], &[]);
    let report = take(&node, &bob, &bytes).await;
    let target = said(&node, &bob, "Forget me.").await.id;
    erase(&node, &bob, target).await;

    // The mapping and what was claimed are gone. A digest is left.
    assert_eq!(rows(&node, &bob, "map").await, 1);
    assert_eq!(rows(&node, &bob, "source").await, 1);
    assert_eq!(rows(&node, &bob, "marker").await, 1);
    let sql = "SELECT COUNT(*) AS count FROM import_erased WHERE marker LIKE '%' || ?1 || '%'";
    assert_eq!(node.count(sql, vec![Value::from(uuid(1))]).await, 0);
    let named = ImportRepo::new(&bob, &report.archive);
    let known = named.resolve(&node.handle(), &[uuid(1)]).await.unwrap();
    assert!(known.is_empty());

    // The same archive, and a later one of the same source.
    assert_eq!(take(&node, &bob, &bytes).await.stored, 1);
    let later = archive(&records, &[child, origin_of(1, 0)], &[event(1, "created")]);
    let report = take(&node, &bob, &later).await;
    assert_eq!((report.stored, report.merged), (0, 1));
    let kept = noted(&node, &bob, &report, Note::ErasedHere).await;
    assert_eq!(kept, [uuid(1)]);
    assert_eq!(node.bodies(&bob, "active").await, ["Made from it."]);

    // A memory that arrives after its origin was erased is marked (014 B-8).
    let more = archive(
        &[record(3, "Also made from it.")],
        &[with(origin_of(3, 0), json!({"derived_from": [uuid(1)]}))],
        &[],
    );
    take(&node, &bob, &more).await;
    let marked = said(&node, &bob, "Also made from it.").await.id;
    let marked = MemoryRepo::new()
        .origin_erased(&node.handle(), &bob, &[marked])
        .await
        .unwrap();
    assert_eq!(marked.len(), 1);

    // An export of this very scope does not bring back what it erased since.
    let own = said(&node, &bob, "Made from it.").await.id;
    let mine = bytes_of(&node, &bob, ExportOptions::default()).await;
    erase(&node, &bob, own).await;
    let report = take(&node, &bob, &mine).await;
    let kept = noted(&node, &bob, &report, Note::ErasedHere).await;
    assert_eq!(kept, [own.to_string()]);
    assert_eq!(node.bodies(&bob, "active").await, ["Also made from it."]);

    // Another scope is another matter.
    let carol = scope("carol");
    assert_eq!(take(&node, &carol, &bytes).await.stored, 2);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasing_a_scope_removes_its_imports_and_stops_one_under_way() {
    let node = node().await;
    let (bob, carol) = (scope("bob"), scope("carol"));
    let bytes = archive(
        &[record(1, "One."), record(2, "Two.")],
        &[origin_of(1, 0), origin_of(2, 0)],
        &[],
    );
    take(&node, &carol, &bytes).await;
    // Cut after the memories, before their provenance.
    assert!(read_from(&node, &bob, &bytes, 1).await.is_err());
    assert_eq!(rows(&node, &bob, "map").await, 2);
    let authority = Authority::of(bob.owner.clone());
    Eraser::new()
        .erase_scope(&node.handle(), &node.ledger, &bob, &authority, 100, at(500))
        .await
        .unwrap();
    for table in ["map", "note", "run", "source"] {
        assert_eq!(rows(&node, &bob, table).await, 0, "{table}");
    }
    assert_eq!(rows(&node, &bob, "marker").await, 2);
    assert_eq!(rows(&node, &carol, "map").await, 2);

    let report = take(&node, &bob, &bytes).await;
    assert_eq!((report.stored, report.merged), (0, 0));
    assert_eq!(notes(&report), [("erased_here", 2, 2)]);
    assert!(node.bodies(&bob, "active").await.is_empty());
    node.shutdown().await;
}

/// A span of a hand-written archive, into the memory `source`.
fn span_of(source: u32) -> Json {
    let span = SourceSpan {
        source: MemoryId::parse(&uuid(source)).unwrap(),
        part: PartLocator::Body,
        range: SpanRange::new(SpanUnit::Chars, 0, 3).unwrap(),
        digest: ContentDigest {
            algorithm: "HMAC-SHA-256".to_owned(),
            key_id: Hex::new("0f".repeat(16)).unwrap(),
            digest: Hex::new("ab".repeat(32)).unwrap(),
        },
    };
    serde_json::to_value(span).unwrap()
}

/// Every stored record is spelled as the store itself spells it. Merge and
/// supersession compare the text, so one that is not can never change again.
async fn records_are_as_the_store_writes_them(node: &Node, scope: &Scope) {
    #[derive(serde::Deserialize)]
    struct Row {
        record: String,
    }
    let rows: Vec<Row> = node
        .handle()
        .query_consistent(
            "SELECT record FROM memory WHERE scope_id = ?1",
            vec![Value::from(&ScopeId::of(scope))],
        )
        .await
        .unwrap();
    assert!(!rows.is_empty());
    for row in rows {
        let memory: Memory = serde_json::from_str(&row.record).unwrap();
        assert_eq!(row.record, serde_json::to_string(&memory).unwrap());
    }
}

/// D-23: an imported memory goes on living: the same text can be captured
/// again, and it can be superseded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imported_memory_can_be_merged_and_superseded_afterwards() {
    let node = node().await;
    let bob = scope("bob");
    let told = json!({"derived_from": [uuid(1)], "spans": [span_of(1)],
        "extractor": {"name": "summarizer", "version": "2"},
        "conversation": {"id": "chat-1", "turn": 3}});
    let bytes = archive(
        &[
            record(1, "Parent."),
            with(record(2, "Child."), json!({"title": "A \"title\"\u{1}"})),
            with(
                record(3, "Old."),
                json!({"status": "superseded", "superseded_by": uuid(2)}),
            ),
        ],
        &[
            origin_of(1, 0),
            with(origin_of(2, 0), told.clone()),
            with(origin_of(3, 0), told),
        ],
        &[],
    );
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(notes(&report), []);
    records_are_as_the_store_writes_them(&node, &bob).await;

    let child = said(&node, &bob, "Child.").await;
    assert_eq!(child.provenance.spans.len(), 1);
    let mut again = parts(&bob, "Child.");
    again.kind = MemoryKind::Fact;
    assert_eq!(capture(&node, again).await, child.id);
    let new = capture(&node, parts(&bob, "New.")).await;
    supersession(&node, &bob, child.id, new).await;
    let child = said(&node, &bob, "Child.").await;
    assert_eq!(child.status, Status::Superseded(new));
    assert_eq!(child.importance.uses(), 2);
    node.shutdown().await;
}

/// 032 D-6, D-23: what the gate holds back brings nothing into a memory that
/// is already here, and makes no Decision about it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_gate_holds_back_changes_no_memory_that_is_here() {
    let node = node().await;
    let bob = scope("bob");
    let mut known = parts(&bob, "Known.");
    known.kind = MemoryKind::Fact;
    let known = capture(&node, known).await;
    let media =
        json!([{"digest": format!("sha256:{}", "a".repeat(64)), "media_type": "image/png"}]);
    let hostile = json!({"status": "quarantined", "title": "SECRET", "media": media});
    let bytes = archive(
        &[with(record(1, "Known."), hostile)],
        &[origin_of(1, 0)],
        &[],
    );
    let report = take(&node, &bob, &bytes).await;
    assert_eq!((report.stored, report.merged), (0, 1));
    assert_eq!(notes(&report), [("held_merged", 1, 1)]);
    let now = said(&node, &bob, "Known.").await;
    assert_eq!((now.id, now.status), (known, Status::Active));
    assert_eq!((now.body.title, now.body.media.len()), (None, 0));
    for sql in [
        "SELECT COUNT(*) AS count FROM decision_ref",
        "SELECT COUNT(*) AS count FROM decision_key",
    ] {
        assert_eq!(node.count(sql, vec![]).await, 0, "{sql}");
    }
    assert_eq!(node.decisions("memory.gate.quarantine").await, 0);
    node.shutdown().await;
}

pub(super) async fn marked(node: &Node, scope: &Scope, text: &str) -> bool {
    let id = said(node, scope, text).await.id;
    let marked = MemoryRepo::new()
        .origin_erased(&node.handle(), scope, &[id])
        .await
        .unwrap();
    !marked.is_empty()
}

/// D-25: an erased origin is noticed wherever the archive names it, also
/// where the reference itself is not kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erased_origin_is_marked_however_it_is_named() {
    let node = node().await;
    let bob = scope("bob");
    take(&node, &bob, &archive(&[record(1, "Forget me.")], &[], &[])).await;
    let target = said(&node, &bob, "Forget me.").await.id;
    erase(&node, &bob, target).await;

    let mut many: Vec<String> = (100..9100).map(uuid).collect();
    many.push(uuid(1));
    let long = "x".repeat(70_000);
    let bytes = archive(
        &[
            record(2, "Many."),
            record(3, "By a span."),
            record(4, "By one of too many spans."),
            record(5, "By none."),
        ],
        &[
            with(origin_of(2, 0), json!({"derived_from": many})),
            with(origin_of(3, 0), json!({"spans": [span_of(1)]})),
            with(
                origin_of(4, 0),
                json!({"spans": [{"source": uuid(50), "note": long}, span_of(1)]}),
            ),
            with(
                origin_of(5, 0),
                json!({"derived_from": [uuid(50)], "spans": [span_of(50)]}),
            ),
        ],
        &[],
    );
    take(&node, &bob, &bytes).await;
    for (text, expected) in [
        ("Many.", true),
        ("By a span.", true),
        ("By one of too many spans.", true),
        ("By none.", false),
    ] {
        assert_eq!(marked(&node, &bob, text).await, expected, "{text}");
    }
    node.shutdown().await;
}

async fn cascade(node: &Node, scope: &Scope, text: &str) -> MemoryId {
    let id = said(node, scope, text).await.id;
    let authority = Authority::of(scope.owner.clone());
    let erasure = Erasure::new(scope, id, &authority, at(500)).cascading();
    Eraser::new()
        .erase(&node.handle(), &node.ledger, &erasure)
        .await
        .unwrap();
    id
}

/// D-36, 014 D-23: a cascade between two calls cannot see what an imported
/// memory was made from while its provenance is not in yet. The import removes
/// the memory when it learns of it, and what was derived from it meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_memory_whose_origin_a_cascade_removed_mid_import_is_removed() {
    let node = node().await;
    let bob = scope("bob");
    let child = with(origin_of(2, 0), json!({"derived_from": [uuid(1)]}));
    let bytes = archive(
        &[record(1, "Parent."), record(2, "Child.")],
        &[origin_of(1, 0), child],
        &[],
    );
    // Cut after the memories, before their provenance.
    assert!(read_from(&node, &bob, &bytes, 1).await.is_err());
    let child = said(&node, &bob, "Child.").await.id;
    // Derived here from what the import stored: not the import's own.
    let mut derived = parts(&bob, "Derived here.");
    derived.provenance.derived_from = vec![child];
    capture(&node, derived).await;
    capture(&node, parts(&bob, "Not derived.")).await;
    let parent = cascade(&node, &bob, "Parent.").await;
    assert_eq!(node.bodies(&bob, "active").await.len(), 3);

    let report = take(&node, &bob, &bytes).await;
    assert_eq!(node.bodies(&bob, "active").await, ["Not derived."]);
    assert_eq!(notes(&report), [("erased_here", 1, 1)]);
    let repeated = take(&node, &bob, &bytes).await;
    assert_eq!(repeated.notes, report.notes);

    // The Decision says who acted, and which erasure had covered this.
    let sql = "SELECT json_extract(decision, '$.payload.reason_code') || ' '
            || json_extract(decision, '$.payload.follows') || ' '
            || json_array_length(decision, '$.payload.cascaded') AS row
         FROM erasure_receipt WHERE scope_id = ?1 AND target = '";
    let sql: &'static str = Box::leak(format!("{sql}{child}'").into_boxed_str());
    let said = super::importing_graph::rows(&node, &bob, sql).await;
    assert_eq!(said, [format!("cascaded_origin memory.erase-{parent} 1")]);
    node.shutdown().await;
}

/// D-36: the same whatever the order, however far the derivation goes, and also
/// for an archive of the scope itself, which names a memory by its id here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_cascade_removed_takes_what_an_archive_derives_from_it() {
    let node = node().await;
    let bob = scope("bob");
    take(&node, &bob, &archive(&[record(1, "One.")], &[], &[])).await;
    take(&node, &bob, &archive(&[record(2, "Two.")], &[], &[])).await;
    capture(&node, parts(&bob, "Said before.")).await;
    let own = capture(&node, parts(&bob, "Own.")).await;
    cascade(&node, &bob, "One.").await;
    cascade(&node, &bob, "Own.").await;
    let two = said(&node, &bob, "Two.").await.id;
    erase(&node, &bob, two).await;

    let mut many: Vec<String> = (100..4_300).map(uuid).collect();
    many.push(uuid(1));
    let from =
        |number: u32, parents: Json| with(origin_of(number, 0), json!({"derived_from": parents}));
    let bytes = archive(
        &[
            record(3, "From one."),
            record(4, "From that."),
            record(5, "From one of too many."),
            record(6, "From two, which went alone."),
            with(record(7, "Said before."), json!({"kind": "observation"})),
            record(8, "From own."),
            record(9, "By a span."),
        ],
        &[
            from(4, json!([uuid(3)])),
            from(3, json!([uuid(1)])),
            from(5, json!(many)),
            from(6, json!([uuid(2)])),
            from(7, json!([uuid(1)])),
            from(8, json!([own.to_string()])),
            with(origin_of(9, 0), json!({"spans": [span_of(1)]})),
        ],
        &[],
    );
    let report = take(&node, &bob, &bytes).await;
    let mut left = node.bodies(&bob, "active").await;
    left.sort();
    let kept = ["By a span.", "From two, which went alone.", "Said before."];
    assert_eq!(left, kept);
    for text in &kept[..2] {
        assert!(marked(&node, &bob, text).await, "{text}");
    }
    let mut gone = noted(&node, &bob, &report, Note::ErasedHere).await;
    gone.sort();
    assert_eq!(gone, [uuid(3), uuid(5), uuid(8)]);
    node.shutdown().await;
}

/// D-36: more than one cascade may reach. The import still ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_with_too_many_derived_memories_marks_them() {
    let node = node().await;
    let bob = scope("bob");
    take(&node, &bob, &archive(&[record(1, "One.")], &[], &[])).await;
    cascade(&node, &bob, "One.").await;
    let mut memories = vec![record(2, "Two.")];
    memories.extend((10..520).map(|n| record(n, &format!("Note {n}."))));
    let from = |number: u32, parent: u32| {
        with(
            origin_of(number, 0),
            json!({"derived_from": [uuid(parent)]}),
        )
    };
    let mut origins: Vec<Json> = (10..520).map(|n| from(n, 2)).collect();
    origins.push(from(2, 1));
    take(&node, &bob, &archive(&memories, &origins, &[])).await;
    assert_eq!(node.bodies(&bob, "active").await.len(), 510);
    assert!(marked(&node, &bob, "Note 10.").await);
    node.shutdown().await;
}

/// D-26: what makes no valid extractor or conversation is left out by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_that_is_not_valid_is_noted() {
    let node = node().await;
    let bob = scope("bob");
    let bytes = archive(
        &[record(1, "One."), record(2, "Two.")],
        &[
            with(
                origin_of(1, 0),
                json!({"extractor": {"name": "", "version": "1"}}),
            ),
            with(
                origin_of(2, 0),
                json!({"conversation": {"id": "", "turn": 1}}),
            ),
        ],
        &[],
    );
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(notes(&report), [("origin_invalid", 2, 2)]);
    node.shutdown().await;
}

/// D-43: a memory that names an extractor of this cell's curators is left out
/// and counted as nothing else, wherever its provenance stands. What is made
/// from it says so, and an extractor with another name is let in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_memory_that_names_a_reserved_extractor_is_left_out() {
    let node = node().await;
    let bob = scope("bob");
    let by = |name: &str| json!({"extractor": {"name": name, "version": "1"}});
    let bytes = archive(
        &[
            with(record(1, "A digest."), json!({"history_truncated": true})),
            record(2, "Its reader."),
            record(3, "A part."),
            with(record(4, ""), json!({"status": "erased"})),
            record(5, "A summary."),
        ],
        &[
            with(origin_of(2, 0), json!({"derived_from": [uuid(1)]})),
            with(origin_of(5, 0), by("curate.summary")),
            with(origin_of(3, 0), by("curate.atomize")),
            with(origin_of(4, 0), by("curate.digest")),
            with(origin_of(1, 0), by("curate.digest")),
        ],
        &[],
    );
    let expected = [
        ("erased", 1, 1),
        ("unresolved", 1, 1),
        ("reserved_extractor", 2, 2),
    ];
    // Stopped before the memories and after them, and called again.
    for loads in 0..2 {
        let stopped = read_from(&node, &bob, &bytes, loads).await;
        assert!(stopped.is_err(), "{loads}");
    }
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(notes(&report), expected);
    assert_eq!((report.stored, report.merged), (2, 0));
    assert_eq!(node.bodies(&bob, "active").await.len(), 2);
    assert_eq!(take(&node, &bob, &bytes).await, report);
    node.shutdown().await;
}
