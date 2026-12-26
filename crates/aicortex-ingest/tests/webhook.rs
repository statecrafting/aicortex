//! Signed live capture through the real edge and write gate (032 FR-001 to FR-005).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
#[path = "../../aicortex-api/tests/common/mod.rs"]
mod common;
#[path = "common/mod.rs"]
mod fixture;

use aicortex_ingest::webhook::{Webhooks, verify::MAX_BYTES};
use aicortex_store::{WebhookRepo, webhook_tables::hex};
use aicortex_types::{Memory, Scope, TrustClass};
use rahi_kernel::{Kernel, Manifest, Secrets};
use rahi_types::{Sub, UnixSeconds};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const SECRET: &str = "a-slack-signing-secret-for-tests";
const NOW: u64 = 1_900_000_000;

struct Test {
    cell: common::Cell,
    secrets: fixture::Node,
    hooks: Webhooks,
    time: Arc<AtomicU64>,
}
impl Test {
    async fn boot() -> Self {
        let manifest =
            Manifest::parse(include_str!("../../../apps/aicortex/manifest.toml")).unwrap();
        let secrets = fixture::node_for(&manifest).await;
        let kernel = Kernel::boot(manifest, secrets.handle(), secrets.ledger.clone())
            .await
            .unwrap();
        let time = Arc::new(AtomicU64::new(NOW));
        let clock = time.clone();
        let hooks = Webhooks::new(Secrets::new(Arc::new(|_: &str| Some(SECRET.to_owned()))))
            .with_clock(Arc::new(move || {
                UnixSeconds::new(clock.load(Ordering::Relaxed))
            }));
        let (slack, browser) = hooks.signed_routes();
        let cell = common::boot_mounting_routed(
            None,
            Box::new(move |api| {
                let state = rahi_edge::AppState::new(
                    kernel,
                    api.app.store().clone(),
                    api.app.ledger().clone(),
                    api.app.config().clone(),
                );
                let api = aicortex_api::Api::new(state);
                common::Extra {
                    router: aicortex_api::signed_webhooks_router(api, slack, browser),
                    bearer: aicortex_api::bearer_routes(),
                }
            }),
            hooks.routes(),
        )
        .await;
        Self {
            cell,
            secrets,
            hooks,
            time,
        }
    }
    async fn close(self) {
        self.cell.shutdown().await;
        self.secrets.shutdown().await;
    }
    async fn api(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let who = common::Who::person("alice", &["memory.read", "memory.write"]);
        response(
            self.cell
                .request(method, path, Some(&who))
                .json(&body)
                .send()
                .await
                .unwrap(),
        )
        .await
    }
    async fn code(&self) -> String {
        let (status, value) = self
            .api(
                Method::POST,
                "/api/v1/webhooks/links",
                json!({"platform":"slack"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value["code"].as_str().unwrap().to_owned()
    }
    async fn link(&self) {
        let code = self.code().await;
        let (status, ack) = self
            .slack(
                &format!("command=%2Faicortex&team_id=T&user_id=U&text=link+{code}"),
                NOW,
                SECRET,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{ack}");
        assert_eq!(ack["state"], "linked");
    }
    async fn slack(&self, body: &str, at: u64, secret: &str) -> (StatusCode, Value) {
        response(
            self.cell
                .request(Method::POST, "/api/v1/webhooks/slack", None)
                .header("X-Slack-Request-Timestamp", at)
                .header("X-Slack-Signature", sign("v0", at, body, secret.as_bytes()))
                .body(body.to_owned())
                .send()
                .await
                .unwrap(),
        )
        .await
    }
    async fn key(&self) -> (String, Vec<u8>) {
        let (status, value) = self
            .api(Method::POST, "/api/v1/webhooks/browser/keys", json!({}))
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        (
            value["binding"].as_str().unwrap().into(),
            aicortex_store::webhook_tables::unhex(value["key"].as_str().unwrap()).unwrap(),
        )
    }
    async fn browser(&self, binding: &str, key: &[u8], body: &Value) -> (StatusCode, Value) {
        let body = body.to_string();
        response(
            self.cell
                .request(Method::POST, "/api/v1/webhooks/browser", None)
                .header("X-Aicortex-Binding", binding)
                .header("X-Aicortex-Timestamp", NOW)
                .header("X-Aicortex-Signature", sign("v1", NOW, &body, key))
                .body(body)
                .send()
                .await
                .unwrap(),
        )
        .await
    }
    async fn memories(&self) -> Vec<Memory> {
        #[derive(serde::Deserialize)]
        struct Row {
            record: String,
        }
        let rows: Vec<Row> = self
            .cell
            .store
            .handle()
            .query_consistent(
                "SELECT record FROM memory WHERE scope_id = ?1",
                vec![rahi_store::Value::from(&aicortex_store::ScopeId::of(
                    &scope(),
                ))],
            )
            .await
            .unwrap();
        rows.into_iter()
            .map(|r| serde_json::from_str(&r.record).unwrap())
            .collect()
    }
}
fn scope() -> Scope {
    Scope::personal(Sub::new("alice"))
}
fn sign(version: &str, at: u64, body: &str, secret: &[u8]) -> String {
    let mac = ring::hmac::sign(
        &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret),
        format!("{version}:{at}:{body}").as_bytes(),
    );
    format!("{version}={}", hex(mac.as_ref()))
}
async fn response(response: reqwest::Response) -> (StatusCode, Value) {
    let status = response.status();
    let text = response.text().await.unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}
fn clip() -> Value {
    json!({"selection":"selected secret passage about the project", "url":"https://example.org/private", "title":"Private page title", "captured_at": NOW})
}
fn form(text: &str) -> String {
    format!("command=%2Faicortex&team_id=T&user_id=U&channel_id=C&text={text}")
}
fn encode(text: &str) -> String {
    text.bytes().map(|b| format!("%{b:02X}")).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_tampered_stale_and_replayed_signatures_write_nothing() {
    let test = Test::boot().await;
    let body = form("a genuine note");
    assert_eq!(
        test.slack(&body, NOW, "wrong").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        test.slack(&body, NOW - 301, SECRET).await.0,
        StatusCode::UNAUTHORIZED
    );
    test.time.store(NOW + 301, Ordering::Relaxed);
    assert_eq!(
        test.slack(&body, NOW, SECRET).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(test.hooks.budget.signature_failures(), 3);
    assert_eq!(test.cell.rows("memory").await, 0);
    test.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_link_once_expiry_and_visible_unbound_attempts() {
    let test = Test::boot().await;
    let code = test.code().await;
    let link = form(&format!("link+{code}"));
    assert_eq!(test.slack(&link, NOW, SECRET).await.1["state"], "linked");
    assert_eq!(
        test.slack(&link, NOW, SECRET).await.0,
        StatusCode::BAD_REQUEST
    );
    let expired = test.code().await;
    test.time.store(NOW + 601, Ordering::Relaxed);
    assert_eq!(
        test.slack(&form(&format!("link+{expired}")), NOW + 601, SECRET)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let body = form("unbound text").replace("user_id=U", "user_id=OTHER");
    assert_eq!(
        test.slack(&body, NOW + 601, SECRET).await.1["state"],
        "unbound"
    );
    let (_, listing) = test
        .api(Method::GET, "/api/v1/webhooks/bindings", Value::Null)
        .await;
    assert_eq!(listing["bindings"].as_array().unwrap().len(), 1);
    assert_eq!(listing["attempts"][0]["attempts"], 1);
    assert_eq!(test.cell.rows("memory").await, 0);
    test.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_own_assertions_active_forwarded_public_quarantined() {
    let test = Test::boot().await;
    test.link().await;
    let own = test
        .slack(&form("My own statement about the meeting"), NOW, SECRET)
        .await;
    assert_eq!(own.0, StatusCode::OK, "{}", own.1);
    assert_eq!(own.1["state"], "admitted");
    let payload = json!({"type":"message_action","team":{"id":"T"},"user":{"id":"U"},
        "channel":{"id":"C"},"message":{"text":"Another person's message about the release","user":"OTHER","ts":"123.45"}});
    let forwarded = test
        .slack(
            &format!("payload={}", encode(&payload.to_string())),
            NOW,
            SECRET,
        )
        .await;
    assert_eq!(forwarded.0, StatusCode::OK, "{}", forwarded.1);
    assert_eq!(forwarded.1["state"], "quarantined");
    let memories = test.memories().await;
    assert_eq!(memories.len(), 2);
    assert!(
        memories
            .iter()
            .any(|m| m.status.label() == "active" && m.trust == TrustClass::Assertion)
    );
    assert!(memories.iter().any(|m| m.status.label() == "quarantined"));
    test.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_a_bot_message_is_someone_else_and_lands_quarantined() {
    let test = Test::boot().await;
    test.link().await;
    let payload = json!({"type":"message_action","team":{"id":"T"},"user":{"id":"U"},
        "channel":{"id":"C"},"message":{"text":"A bot's message about the release",
        "subtype":"bot_message","bot_id":"B1","ts":"123.47"}});
    let (status, body) = test
        .slack(
            &format!("payload={}", encode(&payload.to_string())),
            NOW,
            SECRET,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "quarantined");
    test.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr004_browser_closed_schema_signature_isolation_and_erasure() {
    let test = Test::boot().await;
    let (binding, key) = test.key().await;
    let (other, _) = test.key().await;
    let mut extra = clip();
    extra["extra"] = json!("do not import");
    assert_eq!(
        test.browser(&binding, &key, &extra).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        test.api(Method::POST, "/api/v1/clips", extra).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        test.browser(&other, &key, &clip()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(test.cell.rows("memory").await, 0);
    let (status, ack) = test.browser(&binding, &key, &clip()).await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(ack["state"], "quarantined");
    assert_eq!(
        test.api(Method::POST, "/api/v1/clips", clip()).await.1["state"],
        "merged"
    );
    test.code().await;
    aicortex_store::Eraser::new()
        .erase_scope(
            &test.cell.store.handle(),
            &test.cell.ledger,
            &scope(),
            &aicortex_store::Authority::of(Sub::new("alice")),
            100,
            UnixSeconds::new(NOW + 1),
        )
        .await
        .unwrap();
    for table in [
        "webhook_binding",
        "webhook_link",
        "webhook_key",
        "webhook_attempt",
    ] {
        assert_eq!(test.cell.rows(table).await, 0, "{table}");
    }
    assert_eq!(
        test.browser(&binding, &key, &clip()).await.0,
        StatusCode::UNAUTHORIZED
    );
    test.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_acknowledgements_never_echo_content_and_limits_precede_parsing() {
    let test = Test::boot().await;
    let (binding, key) = test.key().await;
    let (_, ack) = test.browser(&binding, &key, &clip()).await;
    for value in [
        "selected secret passage",
        "Private page title",
        "https://example.org/private",
    ] {
        assert!(!ack.to_string().contains(value));
    }
    assert_eq!(ack.as_object().unwrap().len(), 2);
    assert_eq!(
        test.slack(&"!".repeat(MAX_BYTES + 1), NOW, "wrong").await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    for _ in 0..30 {
        let _ = test.slack(&form("unbound sample"), NOW, SECRET).await;
    }
    assert_eq!(
        test.slack(&form("unbound sample"), NOW, SECRET).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        WebhookRepo::list(&test.cell.store.handle(), &scope())
            .await
            .unwrap()
            .len(),
        1
    );
    test.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d2_the_binding_guard_refuses_a_write_through_a_revoked_binding() {
    let test = Test::boot().await;
    test.link().await;
    let store = test.cell.store.handle();
    let binding = WebhookRepo::list(&store, &scope()).await.unwrap().remove(0);
    let attempts = [("U2".to_owned(), 1)];
    WebhookRepo::attach_attempts(&store, &binding, &attempts)
        .await
        .expect("a live binding passes the guard");
    WebhookRepo::delete(&store, &scope(), &binding.id)
        .await
        .unwrap();
    assert!(
        WebhookRepo::attach_attempts(&store, &binding, &attempts)
            .await
            .is_err(),
        "a write staged behind a revoked binding's guard must abort its transaction"
    );
    assert!(
        WebhookRepo::attempts(&store, &scope())
            .await
            .unwrap()
            .is_empty()
    );
    test.close().await;
}

/// Seed an owner assertion with a title so an outside title cannot replace it (032 D-6).
async fn asserted(test: &Test, text: &str) -> Memory {
    let (status, result) = test
        .api(
            Method::POST,
            "/api/v1/capture",
            json!({
                "candidates": [{"kind":"observation", "text":text, "title":"Owner's title"}]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["results"][0]["verdict"], "admit");
    test.memories().await.into_iter().next().unwrap()
}

async fn unchanged_merge(test: &Test, before: &Memory, ack: &Value) {
    assert_eq!(ack["state"], "merged");
    assert_eq!(ack["id"], before.id.to_string());
    let memories = test.memories().await;
    assert_eq!(memories.len(), 1, "no quarantined row was added");
    let after = &memories[0];
    assert_eq!(after.id, before.id);
    assert_eq!(after.status.label(), "active");
    assert_eq!(after.body.text, before.body.text);
    assert_eq!(after.body.title, before.body.title);
    assert_eq!(after.body.media, before.body.media);
    assert_eq!(test.cell.rows("decision_ref").await, 0);
    assert_eq!(test.cell.rows("decision_key").await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_forwarded_duplicate_merges_without_changing_active_body() {
    let test = Test::boot().await;
    test.link().await;
    let text = "The release meeting is scheduled for Thursday";
    let before = asserted(&test, text).await;
    let payload = json!({"type":"message_action","team":{"id":"T"},"user":{"id":"U"},
        "channel":{"id":"C"},"message":{"text":text,"user":"OTHER","ts":"123.46"}});
    let (status, forwarded) = test
        .slack(
            &format!("payload={}", encode(&payload.to_string())),
            NOW,
            SECRET,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{forwarded}");
    unchanged_merge(&test, &before, &forwarded).await;
    test.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_browser_duplicate_merges_without_changing_active_body() {
    let test = Test::boot().await;
    let clip = clip();
    let before = asserted(&test, clip["selection"].as_str().unwrap()).await;
    let (binding, key) = test.key().await;
    let (status, signed) = test.browser(&binding, &key, &clip).await;
    assert_eq!(status, StatusCode::OK, "{signed}");
    unchanged_merge(&test, &before, &signed).await;
    let (status, oauth) = test.api(Method::POST, "/api/v1/clips", clip).await;
    assert_eq!(status, StatusCode::OK, "{oauth}");
    unchanged_merge(&test, &before, &oauth).await;
    test.close().await;
}

/// A signed Slack request carrying `payload`.
fn shortcut(payload: &Value) -> String {
    format!("payload={}", encode(&payload.to_string()))
}

/// The state of an acknowledged request: the status is checked, too.
fn state((status, ack): (StatusCode, Value)) -> String {
    assert_eq!(status, StatusCode::OK, "{ack}");
    ack["state"].as_str().unwrap().to_owned()
}

/// B-1, D-3: the replay window is 300 seconds on both sides of the clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_a_timestamp_ahead_of_the_clock_is_refused_like_a_stale_one() {
    let test = Test::boot().await;
    test.link().await;
    for at in [NOW - 301, NOW + 301] {
        let (status, _) = test
            .slack(&form("a note out of the window"), at, SECRET)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{at}");
    }
    assert_eq!(test.cell.rows("memory").await, 0);
    for (at, text) in [
        (NOW - 300, "The oldest note that counts"),
        (NOW + 300, "The newest note that counts"),
    ] {
        let (status, ack) = test.slack(&form(text), at, SECRET).await;
        assert_eq!(status, StatusCode::OK, "{at}: {ack}");
        assert_eq!(ack["state"], "admitted");
    }
    test.close().await;
}

/// B-3: only a message shortcut and this app's command capture anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_another_interaction_or_command_captures_nothing() {
    let test = Test::boot().await;
    test.link().await;
    let payload = |kind: &str| {
        shortcut(
            &json!({"type":kind,"team":{"id":"T"},"user":{"id":"U"},"channel":{"id":"C"},
            "message":{"text":"The release is on Monday","user":"U","ts":"123.45"}}),
        )
    };
    let command = form("The release is on Monday").replace("%2Faicortex", "%2Fother");
    for body in [
        payload("block_actions"),
        payload("shortcut"),
        payload("event_callback"),
        command,
    ] {
        let (status, _) = test.slack(&body, NOW, SECRET).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(test.cell.rows("memory").await, 0);
    let own = test.slack(&payload("message_action"), NOW, SECRET).await;
    assert_eq!(state(own), "admitted", "the owner's own message");
    test.close().await;
}

/// B-2, D-7: attempts made before anyone linked the workspace become visible to
/// the first scope that does, and no other workspace's do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_attempts_before_the_first_link_are_shown_to_who_links() {
    let test = Test::boot().await;
    let early = form("an early note").replace("user_id=U", "user_id=EARLY");
    for _ in 0..2 {
        assert_eq!(state(test.slack(&early, NOW, SECRET).await), "unbound");
    }
    let elsewhere = early.replace("team_id=T", "team_id=ELSEWHERE");
    assert_eq!(state(test.slack(&elsewhere, NOW, SECRET).await), "unbound");
    test.link().await;
    let (status, listing) = test
        .api(Method::GET, "/api/v1/webhooks/bindings", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    assert_eq!(
        listing["attempts"],
        json!([{"workspace":"T","external_user":"EARLY","attempts":2}])
    );
    assert_eq!(test.cell.rows("memory").await, 0);
    test.close().await;
}

/// B-4, D-6: who wrote it, and where it came from, are in the provenance. The
/// body holds the text alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_a_capture_records_its_author_and_its_origin() {
    let test = Test::boot().await;
    test.link().await;
    let own = test.slack(&form("My own note"), NOW, SECRET).await;
    assert_eq!(state(own), "admitted");
    let theirs = test
        .slack(
            &shortcut(&json!({"type":"message_action","team":{"id":"T"},"user":{"id":"U"},
                "channel":{"id":"C"},"message":{"text":"A note by someone else","user":"OTHER","ts":"123.45"}})),
            NOW,
            SECRET,
        )
        .await;
    assert_eq!(state(theirs), "quarantined");
    let mut page = clip();
    page["captured_at"] = json!(NOW - 60);
    let clipped = test.api(Method::POST, "/api/v1/clips", page).await;
    assert_eq!(state(clipped), "quarantined");

    let memories = test.memories().await;
    assert_eq!(memories.len(), 3);
    let find = |text: &str| {
        memories
            .iter()
            .find(|m| m.body.text.contains(text))
            .unwrap()
    };
    let external = |memory: &Memory| -> Value {
        serde_json::from_str(memory.provenance.source.external_id.as_ref().unwrap()).unwrap()
    };
    let own = find("My own note");
    assert_eq!(own.actor.id.as_str(), "alice");
    let theirs = find("A note by someone else");
    assert_eq!(theirs.actor.id.as_str(), "slack:T:OTHER");
    assert_eq!(theirs.provenance.source.system.as_str(), "slack");
    let source = external(theirs);
    assert_eq!(source["author"], "OTHER");
    assert_eq!(source["user"], "U");
    assert_eq!(source["channel"], "C");
    assert_eq!(source["message_ts"], "123.45");

    let page = find("selected secret passage");
    assert_eq!(page.provenance.source.system.as_str(), "browser");
    assert_eq!(
        page.provenance.source.locator.as_deref(),
        Some("https://example.org/private")
    );
    assert_eq!(external(page)["title"], "Private page title");
    assert_eq!(page.provenance.captured_at, UnixSeconds::new(NOW - 60));
    assert_eq!(page.provenance.ingested_at, UnixSeconds::new(NOW));
    for memory in &memories {
        assert_eq!(memory.body.title, None);
        assert!(memory.body.media.is_empty());
    }
    test.close().await;
}

/// B-7, D-5: a browser binding has a budget of its own for each minute, and it
/// is spent before the signature is looked at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_browser_binding_has_its_own_budget() {
    let test = Test::boot().await;
    let (busy, key) = test.key().await;
    let (quiet, quiet_key) = test.key().await;
    for _ in 0..30 {
        let (status, _) = test.browser(&busy, &quiet_key, &clip()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        test.browser(&busy, &key, &clip()).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    let (status, ack) = test.browser(&quiet, &quiet_key, &clip()).await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    // The next minute has a budget again, and the signature is still in its window.
    test.time.store(NOW + 60, Ordering::Relaxed);
    assert_eq!(
        test.browser(&busy, &key, &clip()).await.0,
        StatusCode::OK,
        "a new minute"
    );
    test.close().await;
}

/// D-2, 069 B-2: deleting a binding through the API ends it, and only its own
/// subject can.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d2_deleting_a_binding_ends_it() {
    let test = Test::boot().await;
    let (binding, key) = test.key().await;
    let (kept, kept_key) = test.key().await;
    let path = format!("/api/v1/webhooks/bindings/{binding}");
    // Someone else is answered as for a binding that does not exist, so the
    // answer does not say that this one does.
    let bob = common::Who::person("bob", &["memory.read", "memory.write"]);
    for path in [path.as_str(), "/api/v1/webhooks/bindings/unknown"] {
        let answer = test
            .cell
            .request(Method::DELETE, path, Some(&bob))
            .send()
            .await
            .unwrap();
        let (status, ack) = response(answer).await;
        assert_eq!(status, StatusCode::OK, "{ack}");
        assert_eq!(ack, json!({"id": null, "state": "unbound"}), "{path}");
    }
    assert_eq!(test.cell.rows("webhook_binding").await, 2);

    let (status, ack) = test.api(Method::DELETE, &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(ack, json!({"id": null, "state": "unbound"}));
    assert_eq!(test.cell.rows("webhook_binding").await, 1);
    assert_eq!(test.cell.rows("webhook_key").await, 1);
    assert_eq!(
        test.browser(&binding, &key, &clip()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(test.cell.rows("memory").await, 0);
    assert_eq!(
        test.browser(&kept, &kept_key, &clip()).await.0,
        StatusCode::OK
    );
    test.close().await;
}

/// B-2, D-2: a person starts a link or a browser binding, a client acting for
/// itself does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_a_client_acting_for_itself_starts_no_binding() {
    let test = Test::boot().await;
    let client = common::Who::service("a-robot", &["memory.read", "memory.write"]);
    for (path, body) in [
        ("/api/v1/webhooks/links", json!({"platform":"slack"})),
        ("/api/v1/webhooks/browser/keys", json!({})),
    ] {
        let answer = test
            .cell
            .request(Method::POST, path, Some(&client))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), StatusCode::FORBIDDEN, "{path}");
    }
    for table in ["webhook_binding", "webhook_link", "webhook_key"] {
        assert_eq!(test.cell.rows(table).await, 0, "{table}");
    }
    test.close().await;
}

/// 013 B-9, D-6: what the gate refuses or holds back leaves one Decision under the
/// person the binding names. It says why, and holds none of the content.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d6_a_refused_and_a_held_capture_leave_a_decision_each() {
    let test = Test::boot().await;
    test.link().await;
    let own = test.slack(&form("My own note"), NOW, SECRET).await;
    assert_eq!(state(own), "admitted");
    // Put together here, so that no file holds a whole token.
    let token = format!("{}_{}{}", "ghp", "9wQk2LmXr4Tb8Zc1Nd", "6Vf3Hs5Jg7Pa0Ye2Uu");
    let refused = test
        .slack(&form(&format!("zyzzyva+{token}")), NOW, SECRET)
        .await;
    assert_eq!(state(refused), "refused");
    let forwarded = shortcut(
        &json!({"type":"message_action","team":{"id":"T"},"user":{"id":"U"},
        "channel":{"id":"C"},
        "message":{"text":"A zyzzyva by someone else","user":"OTHER","ts":"123.45"}}),
    );
    let held = test.slack(&forwarded, NOW, SECRET).await;
    assert_eq!(state(held), "quarantined");
    assert_eq!(
        test.memories().await.len(),
        2,
        "the refused one is not stored"
    );

    let records = test.cell.records().await;
    let gate: Vec<_> = records
        .iter()
        .map(|record| record.decision().unwrap())
        .filter(|decision| decision.kind.as_str().starts_with("memory.gate."))
        .collect();
    let mut kinds: Vec<_> = gate
        .iter()
        .map(|decision| {
            let reason = decision.payload.as_value()["reason_code"].clone();
            (decision.kind.as_str(), reason)
        })
        .collect();
    kinds.sort_by_key(|(kind, _)| *kind);
    assert_eq!(
        kinds,
        [
            ("memory.gate.quarantine", json!("origin_unestablished")),
            ("memory.gate.refuse", json!("secret_detected")),
        ]
    );
    for decision in gate {
        assert_eq!(decision.actor.as_str(), "alice");
        let written = serde_json::to_string(&decision).unwrap();
        for content in ["zyzzyva", token.as_str(), &token[4..]] {
            assert!(!written.contains(content), "content in a Decision");
        }
    }

    // 013 B-9: the held capture's key names its memory, and the other names none.
    #[derive(serde::Deserialize)]
    struct Key {
        memory_id: Option<String>,
        status: Option<String>,
    }
    let keys: Vec<Key> = test
        .cell
        .store
        .handle()
        .query_consistent(
            "SELECT k.memory_id AS memory_id, m.status AS status FROM decision_key k
             LEFT JOIN memory m ON m.scope_id = k.scope_id AND m.id = k.memory_id
             ORDER BY k.memory_id IS NULL",
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].status.as_deref(), Some("quarantined"));
    assert_eq!(keys[1].memory_id, None);
    test.close().await;
}
