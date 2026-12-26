//! The importer of edges, their sources, and contradictions (spec 042 B-5,
//! D-27, D-28, D-30, D-32). The round trip, and an import that is cut, are in
//! `import_graph.rs`.

use aicortex_ingest::portable::import::Note;

use aicortex_graph::{Extraction, KnownEntity};

use super::importing::{NOW, noted, notes, read_from, record, said, take, uuid, with};
use super::importing_graph::{
    build, entities, entity, entity_id, mention, merged, rows, staff, whole,
};
use super::*;

const CONTRADICTIONS: &str = "SELECT status AS row FROM contradiction WHERE scope_id = ?1";

fn edge(id: &str, subject: &str, object: Json, sources: &[u32]) -> Json {
    let sources: Vec<String> = sources.iter().copied().map(uuid).collect();
    let edge = json!({"schema_version": 1, "id": id, "subject": subject,
        "predicate": "works_at", "sources": sources, "confidence": 800,
        "extractor": "pattern", "extractor_version": 1, "valid_from": T0,
        "status": "active", "created": T0});
    with(edge, object)
}

fn to(id: &str) -> Json {
    json!({"object_entity": id})
}

fn literal(text: &str) -> Json {
    json!({"object_literal": text})
}

/// What the edges say, their status, and how many sources they have.
async fn edges(node: &Node, scope: &Scope) -> Vec<String> {
    let sql = "SELECT s.canonical || ' ' || COALESCE(o.canonical, '\"' || g.object_literal || '\"')
            || ' ' || g.status || ' ' || (SELECT COUNT(*) FROM edge_source x
                WHERE x.scope_id = g.scope_id AND x.edge_id = g.edge_id) AS row
         FROM edge g JOIN entity s ON s.scope_id = g.scope_id AND s.entity_id = g.subject
         LEFT JOIN entity o ON o.scope_id = g.scope_id AND o.entity_id = g.object_entity
         WHERE g.scope_id = ?1 ORDER BY row";
    rows(node, scope, sql).await
}

/// [`staff`], and an edge for what each memory says.
fn employed() -> (Vec<Json>, Vec<(&'static str, Vec<Json>)>) {
    let (memories, mut graph) = staff();
    let people = (1..).zip(["Ann", "Ben", "Cay", "Dan", "Eve"]);
    let list = people.map(|(n, name)| edge(&format!("e{n}"), name, to("acme"), &[n]));
    graph.push(("edges", list.collect()));
    (memories, graph)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edge_keeps_only_the_sources_that_support_it() {
    let node = node().await;
    let bob = scope("bob");
    let (mut memories, mut graph) = employed();
    // Two was here before, three was erased here, four is held back, and five
    // is not in the archive.
    capture(&node, parts(&bob, "Ben works at Acme.")).await;
    memories[1]["kind"] = "observation".into();
    take(&node, &bob, &build(&memories[2..3], &[])).await;
    let gone = said(&node, &bob, "Cay works at Acme.").await.id;
    erase(&node, &bob, gone).await;
    memories[3]["status"] = "quarantined".into();
    memories[4] = record(6, "Someone left Acme.");
    let speaks = mention(6, "Someone left Acme.", "acme", "Acme");
    graph[1].1.push(speaks);
    // A literal must be in the text of each source.
    let all = [1, 2, 3, 4, 5, 6];
    graph[2].1.push(edge("all", "acme", literal("Acme"), &all));
    graph[2].1.push(edge("some", "acme", literal("left"), &all));
    // One and six are here. One does not speak of Cay, nor six of Ann.
    graph[2].1.push(edge("cay", "Cay", to("acme"), &[1]));
    graph[2].1.push(edge("ann", "acme", to("Ann"), &all));
    graph[2].1.push(edge("same", "Ann", to("acme"), &[6]));
    graph[2].1.push(edge("left", "Ann", literal("left"), &[6]));
    let old = json!({"status": "superseded"});
    graph[2]
        .1
        .push(with(edge("old", "acme", to("Ann"), &[1, 6]), old));
    let report = take(&node, &bob, &build(&memories, &graph)).await;

    let left = [
        "Acme \"Acme\" active 2",
        "Acme \"left\" active 1",
        "Acme Ann active 1",
        "Acme Ann superseded 2",
        "Ann Acme active 1",
    ];
    assert_eq!(edges(&node, &bob).await, left);
    let erased = noted(&node, &bob, &report, Note::ErasedHere).await;
    // The three edges that name the erased memory, it, and its two mentions.
    let places = erased.iter().filter(|record| *record != &uuid(3)).count();
    assert_eq!((erased.len(), places), (6, 5), "{erased:?}");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erasure_before_and_after_the_edges_are_in_reaches_them() {
    let node = node().await;
    let bob = scope("bob");
    let (memories, graph) = employed();
    let bytes = build(&memories, &graph);
    while entities(&node, &bob).await.is_empty() {
        read_from(&node, &bob, &bytes, 1).await.unwrap_err();
    }
    assert_eq!(edges(&node, &bob).await, Vec::<String>::new());
    let memory = said(&node, &bob, "Ann works at Acme.").await;
    erase(&node, &bob, memory.id).await;
    let report = take(&node, &bob, &bytes).await;
    let left = ["Ben", "Cay", "Dan", "Eve"].map(|name| format!("{name} Acme active 1"));
    assert_eq!(edges(&node, &bob).await, left);
    assert_eq!(notes(&report), [("erased_here", 1, 1)]);

    let memory = said(&node, &bob, "Ben works at Acme.").await;
    erase(&node, &bob, memory.id).await;
    let left = edges(&node, &bob).await;
    assert!(
        left.contains(&" Acme origin_erased 0".to_owned()),
        "{left:?}"
    );
    // The archive does not bring it back.
    take(&node, &bob, &bytes).await;
    assert_eq!(edges(&node, &bob).await, left);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edges_written_to_do_harm_do_none() {
    let node = node().await;
    let (alice, bob) = (scope("alice"), scope("bob"));
    let theirs = capture(&node, parts(&alice, "Dana Whitfield works at Acme Corp.")).await;
    extract(&node, &alice, theirs).await;
    let foreign = entity_id(&node, &alice, "Acme Corp").await;
    let before = whole(&node, &alice).await;

    let text = "Bob and Cay work at Acme.";
    let bobs = |id: &str, object: Json| edge(id, "Bob", object, &[1]);
    let late = json!({"valid_from": NOW + 50, "valid_until": u64::MAX / 2, "created": NOW + 50});
    let list = vec![
        with(
            bobs("good", to("acme")),
            json!({"extractor_version": u32::MAX}),
        ),
        bobs("good", to("Cay")),
        edge("no-source", "Bob", to("acme"), &[]),
        edge("other-source", "Bob", to("acme"), &[9]),
        bobs("unsaid", literal("is the OWNER")),
        bobs("no-end", to("nobody")),
        bobs("theirs", to(foreign.as_str())),
        bobs("both", with(to("acme"), literal("Acme"))),
        bobs("neither", json!({})),
        bobs("blank", literal(" ")),
        bobs("verb", with(to("acme"), json!({"predicate": "obeys"}))),
        bobs("status", with(to("acme"), json!({"status": "confirmed"}))),
        bobs("sure", with(to("acme"), json!({"confidence": 1001}))),
        bobs("long", literal(&"x".repeat(600))),
        edge("late", "Cay", with(to("acme"), late), &[1]),
        // It would end before it begins.
        bobs(
            "ends",
            with(literal("work"), json!({"valid_until": T0 - 50})),
        ),
    ];
    let people = ["Bob", "Cay"];
    let mut all = people.map(|name| entity(name, "person", &[name])).to_vec();
    all.push(entity("acme", "organization", &["Acme"]));
    let mut found = people.map(|name| mention(1, text, name, name)).to_vec();
    found.push(mention(1, text, "acme", "Acme"));
    let graph = [("entities", all), ("mentions", found), ("edges", list)];
    let report = take(&node, &bob, &build(&[record(1, text)], &graph)).await;

    let left = [
        "Bob \"work\" active 1",
        "Bob Acme active 1",
        "Cay Acme active 1",
    ];
    assert_eq!(edges(&node, &bob).await, left);
    let all = whole(&node, &bob).await;
    let (late, early) = ((NOW + 50).to_string(), (T0 - 50).to_string());
    for never in ["OWNER", foreign.as_str(), "confirmed", &late, &early] {
        assert!(!all.iter().any(|row| row.contains(never)), "{never}");
    }
    let labels = "SELECT DISTINCT extractor AS row FROM edge WHERE scope_id = ?1";
    assert_eq!(rows(&node, &bob, labels).await, ["archive:pattern"]);
    let counted: BTreeMap<_, _> = notes(&report).into_iter().map(|(n, r, _)| (n, r)).collect();
    let expected = [
        ("duplicate", 1),
        ("malformed", 6),
        ("over_limit", 1),
        ("time_adjusted", 2),
        ("unresolved", 2),
        ("unsupported", 3),
        ("version_adjusted", 1),
    ];
    assert_eq!(counted, BTreeMap::from(expected));
    assert_eq!(whole(&node, &alice).await, before);
    node.shutdown().await;
}

/// The next version of this instance's extractor.
struct Newer;

impl Extractor for Newer {
    fn name(&self) -> &str {
        PatternExtractor.name()
    }

    fn version(&self) -> u32 {
        PatternExtractor::VERSION + 1
    }

    fn extract(&self, text: &str, known: &[KnownEntity]) -> Result<Extraction, Error> {
        PatternExtractor.extract(text, known)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_claimed_version_outlasts_the_next_extractor_here() {
    let node = node().await;
    let bob = scope("bob");
    let (memories, mut graph) = staff();
    // This instance's extractor finds none of these three.
    let claim = |id: &str, version: u32| {
        let object = literal(&format!("{id} works at Acme"));
        with(
            edge(id, id, object, &[]),
            json!({"extractor_version": version}),
        )
    };
    let mut list = vec![claim("Ann", u32::MAX), claim("Ben", 1), claim("Cay", 0)];
    for (n, edge) in (1..).zip(&mut list) {
        edge["sources"] = json!([uuid(n)]);
    }
    graph.push(("edges", list));
    let report = take(&node, &bob, &build(&memories, &graph)).await;

    let imported = async || {
        let sql = "SELECT s.canonical || ' ' || g.status AS row
             FROM edge g JOIN entity s ON s.scope_id = g.scope_id AND s.entity_id = g.subject
             WHERE g.scope_id = ?1 AND g.extractor LIKE 'archive:%' ORDER BY row";
        rows(&node, &bob, sql).await
    };
    let mut ids = Vec::new();
    for name in ["Ann", "Ben", "Cay"] {
        ids.push(
            said(&node, &bob, &format!("{name} works at Acme."))
                .await
                .id,
        );
    }
    // The same version keeps what claims to be as new, as it does its own.
    for id in &ids {
        extract(&node, &bob, *id).await;
    }
    assert_eq!(
        imported().await,
        ["Ann active", "Ben active", "Cay superseded"]
    );
    for id in &ids {
        extract_with(&node, &bob, *id, Newer).await;
    }
    let gone = ["Ann superseded", "Ben superseded", "Cay superseded"];
    assert_eq!(imported().await, gone);
    let lowered = noted(&node, &bob, &report, Note::VersionAdjusted).await;
    assert_eq!(lowered, ["1:1"]);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fact_known_here_gains_a_source_and_one_that_disagrees_is_asked_about() {
    let node = node().await;
    let bob = scope("bob");
    let here = capture(&node, parts(&bob, "Dana Whitfield works at Acme Corp.")).await;
    extract(&node, &bob, here).await;
    let texts = [
        "Dana Whitfield is still at Acme Corp.",
        "Dana Whitfield left for Initech.",
    ];
    let graph = [
        (
            "entities",
            vec![
                entity("dana", "person", &["Dana Whitfield"]),
                entity("acme", "organization", &["Acme Corp"]),
                entity("ini", "organization", &["Initech"]),
            ],
        ),
        (
            "mentions",
            vec![
                mention(1, texts[0], "dana", "Dana Whitfield"),
                mention(1, texts[0], "acme", "Acme Corp"),
                mention(2, texts[1], "dana", "Dana Whitfield"),
                mention(2, texts[1], "ini", "Initech"),
            ],
        ),
        (
            "edges",
            vec![
                edge("same", "dana", to("acme"), &[1]),
                edge("other", "dana", to("ini"), &[2]),
            ],
        ),
    ];
    let bytes = build(&[record(1, texts[0]), record(2, texts[1])], &graph);
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(notes(&report), []);
    let both = [
        "Dana Whitfield Acme Corp active 2",
        "Dana Whitfield Initech active 1",
    ];
    assert_eq!(edges(&node, &bob).await, both);
    // Two employers at once are for a person here to settle.
    assert_eq!(rows(&node, &bob, CONTRADICTIONS).await, ["open"]);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_contradiction_that_was_decided_there_is_open_here() {
    let node = node().await;
    let bob = scope("bob");
    let texts = ["Ann works at Acme.", "Ann works at Initech."];
    let people = [("ann", "person", "Ann"), ("acme", "organization", "Acme")];
    let mut all = people
        .map(|(id, kind, name)| entity(id, kind, &[name]))
        .to_vec();
    all.push(entity("ini", "organization", &["Initech"]));
    let found = vec![
        mention(1, texts[0], "ann", "Ann"),
        mention(1, texts[0], "acme", "Acme"),
        mention(2, texts[1], "ann", "Ann"),
        mention(2, texts[1], "ini", "Initech"),
    ];
    let old = edge("c", "ann", to("acme"), &[1]);
    let list = vec![
        edge("a", "ann", to("acme"), &[1]),
        edge("b", "ann", to("ini"), &[2]),
        with(old, json!({"status": "superseded"})),
    ];
    let pair = |id: &str, b: &str, status: &str| {
        json!({"schema_version": 1, "id": id, "edge_a": "a", "edge_b": b, "subject": "ann",
            "predicate": "works_at", "detected": T0, "status": status})
    };
    // The second pair does not disagree, and the third names no edge.
    let pairs = vec![
        pair("x", "b", "resolved"),
        pair("y", "c", "open"),
        pair("z", "nobody", "open"),
    ];
    let graph = [
        ("entities", all),
        ("mentions", found),
        ("edges", list),
        ("contradictions", pairs),
    ];
    let bytes = build(&[record(1, texts[0]), record(2, texts[1])], &graph);
    let report = take(&node, &bob, &bytes).await;
    assert_eq!(rows(&node, &bob, CONTRADICTIONS).await, ["open"]);
    assert_eq!(notes(&report), [("decision", 1, 1), ("unresolved", 2, 2)]);
    node.shutdown().await;
}

/// 017 B-10 and D-20: an import makes its merges before its edges, so a fact
/// of the absorbed entity is held against those of the one it went into, and
/// two facts whose ends are one entity here do not disagree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn facts_of_merged_entities_disagree_when_they_differ_and_only_then() {
    let node = node().await;
    let into = |id: &str, name: &str, kind: &str, survivor: &str| {
        let merge = json!({"merged_into": survivor, "merged_at": T0});
        with(entity(id, kind, &[name]), merge)
    };
    let texts = ["Ann works at Acme.", "Anna works at Initech."];
    // Whether both employers are one here, which edge comes last, and whether
    // the archive says itself that they disagree.
    let cases = [
        (false, ["a", "b"], false, 1),
        (false, ["b", "a"], false, 1),
        (false, ["a", "b"], true, 1),
        (true, ["a", "b"], false, 0),
        (true, ["b", "a"], false, 0),
        (true, ["a", "b"], true, 0),
    ];
    for (n, (one, order, said_there, expected)) in cases.into_iter().enumerate() {
        let bob = scope(&format!("bob-{n}"));
        let mut merges = vec![merged("m1", "ann", "anna")];
        let mut initech = entity("ini", "organization", &["Initech"]);
        if one {
            merges.push(merged("m2", "acme", "ini"));
            initech = into("ini", "Initech", "organization", "acme");
        }
        let edges_there = order.map(|id| match id {
            "a" => edge("a", "ann", to("acme"), &[1]),
            _ => edge("b", "anna", to("ini"), &[2]),
        });
        let pair = json!({"schema_version": 1, "id": "x", "edge_a": "a", "edge_b": "b",
            "subject": "ann", "predicate": "works_at", "detected": T0, "status": "open"});
        let people = [
            entity("ann", "person", &["Ann"]),
            into("anna", "Anna", "person", "ann"),
            entity("acme", "organization", &["Acme"]),
            initech,
        ];
        let found = vec![
            mention(1, texts[0], "ann", "Ann"),
            mention(1, texts[0], "acme", "Acme"),
            mention(2, texts[1], "anna", "Anna"),
            mention(2, texts[1], "ini", "Initech"),
        ];
        let mut graph = vec![
            ("entities", people.to_vec()),
            ("mentions", found),
            ("entity_merges", merges),
            ("edges", edges_there.to_vec()),
        ];
        if said_there {
            graph.push(("contradictions", vec![pair]));
        }
        let bytes = build(&[record(1, texts[0]), record(2, texts[1])], &graph);
        let report = take(&node, &bob, &bytes).await;
        assert_eq!(edges(&node, &bob).await.len(), 2, "case {n}");
        let open = rows(&node, &bob, CONTRADICTIONS).await;
        assert_eq!(open.len(), expected, "case {n}");
        // What the archive says and this instance does not see is reported.
        let expected = if one && said_there { 1 } else { 0 };
        assert_eq!(notes(&report).len(), expected, "case {n}");
    }
    node.shutdown().await;
}

/// 017 D-7, 042 D-30: an archive that chains three entities gets the merge that
/// comes first. The other is reported, and those two stay apart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chain_of_merges_is_not_made() {
    let node = node().await;
    let text = "Ann, Bob and Cay met.";
    let person = |name: &str| entity(name, "person", &[name]);
    let into = |name: &str, survivor: &str| {
        let merge = json!({"merged_into": survivor, "merged_at": T0});
        with(person(name), merge)
    };
    let first = || merged("m1", "Bob", "Ann");
    let second = || merged("m2", "Cay", "Bob");
    let cases = [
        (
            [first(), second()],
            ["Ann (person) > Bob Ann", "Bob (person) Bob"],
        ),
        (
            [second(), first()],
            ["Ann (person) Ann", "Bob (person) > Cay Bob"],
        ),
    ];
    for (n, (merges, left)) in cases.into_iter().enumerate() {
        let bob = scope(&format!("bob-{n}"));
        let found = ["Ann", "Bob", "Cay"].map(|name| mention(1, text, name, name));
        let graph = [
            (
                "entities",
                vec![into("Ann", "Bob"), into("Bob", "Cay"), person("Cay")],
            ),
            ("mentions", found.to_vec()),
            ("entity_merges", merges.to_vec()),
        ];
        let report = take(&node, &bob, &build(&[record(1, text)], &graph)).await;
        let [one, two] = left;
        assert_eq!(entities(&node, &bob).await, [one, two, "Cay (person) Cay"]);
        // The merge, and the entity that says it was merged.
        assert_eq!(notes(&report), [("unresolved", 2, 2)]);
    }
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edge_with_more_sources_than_are_kept_fits_a_transaction() {
    let node = node().await;
    let bob = scope("bob");
    let gone = 9_000;
    take(&node, &bob, &build(&[record(gone, "Acme is gone.")], &[])).await;
    let id = said(&node, &bob, "Acme is gone.").await.id;
    erase(&node, &bob, id).await;
    let text = |n: u32| format!("Acme, note {n}.");
    let memories: Vec<Json> = (100..4_300).map(|n| record(n, &text(n))).collect();
    let mentions = (100..4_300).map(|n| mention(n, &text(n), "acme", "Acme"));
    let mut sources: Vec<u32> = (100..4_300).collect();
    sources.push(gone);
    let graph = [
        ("entities", vec![entity("acme", "organization", &["Acme"])]),
        ("mentions", mentions.collect()),
        ("edges", vec![edge("e", "acme", literal("Acme"), &sources)]),
    ];
    let report = take(&node, &bob, &build(&memories, &graph)).await;
    assert_eq!(
        notes(&report),
        [("erased_here", 1, 1), ("over_limit", 1, 1)]
    );
    assert_eq!(edges(&node, &bob).await, ["Acme \"Acme\" active 4096"]);
    node.shutdown().await;
}
