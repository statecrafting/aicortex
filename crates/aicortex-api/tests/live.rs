//! AC-2: the API against a real rauthy (spec 020 D-14).
//!
//! A client is registered through dynamic registration, a person completes
//! authorization code with PKCE, and the access token rauthy signs (RS256,
//! its own key, its own issuer, the cell's origin in `aud`) is what the
//! chassis's bearer layer validates in front of the real routes. Nothing is
//! signed or edited by the test. The final step reads the captured memory
//! back with `GET /memories/{id}` until 018 mounts `POST /search` (D-3).
//!
//! Needs `AICORTEX_TEST_RAUTHY_URL` and its companions (`common/live.rs`),
//! which `scripts/live-rauthy.sh up` prints; skipped without them unless
//! `AICORTEX_REQUIRE_RAUTHY=1`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use aicortex_recall::FRAMING_STATEMENT;
use common::capture_body;
use common::live::{LiveEnv, Rauthy, claims, person_token};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

const TEXT: &str = "the live rauthy admitted this memory";

async fn call(
    cell: &common::Cell,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, header::HeaderMap, String) {
    let mut request = cell.http.request(method, cell.url(path)).bearer_auth(token);
    if let Some(body) = body {
        request = request
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    let response = request.send().await.expect("answered");
    let status = response.status();
    let headers = response.headers().clone();
    (status, headers, response.text().await.expect("a body"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_a_real_rauthy_token_captures_and_reads_back() {
    let Some(live) = LiveEnv::from_env("ac2") else {
        return;
    };
    let cell = common::boot_live(&live).await;

    // The audience is the origin rauthy publishes: it is the cell's public
    // URL here, as it is when the cell serves rauthy same-origin.
    let token = person_token(&live, &live.origin, &["memory.read", "memory.write"]).await;
    let claims = claims(&token);
    assert_eq!(claims["iss"], json!(format!("{}/auth/v1/", live.origin)));
    assert!(
        claims["aud"]
            .as_array()
            .unwrap()
            .contains(&json!(live.origin))
    );
    assert_eq!(claims["scope"], json!("openid memory.read memory.write"));
    assert!(claims["sub"].as_str().is_some_and(|sub| !sub.is_empty()));

    // No credential: the challenge that names the resource metadata (FR-001).
    let anonymous = cell
        .http
        .get(cell.url("/api/v1/memories"))
        .send()
        .await
        .expect("answered");
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    // Capture with the token, then read the memory back.
    let (status, _, text) = call(
        &cell,
        Method::POST,
        "/api/v1/capture",
        &token,
        Some(capture_body(TEXT)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let id = serde_json::from_str::<Value>(&text).unwrap()["results"][0]["id"]
        .as_str()
        .expect("an admitted id")
        .to_owned();

    let (status, _, text) = call(
        &cell,
        Method::GET,
        &format!("/api/v1/memories/{id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains(TEXT), "the memory reads back: {text}");
    assert!(
        text.contains(FRAMING_STATEMENT),
        "inside the envelope: {text}"
    );

    // The same token is refused a scope it was never granted (FR-002's shape).
    let (status, headers, text) = call(
        &cell,
        Method::DELETE,
        &format!("/api/v1/memories/{id}"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    let challenge = headers[header::WWW_AUTHENTICATE].to_str().unwrap();
    assert!(
        challenge.contains("insufficient_scope") && challenge.contains("memory.delete"),
        "{challenge}"
    );

    // A token for another resource is refused on its audience.
    let other = person_token(&live, "https://other-resource.invalid", &["memory.read"]).await;
    let (status, headers, text) = call(&cell, Method::GET, "/api/v1/memories", &other, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
    assert!(
        headers[header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap()
            .contains("invalid_token")
    );
    cell.shutdown().await;
}

const CLIENTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../clients");
const HOOK_SCOPES: [&str; 2] = ["memory.read", "memory.write"];

/// One machine with a sign-in per hook, using the shipped scripts.
struct Hooks {
    rauthy: Rauthy,
    origin: String,
    session: (String, String),
    home: tempfile::TempDir,
}

impl Hooks {
    fn node(&self, script: &str) -> Command {
        let mut command = Command::new("node");
        command
            .arg(Path::new(CLIENTS_DIR).join(script))
            .env("AICORTEX_HOME", self.home.path())
            .env("AICORTEX_URL", &self.origin)
            .env("AICORTEX_TRANSCRIPT_ROOT", self.home.path())
            .env_remove("AICORTEX_ACCESS_TOKEN")
            .env_remove("AICORTEX_TOKEN_FILE")
            .env_remove("AICORTEX_CAPTURE")
            .env_remove("AICORTEX_HOOK_LOG")
            .current_dir(self.home.path())
            .stdin(Stdio::null());
        command
    }

    fn tokens(&self, client: &str) -> Value {
        let file = self.home.path().join(format!("{client}.token"));
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.home.path().join("hook.log")).unwrap_or_default()
    }

    /// Run `sign-in.mjs`, and approve the code it prints as the person.
    async fn sign_in(&self, client: &str) {
        let mut command = self.node("sign-in.mjs");
        let mut child = command
            .args([client, &self.origin])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let code = lines
            .find_map(|line| {
                let line = line.unwrap();
                let (_, rest) = line.split_once("approve the code ")?;
                rest.split(' ').next().map(str::to_owned)
            })
            .expect("the command prints a code");
        self.rauthy.approve_device(&self.session, &code).await;
        // Read to the end, so that the command never waits on a full pipe.
        lines.for_each(|line| drop(line.unwrap()));
        assert!(child.wait().unwrap().success(), "{client} signed in");
    }

    /// Let a hook run once its refresh token may be used, and answer whether
    /// it renewed. Rauthy serves no capture route, so the capture itself is
    /// refused and logged; only the renewal is looked at.
    async fn renews(&self, client: &str) -> bool {
        let before = self.tokens(client);
        tokio::time::sleep(Duration::from_secs(7)).await;
        let mut command = self.node(&format!("{client}/hook.mjs"));
        if client == "codex" {
            let turn = json!({
                "type": "agent-turn-complete",
                "thread-id": "live",
                "input-messages": ["Decision: the live hook renews"],
            });
            command.arg(turn.to_string());
        } else {
            let transcript = self.home.path().join("transcript.jsonl");
            let line = json!({
                "type": "user",
                "message": { "role": "user", "content": "Decision: the live hook renews" },
            });
            std::fs::write(&transcript, format!("{line}\n")).unwrap();
            let event = json!({
                "hook_event_name": "SessionEnd",
                "session_id": "live",
                "transcript_path": transcript,
            });
            let input = self.home.path().join("event.json");
            std::fs::write(&input, event.to_string()).unwrap();
            command.stdin(std::fs::File::open(input).unwrap());
        }
        assert!(command.status().unwrap().success());
        let after = self.tokens(client);
        after["access_token"] != before["access_token"]
            && after["refresh_token"] != before["refresh_token"]
    }
}

/// 022 B-5, B-9, B-10: both hooks sign in as one person, and ending one
/// sign-in, by the command, on the account page, or by an early renewal, leaves
/// the other in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_022_one_hook_is_signed_out_and_the_other_still_renews() {
    let Some(live) = LiveEnv::from_env("b5_022") else {
        return;
    };
    const CLAUDE: &str = "aicortex-hook-claude-code";
    const CODEX: &str = "aicortex-hook-codex";
    let rauthy = Rauthy::new(&live);
    for scope in HOOK_SCOPES {
        rauthy.create_scope(scope).await;
    }
    // Tokens this short may be renewed at once, so the test need not wait.
    for client in [CLAUDE, CODEX] {
        rauthy.device_client(client, &HOOK_SCOPES, 15).await;
    }
    let browser = rauthy.register("aicortex-live").await;
    rauthy.configure_client(&browser, &[], &[]).await;
    let hooks = Hooks {
        session: rauthy.person_session(&browser).await,
        rauthy,
        origin: live.origin.clone(),
        home: tempfile::tempdir().unwrap(),
    };

    hooks.sign_in("claude-code").await;
    hooks.sign_in("codex").await;
    let token = claims(hooks.tokens("codex")["access_token"].as_str().unwrap());
    assert_eq!(token["scope"], json!("memory.read memory.write"));
    assert!(hooks.renews("claude-code").await, "{}", hooks.log());
    assert!(hooks.renews("codex").await, "{}", hooks.log());

    // The person removes one hook's device on the account page.
    let person = token["sub"].as_str().unwrap();
    let removed = hooks
        .rauthy
        .remove_devices(&hooks.session, person, CLAUDE)
        .await;
    assert_eq!(removed, 1);
    assert!(!hooks.renews("claude-code").await);
    assert!(hooks.log().contains("sign in again"), "{}", hooks.log());
    assert!(hooks.renews("codex").await, "{}", hooks.log());

    // The command signs the other one out.
    hooks.sign_in("claude-code").await;
    let ended = hooks.tokens("codex")["refresh_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut out = hooks.node("sign-in.mjs");
    assert!(out.args(["--out", "codex"]).status().unwrap().success());
    assert!(!hooks.home.path().join("codex.token").exists());
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert!(!hooks.rauthy.refresh_is_taken(CODEX, &ended).await);
    assert!(hooks.renews("claude-code").await, "{}", hooks.log());

    // An early use is refused and costs the other hook nothing (D-12). With
    // the product's lifetime the token is not usable yet.
    hooks.rauthy.device_client(CODEX, &HOOK_SCOPES, 600).await;
    hooks.sign_in("codex").await;
    let early = hooks.tokens("codex");
    let from = early["renew_from"].as_u64().unwrap();
    let expires = early["expires_at"].as_u64().unwrap();
    assert!(from < expires, "a renewal fits before the token expires");
    let early = early["refresh_token"].as_str().unwrap();
    assert!(!hooks.rauthy.refresh_is_taken(CODEX, early).await);
    assert!(hooks.renews("claude-code").await, "{}", hooks.log());
}
