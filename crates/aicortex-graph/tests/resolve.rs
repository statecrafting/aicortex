//! Resolution of mentions to entities, and reversible merges (spec 017 B-2,
//! FR-002).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_graph::entity::stage_known;
use aicortex_graph::{
    EntityKind, Extraction, ExtractionConfig, Extractor, KnownEntity, MERGE_RETENTION_SECONDS,
    MentionProposal, MentionRef, Resolution, Via, get, list, merge, resolve, unmerge,
};
use rahi_store::TxnBuilder;
use rahi_types::{Error, UnixSeconds};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_two_aliases_resolve_to_one_entity_and_a_similar_name_does_not() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");

    let first = "Dana Whitfield works on Apollo.";
    let a = common::add_memory(&store, &scope, first, 1_700_000_000).await;
    common::embed(&store, &scope_id, a, first.len(), [1.0, 0.0]).await;
    assert_eq!(common::extract(&store, &scope_id, a).await.completed, 1);

    // The same person under another alias, in a context the model finds
    // close: one entity, with the new surface as an alias.
    let second = "D. Whitfield works on Apollo.";
    let b = common::add_memory(&store, &scope, second, 1_700_000_010).await;
    common::embed(&store, &scope_id, b, second.len(), [0.9999, 0.0141]).await;
    assert_eq!(common::extract(&store, &scope_id, b).await.completed, 1);

    // A different person whose name shares a word, in a context the model
    // finds far away: a new entity.
    let third = "Dana Park works on Zephyr.";
    let c = common::add_memory(&store, &scope, third, 1_700_000_020).await;
    common::embed(&store, &scope_id, c, third.len(), [0.0, 1.0]).await;
    assert_eq!(common::extract(&store, &scope_id, c).await.completed, 1);

    let whitfield = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    assert_eq!(
        common::entity_named(&store, &scope_id, "D. Whitfield").await,
        whitfield,
        "the second alias resolved to the first entity"
    );
    let park = common::entity_named(&store, &scope_id, "Dana Park").await;
    assert_ne!(park, whitfield, "a different person is a different entity");

    let entity = get(&store, &scope_id, &whitfield).await.unwrap().unwrap();
    assert_eq!(entity.kind, EntityKind::Person);
    assert_eq!(entity.canonical, "Dana Whitfield");
    assert_eq!(entity.aliases, vec!["D. Whitfield".to_owned()]);
    assert_eq!(entity.mention_count, 2);
    assert_eq!(
        common::count(
            &store,
            "SELECT COUNT(*) AS count FROM entity WHERE scope_id = ?1 AND kind = 'person'",
            vec![scope_id.as_str().into()],
        )
        .await,
        2
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_exact_then_normalized_then_nothing_without_a_vector() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let m = common::add_memory(
        &store,
        &scope,
        "Dana Whitfield works on Apollo.",
        1_700_000_000,
    )
    .await;
    common::extract(&store, &scope_id, m).await;
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;

    let ask = |surface: &'static str, kind| {
        let store = store.clone();
        let scope_id = scope_id.clone();
        async move {
            resolve(
                &store,
                &scope_id,
                &MentionRef {
                    surface,
                    kind,
                    context: None,
                },
            )
            .await
            .unwrap()
        }
    };
    assert_eq!(
        ask("Dana Whitfield", EntityKind::Person).await,
        Resolution::Existing {
            entity: dana.clone(),
            via: Via::Alias
        }
    );
    assert_eq!(
        ask("DANA  whitfield", EntityKind::Person).await,
        Resolution::Existing {
            entity: dana,
            via: Via::Normalized
        }
    );
    assert_eq!(
        ask("Dana Whitfield", EntityKind::Place).await,
        Resolution::New
    );
    assert_eq!(
        ask("Someone Else", EntityKind::Person).await,
        Resolution::New
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_a_merge_records_both_ids_and_is_reversible_inside_its_window() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let a = common::add_memory(
        &store,
        &scope,
        "Dana Whitfield works on Apollo.",
        1_700_000_000,
    )
    .await;
    let b = common::add_memory(&store, &scope, "Dee Whit works on Apollo.", 1_700_000_010).await;
    common::extract(&store, &scope_id, a).await;
    common::extract(&store, &scope_id, b).await;
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let dee = common::entity_named(&store, &scope_id, "Dee Whit").await;
    assert_ne!(dana, dee);

    let now = UnixSeconds::new(1_700_001_000);
    let merge_id = merge(&store, &scope_id, &dana, &dee, now).await.unwrap();
    assert_eq!(
        common::entity_named(&store, &scope_id, "Dee Whit").await,
        dana,
        "the absorbed name now resolves to the survivor"
    );
    let merged = get(&store, &scope_id, &dee).await.unwrap().unwrap();
    assert_eq!(merged.id, dana);
    assert_eq!(merged.mention_count, 2);
    assert!(merged.aliases.contains(&"Dee Whit".to_owned()));
    assert_eq!(
        common::count(
            &store,
            "SELECT COUNT(*) AS count FROM entity WHERE scope_id = ?1",
            vec![scope_id.as_str().into()],
        )
        .await,
        3,
        "nothing was deleted: two people and Apollo"
    );
    assert!(merge(&store, &scope_id, &dana, &dee, now).await.is_err());

    unmerge(&store, &scope_id, &merge_id, now).await.unwrap();
    assert_eq!(
        common::entity_named(&store, &scope_id, "Dee Whit").await,
        dee
    );
    assert!(unmerge(&store, &scope_id, &merge_id, now).await.is_err());

    let remerged = UnixSeconds::new(now.get() + 1);
    let again = merge(&store, &scope_id, &dana, &dee, remerged)
        .await
        .unwrap();
    let late = UnixSeconds::new(remerged.get() + MERGE_RETENTION_SECONDS + 1);
    assert!(
        unmerge(&store, &scope_id, &again, late).await.is_err(),
        "a merge is final once its window has closed"
    );
    node.shutdown().await;
}

/// An extractor whose surfaces are not all what their ranges say.
#[derive(Clone)]
struct Loose;

impl Extractor for Loose {
    fn name(&self) -> &str {
        "loose"
    }

    fn version(&self) -> u32 {
        1
    }

    fn extract(&self, text: &str, _known: &[KnownEntity]) -> Result<Extraction, Error> {
        let at = |surface: &str, kind, said: &str| {
            let start = text.find(said).unwrap();
            MentionProposal {
                surface: surface.to_owned(),
                kind,
                start,
                end: start + said.len(),
                confidence: 900,
            }
        };
        Ok(Extraction {
            mentions: vec![
                at("Dana", EntityKind::Person, "Dana"),
                at("Dana", EntityKind::Concept, "Dana"),
                at("Apollo", EntityKind::Person, "[[Apollo|the plan]]"),
                at("Apollo", EntityKind::Concept, "[[Apollo|the plan]]"),
                at("Quinn Lee", EntityKind::Person, "Quinn"),
            ],
            edges: Vec::new(),
        })
    }
}

/// B-11: a name is stored only when the range of its mention says it, and one
/// range gives one name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_surface_its_range_does_not_say_is_not_a_name() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana and Quinn read [[Apollo|the plan]].";
    let memory = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    let config = ExtractionConfig::standard();
    let report = common::extract_with(&store, &scope_id, memory, Loose, config).await;
    // The link typed as a person, and the surname the range does not hold. The
    // second name of one range is not counted.
    assert_eq!(report.dropped_mentions, 2);
    let shown = aicortex_graph::preflight::read_scope(&store, &scope_id);
    assert_eq!(shown.await.unwrap().dropped_mentions, 2);
    let entities = list(&store, &scope_id, None, None, 10).await.unwrap();
    let mut names: Vec<_> = entities.iter().map(|e| (&*e.canonical, e.kind)).collect();
    names.sort_unstable_by_key(|(name, _)| *name);
    assert_eq!(
        names,
        [
            ("Apollo", EntityKind::Concept),
            ("Dana", EntityKind::Person)
        ]
    );
    node.shutdown().await;
}

/// B-11: an entity whose vector an erasure removed takes the next mention's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_mention_gives_an_entity_the_vector_an_erasure_took() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let extracted = async |text: &str, at, vector| {
        let memory = common::add_memory(&store, &scope, text, at).await;
        common::embed(&store, &scope_id, memory, text.len(), vector).await;
        common::extract(&store, &scope_id, memory).await;
    };
    let write = async |sql: &'static str| {
        store
            .execute(sql, vec![scope_id.as_str().into()])
            .await
            .unwrap();
    };
    extracted("Dana Whitfield works on Apollo.", 1_700_000_000, [1.0, 0.0]).await;
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    write(
        "UPDATE entity SET vector_model = NULL, vector_revision = NULL, vector_dims = NULL,
            vector_normalized = NULL, vector = NULL WHERE scope_id = ?1",
    )
    .await;
    extracted(
        "Dana Whitfield works on Apollo now.",
        1_700_000_010,
        [0.0, 1.0],
    )
    .await;
    // The new context finds the entity, so the new vector is in place.
    extracted(
        "D. Whitfield works on Apollo.",
        1_700_000_020,
        [0.0141, 0.9999],
    )
    .await;
    let found = common::entity_named(&store, &scope_id, "D. Whitfield").await;
    assert_eq!(found, dana);
    node.shutdown().await;
}

/// B-11: an entity whose alias went after resolution read it gets the alias
/// and a name from the mention.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_mention_gives_an_entity_the_alias_an_erasure_took() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let memory = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    common::extract(&store, &scope_id, memory).await;
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let write = async |sql: &'static str| {
        store
            .execute(sql, vec![scope_id.as_str().into()])
            .await
            .unwrap();
    };
    write("DELETE FROM entity_alias WHERE scope_id = ?1").await;
    write("UPDATE entity SET canonical = '' WHERE scope_id = ?1").await;
    let mut txn = TxnBuilder::new();
    stage_known(&mut txn, &scope_id, &dana, "Dana", None);
    stage_known(&mut txn, &scope_id, &dana, "D. W.", None);
    store.txn(txn.into_statements()).await.unwrap();
    let entity = get(&store, &scope_id, &dana).await.unwrap().unwrap();
    assert_eq!(entity.canonical, "Dana");
    assert_eq!(entity.aliases, ["D. W."]);
    node.shutdown().await;
}

/// B-11: an alias an absorbed entity has is not copied to its survivor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_mention_of_an_absorbed_name_does_not_copy_the_name() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    for text in [
        "Dana Whitfield works on Apollo.",
        "Lee Park works on Apollo.",
    ] {
        let memory = common::add_memory(&store, &scope, text, 1_700_000_000).await;
        common::extract(&store, &scope_id, memory).await;
    }
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let lee = common::entity_named(&store, &scope_id, "Lee Park").await;
    let now = UnixSeconds::new(1_700_000_200);
    merge(&store, &scope_id, &dana, &lee, now).await.unwrap();
    let mut txn = TxnBuilder::new();
    stage_known(&mut txn, &scope_id, &dana, "Lee Park", None);
    store.txn(txn.into_statements()).await.unwrap();
    let aliases =
        "SELECT COUNT(*) AS count FROM entity_alias WHERE scope_id = ?1 AND entity_id = ?2";
    let params = vec![scope_id.as_str().into(), dana.as_str().into()];
    assert_eq!(common::count(&store, aliases, params).await, 1);
    node.shutdown().await;
}

/// The default extractor, without the names it is told to pass over.
#[derive(Clone)]
struct Without(u32, &'static [&'static str]);

impl Extractor for Without {
    fn name(&self) -> &str {
        "without"
    }

    fn version(&self) -> u32 {
        self.0
    }

    fn extract(&self, text: &str, known: &[KnownEntity]) -> Result<Extraction, Error> {
        let mut found = aicortex_graph::PatternExtractor.extract(text, known)?;
        found.mentions.retain(|m| !self.1.contains(&&*m.surface));
        found.edges.clear();
        Ok(found)
    }
}

/// B-11: after a new version read a memory again, every name the graph holds is
/// one that a mention states, and what is found again keeps its entity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_name_goes_with_the_last_mention_that_states_it() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let mut memories = Vec::new();
    for text in [text, "Lee Park works on Apollo."] {
        let memory = common::add_memory(&store, &scope, text, 1_700_000_000).await;
        common::embed(&store, &scope_id, memory, text.len(), [1.0, 0.0]).await;
        memories.push(memory);
    }
    let read_again = async |memory, version, without| {
        let standard = ExtractionConfig::standard();
        let extractor = Without(version, without);
        common::extract_with(&store, &scope_id, memory, extractor, standard).await;
    };
    let counts = async || {
        let mut all = Vec::new();
        for sql in [
            "SELECT COUNT(*) AS count FROM entity_alias WHERE scope_id = ?1",
            "SELECT COUNT(*) AS count FROM entity WHERE scope_id = ?1 AND canonical <> ''",
            "SELECT COUNT(*) AS count FROM entity WHERE scope_id = ?1 AND vector IS NOT NULL",
            "SELECT COUNT(*) AS count FROM entity WHERE scope_id = ?1",
        ] {
            all.push(common::count(&store, sql, vec![scope_id.as_str().into()]).await);
        }
        all
    };
    read_again(memories[0], 1, &[]).await;
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let apollo = common::entity_named(&store, &scope_id, "Apollo").await;
    read_again(memories[1], 1, &["Lee Park"]).await;
    assert_eq!(counts().await, [2, 2, 2, 2]);

    // Read again with nothing lost.
    read_again(memories[0], 2, &[]).await;
    assert_eq!(counts().await, [2, 2, 2, 2]);
    let again = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    assert_eq!(again, dana);

    // Read again without one of the names: it goes, and its row stays.
    read_again(memories[0], 3, &["Dana Whitfield"]).await;
    assert_eq!(counts().await, [1, 1, 1, 2]);
    let still = common::entity_named(&store, &scope_id, "Apollo").await;
    assert_eq!(still, apollo);
    node.shutdown().await;
}

/// B-11: a memory that is read again and says the same leaves every name where
/// it was: the one an entity is shown under when others write it another way,
/// and those of an entity that another has absorbed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_reading_again_what_a_memory_says_moves_no_name() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Row {
        entity_id: String,
        name: String,
    }
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let mut memories = Vec::new();
    let read = async |memory, version| {
        let standard = ExtractionConfig::standard();
        common::extract_with(&store, &scope_id, memory, Without(version, &[]), standard).await;
    };
    // Lee's memory is about something else, so that Lee is an entity of their own.
    for (text, vector) in [
        ("Dana Whitfield works at Acme Corp.", [1.0, 0.0]),
        (
            "ACME CORP hired again: Dana Whitfield works at ACME CORP.",
            [1.0, 0.0],
        ),
        ("Lee Park works at Globex.", [0.0, 1.0]),
    ] {
        let memory = common::add_memory(&store, &scope, text, 1_700_000_000).await;
        common::embed(&store, &scope_id, memory, text.len(), vector).await;
        read(memory, 1).await;
        memories.push(memory);
    }
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let lee = common::entity_named(&store, &scope_id, "Lee Park").await;
    let names = async || -> Vec<Row> {
        let sql = "SELECT entity_id, 'shown as ' || canonical AS name FROM entity
                WHERE scope_id = ?1
             UNION ALL SELECT entity_id, alias FROM entity_alias WHERE scope_id = ?1
             ORDER BY entity_id, name";
        let params = vec![scope_id.as_str().into()];
        store.query_consistent(sql, params).await.unwrap()
    };
    let before = names().await;
    let has = |name: &str| before.iter().any(|row| row.name == name);
    assert!(has("shown as Acme Corp") && has("ACME CORP"), "{before:?}");
    for memory in &memories {
        read(*memory, 2).await;
        assert_eq!(names().await, before);
    }

    let now = UnixSeconds::new(1_700_000_100);
    merge(&store, &scope_id, &dana, &lee, now).await.unwrap();
    let before = names().await;
    for memory in &memories {
        read(*memory, 3).await;
        assert_eq!(names().await, before);
    }
    node.shutdown().await;
}
