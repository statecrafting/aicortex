//! Work claims in the store (spec 035 B-2 to B-4, B-8, FR-001, FR-002, FR-006,
//! FR-007).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_store::claims_repo::{
    MAX_ACTIVE, MAX_ENDED, Renewal, Take, WorkClaim, WorkClaimRepo as Claims,
};
use aicortex_store::{Authority, Eraser, ScopeId};
use aicortex_types::{ActorId, Scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

const NOW: u64 = 1_800_000_000;
const KEY: &str = "repo/issue 7";

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(seconds)
}

fn agent(name: &str) -> ActorId {
    ActorId::new(name).unwrap()
}

async fn take(store: &StoreHandle, scope: &Scope, who: &str, when: u64) -> Take {
    Claims::take(store, scope, KEY, &agent(who), 60, at(when))
        .await
        .unwrap()
}

fn taken(take: Take) -> WorkClaim {
    let Take::Taken(claim) = take else {
        panic!("the claim is taken: {take:?}");
    };
    claim
}

/// A write that the claim guards: it adds one row, or nothing at all.
async fn write(
    store: &StoreHandle,
    scope: &Scope,
    claim: &WorkClaim,
    when: u64,
) -> Result<(), Error> {
    let mut txn = TxnBuilder::new();
    let held = (&claim.holder, claim.token);
    Claims::stage_guard(&mut txn, scope, &claim.key, held, at(when)).unwrap();
    txn.push(Statement::with_params(
        "INSERT INTO scope_counter (scope_id, kind, status, count) VALUES (?1, 'fact', 'active', 1)
         ON CONFLICT (scope_id, kind, status) DO UPDATE SET count = count + 1",
        vec![Value::from(&ScopeId::of(scope))],
    ));
    store.txn(txn.into_statements()).await.map(drop)
}

#[derive(Deserialize)]
struct Count {
    count: i64,
}

async fn count(store: &StoreHandle, scope: &Scope, sql: &'static str) -> i64 {
    let rows: Vec<Count> = store
        .query_consistent(sql, vec![Value::from(&ScopeId::of(scope))])
        .await
        .unwrap();
    rows.first().map_or(0, |row| row.count)
}

const WRITTEN: &str = "SELECT count FROM scope_counter WHERE scope_id = ?1";
const KEPT: &str = "SELECT COUNT(*) AS count FROM work_claim WHERE scope_id = ?1";

/// FR-001, FR-006, FR-007, B-4: one of two agents gets the claim, and the other
/// learns who has it and until when. That refusal and a renewal leave the token;
/// each takeover raises it by one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_one_agent_holds_a_key_and_its_token_changes_only_with_the_holder() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let (one, two) = tokio::join!(
        take(&store, &alice, "one", NOW),
        take(&store, &alice, "two", NOW)
    );
    let (first, refused) = match (one, two) {
        (Take::Taken(first), Take::Held(refused)) | (Take::Held(refused), Take::Taken(first)) => {
            (first, refused)
        }
        other => panic!("exactly one has it: {other:?}"),
    };
    assert_eq!(refused, first);
    assert_eq!(first.expires, at(NOW + 60));
    // The same agent, in another process, gets no second one.
    let again = take(&store, &alice, first.holder.as_str(), NOW + 1).await;
    assert_eq!(again, Take::Held(first.clone()));
    write(&store, &alice, &first, NOW + 2).await.unwrap();
    // Another scope's key of the same name is another claim.
    taken(take(&store, &bob, "three", NOW + 2).await);

    let held = (&first.holder, first.token);
    let renewal = |when| Claims::renew(&store, &alice, KEY, held, 60, at(when));
    assert_eq!(renewal(NOW + 4).await.unwrap(), Renewal::TooSoon);
    let Renewal::Renewed(longer) = renewal(NOW + 30).await.unwrap() else {
        panic!("it is renewed");
    };
    assert_eq!((longer.token, longer.expires), (first.token, at(NOW + 90)));
    assert_eq!(longer.renewed, at(NOW + 30));
    let shown = Claims::active(&store, &alice, at(NOW + 60)).await.unwrap();
    assert_eq!(shown, [longer]);

    // It ends, passes on, is given back, and passes on again.
    assert!(
        Claims::active(&store, &alice, at(NOW + 90))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(renewal(NOW + 90).await.unwrap(), Renewal::Lost);
    let second = taken(take(&store, &alice, "four", NOW + 90).await);
    assert_eq!(second.token, first.token + 1);
    let held = (&second.holder, second.token);
    let wrong = (&first.holder, second.token);
    let release = |held, when| Claims::release(&store, &alice, KEY, held, at(when));
    assert!(!release(wrong, NOW + 95).await.unwrap());
    assert!(release(held, NOW + 95).await.unwrap());
    assert!(!release(held, NOW + 95).await.unwrap());
    let third = taken(take(&store, &alice, "four", NOW + 95).await);
    assert_eq!(third.token, second.token + 1);
    node.shutdown().await;
}

/// D-7: no key changes hands twice in one second. Who asks for one that was
/// taken and given back in this second is told to ask again, and gets it in the
/// next.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d7_a_key_changes_hands_once_in_a_second() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let first = taken(take(&store, &alice, "one", NOW).await);
    let held = (&first.holder, first.token);
    let released = Claims::release(&store, &alice, KEY, held, at(NOW)).await;
    assert!(released.unwrap());
    for who in ["one", "two"] {
        let again = Claims::take(&store, &alice, KEY, &agent(who), 60, at(NOW)).await;
        assert!(matches!(again, Err(Error::Conflict(_))), "{who}: {again:?}");
    }
    let running = Claims::active(&store, &alice, at(NOW)).await.unwrap();
    assert_eq!(running, []);
    let next = taken(take(&store, &alice, "two", NOW + 1).await);
    assert_eq!(next.token, first.token + 1);
    node.shutdown().await;
}

/// FR-002, B-3: a write under a claim that ended, or passed on, changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_a_write_under_a_claim_that_is_gone_is_refused_whole() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let first = taken(take(&store, &alice, "one", NOW).await);
    write(&store, &alice, &first, NOW + 59).await.unwrap();
    let ended = write(&store, &alice, &first, NOW + 60).await;
    assert!(matches!(ended, Err(Error::Conflict(_))), "{ended:?}");

    // The same agent takes it over, so only the token tells the two apart.
    let second = taken(take(&store, &alice, "one", NOW + 61).await);
    assert!(write(&store, &alice, &first, NOW + 62).await.is_err());
    let borrowed = WorkClaim {
        holder: agent("two"),
        ..second.clone()
    };
    assert!(write(&store, &alice, &borrowed, NOW + 62).await.is_err());
    let elsewhere = common::scope("bob");
    assert!(write(&store, &elsewhere, &second, NOW + 62).await.is_err());
    write(&store, &alice, &second, NOW + 62).await.unwrap();
    assert_eq!(count(&store, &alice, WRITTEN).await, 2);
    assert_eq!(count(&store, &elsewhere, WRITTEN).await, 0);
    assert_eq!(count(&store, &alice, KEPT).await, 1);
    node.shutdown().await;
}

/// B-8: a scope runs so many claims at once and no more, and keeps so many that
/// ended. A key whose row was dropped starts above the token it had.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_scope_has_a_bounded_number_of_claims() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let first = taken(take(&store, &alice, "one", NOW).await);
    let row = |key: String, expires: u64| {
        Statement::with_params(
            "INSERT INTO work_claim (scope_id, claim_key, holder, token, expires, renewed)
             VALUES (?1, ?2, 'two', 1, ?3, 1)",
            vec![
                Value::from(&ScopeId::of(&alice)),
                Value::from(key),
                Value::Integer(i64::try_from(expires).unwrap()),
            ],
        )
    };
    let running = (1..MAX_ACTIVE).map(|n| row(format!("running {n}"), NOW + 100));
    store.txn(running.collect()).await.unwrap();
    let one = agent("one");
    let ask = |key, when| Claims::take(&store, &alice, key, &one, 60, at(when));
    assert_eq!(ask("one more", NOW + 1).await.unwrap(), Take::Full);
    let shown = Claims::active(&store, &alice, at(NOW + 1)).await.unwrap();
    assert_eq!(shown.len(), usize::try_from(MAX_ACTIVE).unwrap());

    let ended = (0..MAX_ENDED).map(|n| row(format!("ended {n}"), NOW + 70));
    store.txn(ended.collect()).await.unwrap();
    taken(ask("one more", NOW + 80).await.unwrap());
    // Ninety-nine and one that run, and a thousand that ended.
    assert_eq!(count(&store, &alice, KEPT).await, 1_100);
    let next = taken(take(&store, &alice, "one", NOW + 110).await);
    assert!(next.token > first.token + 1);
    node.shutdown().await;
}

/// B-2: what is no key or no duration is refused before anything is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_a_key_and_a_duration_have_bounds() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let one = agent("one");
    let long = "k".repeat(201);
    for (key, secs) in [
        ("", 60),
        (" key", 60),
        ("a\nb", 60),
        (long.as_str(), 60),
        (KEY, 9),
        (KEY, 3_601),
    ] {
        let refused = Claims::take(&store, &alice, key, &one, secs, at(NOW)).await;
        assert!(
            matches!(refused, Err(Error::Validation(_))),
            "{key:?} {secs}"
        );
    }
    assert_eq!(count(&store, &alice, KEPT).await, 0);
    node.shutdown().await;
}

/// 014 B-9: erasing a scope takes its claims, and a token from before does not
/// hold a claim made after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_erasing_a_scope_removes_its_claims() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let before = taken(take(&store, &alice, "one", NOW).await);
    taken(take(&store, &bob, "one", NOW).await);
    let authority = Authority::of(common::sub("alice"));
    Eraser::new()
        .erase_scope(&store, &node.ledger, &alice, &authority, 100, at(NOW + 1))
        .await
        .unwrap();
    assert_eq!(count(&store, &alice, KEPT).await, 0);
    assert_eq!(count(&store, &bob, KEPT).await, 1);
    let after = taken(take(&store, &alice, "one", NOW + 2).await);
    assert!(after.token > before.token);
    assert!(write(&store, &alice, &before, NOW + 3).await.is_err());
    node.shutdown().await;
}
