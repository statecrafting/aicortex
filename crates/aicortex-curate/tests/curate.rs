//! Curation (spec 034). The workers' own tests land with the workers; this
//! part proves the review queue reads the items curation raises.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use aicortex_curate::{Resolution, ReviewFilter, ReviewKind, ReviewQueue, Reviewer};
use aicortex_store::ScopeId;
use aicortex_types::{Status, TrustClass};
use common::{add_memory, node, person, scope};
use rahi_store::{Statement, Value};
use rahi_types::{Error, UnixSeconds};

const NOW: u64 = 1_800_000_000;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_review_queue_reads_the_kinds_curation_raises() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let (active, assertion) = (Status::Active, TrustClass::Assertion);
    let memory = add_memory(&store, &alice, "an old note", active, assertion, NOW).await;
    let raised = [
        (ReviewKind::NearDuplicate, "group-1".to_owned(), vec![]),
        (ReviewKind::StaleMemory, memory.to_string(), vec![memory]),
        (ReviewKind::HeldRun, "cur-1".to_owned(), vec![]),
    ];
    for (kind, subject, _) in &raised {
        let statement = Statement::with_params(
            "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
             VALUES ('rvw-' || ?2, ?1, ?2, ?3, 1, 'open')",
            vec![
                Value::from(&ScopeId::of(&alice)),
                Value::from(kind.label()),
                Value::from(subject.as_str()),
            ],
        );
        store.txn(vec![statement]).await.unwrap();
    }

    let queue = ReviewQueue::new();
    let now = UnixSeconds::new(NOW);
    // Reconciliation owns only the kinds it fills, so it withdraws none.
    assert_eq!(
        queue.collect(&store, &alice, now).await.unwrap().withdrawn,
        0
    );
    let all = ReviewFilter::default();
    let page = queue.list(&store, &alice, all, None, None).await.unwrap();
    assert_eq!(page.items.len(), raised.len());
    for (kind, subject, memories) in raised {
        assert_eq!(kind.label().parse::<ReviewKind>().unwrap(), kind);
        let item = page.items.iter().find(|item| item.kind == kind).unwrap();
        assert_eq!(item.subject, subject);
        assert_eq!(
            queue.evidence(&store, &alice, item).await.unwrap(),
            memories
        );
        let open = queue.open_count(&store, &alice, Some(kind)).await.unwrap();
        assert_eq!(open, 1);
        // No resolution of 023 answers one of these.
        let refused = Reviewer::new(&store, &node.ledger)
            .resolve(
                &alice,
                &item.id,
                &person("alice"),
                &Resolution::Acknowledge,
                now,
            )
            .await;
        assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    }
    node.shutdown().await;
}
