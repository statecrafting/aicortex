//! The packets of a repository, and what a second dispatch has (spec 045 B-9, D-48).

use super::*;

const AT: &str = "packets?project=almanac&owner=quillfeather&consumer=packets";

/// The packets for a repository, with more of a query.
async fn dispatch(cell: &Cell, by: &str, repository: &str, more: &str) -> Value {
    let path = format!("{AT}&repository={repository}{more}");
    let (status, told) = get(cell, by, &path).await;
    assert_eq!(status, StatusCode::OK, "{told}");
    told
}

/// The requests of `RAHI` that have a packet, those that are unchanged, and the position.
async fn since(cell: &Cell, position: &str) -> (Vec<String>, Vec<String>, String) {
    let told = dispatch(cell, "asker", RAHI, &format!("&after={position}")).await;
    assert_eq!(told["omitted"], json!([]));
    let ids = |list: &Value, at: &str| {
        let list = list.as_array().unwrap().iter();
        list.map(|one| one.pointer(at).unwrap().as_str().unwrap().to_owned())
            .collect()
    };
    (
        ids(&told["packets"], "/request/id"),
        ids(&told["unchanged"], "/id"),
        told["position"].as_str().unwrap().to_owned(),
    )
}

async fn state(cell: &Cell) -> Value {
    let one = format!("&repository={RAHI}");
    let sent = view(cell, "asker", "outbox", &one).await;
    sent["requests"][0]["deliveries"][0]["state"].clone()
}

/// Ask `RAHI` for `id`, which waits for the requests in `on`.
async fn ask_for(cell: &Cell, id: &str, repository: &str, on: &[&str]) {
    let mut body = sent("asker", "request-created", id, None, &json!({}));
    body["content"] = content();
    body["content"]["recipients"] = json!([{ "repository": repository }]);
    let on: Vec<_> = on
        .iter()
        .map(|id| json!({ "id": id, "revision": 1 }))
        .collect();
    body["content"]["dependencies"] = json!(on);
    let (status, told) = post(cell, REQUESTS, &person("asker"), &body).await;
    assert_eq!(status, StatusCode::CREATED, "{told}");
}

async fn acknowledged(cell: &Cell, id: &str) {
    dispatch(cell, "a", RAHI, "").await;
    let body = sent(
        "a",
        "delivery-acknowledged",
        id,
        None,
        &json!({ "recipient": 0 }),
    );
    let path = format!("{REQUESTS}/{id}/transitions");
    let (status, told) = post(cell, &path, &person("a"), &body).await;
    assert_eq!(status, StatusCode::OK, "{told}");
}

/// D-28: a packet delivers when it is handed to a recipient, and to nobody else. Nobody
/// gets one for a repository that is not theirs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_packet_reaches_whoever_may_have_it() {
    let cell = opened().await;
    ask_for(&cell, Q, RAHI, &[]).await;

    for by in ["asker", "r"] {
        let told = dispatch(&cell, by, RAHI, "").await;
        assert_eq!(told["packets"].as_array().unwrap().len(), 1, "{by}: {told}");
        assert_eq!(told["packets"][0]["delivery"], "pending");
        assert_eq!(state(&cell).await, "pending", "{by}");
    }
    let told = dispatch(&cell, "a", RAHI, "").await;
    let packet = &told["packets"][0];
    assert_eq!(packet["request"], json!({ "id": Q, "revision": 1 }));
    assert_eq!(packet["scope"], scope_id());
    assert_eq!(packet["position"], told["position"]);
    assert_eq!(packet["role"], Value::Null);
    assert_eq!(packet["authorization"], "none_held_here");
    assert_eq!(packet["delivery"], "delivered");
    assert_eq!(state(&cell).await, "delivered");
    let said = opened_envelope(&packet["said"], Q);
    assert_eq!(said["repository"], RAHI);
    assert_eq!(said["content"]["requestedResult"], "a vellichor");
    let text = packet["markdown"].as_str().unwrap();
    assert!(text.starts_with("# Coordination packet (generated)\n"));
    assert!(text.contains("a vellichor"));

    let told = dispatch(&cell, "a", "elsewhere", "").await;
    for list in ["packets", "unchanged", "omitted"] {
        assert_eq!(told[list], json!([]), "{list}");
    }
    let path = format!("{AT}&repository={RAHI}");
    let (status, told) = get(&cell, "nobody", &path).await;
    assert_eq!((status.as_u16(), &told["code"]), (404, &json!("not_found")));
    for (wrong, status) in [
        ("after=here", 400),
        ("request=vellichor", 400),
        ("x=1", 400),
    ] {
        let told = get(&cell, "a", &format!("{path}&{wrong}")).await;
        assert_eq!(told.0.as_u16(), status, "{wrong}");
    }
    let ahead = told_position(&cell).await.replacen('.', ".9", 1);
    let (status, told) = get(&cell, "a", &format!("{path}&after={ahead}")).await;
    assert_eq!(
        (status.as_u16(), &told["code"]),
        (409, &json!("position_reset"))
    );
    cell.shutdown().await;
}

async fn told_position(cell: &Cell) -> String {
    let told = dispatch(cell, "a", RAHI, "").await;
    told["position"].as_str().unwrap().to_owned()
}

/// A second dispatch has what moved and what is not answered. An answer moves nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_dispatch_has_only_what_moved_or_is_not_answered() {
    let cell = opened().await;
    ask_for(&cell, Q, RAHI, &[]).await;
    let (packets, unchanged, first) = since(&cell, &asker_position(&cell).await).await;
    assert_eq!((packets, unchanged), (vec![Q.to_owned()], vec![]));

    // Received is an answer, and so are the work and the word that it is done.
    acknowledged(&cell, Q).await;
    let one = json!({ "recipient": 0 });
    for (kind, version, rest) in [("work-accepted", 1, one), ("work-reported", 2, json!({}))] {
        let (_, unchanged, _) = since(&cell, &first).await;
        assert_eq!(unchanged, [Q]);
        let (status, told) = step(&cell, "a", kind, Some(version), rest).await;
        assert_eq!(status, StatusCode::OK, "{told}");
    }
    let (packets, unchanged, second) = since(&cell, &first).await;
    assert_eq!((packets.len(), unchanged), (0, vec![Q.to_owned()]));

    // A handback from outside is one too. An observation about the request is news.
    let mut body = sent("a", "work-reported", Q, None, &json!({}));
    body["event"]["id"] = json!("handback");
    let (status, told) = post(&cell, INGEST, &person("a"), &body).await;
    assert_eq!(status, StatusCode::CREATED, "{told}");
    assert_eq!(since(&cell, &second).await.1, [Q]);
    let lost = ("pr", "pull-request", "unknown", None);
    find(&cell, ("r", 10, true), lost).await;
    let (packets, _, third) = since(&cell, &second).await;
    assert_eq!(packets, [Q]);
    let told = dispatch(&cell, "asker", RAHI, &format!("&after={second}")).await;
    let unknown = told["packets"][0]["unknown"].as_array().unwrap();
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0]["what"], "finding");
    assert!(unknown[0]["report"].as_u64().is_some());
    // After it there is nothing new, but one can be asked for by itself.
    assert_eq!(since(&cell, &third).await.0, Vec::<String>::new());
    let told = dispatch(&cell, "asker", RAHI, &format!("&after={third}&request={Q}")).await;
    assert_eq!(told["packets"].as_array().unwrap().len(), 1);

    // A new revision asks anew.
    let rest = json!({ "content": content() });
    let (status, told) = step(&cell, "asker", "request-revised", Some(3), rest).await;
    assert_eq!(status, StatusCode::OK, "{told}");
    let told = dispatch(&cell, "asker", RAHI, &format!("&after={third}")).await;
    assert_eq!(told["packets"][0]["request"]["revision"], 2);
    assert_eq!(told["packets"][0]["delivery"], "pending");
    assert_eq!(told["packets"].as_array().unwrap().len(), 1);
    cell.shutdown().await;
}

async fn asker_position(cell: &Cell) -> String {
    let told = dispatch(cell, "asker", RAHI, "").await;
    told["position"].as_str().unwrap().to_owned()
}

/// What a request waits for moves it, but not for a caller that does not see the other
/// one: to that one it only stays blocked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_request_waits_for_moves_it() {
    let cell = opened().await;
    let grant = "INSERT INTO coordination_grant (scope_id, subject, client, role, repository,
             may_cancel, granted_by, granted)
         VALUES (?1, 'b', '', 'recipient', 'elsewhere', 0, 'quillfeather', 1)";
    let with = vec![rahi_store::Value::from(scope_id().as_str())];
    let grant = rahi_store::Statement::with_params(grant, with);
    cell.store.handle().txn(vec![grant]).await.unwrap();
    ask_for(&cell, OTHER, "elsewhere", &[]).await;
    ask_for(&cell, Q, RAHI, &[OTHER]).await;
    acknowledged(&cell, Q).await;
    let (owner, own) = (asker_position(&cell).await, told_position(&cell).await);
    assert_eq!(since(&cell, &owner).await.1, [Q]);

    let body = sent("asker", "request-cancelled", OTHER, Some(1), &json!({}));
    let path = format!("{REQUESTS}/{OTHER}/transitions");
    let (status, told) = post(&cell, &path, &person("asker"), &body).await;
    assert_eq!(status, StatusCode::OK, "{told}");
    assert_eq!(since(&cell, &owner).await.0, [Q]);
    let told = dispatch(&cell, "a", RAHI, &format!("&after={own}")).await;
    assert_eq!(told["packets"], json!([]));
    assert_eq!(told["unchanged"], json!([{ "id": Q, "revision": 1 }]));
    // The one that was cancelled is open no more, and so it is in no list.
    let told = dispatch(&cell, "asker", "elsewhere", "").await;
    assert_eq!(
        (&told["packets"], &told["unchanged"]),
        (&json!([]), &json!([]))
    );
    cell.shutdown().await;
}

async fn delivered(cell: &Cell) -> u64 {
    #[derive(serde::Deserialize)]
    struct Count {
        rows: u64,
    }
    let sql = "SELECT COUNT(*) AS rows FROM coordination_delivery WHERE state = 'delivered'";
    let found = cell.store.handle().query_consistent(sql, vec![]).await;
    let found: Vec<Count> = found.unwrap();
    found[0].rows
}

/// An answer has the text of twenty requests and names the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_dispatch_names_what_it_leaves_out() {
    let cell = opened().await;
    let id = |at: usize| format!("0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c{at:02}");
    for at in 0..22 {
        ask_for(&cell, &id(at), RAHI, &[]).await;
    }
    let told = dispatch(&cell, "a", RAHI, "").await;
    assert_eq!(told["packets"].as_array().unwrap().len(), 20);
    let left = told["omitted"].as_array().unwrap();
    assert_eq!(left.len(), 2);
    // What is left out is not handed over.
    assert_eq!(delivered(&cell).await, 20);
    for one in left {
        let id = one["id"].as_str().unwrap();
        let alone = dispatch(&cell, "a", RAHI, &format!("&request={id}")).await;
        assert_eq!(alone["packets"][0]["request"], *one);
        assert_eq!(alone["omitted"], json!([]));
    }
    assert_eq!(delivered(&cell).await, 22);
    cell.shutdown().await;
}

/// Report `value` for the status of a spec, as a handback of `by` about `Q` or, when
/// `about` is false, as an observation about no request. Returns the report's number.
async fn status_is(cell: &Cell, by: &str, value: &str, handback: bool, about: bool) -> Value {
    let kind = if handback {
        "work-reported"
    } else {
        "source-observed"
    };
    let finding = json!({
        "subject": { "host": "github.com", "repository": "R_1", "object": "spec", "id": HIDDEN },
        "aspect": "spec-status", "commit": HEAD, "value": value
    });
    let mut body = sent(by, kind, Q, None, &json!({ "findings": [finding] }));
    body["event"]["id"] = json!(format!("{by}-{value}-{kind}"));
    let data = body["event"]["data"].as_object_mut().unwrap();
    let evidence = json!([{ "kind": "uncommitted", "checkout": "run-1",
        "repository": "https://github.com/statecrafting/rahi" }]);
    data.insert("evidence".to_owned(), evidence);
    if !about {
        data.remove("request");
    }
    let (status, told) = post(cell, INGEST, &person(by), &body).await;
    assert_eq!(status, StatusCode::CREATED, "{told}");
    told["seq"].clone()
}

/// Whether the recipient `a` has a packet after a position, and the next position.
async fn mine(cell: &Cell, position: &str) -> (bool, String) {
    let told = dispatch(cell, "a", RAHI, &format!("&after={position}")).await;
    let has = !told["packets"].as_array().unwrap().is_empty();
    assert_eq!(told["unchanged"].as_array().unwrap().is_empty(), has);
    (has, told["position"].as_str().unwrap().to_owned())
}

/// B-7: a conflict about a request moves it when it opens, although an answer opened it,
/// and when it is settled, although the settlement names no request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflict_moves_a_request_when_it_opens_and_when_it_is_settled() {
    let cell = opened().await;
    ask_for(&cell, Q, RAHI, &[]).await;
    acknowledged(&cell, Q).await;
    let start = told_position(&cell).await;
    let lost = status_is(&cell, "a", "draft", true, true).await;
    let (has, answered) = mine(&cell, &start).await;
    assert!(!has, "an answer that contradicts nothing");
    let kept = status_is(&cell, "r", "approved", true, true).await;
    let (has, open) = mine(&cell, &answered).await;
    assert!(has, "a conflict opened");
    assert!(!mine(&cell, &open).await.0, "nothing since");

    let event = json!({ "source": "urn:test:cli", "id": "a-draft-work-reported" });
    let path = "/api/v1/coordination/findings/settle";
    let body = settlement(&event, &lost, &kept);
    let (status, told) = post(&cell, path, &person("r"), &body).await;
    assert_eq!(status, StatusCode::CREATED, "{told}");
    let (has, settled) = mine(&cell, &open).await;
    assert!(has, "it was settled");
    assert!(!mine(&cell, &settled).await.0, "nothing since");
    cell.shutdown().await;
}

/// D-41, D-42: a recipient is not told of a conflict whose other half it does not see, nor
/// of its settlement. Who sees the whole scope is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflict_that_is_not_seen_is_not_told() {
    let cell = opened().await;
    ask_for(&cell, Q, RAHI, &[]).await;
    acknowledged(&cell, Q).await;
    let lost = status_is(&cell, "a", "draft", true, true).await;
    let (own, owner) = (told_position(&cell).await, asker_position(&cell).await);
    let kept = status_is(&cell, "r", "approved", false, false).await;
    assert!(!mine(&cell, &own).await.0);
    let (packets, _, open) = since(&cell, &owner).await;
    assert_eq!(packets, [Q]);

    let event = json!({ "source": "urn:test:cli", "id": "a-draft-work-reported" });
    let path = "/api/v1/coordination/findings/settle";
    let body = settlement(&event, &lost, &kept);
    let (status, told) = post(&cell, path, &person("r"), &body).await;
    assert_eq!(status, StatusCode::CREATED, "{told}");
    assert!(!mine(&cell, &own).await.0);
    assert_eq!(since(&cell, &open).await.0, [Q]);
    cell.shutdown().await;
}

/// D-48: which kinds answer a request and which move it, by name. A kind that is added
/// moves it until it is listed as an answer, and this does not compile before somebody
/// chose.
#[test]
fn every_kind_moves_a_request_or_is_an_answer() {
    use aicortex_types::CoordinationKind::{
        ContentErased, DeliveryAcknowledged, DeliveryDeclined, ExecutorStopped,
        ObservationCorrected, RequestCancelled, RequestCreated, RequestResolved, RequestRevised,
        SourceObserved, WorkAccepted, WorkBlocked, WorkReported,
    };
    let answers = |kind| match kind {
        DeliveryAcknowledged | DeliveryDeclined | WorkAccepted | WorkBlocked | WorkReported
        | ExecutorStopped => true,
        RequestCreated | RequestRevised | RequestResolved | RequestCancelled | SourceObserved
        | ObservationCorrected | ContentErased => false,
    };
    let kinds = [
        RequestCreated,
        RequestRevised,
        DeliveryAcknowledged,
        DeliveryDeclined,
        WorkAccepted,
        WorkBlocked,
        WorkReported,
        RequestResolved,
        RequestCancelled,
        ExecutorStopped,
        SourceObserved,
        ObservationCorrected,
        ContentErased,
    ];
    for kind in kinds {
        let listed = aicortex_store::ANSWERS.contains(&kind);
        assert_eq!(listed, answers(kind), "{kind}");
    }
}
