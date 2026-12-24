//! The committed curation fixture (spec 034 FR-001): over one recorded scope,
//! each pass makes the recorded transitions and no others.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use aicortex_curate::atomize::atomize;
use aicortex_curate::consolidate::consolidate;
use aicortex_curate::digest::digest;
use aicortex_curate::enrich::{STATED_ENDS, enrich};
use aicortex_curate::expire::expire;
use aicortex_curate::stale::flag_stale;
use aicortex_curate::worker::Pass;
use aicortex_store::curation_runs::{CurationState, Mark};
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{CurationRepo, Lifecycle, ScopeId};
use aicortex_types::{MemoryId, Scope, Status, TrustClass};
use common::{add_memory, count, embed, node, person, scope, trace};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::UnixSeconds;
use serde::Deserialize;

const FIXTURE: &str = include_str!("../testdata/curation/scope.json");
const DAY: u64 = 86_400;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    now: u64,
    memories: Vec<Given>,
    traces: Vec<Trace>,
    passes: Vec<Expected>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    name: String,
    text: String,
    days_ago: u64,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    trust: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    ends_in_days: Option<i64>,
    #[serde(default)]
    vector: Option<[f32; 2]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    days_ago: u64,
    kept_days: u64,
    returned: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    pass: String,
    /// What the run recorded, in order.
    actions: Vec<String>,
    /// What is different about a memory of the fixture.
    changes: Vec<String>,
    /// The open review items.
    reviews: Vec<String>,
    /// The memories that were not there before, line by line.
    created: Vec<Vec<String>>,
}

#[derive(Deserialize)]
struct Row {
    id: String,
    status: String,
    superseded_by: Option<String>,
    valid_until: Option<i64>,
    record: String,
}

impl Row {
    fn record(&self) -> serde_json::Value {
        serde_json::from_str(&self.record).unwrap()
    }
}

/// The scope's memories by id.
async fn rows(store: &StoreHandle, scope: &Scope) -> BTreeMap<String, Row> {
    let rows: Vec<Row> = store
        .query_consistent(
            "SELECT id, status, superseded_by, valid_until, record
             FROM memory WHERE scope_id = ?1",
            vec![Value::from(&ScopeId::of(scope))],
        )
        .await
        .unwrap();
    rows.into_iter().map(|row| (row.id.clone(), row)).collect()
}

/// Every id by the name the fixture gives it.
struct Names(BTreeMap<String, String>);

impl Names {
    fn say(&self, text: &str) -> String {
        self.0
            .iter()
            .fold(text.to_owned(), |text, (id, name)| text.replace(id, name))
    }
}

/// Write the fixture into `scope`.
async fn write(store: &StoreHandle, scope: &Scope, fixture: &Fixture) -> Names {
    let mut names = BTreeMap::new();
    let mut ids: BTreeMap<&str, MemoryId> = BTreeMap::new();
    for given in &fixture.memories {
        let status = match given.status.as_deref() {
            None => Status::Active,
            Some("quarantined") => Status::Quarantined,
            Some(other) => panic!("the fixture has no {other} memory yet"),
        };
        let trust = match given.trust.as_deref() {
            None => TrustClass::Assertion,
            Some("instruction") => common::promoted(scope.owner.as_str(), "dec-1"),
            Some(other) => panic!("the fixture has no {other} memory yet"),
        };
        let created = fixture.now - given.days_ago * DAY;
        let id = add_memory(store, scope, &given.text, status, trust, created).await;
        let mut txn = TxnBuilder::new();
        txn.push(Statement::with_params(
            "UPDATE memory SET body_bytes = length(json_extract(record, '$.body.text'))
             WHERE id = ?1",
            vec![Value::from(id.to_string())],
        ));
        if let Some(kind) = &given.kind {
            txn.push(Statement::with_params(
                "UPDATE memory SET kind = ?2, record = json_set(record, '$.kind', ?2)
                 WHERE id = ?1",
                vec![Value::from(id.to_string()), Value::from(kind.as_str())],
            ));
        }
        if let Some(days) = given.ends_in_days {
            let end = fixture.now.checked_add_signed(days * 86_400).unwrap();
            Lifecycle::set_valid_until(&mut txn, scope, id, Some(UnixSeconds::new(end)));
        }
        store.txn(txn.into_statements()).await.unwrap();
        if let Some(vector) = given.vector {
            embed(store, scope, id, vector, created).await;
        }
        ids.insert(&given.name, id);
        names.insert(id.to_string(), given.name.clone());
    }
    for given in &fixture.traces {
        let at = fixture.now - given.days_ago * DAY;
        let returned: Vec<_> = given.returned.iter().map(|name| ids[&**name]).collect();
        trace(store, scope, at, at + given.kept_days * DAY, &returned).await;
    }
    Names(names)
}

/// What is different about `after`, and nothing but its status, its end and
/// its times may be.
fn change(names: &Names, before: &Row, after: &Row) -> Option<String> {
    let rest = |row: &Row| {
        let mut record = row.record();
        let fields = record.as_object_mut().unwrap();
        fields.remove("status");
        fields.remove("updated");
        record
    };
    assert_eq!(rest(before), rest(after), "{}", names.say(&after.id));
    let mut said = Vec::new();
    if before.status != after.status || before.superseded_by != after.superseded_by {
        said.push(after.status.clone());
        if let Some(by) = &after.superseded_by {
            said.push(format!("by {}", names.say(by)));
        }
    }
    if before.valid_until != after.valid_until {
        said.push(
            after
                .valid_until
                .map_or("has no end".to_owned(), |end| format!("ends {end}")),
        );
    }
    if said.is_empty() {
        // Then not even its times.
        assert_eq!(before.record, after.record, "{}", names.say(&after.id));
        return None;
    }
    Some(format!("{} {}", names.say(&after.id), said.join(" ")))
}

fn mark(names: &Names, mark: &Mark) -> String {
    match &mark.by {
        Some(by) => format!("{} by {}", mark.status, names.say(by)),
        None => mark.status.clone(),
    }
}

/// Run one pass over a scope of its own and say what it did.
async fn observe(store: &StoreHandle, fixture: &Fixture, pass: &str, worker: Worker) -> Expected {
    let scope = scope(&pass.replace(' ', "-"));
    let mut names = write(store, &scope, fixture).await;
    let now = UnixSeconds::new(fixture.now);
    let config = WorkerConfig {
        enabled: true,
        thresholds: [
            (STATED_ENDS.to_owned(), 1),
            ("atomize_over_bytes".to_owned(), 250),
            ("atomize_max_bytes".to_owned(), 200),
        ]
        .into(),
        ..WorkerConfig::default()
    };
    CurationRepo::configure(store, &scope, worker, &config, &person("alice"), now)
        .await
        .unwrap();
    let before = rows(store, &scope).await;

    let done = match pass {
        "atomize" => atomize(store, &scope, now).await,
        "consolidate" => consolidate(store, &scope, now).await,
        "enrich" => enrich(store, &scope, now).await,
        "expire" => expire(store, &scope, now).await,
        "flag stale" => flag_stale(store, &scope, now).await,
        "digest" => digest(store, &scope, now).await,
        other => panic!("no pass is called {other}"),
    };
    let Pass::Ran { run, more } = done.unwrap() else {
        panic!("{pass} did nothing");
    };
    assert_eq!(
        (run.state, more),
        (CurationState::Completed, false),
        "{pass}"
    );

    let after = rows(store, &scope).await;
    assert!(before.keys().all(|id| after.contains_key(id)));
    let recorded = CurationRepo::actions(store, &scope, &run.id, 0)
        .await
        .unwrap();
    // New memories are new-1, new-2 and so on, in the order the run made them.
    // For a split memory that is the order of its text.
    let mut made: Vec<_> = recorded
        .iter()
        .map(|recorded| &recorded.action.subject)
        .filter(|id| after.contains_key(*id) && !before.contains_key(*id))
        .collect();
    made.dedup();
    assert_eq!(made.len(), after.len() - before.len(), "{pass}");
    let mut created = Vec::new();
    for (index, id) in made.into_iter().enumerate() {
        let row = &after[id];
        let record = row.record();
        let field = |name: &str| record[name].as_str().unwrap().to_owned();
        let trust = record["trust"]["class"].as_str().unwrap();
        let mut lines = vec![format!("{} {trust} {}", field("kind"), row.status)];
        // The record leaves the list out when it is empty.
        let Some(sources) = record["provenance"]["derived_from"].as_array() else {
            panic!("{pass}: a memory a worker makes names what it came from");
        };
        let sources: Vec<_> = sources
            .iter()
            .map(|id| names.say(id.as_str().unwrap()))
            .collect();
        lines.push(format!("from {}", sources.join(", ")));
        let text = record["body"]["text"].as_str().unwrap();
        lines.extend(names.say(text).lines().map(str::to_owned));
        created.push(lines);
        names.0.insert(id.clone(), format!("new-{}", index + 1));
    }
    let mut changes: Vec<_> = before
        .iter()
        .filter_map(|(id, row)| change(&names, row, &after[id]))
        .collect();
    changes.sort_unstable();

    let actions = recorded
        .iter()
        .map(|recorded| {
            let action = &recorded.action;
            let prior = action.prior.as_ref();
            let prior = prior.map_or(String::new(), |prior| {
                format!("{} to ", mark(&names, prior))
            });
            format!(
                "{} {} {}: {prior}{}",
                action.action.label(),
                action.subject_kind.label(),
                names.say(&action.subject),
                mark(&names, &action.new)
            )
        })
        .collect();

    #[derive(Deserialize)]
    struct Item {
        kind: String,
        subject: String,
    }
    let items: Vec<Item> = store
        .query_consistent(
            "SELECT kind, subject FROM review_item WHERE scope_id = ?1 AND state = 'open'",
            vec![Value::from(&ScopeId::of(&scope))],
        )
        .await
        .unwrap();
    let mut reviews: Vec<_> = items
        .iter()
        .map(|item| format!("{} {}", item.kind, names.say(&item.subject)))
        .collect();
    reviews.sort_unstable();
    let runs = "SELECT COUNT(*) AS count FROM curation_run WHERE scope_id = ?1";
    assert_eq!(count(store, &scope, runs).await, 1);
    Expected {
        pass: pass.to_owned(),
        actions,
        changes,
        reviews,
        created,
    }
}

/// FR-001: each pass does what the fixture records, and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_each_worker_makes_the_recorded_transitions_and_no_others() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).unwrap();
    let node = node().await;
    let store = node.handle();
    let mut covered = BTreeSet::new();
    for expected in &fixture.passes {
        let worker = match expected.pass.as_str() {
            "flag stale" => Worker::Expire,
            pass => *Worker::ALL
                .iter()
                .find(|worker| worker.label() == pass)
                .unwrap(),
        };
        covered.insert(worker);
        let observed = observe(&store, &fixture, &expected.pass, worker).await;
        assert_eq!(observed, *expected);
    }
    assert_eq!(covered.len(), Worker::ALL.len(), "each worker has a pass");
    node.shutdown().await;
}
