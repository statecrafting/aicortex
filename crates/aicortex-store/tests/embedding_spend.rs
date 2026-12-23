//! What FR-002 to FR-004, FR-006 to FR-008 of spec 049 need from storage:
//! authorizations, atomic admission, settlement, and spend that survives a
//! restart. No worker and no provider is involved here.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use aicortex_store::{
    Admission, Authorized, BatchDebit, EmbeddingSpendRepo, MAX_SPEND_MICROS, Overrun, Settlement,
    SpendGrant, SpendStatus,
};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};

const SCOPE: &str = "scope-a";

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(1_700_000_000 + seconds)
}

fn grant(cap: u64) -> SpendGrant {
    SpendGrant {
        scope_id: SCOPE.to_owned(),
        revision: 2,
        cap_micros: cap,
        currency: "USD".to_owned(),
    }
}

fn debit(batch: &str, ceiling: u64) -> BatchDebit {
    BatchDebit {
        scope_id: SCOPE.to_owned(),
        revision: 2,
        batch_id: batch.to_owned(),
        ceiling_micros: ceiling,
        currency: "USD".to_owned(),
    }
}

async fn authorize(store: &StoreHandle, cap: u64) -> Authorized {
    EmbeddingSpendRepo::new()
        .authorize(store, &grant(cap), TxnBuilder::new(), at(1))
        .await
        .expect("the authorization is answered")
}

async fn admit(store: &StoreHandle, batch: &str, ceiling: u64) -> Admission {
    EmbeddingSpendRepo::new()
        .admit(store, &debit(batch, ceiling), at(2))
        .await
        .expect("the admission is answered")
}

async fn settle(store: &StoreHandle, batch: &str, reported: Option<u64>) -> Settlement {
    EmbeddingSpendRepo::new()
        .settle(store, SCOPE, 2, batch, reported, at(3))
        .await
        .expect("the settlement is answered")
}

async fn status(store: &StoreHandle) -> SpendStatus {
    EmbeddingSpendRepo::new()
        .status(store, SCOPE, 2)
        .await
        .expect("the status reads")
        .expect("there is an authorization")
}

/// Stands in for the Decision a caller stages beside an authorization.
fn beside(mark: &str) -> TxnBuilder {
    let mut txn = TxnBuilder::new();
    txn.push(Statement::with_params(
        "INSERT INTO curation_budget (scope_id, unit_limit, period_secs) VALUES (?1, 1, 1)",
        vec![Value::from(mark)],
    ));
    txn
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_a_cap_that_is_zero_unbounded_or_unpriced_is_refused() {
    let node = common::node().await;
    let store = node.handle();
    let repo = EmbeddingSpendRepo::new();

    let mut unpriced = grant(100);
    unpriced.currency = String::new();
    for refused in [
        grant(0),
        grant(MAX_SPEND_MICROS + 1),
        grant(u64::MAX),
        unpriced,
    ] {
        let error = repo
            .authorize(&store, &refused, TxnBuilder::new(), at(1))
            .await
            .expect_err("the cap is refused");
        assert!(matches!(error, Error::Validation(_)), "{error}");
    }
    assert_eq!(repo.statuses(&store, SCOPE).await.unwrap(), vec![]);
    assert_eq!(admit(&store, "b1", 1).await, Admission::NotAuthorized);

    // One revision's cap covers no other revision and no other scope.
    authorize(&store, 100).await;
    for (scope, revision) in [(SCOPE, 3), ("scope-b", 2)] {
        let mut other = debit("b1", 1);
        other.scope_id = scope.to_owned();
        other.revision = revision;
        let admission = repo.admit(&store, &other, at(2)).await.unwrap();
        assert_eq!(admission, Admission::NotAuthorized);
    }

    // A ceiling in another currency is not compared with the cap.
    let mut euros = debit("b1", 1);
    euros.currency = "EUR".to_owned();
    let admission = repo.admit(&store, &euros, at(2)).await.unwrap();
    assert!(
        matches!(&admission, Admission::CurrencyMismatch(status) if !status.paused),
        "{admission:?}"
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr006_a_refused_raise_writes_nothing_and_nothing_staged_beside_it() {
    let node = common::node().await;
    let store = node.handle();
    let repo = EmbeddingSpendRepo::new();
    let marks = "SELECT COUNT(*) AS count FROM curation_budget WHERE scope_id = ?1";
    let marked = async |mark: &str| common::count(&node, marks, vec![Value::from(mark)]).await;

    let first = repo
        .authorize(&store, &grant(100), beside("first"), at(1))
        .await
        .unwrap();
    assert!(matches!(first, Authorized::Recorded(_)), "{first:?}");
    assert_eq!(marked("first").await, 1);
    assert_eq!(admit(&store, "b1", 40).await, Admission::Admitted);

    let mut euros = grant(500);
    euros.currency = "EUR".to_owned();
    for (mark, refused) in [("equal", grant(100)), ("lower", grant(99)), ("eur", euros)] {
        let answer = repo
            .authorize(&store, &refused, beside(mark), at(2))
            .await
            .unwrap();
        let Authorized::Refused(recorded) = answer else {
            panic!("{mark} was recorded");
        };
        assert_eq!(recorded.authorized_micros, 100);
        assert_eq!(recorded.spent_micros, 40);
        assert_eq!(marked(mark).await, 0, "{mark}");
    }

    // A failure of the caller's own statement is its error, and takes the
    // raise down with it.
    repo.authorize(&store, &grant(200), beside("first"), at(3))
        .await
        .expect_err("the duplicate mark fails");
    assert_eq!(status(&store).await.authorized_micros, 100);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_fr004_the_cap_pauses_a_pass_and_a_raise_resumes_it_after_a_restart() {
    let node = common::node().await;
    let store = node.handle();
    authorize(&store, 250).await;

    // The cap covers two of three batches.
    for batch in ["b1", "b2"] {
        assert_eq!(admit(&store, batch, 100).await, Admission::Admitted);
        settle(&store, batch, None).await;
    }
    let refused = admit(&store, "b3", 100).await;
    let paused = SpendStatus {
        revision: 2,
        currency: "USD".to_owned(),
        authorized_micros: 250,
        spent_micros: 200,
        remaining_micros: 50,
        overrun_micros: 0,
        paused: true,
    };
    assert_eq!(refused, Admission::CapReached(paused.clone()));
    // A paused pass admits no batch, not even one that would fit.
    assert_eq!(
        admit(&store, "b3", 10).await,
        Admission::CapReached(paused.clone())
    );

    drop(store);
    let node = node.reopen().await;
    let store = node.handle();
    assert_eq!(status(&store).await, paused);

    // The raise is a new total: what was spent stays spent.
    let raised = authorize(&store, 300).await;
    assert_eq!(
        raised,
        Authorized::Recorded(SpendStatus {
            authorized_micros: 300,
            remaining_micros: 100,
            paused: false,
            ..paused
        })
    );
    assert_eq!(admit(&store, "b3", 100).await, Admission::Admitted);
    assert_eq!(status(&store).await.spent_micros, 300);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_settlement_keeps_the_ceiling_or_takes_the_report_once() {
    let node = common::node().await;
    let store = node.handle();
    authorize(&store, 100).await;

    assert_eq!(admit(&store, "b1", 60).await, Admission::Admitted);
    // In flight, the whole ceiling is spent.
    assert_eq!(status(&store).await.spent_micros, 60);
    let Settlement::Settled {
        status: after,
        overrun,
    } = settle(&store, "b1", Some(15)).await
    else {
        panic!("b1 settles");
    };
    assert_eq!(
        (after.spent_micros, after.paused, overrun),
        (15, false, None)
    );
    assert_eq!(
        settle(&store, "b1", Some(90)).await,
        Settlement::AlreadySettled
    );
    assert_eq!(status(&store).await.spent_micros, 15);
    assert_eq!(settle(&store, "never", Some(1)).await, Settlement::Unknown);

    // A dispatch is debited once: the same id admits nothing again, whether
    // or not another debit would still fit.
    for ceiling in [1, 100] {
        let error = EmbeddingSpendRepo::new()
            .admit(&store, &debit("b1", ceiling), at(4))
            .await
            .expect_err("b1 was debited");
        assert!(matches!(error, Error::Conflict(_)), "{error}");
        assert!(!status(&store).await.paused);
    }

    // No report: the ceiling stays, and a settled total at the cap pauses.
    assert_eq!(admit(&store, "b2", 85).await, Admission::Admitted);
    assert!(!status(&store).await.paused);
    let Settlement::Settled { status: after, .. } = settle(&store, "b2", None).await else {
        panic!("b2 settles");
    };
    assert_eq!((after.spent_micros, after.paused), (100, true));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_an_overrun_is_settled_at_the_report_and_stops_admission() {
    let node = common::node().await;
    let store = node.handle();
    authorize(&store, 100).await;
    assert_eq!(admit(&store, "m1/1", 60).await, Admission::Admitted);

    let Settlement::Settled {
        status: after,
        overrun,
    } = settle(&store, "m1/1", Some(130)).await
    else {
        panic!("the batch settles");
    };
    let anomaly = Overrun {
        batch_id: "m1/1".to_owned(),
        ceiling_micros: 60,
        reported_micros: 130,
    };
    assert_eq!(overrun, Some(anomaly.clone()));
    assert_eq!(after.spent_micros, 130);
    assert_eq!(after.remaining_micros, 0);
    assert_eq!(after.overrun_micros, 70);
    assert!(after.paused);
    assert_eq!(admit(&store, "m2/1", 0).await, Admission::CapReached(after));
    let recorded = EmbeddingSpendRepo::new()
        .overruns(&store, SCOPE, 2, 10)
        .await
        .unwrap();
    assert_eq!(recorded, vec![anomaly]);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr008_concurrent_admissions_past_the_cap_admit_exactly_one() {
    let node = common::node().await;
    let store = node.handle();
    authorize(&store, 100).await;

    let racers: Vec<_> = (0..8)
        .map(|racer| {
            let store = store.clone();
            tokio::spawn(async move { admit(&store, &format!("b{racer}"), 100).await })
        })
        .collect();
    let mut admitted = 0;
    for racer in racers {
        match racer.await.expect("the admission runs") {
            Admission::Admitted => admitted += 1,
            Admission::CapReached(status) => assert_eq!(status.spent_micros, 100),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(admitted, 1);
    assert_eq!(status(&store).await.spent_micros, 100);
    let debits = common::count(
        &node,
        "SELECT COUNT(*) AS count FROM embedding_spend WHERE scope_id = ?1 AND batch_id <> ''",
        vec![Value::from(SCOPE)],
    )
    .await;
    assert_eq!(debits, 1);
    node.shutdown().await;
}
