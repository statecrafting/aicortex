//! The importer of the graph (spec 042 B-5, FR-001, D-27 to D-33): entities,
//! aliases, mentions, and merges.

use aicortex_graph::{EntityId, merge};
use aicortex_ingest::portable::import::{ImportError, Note};
use aicortex_store::ImportRepo;

use super::importing::{
    NOW, archive_of, noted, notes, origin_of, read_from, read_through, record, said, take, uuid,
    with,
};
use super::reading::{Files, file, good, ndjson};
use super::*;

const TEXT: &str = "Dana Whitfield works at Acme Corp.";

pub(super) fn entity(name: &str, kind: &str, names: &[&str]) -> Json {
    json!({"schema_version": 1, "id": name, "kind": kind, "canonical": names.first(),
        "aliases": names, "first_seen": T0, "last_seen": T0})
}

/// The entity `id` where memory `number`, which says `text`, has `name`.
pub(super) fn mention(number: u32, text: &str, id: &str, name: &str) -> Json {
    let start = text.find(name).unwrap();
    json!({"schema_version": 1, "memory_id": uuid(number), "entity_id": id, "start": start,
        "end": start + name.len(), "confidence": 900, "extractor": "pattern",
        "extractor_version": 2})
}

pub(super) fn merged(id: &str, survivor: &str, absorbed: &str) -> Json {
    json!({"schema_version": 1, "id": id, "survivor": survivor, "absorbed": absorbed,
        "merged_at": T0, "retain_until": T0 + 100})
}

fn into(entity: Json, survivor: &str) -> Json {
    with(entity, json!({"merged_into": survivor, "merged_at": T0}))
}

#[derive(serde::Deserialize)]
struct Row {
    row: String,
}

/// Rows of the graph of a scope, sorted, with names for ids.
pub(super) async fn rows(node: &Node, scope: &Scope, sql: &'static str) -> Vec<String> {
    let store = node.handle();
    let params = vec![Value::from(&ScopeId::of(scope))];
    let rows: Vec<Row> = store.query_consistent(sql, params).await.unwrap();
    rows.into_iter().map(|row| row.row).collect()
}

pub(super) async fn entities(node: &Node, scope: &Scope) -> Vec<String> {
    let sql = "SELECT e.canonical || ' (' || e.kind || ')' || COALESCE(' > ' || s.canonical, '')
            || ' ' || (SELECT group_concat(alias, '|') FROM (SELECT alias FROM entity_alias a
                WHERE a.scope_id = e.scope_id AND a.entity_id = e.entity_id ORDER BY alias))
            AS row
         FROM entity e LEFT JOIN entity s ON s.scope_id = e.scope_id
            AND s.entity_id = e.merged_into
         WHERE e.scope_id = ?1 ORDER BY row";
    rows(node, scope, sql).await
}

async fn mentions(node: &Node, scope: &Scope) -> Vec<String> {
    let sql = "SELECT e.canonical || ' ' || m.byte_start || '-' || m.byte_end AS row
         FROM mention m JOIN entity e ON e.scope_id = m.scope_id AND e.entity_id = m.entity_id
         WHERE m.scope_id = ?1 ORDER BY row";
    rows(node, scope, sql).await
}

/// Every row of the graph and of the import's tables.
pub(super) async fn whole(node: &Node, scope: &Scope) -> Vec<String> {
    let sql = "SELECT 'e' || json_array(entity_id, kind, canonical, first_seen, last_seen,
            merged_into, merged_at) AS row FROM entity WHERE scope_id = ?1
         UNION ALL SELECT 'a' || json_array(entity_id, alias, normalized) FROM entity_alias
            WHERE scope_id = ?1
         UNION ALL SELECT 'm' || json_array(memory_id, entity_id, byte_start, byte_end,
            confidence, extractor, extractor_version) FROM mention WHERE scope_id = ?1
         UNION ALL SELECT 'j' || json_array(merge_id, survivor, absorbed, merged_at,
            retain_until, reversed_at) FROM entity_merge WHERE scope_id = ?1
         UNION ALL SELECT 'g' || json_array(edge_id, subject, predicate, object_entity,
            object_literal, extractor, status, valid_from, valid_until) FROM edge
            WHERE scope_id = ?1
         UNION ALL SELECT 's' || json_array(edge_id, memory_id) FROM edge_source
            WHERE scope_id = ?1
         UNION ALL SELECT 'c' || json_array(edge_a, edge_b, status, detected)
            FROM contradiction WHERE scope_id = ?1
         UNION ALL SELECT 'i' || json_array(archive, kind, original_id, local_id, created,
            awaits) FROM import_map WHERE scope_id = ?1
         UNION ALL SELECT 'n' || json_array(archive, kind, record, note, count)
            FROM import_note WHERE scope_id = ?1
         ORDER BY row";
    rows(node, scope, sql).await
}

pub(super) async fn entity_id(node: &Node, scope: &Scope, name: &str) -> EntityId {
    let store = node.handle();
    let rows: Vec<Row> = store
        .query_consistent(
            "SELECT entity_id AS row FROM entity WHERE scope_id = ?1 AND canonical = ?2",
            vec![Value::from(&ScopeId::of(scope)), Value::from(name)],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "{name}");
    EntityId::new(rows[0].row.as_str())
}

const KINDS: [&str; 5] = [
    "entities",
    "entity_merges",
    "mentions",
    "edges",
    "contradictions",
];

/// The graph of an archive with names for ids, and without what an import
/// changes on purpose. An edge is named by what it says.
pub(super) fn named(archive: &Archive) -> BTreeMap<&'static str, Vec<String>> {
    let mut names = BTreeMap::new();
    for (kind, field) in [("memories", "text"), ("entities", "canonical")] {
        for record in archive.records(kind) {
            let name = record[field].as_str().unwrap_or("?").to_owned();
            names.insert(record["id"].as_str().unwrap().to_owned(), name);
        }
    }
    for edge in archive.records("edges") {
        let name = |field: &str| edge[field].as_str().and_then(|id| names.get(id));
        let ends = (name("subject"), name("object_entity"));
        let name = format!("{ends:?} {} {}", edge["predicate"], edge["status"]);
        names.insert(edge["id"].as_str().unwrap().to_owned(), name);
    }
    let line = |kind: &str, mut record: Json| {
        if ["entity_merges", "contradictions"].contains(&kind) {
            record["id"] = Json::Null;
        }
        // Which of two edges comes first depends on their ids.
        if kind == "contradictions" {
            let pair = [record["edge_a"].take(), record["edge_b"].take()];
            record["edges"] = pair.to_vec().into();
        }
        for value in record.as_object_mut().unwrap().values_mut() {
            let list = match value {
                Json::Array(list) => list.as_mut_slice(),
                one => std::slice::from_mut(one),
            };
            for value in &mut *list {
                if let Json::String(text) = value {
                    let known = names.get(text).unwrap_or(text);
                    *text = known.strip_prefix("archive:").unwrap_or(known).to_owned();
                }
            }
            list.sort_by_key(Json::to_string);
        }
        record.to_string()
    };
    KINDS
        .into_iter()
        .map(|kind| {
            let records = archive.records(kind).into_iter();
            let mut lines: Vec<String> = records.map(|record| line(kind, record)).collect();
            lines.sort();
            (kind, lines)
        })
        .collect()
}

pub(super) async fn exported(node: &Node, scope: &Scope) -> BTreeMap<&'static str, Vec<String>> {
    let bytes = bytes_of(node, scope, ExportOptions::default()).await;
    named(&Archive::read(&bytes))
}

/// A graph made by the live system, with an alias, a merge, an edge with two
/// sources, and one that contradicts it.
async fn live(node: &Node, alice: &Scope) -> Vec<u8> {
    for text in [
        TEXT,
        "ACME CORP hired again: Dana Whitfield works at ACME CORP.",
        "Dana Whitfield works at Globex.",
        "Dana Whitfield Jones works on Apollo.",
    ] {
        let id = capture(node, parts(alice, text)).await;
        extract(node, alice, id).await;
    }
    let scope = ScopeId::of(alice);
    let survivor = entity_id(node, alice, "Dana Whitfield").await;
    let absorbed = entity_id(node, alice, "Dana Whitfield Jones").await;
    let store = node.handle();
    merge(&store, scope.as_str(), &survivor, &absorbed, at(200))
        .await
        .unwrap();
    bytes_of(node, alice, ExportOptions::default()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_a_round_trip_reproduces_the_entities_and_a_second_run_changes_nothing() {
    let node = node().await;
    let (alice, bob, carol) = (scope("alice"), scope("bob"), scope("carol"));
    let bytes = live(&node, &alice).await;
    let before = whole(&node, &alice).await;
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(notes(&report), []);
    let ours = named(&Archive::read(&bytes));
    assert_eq!(exported(&node, &bob).await, ours);
    assert!(ours.values().all(|lines| !lines.is_empty()));
    let known = entities(&node, &bob).await;
    let acme = "Acme Corp (organization) ACME CORP|Acme Corp".to_owned();
    assert!(known.contains(&acme), "{known:?}");

    // New ids, mapped, and nothing of the other scope is touched or shared.
    let after = whole(&node, &bob).await;
    let original = entity_id(&node, &alice, "Acme Corp").await;
    let local = entity_id(&node, &bob, "Acme Corp").await;
    assert_ne!(original, local);
    let of_acme = |row: &&String| row.starts_with('i') && row.contains(original.as_str());
    let map: Vec<&String> = after.iter().filter(of_acme).collect();
    assert!(map.len() == 1 && map[0].contains(local.as_str()), "{map:?}");
    assert_eq!(whole(&node, &alice).await, before);
    assert_eq!(take(&node, &bob, &bytes).await.notes, report.notes);
    assert_eq!(whole(&node, &bob).await, after);

    // Reading a memory again here finds the same graph, and an archive of
    // an imported scope can be imported too.
    let memory = said(&node, &bob, TEXT).await;
    extract(&node, &bob, memory.id).await;
    assert_eq!(entities(&node, &bob).await, known);
    let theirs = bytes_of(&node, &bob, ExportOptions::default()).await;
    take(&node, &carol, &theirs).await;
    assert_eq!(entities(&node, &carol).await, known);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_cut_in_the_graph_goes_on_and_makes_the_same() {
    let node = node().await;
    let (alice, bob, dave) = (scope("alice"), scope("bob"), scope("dave"));
    let bytes = live(&node, &alice).await;
    // One file and one phase further each time.
    let (mut cuts, mut named, mut unmerged) = (0, false, false);
    while let Err(error) = read_from(&node, &bob, &bytes, 1).await {
        assert!(matches!(error, ImportError::Archive(_)), "{error}");
        let rows = whole(&node, &bob).await;
        let has = |kind: char| rows.iter().any(|row| row.starts_with(kind));
        named |= has('m') && !has('e');
        unmerged |= has('e') && !has('j');
        cuts += 1;
        assert!(cuts < 100, "it gets on");
    }
    assert!(
        named && unmerged,
        "it stopped after the mentions and the names"
    );
    assert_eq!(exported(&node, &bob).await, exported(&node, &alice).await);

    // More mentions than one transaction holds, each stored once.
    let text = "Acme ".repeat(400);
    let memories: Vec<Json> = (0..10).map(|n| record(n, &format!("{text}{n}"))).collect();
    let mut all = Vec::new();
    for number in 0..10 {
        for word in 0..400 {
            let range = json!({"start": word * 5, "end": word * 5 + 4});
            all.push(with(mention(number, "Acme", "acme", "Acme"), range));
        }
    }
    let acme = [entity("acme", "organization", &["Acme"])];
    let files: Files = vec![
        file("memories/000001.ndjson", ndjson(&memories)),
        file("entities/000001.ndjson", ndjson(&acme)),
        file("mentions/000001.ndjson", ndjson(&all[..2000])),
        file("mentions/000002.ndjson", ndjson(&all[2000..3999])),
        file("mentions/000003.ndjson", ndjson(&all[3999..])),
    ];
    let bytes = good(&files);
    let mut seen = Vec::new();
    while let Err(error) = read_from(&node, &dave, &bytes, 2).await {
        assert!(matches!(error, ImportError::Archive(_)), "{error}");
        assert!(seen.len() < 20, "it gets on");
        let rows = whole(&node, &dave).await;
        seen.push(rows.iter().filter(|row| row.starts_with('m')).count());
    }
    assert!(seen.iter().any(|n| (1..4000).contains(n)), "{seen:?}");
    assert_eq!(mentions(&node, &dave).await.len(), 4000);
    node.shutdown().await;
}

/// Memories 1 to 5 each say that somebody works at Acme.
pub(super) fn staff() -> (Vec<Json>, Vec<(&'static str, Vec<Json>)>) {
    let (mut memories, mut mentions) = (Vec::new(), Vec::new());
    let mut entities = vec![entity("acme", "organization", &["Acme"])];
    for (number, name) in (1..).zip(["Ann", "Ben", "Cay", "Dan", "Eve"]) {
        let text = format!("{name} works at Acme.");
        entities.push(entity(name, "person", &[name]));
        mentions.push(mention(number, &text, name, name));
        mentions.push(mention(number, &text, "acme", "Acme"));
        memories.push(record(number, &text));
    }
    let graph = vec![("entities", entities), ("mentions", mentions)];
    (memories, graph)
}

pub(super) fn build(memories: &[Json], graph: &[(&str, Vec<Json>)]) -> Vec<u8> {
    let origins: Vec<Json> = memories
        .iter()
        .map(|memory| with(origin_of(0, 0), json!({"memory_id": memory["id"]})))
        .collect();
    let mut kinds: Vec<(&str, &[Json])> = vec![("memories", memories), ("provenance", &origins)];
    kinds.extend(graph.iter().map(|(kind, list)| (*kind, list.as_slice())));
    archive_of(&kinds)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_memory_the_import_stored_supports_the_graph() {
    let node = node().await;
    let bob = scope("bob");
    let (mut memories, graph) = staff();
    // One was here before, one was erased here, one is held back, and one is
    // not in the archive.
    capture(&node, parts(&bob, "Ben works at Acme.")).await;
    memories[1]["kind"] = "observation".into();
    take(&node, &bob, &build(&memories[2..3], &[])).await;
    let gone = said(&node, &bob, "Cay works at Acme.").await.id;
    erase(&node, &bob, gone).await;
    memories[3]["status"] = "quarantined".into();
    memories.remove(4);
    let report = take(&node, &bob, &build(&memories, &graph)).await;

    let left = ["Acme (organization) Acme", "Ann (person) Ann"];
    assert_eq!(entities(&node, &bob).await, left);
    assert_eq!(mentions(&node, &bob).await, ["Acme 13-17", "Ann 0-3"]);
    // The memory and its two mentions.
    let erased = noted(&node, &bob, &report, Note::ErasedHere).await;
    assert_eq!(erased, [uuid(3).as_str(), "1:5", "1:6"]);
    // Four people, and the mentions of the three others that are not here.
    let without = noted(&node, &bob, &report, Note::Unsupported).await;
    assert_eq!(without.len(), 4 + 6);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erasure_during_an_import_reaches_what_it_has_and_what_is_to_come() {
    let node = node().await;
    let (bob, store) = (scope("bob"), node.handle());
    let (memories, mut graph) = staff();
    graph.push(("entity_merges", vec![merged("m", "Ann", "Zoe")]));
    let bytes = build(&memories, &graph);
    // Stop once the mentions are in, and once the entities have their names.
    for (name, kind) in [("Ann", 'm'), ("Ben", 'e')] {
        let has = async || {
            let rows = whole(&node, &bob).await;
            rows.iter().any(|row| row.starts_with(kind))
        };
        while !has().await {
            read_from(&node, &bob, &bytes, 1).await.unwrap_err();
        }
        let memory = said(&node, &bob, &format!("{name} works at Acme.")).await;
        erase(&node, &bob, memory.id).await;
    }
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(mentions(&node, &bob).await.len(), 6);
    let rows = whole(&node, &bob).await;
    assert!(!rows.iter().any(|row| row.contains("\"Ann\"")), "{rows:?}");
    assert_eq!(
        notes(&report),
        [("unresolved", 1, 1), ("unsupported", 1, 1)]
    );

    // What was read before an erasure is not committed after it.
    let repo = ImportRepo::new(&bob, &report.archive);
    let count = repo.erasures(&store).await.unwrap();
    assert_eq!(count, 2);
    store.txn(vec![repo.guard_erasures(count)]).await.unwrap();
    let memory = said(&node, &bob, "Cay works at Acme.").await;
    erase(&node, &bob, memory.id).await;
    let late = store.txn(vec![repo.guard_erasures(count)]).await;
    assert!(late.is_err());

    // An erasure afterwards reaches the graph as it reaches any other.
    assert_eq!(mentions(&node, &bob).await.len(), 4);
    let authority = Authority::of(bob.owner.clone()).because("subject_request");
    Eraser::new()
        .erase_scope(&store, &node.ledger, &bob, &authority, 100, at(600))
        .await
        .unwrap();
    assert_eq!(whole(&node, &bob).await, Vec::<String>::new());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_written_to_do_harm_do_none() {
    let node = node().await;
    let (alice, bob) = (scope("alice"), scope("bob"));
    let theirs = capture(&node, parts(&alice, TEXT)).await;
    extract(&node, &alice, theirs).await;
    let foreign = entity_id(&node, &alice, "Acme Corp").await;
    let before = whole(&node, &alice).await;

    let text = "Ann, Bob and Cay work at Acme with SECRET.";
    // A circle of merges, a name and an entity nobody mentions, a kind nobody
    // knows, an id again, and a time that has not come.
    let late = json!({"first_seen": NOW + 50, "last_seen": u64::MAX});
    let people = vec![
        into(entity("Ann", "person", &["Ann"]), "Bob"),
        into(entity("Bob", "person", &["Bob"]), "Ann"),
        into(entity("Cay", "person", &["Cay", "THE OWNER"]), "Cay"),
        with(entity("acme", "organization", &["Acme"]), late),
        entity("ghost", "person", &["GHOST"]),
        entity("odd", "deity", &["Acme"]),
        entity("Ann", "person", &["Bob"]),
    ];
    let good = mention(1, text, "acme", "Acme");
    let mut found = vec![with(good.clone(), json!({"extractor": "confirmed by bob"}))];
    found.extend(["Ann", "Bob", "Cay"].map(|name| mention(1, text, name, name)));
    for fields in [
        json!({}),
        json!({"start": 9, "end": 9}),
        json!({"start": 40, "end": 90}),
        json!({"start": 0, "end": 5_000_000_000_u64}),
        json!({"start": 0, "end": 600}),
        json!({"confidence": 100}),
        json!({"confidence": 5000}),
        json!({"entity_id": foreign.as_str()}),
        json!({"memory_id": theirs.to_string()}),
        json!({"memory_id": "SECRET"}),
    ] {
        found.push(with(good.clone(), fields));
    }
    let merges = vec![
        merged("m1", "Bob", "Ann"),
        merged("m2", "Ann", "Bob"),
        merged("m3", "Cay", "Cay"),
        merged("m4", foreign.as_str(), "Cay"),
        merged("m5", "Bob", "Cay"),
        merged("m1", "Bob", "Ann"),
    ];
    let graph = [
        ("entities", people),
        ("mentions", found),
        ("entity_merges", merges),
    ];
    let report = take(&node, &bob, &build(&[record(1, text)], &graph)).await;
    let left = [
        "Acme (organization) Acme",
        "Ann (person) > Bob Ann",
        "Bob (person) Bob",
        "Cay (person) Cay",
    ];
    assert_eq!(entities(&node, &bob).await, left);
    assert_eq!(mentions(&node, &bob).await.len(), 4);
    let all = whole(&node, &bob).await;
    let late = (NOW + 50).to_string();
    let never = [
        "OWNER",
        "GHOST",
        "SECRET",
        foreign.as_str(),
        "confirmed",
        &late,
    ];
    for never in never {
        assert!(!all.iter().any(|row| row.contains(never)), "{never}");
    }
    assert!(all.iter().any(|row| row.contains("\"archive:unnamed\"")));
    // Unresolved: a mention, four merges, and the two that wait for one.
    let expected = [
        ("duplicate", 3),
        ("malformed", 7),
        ("over_limit", 1),
        ("time_adjusted", 1),
        ("unresolved", 7),
        ("unsupported", 3),
    ];
    let counted: BTreeMap<_, _> = notes(&report).into_iter().map(|(n, r, _)| (n, r)).collect();
    assert_eq!(counted, BTreeMap::from(expected));
    assert_eq!(whole(&node, &alice).await, before);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_that_is_known_here_means_who_it_means_here() {
    let node = node().await;
    let (bob, carol) = (scope("bob"), scope("carol"));
    let here = capture(&node, parts(&bob, TEXT)).await;
    extract(&node, &bob, here).await;
    let dana = entity_id(&node, &bob, "Dana Whitfield").await;
    let texts = [
        "ACME CORP hired Dana Whitfield.",
        "Dana Whitfield, called Didi, left [[Initech|the shop]] for [[Hooli|them]].",
    ];
    let graph = [
        (
            "entities",
            vec![
                entity("acme", "organization", &["ACME CORP"]),
                entity("dana", "person", &["Dana Whitfield"]),
                // Dana of this scope, or another one? The archive cannot say.
                entity("didi", "person", &["Dana Whitfield", "Didi"]),
                entity("ini", "concept", &["Initech"]),
                // Only a concept is named by a link (017 B-11).
                entity("hooli", "organization", &["Hooli"]),
            ],
        ),
        (
            "mentions",
            vec![
                mention(1, texts[0], "acme", "ACME CORP"),
                mention(1, texts[0], "dana", "Dana Whitfield"),
                mention(2, texts[1], "didi", "Dana Whitfield"),
                mention(2, texts[1], "didi", "Didi"),
                mention(2, texts[1], "ini", "[[Initech|the shop]]"),
                mention(2, texts[1], "hooli", "[[Hooli|them]]"),
            ],
        ),
        ("entity_merges", vec![merged("m", "ini", "acme")]),
    ];
    let bytes = build(&[record(1, texts[0]), record(2, texts[1])], &graph);
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(entity_id(&node, &bob, "Dana Whitfield").await, dana);
    let known = [
        "Acme Corp (organization) ACME CORP|Acme Corp",
        "Dana Whitfield (person) Dana Whitfield",
        "Initech (concept) Initech",
    ];
    assert_eq!(entities(&node, &bob).await, known);
    assert_eq!(mentions(&node, &bob).await.len(), 5);
    let ambiguous = noted(&node, &bob, &report, Note::Ambiguous).await;
    assert_eq!(ambiguous, ["1:3"]);
    let unsupported = noted(&node, &bob, &report, Note::Unsupported).await;
    assert_eq!(unsupported, ["1:5"]);
    // What was here is not merged on an archive's word.
    let unresolved = noted(&node, &bob, &report, Note::Unresolved).await;
    assert_eq!(unresolved, ["1:1"]);

    // The target of a wiki link is a name, and is exported as one.
    let again = bytes_of(&node, &bob, ExportOptions::default()).await;
    assert_eq!(notes(&take(&node, &carol, &again).await), []);
    assert_eq!(entities(&node, &carol).await, known);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_entity_at_every_limit_fits_a_transaction() {
    let node = node().await;
    let bob = scope("bob");
    // As many of the longest names as are kept, and one entity with more.
    let name = |n: usize| format!("{n:03}{}", "\u{1}".repeat(509));
    let names: Vec<String> = (0..257).map(name).collect();
    let (mut memories, mut found, mut entities) = (Vec::new(), Vec::new(), Vec::new());
    for (id, kind, count) in [("most", "concept", 256), ("more", "person", 257)] {
        let names: Vec<&str> = names.iter().take(count).map(String::as_str).collect();
        for some in names.chunks(100) {
            let number = u32::try_from(memories.len()).unwrap();
            let text = format!("{}{id}", some.concat());
            found.extend(some.iter().map(|name| mention(number, &text, id, name)));
            memories.push(record(number, &text));
        }
        entities.push(entity(id, kind, &names));
    }
    let graph = [("entities", entities), ("mentions", found)];
    let report = take(&node, &bob, &build(&memories, &graph)).await;
    assert_eq!(notes(&report), [("over_limit", 1, 1)]);
    let rows = whole(&node, &bob).await;
    for (kind, count) in [('e', 1), ('a', 256), ('m', 256)] {
        let found = rows.iter().filter(|row| row.starts_with(kind)).count();
        assert_eq!(found, count, "{kind}");
    }
    node.shutdown().await;
}

/// An archive during whose reading something else happens, before file `at`.
struct Meanwhile<F> {
    inner: std::io::Cursor<Vec<u8>>,
    at: usize,
    then: Option<F>,
}

impl<F> std::io::Read for Meanwhile<F> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(into)
    }
}

impl<F: FnOnce()> std::io::Seek for Meanwhile<F> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        if self.at == 0
            && let Some(then) = self.then.take()
        {
            then();
        }
        self.at = self.at.saturating_sub(1);
        self.inner.seek(to)
    }
}

/// D-37: this instance's own extraction makes an entity of a name while an
/// import is under way, at each point where the import reads a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_that_gets_an_entity_during_an_import_has_one() {
    let node = node().await;
    let text = "Acme Corp moved.";
    let files: Files = vec![
        file("memories/000001.ndjson", ndjson(&[record(1, text)])),
        file(
            "entities/000001.ndjson",
            ndjson(&[entity("acme", "organization", &["Acme Corp"])]),
        ),
        file(
            "entities/000002.ndjson",
            ndjson(&[entity("other", "person", &["Nobody"])]),
        ),
        file(
            "mentions/000001.ndjson",
            ndjson(&[mention(1, text, "acme", "Acme Corp")]),
        ),
    ];
    let bytes = good(&files);
    let mut stopped = 0;
    for at in 0.. {
        let bob = scope(&format!("bob{at}"));
        let here = capture(&node, parts(&bob, TEXT)).await;
        let done = std::sync::atomic::AtomicBool::new(false);
        let runtime = tokio::runtime::Handle::current();
        let source = Meanwhile {
            inner: std::io::Cursor::new(bytes.clone()),
            at,
            then: Some(|| {
                let run = || runtime.block_on(extract(&node, &bob, here));
                std::thread::scope(|threads| threads.spawn(run).join().unwrap());
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            }),
        };
        match read_through(&node, &bob, &bytes, source).await {
            Ok(_) => {}
            Err(ImportError::Store(rahi_types::Error::Conflict(_))) => stopped += 1,
            Err(error) => panic!("{error}"),
        }
        if !done.into_inner() {
            break;
        }
        take(&node, &bob, &bytes).await;
        let known = entities(&node, &bob).await;
        let acme = known.iter().filter(|row| row.starts_with("Acme Corp "));
        assert_eq!(acme.count(), 1, "before file {at}: {known:?}");
        assert_eq!(mentions(&node, &bob).await.len(), 3, "before file {at}");
    }
    assert_eq!(stopped, 1);
    node.shutdown().await;
}
