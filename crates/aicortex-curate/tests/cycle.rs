//! A full curation cycle over one scope, through the schedule (spec 034 AC-2,
//! D-42). The large one is measured with
//! `cargo test --release -p aicortex-curate --locked --test cycle -- --ignored --nocapture`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::time::Instant;

use aicortex_api::Events;
use aicortex_curate::schedule::Scheduler;
use aicortex_store::curation_tables::{Valve, Worker, WorkerConfig};
use aicortex_store::{CurationRepo, ScopeId};
use aicortex_types::{
    Actor, ActorId, Importance, Memory, MemoryBody, MemoryId, MemoryKind, MemoryParts, Provenance,
    Scope, SourceRef, SourceSystem, Status, TrustClass,
};
use common::{count, node, person, scope};
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::UnixSeconds;

const NOW: u64 = 1_800_000_000;

/// 256 numbers of one sixteenth, so the length is one; `seed` picks the signs.
fn vector(seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut bytes = Vec::with_capacity(1024);
    for _ in 0..256 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let value: f32 = if state & 1 == 0 { 0.0625 } else { -0.0625 };
        bytes.extend(value.to_le_bytes());
    }
    bytes
}

/// `size` memories, each with a vector and an edge of its own. In every hundred,
/// one repeats the memory before it, one states its end and one is due to expire.
async fn fill(store: &StoreHandle, scope: &Scope, size: u64) {
    let scope_id = ScopeId::of(scope);
    let mut rows = vec![
        Statement::with_params(
            "INSERT INTO scope (scope_id, owner, kind, key, created) VALUES (?1, ?2, ?3, ?4, 1)",
            vec![
                Value::from(&scope_id),
                Value::from(scope.owner.as_str()),
                Value::from(scope.kind.label()),
                Value::from(ScopeId::key_of(scope)),
            ],
        ),
        Statement::new(
            "INSERT INTO embedding_model (model_id, revision, dims, normalized, first_seen, active)
             VALUES ('test', 1, 256, 1, 1, 1)",
        ),
    ];
    for n in 0..size {
        // Every hundredth says what the one before it says.
        let fact = if n % 100 == 99 { n - 1 } else { n };
        let end = if n % 100 == 50 {
            " It is valid until 2028-01-01."
        } else {
            ""
        };
        let until = (n % 100 == 25).then_some(1_799_999_000_i64);
        let created = NOW - 1_000_000 + n;
        let at = UnixSeconds::new(created);
        let mut memory = Memory::new(MemoryParts {
            id: MemoryId::now_v7(),
            scope: scope.clone(),
            kind: MemoryKind::Observation,
            body: MemoryBody::text(format!("Part {fact} of the machine was looked at.{end}")),
            actor: Actor::human(ActorId::new("tester").unwrap()),
            provenance: Provenance::captured(
                SourceRef::new(SourceSystem::new("test").unwrap()),
                at,
                at,
            ),
            trust: TrustClass::Assertion,
            importance: Importance::at(at).unwrap(),
            created: at,
        });
        memory.status = Status::Active;
        let id = memory.id.to_string();
        let at = Value::Integer(i64::try_from(created).unwrap());
        rows.push(Statement::with_params(
            "INSERT INTO memory (id, scope_id, status, kind, trust, fingerprint, schema_version,
              body_bytes, created, updated, record, valid_until)
             VALUES (?1, ?2, 'active', ?3, ?4, ?1, 1, 1, ?5, ?5, ?6, ?7)",
            vec![
                Value::from(id.as_str()),
                Value::from(&scope_id),
                Value::from(memory.kind.label()),
                Value::from(memory.trust.label()),
                at.clone(),
                Value::from(serde_json::to_string(&memory).unwrap()),
                Value::from(until),
            ],
        ));
        rows.push(Statement::with_params(
            "INSERT INTO provenance (memory_id, scope_id, source_system, captured_at, ingested_at)
             VALUES (?1, ?2, 'test', ?3, ?3)",
            vec![Value::from(id.as_str()), Value::from(&scope_id), at.clone()],
        ));
        rows.push(Statement::with_params(
            "INSERT INTO chunk VALUES ('c-' || ?2, ?1, ?2, 1, 0, 0, 1)",
            vec![Value::from(&scope_id), Value::from(id.as_str())],
        ));
        rows.push(Statement::with_params(
            "INSERT INTO embedding VALUES (?1, ?2, 'test', 1, 0, 256, 1, ?3, ?4)",
            vec![
                Value::from(&scope_id),
                Value::from(id.as_str()),
                Value::Blob(vector(fact)),
                at.clone(),
            ],
        ));
        rows.push(Statement::with_params(
            "INSERT INTO edge (edge_id, scope_id, subject, predicate, object_literal, confidence,
              extractor, extractor_version, valid_from, status, created)
             VALUES ('e-' || ?1, ?2, 'ent-machine', 'works_on', ?1, 900, 'test', 1, ?3, 'active', ?3)",
            vec![Value::from(id.as_str()), Value::from(&scope_id), at],
        ));
        rows.push(Statement::with_params(
            "INSERT INTO edge_source (scope_id, edge_id, memory_id) VALUES (?1, 'e-' || ?2, ?2)",
            vec![Value::from(&scope_id), Value::from(id.as_str())],
        ));
        if rows.len() > 1000 {
            store.txn(std::mem::take(&mut rows)).await.unwrap();
        }
    }
    store.txn(rows).await.unwrap();
    // As the counter of every capture would stand.
    store.txn(vec![Statement::with_params(
        "INSERT INTO scope_counter (scope_id, status, kind, count) VALUES (?1, 'active', 'observation', ?2)",
        vec![Value::from(&scope_id), Value::Integer(i64::try_from(size).unwrap())],
    )]).await.unwrap();
}

/// Run the schedule over a scope of `size` memories until it has nothing left to
/// do, with a budget of `units`.
async fn cycle(size: u64, units: u32) {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    fill(&store, &alice, size).await;
    // The valve is not what is measured here.
    let config = WorkerConfig {
        enabled: true,
        valve: Valve {
            retirement_limit: 1_000_000,
            share_floor: 1_000_000,
            ..Valve::default()
        },
        ..WorkerConfig::default()
    };
    let by = person("alice");
    for worker in [
        Worker::Atomize,
        Worker::Consolidate,
        Worker::Enrich,
        Worker::Expire,
        Worker::Digest,
    ] {
        CurationRepo::configure(&store, &alice, worker, &config, &by, now)
            .await
            .unwrap();
    }
    CurationRepo::set_budget(&store, &alice, units, 86_400)
        .await
        .unwrap();

    let mut schedule = Scheduler::new(Events::new());
    let start = Instant::now();
    let mut rounds = 0;
    loop {
        let round = schedule.round(&store, || now).await.unwrap();
        assert_eq!(round.failed, 0);
        if round.ran == 0 {
            break;
        }
        rounds += 1;
    }
    println!("{size} memories: {rounds} rounds in {:?}", start.elapsed());

    let tell = |sql: &'static str| count(&store, &alice, sql);
    let unfinished = "SELECT COUNT(*) AS count FROM curation_run
        WHERE scope_id = ?1 AND state <> 'completed'";
    assert_eq!(
        tell(unfinished).await,
        0,
        "a run was held, or ran out of budget"
    );
    let part = i64::try_from(size / 100).unwrap();
    for (what, sql) in [
        (
            "merged",
            "SELECT COUNT(*) AS count FROM memory WHERE scope_id = ?1 AND status = 'superseded'",
        ),
        (
            "expired",
            "SELECT COUNT(*) AS count FROM memory WHERE scope_id = ?1 AND status = 'expired'",
        ),
        (
            "asked",
            "SELECT COUNT(*) AS count FROM review_item WHERE scope_id = ?1 AND kind = 'stated_end'",
        ),
        (
            "asked in all",
            "SELECT COUNT(*) AS count FROM review_item WHERE scope_id = ?1",
        ),
    ] {
        assert_eq!(tell(sql).await, part, "{what}");
    }
    let edges = "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1 AND status = 'superseded'";
    assert_eq!(tell(edges).await, 2 * part);
    node.shutdown().await;
}

/// Units a cycle needs: each memory is compared once and read once, and what is
/// retired is counted again by the pass that retires it. The digest is the rest.
fn units(size: u32) -> u32 {
    2 * size + size / 10
}

/// AC-2, on a small scope: a cycle finds what there is to find, within a budget
/// that its size sets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_a_cycle_ends_within_its_budget() {
    cycle(400, units(400)).await;
}

/// AC-2, on the scope it names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "takes minutes, and only in a release build"]
async fn ac2_a_cycle_over_50000_memories_ends_within_its_budget() {
    cycle(50_000, units(50_000)).await;
}
