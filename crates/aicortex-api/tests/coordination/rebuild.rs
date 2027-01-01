//! AC-4 of spec 045: what readers see, rebuilt from a copy of the store and the events
//! that were kept after it.
//!
//! The copy is a backup: the database with its schema version, the scope's epoch and its
//! number. Each event after that number is sent to it again, in the bytes it arrived in
//! and as its own sender. Then every view of both is compared.
//!
//! What goes in and is not shown by this: the grants, and that a revision reached its
//! recipient, which is the state of a transport and no event (D-28). An event whose bytes
//! an erasure took goes in as its row. What is left out of the comparison: the states of
//! the transport, the times of recording, and the id that an erasure gives its own event.

use std::collections::{BTreeMap, BTreeSet};

use aicortex_store::CoordinationReader;
use rahi_store::{Statement, Value as Sql};
use rahi_types::UnixSeconds;

use super::*;

const WAITS: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c51";
const DECLINED: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c52";
const BLOCKED: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c53";
const CANCELLED: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c54";
const EARLY: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c55";
const LATE: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c56";
const DONE: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c57";
const ALL: [&str; 8] = [Q, WAITS, DECLINED, BLOCKED, CANCELLED, EARLY, LATE, DONE];
/// What only the erased requests say.
const SECRET: &str = "a susurrus";
const AT: &str = "project=almanac&owner=quillfeather";

/// An event as the store kept it. `bytes` are those it arrived in, unless they are gone.
#[derive(serde::Deserialize)]
struct Kept {
    seq: u64,
    subject: String,
    client: String,
    kind: String,
    request_id: Option<String>,
    version: Option<u64>,
    bytes: Option<String>,
}

/// Send a step or a creation of `request`, and say how it went.
async fn act(
    cell: &Cell,
    (by, kind, request): (&str, &str, &str),
    (revision, version): (u32, Option<u64>),
    rest: Value,
) {
    let mut body = sent(by, kind, request, version, &rest);
    body["event"]["id"] = json!(format!("{kind}-{by}-{request}-{revision}"));
    body["event"]["data"]["request"]["revision"] = json!(revision);
    let path = if kind == "request-created" {
        REQUESTS.to_owned()
    } else {
        format!("{REQUESTS}/{request}/transitions")
    };
    let (status, told) = post(cell, &path, &person(by), &body).await;
    assert!(status.is_success(), "{kind} of {request}: {told}");
}

/// Ask for `wanted`, which waits for the requests `on`.
async fn ask_for(cell: &Cell, request: &str, wanted: &str, on: &[&str]) {
    let rest = json!({ "content": wants(wanted, on) });
    act(cell, ("asker", "request-created", request), (1, None), rest).await;
}

fn wants(wanted: &str, on: &[&str]) -> Value {
    let on = on.iter().map(|id| json!({ "id": id, "revision": 1 }));
    let mut content = content();
    content["requestedResult"] = json!(wanted);
    content["dependencies"] = on.collect();
    content
}

/// The recipient fetches a request, which delivers it, and answers it.
async fn answers(cell: &Cell, request: &str, kinds: &[&str]) {
    let one = format!("requests/{request}?{AT}&revision=1");
    assert_eq!(get(cell, "a", &one).await.0, StatusCode::OK);
    let mut version = 1;
    for kind in kinds {
        let rest = match *kind {
            "work-blocked" | "work-reported" => json!({}),
            _ => json!({ "recipient": 0 }),
        };
        act(cell, ("a", kind, request), (1, Some(version)), rest).await;
        version += u64::from(!kind.starts_with("delivery"));
    }
}

/// A copy of a store, and the store that goes on from it. A second copy of one node waits
/// for a minute, and the one that goes on has made none.
async fn copied(cell: Cell) -> (Cell, Vec<u8>) {
    let bytes = cell.copy().await;
    cell.shutdown().await;
    (common::boot_over(&bytes).await, bytes)
}

/// What happens before the copy is made.
async fn first_part(cell: &Cell) {
    ask_for(cell, Q, "a vellichor", &[]).await;
    answers(cell, Q, &["delivery-acknowledged", "work-accepted"]).await;
    ask_for(cell, WAITS, "after the first", &[Q]).await;
    find(cell, ("a", 10, true), ("pr", "pull-request", "open", None)).await;
    let spec = ("spec", "spec-status", "draft", Some(HEAD));
    find(cell, ("a", 30, false), spec).await;
}

/// What happens after it: each kind of step, a conflict and its settlement.
async fn second_part(cell: &Cell) {
    let back = json!({ "handback": handbacks::handback() });
    act(cell, ("a", "work-reported", Q), (1, Some(2)), back).await;
    ask_for(cell, DONE, "what is done", &[]).await;
    let kinds = ["delivery-acknowledged", "work-accepted", "work-reported"];
    answers(cell, DONE, &kinds).await;
    ask_for(cell, DECLINED, "what nobody takes", &[DONE]).await;
    answers(cell, DECLINED, &["delivery-declined"]).await;
    ask_for(cell, BLOCKED, "what does not go on", &[]).await;
    let kinds = ["delivery-acknowledged", "work-accepted", "work-blocked"];
    answers(cell, BLOCKED, &kinds).await;
    let spec = ("spec", "spec-status", "approved", Some(HEAD));
    find(cell, ("r", 30, false), spec).await;
    settle(cell).await;
    let found = json!({ "disposition": { "accepted": ["fixed"], "exceptions": {} } });
    act(cell, ("r", "request-resolved", DONE), (1, Some(3)), found).await;
    ask_for(cell, CANCELLED, "what nobody wants", &[]).await;
    // The last three: each is what one counter-check leaves out.
    act(
        cell,
        ("asker", "request-cancelled", CANCELLED),
        (1, Some(1)),
        json!({}),
    )
    .await;
    let revised = json!({ "content": wants("after another", &[BLOCKED]) });
    act(
        cell,
        ("asker", "request-revised", WAITS),
        (1, Some(1)),
        revised,
    )
    .await;
    let merged = ("pr", "pull-request", "merged", None);
    find(cell, ("a", 40, false), merged).await;
}

/// `r` keeps its own finding and not that of `a`.
async fn settle(cell: &Cell) {
    let path = format!("findings?{AT}&conflicts=true");
    let (_, told) = get(cell, "r", &path).await;
    let found = told["known"][0]["findings"].as_array().unwrap().iter();
    let reports: BTreeMap<_, _> = found
        .map(|one| (one["value"].as_str().unwrap(), one["report"].clone()))
        .collect();
    let lost = json!({ "source": "urn:test:cli", "id": "a-30-spec-status-draft" });
    let body = settlement(&lost, &reports["draft"], &reports["approved"]);
    let path = "/api/v1/coordination/findings/settle";
    let (status, told) = post(cell, path, &person("r"), &body).await;
    assert_eq!(status, StatusCode::CREATED, "{told}");
}

async fn position(cell: &Cell) -> String {
    let outbox = view(cell, "asker", "outbox", "").await;
    outbox["position"].as_str().unwrap().to_owned()
}

/// The number that a position names.
fn number(position: &str) -> u64 {
    position.split('.').nth(1).unwrap().parse().unwrap()
}

async fn run(cell: &Cell, sql: &str, with: Vec<Sql>) {
    let one = vec![Statement::with_params(sql.to_owned(), with)];
    cell.store.handle().txn(one).await.unwrap();
}

async fn rows<T: serde::de::DeserializeOwned + Send + 'static>(
    cell: &Cell,
    sql: &str,
    with: Vec<Sql>,
) -> Vec<T> {
    let store = cell.store.handle();
    store.query_consistent(sql.to_owned(), with).await.unwrap()
}

async fn kept(cell: &Cell, seq: u64) -> Kept {
    let sql = "SELECT e.seq, e.subject, e.client, e.kind, e.request_id, e.version,
            CAST(o.bytes AS TEXT) AS bytes
        FROM coordination_event e LEFT JOIN coordination_object o
            ON o.scope_id = e.scope_id AND o.object_id = e.original
        WHERE e.seq = ?1";
    let mut found: Vec<Kept> = rows(cell, sql, vec![Sql::Integer(seq.cast_signed())]).await;
    found.pop().expect("the event was kept")
}

/// Every event after a position, as `live` tells them, or the watermark up to which some
/// are gone.
async fn after(live: &Cell, position: &str) -> Result<Vec<Value>, u64> {
    let mut all = Vec::new();
    let mut from = position.to_owned();
    loop {
        let path = format!("changes?{AT}&consumer=rebuild&after={from}&limit=5");
        let (status, page) = get(live, "asker", &path).await;
        if page["code"] == "position_reset" {
            return Err(page["watermark"].as_u64().unwrap());
        }
        assert_eq!(status, StatusCode::OK, "{page}");
        all.extend(page["changes"].as_array().unwrap().iter().cloned());
        from = page["next"].as_str().unwrap().to_owned();
        if page["more"] == false {
            return Ok(all);
        }
    }
}

/// Bring `copy` to where `live` is. An event for which `left_out` is true is passed over,
/// and keeps its number, so that the comparison finds what it did and not a shift.
///
/// Nothing is sent when the events do not reach back to the copy.
async fn rebuild(live: &Cell, copy: &Cell, left_out: impl Fn(&Kept) -> bool) -> Result<(), u64> {
    for change in after(live, &position(copy).await).await? {
        let event = kept(live, change["seq"].as_u64().unwrap()).await;
        if left_out(&event) {
            pass(copy).await;
        } else if let Some(bytes) = &event.bytes {
            deliver(live, copy).await;
            again(copy, &event, bytes).await;
        } else if event.kind == "content-erased" && has(copy, &event).await {
            let who = Who::person(&event.subject, &[ADMIN]);
            let path = format!("requests/{}/erase", event.request_id.as_ref().unwrap());
            let (status, told) = ask(copy, &who, (Method::POST, &path), json!({})).await;
            assert_eq!(
                (status, &told["changed"]),
                (StatusCode::OK, &json!(true)),
                "{told}"
            );
        } else {
            // Its bytes went with an erasure, so it cannot be sent again. What was kept
            // of it is kept here too.
            retain(live, copy, event.seq).await;
        }
        assert_eq!(number(&position(copy).await), event.seq, "{}", event.kind);
    }
    Ok(())
}

async fn again(copy: &Cell, event: &Kept, bytes: &str) {
    let body: Value = serde_json::from_str(bytes).unwrap();
    let path = match (event.version, event.kind.as_str()) {
        (Some(_), "request-created") => REQUESTS.to_owned(),
        (Some(_), _) => format!(
            "{REQUESTS}/{}/transitions",
            event.request_id.as_ref().unwrap()
        ),
        (None, _) if body.get("keep").is_some() => {
            "/api/v1/coordination/findings/settle".to_owned()
        }
        (None, _) => INGEST.to_owned(),
    };
    let who = Who {
        sub: event.subject.clone(),
        client: event.client.clone(),
        scopes: vec![WRITE, ADMIN],
    };
    let request = copy.request(Method::POST, &path, Some(&who));
    let request = request.header(header::CONTENT_TYPE, "application/json");
    let answer = request.body(bytes.to_owned()).send().await.unwrap();
    let status = answer.status();
    let told: Value = answer.json().await.unwrap();
    assert!(
        status.is_success() && told["repeated"] == false,
        "{}: {told}",
        event.kind
    );
}

async fn has(copy: &Cell, event: &Kept) -> bool {
    let id = event.request_id.as_deref().unwrap_or_default();
    let sql = "SELECT request_id AS id FROM coordination_request WHERE request_id = ?1";
    !rows::<Value>(copy, sql, vec![Sql::from(id)])
        .await
        .is_empty()
}

async fn pass(copy: &Cell) {
    let sql = "UPDATE coordination_head SET seq = seq + 1 WHERE scope_id = ?1";
    run(copy, sql, vec![Sql::from(scope_id().as_str())]).await;
}

async fn retain(live: &Cell, copy: &Cell, seq: u64) {
    const COLUMNS: [&str; 15] = [
        "scope_id",
        "subject",
        "client",
        "source",
        "event_id",
        "kind",
        "conversation",
        "request_id",
        "work",
        "run",
        "original",
        "seq",
        "revision",
        "version",
        "recorded",
    ];
    let sql = format!(
        "SELECT json_array({}) AS event FROM coordination_event WHERE seq = ?1",
        COLUMNS.join(", ")
    );
    #[derive(serde::Deserialize)]
    struct Row {
        event: String,
    }
    let found: Vec<Row> = rows(live, &sql, vec![Sql::Integer(seq.cast_signed())]).await;
    let values: Vec<_> = (0..COLUMNS.len())
        .map(|at| format!("?1 ->> {at}"))
        .collect();
    let sql = format!(
        "INSERT INTO coordination_event ({}) SELECT {}",
        COLUMNS.join(", "),
        values.join(", ")
    );
    run(copy, &sql, vec![Sql::from(found[0].event.as_str())]).await;
    pass(copy).await;
}

/// What reached its recipient in `live` has reached it in `copy`. An input.
async fn deliver(live: &Cell, copy: &Cell) {
    #[derive(serde::Deserialize)]
    struct Row {
        request_id: String,
        revision: i64,
    }
    let sql = "SELECT request_id, revision FROM coordination_delivery WHERE state <> 'pending'";
    for row in rows::<Row>(live, sql, vec![]).await {
        let sql = "UPDATE coordination_delivery SET state = 'delivered'
            WHERE state = 'pending' AND request_id = ?1 AND revision = ?2";
        let with = vec![
            Sql::from(row.request_id.as_str()),
            Sql::Integer(row.revision),
        ];
        run(copy, sql, with).await;
    }
}

/// Every view, by who reads it and which it is.
async fn views(cell: &Cell, start: &str) -> BTreeMap<String, Value> {
    let mut all = BTreeMap::new();
    for by in ["asker", "a", "r"] {
        for which in ["inbox", "outbox"] {
            all.insert(format!("{by} {which}"), view(cell, by, which, "").await);
        }
        for conflicts in [false, true] {
            let path = format!("findings?{AT}&conflicts={conflicts}");
            let (status, told) = get(cell, by, &path).await;
            assert_eq!(status, StatusCode::OK, "{told}");
            all.insert(format!("{by} findings, conflicts {conflicts}"), told);
        }
    }
    let id = HIDDEN.replace(' ', "%20");
    for (object, rest) in [
        ("pr", "aspect=pull-request".to_owned()),
        ("spec", format!("aspect=spec-status&commit={HEAD}")),
    ] {
        let of = format!("host=github.com&repository=R_1&object={object}&id={id}&{rest}");
        let told = get(cell, "r", &format!("findings/history?{AT}&{of}")).await;
        assert_eq!(told.0, StatusCode::OK, "{}", told.1);
        all.insert(format!("r history of {object}"), told.1);
    }
    for request in ALL {
        for revision in [1, 2] {
            let path = format!("requests/{request}?{AT}&revision={revision}");
            let (status, mut told) = get(cell, "asker", &path).await;
            told["status"] = json!(answered(status));
            all.insert(format!("asker request {request} {revision}"), told);
        }
        let (status, mut told) =
            get(cell, "asker", &format!("requests/{request}/handbacks?{AT}")).await;
        told["status"] = json!(answered(status));
        all.insert(format!("asker handbacks {request}"), told);
    }
    let changes = after(cell, start)
        .await
        .map_or_else(|_| json!([]), Value::from);
    all.insert("asker changes".to_owned(), changes);
    all.values_mut().for_each(compared);
    all
}

/// The status of an answer about a request: it is there, not known, or erased. Anything
/// else would be equal in both and say nothing.
fn answered(status: StatusCode) -> u16 {
    assert!([200, 404, 410].contains(&status.as_u16()), "{status}");
    status.as_u16()
}

/// Take out what is not compared.
fn compared(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(compared),
        Value::Object(fields) => {
            for name in ["created", "changed", "recorded", "at", "attempts", "dead"] {
                if fields.get(name).is_some_and(|one| !one.is_array()) {
                    fields.remove(name);
                }
            }
            if fields
                .get("kind")
                .is_some_and(|kind| kind == "content-erased")
            {
                fields.remove("said");
            }
            if let Some(state) = fields.get_mut("state")
                && (*state == "pending" || *state == "delivered")
            {
                *state = json!("not confirmed");
            }
            fields.values_mut().for_each(compared);
        }
        _ => {}
    }
}

/// The names of the views of `copy` that are not as in `live`. Those are read once: a
/// client has a limit of requests a minute.
async fn differing(live: &BTreeMap<String, Value>, copy: &Cell, start: &str) -> BTreeSet<String> {
    let copy = views(copy, start).await;
    assert_eq!(live.len(), copy.len());
    let differ = live.iter().filter(|(name, seen)| copy[*name] != **seen);
    differ.map(|(name, _)| name.clone()).collect()
}

fn names(all: &[&str]) -> BTreeSet<String> {
    all.iter().map(|name| (*name).to_owned()).collect()
}

/// How often `said` is in any column of any table of coordination.
async fn found_in_tables(cell: &Cell, said: &str) -> u64 {
    #[derive(serde::Deserialize)]
    struct Column {
        at: String,
        name: String,
    }
    #[derive(serde::Deserialize)]
    struct Count {
        count: u64,
    }
    let sql = "SELECT m.name AS at, c.name AS name FROM sqlite_master m
        JOIN pragma_table_info(m.name) c
        WHERE m.type = 'table' AND m.name LIKE 'coordination_%'";
    let mut all = 0;
    let columns: Vec<Column> = rows(cell, sql, vec![]).await;
    assert!(columns.len() > 50);
    for Column { at, name } in columns {
        let sql =
            format!("SELECT COUNT(*) AS count FROM {at} WHERE instr(CAST({name} AS TEXT), ?1)");
        let found: Vec<Count> = rows(cell, &sql, vec![Sql::from(said)]).await;
        all += found[0].count;
    }
    all
}

/// AC-4: from a copy in the middle, and from nothing but the grants, the events lead to
/// what readers see now. One that is left out is missed, in the views that it changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac4_a_copy_and_the_events_after_it_lead_to_the_same_views() {
    let live = opened().await;
    let start = position(&live).await;
    assert_eq!(number(&start), 0);
    first_part(&live).await;
    let middle = live.copy().await;
    let at = position(&live).await;
    second_part(&live).await;
    let end = position(&live).await;
    // Each part of a view has something to compare.
    let inbox = view(&live, "a", "inbox", "").await;
    assert_eq!(inbox["changed"].as_array().unwrap().len(), 1, "{inbox}");
    assert_eq!(parts(&view(&live, "r", "inbox", "").await), ["decide"]);
    assert!(0 < number(&at) && number(&at) < number(&end));

    let now = views(&live, &start).await;
    let copy = common::boot_over(&middle).await;
    assert_eq!(position(&copy).await, at);
    assert_ne!(differing(&now, &copy, &start).await, names(&[]));
    rebuild(&live, &copy, |_| false).await.unwrap();
    assert_eq!(position(&copy).await, end);
    assert_eq!(differing(&now, &copy, &start).await, names(&[]));
    copy.shutdown().await;

    let empty = opened().await;
    rebuild(&live, &empty, |_| false).await.unwrap();
    assert_eq!(position(&empty).await, end);
    assert_eq!(differing(&now, &empty, &start).await, names(&[]));
    empty.shutdown().await;

    // A step of a request, what a request waits for, and a finding.
    let cancelled = format!("asker request {CANCELLED} 1");
    let (revised, new) = (
        format!("asker request {WAITS} 1"),
        format!("asker request {WAITS} 2"),
    );
    let blocked = format!("asker request {BLOCKED} 1");
    let first = format!("asker request {Q} 1");
    for (kind, request, missed) in [
        (
            "request-cancelled",
            Some(CANCELLED),
            vec![
                // Who is not shown it is told how many more are open.
                "a inbox",
                "a outbox",
                "asker changes",
                "asker inbox",
                "asker outbox",
                "r inbox",
                "r outbox",
                &cancelled,
            ],
        ),
        (
            "request-revised",
            Some(WAITS),
            vec![
                "a inbox",
                "asker changes",
                "asker outbox",
                &revised,
                &new,
                // What it waits for now, and what it waited for.
                &blocked,
                &first,
                "r inbox",
            ],
        ),
        (
            "source-observed",
            None,
            vec![
                "a findings, conflicts false",
                "a inbox",
                "asker changes",
                "asker findings, conflicts false",
                "r findings, conflicts false",
                "r history of pr",
                "r inbox",
            ],
        ),
    ] {
        let copy = common::boot_over(&middle).await;
        let one = |event: &Kept| {
            let last = event.kind != "source-observed" || event.seq == number(&end);
            event.kind == kind && event.request_id.as_deref() == request && last
        };
        rebuild(&live, &copy, one).await.unwrap();
        let differ = differing(&now, &copy, &start).await;
        assert_eq!(differ, names(&missed), "without {kind}");
        copy.shutdown().await;
    }
    live.shutdown().await;
}

/// AC-4: when events after the copy were removed, that is said and nothing is rebuilt. A
/// copy from after the last one removed is enough again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac4_a_window_that_is_over_is_reported() {
    let live = opened().await;
    let start = position(&live).await;
    first_part(&live).await;
    let (live, middle) = copied(live).await;
    second_part(&live).await;
    let scope = Scope::project(
        Sub::new("quillfeather"),
        ProjectKey::new("almanac").unwrap(),
    );
    let later = UnixSeconds::new(4_000_000_000);
    let store = live.store.handle();
    let removed = CoordinationReader::prune(&store, &scope, later).await;
    assert!(removed.unwrap() > 0);

    let copy = common::boot_over(&middle).await;
    let before = (position(&copy).await, views(&copy, &start).await);
    let watermark = rebuild(&live, &copy, |_| false).await.unwrap_err();
    assert!(number(&before.0) < watermark, "{watermark}");
    assert_eq!(
        (position(&copy).await, views(&copy, &start).await),
        before,
        "nothing was rebuilt"
    );
    copy.shutdown().await;

    let enough = live.copy().await;
    let more = ("pr", "pull-request", "closed", None);
    find(&live, ("a", 50, false), more).await;
    let copy = common::boot_over(&enough).await;
    rebuild(&live, &copy, |_| false).await.unwrap();
    assert_eq!(
        differing(&views(&live, &start).await, &copy, &start).await,
        names(&[])
    );
    copy.shutdown().await;
    live.shutdown().await;
}

/// AC-4, B-11: what was erased after the copy is erased in it by the rebuild, and what was
/// erased with its bytes before they could be sent again does not come back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac4_what_was_erased_does_not_come_back() {
    let owner = Who::person("quillfeather", &[ADMIN]);
    let live = opened().await;
    let start = position(&live).await;
    first_part(&live).await;
    ask_for(&live, EARLY, SECRET, &[]).await;
    answers(&live, EARLY, &["delivery-acknowledged"]).await;
    let (live, middle) = copied(live).await;
    ask_for(&live, LATE, SECRET, &[]).await;
    #[derive(serde::Deserialize)]
    struct Digest {
        digest: String,
    }
    let sql = "SELECT digest FROM coordination_object WHERE instr(CAST(bytes AS TEXT), ?1)";
    let digests: Vec<Digest> = rows(&live, sql, vec![Sql::from(SECRET)]).await;
    assert_eq!(
        digests.len(),
        4,
        "two requests, each as it came and as asked"
    );
    for request in [EARLY, LATE] {
        let path = format!("requests/{request}/erase");
        let (status, told) = ask(&live, &owner, (Method::POST, &path), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{told}");
    }
    second_part(&live).await;

    let copy = common::boot_over(&middle).await;
    assert!(found_in_tables(&copy, SECRET).await > 0, "the copy has it");
    rebuild(&live, &copy, |_| false).await.unwrap();
    assert_eq!(position(&copy).await, position(&live).await);
    for cell in [&live, &copy] {
        assert_eq!(found_in_tables(cell, SECRET).await, 0);
        for Digest { digest } in &digests {
            assert_eq!(found_in_tables(cell, digest).await, 0);
        }
    }
    // The one that the copy never had is not known in it, instead of erased.
    let differ = differing(&views(&live, &start).await, &copy, &start).await;
    let late = [
        format!("asker handbacks {LATE}"),
        format!("asker request {LATE} 1"),
        format!("asker request {LATE} 2"),
    ];
    assert!(differ.iter().all(|name| late.contains(name)), "{differ:?}");
    let of = |views: &BTreeMap<String, Value>| views[&late[1]]["status"].clone();
    let (live_views, copy_views) = (views(&live, &start).await, views(&copy, &start).await);
    assert_eq!((of(&live_views), of(&copy_views)), (json!(410), json!(404)));
    copy.shutdown().await;

    // A copy from after both has nothing to bring back.
    let after_both = live.copy().await;
    let copy = common::boot_over(&after_both).await;
    rebuild(&live, &copy, |_| false).await.unwrap();
    assert_eq!(found_in_tables(&copy, SECRET).await, 0);
    assert_eq!(
        differing(&views(&live, &start).await, &copy, &start).await,
        names(&[])
    );
    copy.shutdown().await;
    live.shutdown().await;
}

/// The other checkpoint, a consumer's own: what it saw at a position, and the changes
/// after it. It shows less: a change has no text, no recipient and nothing of what was
/// found. What follows is which requests are open, at which revision, and how they stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac4_a_consumer_keeps_up_from_what_it_saw() {
    fn open(outbox: &Value) -> BTreeMap<String, Value> {
        let all = outbox["requests"].as_array().unwrap().iter();
        all.map(|one| {
            let id = one["request"]["id"].as_str().unwrap().to_owned();
            let revision = &one["request"]["revision"];
            (id, json!([revision, one["version"], one["work"]]))
        })
        .collect()
    }
    let live = opened().await;
    first_part(&live).await;
    let saw = view(&live, "asker", "outbox", "").await;
    second_part(&live).await;
    let mut state = open(&saw);
    for change in after(&live, saw["position"].as_str().unwrap())
        .await
        .unwrap()
    {
        // A report moves nothing.
        if change["version"].is_null() {
            continue;
        }
        let id = change["request"]["id"].as_str().unwrap().to_owned();
        let work = change["work"].as_str().unwrap();
        if ["resolved", "cancelled", "superseded"].contains(&work) {
            state.remove(&id);
        } else {
            let revision = &change["request"]["revision"];
            state.insert(id, json!([revision, change["version"], work]));
        }
    }
    let now = view(&live, "asker", "outbox", "").await;
    assert_eq!(state, open(&now));
    assert_ne!(state, open(&saw));
    live.shutdown().await;
}
