//! The portable archive's writer, reader, and importer (spec 042 B-1 to B-5,
//! B-8, FR-001 to FR-003, FR-005, FR-006).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;
#[path = "portable/import.rs"]
mod importing;
#[path = "portable/import_edges.rs"]
mod importing_edges;
#[path = "portable/import_graph.rs"]
mod importing_graph;
#[path = "portable/read.rs"]
mod reading;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;

use aicortex_claims::{ClaimHistory, RegistrySnapshot, ValidTime};
use aicortex_gate::{
    AdmissionPolicy, Candidate, ClaimContext, ClaimVerdict, Gate, Origin, RetractionRequest,
    RetractionVerdict, Verdict,
};
use aicortex_graph::{ExtractionConfig, ExtractionWorker, Extractor, PatternExtractor};
use aicortex_ingest::BoxFuture;
use aicortex_ingest::portable::{ArchiveSink, ExportOptions, FORMAT, Manifest, export};
use aicortex_store::{
    Authority, Captured, ClaimAdmissionRepo, ClaimAppend, ClaimRepo, Eraser, Erasure, Lifecycle,
    ScopeId, stage_extraction,
};
use aicortex_types::{
    Actor, ActorId, AgentOrigin, AuthorityLevel, Claim, ClaimId, ClaimParts, ClaimProposal,
    ClaimRelation, ClaimValue, EpistemicStatus, Evidence, ExtractorVersion, Importance, MemoryBody,
    MemoryId, MemoryKind, MemoryParts, Namespace, PredicateRef, PredicateSet, ProposalId,
    Provenance, RelationKind, RelationTarget, Scope, SourceRef, SourceSystem, Stance, SubjectKey,
    SubjectKind, SubjectRef, SupersessionRule, TrustClass, ValidTimeMode,
};
use common::{Node, node, scope};
use rahi_store::{Envelope, TxnBuilder, Value};
use rahi_types::{Error, Revision, Sub, UnixSeconds};
use serde_json::{Value as Json, json};

const T0: u64 = 1_700_000_000;

fn at(offset: u64) -> UnixSeconds {
    UnixSeconds::new(T0 + offset)
}

fn parts(scope: &Scope, text: &str) -> MemoryParts {
    MemoryParts {
        id: MemoryId::now_v7(),
        scope: scope.clone(),
        kind: MemoryKind::Observation,
        body: MemoryBody::text(text),
        actor: Actor::human(ActorId::new("tester").unwrap()),
        provenance: Provenance::captured(
            SourceRef::new(SourceSystem::new("notes").unwrap()).with_locator("notes://first"),
            at(0),
            at(1),
        ),
        trust: TrustClass::Assertion,
        importance: Importance::at(at(0)).unwrap(),
        created: at(0),
    }
}

fn work(scope: &Scope, id: &str) -> Envelope {
    Envelope::new(
        "test",
        Some(scope.owner.as_str().to_owned()),
        id.to_owned(),
        Revision::new(1),
    )
}

/// Capture through the real gate and the real lifecycle; the id it is under.
async fn capture_from(node: &Node, parts: MemoryParts, origin: Origin) -> MemoryId {
    let (id, scope) = (parts.id, parts.scope.clone());
    let admitted = match Gate::standard().evaluate(&Candidate::new(parts, origin)) {
        Verdict::Admit(admitted) => admitted,
        Verdict::Quarantine(admitted, _) => admitted,
        other => panic!("refused: {other:?}"),
    };
    let mut txn = TxnBuilder::new();
    let outcome = Lifecycle::new()
        .capture(
            &node.handle(),
            &mut txn,
            &admitted,
            &work(&scope, &id.to_string()),
        )
        .await
        .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
    match outcome {
        Captured::Inserted(id) | Captured::Merged(id) => id,
    }
}

async fn capture(node: &Node, parts: MemoryParts) -> MemoryId {
    capture_from(node, parts, Origin::Authenticated).await
}

async fn erase(node: &Node, scope: &Scope, id: MemoryId) {
    let authority = Authority::of(scope.owner.clone()).because("subject_request");
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(scope, id, &authority, at(500)),
        )
        .await
        .unwrap();
}

async fn extract(node: &Node, scope: &Scope, memory: MemoryId) {
    extract_with(node, scope, memory, PatternExtractor).await;
}

async fn extract_with(node: &Node, scope: &Scope, memory: MemoryId, extractor: impl Extractor) {
    let id = ScopeId::of(scope);
    let mut txn = TxnBuilder::new();
    stage_extraction(
        &mut txn,
        id.as_str(),
        memory,
        extractor.name(),
        extractor.version(),
        at(1),
    )
    .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
    let report = ExtractionWorker::new(extractor, ExtractionConfig::standard(), "test")
        .unwrap()
        .drain(&node.handle(), at(100))
        .await
        .unwrap();
    assert_eq!(report.completed, 1);
}

/// A reader written from `format.md`: tar, JSON, SHA-256, and field names.
struct Archive {
    manifest: Json,
    paths: Vec<String>,
    files: BTreeMap<String, Vec<u8>>,
}

impl Archive {
    fn read(bytes: &[u8]) -> Self {
        let mut paths = Vec::new();
        let mut files = BTreeMap::new();
        for entry in tar::Archive::new(bytes).entries().unwrap() {
            let mut entry = entry.unwrap();
            assert!(entry.header().entry_type().is_file());
            let path = entry.path().unwrap().to_str().unwrap().to_owned();
            let mut content = Vec::new();
            entry.read_to_end(&mut content).unwrap();
            paths.push(path.clone());
            files.insert(path, content);
        }
        let manifest: Json = serde_json::from_slice(&files["manifest.json"]).unwrap();
        assert_eq!(manifest["format"], "aicortex-archive");
        assert!(
            manifest["format_version"]
                .as_str()
                .unwrap()
                .starts_with("1.")
        );
        let archive = Self {
            manifest,
            paths,
            files,
        };
        archive.verify();
        archive
    }

    /// Everything the manifest says about the files is true of them.
    fn verify(&self) {
        assert_eq!(self.paths.last().unwrap(), "manifest.json");
        let mut list = String::new();
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut named = Vec::new();
        for file in self.manifest["files"].as_array().unwrap() {
            let path = file["path"].as_str().unwrap();
            let bytes = &self.files[path];
            assert_eq!(file["bytes"], bytes.len());
            assert_eq!(file["sha256"], sha256(bytes));
            list.push_str(&format!("{}  {path}\n", file["sha256"].as_str().unwrap()));
            named.push(path.to_owned());
            if path.ends_with(".ndjson") {
                let lines = bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
                assert_eq!(file["records"], lines);
                *counts
                    .entry(file["kind"].as_str().unwrap().to_owned())
                    .or_default() += lines;
            }
        }
        assert_eq!(self.manifest["content_digest"], sha256(list.as_bytes()));
        assert_eq!(named, self.paths[..self.paths.len() - 1]);
        for (kind, count) in self.manifest["counts"].as_object().unwrap() {
            assert_eq!(*count, counts.get(kind).copied().unwrap_or(0), "{kind}");
        }
    }

    fn records(&self, kind: &str) -> Vec<Json> {
        let mut records = Vec::new();
        for file in self.manifest["files"].as_array().unwrap() {
            if file["kind"] == kind {
                let text =
                    std::str::from_utf8(&self.files[file["path"].as_str().unwrap()]).unwrap();
                for line in text.lines() {
                    let record: Json = serde_json::from_str(line).unwrap();
                    assert_eq!(record["schema_version"], 1);
                    records.push(record);
                }
            }
        }
        records
    }

    fn find(&self, kind: &str, field: &str, value: &str) -> Json {
        let found: Vec<Json> = self
            .records(kind)
            .into_iter()
            .filter(|record| record[field] == value)
            .collect();
        assert_eq!(found.len(), 1, "{kind} with {field} {value}");
        found[0].clone()
    }

    fn memory(&self, id: MemoryId) -> Json {
        self.find("memories", "id", &id.to_string())
    }
}

fn sha256(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn holds(bytes: &[u8], needle: &str) -> bool {
    bytes
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

async fn bytes_of(node: &Node, scope: &Scope, options: ExportOptions) -> Vec<u8> {
    let mut out = Vec::new();
    let manifest = export(&node.handle(), scope, &options, at(900), &mut out)
        .await
        .unwrap();
    let written: Manifest =
        serde_json::from_slice(&Archive::read(&out).files["manifest.json"]).unwrap();
    assert_eq!(manifest, written);
    reading::round_trips(&out, &manifest);
    out
}

/// Every key a record uses, however deep.
fn keys(record: &Json, into: &mut BTreeSet<String>) {
    match record {
        Json::Object(fields) => {
            for (name, value) in fields {
                into.insert(name.clone());
                keys(value, into);
            }
        }
        Json::Array(items) => items.iter().for_each(|item| keys(item, into)),
        _ => {}
    }
}

const KINDS: [&str; 12] = [
    "memories",
    "provenance",
    "lifecycle",
    "entities",
    "entity_merges",
    "mentions",
    "edges",
    "contradictions",
    "claims",
    "claim_relations",
    "claim_retractions",
    "embeddings",
];

/// Nothing is in an archive that `format.md` leaves out.
fn only_documented(archive: &Archive) {
    let mut used = BTreeSet::new();
    keys(&archive.manifest, &mut used);
    for kind in KINDS {
        assert!(FORMAT.contains(&format!("## {kind}\n")), "{kind}");
        for record in archive.records(kind) {
            keys(&record, &mut used);
        }
    }
    for name in used {
        assert!(
            FORMAT.contains(&format!("`{name}`")) || KINDS.contains(&name.as_str()),
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_a_reader_using_only_documented_fields_parses_the_archive() {
    let node = node().await;
    let alice = scope("alice");
    let first = "Dana Whitfield works at Acme Corp.";
    let mut agent = parts(&alice, first);
    agent.actor = Actor::agent(
        ActorId::new("assistant").unwrap(),
        AgentOrigin {
            client: Some("editor".to_owned()),
            model: Some("small".to_owned()),
        },
    );
    agent.body = agent.body.with_title("Where Dana works");
    let dana = capture(&node, agent.clone()).await;
    // The same words from somewhere else merge, and both sources are kept.
    let mut again = agent;
    again.id = MemoryId::now_v7();
    again.provenance = Provenance::captured(
        SourceRef::new(SourceSystem::new("chat").unwrap()).with_external_id("m-7"),
        at(20),
        at(21),
    );
    again.actor = Actor::human(ActorId::new("dana").unwrap());
    assert_eq!(capture(&node, again).await, dana);
    let mut summary = parts(&alice, "Dana has one employer.");
    summary.provenance = summary.provenance.derived(
        vec![dana],
        ExtractorVersion::new("summarizer", "2").unwrap(),
    );
    let summary = capture(&node, summary).await;
    extract(&node, &alice, dana).await;

    let bytes = bytes_of(&node, &alice, ExportOptions::default()).await;
    let archive = Archive::read(&bytes);

    assert_eq!(archive.manifest["scope"]["owner"], "alice");
    assert_eq!(archive.manifest["scope"]["kind"], "personal");
    assert_eq!(archive.manifest["exported_at"], T0 + 900);
    let memory = archive.memory(dana);
    assert_eq!(memory["text"], first);
    assert_eq!(memory["title"], "Where Dana works");
    assert_eq!(memory["status"], "active");
    assert_eq!(memory["created"], T0);
    assert_eq!(memory["actor"]["kind"], "agent");
    assert_eq!(memory["actor"]["client"], "editor");
    assert_eq!(memory["trust"]["class"], "assertion");
    assert_eq!(memory["history_truncated"], false);

    let mut captures: Vec<Json> = archive
        .records("provenance")
        .into_iter()
        .filter(|record| record["memory_id"] == dana.to_string())
        .collect();
    captures.sort_by_key(|record| record["ordinal"].as_u64());
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[0]["source"]["locator"], "notes://first");
    assert_eq!(captures[1]["source"]["system"], "chat");
    assert_eq!(captures[1]["source"]["external_id"], "m-7");
    assert_eq!(captures[1]["captured_at"], T0 + 20);
    // The memory names who said it first, and the capture who said it again.
    assert!(captures[0].get("actor").is_none());
    assert_eq!(captures[1]["actor"], json!({"kind": "human", "id": "dana"}));
    let derived = archive.find("provenance", "memory_id", &summary.to_string());
    assert_eq!(derived["derived_from"][0], dana.to_string());
    assert_eq!(derived["extractor"]["name"], "summarizer");

    let events: Vec<(String, u64)> = archive
        .records("lifecycle")
        .iter()
        .filter(|record| record["memory_id"] == dana.to_string())
        .map(|record| {
            (
                record["event"].as_str().unwrap().to_owned(),
                record["at"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        events,
        [("created".to_owned(), T0), ("merged".to_owned(), T0 + 21)]
    );

    // The graph hangs together, and a mention points at the words it names.
    let person = archive.find("entities", "canonical", "Dana Whitfield");
    let company = archive.find("entities", "canonical", "Acme Corp");
    let edge = archive.find("edges", "subject", person["id"].as_str().unwrap());
    assert_eq!(edge["predicate"], "works_at");
    assert_eq!(edge["object_entity"], company["id"]);
    assert_eq!(edge["sources"][0], dana.to_string());
    let mention = archive.find("mentions", "entity_id", person["id"].as_str().unwrap());
    let range =
        mention["start"].as_u64().unwrap() as usize..mention["end"].as_u64().unwrap() as usize;
    assert_eq!(&first[range], "Dana Whitfield");

    only_documented(&archive);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr006_two_scope_export_holds_one_scope() {
    let node = node().await;
    let (alice, bob) = (scope("alice"), scope("bob-the-other-owner"));
    let theirs = capture(&node, parts(&bob, "Wilma Bobsonly works at Bobco Corp.")).await;
    extract(&node, &bob, theirs).await;

    let ours = capture(&node, parts(&alice, "Dana Whitfield works at Acme Corp.")).await;
    // A memory of ours that names one of theirs: the id does not cross.
    let mut derived = parts(&alice, "Something noted from elsewhere.");
    derived.provenance = derived.provenance.derived(
        vec![theirs, ours],
        ExtractorVersion::new("summarizer", "1").unwrap(),
    );
    let derived = capture(&node, derived).await;
    extract(&node, &alice, ours).await;
    // An edge of ours that lists one of theirs as a source.
    let alice_id = ScopeId::of(&alice);
    node.exec(
        "INSERT INTO edge_source (scope_id, edge_id, memory_id)
         SELECT scope_id, edge_id, ?2 FROM edge WHERE scope_id = ?1",
        vec![Value::from(&alice_id), Value::from(theirs.to_string())],
    )
    .await;

    let bytes = bytes_of(&node, &alice, ExportOptions::default()).await;
    let archive = Archive::read(&bytes);
    for foreign in [
        "bob-the-other-owner",
        "Bobsonly",
        "Bobco",
        &theirs.to_string(),
        ScopeId::of(&bob).as_str(),
    ] {
        assert!(!holds(&bytes, foreign), "{foreign} crossed");
    }
    #[derive(serde::Deserialize)]
    struct Id {
        id: String,
    }
    let graph: Vec<Id> = node
        .handle()
        .query_consistent(
            "SELECT entity_id AS id FROM entity WHERE scope_id = ?1
             UNION ALL SELECT edge_id FROM edge WHERE scope_id = ?1",
            vec![Value::from(&ScopeId::of(&bob))],
        )
        .await
        .unwrap();
    assert!(graph.len() >= 3);
    for row in graph {
        assert!(!holds(&bytes, &row.id), "{} crossed", row.id);
    }
    assert_eq!(archive.records("memories").len(), 2);
    let derived = archive.find("provenance", "memory_id", &derived.to_string());
    assert_eq!(
        derived["derived_from"],
        serde_json::json!([ours.to_string()])
    );
    assert_eq!(
        archive.records("edges")[0]["sources"],
        serde_json::json!([ours.to_string()])
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erased_memory_leaves_a_tombstone_and_none_of_its_words() {
    let node = node().await;
    let alice = scope("alice");
    let kept = capture(&node, parts(&alice, "Dana Whitfield works at Acme Corp.")).await;
    let gone = capture(
        &node,
        parts(&alice, "Dana Whitfield works at Zebulon Corp."),
    )
    .await;
    extract(&node, &alice, kept).await;
    extract(&node, &alice, gone).await;
    // A literal drawn from the erased memory, on an edge 017 keeps.
    node.exec(
        "INSERT INTO edge (edge_id, scope_id, subject, predicate, object_literal, confidence,
            extractor, extractor_version, valid_from, status, created)
         SELECT 'edg-literal', scope_id, subject, predicate, 'zebulon-literal', 900, 'test', 1, 1,
            'active', 1 FROM edge WHERE scope_id = ?1 LIMIT 1",
        vec![Value::from(&ScopeId::of(&alice))],
    )
    .await;
    node.exec(
        "INSERT INTO edge_source (scope_id, edge_id, memory_id) VALUES (?1, 'edg-literal', ?2)",
        vec![
            Value::from(&ScopeId::of(&alice)),
            Value::from(gone.to_string()),
        ],
    )
    .await;
    let mut child = parts(&alice, "A note made from two others.");
    child.provenance = child.provenance.derived(
        vec![kept, gone],
        ExtractorVersion::new("summarizer", "1").unwrap(),
    );
    let child = capture(&node, child).await;

    let before = bytes_of(&node, &alice, ExportOptions::default()).await;
    for word in ["Zebulon", "zebulon-literal"] {
        assert!(holds(&before, word), "the fixture says {word}");
    }
    erase(&node, &alice, gone).await;
    let bytes = bytes_of(&node, &alice, ExportOptions::default()).await;
    let left: Vec<String> = String::from_utf8_lossy(&bytes)
        .lines()
        .filter(|line| line.to_lowercase().contains("ebulon"))
        .map(str::to_owned)
        .collect();
    assert!(left.is_empty(), "{left:#?}");

    let archive = Archive::read(&bytes);
    let tombstone = archive.memory(gone);
    let fields: Vec<&String> = tombstone.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "created",
            "history_truncated",
            "id",
            "kind",
            "origin_erased",
            "schema_version",
            "status",
            "updated"
        ]
    );
    assert_eq!(tombstone["status"], "erased");
    assert_eq!(archive.memory(child)["origin_erased"], true);
    // The entity both memories mention keeps its name; the other has none.
    archive.find("entities", "canonical", "Dana Whitfield");
    let nameless: Vec<Json> = archive
        .records("entities")
        .into_iter()
        .filter(|entity| entity.get("canonical").is_none())
        .collect();
    assert_eq!(nameless.len(), 1);
    assert_eq!(nameless[0]["aliases"], serde_json::json!([]));
    let literal = archive.find("edges", "id", "edg-literal");
    assert_eq!(literal["status"], "origin_erased");
    assert_eq!(literal["sources"], serde_json::json!([]));
    assert!(literal.get("object_literal").is_none());
    node.shutdown().await;
}

/// Only a concept is named by a wiki link (017 B-11).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_target_of_a_wiki_link_names_a_concept_and_nothing_else() {
    let node = node().await;
    let alice = scope("alice");
    let text = "See [[Initech|the shop]] and [[Hooli|them]].";
    let memory = capture(&node, parts(&alice, text)).await;
    for (id, kind, name, link) in [
        ("ent-one", "concept", "Initech", "[[Initech|the shop]]"),
        ("ent-two", "organization", "Hooli", "[[Hooli|them]]"),
    ] {
        let of = |more: Vec<Value>| {
            let mut all = vec![Value::from(&ScopeId::of(&alice)), Value::from(id)];
            all.extend(more);
            all
        };
        node.exec(
            "INSERT INTO entity (entity_id, scope_id, kind, canonical, first_seen,
                last_seen) VALUES (?2, ?1, ?3, ?4, 1, 1)",
            of(vec![Value::from(kind), Value::from(name)]),
        )
        .await;
        node.exec(
            "INSERT INTO entity_alias (scope_id, entity_id, alias, normalized)
             VALUES (?1, ?2, ?3, lower(?3))",
            of(vec![Value::from(name)]),
        )
        .await;
        let start = text.find(link).unwrap();
        node.exec(
            "INSERT INTO mention (scope_id, entity_id, memory_id, byte_start, byte_end,
                confidence, extractor, extractor_version) VALUES (?1, ?2, ?3, ?4, ?5, 900, 'test', 1)",
            of(vec![
                Value::from(memory.to_string()),
                Value::Integer(start.try_into().unwrap()),
                Value::Integer((start + link.len()).try_into().unwrap()),
            ]),
        )
        .await;
    }
    let archive = Archive::read(&bytes_of(&node, &alice, ExportOptions::default()).await);
    let concept = archive.find("entities", "id", "ent-one");
    assert_eq!(concept["canonical"], "Initech");
    assert_eq!(concept["aliases"], serde_json::json!(["Initech"]));
    let other = archive.find("entities", "id", "ent-two");
    assert!(other.get("canonical").is_none());
    assert_eq!(other["aliases"], serde_json::json!([]));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_lifecycle_state_is_exported_as_what_it_is() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let held = capture_from(&node, parts(&alice, "Held back."), Origin::Asserted).await;
    let old = capture(&node, parts(&alice, "The office is in Leeds.")).await;
    let new = capture(&node, parts(&alice, "The office is in York.")).await;
    let due = capture(&node, parts(&alice, "The offer is open.")).await;
    let mut txn = TxnBuilder::new();
    Lifecycle::new()
        .supersede(&store, &mut txn, &alice, old, new, at(50))
        .await
        .unwrap();
    Lifecycle::set_valid_until(&mut txn, &alice, due, Some(at(60)));
    store.txn(txn.into_statements()).await.unwrap();
    Lifecycle::new()
        .expire_due(&store, &alice, at(70), 10)
        .await
        .unwrap();

    let archive = Archive::read(&bytes_of(&node, &alice, ExportOptions::default()).await);
    let held = archive.memory(held);
    assert_eq!(
        (&held["status"], &held["text"]),
        (&"quarantined".into(), &"Held back.".into())
    );
    let replaced = archive.memory(old);
    assert_eq!(replaced["status"], "superseded");
    assert_eq!(replaced["superseded_by"], new.to_string());
    assert_eq!(replaced["text"], "The office is in Leeds.");
    let expired = archive.memory(due);
    assert_eq!(
        (&expired["status"], &expired["valid_until"]),
        (&"expired".into(), &(T0 + 60).into())
    );
    assert_eq!(archive.memory(new)["status"], "active");
    let ended = archive
        .records("lifecycle")
        .into_iter()
        .find(|event| event["event"] == "superseded")
        .unwrap();
    assert_eq!(ended["memory_id"], old.to_string());
    assert_eq!(ended["related"], new.to_string());
    assert_eq!(ended["at"], T0 + 50);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_scope_exports_an_archive_of_nothing() {
    let node = node().await;
    capture(&node, parts(&scope("bob"), "Not alice's.")).await;
    let archive = Archive::read(&bytes_of(&node, &scope("alice"), ExportOptions::default()).await);
    assert_eq!(archive.paths, ["manifest.json"]);
    assert_eq!(archive.manifest["files"], serde_json::json!([]));
    assert_eq!(archive.manifest["content_digest"], sha256(b""));
    assert!(archive.manifest["scope"].get("created").is_none());
    let counts = archive.manifest["counts"].as_object().unwrap();
    assert_eq!(counts.len(), KINDS.len());
    assert!(counts.values().all(|count| *count == 0));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_history_longer_than_the_source_returns_is_marked() {
    let node = node().await;
    let alice = scope("alice");
    let long = capture(&node, parts(&alice, "Said again and again.")).await;
    let short = capture(&node, parts(&alice, "Said once.")).await;
    node.exec(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 600)
         INSERT INTO memory_source (memory_id, ordinal, scope_id, source_system, captured_at, ingested_at)
         SELECT ?2, i, ?1, 'chat', ?3 + i, ?3 + i FROM n",
        vec![
            Value::from(&ScopeId::of(&alice)),
            Value::from(long.to_string()),
            Value::Integer(T0 as i64),
        ],
    )
    .await;
    let archive = Archive::read(&bytes_of(&node, &alice, ExportOptions::default()).await);
    assert_eq!(archive.memory(long)["history_truncated"], true);
    assert_eq!(archive.memory(short)["history_truncated"], false);
    let events = archive.records("lifecycle");
    assert_eq!(events.len(), 501, "500 of the long one's, and one");
    // The captures themselves are all here: only the timeline is capped.
    // These name no actor, as a capture from before the column does not.
    let captures = archive.records("provenance");
    assert_eq!(captures.len(), 602);
    assert!(captures.iter().all(|record| record.get("actor").is_none()));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_store_gives_one_archive_however_it_is_cut() {
    let node = node().await;
    let alice = scope("alice");
    for index in 0..130 {
        capture(&node, parts(&alice, &format!("Note number {index}."))).await;
    }
    let whole = bytes_of(&node, &alice, ExportOptions::default()).await;
    assert_eq!(
        whole,
        bytes_of(&node, &alice, ExportOptions::default()).await
    );
    // A recall trace and the list of what it names are no part of an archive
    // (018 D-13).
    for sql in [
        "INSERT INTO recall_trace
             (trace_id, scope_id, query_hash, recorded_at, expires_at, trace, listed)
         SELECT 'trace-a', scope_id, 'hash', 1, 2, json_array(id), 1 FROM memory LIMIT 1",
        "INSERT INTO recall_trace_memory (scope_id, memory_id, trace_id)
         SELECT scope_id, json_extract(trace, '$[0]'), trace_id FROM recall_trace",
    ] {
        let stored = node.handle().execute(sql, vec![]).await.unwrap();
        assert_eq!(stored.rows_affected, 1);
    }
    assert_eq!(
        whole,
        bytes_of(&node, &alice, ExportOptions::default()).await
    );
    let cut = ExportOptions {
        part_bytes: 2000,
        ..ExportOptions::default()
    };
    let cut = Archive::read(&bytes_of(&node, &alice, cut).await);
    let whole = Archive::read(&whole);
    assert_eq!(whole.records("memories").len(), 130);
    assert!(cut.files.contains_key("memories/000002.ndjson"));
    for kind in KINDS {
        assert_eq!(cut.records(kind), whole.records(kind), "{kind}");
    }
    node.shutdown().await;
}

/// A sink that erases a memory once the export has begun to write.
struct ErasingSink<'a> {
    node: &'a Node,
    scope: Scope,
    victim: Option<MemoryId>,
    bytes: Vec<u8>,
}

impl ArchiveSink for ErasingSink<'_> {
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.bytes.extend(bytes);
            if let Some(victim) = self.victim.take() {
                erase(self.node, &self.scope, victim).await;
            }
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erasure_during_the_export_fails_it() {
    let node = node().await;
    let alice = scope("alice");
    let victim = capture(&node, parts(&alice, "Here for a moment.")).await;
    capture(&node, parts(&alice, "Here to stay.")).await;
    let mut sink = ErasingSink {
        node: &node,
        scope: alice.clone(),
        victim: Some(victim),
        bytes: Vec::new(),
    };
    let options = ExportOptions {
        part_bytes: 1,
        ..ExportOptions::default()
    };
    let error = export(&node.handle(), &alice, &options, at(900), &mut sink)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Conflict(_)), "{error}");
    assert!(
        !holds(&sink.bytes, "manifest.json"),
        "no manifest, no archive"
    );
    let after = Archive::read(&bytes_of(&node, &alice, options).await);
    assert_eq!(after.memory(victim)["status"], "erased");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_carries_the_archive_and_a_reader_that_leaves_ends_it() {
    let node = node().await;
    let alice = scope("alice");
    capture(&node, parts(&alice, "Streamed.")).await;
    let run = |mut sender: tokio::sync::mpsc::Sender<Vec<u8>>| {
        let (store, alice) = (node.handle(), alice.clone());
        tokio::spawn(async move {
            export(
                &store,
                &alice,
                &ExportOptions::default(),
                at(900),
                &mut sender,
            )
            .await
        })
    };
    let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
    let task = run(sender);
    let mut streamed = Vec::new();
    while let Some(bytes) = receiver.recv().await {
        streamed.extend(bytes);
    }
    task.await.unwrap().unwrap();
    assert_eq!(
        streamed,
        bytes_of(&node, &alice, ExportOptions::default()).await
    );

    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    drop(receiver);
    assert!(matches!(run(sender).await.unwrap(), Err(Error::Io(_))));
    node.shutdown().await;
}

fn subject(value: &str) -> SubjectRef {
    SubjectRef {
        namespace: Namespace::new("travel").unwrap(),
        kind: SubjectKind::new("booking").unwrap(),
        key: SubjectKey::new(format!("booking-{value}")).unwrap(),
    }
}

/// Append one claim, optionally drawn from a memory.
async fn claim(
    node: &Node,
    scope: &Scope,
    n: u128,
    value: &str,
    source: Option<MemoryId>,
) -> ClaimId {
    let set: PredicateSet = serde_json::from_str(include_str!(
        "../../aicortex-claims/testdata/registries/travel-v1.json"
    ))
    .unwrap();
    let mut provenance = Provenance::captured(
        SourceRef::new(SourceSystem::new("mail").unwrap()),
        at(0),
        at(1),
    );
    provenance.derived_from.extend(source);
    let id = ClaimId::from_uuid(uuid::Uuid::from_u128(n));
    let proposal = ClaimProposal {
        id: ProposalId::from_uuid(uuid::Uuid::from_u128(1000 + n)),
        claim: Claim::new(ClaimParts {
            id,
            scope: scope.clone(),
            subject: subject(value),
            predicate: PredicateRef::parse("travel:booking.locator@1").unwrap(),
            value: ClaimValue::Text(value.to_owned()),
            slot: None,
            epistemic: EpistemicStatus::plain(Stance::Asserted).unwrap(),
            provenance,
        }),
        proposer: Actor::human(ActorId::new(scope.owner.as_str()).unwrap()),
        evidence: vec![Evidence::UserStatement {
            by: scope.owner.clone(),
            authority: AuthorityLevel::UserAsserted,
        }],
        relations: Vec::new(),
        proposed_at: at(2),
    };
    let context = ClaimContext {
        sources: source
            .map(|id| (id, aicortex_gate::SourceState::Available))
            .into_iter()
            .collect(),
        targets: BTreeMap::new(),
    };
    let admitted = match Gate::standard().evaluate_claim(
        &proposal,
        &RegistrySnapshot::from_sets([set]).unwrap(),
        &AdmissionPolicy::initial(),
        &context,
    ) {
        ClaimVerdict::Admit(admitted) => *admitted,
        other => panic!("claim refused: {other:?}"),
    };
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_append(
        &mut txn,
        &ClaimHistory::new(),
        &[ClaimAppend {
            admitted: &admitted,
            valid: ValidTime::Timeless,
            source_time: None,
            source_seq: None,
            valid_time_mode: ValidTimeMode::Timeless,
            supersession: SupersessionRule::ExplicitOnly,
            hostile_content: false,
        }],
        &Sub::new("writer"),
        at(3),
        &work(scope, &id.to_string()),
    )
    .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
    id
}

/// Relate a claim to a memory it was derived from.
async fn relate(node: &Node, scope: &Scope, from: ClaimId, to: MemoryId) {
    let provenance = parts(scope, "x").provenance;
    let target = RelationTarget::Memory(to);
    let relation = ClaimRelation::new(from, RelationKind::DerivedFrom, target, provenance).unwrap();
    node.exec(
        "INSERT INTO claim_relation VALUES (?1, ?2, 'derived_from', 'memory', ?3, 1, 1,
            'inferred', ?4)",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(from.to_string()),
            Value::from(to.to_string()),
            Value::from(serde_json::to_string(&relation).unwrap()),
        ],
    )
    .await;
}

async fn retract(node: &Node, scope: &Scope, target: ClaimId, reason: &str) {
    let request = RetractionRequest {
        scope: scope.clone(),
        target,
        reason: reason.to_owned(),
        by: Actor::human(ActorId::new(scope.owner.as_str()).unwrap()),
        provenance: parts(scope, "x").provenance,
    };
    let targets = ClaimAdmissionRepo::targets(&node.handle(), scope, [target])
        .await
        .unwrap();
    let context = ClaimContext {
        sources: BTreeMap::new(),
        targets,
    };
    let admitted = match Gate::standard().evaluate_retraction(&request, &context) {
        RetractionVerdict::Admit(admitted) => *admitted,
        RetractionVerdict::Refuse(reason) => panic!("retraction refused: {reason:?}"),
    };
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_retraction(&mut txn, &admitted, &scope.owner, at(4)).unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_claim_history_is_exported_and_crosses_no_scope() {
    let node = node().await;
    let (alice, bob) = (scope("alice"), scope("bob"));
    let theirs = capture(&node, parts(&bob, "Bob's own note.")).await;
    let their_claim = claim(&node, &bob, 77, "PNR-BOB", Some(theirs)).await;
    retract(&node, &bob, their_claim, "bobs reason").await;
    let ours = capture(&node, parts(&alice, "Booked as PNR-ONE.")).await;
    let booked = claim(&node, &alice, 1, "PNR-ONE", Some(ours)).await;
    relate(&node, &alice, booked, ours).await;
    retract(&node, &alice, booked, "cancelled").await;
    // Relations of ours that end in their scope do not cross.
    relate(&node, &alice, booked, theirs).await;
    node.exec(
        "INSERT INTO claim_relation VALUES (?1, ?2, 'contradicts', 'claim', ?3, 1, 1,
            'inferred', NULL)",
        vec![
            Value::from(&ScopeId::of(&alice)),
            Value::from(booked.to_string()),
            Value::from(their_claim.to_string()),
        ],
    )
    .await;

    let bytes = bytes_of(&node, &alice, ExportOptions::default()).await;
    let archive = Archive::read(&bytes);
    for foreign in [
        "PNR-BOB",
        "bobs reason",
        &theirs.to_string(),
        &their_claim.to_string(),
    ] {
        assert!(!holds(&bytes, foreign), "{foreign} crossed");
    }
    let claim = archive.find("claims", "id", &booked.to_string());
    assert_eq!(claim["erased"], false);
    assert_eq!(claim["value"]["type"], "text");
    assert_eq!(claim["value"]["text"], "PNR-ONE");
    assert_eq!(claim["subject"]["key"], "booking-PNR-ONE");
    assert_eq!(claim["valid"]["kind"], "timeless");
    assert_eq!(claim["provenance"]["derived_from"][0], ours.to_string());
    let relation = archive.find("claim_relations", "from", &booked.to_string());
    assert_eq!(relation["to_kind"], "memory");
    assert_eq!(relation["to"], ours.to_string());
    let retraction = archive.find("claim_retractions", "claim_id", &booked.to_string());
    assert_eq!(retraction["reason"], "cancelled");
    only_documented(&archive);
    node.shutdown().await;
}

/// A sink that commits a transaction once the export has begun to write.
struct CommittingSink<'a> {
    node: &'a Node,
    txn: Option<TxnBuilder>,
    bytes: Vec<u8>,
}

impl ArchiveSink for CommittingSink<'_> {
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.bytes.extend(bytes);
            if let Some(txn) = self.txn.take() {
                self.node.handle().txn(txn.into_statements()).await?;
            }
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_erased_during_the_export_fails_it() {
    let node = node().await;
    let (alice, bob) = (scope("alice"), scope("bob"));
    capture(&node, parts(&alice, "A note.")).await;
    let ours = claim(&node, &alice, 1, "PNR-ONE", None).await;
    let theirs = claim(&node, &bob, 2, "PNR-BOB", None).await;
    let options = ExportOptions {
        part_bytes: 1,
        ..ExportOptions::default()
    };
    // Bob's erasure changes nothing in Alice's scope.
    for (of, key, gone, fails) in [
        (&bob, "PNR-BOB", theirs, false),
        (&alice, "PNR-ONE", ours, true),
    ] {
        let mut txn = TxnBuilder::new();
        ClaimRepo::stage_erase(&mut txn, of, &subject(key), gone);
        let mut sink = CommittingSink {
            node: &node,
            txn: Some(txn),
            bytes: Vec::new(),
        };
        let outcome = export(&node.handle(), &alice, &options, at(900), &mut sink).await;
        assert!(sink.txn.is_none(), "the erasure ran");
        assert_eq!(holds(&sink.bytes, "manifest.json"), !fails);
        if fails {
            let error = outcome.unwrap_err();
            assert!(matches!(error, Error::Conflict(_)), "{error}");
        } else {
            outcome.unwrap();
        }
    }
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erased_claim_leaves_its_place_and_none_of_its_words() {
    let node = node().await;
    let alice = scope("alice");
    let note = capture(&node, parts(&alice, "A note.")).await;
    let gone = capture(&node, parts(&alice, "Another note.")).await;
    let lost = claim(&node, &alice, 1, "ZEBULON", None).await;
    relate(&node, &alice, lost, note).await;
    retract(&node, &alice, lost, "ZEBULON folded").await;
    let marked = claim(&node, &alice, 2, "PNR-TWO", Some(gone)).await;
    erase(&node, &alice, gone).await;
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_erase(&mut txn, &alice, &subject("ZEBULON"), lost);
    node.handle().txn(txn.into_statements()).await.unwrap();

    let bytes = bytes_of(&node, &alice, ExportOptions::default()).await;
    assert!(!holds(&bytes, "ZEBULON"));
    let archive = Archive::read(&bytes);
    let erased = archive.find("claims", "id", &lost.to_string());
    assert_eq!(erased["erased"], true);
    assert!(erased.get("subject").is_none() && erased.get("value").is_none());
    let retraction = archive.find("claim_retractions", "claim_id", &lost.to_string());
    assert!(retraction.get("reason").is_none(), "{retraction}");
    let relation = archive.find("claim_relations", "from", &lost.to_string());
    assert!(relation.get("provenance").is_none(), "{relation}");
    // 014 keeps what was made from an erased memory, and marks it.
    let marked = archive.find("claims", "id", &marked.to_string());
    assert_eq!(marked["origin_erased"], true);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vectors_are_left_out_until_asked_for_and_name_their_model() {
    let node = node().await;
    let alice = scope("alice");
    let mut ids = Vec::new();
    for index in 0..3_u8 {
        let id = capture(&node, parts(&alice, &format!("Embedded note {index}."))).await;
        ids.push(id);
    }
    node.exec(
        "INSERT INTO embedding_model (model_id, revision, dims, normalized, first_seen, active)
         VALUES ('new-model', 2, 2, 1, 1, 1), ('old-model', 1, 2, 1, 1, 0)",
        vec![],
    )
    .await;
    for (index, id) in ids.iter().enumerate() {
        for revision in [1, 2] {
            let vector = [index as f32, revision as f32];
            let row = vec![
                Value::from(&ScopeId::of(&alice)),
                Value::from(id.to_string()),
                Value::Integer(revision),
                Value::Blob(
                    vector
                        .iter()
                        .flat_map(|value| value.to_le_bytes())
                        .collect(),
                ),
            ];
            node.exec(
                "INSERT INTO chunk SELECT ?2 || ?3, ?1, ?2, ?3, 0, 0, 5 WHERE ?4 IS NOT NULL",
                row.clone(),
            )
            .await;
            node.exec(
                "INSERT INTO embedding SELECT ?1, ?2, model_id, ?3, 0, 2, 1, ?4, 1
                 FROM embedding_model WHERE revision = ?3",
                row,
            )
            .await;
        }
    }
    let plain = Archive::read(&bytes_of(&node, &alice, ExportOptions::default()).await);
    assert!(plain.manifest.get("embeddings").is_none());
    assert!(
        !plain
            .paths
            .iter()
            .any(|path| path.starts_with("embeddings/"))
    );

    erase(&node, &alice, ids[1]).await;
    let options = ExportOptions {
        embeddings: true,
        part_bytes: 8,
        ..ExportOptions::default()
    };
    let archive = Archive::read(&bytes_of(&node, &alice, options).await);
    assert_eq!(archive.manifest["embeddings"]["model_id"], "new-model");
    assert_eq!(archive.manifest["embeddings"]["encoding"], "f32-le");
    let mut read = Vec::new();
    for (number, line) in archive.records("embeddings").iter().enumerate() {
        assert_eq!(
            (&line["model_id"], &line["dims"]),
            (&"new-model".into(), &2.into())
        );
        let vectors = &archive.files[&format!("embeddings/{:06}.f32", number + 1)];
        let values: Vec<f32> = vectors
            .chunks(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
        read.push((line["memory_id"].as_str().unwrap().to_owned(), values));
    }
    assert_eq!(
        read,
        [
            (ids[0].to_string(), vec![0.0, 2.0]),
            (ids[2].to_string(), vec![2.0, 2.0])
        ]
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_an_earlier_archive_claimed_of_a_capture_is_exported_with_it() {
    let node = node().await;
    let alice = scope("alice");
    let id = capture(&node, parts(&alice, "Said before.")).await;
    let mut again = parts(&alice, "Said before.");
    again.id = MemoryId::now_v7();
    capture(&node, again).await;
    let claim =
        |ordinal: u32| json!({"ordinal": ordinal, "actor": {"kind": "human", "id": "dana"}});
    for ordinal in 0..2_u32 {
        node.exec(
            "UPDATE memory_source SET claimed = ?1 WHERE scope_id = ?2 AND ordinal = ?3",
            vec![
                Value::from(claim(ordinal).to_string()),
                Value::from(&ScopeId::of(&alice)),
                Value::from(ordinal),
            ],
        )
        .await;
    }
    let bytes = bytes_of(&node, &alice, ExportOptions::default()).await;
    let archive = Archive::read(&bytes);
    only_documented(&archive);
    let records = archive.records("provenance");
    assert_eq!(records.len(), 2);
    for record in records {
        assert_eq!(record["memory_id"], id.to_string());
        let ordinal = u32::try_from(record["ordinal"].as_u64().unwrap()).unwrap();
        assert_eq!(record["claimed"], claim(ordinal));
    }
    node.shutdown().await;
}
