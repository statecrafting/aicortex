//! The coordination of an archive becomes history of another scope (spec 045 B-8, B-11,
//! C19, C20, D-46).

use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use aicortex_gate::Gate;
use aicortex_ingest::portable::import::{Destination, ImportError};
use aicortex_ingest::portable::import_coordination::import_coordination;
use aicortex_ingest::portable::import_route::{EVENT_IMPORT, routes};
use aicortex_ingest::upload::{self, Staging};
use aicortex_store::coordination_history::{MAX_HISTORY_BYTES, erasure_of};
use aicortex_store::{Authority, Eraser};

use super::*;

const IMPORT: &str = "/api/v1/scopes/project:almanac/import";
/// A number that a reader with 64-bit floats would change.
const LARGE: &str = "9007199254740993";
/// Who imports into a scope of their own.
const HEIR: &str = "heir";
const DECIDES: &[&str] = &[
    "memory.read",
    "memory.write",
    "memory.delete",
    "coordination.read",
    "coordination.write",
    "coordination.admin",
];

struct Served {
    cell: Cell,
    _files: tempfile::TempDir,
}

/// The scope of [`cell`], in which the request that is left is resolved.
async fn served() -> Served {
    let files = tempfile::tempdir().unwrap();
    let staging = Arc::new(Staging::new(files.path()));
    let mut all = routes(Arc::clone(&staging), 1);
    all.extend(upload::routes(staging));
    all.extend(aicortex_ingest::portable::route::routes());
    let cell = common::boot_routed(all).await;
    fill(&cell).await;
    let found = json!({
        "data": { "expectedVersion": 1 },
        "body": { "disposition": { "accepted": ["fixed"], "exceptions": {} } }
    });
    let body = sent("r", "request-resolved", "resolves", Some(KEPT), &found);
    // As a sender may write it: names out of order, spaces, and a large number.
    let body = body.replacen("\"event\":{", &format!("\"event\":  {{{ODD}"), 1);
    post(&cell, &format!("{REQUESTS}/{KEPT}/transitions"), "r", body).await;
    let later = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c4f";
    let rest = json!({ "body": { "content": {
        "owner": "asker", "recipients": [{ "repository": RAHI }], "subject": "later",
        "requestedResult": "some day", "deadline": 9_007_199_254_740_993_u64,
        "baseline": { "kind": "git", "repository": "https://github.com/statecrafting/rahi",
            "algorithm": "sha1", "commit": HEAD, "tree": HEAD },
        "acceptance": [{ "id": "fixed", "text": "done" }], "priority": "normal"
    } } });
    let body = sent("asker", "request-created", later, Some(later), &rest);
    assert!(body.contains(LARGE));
    post(&cell, REQUESTS, "asker", body).await;
    Served {
        cell,
        _files: files,
    }
}

impl Served {
    async fn export(&self, sub: &str) -> (Vec<u8>, Verified) {
        exported(&self.cell, &Who::person(sub, DECIDES), EXPORT).await
    }

    async fn start(&self, who: &Who, archive: &[u8], again: bool) -> (StatusCode, Json) {
        let staged = "/api/v1/uploads?scope=project&project=almanac";
        let request = self.cell.request(Method::POST, staged, Some(who));
        let answer = request.body(archive.to_vec()).send().await.unwrap();
        let staged: Json = serde_json::from_str(&answer.text().await.unwrap()).unwrap();
        let mut body = json!({ "upload_id": staged["upload_id"] });
        if again {
            body["coordination"] = json!("again");
        }
        self.json(Method::POST, IMPORT, who, Some(body)).await
    }

    async fn json(
        &self,
        method: Method,
        path: &str,
        who: &Who,
        body: Option<Json>,
    ) -> (StatusCode, Json) {
        let mut request = self.cell.request(method, path, Some(who));
        if let Some(body) = body {
            let request_type = (header::CONTENT_TYPE, "application/json");
            request = request
                .header(request_type.0, request_type.1)
                .body(body.to_string());
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Json::Null))
    }

    /// Import to the end, and return what was answered at the start and the report.
    async fn import(&self, who: &Who, archive: &[u8], again: bool) -> (Json, Json) {
        let mut events = self.cell.events.subscribe();
        let (status, started) = self.start(who, archive, again).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        loop {
            let event = tokio::time::timeout(Duration::from_secs(60), events.recv());
            let event = event.await.expect("the import ends").unwrap();
            if event.name == EVENT_IMPORT && event.data.state != "running" {
                assert_eq!(event.data.state, "completed", "{:?}", event.data);
                break;
            }
        }
        let path = format!("{IMPORT}/{}", started["archive"].as_str().unwrap());
        let (status, report) = self.json(Method::GET, &path, who, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(report["state"], "completed");
        (started, report)
    }

    async fn count(&self, table: &str, owner: &str) -> u64 {
        #[derive(serde::Deserialize)]
        struct Row {
            count: u64,
        }
        let sql = format!("SELECT COUNT(*) AS count FROM {table} WHERE scope_id = ?1");
        let id = ScopeId::of(&scope(owner));
        let handle = self.cell.store.handle();
        let rows: Vec<Row> = handle
            .query_consistent(sql, vec![Value::from(&id)])
            .await
            .unwrap();
        rows[0].count
    }

    async fn head(&self, owner: &str) -> u64 {
        #[derive(serde::Deserialize)]
        struct Row {
            seq: u64,
        }
        let sql = "SELECT seq FROM coordination_head WHERE scope_id = ?1";
        let id = ScopeId::of(&scope(owner));
        let handle = self.cell.store.handle();
        let rows: Vec<Row> = handle
            .query_consistent(sql, vec![Value::from(&id)])
            .await
            .unwrap();
        rows[0].seq
    }
}

fn heir() -> Who {
    Who::person(HEIR, DECIDES)
}

/// The bytes of each event with what is claimed of it, in an order of their own.
fn told(events: &[CoordinationEventRecord]) -> BTreeSet<(Vec<u8>, String)> {
    let kept = events.iter().filter(|event| event.original.is_some());
    kept.map(|event| {
        let original = event.original.as_ref().unwrap();
        let bytes = STANDARD.decode(&original.data).unwrap();
        let claimed = match &event.claimed {
            Some(claimed) => serde_json::to_value(claimed).unwrap(),
            None => {
                let mut said = json!({ "seq": event.seq, "by": event.by,
                    "recorded": event.recorded });
                let revision = event.request.as_ref().map(|request| request.revision);
                for (name, value) in [
                    ("client", json!(event.client)),
                    ("revision", json!(revision)),
                    ("version", json!(event.version)),
                    ("work", json!(event.work)),
                ] {
                    if !value.is_null() {
                        said[name] = value;
                    }
                }
                said
            }
        };
        (bytes, claimed.to_string())
    })
    .collect()
}

/// C19: the bytes and what is known of their origin go through two scopes unchanged, and
/// come back to the first one as what it has already.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c19_the_bytes_and_their_origin_survive_the_round() {
    let served = served().await;
    let (bytes, archive) = served.export("quillfeather").await;
    let first: Vec<CoordinationEventRecord> = records(&archive, &bytes);
    let whole = told(&first);
    for text in [ODD, LARGE, "\"event\":  {"] {
        assert!(whole.iter().any(|(data, _)| holds(data, text)), "{text}");
    }

    let (started, report) = served.import(&heir(), &bytes, false).await;
    assert_eq!(started["coordination"], "imported");
    let left_out = started["left_out"].as_object().unwrap();
    let left_out: Vec<&str> = left_out.keys().map(String::as_str).collect();
    assert_eq!(
        left_out,
        [
            "coordination_findings",
            "coordination_requests",
            "coordination_settlements"
        ]
    );
    assert_eq!(report["history"], whole.len());
    // The two events of the erased request have no bytes, nor has its erasure.
    let gone = first.len() - whole.len();
    assert_eq!(
        report["notes"],
        json!({ "erased": { "records": gone, "occurrences": gone } })
    );

    let (again, archive) = served.export(HEIR).await;
    let second: Vec<CoordinationEventRecord> = records(&archive, &again);
    assert_eq!(told(&second), whole);
    for event in &second {
        assert_eq!((event.by.as_str(), event.version), (HEIR, None));
        let original = event.original.as_ref().unwrap();
        let data = STANDARD.decode(&original.data).unwrap();
        let found = digest(&SHA256, &data);
        let found: String = found.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(original.digest, found);
    }

    // Neither archive brings anything that is here, whoever imports it.
    let events = served.count("coordination_event", "quillfeather").await;
    let owner = Who::person("quillfeather", DECIDES);
    for (who, archive) in [(&heir(), &bytes), (&owner, &again), (&owner, &bytes)] {
        let before = served.head(&who.sub).await;
        served.import(who, archive, false).await;
        assert_eq!(served.head(&who.sub).await, before, "{}", who.sub);
    }
    let kept = served.count("coordination_event", "quillfeather").await;
    assert_eq!(kept, events);
    served.cell.shutdown().await;
}

/// 045 D-50: a scope is exported and imported after the bytes of its reports are removed.
/// The archive has their lines and all that they found, and nothing else is missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_without_their_bytes_are_exported_and_not_imported() {
    let served = served().await;
    let owner = Who::person("quillfeather", DECIDES);
    let (bytes, archive) = served.export(&owner.sub).await;
    let mut before: Vec<CoordinationEventRecord> = records(&archive, &bytes);
    let findings: Vec<CoordinationFindingRecord> = records(&archive, &bytes);
    let settled: Vec<CoordinationSettlementRecord> = records(&archive, &bytes);

    let body = json!({ "before": 4_000_000_000_u64, "scope":
        { "kind": "project", "project": "almanac", "owner": "quillfeather" } });
    let path = "/api/v1/coordination/reports/remove";
    let (status, done) = served.json(Method::POST, path, &owner, Some(body)).await;
    assert_eq!((status, &done["removed"]), (StatusCode::OK, &json!(2)));

    let (bytes, archive) = served.export(&owner.sub).await;
    let after: Vec<CoordinationEventRecord> = records(&archive, &bytes);
    for event in &mut before {
        if event.kind == "source-observed" {
            assert!(event.original.take().is_some());
        }
    }
    let plain = |all: &[CoordinationEventRecord]| serde_json::to_value(all).unwrap();
    assert_eq!(plain(&after), plain(&before));
    let same: Vec<CoordinationFindingRecord> = records(&archive, &bytes);
    assert_eq!(format!("{same:?}"), format!("{findings:?}"));
    let same: Vec<CoordinationSettlementRecord> = records(&archive, &bytes);
    assert_eq!(format!("{same:?}"), format!("{settled:?}"));

    // What has no bytes is counted and left out; the rest arrives.
    let (_, report) = served.import(&heir(), &bytes, false).await;
    let whole = told(&after).len();
    let gone = after.len() - whole;
    assert_eq!(report["history"], whole);
    let none = json!({ "erased": { "records": gone, "occurrences": gone } });
    assert_eq!(report["notes"], none);
    served.cell.shutdown().await;
}

/// C20: an archive with a resolved request, senders and settled findings gives nobody
/// anything. It is shown as history, and a current owner can still ask for the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c20_history_restores_no_state_and_no_authority() {
    let served = served().await;
    let (bytes, _) = served.export("quillfeather").await;
    let (_, report) = served.import(&heir(), &bytes, false).await;
    for table in [
        "coordination_grant",
        "coordination_request",
        "coordination_delivery",
        "coordination_dependency",
        "coordination_finding",
        "coordination_settlement",
        "coordination_cursor",
        "work_claim",
    ] {
        assert_eq!(served.count(table, HEIR).await, 0, "{table}");
    }
    let of = format!("?project=almanac&owner={HEIR}&consumer=main");
    let inbox = format!("/api/v1/coordination/inbox{of}");
    for who in ["asker", "a", "r"] {
        let who = Who::person(who, DECIDES);
        let (status, _) = served.json(Method::GET, &inbox, &who, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{}", who.sub);
    }
    let (status, inbox) = served.json(Method::GET, &inbox, &heir(), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&inbox["requests"], &inbox["omitted"]),
        (&json!([]), &json!(0))
    );
    assert!(!inbox.to_string().contains("draft"), "{inbox}");

    // What happened is there to read, as history and with the archive's word apart.
    let start = inbox["position"].as_str().unwrap();
    let start = start.replacen(&format!(".{}.", report["history"]), ".0.", 1);
    let changes = format!("/api/v1/coordination/changes{of}&after={start}");
    let (status, page) = served.json(Method::GET, &changes, &heir(), None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let changes = page["changes"].as_array().unwrap();
    assert_eq!(report["history"], changes.len());
    for change in changes {
        assert_eq!(change["archived"], true);
        assert_eq!(
            (&change["by"], &change["version"]),
            (&json!(HEIR), &Json::Null)
        );
        assert_eq!(change["work"], Json::Null);
    }
    let resolved = changes
        .iter()
        .find(|change| change["kind"] == "request-resolved");
    let said = resolved.unwrap()["said"].to_string();
    assert!(
        said.contains("claimed") && said.contains("resolved"),
        "{said}"
    );

    // The same request, asked for by somebody who may now, is a request.
    for (subject, role, repository) in [("asker", "owner", ""), ("a", "recipient", RAHI)] {
        grant(&served.cell, HEIR, subject, role, repository).await;
    }
    let mut body: Json = serde_json::from_str(&{
        let events: Vec<CoordinationEventRecord> = {
            let archive = verify(&bytes[..]).unwrap();
            records(&archive, &bytes)
        };
        let first = events.iter().find(|event| event.kind == "request-created");
        let data = &first.unwrap().original.as_ref().unwrap().data;
        String::from_utf8(STANDARD.decode(data).unwrap()).unwrap()
    })
    .unwrap();
    body["scope"]["owner"] = json!(HEIR);
    body["event"]["data"]["scope"] = json!(ScopeId::of(&scope(HEIR)).as_str());
    let made = post(&served.cell, REQUESTS, "asker", body.to_string()).await;
    assert_eq!(
        (&made["work"], &made["request"]["id"]),
        (&json!("open"), &json!(KEPT))
    );
    served.cell.shutdown().await;
}

/// D-10, B-11: who may not write coordination imports the rest. What was erased here does
/// not come back, and after the erasure of the scope a person has to say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_needs_leave_and_brings_back_nothing_erased() {
    let served = served().await;
    let (bytes, archive) = served.export("quillfeather").await;
    let events: Vec<CoordinationEventRecord> = records(&archive, &bytes);
    let whole = told(&events).len() as u64;
    let writer = &["memory.read", "memory.write", "memory.delete"];
    let (started, report) = served
        .import(&Who::person(HEIR, writer), &bytes, false)
        .await;
    assert_eq!(started["coordination"], "left_out");
    assert_eq!(started["left_out"]["coordination_events"], events.len());
    assert_eq!(report["history"], Json::Null);
    assert_eq!(served.count("coordination_head", HEIR).await, 0);
    // The same archive goes on to its coordination for who may.
    let (_, report) = served.import(&heir(), &bytes, false).await;
    assert_eq!(report["history"], whole);

    // Only history tells of this request here. Its erasure reaches that.
    let kept = |events: &[CoordinationEventRecord]| {
        let of = |event: &&CoordinationEventRecord| {
            event.original.is_some() && event.request.as_ref().is_some_and(|of| of.id == KEPT)
        };
        events.iter().filter(of).count() as u64
    };
    let of_kept = kept(&events);
    assert_eq!(of_kept, 2);
    let path = format!("{REQUESTS}/{KEPT}/erase");
    let body = json!({ "scope": { "kind": "project", "project": "almanac", "owner": HEIR } });
    let (status, told) = served
        .json(Method::POST, &path, &heir(), Some(body.clone()))
        .await;
    assert_eq!(
        (status, &told["changed"]),
        (StatusCode::OK, &json!(true)),
        "{told}"
    );
    assert_eq!(
        served.count("coordination_history", HEIR).await,
        whole - of_kept
    );
    assert_eq!(
        served.count("coordination_object", HEIR).await,
        whole - of_kept
    );
    let (_, told) = served.json(Method::POST, &path, &heir(), Some(body)).await;
    assert_eq!(told["changed"], false);
    let (_, report) = served.import(&heir(), &bytes, false).await;
    assert_eq!(report["history"], whole - of_kept);
    assert_eq!(report["notes"]["erased_here"]["records"], of_kept);
    assert_eq!(
        served.count("coordination_object", HEIR).await,
        whole - of_kept
    );

    let mine = scope(HEIR);
    let authority = Authority::of(mine.owner.clone()).because("subject_request");
    let store = served.cell.store.handle();
    let now = UnixSeconds::new(1_700_000_002);
    let eraser = Eraser::new();
    let erased = eraser.erase_scope(&store, &served.cell.ledger, &mine, &authority, 100, now);
    erased.await.unwrap();
    for table in [
        "coordination_history",
        "coordination_event",
        "coordination_object",
    ] {
        assert_eq!(served.count(table, HEIR).await, 0, "{table}");
    }
    let (started, _) = served.import(&heir(), &bytes, false).await;
    assert_eq!(started["coordination"], "scope_erased");
    assert_eq!(served.count("coordination_head", HEIR).await, 0);
    let mut client = heir();
    client.scopes.retain(|scope| *scope != "coordination.admin");
    let (status, answer) = served.start(&client, &bytes, true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(answer["code"], "interactive_principal_required");
    let decisions = decided(&store).await.len();
    let (started, report) = served.import(&heir(), &bytes, true).await;
    assert_eq!(started["coordination"], "imported_again");
    assert_eq!(report["history"], whole);
    let made = decided(&store).await;
    assert_eq!(made.len(), decisions + 1);
    // The chain never gets the archive's digest, only one under a key that can go.
    let digest = started["archive"].as_str().unwrap();
    assert!(made.iter().all(|one| !one.contains(digest)), "{made:?}");
    // With nothing new there is nothing to decide.
    served.import(&heir(), &bytes, true).await;
    assert_eq!(decided(&store).await.len(), decisions + 1);
    served.cell.shutdown().await;
}

/// D-46: an erasure after the answer to an import and before its position is made stops
/// it, whatever a person said before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erasure_between_the_answer_and_the_import_stops_it() {
    let served = served().await;
    let (bytes, archive) = served.export("quillfeather").await;
    let store = served.cell.store.handle();
    let mine = scope(HEIR);
    let authority = Authority::of(mine.owner.clone()).because("subject_request");
    let now = UnixSeconds::new(1_700_000_002);
    let by = Sender {
        subject: Sub::new(HEIR),
        client: None,
        presence: Presence::Person,
    };
    let gate = Gate::standard();
    // First nothing was erased, and then a person says so of the erasure before.
    let mut last = None;
    for _ in 0..2 {
        // What the answer is made of.
        let after = erasure_of(&store, &mine).await.unwrap();
        assert_eq!(after, last);
        let erased = Eraser::new();
        let erased = erased.erase_scope(&store, &served.cell.ledger, &mine, &authority, 100, now);
        erased.await.unwrap();
        last = erasure_of(&store, &mine).await.unwrap();
        assert_ne!(after, last);
        // The import makes its position, and then comes to the coordination.
        let to = Destination {
            scope: &mine,
            principal: &by.subject,
            extractor_version: 1,
        };
        let mut file = Cursor::new(&bytes);
        import::import(&store, &gate, &archive, &mut file, to, now)
            .await
            .unwrap();
        assert_eq!(served.count("import_run", HEIR).await, 1);
        let to = (&mine, &by, after.as_deref());
        let done = import_coordination(&store, &archive, &mut file, to, now).await;
        let conflict = matches!(done, Err(ImportError::Store(Error::Conflict(_))));
        assert!(conflict, "{done:?}");
        for table in ["head", "history", "event", "object"] {
            let table = format!("coordination_{table}");
            assert_eq!(served.count(&table, HEIR).await, 0, "{table}");
        }
        assert!(decided(&store).await.is_empty());
    }
    served.cell.shutdown().await;
}

/// D-46: where nothing was erased there is nothing to decide, and the answer says no more
/// than without the word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn again_decides_nothing_where_nothing_was_erased() {
    let served = served().await;
    let (bytes, _) = served.export("quillfeather").await;
    let (started, report) = served.import(&heir(), &bytes, true).await;
    assert_eq!(started["coordination"], "imported");
    assert!(report["history"].as_u64().unwrap() > 0);
    assert!(decided(&served.cell.store.handle()).await.is_empty());
    served.cell.shutdown().await;
}

/// D-46: an import into an erased scope that stores no event leaves no Decision to have
/// imported, although it writes that it refused. The first event that is stored does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn again_with_only_refused_events_decides_nothing() {
    let served = served().await;
    let (bytes, _) = served.export("quillfeather").await;
    let store = served.cell.store.handle();
    let mine = scope(HEIR);
    let authority = Authority::of(mine.owner.clone()).because("subject_request");
    let now = UnixSeconds::new(1_700_000_002);
    let eraser = Eraser::new();
    let erased = eraser.erase_scope(&store, &served.cell.ledger, &mine, &authority, 100, now);
    erased.await.unwrap();

    let first = |events: &mut Vec<Json>| {
        events.retain(|event| event.get("original").is_some());
        events.truncate(1);
    };
    // Put together here, so that no scanner takes it for one.
    let secret = format!("ghp_{}", "x7Kq".repeat(9));
    let refused = edited(&bytes, |events| {
        first(events);
        let text = said(&events[0]).replacen("sign-in with either form", &secret, 1);
        assert!(text.contains(&secret));
        say(&mut events[0], &text);
    });
    let (started, report) = served.import(&heir(), &refused, true).await;
    assert_eq!(started["coordination"], "imported_again");
    let one = json!({ "records": 1, "occurrences": 1 });
    assert_eq!(report["notes"], json!({ "refused": one }));
    assert_eq!(report["history"], Json::Null);
    assert_eq!(served.count("coordination_history", HEIR).await, 0);
    assert_eq!(decided(&store).await, Vec::<String>::new());

    let (started, report) = served.import(&heir(), &edited(&bytes, first), true).await;
    assert_eq!(started["coordination"], "imported_again");
    assert_eq!(report["history"], 1);
    assert_eq!(decided(&store).await.len(), 1);
    served.cell.shutdown().await;
}

async fn decided(store: &StoreHandle) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Row {
        said: String,
    }
    let sql = "SELECT CAST(decision AS TEXT) AS said FROM decision_outbox
         WHERE CAST(decision AS TEXT) LIKE '%coordination.import%'";
    let rows: Vec<Row> = store.query_consistent(sql, vec![]).await.unwrap();
    rows.into_iter().map(|row| row.said).collect()
}

/// The archive with its events changed, and with a manifest that says so.
fn edited(bytes: &[u8], change: impl Fn(&mut Vec<Json>)) -> Vec<u8> {
    let hex = |bytes: &[u8]| -> String {
        let found = digest(&SHA256, bytes);
        found.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    };
    let mut files = Vec::new();
    let mut manifest = Json::Null;
    let mut count = 0;
    for entry in tar::Archive::new(bytes).entries().unwrap() {
        let mut entry = entry.unwrap();
        let path = entry.path().unwrap().to_string_lossy().into_owned();
        let mut text = Vec::new();
        entry.read_to_end(&mut text).unwrap();
        if path == "manifest.json" {
            manifest = serde_json::from_slice(&text).unwrap();
            continue;
        }
        if path.starts_with("coordination_events/") {
            let lines = String::from_utf8(text).unwrap();
            let mut events = lines
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            change(&mut events);
            text = events
                .iter()
                .flat_map(|event| format!("{event}\n").into_bytes())
                .collect();
            count = events.len();
        }
        files.push((path, text));
    }
    manifest["counts"]["coordination_events"] = json!(count);
    let mut list = String::new();
    let mut out = tar::Builder::new(Vec::new());
    for (path, text) in &files {
        let entries = manifest["files"].as_array_mut().unwrap();
        let entry = entries.iter_mut().find(|entry| entry["path"] == **path);
        let entry = entry.unwrap();
        entry["bytes"] = json!(text.len());
        entry["sha256"] = json!(hex(text));
        entry["records"] = json!(text.iter().filter(|byte| **byte == b'\n').count());
        list.push_str(&format!("{}  {path}\n", hex(text)));
    }
    manifest["content_digest"] = json!(hex(list.as_bytes()));
    files.push((
        "manifest.json".to_owned(),
        manifest.to_string().into_bytes(),
    ));
    for (path, text) in &files {
        let mut header = tar::Header::new_ustar();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        out.append_data(&mut header, path, &text[..]).unwrap();
    }
    out.into_inner().unwrap()
}

/// Put other bytes into an event, with their own digest.
fn say(event: &mut Json, bytes: &str) {
    let found = digest(&SHA256, bytes.as_bytes());
    let found: String = found.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    event["original"]["data"] = json!(STANDARD.encode(bytes));
    event["original"]["digest"] = json!(found);
    event["original"]["bytes"] = json!(bytes.len());
}

fn said(event: &Json) -> String {
    let data = event["original"]["data"].as_str().unwrap();
    String::from_utf8(STANDARD.decode(data).unwrap()).unwrap()
}

/// D-46: an archive that somebody edited is judged event by event, each is reported by
/// its place, and the gate judges it as it judges a report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edited_archive_is_judged_event_by_event() {
    let served = served().await;
    let (bytes, archive) = served.export("quillfeather").await;
    let events: Vec<CoordinationEventRecord> = records(&archive, &bytes);
    let whole = told(&events).len();
    // Put together here, so that no scanner takes it for one.
    let secret = format!("ghp_{}", "x7Kq".repeat(9));
    let forged = edited(&bytes, |events| {
        events.retain(|event| event.get("original").is_some());
        let first = events[0].clone();
        // Other bytes under one identity, and bytes that its digest does not name.
        let mut other = first.clone();
        say(&mut other, &format!("{} ", said(&first)));
        let mut wrong = first.clone();
        wrong["original"]["digest"] = json!("0".repeat(64));
        // A record that says something else than its bytes.
        let mut lies = first.clone();
        lies["kind"] = json!("request-resolved");
        let mut no_version = first.clone();
        no_version["id"] = json!("another");
        // The same event by somebody else is another event.
        let mut by_other = first.clone();
        by_other["by"] = json!("somebody");
        let mut holds_secret = first.clone();
        holds_secret["by"] = json!("somebody-else");
        let text = said(&first).replacen("sign-in with either form", &secret, 1);
        say(&mut holds_secret, &text);
        let mut no_name = first.clone();
        no_name["by"] = json!("a\nb");
        events.extend([
            other,
            wrong,
            lies,
            no_version,
            by_other,
            holds_secret,
            no_name,
            first,
        ]);
    });
    let (_, report) = served.import(&heir(), &forged, false).await;
    assert_eq!(report["history"], whole + 1);
    let one = json!({ "records": 1, "occurrences": 1 });
    let expected = json!({ "duplicate": one, "digest_mismatch": one, "refused": one,
        "malformed": { "records": 3, "occurrences": 3 } });
    assert_eq!(report["notes"], expected);
    let head = served.head(HEIR).await;
    let keys = served.count("decision_key", HEIR).await;
    assert_eq!(keys, 1);

    // Again it changes nothing, and what was refused is on record once.
    let (_, report) = served.import(&heir(), &forged, false).await;
    assert_eq!(
        (report["history"].clone(), &report["notes"]),
        (json!(whole + 1), &expected)
    );
    assert_eq!(served.head(HEIR).await, head);
    assert_eq!(served.count("decision_key", HEIR).await, keys);

    // Nothing of it counts as reported here.
    let id = ScopeId::of(&scope(HEIR));
    let store = served.cell.store.handle();
    let reports = aicortex_store::CoordinationReports::count(&store, id.as_str()).await;
    assert_eq!(reports.unwrap(), aicortex_store::ReportCount::default());

    // A scope that has as much history as it may keeps no more, until there is room.
    let one_more = edited(&bytes, |events| {
        events.retain(|event| event.get("original").is_some());
        events.truncate(1);
        events[0]["by"] = json!("one more");
    });
    let sql = "UPDATE coordination_history SET size = size + CAST(?2 AS INTEGER)
         WHERE scope_id = ?1 AND said_by = 'somebody'";
    let most = MAX_HISTORY_BYTES.to_string();
    write(&served.cell, sql, &[id.as_str(), &most]).await;
    let (_, report) = served.import(&heir(), &one_more, false).await;
    assert_eq!(report["notes"], json!({ "over_limit": one }));
    assert_eq!(report["history"], Json::Null);
    write(&served.cell, sql, &[id.as_str(), &format!("-{most}")]).await;
    let (_, report) = served.import(&heir(), &one_more, false).await;
    assert_eq!(
        (&report["notes"], &report["history"]),
        (&json!({}), &json!(1))
    );
    served.cell.shutdown().await;
}
