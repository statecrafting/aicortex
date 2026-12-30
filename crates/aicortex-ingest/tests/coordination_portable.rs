//! The coordination of a scope in an archive (spec 045 B-11, D-10, D-44).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

#[path = "../../aicortex-api/tests/common/mod.rs"]
mod common;
#[path = "coordination_portable/importing.rs"]
mod importing;

use std::collections::BTreeSet;
use std::io::{Cursor, Read as _};

use aicortex_ingest::portable::read::{Position, Record, Verified, verify};
use aicortex_ingest::portable::{
    ArchiveSink, CoordinationEventRecord, CoordinationFindingRecord, CoordinationRequestRecord,
    CoordinationSettlementRecord, ExportOptions, FORMAT, export, import,
};
use aicortex_store::coordination_erasure::CoordinationEraser;
use aicortex_store::{Presence, ScopeId, Sender};
use aicortex_types::{ProjectKey, RequestId, Scope};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use common::{Cell, Who};
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use reqwest::{Method, StatusCode, header};
use ring::digest::{SHA256, digest};
use serde_json::{Value as Json, json};

const EXPORT: &str = "/api/v1/scopes/project:almanac/export";
const REQUESTS: &str = "/api/v1/coordination/requests";
const RAHI: &str = "github.com/statecrafting/rahi";
const HEAD: &str = "cf2907b633ab7b09b345c734e2678b1c36faf355";
const KEPT: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c4d";
const GONE: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c4e";
/// What an archive must never hold, in any encoding.
const ERASED: &str = "a passing vellichor";
/// An attribute out of order, with spaces that no writer would put there.
const ODD: &str = "\"zlarge\"  :   2147483647 ,";

fn scope(owner: &str) -> Scope {
    Scope::project(Sub::new(owner), ProjectKey::new("almanac").unwrap())
}

async fn write(cell: &Cell, sql: &'static str, with: &[&str]) {
    let with = with.iter().map(|text| Value::from(*text)).collect();
    let statement = Statement::with_params(sql, with);
    cell.store.handle().txn(vec![statement]).await.unwrap();
}

async fn grant(cell: &Cell, owner: &str, subject: &str, role: &str, repository: &str) {
    let sql = "INSERT INTO coordination_grant (scope_id, subject, client, role, repository,
             may_cancel, granted_by, granted) VALUES (?1, ?2, '', ?3, ?4, 0, ?2, 1)";
    let id = ScopeId::of(&scope(owner));
    write(cell, sql, &[id.as_str(), subject, role, repository]).await;
}

async fn open(cell: &Cell, owner: &str) {
    let sql = "INSERT INTO coordination_head (scope_id, epoch, seq) VALUES (?1, 'first', 0)";
    write(cell, sql, &[ScopeId::of(&scope(owner)).as_str()]).await;
}

/// The text of a body: the event of `kind` that `by` sends, and `rest`.
fn sent(by: &str, kind: &str, id: &str, about: Option<&str>, rest: &Json) -> String {
    let mut data = json!({
        "kind": kind, "scope": ScopeId::of(&scope("quillfeather")).as_str(),
        "conversation": "slash", "producer": { "name": "statecraft-cli", "version": "0.5.0" },
        "actor": by, "observedAt": 1_699_999_990
    });
    if let Some(request) = about {
        data["request"] = json!({ "id": request, "revision": 1 });
    }
    for (name, value) in rest["data"].as_object().into_iter().flatten() {
        data[name] = value.clone();
    }
    let mut body = json!({
        "scope": { "kind": "project", "project": "almanac", "owner": "quillfeather" },
        "event": {
            "specversion": "1.0", "id": id, "source": "urn:test:cli",
            "type": format!("aicortex.coordination.{kind}.v1"),
            "dataschema": "urn:aicortex:coordination:1", "data": data
        }
    });
    for (name, value) in rest["body"].as_object().into_iter().flatten() {
        body[name] = value.clone();
    }
    body.to_string()
}

async fn post(cell: &Cell, path: &str, by: &str, body: String) -> Json {
    let who = Who::person(by, &["coordination.write"]);
    let request = cell.request(Method::POST, path, Some(&who));
    let request = request.header(header::CONTENT_TYPE, "application/json");
    let response = request.body(body).send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    let wanted = if path.ends_with("/transitions") {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    assert_eq!(status, wanted, "{text}");
    serde_json::from_str(&text).unwrap()
}

async fn ask_for(cell: &Cell, id: &str, wanted: &str) {
    let rest = json!({ "body": { "content": {
        "owner": "asker", "recipients": [{ "repository": RAHI }],
        "subject": "the trailing slash", "requestedResult": wanted,
        "baseline": { "kind": "git", "repository": "https://github.com/statecrafting/rahi",
            "algorithm": "sha1", "commit": HEAD, "tree": HEAD },
        "acceptance": [{ "id": "fixed", "text": "both forms sign in" }], "priority": "normal"
    } } });
    let body = sent("asker", "request-created", id, Some(id), &rest);
    post(cell, REQUESTS, "asker", body).await;
}

/// Report that a spec has `value`, and return the report's number.
async fn report(cell: &Cell, by: &str, value: &str) -> Json {
    let evidence = json!([{ "kind": "uncommitted", "checkout": "run-1",
        "repository": "https://github.com/statecrafting/rahi" }]);
    let rest = json!({
        "data": { "evidence": evidence },
        "body": { "findings": [{
            "subject": { "host": "github.com", "repository": "R_1", "object": "spec", "id": "045" },
            "aspect": "spec-status", "value": value, "commit": HEAD
        }] }
    });
    let body = sent(by, "source-observed", &format!("seen-by-{by}"), None, &rest);
    let body = body.replacen("\"event\":{", &format!("\"event\":{{{ODD}"), 1);
    post(cell, "/api/v1/coordination/ingest", by, body).await
}

/// A scope of `quillfeather` with two requests, of which one is erased, two reports that
/// disagree, and the settlement of that.
async fn cell() -> Cell {
    let cell = common::boot_routed(aicortex_ingest::portable::route::routes()).await;
    fill(&cell).await;
    cell
}

async fn fill(cell: &Cell) {
    open(cell, "quillfeather").await;
    for (subject, role, repository) in [
        ("asker", "owner", ""),
        ("a", "recipient", RAHI),
        ("r", "resolver", ""),
    ] {
        grant(cell, "quillfeather", subject, role, repository).await;
    }
    ask_for(cell, KEPT, "sign-in with either form").await;
    ask_for(cell, GONE, ERASED).await;
    let erased = erase(&cell.store.handle(), GONE).await;
    assert!(erased.is_ok());

    report(cell, "a", "draft").await;
    report(cell, "r", "approved").await;
    let evidence = json!([{ "kind": "uncommitted", "checkout": "run-1",
        "repository": "https://github.com/statecrafting/rahi" }]);
    let rest = json!({
        "data": { "evidence": evidence,
            "supersedes": [{ "source": "urn:test:cli", "id": "seen-by-a" }] },
        "body": {
            "subject": { "host": "github.com", "repository": "R_1", "object": "spec", "id": "045" },
            "aspect": "spec-status", "commit": HEAD, "keep": seen(cell, "r").await,
            "saw": [seen(cell, "a").await, seen(cell, "r").await], "reason": "the file says so"
        }
    });
    let body = sent("r", "observation-corrected", "settles", None, &rest);
    post(cell, "/api/v1/coordination/findings/settle", "r", body).await;
}

/// The number of the report that `by` made.
async fn seen(cell: &Cell, by: &str) -> u64 {
    #[derive(serde::Deserialize)]
    struct Row {
        seq: u64,
    }
    let sql = "SELECT seq FROM coordination_event WHERE event_id = ?1";
    let with = vec![Value::from(format!("seen-by-{by}"))];
    let handle = cell.store.handle();
    let rows: Vec<Row> = handle.query_consistent(sql, with).await.unwrap();
    rows[0].seq
}

async fn erase(store: &StoreHandle, request: &str) -> Result<(), Error> {
    let by = Sender {
        subject: Sub::new("quillfeather"),
        client: None,
        presence: Presence::Person,
    };
    let id = RequestId::new(request).unwrap();
    let now = UnixSeconds::new(1_700_000_000);
    CoordinationEraser::erase(store, &scope("quillfeather"), &by, &id, now)
        .await
        .map(drop)
}

async fn exported(cell: &Cell, who: &Who, path: &str) -> (Vec<u8>, Verified) {
    let response = cell.request(Method::POST, path, Some(who)).send().await;
    let response = response.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.bytes().await.unwrap().to_vec();
    let archive = verify(&bytes[..]).unwrap();
    (bytes, archive)
}

fn records<T: Record>(archive: &Verified, bytes: &[u8]) -> Vec<T> {
    archive
        .records::<T, _>(Cursor::new(bytes), Position::default())
        .map(|item| item.unwrap().1)
        .collect()
}

fn holds(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|part| part == text.as_bytes())
}

/// C26: the section is there for whoever may read all of the coordination, and what is
/// exported for anybody else says nothing of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c26_the_section_is_there_only_for_who_may_read_all_of_it() {
    let cell = cell().await;
    let both = &["memory.read", "coordination.read"];
    let decides = &["memory.read", "coordination.read", "coordination.admin"];
    let owner = Who::person("quillfeather", decides);
    // Neither a client that acts as itself nor one that was signed in sees a scope as
    // its owner does.
    open(&cell, "backup").await;
    let service = Who::service("backup", both);
    for (who, path) in [
        (&Who::person("quillfeather", &["memory.read"]), EXPORT),
        (
            &Who::person("quillfeather", &["memory.read", "coordination.admin"]),
            EXPORT,
        ),
        (&Who::person("quillfeather", both), EXPORT),
        (&owner, "/api/v1/scopes/personal/export"),
        (&service, EXPORT),
        (&Who::person("asker", both), EXPORT),
        (&Who::person("r", both), EXPORT),
    ] {
        let (bytes, archive) = exported(&cell, who, path).await;
        assert!(!holds(&bytes, "coordination"), "{} {path}", who.sub);
        assert_eq!(archive.manifest().coordination, None);
        assert_eq!(archive.manifest().counts["memories"], 0);
    }
    grant(&cell, "backup", "backup", "resolver", "").await;
    for who in [&service, &owner] {
        let (_, archive) = exported(&cell, who, EXPORT).await;
        let section = archive.manifest().coordination.as_ref();
        assert_eq!(section.unwrap().version, "1.1", "{}", who.sub);
    }
    cell.shutdown().await;
}

/// B-8, D-8, D-44: the bytes are those that arrived, and nothing that was erased or that
/// lets anybody do anything is in the section.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_section_holds_the_history_and_no_more() {
    let cell = cell().await;
    let scopes = &["memory.read", "coordination.read", "coordination.admin"];
    let owner = Who::person("quillfeather", scopes);
    let (bytes, archive) = exported(&cell, &owner, EXPORT).await;
    let requests: Vec<CoordinationRequestRecord> = records(&archive, &bytes);
    let events: Vec<CoordinationEventRecord> = records(&archive, &bytes);
    let findings: Vec<CoordinationFindingRecord> = records(&archive, &bytes);
    let settled: Vec<CoordinationSettlementRecord> = records(&archive, &bytes);

    let [kept, gone] = &requests[..] else {
        panic!("{requests:?}");
    };
    assert_eq!((kept.id.as_str(), kept.work.as_str()), (KEPT, "open"));
    let wanted = &kept.content.as_ref().unwrap()["requestedResult"];
    assert_eq!(wanted, "sign-in with either form");
    assert_eq!((gone.id.as_str(), gone.work.as_str()), (GONE, "cancelled"));
    assert!(gone.erased && gone.content.is_none() && gone.resolution.is_none());

    let sequence: Vec<u64> = events.iter().map(|event| event.seq).collect();
    assert!(sequence.is_sorted_by(|a, b| a < b), "{sequence:?}");
    for event in &events {
        let of_gone = event.request.as_ref().is_some_and(|of| of.id == GONE);
        assert_eq!(event.original.is_none(), of_gone, "{event:?}");
        let Some(original) = &event.original else {
            continue;
        };
        let data = STANDARD.decode(&original.data).unwrap();
        let found = digest(&SHA256, &data);
        let found: String = found.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(original.digest, found);
        assert_eq!(original.bytes, data.len() as u64);
        let names = [&original.form, &original.encoding, &original.algorithm];
        assert_eq!(names, ["original", "base64", "sha256"]);
        assert_eq!(holds(&data, ODD), event.kind == "source-observed");
        assert!(!holds(&data, ERASED));
    }

    let (a, r) = (seen(&cell, "a").await, seen(&cell, "r").await);
    let stands: Vec<_> = findings.iter().map(|one| (one.report, one.place)).collect();
    assert_eq!(stands, [(a, 0), (r, 0)]);
    assert_eq!(findings[0].finding["value"], "draft");
    let decided: Vec<_> = settled.iter().map(|one| (one.report, one.kept)).collect();
    assert_eq!(decided, [(a, false), (r, true)]);
    assert_eq!(settled[0].reason, "the file says so");
    assert!(events.iter().any(|event| event.seq == settled[0].seq));

    // No table that lets anybody do anything, and no text that was erased.
    for word in [ERASED, "grant", "cursor", "epoch", "delivery", "may_cancel"] {
        assert!(!holds(&bytes, word), "{word}");
    }
    let mut tar = tar::Archive::new(&bytes[..]);
    let mut used = BTreeSet::new();
    for entry in tar.entries().unwrap() {
        let mut entry = entry.unwrap();
        let path = entry.path().unwrap().to_string_lossy().into_owned();
        let Some((kind, _)) = path.split_once('/') else {
            continue;
        };
        assert!(FORMAT.contains(&format!("## {kind}\n")), "{kind}");
        let mut text = String::new();
        entry.read_to_string(&mut text).unwrap();
        for line in text.lines() {
            let record: Json = serde_json::from_str(line).unwrap();
            used.extend(record.as_object().unwrap().keys().cloned());
        }
    }
    for name in used {
        assert!(FORMAT.contains(&format!("`{name}`")), "{name}");
    }
    // An import counts what it does not read.
    let left_out = import::left_out(&archive);
    let counts: Vec<u64> = left_out.values().copied().collect();
    let written = [settled.len(), findings.len(), events.len(), requests.len()];
    assert_eq!(counts, written.map(|count| count as u64));
    cell.shutdown().await;
}

/// A sink that erases a request once the export has begun to write.
struct ErasingSink {
    store: StoreHandle,
    victim: Option<&'static str>,
    bytes: Vec<u8>,
}

impl ArchiveSink for ErasingSink {
    fn write(
        &mut self,
        bytes: Vec<u8>,
    ) -> aicortex_ingest::adapter::BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.bytes.extend(bytes);
            match self.victim.take() {
                Some(victim) => erase(&self.store, victim).await,
                None => Ok(()),
            }
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erasure_in_the_coordination_fails_an_export_that_has_it() {
    let cell = cell().await;
    let store = cell.store.handle();
    for (coordination, victim) in [(true, None), (true, Some(KEPT)), (false, None)] {
        let options = ExportOptions {
            coordination,
            part_bytes: 1,
            ..ExportOptions::default()
        };
        let mut sink = ErasingSink {
            store: store.clone(),
            victim,
            bytes: Vec::new(),
        };
        let now = UnixSeconds::new(1_700_000_001);
        let done = export(&store, &scope("quillfeather"), &options, now, &mut sink).await;
        let refused = matches!(done, Err(Error::Conflict(_)));
        assert_eq!(refused, victim.is_some(), "{done:?}");
        assert_eq!(holds(&sink.bytes, "manifest.json"), !refused);
    }
    cell.shutdown().await;
}

/// B-11, C14: what a report found about a request leaves the archive with the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_found_about_an_erased_request_is_not_in_the_archive() {
    const NAMED: &str = "vellichor-7";
    let cell = common::boot_routed(aicortex_ingest::portable::route::routes()).await;
    open(&cell, "quillfeather").await;
    grant(&cell, "quillfeather", "asker", "owner", "").await;
    grant(&cell, "quillfeather", "a", "recipient", RAHI).await;
    ask_for(&cell, GONE, "sign-in with either form").await;
    let rest = json!({
        "data": { "evidence": [{ "kind": "uncommitted", "checkout": "run-1",
            "repository": "https://github.com/statecrafting/rahi" }] },
        "body": { "findings": [{
            "subject": { "host": "github.com", "repository": "R_1", "object": "spec", "id": NAMED },
            "aspect": "spec-status", "value": "draft", "commit": HEAD
        }] }
    });
    let body = sent("a", "source-observed", "seen-by-a", Some(GONE), &rest);
    post(&cell, "/api/v1/coordination/ingest", "a", body).await;

    let scopes = &["memory.read", "coordination.read", "coordination.admin"];
    let owner = Who::person("quillfeather", scopes);
    for erased in [false, true] {
        if erased {
            erase(&cell.store.handle(), GONE).await.unwrap();
        }
        let (bytes, archive) = exported(&cell, &owner, EXPORT).await;
        let findings: Vec<CoordinationFindingRecord> = records(&archive, &bytes);
        assert_eq!(findings.is_empty(), erased, "{findings:?}");
        assert_eq!(holds(&bytes, NAMED), !erased);
        let events: Vec<CoordinationEventRecord> = records(&archive, &bytes);
        assert!(
            events
                .iter()
                .all(|event| event.original.is_none() == erased)
        );
    }
    cell.shutdown().await;
}
