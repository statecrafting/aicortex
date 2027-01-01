//! A consumer that reads, crashes and catches up (spec 045 B-4, D-27 to D-29).

use aicortex_store::coordination_read::MAX_CONSUMERS;
use aicortex_store::{
    Changes, CoordinationReader, CoordinationWakeups, Fetched, Position, Presence, Read,
    RequestView, Snapshot,
};
use aicortex_types::{DeliveryState, RequestRef};

use super::*;

const SITE: &str = "github.com/statecrafting/site";
const LATER: UnixSeconds = UnixSeconds::new(NOW.get() + 600);

fn found<T: std::fmt::Debug>(read: Read<T>) -> T {
    match read {
        Read::Found(found) => found,
        other => panic!("not found: {other:?}"),
    }
}

async fn snapshot(store: &StoreHandle, scope: &Scope, by: &Sender) -> Read<Snapshot> {
    CoordinationReader::snapshot(store, scope, by, "main")
        .await
        .unwrap()
}

async fn changes(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    after: Option<&Position>,
) -> Read<Changes> {
    CoordinationReader::changes(store, scope, by, "main", after, 100)
        .await
        .unwrap()
}

async fn fetch(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    (id, revision): (&str, u32),
    now: UnixSeconds,
) -> Read<Fetched> {
    let request = RequestRef {
        id: RequestId::new(id).unwrap(),
        revision: revision.try_into().unwrap(),
    };
    CoordinationReader::fetch(store, scope, by, &request, now)
        .await
        .unwrap()
}

async fn confirm(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    position: &Position,
) -> Read<Position> {
    CoordinationReader::confirm(store, scope, by, "main", position)
        .await
        .unwrap()
}

fn seqs(changes: &Changes) -> Vec<u64> {
    changes.changes.iter().map(|change| change.seq).collect()
}

fn ids(requests: &[RequestView]) -> Vec<&str> {
    requests.iter().map(|one| one.request.id.as_str()).collect()
}

/// `content`, for another repository.
fn for_site(content: &RequestContent) -> RequestContent {
    let mut content = serde_json::to_value(content).unwrap();
    *content.pointer_mut("/recipients/0/repository").unwrap() = json!(SITE);
    serde_json::from_value(content).unwrap()
}

fn as_recipient(subject: &str, repository: &str) -> GrantKey {
    GrantKey {
        subject: Sub::new(subject),
        client: None,
        role: CoordinationRole::Recipient,
        repository: Some(repository.to_owned()),
    }
}

fn scope_owner(scope: &Scope) -> Sender {
    Sender {
        subject: scope.owner.clone(),
        client: None,
        presence: Presence::Person,
    }
}

async fn granted(store: &StoreHandle, scope: &Scope, key: &GrantKey) {
    let by = scope_owner(scope);
    let done = CoordinationGrants::grant(store, scope, &by, key, false, NOW).await;
    assert_eq!(done.unwrap(), GrantChange::Changed);
}

fn cancel(scope: &Scope, request: &str) -> Sent {
    let what = ("request-cancelled", request, Some(1));
    let id = format!("cancel-{request}");
    Sent::new(scope, ("asker", &id), what, Asked::Act(Action::Cancel))
}

/// B-8: requests are in the order they were written, also those of one second, and a
/// revision counts from when it was written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_of_one_second_are_in_the_order_they_were_written() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    for id in ["q", "p", "r"] {
        let create = Sent::create(&scope, id, content(&[], "a fix"));
        recorded(&store, &scope, "asker", &create).await;
    }
    let seen = found(snapshot(&store, &scope, &sender("asker")).await);
    assert!(seen.requests.iter().all(|one| one.created == NOW));
    assert_eq!(ids(&seen.requests), ["q", "p", "r"]);

    let revise = Action::Revise(Box::new(content(&[], "another fix")));
    let revise = Sent::step(&scope, "asker", "request-revised", 1, revise);
    recorded(&store, &scope, "asker", &revise).await;
    let seen = found(snapshot(&store, &scope, &sender("asker")).await);
    assert!(seen.requests.iter().all(|one| one.created == NOW));
    assert_eq!(ids(&seen.requests), ["p", "r", "q"]);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c04_c28_what_was_not_applied_is_served_again() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let (a, asker) = (sender("a"), sender("asker"));

    // Without a position and without having confirmed one, nothing is "caught up".
    let reset = changes(&store, &scope, &a, None).await;
    assert_eq!(reset, Read::Reset { watermark: 0 });
    let start = found(snapshot(&store, &scope, &a).await);
    assert_eq!(start.requests, []);
    let start = start.position;
    assert_eq!(start.to_string().parse::<Position>().unwrap(), start);

    let create = Sent::create(&scope, "q", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let page = found(changes(&store, &scope, &a, Some(&start)).await);
    assert_eq!((seqs(&page), page.more), (vec![1], false));

    // Listed is not delivered. Nobody else delivers it either, and it is in the way.
    let by_owner = found(fetch(&store, &scope, &asker, ("q", 1), NOW).await);
    assert_eq!(
        by_owner.view.deliveries.first().unwrap().state,
        DeliveryState::Pending
    );
    let q = by_owner.view.request.clone();
    let refused = confirm(&store, &scope, &a, &page.next).await;
    assert_eq!(refused, Read::Refused(Denial::NotFetched(q)));

    // Fetched, and the answer is lost: the row says delivered and nothing was
    // applied. The next poll serves the same, and so does the next fetch.
    let first = found(fetch(&store, &scope, &a, ("q", 1), NOW).await);
    assert_eq!(first.content, content(&[], "a fix"));
    let again = found(changes(&store, &scope, &a, Some(&start)).await);
    assert_eq!(again, page);
    let again = found(fetch(&store, &scope, &a, ("q", 1), LATER).await);
    assert_eq!(again, first);

    // Whoever asked sees that it arrived, since when, and that no more came.
    let seen = found(snapshot(&store, &scope, &asker).await);
    let delivery = seen.requests.first().unwrap().deliveries.first().unwrap();
    assert_eq!(delivery.state, DeliveryState::Delivered);
    assert_eq!(delivery.changed, NOW);

    let done = found(confirm(&store, &scope, &a, &page.next).await);
    assert_eq!(done, page.next);
    let nothing = found(changes(&store, &scope, &a, None).await);
    assert_eq!((seqs(&nothing), &nothing.next), (vec![], &page.next));

    // A step, then a restart from before what was confirmed.
    let acknowledge = Action::Acknowledge { recipient: 0 };
    let acknowledge = Sent::step(&scope, "a", "delivery-acknowledged", 1, acknowledge);
    recorded(&store, &scope, "a", &acknowledge).await;
    let ahead: Position = done.to_string().replacen(".1.", ".2.", 1).parse().unwrap();
    let refused = confirm(&store, &scope, &a, &ahead).await;
    assert_eq!(refused, Read::Refused(Denial::NotServed));
    let again = found(changes(&store, &scope, &a, Some(&start)).await);
    assert_eq!(seqs(&again), [1, 2]);
    assert_eq!(again.changes.first(), page.changes.first());
    // To confirm less than before takes nothing back.
    let back = found(confirm(&store, &scope, &a, &start).await);
    assert_eq!(back, page.next);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recipient_sees_what_is_for_its_repositories() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let (a, s) = (sender("a"), sender("s"));
    granted(&store, &scope, &as_recipient("s", SITE)).await;
    let start = found(snapshot(&store, &scope, &a).await).position;
    let fix = content(&[], "a fix");
    let create = Sent::create(&scope, "q", fix.clone());
    recorded(&store, &scope, "asker", &create).await;
    let create = Sent::create(&scope, "p", for_site(&fix));
    recorded(&store, &scope, "asker", &create).await;

    let page = found(changes(&store, &scope, &a, Some(&start)).await);
    assert_eq!((seqs(&page), page.next.to_string()), {
        // The place moves on past what it may not see.
        (vec![2], start.to_string().replacen(".1.", ".3.", 1))
    });
    let seen = found(snapshot(&store, &scope, &a).await);
    assert_eq!(ids(&seen.requests), ["q"]);
    let unknown = Read::Refused(Denial::UnknownRequest);
    assert_eq!(fetch(&store, &scope, &a, ("p", 1), NOW).await, unknown);
    assert_eq!(fetch(&store, &scope, &a, ("none", 1), NOW).await, unknown);

    // Whoever asks or resolves sees all, and so does the owner of the scope.
    let owner = scope_owner(&scope);
    for by in [&sender("asker"), &sender("r"), &owner] {
        let seen = found(snapshot(&store, &scope, by).await);
        assert_eq!(ids(&seen.requests), ["q", "p"], "{by:?}");
        found(fetch(&store, &scope, by, ("p", 1), NOW).await);
    }
    // But only as a person. Nobody else is told more than that.
    let program = Sender {
        presence: Presence::Program,
        ..owner.clone()
    };
    let signed_in = Sender {
        presence: Presence::SignedIn,
        ..owner
    };
    for by in [&program, &signed_in, &sender("nobody")] {
        let none = snapshot(&store, &scope, by).await;
        assert_eq!(none, Read::Refused(Denial::NoGrant));
        let none = changes(&store, &scope, by, Some(&start)).await;
        assert_eq!(none, Read::Refused(Denial::NoGrant));
        let none = fetch(&store, &scope, by, ("q", 1), NOW).await;
        assert_eq!(none, Read::Refused(Denial::NoGrant));
        let none = confirm(&store, &scope, by, &start).await;
        assert_eq!(none, Read::Refused(Denial::NoGrant));
    }

    // A revision for somebody else: `a` learns that its own is replaced, and not
    // what the new one asks for or of whom.
    let revise = Action::Revise(Box::new(for_site(&fix)));
    let revise = Sent::step(&scope, "asker", "request-revised", 1, revise);
    recorded(&store, &scope, "asker", &revise).await;
    let page = found(changes(&store, &scope, &a, Some(&page.next)).await);
    assert_eq!(seqs(&page), [4]);
    let seen = found(snapshot(&store, &scope, &a).await);
    let q = seen.requests.first().unwrap();
    assert_eq!((q.request.revision.get(), q.deliveries.len()), (2, 0));
    assert_eq!(fetch(&store, &scope, &a, ("q", 2), NOW).await, unknown);
    let old = found(fetch(&store, &scope, &a, ("q", 1), NOW).await);
    assert_eq!(old.view.work, WorkState::Superseded);
    // A closed revision is delivered to nobody, and is in nobody's way.
    let delivery = old.view.deliveries.first().unwrap();
    assert_eq!(delivery.state, DeliveryState::Pending);
    found(confirm(&store, &scope, &a, &page.next).await);
    let new = found(fetch(&store, &scope, &s, ("q", 2), NOW).await);
    let delivery = new.view.deliveries.first().unwrap();
    assert_eq!(delivery.state, DeliveryState::Delivered);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c13_a_position_serves_its_reader_in_its_scope() {
    let node = common::node().await;
    let (store, x, y) = (node.handle(), scope("almanac"), scope("bestiary"));
    let a = sender("a");
    for scope in [&x, &y] {
        granted(&store, scope, &as_recipient("a", RAHI)).await;
    }
    let of_x = found(snapshot(&store, &x, &a).await).position;
    let of_y = found(snapshot(&store, &y, &a).await).position;
    let reset = Read::Reset { watermark: 0 };
    assert_eq!(changes(&store, &y, &a, Some(&of_x)).await, reset);
    let reset = Read::Reset { watermark: 0 };
    assert_eq!(confirm(&store, &y, &a, &of_x).await, reset);

    // Another grant shows requests from before the position, so it does not serve.
    granted(&store, &y, &as_recipient("a", SITE)).await;
    let reset = Read::Reset { watermark: 0 };
    assert_eq!(changes(&store, &y, &a, Some(&of_y)).await, reset);
    let reset = Read::Reset { watermark: 0 };
    assert_eq!(changes(&store, &y, &a, None).await, reset);
    let now = found(snapshot(&store, &y, &a).await).position;
    found(changes(&store, &y, &a, Some(&now)).await);

    // Taken away, it is refused and says nothing of the scope.
    for repository in [RAHI, SITE] {
        let key = as_recipient("a", repository);
        let by = scope_owner(&y);
        let done = CoordinationGrants::revoke(&store, &y, &by, &key, NOW).await;
        assert_eq!(done.unwrap(), GrantChange::Changed);
    }
    let none = changes(&store, &y, &a, Some(&now)).await;
    assert_eq!(none, Read::Refused(Denial::NoGrant));

    // An erasure takes the cursors, and what comes after it is another history.
    assert_eq!(count(&store, "coordination_cursor").await, 2);
    let authority = Authority::of(x.owner.clone());
    Eraser::new()
        .erase_scope(&store, &node.ledger, &x, &authority, 100, NOW)
        .await
        .unwrap();
    assert_eq!(count(&store, "coordination_cursor").await, 1);
    granted(&store, &x, &as_recipient("a", RAHI)).await;
    let reset = Read::Reset { watermark: 0 };
    assert_eq!(changes(&store, &x, &a, Some(&of_x)).await, reset);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c04_a_pruned_position_is_reset_and_open_requests_stay() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let a = sender("a");
    let start = found(snapshot(&store, &scope, &a).await).position;
    for request in ["p", "q"] {
        let create = Sent::create(&scope, request, content(&[], "a fix"));
        recorded(&store, &scope, "asker", &create).await;
        found(fetch(&store, &scope, &a, (request, 1), NOW).await);
    }
    recorded(&store, &scope, "asker", &cancel(&scope, "q")).await;
    // Served and not confirmed when the events go.
    let page = found(
        CoordinationReader::changes(&store, &scope, &a, "main", Some(&start), 2)
            .await
            .unwrap(),
    );
    assert_eq!((seqs(&page), page.more), (vec![1, 2], true));

    // Closed at that time is not closed before it.
    let prune = CoordinationReader::prune(&store, &scope, NOW).await;
    assert_eq!(prune.unwrap(), 0);
    found(changes(&store, &scope, &a, Some(&start)).await);
    let objects = count(&store, "coordination_object").await;
    let prune = CoordinationReader::prune(&store, &scope, LATER).await;
    assert_eq!(prune.unwrap(), 2);
    let prune = CoordinationReader::prune(&store, &scope, LATER).await;
    assert_eq!(prune.unwrap(), 0);
    assert_eq!(count(&store, "coordination_event").await, 1);
    // The bytes of the two events are gone. What both requests ask for is not.
    let left = count(&store, "coordination_object").await;
    assert_eq!((objects - left, left), (2, 3));

    let reset = Read::Reset { watermark: 3 };
    assert_eq!(changes(&store, &scope, &a, Some(&start)).await, reset);
    let reset = Read::Reset { watermark: 3 };
    assert_eq!(changes(&store, &scope, &a, None).await, reset);
    let reset = Read::Reset { watermark: 3 };
    assert_eq!(confirm(&store, &scope, &a, &page.next).await, reset);
    let seen = found(snapshot(&store, &scope, &a).await);
    assert_eq!(ids(&seen.requests), ["p"]);
    found(confirm(&store, &scope, &a, &seen.position).await);

    // It goes on from there, and a request that was there is not made again.
    let create = Sent::create(&scope, "q", content(&[], "a fix"));
    let denial = refused(&store, &scope, &sender("asker"), &create).await;
    assert_eq!(denial, Denial::RequestExists);
    recorded(&store, &scope, "asker", &cancel(&scope, "p")).await;
    let page = found(changes(&store, &scope, &a, None).await);
    assert_eq!(seqs(&page), [4]);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pages_and_consumers_are_bounded() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let r = sender("r");
    let mut at = found(snapshot(&store, &scope, &r).await).position;
    for request in ["o", "p", "q"] {
        let create = Sent::create(&scope, request, content(&[], "a fix"));
        recorded(&store, &scope, "asker", &create).await;
    }
    // Page by page, each event once. A limit of nothing is one.
    for (seq, more) in [(1, true), (2, true), (3, false)] {
        let page = CoordinationReader::changes(&store, &scope, &r, "main", Some(&at), 0);
        let page = found(page.await.unwrap());
        assert_eq!((seqs(&page), page.more), (vec![seq], more));
        at = page.next;
    }

    let named = async |name: &str| {
        CoordinationReader::snapshot(&store, &scope, &r, name)
            .await
            .unwrap()
    };
    for more in 1..MAX_CONSUMERS {
        found(named(&format!("c{more}")).await);
    }
    let full = named("one-more").await;
    assert!(
        matches!(full, Read::Refused(Denial::Limit { most: 16, .. })),
        "{full:?}"
    );
    // Those that are there go on, and one that is forgotten makes room.
    found(named("c1").await);
    let forgotten = CoordinationReader::forget(&store, &scope, &r, "c1").await;
    assert_eq!(forgotten.unwrap(), Read::Found(true));
    let forgotten = CoordinationReader::forget(&store, &scope, &r, "c1").await;
    assert_eq!(forgotten.unwrap(), Read::Found(false));
    found(named("one-more").await);

    let nameless = named(" ").await;
    let field = Denial::Contradiction { field: "consumer" };
    assert_eq!(nameless, Read::Refused(field.clone()));
    let nameless = CoordinationReader::confirm(&store, &scope, &r, "", &at).await;
    assert_eq!(nameless.unwrap(), Read::Refused(field.clone()));
    let nameless = CoordinationReader::forget(&store, &scope, &r, "").await;
    assert_eq!(nameless.unwrap(), Read::Refused(field));
    let key = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let withheld = named(&key).await;
    assert!(
        matches!(withheld, Read::Refused(Denial::Withheld { .. })),
        "{withheld:?}"
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_snapshot_and_its_position_are_of_one_moment() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let (a, r) = (sender("a"), sender("r"));
    let start = found(snapshot(&store, &scope, &r).await).position;
    let writes = async {
        for n in 0..12 {
            let create = Sent::create(&scope, &format!("q{n}"), content(&[], "a fix"));
            recorded(&store, &scope, "asker", &create).await;
        }
    };
    // Every write here is one more request and one step of the head.
    let reads = async {
        loop {
            let seen = found(snapshot(&store, &scope, &r).await);
            let at = seen.requests.len();
            let place = format!(".{at}.");
            assert!(seen.position.to_string().contains(&place), "{seen:?}");
            if at == 12 {
                break;
            }
        }
    };
    tokio::join!(writes, reads);
    let page = found(changes(&store, &scope, &r, Some(&start)).await);
    assert_eq!(seqs(&page), (1..=12).collect::<Vec<_>>());

    // Fetched and cancelled at once: whichever is first, the text is there, and
    // where the delivery stood in that answer is where it stays.
    for n in 0..12 {
        let id = format!("q{n}");
        let (sent, asker) = (cancel(&scope, &id), sender("asker"));
        let (text, _) = tokio::join!(
            fetch(&store, &scope, &a, (&id, 1), LATER),
            submit(&store, &scope, &asker, &sent)
        );
        let text = found(text);
        let after = found(fetch(&store, &scope, &a, (&id, 1), LATER).await);
        assert_eq!(after.view.work, WorkState::Cancelled);
        assert_eq!(after.view.deliveries, text.view.deliveries);
        assert_eq!(after.content, text.content);
    }
    node.shutdown().await;
}

/// A pass at so many seconds after [`NOW`].
async fn pass(store: &StoreHandle, after: u64) -> (u64, u64) {
    let at = UnixSeconds::new(NOW.get() + after);
    let pass = CoordinationWakeups::pass(store, at).await.unwrap();
    assert!(!pass.more, "{pass:?}");
    (pass.woken, pass.dead)
}

async fn requeue(store: &StoreHandle, scope: &Scope, request: &RequestRef) -> bool {
    let scope = ScopeId::of(scope);
    let before = CoordinationWakeups::dead(store, scope.as_str())
        .await
        .unwrap();
    let one = Some((request.id.as_str(), request.revision));
    let done = CoordinationWakeups::requeue(store, scope.as_str(), one, LATER)
        .await
        .unwrap();
    let after = CoordinationWakeups::dead(store, scope.as_str())
        .await
        .unwrap();
    assert_eq!(before, after + done);
    done == 1
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recipients_are_woken_again_until_somebody_fetches() {
    let node = common::node().await;
    let (store, x, y) = (node.handle(), scope("almanac"), scope("bestiary"));
    let (a, asker) = (sender("a"), sender("asker"));
    for scope in [&x, &y] {
        // The grant also makes the scope's own row, which names its owner.
        opened(&store, scope).await;
        granted(&store, scope, &as_recipient("s", SITE)).await;
        for request in ["p", "q"] {
            let create = Sent::create(scope, request, content(&[], "a fix"));
            recorded(&store, scope, "asker", &create).await;
        }
    }
    let first = count(&store, "outbox").await;

    // The write itself woke them. After a minute one wakeup a scope does it again,
    // and not a second one at the same time.
    assert_eq!(pass(&store, 59).await, (0, 0));
    assert_eq!(pass(&store, 60).await, (2, 0));
    assert_eq!(pass(&store, 60).await, (0, 0));
    assert_eq!(count(&store, "outbox").await, first + 2);

    // One is fetched and one is closed: neither wakes anybody. An erased scope is
    // passed over.
    found(fetch(&store, &x, &a, ("p", 1), NOW).await);
    recorded(&store, &x, "asker", &cancel(&x, "q")).await;
    let authority = Authority::of(y.owner.clone());
    Eraser::new()
        .erase_scope(&store, &node.ledger, &y, &authority, 100, NOW)
        .await
        .unwrap();
    assert_eq!(pass(&store, 1_000_000).await, (0, 0));

    // Nobody comes for this one. It is woken for twelve times, over days.
    let create = Sent::create(&x, "s", content(&[], "a fix"));
    recorded(&store, &x, "asker", &create).await;
    let (mut woken, mut day) = (0, 0);
    let dead = loop {
        let (more, dead) = pass(&store, day * 100_000 + 200_000).await;
        (woken, day) = (woken + more, day + 1);
        if dead == 1 {
            break day;
        }
        assert!(day < 20, "it is never dead");
    };
    // The waits of the last two are longest. None is over a day and a quarter.
    assert_eq!(woken, 12);
    assert!((12..=15).contains(&dead), "{dead}");
    assert_eq!(pass(&store, 100_000_000).await, (0, 0));

    // Dead is not closed and not hidden.
    let seen = found(snapshot(&store, &x, &asker).await);
    let s = seen.requests.last().unwrap();
    assert_eq!((s.request.id.as_str(), s.work), ("s", WorkState::Open));
    let delivery = s.deliveries.first().unwrap();
    assert_eq!((delivery.attempts, delivery.dead), (12, true));
    assert_eq!(delivery.state, DeliveryState::Pending);

    // Requeued, it starts over. What is not dead is not.
    assert!(requeue(&store, &x, &s.request).await);
    assert!(!requeue(&store, &x, &s.request).await);
    assert!(!requeue(&store, &y, &s.request).await);
    assert_eq!(pass(&store, 600).await, (1, 0));

    // Dead again and fetched after all: it is delivered, and not dead.
    run(
        &store,
        "UPDATE coordination_delivery SET dead = 1, due = NULL WHERE request_id = 's'",
        vec![],
    )
    .await;
    let text = found(fetch(&store, &x, &a, ("s", 1), LATER).await);
    let delivery = text.view.deliveries.first().unwrap();
    assert_eq!(
        (delivery.state, delivery.dead),
        (DeliveryState::Delivered, false)
    );
    assert!(!requeue(&store, &x, &s.request).await);

    // A closed request is not taken up again by it.
    let create = Sent::create(&x, "t", content(&[], "a fix"));
    recorded(&store, &x, "asker", &create).await;
    run(
        &store,
        "UPDATE coordination_delivery SET dead = 1, due = NULL WHERE request_id = 't'",
        vec![],
    )
    .await;
    recorded(&store, &x, "asker", &cancel(&x, "t")).await;
    let t = RequestRef {
        id: RequestId::new("t").unwrap(),
        ..s.request.clone()
    };
    assert!(!requeue(&store, &x, &t).await);
    node.shutdown().await;
}

/// B-8, D-43: a request waits until what it names is resolved, and nobody learns from
/// that how a request stands which they do not see.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_for_a_request_tells_nothing_of_one_that_is_not_seen() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    granted(&store, &scope, &as_recipient("s", SITE)).await;
    // What waits is for `a`, and what it waits for is for another repository.
    let other = Sent::create(&scope, "p", for_site(&content(&[], "first")));
    recorded(&store, &scope, "asker", &other).await;
    let waits = Sent::create(&scope, "q", content(&["p"], "then"));
    recorded(&store, &scope, "asker", &waits).await;
    let status = async |by: &str| {
        let seen = found(snapshot(&store, &scope, &sender(by)).await);
        let all = seen.requests.into_iter();
        all.map(|one| {
            (
                one.request.id.as_str().to_owned(),
                one.blocked,
                one.blocking,
            )
        })
        .collect::<Vec<_>>()
    };
    let one = |id: &str, blocked, blocking| (id.to_owned(), blocked, blocking);
    assert_eq!(
        status("asker").await,
        [one("p", false, true), one("q", true, false)]
    );
    assert_eq!(status("a").await, [one("q", true, false)]);
    run(
        &store,
        "UPDATE coordination_request SET work = 'resolved', resolved_by = 'r', resolution = 'o'
         WHERE scope_id = ?1 AND request_id = 'p'",
        vec![Value::from(&ScopeId::of(&scope))],
    )
    .await;
    assert_eq!(status("asker").await, [one("q", false, false)]);
    assert_eq!(status("a").await, [one("q", true, false)]);
    node.shutdown().await;
}
