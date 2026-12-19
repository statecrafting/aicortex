//! AC-2 (spec 023): the real `aicortex ledger verify` succeeds after a
//! promotion, demotion, and quarantine rejection on a served cell.
//!
//! `first-boot` and `migrate` run as verbs, then `aicortex serve` uses a live
//! rauthy with its administrator token and the cell's OIDC client custodied
//! as in `serve_capture.rs`. A person token issued after a real PKCE login
//! drives every capture and review act over HTTP. A public browser clip
//! exercises the gate's quarantine path. Serve then stops cleanly, the
//! Decision outbox is drained as the cell's worker drains it, the real CLI
//! verifies the chain, and the reopened chain must contain the exact decision
//! ids returned by the three review acts.
//!
//! Without `AICORTEX_TEST_RAUTHY_URL` the test skips, and with
//! `AICORTEX_REQUIRE_RAUTHY=1` a skip is a failure.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

#[path = "../../../crates/aicortex-api/tests/common/live.rs"]
mod live;

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use aicortex::Aicortex;
use aicortex_store::DecisionOutbox;
use rahi_cli::Booted;
use rahi_kernel::Manifest;
use rahi_ops::KeySet;
use rahi_types::Config;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("a free port")
        .local_addr()
        .expect("its address")
        .port()
}

fn run(args: &[&str], env: &BTreeMap<String, String>) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aicortex"))
        .args(args)
        .env_clear()
        .envs(env)
        .output()
        .expect("the aicortex verb runs")
}

struct Serving(Child);

impl Serving {
    /// SIGTERM, then wait: an operator's stop, which releases hiqlite's lock
    /// so the directory reopens. A kill would leave the unclean-stop marker.
    fn stop(mut self) {
        let terminated = Command::new("kill")
            .args(["-TERM", &self.0.id().to_string()])
            .status()
            .expect("kill runs");
        assert!(terminated.success(), "SIGTERM was not delivered to serve");
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.0.try_wait().expect("serve's status reads").is_none() {
            assert!(
                Instant::now() < deadline,
                "serve did not stop within 60s of SIGTERM"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn send(
    http: &reqwest::Client,
    method: Method,
    url: String,
    token: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let mut request = http.request(method, url).bearer_auth(token);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let answer = request.send().await.expect("the cell answers");
    let status = answer.status();
    let text = answer.text().await.expect("the response reads");
    assert_eq!(status, expected, "unexpected answer: {text}");
    serde_json::from_str(&text).expect("the response is JSON")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_ledger_verify_succeeds_after_promotion_demotion_and_quarantine_rejection_on_a_served_cell()
 {
    let Some(live) = live::LiveEnv::from_env("023 AC-2 review ledger") else {
        return;
    };
    let root = tempfile::tempdir().expect("a temporary root");
    let data = root.path().join("data");
    let app = free_port();
    let env: BTreeMap<String, String> = [
        ("RAHI_PUBLIC_URL", live.origin.clone()),
        ("RAHI_LISTEN_ADDR", format!("127.0.0.1:{app}")),
        ("RAHI_DATA_DIR", data.display().to_string()),
        (
            "RAHI_HIQLITE_API_ADDR",
            format!("127.0.0.1:{}", free_port()),
        ),
        (
            "RAHI_HIQLITE_RAFT_ADDR",
            format!("127.0.0.1:{}", free_port()),
        ),
        ("RAHI_RAUTHY_ADDR", live.loopback_addr()),
        ("RAHI_RAUTHY_MODE", "required".to_owned()),
        // No model is needed for readiness or these review operations.
        ("AICORTEX_EMBED_PROVIDER", "off".to_owned()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect();

    for verb in ["first-boot", "migrate"] {
        let output = run(&[verb], &env);
        assert!(
            output.status.success(),
            "{verb}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // The custody steps `supervise` performs for its own rauthy child.
    std::fs::write(
        data.join("keys").join("rauthy_admin_token"),
        live.api_key.as_bytes(),
    )
    .expect("the admin token is custodied");
    let manifest = Manifest::parse(Aicortex::MANIFEST).expect("the shipped manifest parses");
    let config = Config::from_env(&env).expect("the environment is well formed");
    rahi_ops::supervise::custody_client(&config, &KeySet::of(&config), &manifest)
        .await
        .expect("the cell's OIDC client is registered with the live rauthy");

    let log = std::fs::File::create(root.path().join("serve.log")).expect("a log file");
    let child = Command::new(env!("CARGO_BIN_EXE_aicortex"))
        .arg("serve")
        .env_clear()
        .envs(&env)
        .stdout(Stdio::from(log.try_clone().expect("log clone")))
        .stderr(Stdio::from(log))
        .spawn()
        .expect("serve starts");
    let mut serving = Some(Serving(child));
    let cell = format!("http://127.0.0.1:{app}");
    let http = reqwest::Client::default();
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if let Ok(answer) = http.get(format!("{cell}/readyz")).send().await
            && answer.status() == StatusCode::OK
        {
            break;
        }
        assert!(
            serving.as_mut().unwrap().0.try_wait().unwrap().is_none(),
            "serve exited before becoming ready"
        );
        assert!(Instant::now() < deadline, "serve did not become ready");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let token = live::person_token(
        &live,
        &live.origin,
        &["memory.read", "memory.write", "memory.promote"],
    )
    .await;
    let captured = send(
        &http,
        Method::POST,
        format!("{cell}/api/v1/capture"),
        &token,
        Some(json!({ "candidates": [{
            "kind": "observation", "text": "Always run the linter before submitting changes."
        }] })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(captured["results"][0]["verdict"], "admit");
    let id = captured["results"][0]["id"]
        .as_str()
        .expect("an admitted id");
    let mut decisions = Vec::new();
    for (route, outcome, kind) in [
        ("promote", "promoted", "memory.promote"),
        ("demote", "demoted", "memory.demote"),
    ] {
        let answer = send(
            &http,
            Method::POST,
            format!("{cell}/api/v1/{route}/{id}"),
            &token,
            None,
            StatusCode::OK,
        )
        .await;
        assert_eq!(answer["outcome"], outcome);
        decisions.push((
            kind,
            answer["decision_id"]
                .as_str()
                .expect("a decision id")
                .to_owned(),
        ));
    }

    // /capture fixes Origin::Authenticated, which cannot be held by the
    // origin rule. /clips is the narrow real HTTP capture path for public
    // content: browser::clip sets own=false, so webhook::capture supplies
    // Origin::Asserted and the gate quarantines it. No row is patched here.
    let clipped = send(
        &http,
        Method::POST,
        format!("{cell}/api/v1/clips"),
        &token,
        Some(json!({
            "selection": "A public article suggests reviewing backup retention annually.",
            "url": "https://example.org/retention",
            "title": "Backup retention",
            "captured_at": aicortex_embed::unix_now().get()
        })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(clipped["state"], "quarantined");
    let quarantined = clipped["id"].as_str().expect("a quarantined memory id");
    let listing = send(
        &http,
        Method::GET,
        format!("{cell}/api/v1/review?kind=quarantine&state=open"),
        &token,
        None,
        StatusCode::OK,
    )
    .await;
    let item = listing["items"]
        .as_array()
        .expect("review items")
        .iter()
        .find(|item| item["subject"] == quarantined)
        .expect("reconciliation opens the captured memory's review item");
    assert_eq!(item["kind"], "quarantine");
    assert_eq!(item["state"], "open");
    let item_id = item["id"].as_str().expect("a review id");
    let rejected = send(
        &http,
        Method::POST,
        format!("{cell}/api/v1/review/{item_id}/resolve"),
        &token,
        Some(json!({ "resolution": "reject" })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(rejected["outcome"], "reject");
    decisions.push((
        "memory.erase",
        rejected["decision_id"]
            .as_str()
            .expect("an erasure decision id")
            .to_owned(),
    ));
    // A rejected memory is erased: what remains is a tombstone with no content.
    let erased = send(
        &http,
        Method::GET,
        format!("{cell}/api/v1/memories/{quarantined}"),
        &token,
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(erased["items"][0]["status"], "erased");
    let envelope = erased["memories"][0]
        .as_str()
        .unwrap_or_else(|| panic!("the tombstone is not one framed envelope: {erased}"));
    assert!(
        !envelope.contains("backup retention"),
        "the rejected memory's content survived its erasure"
    );

    // Every act stages its Decision in the outbox in the act's own
    // transaction; the serving cell's worker appends it to the chain. Stop
    // serve cleanly, then deliver anything it had not reached yet, exactly as
    // its worker would, so the chain the CLI verifies holds all three acts.
    serving.take().expect("serve is running").stop();
    {
        let booted = Booted::open::<Aicortex>(&env)
            .await
            .expect("the deployment reopens");
        let ledger = booted.ledger().await.expect("the ledger opens");
        let store = booted.store.handle();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let status = DecisionOutbox::status(&store)
                .await
                .expect("the outbox status reads");
            assert_eq!(status.dead, 0, "a staged Decision was dead-lettered");
            if status.pending == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "the outbox did not drain");
            DecisionOutbox::drain(&store, &ledger, aicortex_embed::unix_now(), 100)
                .await
                .expect("the outbox drains");
        }
        booted.store.shutdown().await.expect("the store closes");
    }

    let verified = run(&["ledger", "verify"], &env);
    assert!(
        verified.status.success(),
        "aicortex ledger verify: {}",
        String::from_utf8_lossy(&verified.stderr)
    );
    let stdout = String::from_utf8_lossy(&verified.stdout);
    assert!(stdout.starts_with("ledger verify: ok"), "{stdout}");

    // Prove the verified chain contains these acts, not just boot records.
    // Nothing is drained or appended after the CLI's verification.
    let booted = Booted::open::<Aicortex>(&env)
        .await
        .expect("the deployment reopens");
    let ledger = booted.ledger().await.expect("the ledger opens");
    let records = ledger.records().await.expect("the chain reads");
    let chained: Vec<(String, String)> = records
        .iter()
        .filter_map(|record| record.decision().ok())
        .map(|decision| {
            (
                decision.kind.as_str().to_owned(),
                decision.id.as_str().to_owned(),
            )
        })
        .collect();
    for (kind, id) in decisions {
        assert_eq!(
            chained
                .iter()
                .filter(|(chained_kind, chained_id)| chained_kind == kind && *chained_id == id)
                .count(),
            1,
            "the chain holds exactly one {kind} record with id {id}; it holds {chained:?}"
        );
    }
    booted.store.shutdown().await.expect("the store closes");
}
