//! Forgetting, proved rather than described (spec 014 AC-1, AC-2).
//!
//! Every assertion here is made by reading the store and the chain back after
//! the shipped code has run against a real hiqlite node and a real rahi
//! ledger. Nothing is stubbed: the gate that quarantines a capture is the
//! shipped gate, the digest key is minted by the shipped `DecisionKey`, and
//! the chain is the chassis's own.
//!
//! The care taken over FR-007 is deliberate. "The key is gone" is the kind of
//! claim that passes vacuously if the key was never there, so every test that
//! asserts an absence first establishes the presence: the key is read back,
//! and the digest the Decision carries is *recomputed with it* and checked,
//! before anything is erased. Only then does the absence afterwards mean
//! something.
//!
//! A test asserts; the lints that forbid a panic in a library are what a test
//! is made of, so they are relaxed here and nowhere else.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::backup_bytes;

use aicortex_gate::{Candidate, DigestRef, Gate, KIND_QUARANTINE, Origin, Verdict};
use aicortex_store::curation_tables::ATOMIZER;
use aicortex_store::{
    Authority, CASCADE_TOO_LARGE, Counters, DERIVATIVES, Derivative, EmbeddingTarget, Erased,
    Eraser, Erasure, KIND_ERASE, KIND_ERASE_SCOPE, Lifecycle, MAX_ACCOUNTED_ERASURE_BATCH,
    MAX_CASCADE_MEMORIES, MAX_ERASURE_BATCH, MemoryFilter, MemoryRepo, PLANNED, ProvenanceRepo,
    ScopeId, ScopeRepo, StatusFilter, erasure_lease_key, fingerprint, stage_review_sources,
};
use aicortex_types::{AicortexTime, Memory, MemoryId, MemoryKind, ProjectKey, Scope, Status};
use rahi_ledger::SignedRecord;
use rahi_store::{LEASE_TTL_SECONDS, Outbox, ReceiptKey, Statement, TxnBuilder, Value, Work};
use rahi_types::UnixSeconds;

/// An eraser that also sweeps any table a later spec has planned. Spec 016
/// moved the last one, `chunk_token`, into the live sweep, so this is the
/// default eraser until another spec plans a table.
fn eraser_with_future_tables() -> Eraser {
    PLANNED
        .iter()
        .fold(Eraser::new(), |eraser, planned| eraser.also(*planned))
}

/// Put one row per derivative table behind `memory`, and the text index
/// frequency row its posting accounts for (spec 016 B-5).
async fn seed_derivatives(node: &common::Node, scope: &Scope, memory: MemoryId) {
    let scope_id = ScopeId::of(scope);
    node.handle()
        .txn(vec![
            Statement::with_params(
                "INSERT INTO chunk
                 (chunk_id, scope_id, memory_id, model_revision, ordinal, byte_start, byte_end)
                 VALUES ($1, $2, $3, 1, 0, 0, 4)",
                vec![
                    Value::from(format!("chunk-{memory}-1-0")),
                    Value::from(&scope_id),
                    Value::from(memory.to_string()),
                ],
            ),
            Statement::with_params(
                "INSERT INTO embedding
                 (scope_id, memory_id, model_id, model_revision, chunk_ordinal,
                  dims, normalized, vector, updated)
                 VALUES ($1, $2, 'test-local', 1, 0, 3, 1, $3, 1700000000)",
                vec![
                    Value::from(&scope_id),
                    Value::from(memory.to_string()),
                    Value::Blob(vec![0; 12]),
                ],
            ),
            Statement::with_params(
                "INSERT INTO chunk_token
                 (chunk_id, memory_id, scope_id, model_revision, token, tf)
                 VALUES ($1, $2, $3, 1, $4, 1)",
                vec![
                    Value::from(format!("chunk-{memory}-1-0")),
                    Value::from(memory.to_string()),
                    Value::from(&scope_id),
                    Value::from(format!("token-{memory}")),
                ],
            ),
            Statement::with_params(
                "INSERT INTO token_df (scope_id, model_revision, token, df, cf)
                 VALUES ($1, 1, $2, 1, 1)",
                vec![
                    Value::from(&scope_id),
                    Value::from(format!("token-{memory}")),
                ],
            ),
        ])
        .await
        .expect("the derivative rows commit");
}

/// Capture through the merge-aware path and commit (014 B-2).
async fn capture(node: &common::Node, memory: &Memory) -> MemoryId {
    let admitted = common::admit(memory);
    let work = common::work(memory);
    let mut txn = TxnBuilder::new();
    let captured = Lifecycle::new()
        .capture(&node.handle(), &mut txn, &admitted, &work)
        .await
        .expect("the capture stages");
    node.handle()
        .txn(txn.into_statements())
        .await
        .expect("the capture commits");
    captured.id()
}

/// What a quarantined capture left behind: the row, its key, and the digest
/// the Decision carries.
#[allow(dead_code)]
struct Quarantined {
    memory: MemoryId,
    key_id: aicortex_store::DecisionKeyId,
    digest: DigestRef,
    material: Vec<u8>,
}

/// Offer a candidate the gate will quarantine and do what 013 B-9 requires.
///
/// This is the composition spec 013's own tests exercise, repeated here
/// because FR-007 is a claim about what erasure does to *that* composition's
/// output: the row, the key row that covers it, and the Decision that names
/// the key. Anything less than the real thing would be asserting about a
/// fixture rather than about the system.
async fn quarantine(node: &common::Node, memory: &Memory) -> Quarantined {
    let gate = Gate::standard();
    let candidate = Candidate::new(common::parts_of(memory), Origin::Asserted);
    let verdict = gate.evaluate(&candidate);
    let Verdict::Quarantine(admitted, reason) = verdict else {
        panic!("an asserted origin must quarantine, not {verdict:?}");
    };

    let key = aicortex_store::DecisionKey::mint().expect("a key mints");
    let material = gate.digest_material(&candidate);
    let digest = DigestRef {
        digest: key.digest(&material),
        algorithm: aicortex_store::DIGEST_ALGORITHM.to_owned(),
        key_id: key.id().to_string(),
    };
    let key_id = key.id().clone();

    let mut txn = TxnBuilder::new();
    let provenance = admitted.memory().provenance.clone();
    MemoryRepo::new()
        .insert(
            &mut txn,
            &admitted,
            &provenance,
            &EmbeddingTarget::observe(&node.handle()).await.unwrap(),
            &common::work(memory),
        )
        .expect("the quarantined row stages");
    aicortex_store::DecisionKeyRepo::stage(
        &mut txn,
        &memory.scope,
        &key,
        Some(memory.id),
        memory.created,
    );
    node.handle()
        .txn(txn.into_statements())
        .await
        .expect("the quarantine commits");

    let entry = aicortex_gate::ledger_entry(
        KIND_QUARANTINE,
        &reason,
        &memory.scope,
        &memory.scope.owner,
        &digest,
        Some(memory.id),
    );
    append(node, &entry, &format!("{KIND_QUARANTINE}-{}", memory.id)).await;

    Quarantined {
        memory: memory.id,
        key_id,
        digest,
        material,
    }
}

/// Stage the key of a refusal, which stores no row at all (013 B-9).
async fn refusal_key(
    node: &common::Node,
    scope: &Scope,
    at: UnixSeconds,
) -> aicortex_store::DecisionKeyId {
    let gate = Gate::standard();
    let memory = common::memory(scope, &format!("ghp_{}", "x".repeat(36)), at.get());
    let candidate = Candidate::new(common::parts_of(&memory), Origin::Asserted);
    let Verdict::Refuse(reason) = gate.evaluate(&candidate) else {
        panic!("the credential fixture must be refused");
    };
    let key = aicortex_store::DecisionKey::mint().expect("a key mints");
    let key_id = key.id().clone();
    let material = gate.digest_material(&candidate);
    let digest = DigestRef {
        digest: key.digest(&material),
        algorithm: aicortex_store::DIGEST_ALGORITHM.to_owned(),
        key_id: key_id.to_string(),
    };
    let mut txn = TxnBuilder::new();
    aicortex_store::DecisionKeyRepo::stage(&mut txn, scope, &key, None, at);
    node.handle()
        .txn(txn.into_statements())
        .await
        .expect("the refusal key commits");
    let entry = aicortex_gate::ledger_entry(
        aicortex_gate::KIND_REFUSE,
        &reason,
        scope,
        &scope.owner,
        &digest,
        None,
    );
    let decision_id = format!("refusal-{key_id}");
    append(node, &entry, &decision_id).await;
    assert!(
        record_json(node, &decision_id)
            .await
            .contains(key_id.as_str())
    );
    let stored = aicortex_store::DecisionKeyRepo::get(&node.handle(), scope, &key_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.digest(&material), digest.digest);
    key_id
}

/// Append one gate Decision to the chain.
async fn append(node: &common::Node, entry: &aicortex_gate::LedgerEntry, id: &str) {
    node.ledger
        .append(
            rahi_ledger::Decision::new(
                rahi_ledger::DecisionId::new(id.to_owned()),
                rahi_ledger::DecisionKind::new(entry.kind),
                entry.actor.clone(),
                if entry.denied {
                    rahi_ledger::Outcome::Deny
                } else {
                    rahi_ledger::Outcome::Allow
                },
                entry.reason.clone(),
            )
            .with_payload(entry.payload.clone()),
        )
        .await
        .expect("the Decision appends");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_prepares_and_stages_erasure_without_owning_the_commit() {
    let node = common::node().await;
    let scope = common::scope("host-erasure");
    let memory = common::memory(&scope, "host-owned erasure transaction", 1_700_000_000);
    let mut seed = TxnBuilder::new();
    MemoryRepo::new()
        .insert(
            &mut seed,
            &common::admit(&memory),
            &memory.provenance,
            &EmbeddingTarget::observe(&node.handle()).await.unwrap(),
            &common::work(&memory),
        )
        .unwrap();
    node.handle().txn(seed.into_statements()).await.unwrap();

    let eraser = Eraser::new();
    let authority = Authority::of(scope.owner.clone());
    let prepared = eraser
        .prepare_erase(
            &node.handle(),
            &scope,
            memory.id,
            false,
            &authority,
            UnixSeconds::new(1_700_000_100),
        )
        .await
        .unwrap();
    let mut rollback = TxnBuilder::new();
    let staged = Eraser::stage_erase(&mut rollback, prepared).unwrap();
    assert_eq!(staged.memory, memory.id);
    rollback.push(Statement::new(
        "INSERT INTO missing_host_erasure_tail VALUES (1)",
    ));
    assert!(node.handle().txn(rollback.into_statements()).await.is_err());
    assert_eq!(
        MemoryRepo::new()
            .get(&node.handle(), &scope, memory.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        Status::Active
    );

    let prepared = eraser
        .prepare_erase(
            &node.handle(),
            &scope,
            memory.id,
            false,
            &authority,
            UnixSeconds::new(1_700_000_101),
        )
        .await
        .unwrap();
    let mut commit = TxnBuilder::new();
    Eraser::stage_erase(&mut commit, prepared).unwrap();
    node.handle().txn(commit.into_statements()).await.unwrap();
    assert_eq!(
        MemoryRepo::new()
            .get(&node.handle(), &scope, memory.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        Status::Erased
    );

    // 053 B-12: the host runs the outbox drain and nothing else. The
    // committed erasure's Decision reaches the chain, with its totals, without
    // a second call to the eraser.
    let id = format!("{KIND_ERASE}-{}", memory.id);
    let found: Vec<_> = records(&node)
        .await
        .into_iter()
        .map(|record| record.decision().expect("a record decodes"))
        .filter(|decision| decision.id.as_str() == id)
        .collect();
    assert_eq!(found.len(), 1, "records of decision {id}");
    let payload = found[0].payload.as_value();
    assert!(payload["derivatives_removed"].is_u64(), "{payload}");
    assert_eq!(payload["derivatives_marked"], 0);
    assert!(!payload.to_string().contains("host-owned erasure"));
    node.shutdown().await;
}

/// The records the chain holds, newest last.
async fn records(node: &common::Node) -> Vec<SignedRecord> {
    aicortex_store::DecisionOutbox::drain(
        &node.handle(),
        &node.ledger,
        UnixSeconds::new(1_700_400_000),
        100,
    )
    .await
    .unwrap();

    node.ledger.records().await.expect("the chain reads")
}

/// The record of one decision id, as canonical JSON.
async fn record_json(node: &common::Node, id: &str) -> String {
    for record in records(node).await {
        let decision = record.decision().expect("a record decodes");
        if decision.id.as_str() == id {
            return record.to_canonical_json().expect("a record renders");
        }
    }
    panic!("the chain holds no decision {id}");
}

/// How many rows a memory has in a table.
async fn rows_for(node: &common::Node, table: &str, id: MemoryId) -> u64 {
    common::count(
        node,
        &format!("SELECT COUNT(*) AS count FROM {table} WHERE memory_id = $1"),
        vec![Value::from(id.to_string())],
    )
    .await
}

/// How many durable embedding queue rows name a memory.
async fn embedding_queue_rows(
    node: &common::Node,
    table: &str,
    scope: &Scope,
    id: MemoryId,
) -> u64 {
    common::count(
        node,
        &format!(
            "SELECT COUNT(*) AS count FROM {table} \
             WHERE tenant = $1 AND namespace = $2 AND key = $3"
        ),
        vec![
            Value::from(ScopeId::of(scope).as_str()),
            Value::from(aicortex_store::EMBEDDING_NAMESPACE),
            Value::from(id.to_string()),
        ],
    )
    .await
}

/// The authority every test erases on.
fn authority() -> Authority {
    Authority::of(common::sub("alice")).because("subject_request")
}

// ---------------------------------------------------------------- FR-003

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_erasure_empties_the_chunk_and_embedding_tables_and_leaves_retrieval_empty() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    let memory = common::memory(&alice, "the spare key is under the mat", 1_700_000_000);
    capture(&node, &memory).await;
    let active = aicortex_store::active_embedding(&node.handle())
        .await
        .expect("the embedding model is active");
    let mut embedding_work = TxnBuilder::new();
    aicortex_store::stage_active_embedding(
        &mut embedding_work,
        ScopeId::of(&alice).as_str(),
        memory.id,
        &active,
        memory.updated,
    )
    .expect("embedding work stages explicitly");
    node.handle()
        .txn(embedding_work.into_statements())
        .await
        .expect("embedding work commits");
    seed_derivatives(&node, &alice, memory.id).await;
    let claims = Work::next(
        &node.handle(),
        aicortex_store::EMBEDDING_NAMESPACE,
        &aicortex_embed::embedding_processor(1),
        "erasure-race-fixture",
        std::time::Duration::from_secs(30),
        UnixSeconds::new(1_700_000_001),
        1,
    )
    .await
    .expect("the embedding work is claimed");
    assert_eq!(claims.len(), 1);
    assert_eq!(
        embedding_queue_rows(&node, "rahi_processing", &alice, memory.id).await,
        1
    );
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM rahi_processing_attempt",
            vec![],
        )
        .await,
        1
    );

    // The positive control: before the erasure the targeted search finds it
    // and every derivative table holds its row. An "is gone" assertion over
    // rows that were never there proves nothing.
    let digest = fingerprint::of_memory(&memory);
    assert_eq!(
        MemoryRepo::new()
            .fingerprint_holder(&node.handle(), &alice, &digest)
            .await
            .expect("the read succeeds"),
        Some(memory.id),
        "before the erasure a targeted search returns the memory"
    );
    for table in [
        "chunk",
        "embedding",
        "chunk_token",
        "provenance",
        "memory_source",
    ] {
        assert_eq!(
            rows_for(&node, table, memory.id).await,
            1,
            "{table} must hold a row before the erasure, or its absence proves nothing"
        );
    }

    let erased = eraser_with_future_tables()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, memory.id, &authority(), now),
        )
        .await
        .expect("the erasure runs");

    assert_eq!(
        embedding_queue_rows(&node, "rahi_processing", &alice, memory.id).await,
        0,
        "erasure removes queued embedding work"
    );
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM rahi_processing_attempt",
            vec![],
        )
        .await,
        0,
        "erasure removes embedding attempts so stale workers cannot resurrect vectors"
    );

    // A direct read of the embedding and chunk tables for that id returns
    // zero rows, which is FR-003 word for word.
    for table in [
        "chunk",
        "embedding",
        "chunk_token",
        "provenance",
        "memory_source",
    ] {
        assert_eq!(
            rows_for(&node, table, memory.id).await,
            0,
            "erasure must reach {table}"
        );
    }
    assert_eq!(
        erased.removed_derivatives, 7,
        "five derivative rows and two queue rows are counted"
    );
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM token_df WHERE scope_id = $1 AND token = $2",
            vec![
                Value::from(&ScopeId::of(&alice)),
                Value::from(format!("token-{}", memory.id)),
            ],
        )
        .await,
        0,
        "erasure forgets a token only the erased memory held (016 B-5)"
    );

    // A targeted search that previously returned it returns nothing.
    assert_eq!(
        MemoryRepo::new()
            .fingerprint_holder(&node.handle(), &alice, &digest)
            .await
            .expect("the read succeeds"),
        None
    );
    let active = MemoryRepo::new()
        .list(
            &node.handle(),
            &aicortex_store::CursorKey::new([3u8; aicortex_store::CursorKey::BYTES]),
            &alice,
            &MemoryFilter::active(),
            50,
            None,
        )
        .await
        .expect("the listing reads");
    assert!(active.memories.is_empty());

    node.shutdown().await;
}

// ---------------------------------------------------------------- B-7, D-1

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_erasure_leaves_a_tombstone_that_carries_no_content() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    let memory = common::memory_of_kind(
        &alice,
        "the spare key is under the mat",
        1_700_000_000,
        MemoryKind::Fact,
    );
    capture(&node, &memory).await;

    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, memory.id, &authority(), now),
        )
        .await
        .expect("the erasure runs");

    // The shell is retained so a reference resolves to a tombstone rather
    // than dangling (D-1).
    let tombstone = MemoryRepo::new()
        .get(&node.handle(), &alice, memory.id)
        .await
        .expect("the read succeeds")
        .expect("the row shell is retained");
    assert_eq!(tombstone.id, memory.id);
    assert_eq!(tombstone.scope, alice);
    assert_eq!(tombstone.kind, MemoryKind::Fact);
    assert_eq!(tombstone.created, memory.created, "the timestamps are kept");
    assert_eq!(tombstone.updated, now);
    assert_eq!(tombstone.status, Status::Erased);

    // And it carries nothing about the subject.
    assert!(
        tombstone.body.text.is_empty(),
        "the body is gone, not blanked"
    );
    assert!(tombstone.body.title.is_none());
    assert!(tombstone.body.media.is_empty());
    assert!(!tombstone.actor.is_human());
    assert!(tombstone.provenance.derived_from.is_empty());
    assert_ne!(
        tombstone.provenance.source.system.as_str(),
        memory.provenance.source.system.as_str(),
        "the source the memory named does not survive its erasure"
    );

    // The fingerprint column is cleared, so the same content can be captured
    // again: a tombstone that reserved the content's identity would be a
    // record of what was forgotten.
    let recapture = common::memory(&alice, "the spare key is under the mat", 1_700_200_000);
    let id = capture(&node, &recapture).await;
    assert_eq!(id, recapture.id, "a new capture is a new row, not a merge");

    // The counters moved with the status rather than being recounted.
    let stats = Counters::stats(&node.handle(), &alice)
        .await
        .expect("the counters read");
    assert_eq!(stats.by_status.get(StatusFilter::Erased.label()), Some(&1));

    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_retry_returns_the_receipt_without_erasing_twice() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    let memory = common::memory(&alice, "the badge number is on the card", 1_700_000_000);
    capture(&node, &memory).await;
    let eraser = Eraser::new();
    let first = eraser
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, memory.id, &authority(), now),
        )
        .await
        .expect("the first erasure runs");

    let repeated = eraser
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, memory.id, &authority(), now),
        )
        .await
        .expect("the receipt is replayed");
    assert_eq!(first, repeated);
    aicortex_store::DecisionOutbox::drain(
        &node.handle(),
        &node.ledger,
        UnixSeconds::new(1_700_400_000),
        100,
    )
    .await
    .unwrap();

    assert_eq!(
        node.ledger.count().await.unwrap(),
        2,
        "genesis and one erasure"
    );
    assert_eq!(
        MemoryRepo::new()
            .get(&node.handle(), &alice, memory.id)
            .await
            .unwrap()
            .unwrap()
            .updated,
        now
    );

    // A memory of another scope is not reachable either, which is 012 B-3
    // holding on the one path where crossing scopes would be irreversible.
    let bob = common::scope("bob");
    let error = eraser
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&bob, memory.id, &authority(), now),
        )
        .await
        .expect_err("another scope cannot erase this memory");
    assert!(error.message().contains("not an erasable row"), "{error}");

    // Only one Decision was appended, by the erasure that happened.
    let erasures = records(&node)
        .await
        .into_iter()
        .filter(|record| {
            record
                .decision()
                .is_ok_and(|decision| decision.kind.as_str() == KIND_ERASE)
        })
        .count();
    assert_eq!(erasures, 1, "a refused erasure appends nothing");

    node.shutdown().await;
}

// ---------------------------------------------------------------- FR-004

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr004_the_decision_carries_neither_the_body_nor_its_hash_preimage() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    // A distinctive token: if any part of the body reached the chain, a
    // substring search finds it.
    let token = "zarquon-flange-7731";
    let memory = common::memory(&alice, &format!("the passphrase is {token}"), 1_700_000_000);
    capture(&node, &memory).await;
    let digest = fingerprint::of_memory(&memory);

    let erased = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, memory.id, &authority(), now),
        )
        .await
        .expect("the erasure runs");

    let json = record_json(&node, erased.decision.as_str()).await;
    assert!(
        !json.contains(token),
        "the Decision must contain no substring of the erased body: {json}"
    );
    assert!(
        !json.contains("passphrase"),
        "nor any other part of it: {json}"
    );
    assert!(
        !json.contains(&digest),
        "nor the content fingerprint, which is its hash preimage: {json}"
    );

    // What it does carry is what B-7 names: the scope, the id, the authority
    // and a count of removed derivatives.
    assert!(json.contains(memory.id.to_string().as_str()));
    assert!(json.contains(&format!(r#""scope":"{alice}""#)), "{json}");
    assert!(json.contains(common::sub("alice").as_str()));
    assert!(json.contains("derivatives_removed"));
    assert!(json.contains("subject_request"));

    // And the whole chain says nothing about the body either, which is the
    // claim constitution XIII actually needs.
    for record in records(&node).await {
        let rendered = record.to_canonical_json().expect("a record renders");
        assert!(!rendered.contains(token), "the chain leaked the body");
    }

    node.shutdown().await;
}

// ---------------------------------------------------------------- B-8

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_derivative_is_marked_rather_than_erased_unless_cascading_is_asked_for() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    let origin = common::memory(&alice, "the quarterly numbers, in full", 1_700_000_000);
    capture(&node, &origin).await;
    let summary = common::derived_memory(
        &alice,
        "revenue rose",
        1_700_000_100,
        MemoryKind::Observation,
        vec![origin.id],
    );
    capture(&node, &summary).await;

    let erased = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, origin.id, &authority(), now),
        )
        .await
        .expect("the erasure runs");
    assert_eq!(erased.marked, 1, "the derivative is marked (B-8)");
    assert!(erased.cascaded.is_empty(), "cascading was not asked for");

    // The summary is still there and still says what it said.
    let stored = MemoryRepo::new()
        .get(&node.handle(), &alice, summary.id)
        .await
        .expect("the read succeeds")
        .expect("a derivative is not erased with its origin");
    assert_eq!(stored.status, Status::Active);
    assert_eq!(stored.body.text, "revenue rose");

    // And the mark is visible where a recall trace can read it.
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM memory WHERE id = $1 AND origin_erased = 1",
            vec![Value::from(summary.id.to_string())],
        )
        .await,
        1,
        "the derivative records that its origin is gone"
    );

    // Cascading is the explicit flag, and is reported in the Decision.
    let second_origin = common::memory(&alice, "the monthly numbers, in full", 1_700_000_200);
    capture(&node, &second_origin).await;
    let second_summary = common::derived_memory(
        &alice,
        "costs fell",
        1_700_000_300,
        MemoryKind::Observation,
        vec![second_origin.id],
    );
    capture(&node, &second_summary).await;

    let cascaded = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, second_origin.id, &authority(), now).cascading(),
        )
        .await
        .expect("the cascading erasure runs");
    assert_eq!(cascaded.cascaded, vec![second_summary.id]);
    let gone = MemoryRepo::new()
        .get(&node.handle(), &alice, second_summary.id)
        .await
        .expect("the read succeeds")
        .expect("the shell is retained");
    assert_eq!(gone.status, Status::Erased);
    assert!(gone.body.text.is_empty());

    let json = record_json(&node, cascaded.decision.as_str()).await;
    assert!(json.contains("\"cascade\":true"), "{json}");
    assert!(
        json.contains(second_summary.id.to_string().as_str()),
        "{json}"
    );

    node.shutdown().await;
}

// ---------------------------------------------------------------- FR-007

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_erasing_a_quarantined_memory_destroys_the_key_its_decision_names() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    let memory = common::memory(
        &alice,
        "an unattributable note about a person",
        1_700_000_000,
    );
    let quarantined = quarantine(&node, &memory).await;

    // ---- The presence, established before anything is erased. ----
    //
    // The key row exists, and it is the *right* key: recomputing the digest
    // the Decision carries, with the key read back out of the store,
    // reproduces it exactly. That is what makes the absence below a fact
    // about erasure rather than a fact about a key that was never written.
    let key = aicortex_store::DecisionKeyRepo::get(&node.handle(), &alice, &quarantined.key_id)
        .await
        .expect("the read succeeds")
        .expect("the Decision's key is in the store before the erasure");
    assert_eq!(
        key.digest(&quarantined.material),
        quarantined.digest.digest,
        "the stored key reproduces the Decision's digest, so it is the key that Decision names"
    );
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM decision_key WHERE memory_id = $1",
            vec![Value::from(quarantined.memory.to_string())],
        )
        .await,
        1
    );
    // The Decision naming it really is in the chain.
    let quarantine_json = record_json(&node, &format!("{KIND_QUARANTINE}-{}", memory.id)).await;
    assert!(quarantine_json.contains(quarantined.key_id.as_str()));

    // ---- The erasure. ----
    let erased = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, quarantined.memory, &authority(), now),
        )
        .await
        .expect("the erasure runs");
    assert_eq!(erased.keys_destroyed, 1, "B-11: the key went with the row");

    // ---- The absence. ----
    assert_eq!(
        aicortex_store::DecisionKeyRepo::get(&node.handle(), &alice, &quarantined.key_id)
            .await
            .expect("the read succeeds"),
        None,
        "FR-007: DecisionKeyRepo::get returns None for the key id the Decision names"
    );
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM decision_key WHERE key_id = $1",
            vec![Value::from(quarantined.key_id.as_str())],
        )
        .await,
        0,
        "FR-007: no decision_key row covering the erased object remains"
    );

    // ---- No replay path restores one. ----
    //
    // Redriving the outbox: the work the quarantine staged is drained, which
    // is the retry path spec 015's worker will run.
    Outbox::drain(&node.handle(), 100)
        .await
        .expect("the outbox drains");
    // Re-importing the same content: a fresh capture of the same body.
    let reimport = common::memory(
        &alice,
        "an unattributable note about a person",
        1_700_300_000,
    );
    capture(&node, &reimport).await;
    // Quarantining the exact erased body also mints a new key. First erase
    // the admitted recapture so the original scope can
    // exercise an exact-body quarantine without violating uniqueness.
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(
                &alice,
                reimport.id,
                &authority(),
                UnixSeconds::new(1_700_350_000),
            ),
        )
        .await
        .expect("the recapture erases");
    let second = quarantine(
        &node,
        &common::memory(
            &alice,
            "an unattributable note about a person",
            1_700_400_000,
        ),
    )
    .await;
    assert_ne!(second.key_id, quarantined.key_id);

    assert_eq!(
        aicortex_store::DecisionKeyRepo::get(&node.handle(), &alice, &quarantined.key_id)
            .await
            .expect("the read succeeds"),
        None,
        "FR-007: no replay mints a row under the destroyed key id"
    );
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM decision_key WHERE key_id = $1",
            vec![Value::from(quarantined.key_id.as_str())],
        )
        .await,
        0
    );

    // ---- And the honest caveat is said in so many words. ----
    let caveat = Erased::caveat();
    assert!(
        caveat.contains("before") && caveat.contains("backup"),
        "FR-007 requires the result to say a backup taken before the erasure still holds the key: \
         {caveat}"
    );
    let json = record_json(&node, erased.decision.as_str()).await;
    assert!(json.contains("caveat"), "and to carry it into the Decision");

    node.shutdown().await;
}

/// The key material of a quarantined capture, read straight out of the table.
///
/// The *secret*, not the key id. Scanning a backup for the id would say
/// nothing: the id is in the decision chain by design, so a backup that holds
/// the chain holds the id whether or not the key survived. The secret is the
/// thing that makes a chained digest confirmable, and it is the thing an
/// erasure has to take away.
async fn key_secret(node: &common::Node, key_id: &aicortex_store::DecisionKeyId) -> Vec<u8> {
    #[derive(serde::Deserialize)]
    struct SecretRow {
        secret: Vec<u8>,
    }
    let rows: Vec<SecretRow> = node
        .handle()
        .query_consistent(
            "SELECT secret FROM decision_key WHERE key_id = $1",
            vec![Value::from(key_id.as_str())],
        )
        .await
        .expect("the secret reads");
    let secret = rows.into_iter().next().expect("the key is there").secret;
    assert_eq!(secret.len(), 32, "a minted key is 32 bytes");
    secret
}

/// The positive control for the test below, and the caveat FR-007 requires
/// the result of an erasure to state in so many words.
///
/// Recover the actual pre-erasure snapshot after erasing its source. The key
/// must return: FR-007 requires this limitation to be stated, not hidden.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_a_backup_taken_before_the_erasure_still_holds_the_key() {
    let node = common::node().await;
    let alice = common::scope("alice");

    let memory = common::memory(
        &alice,
        "an unattributable note about a person",
        1_700_000_000,
    );
    let quarantined = quarantine(&node, &memory).await;
    let secret = key_secret(&node, &quarantined.key_id).await;

    let backup = backup_bytes(&node).await;
    assert!(
        contains(&backup, &secret),
        "a backup taken before the erasure holds the key, which is exactly what \
         Erased::caveat() says it does"
    );

    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(
                &alice,
                memory.id,
                &authority(),
                UnixSeconds::new(1_700_100_000),
            ),
        )
        .await
        .expect("the source is erased after its backup");
    assert_eq!(
        aicortex_store::DecisionKeyRepo::get(&node.handle(), &alice, &quarantined.key_id)
            .await
            .unwrap(),
        None
    );
    let recovered = common::recover_snapshot(&backup).await;
    let key =
        aicortex_store::DecisionKeyRepo::get(&recovered.handle(), &alice, &quarantined.key_id)
            .await
            .unwrap()
            .expect("a pre-erasure backup restores the old key");
    assert_eq!(key.digest(&quarantined.material), quarantined.digest.digest);
    recovered
        .ledger
        .verify()
        .await
        .expect("the recovered chain verifies");
    recovered.shutdown().await;

    // And the caveat says so, rather than leaving somebody to find out.
    let caveat = Erased::caveat();
    assert!(caveat.contains("backup"), "{caveat}");
    assert!(caveat.contains("before"), "{caveat}");
    assert!(caveat.contains("discarded"), "{caveat}");

    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_a_backup_taken_after_the_erasure_holds_no_key() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    let memory = common::memory(
        &alice,
        "an unattributable note about a person",
        1_700_000_000,
    );
    let quarantined = quarantine(&node, &memory).await;
    let secret = key_secret(&node, &quarantined.key_id).await;

    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, quarantined.memory, &authority(), now),
        )
        .await
        .expect("the erasure runs");

    let backup = backup_bytes(&node).await;
    assert!(
        !contains(&backup, &secret),
        "FR-007: a backup taken after the erasure holds no such key"
    );
    // The backup is a real snapshot of this store and not an empty file: it
    // holds the tombstone's id, so the absence above is an absence of the key
    // rather than an absence of everything.
    assert!(
        contains(&backup, quarantined.memory.to_string().as_bytes()),
        "the snapshot really is this store's"
    );

    let recovered = common::recover_snapshot(&backup).await;
    let tombstone = MemoryRepo::new()
        .get(&recovered.handle(), &alice, memory.id)
        .await
        .unwrap()
        .expect("the post-erasure snapshot restores the tombstone");
    assert_eq!(tombstone.status, Status::Erased);
    assert_eq!(
        aicortex_store::DecisionKeyRepo::get(&recovered.handle(), &alice, &quarantined.key_id)
            .await
            .unwrap(),
        None
    );
    Outbox::drain(&recovered.handle(), 100)
        .await
        .expect("recovered work redrives");
    let recaptured = quarantine(
        &recovered,
        &common::memory(
            &alice,
            "an unattributable note about a person",
            1_700_400_000,
        ),
    )
    .await;
    assert_ne!(recaptured.key_id, quarantined.key_id);
    assert_eq!(
        aicortex_store::DecisionKeyRepo::get(&recovered.handle(), &alice, &quarantined.key_id)
            .await
            .unwrap(),
        None
    );
    recovered
        .ledger
        .verify()
        .await
        .expect("the recovered chain verifies after replay");
    recovered.shutdown().await;

    node.shutdown().await;
}

/// Resolve once the scope holds at least `at_least` tombstones, and fewer
/// than `below`.
///
/// Polled rather than timed, so the moment a scope erasure is dropped is a
/// fact about the work it had done and not about how fast the machine is.
async fn erased_reaches(node: &common::Node, scope: &Scope, at_least: u64, below: u64) -> u64 {
    loop {
        let erased = common::count(
            node,
            "SELECT COUNT(*) AS count FROM memory WHERE scope_id = $1 AND status = 'erased'",
            vec![Value::from(&ScopeId::of(scope))],
        )
        .await;
        if erased >= at_least && erased < below {
            return erased;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Whether `haystack` contains `needle` as a contiguous byte sequence.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_erasing_a_scope_destroys_every_key_in_it_including_a_refusal_s() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    let memory = common::memory(
        &alice,
        "an unattributable note about a person",
        1_700_000_000,
    );
    let quarantined = quarantine(&node, &memory).await;
    // A refusal stores no row at all, so its key is reachable only through
    // the scope. It is the case a per-memory sweep would miss entirely.
    let refused = refusal_key(&node, &alice, UnixSeconds::new(1_700_000_100)).await;
    let bob = common::scope("bob");
    let bobs_key = refusal_key(&node, &bob, UnixSeconds::new(1_700_000_200)).await;

    // The presence, established first.
    for key_id in [&quarantined.key_id, &refused] {
        assert!(
            aicortex_store::DecisionKeyRepo::get(&node.handle(), &alice, key_id)
                .await
                .expect("the read succeeds")
                .is_some(),
            "the key must be there before the erasure, or its absence proves nothing"
        );
    }
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM decision_key WHERE scope_id = $1",
            vec![Value::from(&ScopeId::of(&alice))],
        )
        .await,
        2
    );

    let erased = Eraser::new()
        .erase_scope(&node.handle(), &node.ledger, &alice, &authority(), 100, now)
        .await
        .expect("the scope erasure runs");
    assert_eq!(erased.memories, 1);
    assert_eq!(erased.keys_destroyed, 2, "{erased:?}");

    // The absence, for both kinds of key.
    for key_id in [&quarantined.key_id, &refused] {
        assert_eq!(
            aicortex_store::DecisionKeyRepo::get(&node.handle(), &alice, key_id)
                .await
                .expect("the read succeeds"),
            None,
            "erasing a scope destroys every key in it (B-11)"
        );
    }
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM decision_key WHERE scope_id = $1",
            vec![Value::from(&ScopeId::of(&alice))],
        )
        .await,
        0
    );

    // A scope that holds only refusals still has its keys destroyed.
    assert!(
        aicortex_store::DecisionKeyRepo::get(&node.handle(), &bob, &bobs_key)
            .await
            .expect("the read succeeds")
            .is_some()
    );
    let erased = Eraser::new()
        .erase_scope(
            &node.handle(),
            &node.ledger,
            &bob,
            &Authority::of(common::sub("bob")),
            100,
            now,
        )
        .await
        .expect("a scope of refusals erases");
    assert_eq!(erased.keys_destroyed, 1);
    assert_eq!(erased.memories, 0);
    assert_eq!(erased.removed_derivatives, 1);
    assert_eq!(erased.batches, 1, "the key-only batch is journaled");
    let json = record_json(&node, erased.decision.as_str()).await;
    assert!(json.contains("\"keys_destroyed\":1"), "{json}");
    assert!(json.contains("\"derivatives_removed\":1"), "{json}");
    assert_eq!(
        aicortex_store::DecisionKeyRepo::get(&node.handle(), &bob, &bobs_key)
            .await
            .expect("the read succeeds"),
        None
    );

    let backup = backup_bytes(&node).await;
    let recovered = common::recover_snapshot(&backup).await;
    for (scope, key_id) in [
        (&alice, &quarantined.key_id),
        (&alice, &refused),
        (&bob, &bobs_key),
    ] {
        assert_eq!(
            aicortex_store::DecisionKeyRepo::get(&recovered.handle(), scope, key_id)
                .await
                .unwrap(),
            None
        );
    }
    Outbox::drain(&recovered.handle(), 100).await.unwrap();
    let replay = refusal_key(&recovered, &bob, UnixSeconds::new(1_700_400_000)).await;
    assert_ne!(replay, bobs_key);
    assert_eq!(
        aicortex_store::DecisionKeyRepo::get(&recovered.handle(), &bob, &bobs_key)
            .await
            .unwrap(),
        None
    );
    recovered.ledger.verify().await.unwrap();
    recovered.shutdown().await;

    node.shutdown().await;
}

// ---------------------------------------------------------------- FR-005

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_restart_with_a_held_lease_finishes_once_from_a_fresh_request() {
    let mut node = common::node().await;
    let scope = common::scope("restart-held-lease");
    let memory = common::memory(&scope, "erase once after restart", 1_700_000_000);
    capture(&node, &memory).await;
    let key = erasure_lease_key(&ScopeId::of(&scope));
    let held = node
        .handle()
        .lease(&key)
        .await
        .expect("the lease is held at stop");

    node = node.reopen_after_stop_with_lease(held).await;
    tokio::time::sleep(std::time::Duration::from_secs(LEASE_TTL_SECONDS + 1)).await;

    // This request is created after the wait. A request queued before expiry
    // is not reused, because hiqlite expires a dead holder on a fresh request.
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        Eraser::new().erase_scope(
            &node.handle(),
            &node.ledger,
            &scope,
            &authority(),
            2,
            AicortexTime::new(1_700_100_000),
        ),
    )
    .await
    .expect("the fresh request after TTL does not hang")
    .expect("the restarted operation completes");
    assert_eq!((result.batches, result.memories), (1, 1));
    assert_eq!(
        MemoryRepo::new()
            .get(&node.handle(), &scope, memory.id)
            .await
            .expect("the tombstone reads")
            .expect("the tombstone remains")
            .status,
        Status::Erased
    );
    aicortex_store::DecisionOutbox::drain(
        &node.handle(),
        &node.ledger,
        UnixSeconds::new(1_700_400_000),
        100,
    )
    .await
    .unwrap();
    assert_eq!(node.ledger.count().await.expect("the chain count"), 2);

    let repeated = Eraser::new()
        .erase_scope(
            &node.handle(),
            &node.ledger,
            &scope,
            &authority(),
            2,
            AicortexTime::new(1_700_200_000),
        )
        .await
        .expect("the completed operation is replayed");
    assert_eq!(repeated, result, "the operation is finished exactly once");
    aicortex_store::DecisionOutbox::drain(
        &node.handle(),
        &node.ledger,
        UnixSeconds::new(1_700_400_000),
        100,
    )
    .await
    .unwrap();
    assert_eq!(node.ledger.count().await.expect("the chain count"), 2);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_a_scope_erasure_of_five_thousand_memories_is_bounded_and_resumable() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let total = 5000_usize;

    // Seed the scope. The captures go through the gate and the repository, so
    // these are real rows with real provenance and real source log entries.
    let mut ids = Vec::with_capacity(total);
    let embedding = EmbeddingTarget::observe(&node.handle()).await.unwrap();
    for chunk in 0..(total / 100) {
        let mut txn = TxnBuilder::new();
        for index in 0..100 {
            let memory = common::memory(
                &alice,
                &format!("note number {}", chunk * 100 + index),
                1_700_000_000 + (chunk * 100 + index) as u64,
            );
            let admitted = common::admit(&memory);
            let provenance = memory.provenance.clone();
            MemoryRepo::new()
                .insert(
                    &mut txn,
                    &admitted,
                    &provenance,
                    &embedding,
                    &common::work(&memory),
                )
                .expect("the row stages");
            ids.push(memory.id);
        }
        node.handle()
            .txn(txn.into_statements())
            .await
            .expect("the seed commits");
    }
    assert_eq!(ids.len(), total);
    // Derivatives that must not be orphaned, on the first and the last row.
    seed_derivatives(&node, &alice, ids[0]).await;
    seed_derivatives(&node, &alice, ids[total - 1]).await;

    let eraser = eraser_with_future_tables();

    // The induced crash: the pass is dropped mid-flight, part way through.
    // A dropped future is exactly what a process that dies does to the work it
    // was running, and surviving it is what "resumable" has to mean.
    //
    // The drop is triggered by observed progress rather than by a stopwatch. A
    // fixed delay would be a race on a slower machine, where the window can
    // close before the first batch commits and the test would then be
    // asserting about an interruption that interrupted nothing.
    // `select!` borrows its branches, so the handle and the authority are
    // bound rather than built inline: a temporary would be dropped at the end
    // of the statement that borrows it.
    let handle = node.handle();
    let who = authority();
    let interrupted = tokio::select! {
        finished = eraser.erase_scope(&handle, &node.ledger, &alice, &who, 25, now)
            => Some(finished),
        partial = erased_reaches(&node, &alice, 50, total as u64) => {
            assert!(partial >= 50, "the pass made no progress before it was dropped");
            None
        }
    };
    assert!(
        interrupted.is_none(),
        "the pass was meant to be dropped part way through, not to finish"
    );
    let partial = common::count(
        &node,
        "SELECT COUNT(*) AS count FROM memory WHERE scope_id = $1 AND status = 'erased'",
        vec![Value::from(&ScopeId::of(&alice))],
    )
    .await;
    assert!(
        partial > 0 && partial < total as u64,
        "the interruption must leave the scope part way through, not untouched and not \
         finished: {partial} of {total}"
    );

    // Whatever the interruption left, a rerun completes it.
    let erased = eraser
        .erase_scope(
            &node.handle(),
            &node.ledger,
            &alice,
            &authority(),
            MAX_ERASURE_BATCH,
            now,
        )
        .await
        .expect("the resumed erasure completes");
    assert!(erased.batches >= 1, "{erased:?}");
    assert_eq!(erased.memories, total as u64);
    assert_eq!(erased.removed_derivatives, 3 * total as u64 + 6);
    assert_eq!(erased.keys_destroyed, 0);

    // Nothing is left un-erased.
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM memory WHERE scope_id = $1 AND status <> 'erased'",
            vec![Value::from(&ScopeId::of(&alice))],
        )
        .await,
        0,
        "a resumed scope erasure finishes the job"
    );
    // And the shells are all still there: erasure is not a delete (D-1).
    assert_eq!(
        common::count(
            &node,
            "SELECT COUNT(*) AS count FROM memory WHERE scope_id = $1",
            vec![Value::from(&ScopeId::of(&alice))],
        )
        .await,
        total as u64
    );

    // No orphaned embedding or chunk row, which is FR-005's own words, and
    // no text index frequency row (spec 016 B-5).
    for table in [
        "chunk",
        "embedding",
        "chunk_token",
        "token_df",
        "provenance",
        "memory_source",
    ] {
        assert_eq!(
            common::count(
                &node,
                &format!("SELECT COUNT(*) AS count FROM {table} WHERE scope_id = $1"),
                vec![Value::from(&ScopeId::of(&alice))],
            )
            .await,
            0,
            "{table} must hold no orphan after a scope erasure"
        );
    }

    // Bounded: the journal records more than one batch, which is the only
    // way 5000 memories could have been claimed at 500 a time.
    let batches = common::count(
        &node,
        "SELECT COUNT(*) AS count FROM erasure_journal WHERE scope_id = $1",
        vec![Value::from(&ScopeId::of(&alice))],
    )
    .await;
    assert!(
        batches >= (total as u64) / u64::from(MAX_ACCOUNTED_ERASURE_BATCH),
        "the full accounted sweep stayed within its tested commit bound: {batches}"
    );

    // One Decision at completion, not one per batch.
    let completions = records(&node)
        .await
        .into_iter()
        .filter(|record| {
            record
                .decision()
                .is_ok_and(|decision| decision.kind.as_str() == KIND_ERASE_SCOPE)
        })
        .count();
    assert_eq!(completions, 1, "B-9: a single Decision at completion");

    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_an_unbounded_erasure_batch_is_refused() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    for batch in [0, MAX_ERASURE_BATCH + 1] {
        let error = Eraser::new()
            .erase_scope(
                &node.handle(),
                &node.ledger,
                &alice,
                &authority(),
                batch,
                now,
            )
            .await
            .expect_err("an out-of-range batch is refused");
        assert!(error.message().contains("is not between 1 and"), "{error}");
    }

    node.shutdown().await;
}

// ---------------------------------------------------------------- AC-2

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_the_chain_still_verifies_after_an_erasure() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);

    let memory = common::memory(&alice, "an unattributable note", 1_700_000_000);
    let quarantined = quarantine(&node, &memory).await;
    let refused = refusal_key(&node, &alice, UnixSeconds::new(1_700_000_100)).await;
    let _ = refused;

    let before = node.ledger.head().await.expect("the head reads");
    node.ledger
        .verify()
        .await
        .expect("the chain verifies first");

    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, quarantined.memory, &authority(), now),
        )
        .await
        .expect("the erasure runs");

    aicortex_store::DecisionOutbox::drain(
        &node.handle(),
        &node.ledger,
        UnixSeconds::new(1_700_400_000),
        100,
    )
    .await
    .unwrap();
    // `Ledger::verify` is `verify_chain(Depth::Resident)`, which is exactly
    // what the chassis's `aicortex ledger verify` verb runs (`rahi_cli`).
    node.ledger
        .verify()
        .await
        .expect("AC-2: the chain is intact after an erasure");
    let after = node.ledger.head().await.expect("the head reads");
    assert_ne!(before, after, "the erasure appended to the chain");

    // The quarantine Decision is still in the chain, unaltered: erasure
    // destroys the key, never a record. What it costs is the ability to
    // confirm the digest, which is the whole of the bargain.
    let json = record_json(&node, &format!("{KIND_QUARANTINE}-{}", memory.id)).await;
    assert!(json.contains(quarantined.digest.digest.as_str()));
    assert!(json.contains(quarantined.key_id.as_str()));
    assert_eq!(
        aicortex_store::DecisionKeyRepo::get(&node.handle(), &alice, &quarantined.key_id)
            .await
            .expect("the read succeeds"),
        None,
        "the digest is in the chain forever and can no longer be confirmed"
    );

    node.shutdown().await;
}

// ---------------------------------------------------------------- the sweep

#[test]
fn the_sweep_names_every_table_a_later_spec_will_add() {
    // Specs 015 and 016 moved their now-real tables into the live sweep.
    let live: Vec<&str> = DERIVATIVES
        .iter()
        .map(|derivative| derivative.table)
        .collect();
    assert!(live.contains(&"chunk"), "015's chunks (B-7)");
    assert!(live.contains(&"embedding"), "015's vectors (B-7)");
    assert!(live.contains(&"chunk_token"), "016's index entries (B-7)");
    assert!(PLANNED.is_empty(), "no table is planned and not yet swept");
    for planned in PLANNED {
        assert!(
            !DERIVATIVES.contains(planned),
            "{} is in both lists: it was copied rather than moved",
            planned.table
        );
    }
    // Registering a live table again adds nothing, and registering a new
    // one is what makes it swept.
    let eraser = Eraser::new().also(Derivative::new("chunk_token", "memory_id", "scope_id"));
    assert_eq!(eraser.derivatives().len(), DERIVATIVES.len());
    let eraser = eraser.also(Derivative::new("later_table", "memory_id", "scope_id"));
    assert_eq!(eraser.derivatives().len(), DERIVATIVES.len() + 1);
    // Twice is once: a registry that grew on every call would emit a DELETE
    // per registration and count the same removal more than once.
    let eraser = eraser.also(Derivative::new("later_table", "memory_id", "scope_id"));
    assert_eq!(eraser.derivatives().len(), DERIVATIVES.len() + 1);
}

/// Run explicitly after building the current cell binary. This invokes the
/// actual chassis CLI against a real erasure, with the cell's own genesis.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires AICORTEX_VERIFY_BINARY built from the current tree"]
async fn ac2_literal_cli_verifies_a_real_erased_fixture() {
    use base64::Engine as _;
    use std::os::unix::fs::PermissionsExt;
    let binary = std::env::var("AICORTEX_VERIFY_BINARY").expect("the current cell binary");
    let fixture = common::Fixture::migrated_for_cell(|data_dir, cfg| {
        let keys = data_dir.parent().unwrap().join("keys");
        std::fs::create_dir(&keys).unwrap();
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700)).unwrap();
        let files = [
            (
                "ledger.key",
                base64::engine::general_purpose::STANDARD
                    .encode([7u8; 32])
                    .into_bytes(),
            ),
            ("hiqlite.json", serde_json::to_vec(&cfg.secrets).unwrap()),
            ("session.key", vec![8u8; 32]),
            ("backup.key", b"unused-by-ledger-verification".to_vec()),
            (
                "rauthy_admin_token",
                b"unused-by-ledger-verification".to_vec(),
            ),
        ];
        for (name, bytes) in files {
            let path = keys.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        // Let the chassis establish its era mark and fences on a fresh volume.
        // Planning opens and cleanly stops the node without creating genesis.
        let initialized = std::process::Command::new(&binary)
            .args(["migrate", "--plan"])
            .env("RAHI_PUBLIC_URL", "http://localhost:8080")
            .env("RAHI_DATA_DIR", data_dir.parent().unwrap())
            .env("RAHI_HIQLITE_RAFT_ADDR", cfg.raft_addr.to_string())
            .env("RAHI_HIQLITE_API_ADDR", cfg.api_addr.to_string())
            .output()
            .unwrap();
        assert!(
            initialized.status.success(),
            "{}",
            String::from_utf8_lossy(&initialized.stderr)
        );
    })
    .await;
    let cfg = fixture.store.config().clone();
    let verify = || {
        std::process::Command::new(&binary)
            .args(["ledger", "verify"])
            .env("RAHI_PUBLIC_URL", "http://localhost:8080")
            .env("RAHI_DATA_DIR", fixture.dir.path())
            .env("RAHI_HIQLITE_RAFT_ADDR", cfg.raft_addr.to_string())
            .env("RAHI_HIQLITE_API_ADDR", cfg.api_addr.to_string())
            .output()
            .unwrap()
    };
    fixture.store.shutdown().await.unwrap();
    drop(fixture.store);
    let initial = verify();
    assert!(
        initial.status.success(),
        "{}",
        String::from_utf8_lossy(&initial.stderr)
    );
    let store = rahi_store::Store::open(&cfg).await.unwrap();
    #[derive(serde::Deserialize)]
    struct Genesis {
        record: Vec<u8>,
    }
    let rows: Vec<Genesis> = store
        .handle()
        .query_consistent("SELECT record FROM kernel_decisions", vec![])
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let genesis = rahi_ledger::SignedRecord::from_bytes(&rows[0].record)
        .unwrap()
        .decision()
        .unwrap();
    let ledger = rahi_ledger::Ledger::open(
        store.handle(),
        rahi_ledger::LedgerSigner::from_seed([7u8; 32]),
        genesis.prev_hash,
    )
    .await
    .unwrap();
    let scope = common::scope("cli-fixture");
    let memory = common::memory(&scope, "distinctive CLI erasure fixture", 1_700_000_000);
    let mut txn = TxnBuilder::new();
    MemoryRepo::new()
        .insert(
            &mut txn,
            &common::admit(&memory),
            &memory.provenance,
            &EmbeddingTarget::observe(&store.handle()).await.unwrap(),
            &common::work(&memory),
        )
        .unwrap();
    store.handle().txn(txn.into_statements()).await.unwrap();
    Eraser::new()
        .erase(
            &store.handle(),
            &ledger,
            &Erasure::new(
                &scope,
                memory.id,
                &Authority::of(scope.owner.clone()),
                UnixSeconds::new(1_700_100_000),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        MemoryRepo::new()
            .get(&store.handle(), &scope, memory.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        Status::Erased
    );
    aicortex_store::DecisionOutbox::drain(
        &store.handle(),
        &ledger,
        UnixSeconds::new(1_700_100_000),
        100,
    )
    .await
    .unwrap();
    assert_eq!(ledger.count().await.unwrap(), 2);
    drop(ledger);
    store.shutdown().await.unwrap();
    drop(store);
    let result = verify();
    let stdout = String::from_utf8_lossy(&result.stdout);
    println!(
        "aicortex ledger verify: exit {:?}\n{stdout}",
        result.status.code()
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(stdout.contains("2 resident record(s)"), "{stdout}");
}

/// What the rows of a scope say in these tests, where a column holds content.
const CONTENT: &str = "vellichor marmalade";

/// A row that can arrive in a scope without a memory, for each table that can
/// hold one: the table, its columns and their values, `$1` being the scope.
const ARRIVES_ALONE: &[(&str, &str, &str)] = &[
    (
        "coordination_grant",
        "subject, client, role, repository, may_cancel, granted_by, granted, scope_id",
        "'alice', '', 'recipient', 'vellichor marmalade', 0, 'quillfeather', 1, $1",
    ),
    ("coordination_head", "epoch, seq, scope_id", "'e', 1, $1"),
    (
        "query_capture",
        "capture_id, query, filter, captured, expires, scope_id",
        "'q', 'vellichor marmalade', '{}', 1, 2, $1",
    ),
    (
        "query_capture_setting",
        "enabled, retention_days, updated_by, updated, scope_id",
        "1, 30, 'quillfeather', 1, $1",
    ),
    (
        "webhook_link",
        "id, platform, digest, expires, scope_id",
        "'l', 'slack', x'00', 1, $1",
    ),
    (
        "webhook_attempt",
        "workspace, external_user, scope_id",
        "'w', 'u', $1",
    ),
    (
        "recall_trace",
        "trace_id, query_hash, recorded_at, expires_at, trace, scope_id",
        "'t', 'q', 1, 2, '{}', $1",
    ),
    (
        "ingest_run",
        "run_id, source_id, started_by, state, item_budget, rate_per_second, started,
         touched, finished, scope_id",
        "'r', 's', 'alice', 'completed', 1, 1, 1, 1, 1, $1",
    ),
    (
        "ingest_cursor",
        "source_id, cursor, run_id, touched, scope_id",
        "'s', 'vellichor marmalade', 'r', 1, $1",
    ),
    (
        "ingest_item",
        "source_id, external_id, memory_id, digest, touched, scope_id",
        "'s', 'e', 'm', 'd', 1, $1",
    ),
    (
        "import_run",
        "archive, started_by, started, touched, phase, part, line, scope_id",
        "'a', 'alice', 1, 1, 0, 0, 0, $1",
    ),
    (
        "entity",
        "entity_id, kind, canonical, first_seen, last_seen, scope_id",
        "'e', 'person', 'vellichor marmalade', 1, 1, $1",
    ),
    (
        "claim_proposal",
        "proposal_id, claim_id, predicate, proposer, proposed_at, document, scope_id",
        "'p', 'c', 'x', 'alice', 1, '{\"value\":\"vellichor marmalade\"}', $1",
    ),
    (
        "claim_admission",
        "claim_id, proposal_id, policy_id, policy_version, authority, sourcing, verdict,
         evidence, relations, corrects, conflicts, admitted_at, scope_id",
        "'c', 'p', 'x', 1, 'a', 's', 'v', '[\"vellichor marmalade\"]', '[]', '[]', '[]', 1, $1",
    ),
    (
        "curation_worker",
        "worker, enabled, retirement_limit, window_secs, share_percent, share_floor,
         thresholds, updated_by, updated, scope_id",
        "'expire', 1, 1, 1, 1, 1, '{}', 'alice', 1, $1",
    ),
    (
        "curation_budget",
        "unit_limit, period_secs, scope_id",
        "1, 1, $1",
    ),
    (
        "curation_position",
        "worker, at, id, scope_id",
        "'consolidate', 1, 'm', $1",
    ),
    (
        "curation_run",
        "run_id, worker, state, plan_digest, partial, planned_retirements,
         planned_creations, window_used, valve_limit, live_outputs, started, finished,
         scope_id",
        "'c', 'expire', 'completed', 'd', 0, 0, 0, 0, 0, 0, 1, 1, $1",
    ),
    (
        "embedding_spend",
        "model_revision, batch_id, authorized_micros, currency, paused, created, updated,
         scope_id",
        "1, '', 1, 'USD', 0, 1, 1, $1",
    ),
    (
        "embedding_pass_marker",
        "memory_id, model_revision, scope_id",
        "'m', 1, $1",
    ),
    (
        "work_claim",
        "claim_key, holder, token, expires, renewed, scope_id",
        "'vellichor marmalade', 'agent', 1, 2, 1, $1",
    ),
    (
        "working_memory",
        "note_id, document, posted, expires, scope_id",
        "'n', '{\"text\":\"vellichor marmalade\"}', 1, 2, $1",
    ),
    (
        "review_item",
        "item_id, kind, subject, created, state, scope_id",
        "'i', 'contradiction', 's', 1, 'open', $1",
    ),
];

/// 049 B-8: erasing a memory removes its markers under every revision, and
/// no other memory's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasing_a_memory_removes_its_pass_markers() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let scope_id = ScopeId::of(&alice);
    let gone = capture(&node, &common::memory(&alice, "goes", 1_700_000_000)).await;
    let kept = capture(&node, &common::memory(&alice, "stays", 1_700_000_001)).await;
    let mut txn = TxnBuilder::new();
    for memory in [gone, kept] {
        for revision in [2, 3] {
            let model = aicortex_store::ActiveEmbedding {
                model_id: "test-local".to_owned(),
                revision,
            };
            aicortex_store::stage_pass_marker(&mut txn, scope_id.as_str(), memory, &model).unwrap();
        }
    }
    store.txn(txn.into_statements()).await.unwrap();
    let marked = async |memory| {
        let mut marked = Vec::new();
        for revision in [2, 3] {
            let read = aicortex_store::is_pass_work(&store, scope_id.as_str(), memory, revision);
            marked.push(read.await.unwrap());
        }
        marked
    };
    assert_eq!(marked(gone).await, [true, true]);

    Eraser::new()
        .erase(
            &store,
            &node.ledger,
            &Erasure::new(&alice, gone, &authority(), UnixSeconds::new(1_700_100_000)),
        )
        .await
        .expect("the erasure runs");
    assert_eq!(marked(gone).await, [false, false]);
    assert_eq!(marked(kept).await, [true, true]);
    node.shutdown().await;
}

/// A finished scope erasure is replayed only while the scope is still empty
/// (B-9, D-17). A row written afterwards without a memory or a digest key,
/// such as a webhook key, is removed by the next request too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_scope_erasure_removes_what_arrived_without_a_memory() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let erase = async || {
        Eraser::new()
            .erase_scope(&store, &node.ledger, &alice, &authority(), 100, now)
            .await
            .expect("the scope erasure runs")
    };
    let mut last = erase().await.decision;

    aicortex_store::WebhookRepo::browser_key(&store, &alice, now)
        .await
        .expect("a browser key is minted");
    for (table, columns, values) in [("webhook_key", "", "")]
        .into_iter()
        .chain(ARRIVES_ALONE.iter().copied())
    {
        let id = || vec![Value::from(&ScopeId::of(&alice))];
        if !columns.is_empty() {
            store
                .txn(vec![Statement::with_params(
                    format!("INSERT INTO {table} ({columns}) VALUES ({values})"),
                    id(),
                )])
                .await
                .unwrap_or_else(|error| panic!("{table}: {error}"));
        }
        let count = format!("SELECT COUNT(*) AS count FROM {table} WHERE scope_id = $1");
        assert_eq!(common::count(&node, &count, id()).await, 1, "{table}");
        let again = erase().await.decision;
        assert_ne!(again, last, "{table}: a new erasure is reported");
        assert_eq!(common::count(&node, &count, id()).await, 0, "{table}");
        last = again;
    }
    assert_eq!(erase().await.decision, last, "an empty scope is replayed");
    node.shutdown().await;
}

/// The rows of a scope that exist only beside a memory, a claim, an entity or
/// a run, and those erasure keeps. As [`ARRIVES_ALONE`], with `{memory}` for a
/// live memory of the scope.
const ARRIVES_BESIDE: &[(&str, &str, &str)] = &[
    (
        "coordination_cursor",
        "subject, client, consumer, epoch, view, served, confirmed, scope_id",
        "'alice', '', 'vellichor marmalade', 'e', 'v', 1, 0, $1",
    ),
    (
        "coordination_finding",
        "seq, place, subject, client, about, value, observed, admitted, stands, finding, scope_id",
        "1, 0, 'alice', '', 'vellichor marmalade', 'open', 1, 0, 1, 'vellichor marmalade', $1",
    ),
    (
        "coordination_object",
        "object_id, kind, bytes, algorithm, digest, scope_id",
        "'o', 'original', CAST('vellichor marmalade' AS BLOB), 'sha256', 'd', $1",
    ),
    (
        "coordination_history",
        "seq, archive, said_by, said_client, source, event_id, said_seq, said_recorded, size,
         original, scope_id",
        "1, 'a', 'vellichor marmalade', '', 's', 'e', 1, 1, 1, 'o', $1",
    ),
    (
        "coordination_settlement",
        "seq, finding_seq, finding_place, next_seq, next_place, about, kept, reason, original,
         scope_id",
        "2, 1, 0, 1, 0, 'vellichor marmalade', 1, 'vellichor marmalade', 'o', $1",
    ),
    (
        "coordination_event",
        "seq, subject, client, source, event_id, kind, conversation, request_id, revision,
         version, work, original, recorded, scope_id",
        "1, 'alice', '', 's', 'e', 'request-created', 'c', 'q', 1, 1, 'open', 'o', 1, $1",
    ),
    (
        "coordination_request",
        "request_id, revision, version, conversation, created_by, work, stopped, content,
         created, changed, scope_id",
        "'q', 1, 1, 'c', 'alice', 'open', 0, 'o', 1, 1, $1",
    ),
    (
        "coordination_delivery",
        "request_id, revision, recipient, repository, state, changed, scope_id",
        "'q', 1, 0, 'vellichor marmalade', 'pending', 1, $1",
    ),
    (
        "coordination_dependency",
        "request_id, revision, on_request, on_revision, scope_id",
        "'q', 1, 'p', 1, $1",
    ),
    (
        "entity_alias",
        "entity_id, alias, normalized, scope_id",
        "'e', 'vellichor marmalade', 'vellichor marmalade', $1",
    ),
    (
        "entity_merge",
        "merge_id, survivor, absorbed, merged_at, retain_until, scope_id",
        "'g', 'e', 'f', 1, 2, $1",
    ),
    (
        "mention",
        "memory_id, entity_id, byte_start, byte_end, confidence, extractor, extractor_version,
         scope_id",
        "'{memory}', 'e', 0, 4, 1, 'x', 1, $1",
    ),
    (
        "edge",
        "edge_id, subject, predicate, object_literal, confidence, extractor, extractor_version,
         valid_from, status, created, scope_id",
        "'d', 'e', 'likes', 'vellichor marmalade', 1, 'x', 1, 1, 'active', 1, $1",
    ),
    (
        "edge_source",
        "edge_id, memory_id, scope_id",
        "'d', '{memory}', $1",
    ),
    (
        "recall_trace_memory",
        "memory_id, trace_id, scope_id",
        "'{memory}', 't', $1",
    ),
    (
        "query_capture_result",
        "capture_id, memory_id, rank, score, scope_id",
        "'q', '{memory}', 1, 0.5, $1",
    ),
    (
        "contradiction",
        "contradiction_id, edge_a, edge_b, subject, predicate, detected, scope_id",
        "'k', 'd', 'f', 'e', 'likes', 1, $1",
    ),
    (
        "extraction",
        "memory_id, extractor, extractor_version, at, scope_id",
        "'{memory}', 'x', 1, 1, $1",
    ),
    ("claim_tx_counter", "seq, scope_id", "1, $1"),
    (
        "claim_history",
        "claim_id, subject_namespace, subject_kind, subject_key, predicate_namespace,
         predicate_name, predicate_version, slot_key, tx_seq, recorded_at, valid_time, authority,
         sourcing, admission, supersession, hostile_content, claim, scope_id",
        "'c', 'travel', 'booking', 'vellichor marmalade', 'travel', 'booking.locator', 1,
         'vellichor marmalade', 1, 1, '\"timeless\"', 'user_asserted', 'user', '{}',
         'explicit_only', 1, '{\"value\":\"vellichor marmalade\"}', $1",
    ),
    (
        "claim_relation",
        "from_claim_id, relation_kind, to_kind, to_id, tx_seq, recorded_at, authority, document,
         scope_id",
        "'c', 'supports', 'claim', 'b', 1, 1, 'user_asserted', '\"vellichor marmalade\"', $1",
    ),
    (
        "claim_retraction",
        "target_claim_id, tx_seq, recorded_at, document, scope_id",
        "'c', 1, 1, '\"vellichor marmalade\"', $1",
    ),
    (
        "claim_source",
        "claim_id, source_memory_id, scope_id",
        "'c', '{memory}', $1",
    ),
    (
        "curation_action",
        "run_id, worker, action, subject_kind, subject, prior_status, new_status, retires, at,
         scope_id",
        "'c', 'expire', 'expire', 'memory', '{memory}', 'active', 'expired', 1, 1, $1",
    ),
    (
        "curation_held_plan",
        "run_id, worker, plan_digest, state, held, scope_id",
        "'h', 'expire', 'd', 'open', 1, $1",
    ),
    (
        "import_map",
        "archive, kind, original_id, local_id, created, marker, scope_id",
        "'a', 'memories', 'vellichor marmalade', '{memory}', 1, 'marker', $1",
    ),
    (
        "import_note",
        "archive, kind, record, note, count, scope_id",
        "'a', 'memories', 'vellichor marmalade', 'merged', 1, $1",
    ),
    (
        "import_erased",
        "marker, scope_id",
        "'an earlier marker', $1",
    ),
    (
        "promotion",
        "memory_id, decision_id, promoted_by, promoted_at, review_due, scope_id",
        "'{memory}', 'memory.promote-1', 'sub-marchbanks', 1, 2, $1",
    ),
    (
        "decision_ref",
        "memory_id, decision_id, kind, created, scope_id",
        "'{memory}', 'memory.promote-1', 'promote', 1, $1",
    ),
    (
        "decision_outbox",
        "decision_id, decision, created, next_attempt, state, scope_id",
        "'delivered', '{}', 1, 1, 'appended', $1",
    ),
    (
        "decision_outbox",
        "decision_id, decision, created, next_attempt, state, scope_id",
        "'waiting', '{\"actor\":\"sub-marchbanks\"}', 1, 9999999999, 'pending', $1",
    ),
    (
        "review_item",
        "item_id, kind, subject, created, state, requested_by, scope_id",
        "'r1', 'promotion_request', '{memory}', 1, 'open', 'sub-marchbanks', $1",
    ),
    (
        "review_item",
        "item_id, kind, subject, created, state, resolved_by, resolved_at, resolution,
         decision_id, scope_id",
        "'r2', 'quarantine', '{memory}', 1, 'resolved', 'sub-marchbanks', 1, 'admit',
         'review.admit-1', $1",
    ),
    (
        "review_item",
        "item_id, kind, subject, created, state, scope_id",
        "'r3', 'stale_memory', '{memory}', 1, 'open', $1",
    ),
    (
        "review_source",
        "item_id, memory_id, scope_id",
        "'r2', '{memory}', $1",
    ),
];

/// The tables that hold nothing of the scope before the erasure: the schema's
/// own records, the deployment's configuration, and the chassis's bookkeeping,
/// of which the erasure's lease is one.
const OF_NO_SCOPE: &[&str] = &[
    "_metadata",
    "admission_policy",
    "embedding_model",
    "kernel_decision_collisions",
    "kernel_decision_coverage",
    "kernel_segments",
    "lease_fence",
    "predicate_registry",
    "rahi_passkey_credentials",
    "rahi_receipt",
    "rahi_revocation_floor",
    "rahi_revocation_jti",
    "rahi_revocation_sub",
    "rahi_schema_guard",
    "rahi_upgrade_transition",
    "schema_set_version",
    "schema_version",
    "sqlite_sequence",
];

/// What a scope erasure leaves: the table, and how many of its rows name the
/// scope, its owner, its project, or a memory of it (014 D-24).
const REMAINS: &[(&str, u64)] = &[
    ("claim_history", 1),
    ("claim_tx_counter", 1),
    ("decision_outbox", 4),
    ("decision_ref", 2),
    ("erasure_journal", 2),
    ("erasure_receipt", 2),
    ("import_erased", 2),
    ("kernel_decision_identity", 1),
    ("kernel_decisions", 2),
    ("lease_fence", 1),
    ("memory", 4),
    ("rahi_receipt_head", 4),
    ("scope", 1),
    ("scope_counter", 3),
];

/// The columns that still name the owner of the erased scope.
const NAMES_THE_OWNER: &[&str] = &[
    "decision_outbox.decision",
    "erasure_receipt.decision",
    "kernel_decisions.record",
];

/// The columns that still name its project: the Decisions taken before.
const NAMES_THE_PROJECT: &[&str] = &["decision_outbox.decision", "kernel_decisions.record"];

/// The columns that still name another person who acted in it.
const NAMES_ANOTHER_PERSON: &[&str] = &["decision_outbox.decision"];

/// Every table of the store and its columns, the engine's own included.
async fn schema(node: &common::Node) -> BTreeMap<String, Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Column {
        name: String,
        column: String,
    }
    let columns: Vec<Column> = node
        .handle()
        .query_consistent(
            "SELECT m.name AS name, c.name AS column FROM sqlite_master m
             JOIN pragma_table_info(m.name) c WHERE m.type = 'table' ORDER BY m.name, c.cid",
            vec![],
        )
        .await
        .expect("the schema reads");
    let mut tables = BTreeMap::<String, Vec<String>>::new();
    for Column { name, column } in columns {
        tables.entry(name).or_default().push(column);
    }
    tables
}

/// A predicate: a column, text or blob, contains one of the needles in `?1`.
/// It names its table, because `json_each` has columns `key` and `id` itself.
fn mentions(table: &str, column: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM json_each(?1) AS needle
         WHERE instr(CAST(\"{table}\".\"{column}\" AS BLOB), CAST(needle.value AS BLOB)) > 0)"
    )
}

/// How many rows of each table contain one of `needles`, for tables with any.
async fn rows_with(node: &common::Node, needles: &[String]) -> BTreeMap<String, u64> {
    let needles = serde_json::to_string(needles).unwrap();
    let mut found = BTreeMap::new();
    for (table, columns) in schema(node).await {
        let any: Vec<String> = columns
            .iter()
            .map(|column| mentions(&table, column))
            .collect();
        let sql = format!(
            "SELECT COUNT(*) AS count FROM \"{table}\" WHERE {}",
            any.join(" OR ")
        );
        let rows = common::count(node, &sql, vec![Value::from(needles.clone())]).await;
        if rows > 0 {
            found.insert(table, rows);
        }
    }
    found
}

/// Every `table.column` that contains `needle`.
async fn columns_with(node: &common::Node, needle: &str) -> BTreeSet<String> {
    let needle = serde_json::to_string(&[needle]).unwrap();
    let mut found = BTreeSet::new();
    for (table, columns) in schema(node).await {
        for column in columns {
            let sql = format!(
                "SELECT COUNT(*) AS count FROM \"{table}\" WHERE {}",
                mentions(&table, &column)
            );
            if common::count(node, &sql, vec![Value::from(needle.clone())]).await > 0 {
                found.insert(format!("{table}.{column}"));
            }
        }
    }
    found
}

/// Every row that belongs to a scope or contains one of `needles`, whole, with
/// the name of its table in front.
async fn rows_of(node: &common::Node, scope_id: &ScopeId, needles: &[String]) -> BTreeSet<String> {
    #[derive(serde::Deserialize)]
    struct Line {
        line: String,
    }
    let needles = serde_json::to_string(needles).unwrap();
    let mut found = BTreeSet::new();
    for (table, columns) in schema(node).await {
        let line: Vec<String> = columns.iter().map(|c| format!("quote(\"{c}\")")).collect();
        let mut any: Vec<String> = columns.iter().map(|c| mentions(&table, c)).collect();
        if columns.iter().any(|column| column == "scope_id") {
            any.push("scope_id = ?2".to_owned());
        } else {
            any.push("?2 = ''".to_owned());
        }
        let sql = format!(
            "SELECT '{table}: ' || {} AS line FROM \"{table}\" WHERE {}",
            line.join(" || ',' || "),
            any.join(" OR ")
        );
        let params = vec![Value::from(needles.clone()), Value::from(scope_id)];
        let rows: Vec<Line> = node.handle().query_consistent(sql, params).await.unwrap();
        found.extend(rows.into_iter().map(|row| row.line));
    }
    found
}

/// Put a row of `scope` in every table that holds one, and return what a row
/// that belongs to the scope can be recognized by.
async fn fill_every_table(node: &common::Node, scope: &Scope) -> Vec<String> {
    let store = node.handle();
    let at = UnixSeconds::new(1_700_000_000);
    let scope_id = ScopeId::of(scope);

    let refused = refusal_key(node, scope, at).await;
    let held = common::memory(scope, &format!("{CONTENT}, quarantined"), at.get());
    quarantine(node, &held).await;
    let gone = common::memory(scope, &format!("{CONTENT}, erased on its own"), at.get());
    capture(node, &gone).await;
    Eraser::new()
        .erase(
            &store,
            &node.ledger,
            &Erasure::new(scope, gone.id, &Authority::of(scope.owner.clone()), at),
        )
        .await
        .expect("one memory is erased before the scope");
    let live = common::memory(scope, &format!("{CONTENT}, live"), at.get());
    capture(node, &live).await;
    seed_derivatives(node, scope, live.id).await;
    seed_derived(node, scope, live.id, 1).await;

    aicortex_store::WebhookRepo::browser_key(&store, scope, at)
        .await
        .expect("a browser key is minted");
    aicortex_store::CredentialRepo::put(
        &store,
        &aicortex_store::CredentialAccount {
            scope,
            source: &aicortex_types::SourceSystem::new("mail").unwrap(),
            label: &aicortex_store::CredentialLabel::new("inbox").unwrap(),
        },
        &aicortex_store::SourceSecret::new(b"an app password".to_vec()).unwrap(),
        &aicortex_store::SealingKey::derive(&[7; 32]).unwrap(),
        &scope.owner,
        at,
    )
    .await
    .unwrap();
    let mut txn = TxnBuilder::new();
    txn.push(Statement::with_params(
        "INSERT INTO gate_override (refusal_decision, scope_id, key_id, memory_id, operator_sub,
             reason_code, justification, created)
         VALUES ('refusal', ?1, ?2, ?3, 'sub-marchbanks', 'policy_denied', ?4, 1)",
        vec![
            Value::from(&scope_id),
            Value::from(refused.as_str()),
            Value::from(live.id.to_string()),
            Value::from(CONTENT),
        ],
    ));
    txn.push(Statement::with_params(
        "INSERT INTO rahi_processing_attempt (key_digest, revision, processor,
             processor_revision, attempt, outcome, started_at)
         SELECT key_digest, revision, processor, processor_revision, 1, 'failed', 1
         FROM rahi_processing WHERE tenant = ?1 AND key = ?2",
        vec![Value::from(&scope_id), Value::from(live.id.to_string())],
    ));
    store.txn(txn.into_statements()).await.unwrap();
    for (table, columns, values) in ARRIVES_ALONE.iter().chain(ARRIVES_BESIDE) {
        let values = values.replace("{memory}", &live.id.to_string());
        store
            .txn(vec![Statement::with_params(
                format!("INSERT INTO {table} ({columns}) VALUES ({values})"),
                vec![Value::from(&scope_id)],
            )])
            .await
            .unwrap_or_else(|error| panic!("{table}: {error}"));
    }

    #[derive(serde::Deserialize)]
    struct Id {
        id: String,
    }
    let memories: Vec<Id> = store
        .query_consistent(
            "SELECT id FROM memory WHERE scope_id = ?1",
            vec![Value::from(&scope_id)],
        )
        .await
        .unwrap();
    assert_eq!(memories.len(), 4);
    let mut names = vec![
        scope_id.as_str().to_owned(),
        scope.owner.as_str().to_owned(),
        ScopeId::key_of(scope).to_owned(),
    ];
    for Id { id } in memories {
        // The chassis names a queue row by this digest once the id is gone.
        let key = ReceiptKey::new(
            scope_id.as_str(),
            aicortex_store::EMBEDDING_NAMESPACE,
            id.clone(),
        );
        names.push(key.unwrap().key_digest());
        names.push(id);
    }
    names
}

/// B-7 and B-9: an erasure is of one scope. Another scope of the same person,
/// with a row in every table that can hold one, keeps each of them as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_an_erasure_changes_no_row_of_another_scope() {
    let node = common::node().await;
    let store = node.handle();
    let owner = common::sub("quillfeather");
    let kept = Scope::project(owner.clone(), ProjectKey::new("ambergris-almanac").unwrap());
    let kept_id = ScopeId::of(&kept);
    // The person's name is in the rows of both scopes, so it tells nothing.
    let mut names = fill_every_table(&node, &kept).await;
    names.retain(|name| name != owner.as_str());

    let erased = Scope::personal(owner);
    let at = UnixSeconds::new(1_700_000_000);
    let mut ids = Vec::new();
    for n in 0..2 {
        let mut memory = common::memory(&erased, &format!("{CONTENT}, live"), at.get() + n);
        if n == 1 {
            memory.kind = MemoryKind::Task;
        }
        capture(&node, &memory).await;
        seed_derivatives(&node, &erased, memory.id).await;
        ids.push(memory.id);
    }

    let before = rows_of(&node, &kept_id, &names).await;
    assert!(before.len() > 40, "{}", before.len());
    let authority = authority();
    let one = Erasure::new(&erased, ids[0], &authority, at);
    let one = Eraser::new().erase(&store, &node.ledger, &one).await;
    one.expect("one memory is erased");
    assert_eq!(rows_of(&node, &kept_id, &names).await, before);
    let all = Eraser::new()
        .erase_scope(&store, &node.ledger, &erased, &authority, 100, at)
        .await
        .expect("the scope erasure runs");
    assert_eq!(all.memories, 1);
    assert_eq!(rows_of(&node, &kept_id, &names).await, before);
    node.shutdown().await;
}

/// B-9 and D-24: a scope that has a row in every table that can hold one is
/// erased, and the whole store is read afterwards. What is left is listed
/// here in full, so a table added later has to be filled above and either
/// emptied by the erasure or added to [`REMAINS`] with its reason in D-24.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_a_scope_erasure_leaves_exactly_this() {
    let node = common::node().await;
    let store = node.handle();
    let scope = Scope::project(
        common::sub("quillfeather"),
        ProjectKey::new("ambergris-almanac").unwrap(),
    );
    let scope_id = ScopeId::of(&scope);
    let names = fill_every_table(&node, &scope).await;
    let memories: Vec<MemoryId> = names.iter().filter_map(|name| name.parse().ok()).collect();
    assert_eq!(memories.len(), 4);

    // Nothing below is true of a table that was empty to begin with.
    let before = rows_with(&node, &names).await;
    let mut unfilled = Vec::new();
    for (table, columns) in schema(&node).await {
        let filled = if columns.iter().any(|column| column == "scope_id") {
            let count = format!("SELECT COUNT(*) AS count FROM {table} WHERE scope_id = $1");
            common::count(&node, &count, vec![Value::from(&scope_id)]).await > 0
        } else {
            before.contains_key(&table)
        };
        if !filled {
            unfilled.push(table);
        }
    }
    assert_eq!(unfilled, OF_NO_SCOPE, "a table of the scope has no row");
    let content = columns_with(&node, CONTENT).await;
    assert!(content.contains("memory.record"), "{content:?}");

    Eraser::new()
        .erase_scope(
            &store,
            &node.ledger,
            &scope,
            &Authority::of(scope.owner.clone()),
            100,
            UnixSeconds::new(1_700_500_000),
        )
        .await
        .expect("the scope erasure runs");

    let left = rows_with(&node, &names).await;
    let left: Vec<(&str, u64)> = left.iter().map(|(t, n)| (t.as_str(), *n)).collect();
    assert_eq!(left, REMAINS);
    for table in ["decision_key", "webhook_key", "source_credentials"] {
        let count = format!("SELECT COUNT(*) AS count FROM {table} WHERE scope_id = $1");
        let rows = common::count(&node, &count, vec![Value::from(&scope_id)]).await;
        assert_eq!(rows, 0, "{table}");
    }

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct ScopeLeft {
        scope_id: String,
        owner: String,
        kind: String,
        key: String,
        created: i64,
    }
    let rows: Vec<ScopeLeft> = store
        .query_consistent("SELECT * FROM scope", vec![])
        .await
        .unwrap();
    assert_eq!(
        rows,
        [ScopeLeft {
            scope_id: scope_id.as_str().to_owned(),
            owner: String::new(),
            kind: "project".to_owned(),
            key: scope_id.as_str().to_owned(),
            created: 1_700_000_000,
        }]
    );
    assert_eq!(schema(&node).await["scope"].len(), 5);

    for (needle, expected) in [
        (scope.owner.as_str(), NAMES_THE_OWNER),
        (ScopeId::key_of(&scope), NAMES_THE_PROJECT),
        ("sub-marchbanks", NAMES_ANOTHER_PERSON),
        (CONTENT, &[]),
    ] {
        let found = columns_with(&node, needle).await;
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        assert_eq!(found, expected, "{needle}");
    }

    // The erasure's own Decision reaches the chain, and brings no content.
    assert!(!records(&node).await.is_empty());
    assert_eq!(columns_with(&node, CONTENT).await, BTreeSet::new());

    // A scope that is used again has its row back, and its tombstones read.
    assert_eq!(ScopeRepo::get(&store, &scope).await.unwrap(), None);
    let new = common::memory(&scope, "a new beginning", 1_700_600_000);
    capture(&node, &new).await;
    let row = ScopeRepo::get(&store, &scope).await.unwrap().unwrap();
    assert_eq!(row.scope, scope);
    for id in memories {
        let memory = MemoryRepo::new().get(&store, &scope, id).await.unwrap();
        assert_eq!(memory.unwrap().status, Status::Erased);
    }
    node.shutdown().await;
}

/// D-24: a tombstone or a delivered receipt that is not JSON keeps no name,
/// and does not stop the scope erasure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_a_scope_erasure_blanks_what_does_not_read() {
    let node = common::node().await;
    let store = node.handle();
    let scope = common::scope("quillfeather");
    let memory = common::memory(&scope, "a passing note", 1_700_000_000);
    let memory = capture(&node, &memory).await;
    let authority = Authority::of(scope.owner.clone());
    let now = UnixSeconds::new(1_700_100_000);
    let request = Erasure::new(&scope, memory, &authority, now);
    let eraser = Eraser::new();
    eraser.erase(&store, &node.ledger, &request).await.unwrap();
    let damaged = "{\"scope\":\"quillfeather";
    let own = || vec![Value::from(&ScopeId::of(&scope)), Value::from(damaged)];
    store
        .txn(vec![
            Statement::with_params("UPDATE memory SET record = ?2 WHERE scope_id = ?1", own()),
            Statement::with_params(
                "UPDATE erasure_receipt SET decision = ?2, delivered = 1 WHERE scope_id = ?1",
                own(),
            ),
        ])
        .await
        .unwrap();
    eraser
        .erase_scope(&store, &node.ledger, &scope, &authority, 100, now)
        .await
        .expect("the scope erasure runs");
    let left = columns_with(&node, damaged).await;
    assert!(left.is_empty(), "{left:?}");
    node.shutdown().await;
}

async fn seed_derived(node: &common::Node, scope: &Scope, origin: MemoryId, total: usize) {
    let embedding = EmbeddingTarget::observe(&node.handle()).await.unwrap();
    let mut left = total;
    while left > 0 {
        let page = left.min(100);
        let mut txn = TxnBuilder::new();
        for index in 0..page {
            let memory = common::derived_memory(
                scope,
                &format!("derived note {} of {origin}", left - index),
                1_700_000_100,
                MemoryKind::Observation,
                vec![origin],
            );
            MemoryRepo::new()
                .insert(
                    &mut txn,
                    &common::admit(&memory),
                    &memory.provenance.clone(),
                    &embedding,
                    &common::work(&memory),
                )
                .expect("the row stages");
        }
        node.handle().txn(txn.into_statements()).await.unwrap();
        left -= page;
    }
}

/// D-19: a cascade at the bound commits, and one past it is refused before
/// anything is staged, with its code and what to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_cascade_is_bounded() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let most = MAX_CASCADE_MEMORIES - 1;

    let full = common::memory(&alice, "an origin at the bound", 1_700_000_000);
    capture(&node, &full).await;
    seed_derived(&node, &alice, full.id, most).await;
    let erased = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, full.id, &authority(), now).cascading(),
        )
        .await
        .expect("a cascade at the bound commits");
    assert_eq!(erased.cascaded.len(), most);

    let over = common::memory(&alice, "an origin past the bound", 1_700_000_000);
    capture(&node, &over).await;
    seed_derived(&node, &alice, over.id, most + 1).await;
    let refused = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, over.id, &authority(), now).cascading(),
        )
        .await
        .expect_err("a cascade past the bound is refused");
    assert!(
        matches!(&refused, rahi_types::Error::Validation(detail)
            if detail.starts_with(CASCADE_TOO_LARGE) && detail.contains("nothing was erased")),
        "{refused:?}"
    );
    let live = "SELECT COUNT(*) AS count FROM memory WHERE status <> 'erased'";
    assert_eq!(
        common::count(&node, live, Vec::new()).await,
        MAX_CASCADE_MEMORIES as u64 + 1,
        "nothing was erased"
    );

    // Parts count the same, although no cascade is asked for (D-28).
    let parts = format!("UPDATE provenance SET extractor_name = '{ATOMIZER}'");
    node.handle()
        .txn(vec![Statement::new(parts)])
        .await
        .unwrap();
    let refused = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, over.id, &authority(), now),
        )
        .await;
    assert!(
        matches!(&refused, Err(rahi_types::Error::Validation(detail))
            if detail.starts_with(CASCADE_TOO_LARGE)),
        "{refused:?}"
    );

    let origin = MemoryRepo::new()
        .get(&node.handle(), &alice, over.id)
        .await
        .unwrap()
        .expect("the origin is untouched");
    assert_eq!(origin.status, Status::Active);
    node.shutdown().await;
}

async fn status_of(node: &common::Node, scope: &Scope, id: MemoryId) -> Status {
    MemoryRepo::new()
        .get(&node.handle(), scope, id)
        .await
        .expect("the read succeeds")
        .expect("the row is retained")
        .status
}

/// B-8, D-20: a memory derived from the target after a host prepared its
/// cascade is not left behind. The host's commit conflicts, and nothing of its
/// transaction lands; preparing again reaches both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_host_cascade_conflicts_when_a_derived_memory_arrived_after_preparing() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let origin = common::memory(&alice, "the origin of a slow cascade", 1_700_000_000);
    capture(&node, &origin).await;
    let derive = |text: &str| {
        common::derived_memory(
            &alice,
            text,
            1_700_000_100,
            MemoryKind::Observation,
            vec![origin.id],
        )
    };
    let early = derive("derived before preparing");
    capture(&node, &early).await;

    let eraser = Eraser::new();
    let authority = authority();
    let handle = node.handle();
    let prepare = || eraser.prepare_erase(&handle, &alice, origin.id, true, &authority, now);
    let prepared = prepare().await.expect("the cascade prepares");
    let late = derive("derived between preparing and committing");
    capture(&node, &late).await;

    let mut txn = TxnBuilder::new();
    Eraser::stage_erase(&mut txn, prepared).unwrap();
    let outcome = handle.txn(txn.into_statements()).await;
    assert!(
        matches!(&outcome, Err(error @ rahi_types::Error::Conflict(_))
            if Eraser::must_prepare_again(error)),
        "the commit did not conflict: ok {}, late memory {:?}",
        outcome.is_ok(),
        status_of(&node, &alice, late.id).await
    );
    for id in [origin.id, early.id, late.id] {
        assert_eq!(status_of(&node, &alice, id).await, Status::Active);
    }

    let mut txn = TxnBuilder::new();
    let staged = Eraser::stage_erase(&mut txn, prepare().await.unwrap()).unwrap();
    assert_eq!(staged.cascaded.len(), 2);
    handle.txn(txn.into_statements()).await.unwrap();
    for id in [origin.id, early.id, late.id] {
        assert_eq!(status_of(&node, &alice, id).await, Status::Erased);
    }
    node.shutdown().await;
}

/// B-8, D-20: the standalone erase has the same window. A trigger derives a
/// live memory from the target inside every attempt, after its list was read,
/// so each attempt meets one it did not list and the retry must end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_standalone_cascade_stops_retrying_with_a_conflict() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let origin = common::memory(&alice, "an origin that keeps growing", 1_700_000_000);
    capture(&node, &origin).await;
    let late = common::memory(&alice, "becomes derived in the window", 1_700_000_100);
    capture(&node, &late).await;
    node.handle()
        .txn(vec![Statement::new(format!(
            "CREATE TRIGGER derive_late AFTER INSERT ON erasure_receipt BEGIN
                 INSERT INTO memory_derivation (memory_id, parent_id, position, scope_id)
                 VALUES ('{}', '{}', 0, NEW.scope_id);
             END",
            late.id, origin.id
        ))])
        .await
        .unwrap();
    let authority = authority();
    let cascade = Erasure::new(&alice, origin.id, &authority, now).cascading();
    let outcome = Eraser::new()
        .erase(&node.handle(), &node.ledger, &cascade)
        .await;
    assert!(
        matches!(&outcome, Err(rahi_types::Error::Conflict(detail))
            if detail.contains("nothing was erased")),
        "{outcome:?}, late memory {:?}",
        status_of(&node, &alice, late.id).await
    );
    for id in [origin.id, late.id] {
        assert_eq!(status_of(&node, &alice, id).await, Status::Active);
    }

    // Without cascading the same arrival is only marked, as B-8 says.
    let erased = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, origin.id, &authority, now),
        )
        .await
        .expect("an erasure that does not cascade does not conflict");
    assert_eq!(erased.marked, 1);
    assert_eq!(status_of(&node, &alice, late.id).await, Status::Active);
    node.shutdown().await;
}

/// D-28: the same bound holds without cascading when what keeps arriving is a
/// part of the memory. The erasure gives up, having erased nothing, and says
/// so; once parts stop arriving it goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_an_erasure_stops_retrying_when_parts_keep_arriving() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let whole = common::memory(&alice, "a note that keeps being split", 1_700_000_000);
    let late = common::memory(&alice, "becomes a part in the window", 1_700_000_100);
    capture(&node, &whole).await;
    capture(&node, &late).await;
    let sql = [
        format!(
            "UPDATE provenance SET extractor_name = '{ATOMIZER}' WHERE memory_id = '{}'",
            late.id
        ),
        format!(
            "CREATE TRIGGER split_late AFTER INSERT ON erasure_receipt BEGIN
                 INSERT INTO memory_derivation (memory_id, parent_id, position, scope_id)
                 VALUES ('{}', '{}', 0, NEW.scope_id);
             END",
            late.id, whole.id
        ),
    ];
    let handle = node.handle();
    handle
        .txn(sql.into_iter().map(Statement::new).collect::<Vec<_>>())
        .await
        .unwrap();
    let authority = authority();
    let erasure = Erasure::new(&alice, whole.id, &authority, now);
    let outcome = Eraser::new().erase(&handle, &node.ledger, &erasure).await;
    assert!(
        matches!(&outcome, Err(rahi_types::Error::Conflict(detail))
            if detail.contains("nothing was erased")),
        "{outcome:?}"
    );
    for id in [whole.id, late.id] {
        assert_eq!(status_of(&node, &alice, id).await, Status::Active);
    }

    handle
        .txn(vec![Statement::new("DROP TRIGGER split_late")])
        .await
        .unwrap();
    let erased = Eraser::new().erase(&handle, &node.ledger, &erasure).await;
    assert!(erased.unwrap().cascaded.is_empty());
    assert_eq!(status_of(&node, &alice, late.id).await, Status::Active);
    node.shutdown().await;
}

fn part_of(scope: &Scope, whole: &Memory, text: &str) -> Memory {
    let kind = MemoryKind::Observation;
    let mut part = common::derived_memory(scope, text, 1_700_000_100, kind, vec![whole.id]);
    if let Some(extractor) = part.provenance.extractor.as_mut() {
        extractor.name = ATOMIZER.to_owned();
    }
    part
}

/// B-8, D-28: the parts the atomizer made of a memory go with it, although no
/// cascade was asked for. A summary of it stays and is marked, and so is one of
/// a part. A cascade reaches the parts of what it erases.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_the_parts_of_a_split_memory_are_erased_with_it() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let kind = MemoryKind::Observation;
    let summary = |text: &str, of: &Memory| {
        common::derived_memory(&alice, text, 1_700_000_200, kind, vec![of.id])
    };
    let whole = common::memory(&alice, "a long note about two things", 1_700_000_000);
    let parts = [
        part_of(&alice, &whole, "one thing"),
        part_of(&alice, &whole, "the other thing"),
    ];
    let of_whole = summary("what the note says", &whole);
    let of_part = summary("what one part says", &parts[0]);
    let origin = common::memory(&alice, "an origin", 1_700_000_000);
    let long = summary("a long summary of the origin", &origin);
    let piece = part_of(&alice, &long, "a piece of the summary");
    let all = [&whole, &parts[0], &parts[1], &of_whole, &of_part, &origin];
    for memory in all.into_iter().chain([&long, &piece]) {
        capture(&node, memory).await;
    }

    let (authority, handle) = (authority(), node.handle());
    let erase = async |erasure: Erasure<'_>| {
        Eraser::new()
            .erase(&handle, &node.ledger, &erasure)
            .await
            .unwrap()
    };
    let erased = erase(Erasure::new(&alice, whole.id, &authority, now)).await;
    assert_eq!(erased.cascaded, parts.each_ref().map(|part| part.id));
    assert_eq!(erased.marked, 2);
    for part in &parts {
        assert_eq!(status_of(&node, &alice, part.id).await, Status::Erased);
    }
    for kept in [&of_whole, &of_part, &piece] {
        assert_eq!(status_of(&node, &alice, kept.id).await, Status::Active);
    }

    let erased = erase(Erasure::new(&alice, origin.id, &authority, now).cascading()).await;
    assert_eq!(erased.cascaded, [long.id, piece.id]);
    assert_eq!(status_of(&node, &alice, piece.id).await, Status::Erased);
    node.shutdown().await;
}

/// D-28: a part that has parts takes them along, also when they name each
/// other. An import keeps the extractor an archive names, so such rows can be.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_part_of_a_part_is_erased_too() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let (authority, handle) = (authority(), node.handle());
    for cascade in [false, true] {
        let text = |name: &str| format!("{name}, cascade {cascade}");
        let whole = common::memory(&alice, &text("the whole"), 1_700_000_000);
        let part = part_of(&alice, &whole, &text("a part"));
        let inner = part_of(&alice, &part, &text("a part of the part"));
        for memory in [&whole, &part, &inner] {
            capture(&node, memory).await;
        }
        let looped = format!(
            "INSERT INTO memory_derivation (memory_id, parent_id, position, scope_id)
             VALUES ('{}', '{}', 1, '{}')",
            part.id,
            inner.id,
            ScopeId::of(&alice)
        );
        handle.txn(vec![Statement::new(looped)]).await.unwrap();
        let erasure = Erasure {
            cascade,
            ..Erasure::new(&alice, whole.id, &authority, now)
        };
        let erased = Eraser::new().erase(&handle, &node.ledger, &erasure).await;
        assert_eq!(erased.unwrap().cascaded, [part.id, inner.id]);
        assert_eq!(status_of(&node, &alice, inner.id).await, Status::Erased);
    }
    node.shutdown().await;
}

/// D-28: a split that commits between preparing and committing an erasure
/// leaves no part behind. The commit conflicts and preparing again reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_part_that_arrived_after_preparing_is_not_left_behind() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let kind = MemoryKind::Observation;
    let origin = common::memory(&alice, "an origin", 1_700_000_000);
    let long = common::derived_memory(&alice, "long", 1_700_000_100, kind, vec![origin.id]);
    capture(&node, &origin).await;
    capture(&node, &long).await;
    let (authority, handle) = (authority(), node.handle());
    let eraser = Eraser::new();
    // The cascade reads `long` as derived; the late part is one of `long`.
    for (target, cascade, text) in [(long.id, false, "a late part"), (origin.id, true, "later")] {
        let prepared = eraser
            .prepare_erase(&handle, &alice, target, cascade, &authority, now)
            .await
            .unwrap();
        capture(&node, &part_of(&alice, &long, text)).await;
        let mut txn = TxnBuilder::new();
        Eraser::stage_erase(&mut txn, prepared).unwrap();
        let outcome = handle.txn(txn.into_statements()).await;
        assert!(
            matches!(&outcome, Err(error) if Eraser::must_prepare_again(error)),
            "cascade {cascade}: the commit did not conflict"
        );
        assert_eq!(status_of(&node, &alice, target).await, Status::Active);
    }
    // One more preparation is enough: no try but the first meets a new part.
    let mut txn = TxnBuilder::new();
    let prepared = eraser
        .prepare_erase(&handle, &alice, long.id, false, &authority, now)
        .await
        .unwrap();
    let erased = Eraser::stage_erase(&mut txn, prepared).unwrap();
    handle.txn(txn.into_statements()).await.unwrap();
    assert_eq!(erased.cascaded.len(), 2);
    assert_eq!(status_of(&node, &alice, long.id).await, Status::Erased);
    node.shutdown().await;
}

/// D-23: when the erasure cascaded, what is derived later is refused, whether
/// it names the memory the erasure was asked for or one that went with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_memory_derived_from_a_cascaded_erasure_is_refused() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let derived = |text, parents| {
        common::derived_memory(
            &alice,
            text,
            1_700_000_100,
            MemoryKind::Observation,
            parents,
        )
    };
    let target = common::memory(&alice, "erased with what is derived", 1_700_000_000);
    let kept = common::memory(&alice, "kept", 1_700_000_000);
    let child = derived("a summary that goes too", vec![target.id]);
    for memory in [&target, &kept, &child] {
        capture(&node, memory).await;
    }
    let authority = authority();
    let now = UnixSeconds::new(1_700_100_000);
    let request = Erasure::new(&alice, target.id, &authority, now).cascading();
    let done = Eraser::new()
        .erase(&node.handle(), &node.ledger, &request)
        .await
        .expect("the erasure succeeds");
    assert_eq!(done.cascaded, [child.id]);

    for (text, parents) in [
        ("late, from the target", vec![target.id]),
        ("late, from what went with it", vec![kept.id, child.id]),
    ] {
        let late = derived(text, parents);
        let mut txn = TxnBuilder::new();
        Lifecycle::new()
            .capture(
                &node.handle(),
                &mut txn,
                &common::admit(&late),
                &common::work(&late),
            )
            .await
            .unwrap();
        let refused = node.handle().txn(txn.into_statements()).await;
        assert!(
            matches!(refused, Err(rahi_types::Error::Conflict(_))),
            "{refused:?}"
        );
        let sql = "SELECT COUNT(*) AS count FROM memory WHERE id = ?1";
        let rows = common::count(&node, sql, vec![Value::from(late.id.to_string())]);
        assert_eq!(rows.await, 0, "{text}");
    }
    // Another memory's derivatives are none of its business.
    capture(&node, &derived("a summary of the kept one", vec![kept.id])).await;
    node.shutdown().await;
}

/// B-8, D-21: a memory derived from one that is already erased is marked when
/// it is stored, as it would have been had it come first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_memory_derived_from_an_erased_one_is_stored_marked() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let erased = common::memory(&alice, "erased before it is summarized", 1_700_000_000);
    let kept = common::memory(&alice, "kept, and summarized too", 1_700_000_000);
    capture(&node, &erased).await;
    capture(&node, &kept).await;
    let authority = authority();
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, erased.id, &authority, now),
        )
        .await
        .expect("the erasure succeeds");
    for (text, parents, marked) in [
        ("a summary of both", vec![kept.id, erased.id], 1),
        ("a summary of the kept one", vec![kept.id], 0),
    ] {
        let late = common::derived_memory(
            &alice,
            text,
            1_700_000_100,
            MemoryKind::Observation,
            parents,
        );
        capture(&node, &late).await;
        assert_eq!(status_of(&node, &alice, late.id).await, Status::Active);
        let count = common::count(
            &node,
            "SELECT origin_erased AS count FROM memory WHERE id = ?1",
            vec![Value::from(late.id.to_string())],
        );
        assert_eq!(count.await, marked, "{text}");
    }
    node.shutdown().await;
}

/// D-25, D-26: the text a reviewer wrote on a contradiction goes with a memory
/// that stated one of its edges, also when the edge has another source since.
/// The resolution stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_reviewers_words_go_with_a_memory_that_states_the_edge() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Item {
        item_id: String,
        reason: Option<String>,
        resolution: Option<String>,
        decision_id: Option<String>,
    }
    let node = common::node().await;
    let store = node.handle();
    let scope = common::scope("alice");
    let now = UnixSeconds::new(1_700_100_000);
    let mut ids = Vec::new();
    for text in ["Dana lives in Oslo.", "Dana lives in Rome.", "Unrelated."] {
        let memory = common::memory(&scope, text, 1_700_000_000);
        ids.push(capture(&node, &memory).await);
    }
    let scope_id = Value::from(&ScopeId::of(&scope));
    let mut statements = Vec::new();
    // Each contradiction has an edge of its own and one that the last states.
    for (name, memory) in [("a", ids[0]), ("b", ids[1]), ("shared", ids[2])] {
        statements.push(Statement::with_params(
            "INSERT INTO edge_source (scope_id, edge_id, memory_id) VALUES (?1, ?2, ?3)",
            vec![scope_id.clone(), name.into(), memory.to_string().into()],
        ));
    }
    for (name, first, second) in [("a", "a", "shared"), ("b", "shared", "b")] {
        statements.push(Statement::with_params(
            "INSERT INTO contradiction (contradiction_id, scope_id, edge_a, edge_b, subject,
                predicate, detected) VALUES ('ctd-' || ?2, ?1, ?3, ?4, 'dana', 'lives_in', 1)",
            vec![scope_id.clone(), name.into(), first.into(), second.into()],
        ));
        statements.push(Statement::with_params(
            "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state,
                resolved_by, resolved_at, resolution, reason, decision_id)
             VALUES (?2, ?1, 'contradiction', 'ctd-' || ?2, 1, 'resolved', 'reviewer', 2,
                'keep_edge', 'because of ' || ?2, 'dec-' || ?2)",
            vec![scope_id.clone(), name.into()],
        ));
    }
    let mut txn = TxnBuilder::new();
    for item in ["a", "b"] {
        stage_review_sources(&mut txn, ScopeId::of(&scope).as_str(), item);
    }
    statements.extend(txn.into_statements());
    statements.push(Statement::with_params(
        "UPDATE edge_source SET memory_id = 'another' WHERE memory_id = ?1",
        vec![Value::from(ids[0].to_string())],
    ));
    store.txn(statements).await.unwrap();
    let items = async || -> Vec<Item> {
        let sql = "SELECT item_id, reason, resolution, decision_id FROM review_item
            WHERE scope_id = ?1 ORDER BY item_id";
        store
            .query_consistent(sql, vec![scope_id.clone()])
            .await
            .unwrap()
    };
    let item = |name: &str, reason: Option<&str>| Item {
        item_id: name.to_owned(),
        reason: reason.map(str::to_owned),
        resolution: Some("keep_edge".to_owned()),
        decision_id: Some(format!("dec-{name}")),
    };
    let listed = "SELECT COUNT(*) AS count FROM review_source WHERE scope_id = ?1";
    let count = || common::count(&node, listed, vec![scope_id.clone()]);
    assert_eq!(count().await, 4);
    for (memory, left, rows) in [(ids[0], Some("because of b"), 2), (ids[2], None, 0)] {
        Eraser::new()
            .erase(
                &store,
                &node.ledger,
                &Erasure::new(&scope, memory, &authority(), now),
            )
            .await
            .unwrap();
        assert_eq!(items().await, [item("a", None), item("b", left)]);
        assert_eq!(count().await, rows);
    }
    node.shutdown().await;
}

/// B-4, B-8: one text that corrects two memories names both, so the erasure of
/// either reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_a_correction_made_twice_names_both_that_it_corrects() {
    let node = common::node().await;
    let now = UnixSeconds::new(1_700_100_000);
    for (name, cascade) in [("alice", false), ("bob", true)] {
        let scope = common::scope(name);
        let mut wrong = Vec::new();
        let mut made = Vec::new();
        for text in ["shipped on tuesday", "shipped on thursday"] {
            let old = capture(&node, &common::memory(&scope, text, 1_700_000_000)).await;
            let correction = common::derived_memory(
                &scope,
                "shipped on wednesday",
                1_700_000_100,
                MemoryKind::Correction,
                vec![old],
            );
            let (admitted, work) = (common::admit(&correction), common::work(&correction));
            let mut txn = TxnBuilder::new();
            let captured = Lifecycle::new()
                .correct(&node.handle(), &mut txn, &admitted, old, &work)
                .await
                .unwrap();
            node.handle().txn(txn.into_statements()).await.unwrap();
            wrong.push(old);
            made.push(captured.id());
        }
        assert_eq!(made[0], made[1], "the second is a merge");
        let read = async || {
            let found = MemoryRepo::new().get(&node.handle(), &scope, made[0]).await;
            found.unwrap()
        };
        assert_eq!(read().await.unwrap().provenance.derived_from, wrong);
        let parents = ProvenanceRepo::parents(&node.handle(), &scope, made[0]).await;
        assert_eq!(parents.unwrap(), wrong);

        let authority = authority();
        let mut request = Erasure::new(&scope, wrong[1], &authority, now);
        if cascade {
            request = request.cascading();
        }
        let erased = Eraser::new()
            .erase(&node.handle(), &node.ledger, &request)
            .await
            .unwrap();
        if cascade {
            assert_eq!(erased.cascaded, [made[0]]);
        } else {
            assert_eq!(erased.marked, 1);
            assert_eq!(read().await.unwrap().status, Status::Active);
        }
    }
    node.shutdown().await;
}
