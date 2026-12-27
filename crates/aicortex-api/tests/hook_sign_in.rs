//! A capture hook's sign-in, renewal and sign-out (spec 022 B-9 to B-11,
//! FR-008 to FR-011): the shipped scripts, run with Node against a stub that
//! stands for the deployment and its identity provider.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aicortex_api::clients::Matrix;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

const CLIENTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../clients");
const DEVICE: &str = "/auth/v1/oidc/device";
const TOKEN: &str = "/auth/v1/oidc/token";
const REVOKE: &str = "/auth/v1/oidc/token/revoke";
const CELL_REVOKE: &str = "/session/token/revoke";
const CAPTURE: &str = "/api/v1/capture";

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    bearer: Option<String>,
    body: String,
}

/// The answers queued for each path: a status and a body.
type Answers = HashMap<String, VecDeque<(u16, Value)>>;

/// Each path answers what is queued for it, and 200 with `{}` after that.
#[derive(Clone, Default)]
struct Stub {
    seen: Arc<Mutex<Vec<Seen>>>,
    answers: Arc<Mutex<Answers>>,
}

impl Stub {
    async fn start() -> (String, Self) {
        let stub = Self::default();
        let app = Router::new().fallback(answer).with_state(stub.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, stub)
    }

    fn queue(&self, path: &str, status: u16, body: Value) {
        let mut answers = self.answers.lock().unwrap();
        answers
            .entry(path.to_owned())
            .or_default()
            .push_back((status, body));
    }

    fn sent(&self, path: &str) -> Vec<Seen> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|one| one.path == path)
            .cloned()
            .collect()
    }
}

async fn answer(State(stub): State<Stub>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let path = uri.path().to_owned();
    stub.seen.lock().unwrap().push(Seen {
        path: path.clone(),
        bearer: headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
        body: String::from_utf8_lossy(&body).into_owned(),
    });
    if path == TOKEN {
        // Long enough that hooks started together overlap.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let next = stub
        .answers
        .lock()
        .unwrap()
        .get_mut(&path)
        .and_then(VecDeque::pop_front);
    let (status, body) = next.unwrap_or((200, json!({})));
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A refresh token that may be used `wait` seconds after it was issued. The
/// issuer's clock is far from this machine's, which must not matter.
fn refresh_token(name: &str, wait: u64) -> String {
    let claims = json!({ "iat": 5_000, "nbf": 5_000 + wait });
    let body = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("head.{body}.{name}")
}

fn token_set(access: &str, refresh: &str, wait: u64) -> Value {
    json!({
        "access_token": access,
        "refresh_token": refresh_token(refresh, wait),
        "expires_in": 600,
        "token_type": "Bearer",
    })
}

fn grant(url: &str) -> Value {
    json!({
        "device_code": "the-device-code",
        "user_code": "ABCD1234",
        "verification_uri": format!("{url}/auth/v1/device"),
        "verification_uri_complete": format!("{url}/auth/v1/device?code=ABCD1234"),
        "expires_in": 30,
        "interval": 0.1,
    })
}

fn node(script: &str, home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("node");
    command
        .arg(PathBuf::from(CLIENTS_DIR).join(script))
        .args(args)
        .current_dir(home)
        .env_remove("AICORTEX_ACCESS_TOKEN")
        .env_remove("AICORTEX_TOKEN_FILE")
        .env_remove("AICORTEX_CAPTURE")
        .env_remove("AICORTEX_HOOK_LOG")
        .env_remove("AICORTEX_HOOK_TIMEOUT_MS")
        .env_remove("AICORTEX_URL")
        .env("AICORTEX_HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

async fn finish(mut command: Command) -> (Output, String) {
    let output = tokio::task::spawn_blocking(move || command.output().expect("node runs"))
        .await
        .unwrap();
    let text = [&output.stdout[..], &output.stderr[..]].concat();
    let text = String::from_utf8_lossy(&text).into_owned();
    (output, text)
}

async fn sign_in(home: &Path, url: &str) -> (bool, String) {
    let (output, text) = finish(node("sign-in.mjs", home, &["codex", url])).await;
    (output.status.success(), text)
}

fn token_file(home: &Path) -> PathBuf {
    home.join("codex.token")
}

fn stored(home: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(token_file(home)).unwrap()).unwrap()
}

/// A signed-in hook whose access token expires in `expires` seconds and whose
/// refresh token may be used in `renew` seconds; both may be in the past.
fn store(home: &Path, origin: &str, expires: i64, renew: i64) {
    let at = i64::try_from(now()).unwrap();
    let tokens = json!({
        "origin": origin,
        "client_id": "aicortex-hook-codex",
        "access_token": "access-1",
        "expires_at": at + expires,
        "refresh_token": "refresh-1",
        "renew_from": at + renew,
    });
    std::fs::write(token_file(home), tokens.to_string()).unwrap();
}

fn hook(home: &Path, url: &str) -> Command {
    let turn = json!({
        "type": "agent-turn-complete",
        "thread-id": "thread",
        "input-messages": ["Decision: keep the tea warm"],
    });
    let mut command = node("codex/hook.mjs", home, &[&turn.to_string()]);
    command.env("AICORTEX_URL", url);
    command
}

/// One completed turn with a durable line in it.
async fn capture(home: &Path, url: &str) {
    let (output, text) = finish(hook(home, url)).await;
    assert!(output.status.success(), "a hook never fails its client");
    assert_eq!(text, "", "a hook is silent");
}

fn log(home: &Path) -> String {
    std::fs::read_to_string(home.join("hook.log")).unwrap_or_default()
}

fn bearers(stub: &Stub) -> Vec<Option<String>> {
    stub.sent(CAPTURE)
        .into_iter()
        .map(|one| one.bearer)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn b9_fr008_a_sign_in_waits_for_the_approval_and_stores_the_tokens() {
    let (url, stub) = Stub::start().await;
    let home = tempfile::tempdir().unwrap();
    stub.queue(DEVICE, 200, grant(&url));
    stub.queue(TOKEN, 400, json!({ "error": "authorization_pending" }));
    stub.queue(TOKEN, 200, token_set("access-1", "refresh-1", 420));
    let before = now();
    let (ok, text) = sign_in(home.path(), &url).await;
    assert!(ok, "{text}");
    assert!(text.contains(&format!("{url}/auth/v1/device?code=ABCD1234")));
    assert!(text.contains("ABCD1234"));
    for secret in ["access-1", "refresh-1", "the-device-code"] {
        assert!(!text.contains(secret), "printed: {text}");
    }
    let asked = &stub.sent(DEVICE)[0].body;
    assert!(asked.contains("client_id=aicortex-hook-codex"), "{asked}");
    assert!(
        asked
            .split('&')
            .any(|part| part == "scope=memory.read+memory.write"),
        "these two scopes and no other: {asked}"
    );
    assert_eq!(stub.sent(TOKEN).len(), 2);

    let tokens = stored(home.path());
    assert_eq!(tokens["origin"], url);
    assert_eq!(tokens["access_token"], "access-1");
    let expires = tokens["expires_at"].as_u64().unwrap();
    assert!((before + 600..=now() + 600).contains(&expires));
    // The issuer said 420 seconds after issue, on a clock of its own.
    assert!(tokens["renew_from"].as_u64().unwrap() >= before + 420);
    assert!(tokens["renew_from"].as_u64().unwrap() <= now() + 430);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(token_file(home.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "FR-011");
    }
    let left: Vec<_> = std::fs::read_dir(home.path()).unwrap().collect();
    assert_eq!(left.len(), 1, "no temporary file stays: {left:?}");

    // The hook sends what was stored.
    capture(home.path(), &url).await;
    assert_eq!(bearers(&stub), [Some("Bearer access-1".to_owned())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr008_a_sign_in_that_is_not_approved_stores_nothing() {
    for (error, says) in [("access_denied", "denied"), ("expired_token", "expired")] {
        let (url, stub) = Stub::start().await;
        let home = tempfile::tempdir().unwrap();
        stub.queue(DEVICE, 200, grant(&url));
        stub.queue(TOKEN, 400, json!({ "error": error }));
        let (ok, text) = sign_in(home.path(), &url).await;
        assert!(!ok && text.contains(says), "{error}: {text}");
        assert_eq!(stub.sent(TOKEN).len(), 1);
        assert!(!token_file(home.path()).exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fr008_a_sign_in_told_to_slow_down_waits_longer() {
    let (url, stub) = Stub::start().await;
    let home = tempfile::tempdir().unwrap();
    stub.queue(DEVICE, 200, grant(&url));
    stub.queue(TOKEN, 400, json!({ "error": "slow_down" }));
    stub.queue(TOKEN, 200, token_set("access-1", "refresh-1", 420));
    let started = std::time::Instant::now();
    let (ok, text) = sign_in(home.path(), &url).await;
    assert!(ok, "{text}");
    assert!(started.elapsed() >= Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread")]
async fn b11_a_sign_in_stays_with_the_deployment_it_was_given() {
    let (url, stub) = Stub::start().await;
    let home = tempfile::tempdir().unwrap();
    let mut elsewhere = grant(&url);
    elsewhere["verification_uri_complete"] = json!("https://elsewhere.example/device");
    stub.queue(DEVICE, 200, elsewhere);
    let (ok, text) = sign_in(home.path(), &url).await;
    assert!(!ok && !text.contains("elsewhere.example"), "{text}");
    assert!(stub.sent(TOKEN).is_empty());

    let (ok, text) = sign_in(home.path(), "http://deployment.example").await;
    assert!(!ok && text.contains("https"), "{text}");
    let (output, text) = finish(node("sign-in.mjs", home.path(), &["cursor", &url])).await;
    assert!(!output.status.success() && text.contains("codex"), "{text}");
}

/// B-11: `https`, or this machine by any of its three names.
#[tokio::test(flavor = "multi_thread")]
async fn b11_only_https_or_loopback_is_an_origin() {
    let home = tempfile::tempdir().unwrap();
    for (url, accepted) in [
        ("https://mem.example.org/mcp", true),
        ("http://localhost:8443/", true),
        ("http://127.0.0.1:8443/", true),
        ("http://[::1]:8443/", true),
        ("http://[::2]:8443/", false),
        ("http://mem.example.org/", false),
        ("http://localhost.example.org/", false),
    ] {
        let mut command = Command::new("node");
        command
            .args(["--input-type=module", "-e"])
            .arg("const { originOf } = await import(process.argv[1]); originOf(process.argv[2]);")
            .arg(format!("{CLIENTS_DIR}/tokens.mjs"))
            .arg(url)
            .current_dir(home.path());
        let (output, text) = finish(command).await;
        assert_eq!(output.status.success(), accepted, "{url}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn b10_fr009_a_hook_renews_in_the_window_and_stores_what_it_got() {
    let (url, stub) = Stub::start().await;
    let home = tempfile::tempdir().unwrap();
    store(home.path(), &url, -5, -5);
    stub.queue(TOKEN, 200, token_set("access-2", "refresh-2", 420));
    capture(home.path(), &url).await;
    capture(home.path(), &url).await;
    let renewals = stub.sent(TOKEN);
    assert_eq!(renewals.len(), 1);
    for part in [
        "grant_type=refresh_token",
        "refresh_token=refresh-1",
        "client_id=aicortex-hook-codex",
    ] {
        assert!(renewals[0].body.contains(part), "{}", renewals[0].body);
    }
    assert_eq!(bearers(&stub), vec![Some("Bearer access-2".to_owned()); 2]);
    assert_eq!(stored(home.path())["access_token"], "access-2");
    // The stub answers a capture with no body, so that is all each run can say.
    let log = log(home.path());
    assert_eq!(log.lines().count(), 2, "{log}");
    assert!(
        log.lines()
            .all(|line| line.ends_with("codex: sent, but the answer could not be read")),
        "{log}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn b10_fr009_no_refresh_token_is_presented_early() {
    // Fresh; due but not yet allowed; expired and still not allowed.
    for (expires, renew, sends) in [(600, 420, 1), (30, 20, 1), (-5, 20, 0)] {
        let (url, stub) = Stub::start().await;
        let home = tempfile::tempdir().unwrap();
        store(home.path(), &url, expires, renew);
        capture(home.path(), &url).await;
        assert!(stub.sent(TOKEN).is_empty(), "{expires} {renew}");
        assert_eq!(bearers(&stub).len(), sends, "{expires} {renew}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn b10_fr009_hooks_that_run_at_once_send_one_renewal() {
    let (url, stub) = Stub::start().await;
    let home = tempfile::tempdir().unwrap();
    store(home.path(), &url, -5, -5);
    stub.queue(TOKEN, 200, token_set("access-2", "refresh-2", 420));
    let hooks: Vec<_> = (0..4)
        .map(|_| tokio::spawn(finish(hook(home.path(), &url))))
        .collect();
    for one in hooks {
        assert!(one.await.unwrap().0.status.success());
    }
    assert_eq!(stub.sent(TOKEN).len(), 1);
    assert_eq!(bearers(&stub), vec![Some("Bearer access-2".to_owned()); 4]);
    assert!(!home.path().join("codex.token.lock").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn b10_fr010_a_refused_renewal_is_recorded_and_disturbs_nobody() {
    for (status, says) in [(400, "sign in again"), (503, "HTTP 503")] {
        let (url, stub) = Stub::start().await;
        let home = tempfile::tempdir().unwrap();
        store(home.path(), &url, -5, -5);
        stub.queue(TOKEN, status, json!({ "error": "invalid_grant" }));
        capture(home.path(), &url).await;
        assert!(bearers(&stub).is_empty());
        let log = log(home.path());
        assert!(log.contains(says), "{status}: {log}");
        assert!(!log.contains("refresh-1") && !log.contains("access-1"));
        assert_eq!(stored(home.path())["refresh_token"], "refresh-1");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn b11_fr011_a_token_goes_only_to_the_origin_signed_in_to() {
    let (signed_in, issuer) = Stub::start().await;
    let (other, stub) = Stub::start().await;
    let home = tempfile::tempdir().unwrap();
    // Valid, and due for renewal: neither token leaves.
    for expires in [600, -5] {
        store(home.path(), &signed_in, expires, -5);
        capture(home.path(), &other).await;
    }
    assert!(stub.seen.lock().unwrap().is_empty());
    assert!(issuer.seen.lock().unwrap().is_empty());
    assert!(log(home.path()).contains("another deployment"));
}

#[tokio::test(flavor = "multi_thread")]
async fn b9_signing_out_ends_this_hooks_sign_in() {
    let (url, stub) = Stub::start().await;
    let home = tempfile::tempdir().unwrap();
    store(home.path(), &url, 600, 420);
    std::fs::write(home.path().join("claude-code.token"), "another").unwrap();
    // The deployment is not reached: the sign-in is kept, and says so.
    stub.queue(REVOKE, 503, json!({}));
    let (output, text) = finish(node("sign-in.mjs", home.path(), &["--out", "codex"])).await;
    assert!(!output.status.success() && text.contains("503"), "{text}");
    assert!(token_file(home.path()).exists());

    let (output, text) = finish(node("sign-in.mjs", home.path(), &["--out", "codex"])).await;
    assert!(output.status.success(), "{text}");
    let revoked = &stub.sent(REVOKE)[1].body;
    for part in [
        "token=refresh-1",
        "token_type_hint=refresh_token",
        "client_id=aicortex-hook-codex",
    ] {
        assert!(revoked.contains(part), "{revoked}");
    }
    assert_eq!(
        stub.sent(CELL_REVOKE)[0].bearer.as_deref(),
        Some("Bearer access-1")
    );
    assert!(!token_file(home.path()).exists());
    assert!(home.path().join("claude-code.token").exists());
    capture(home.path(), &url).await;
    assert!(bearers(&stub).is_empty());
}

/// B-9: once the refresh token is revoked the hook is signed out, whatever
/// becomes of its last access token.
#[tokio::test(flavor = "multi_thread")]
async fn b9_signing_out_is_done_when_only_the_access_token_stays() {
    // Refused, and a redirect, which no request follows.
    for status in [503, 302] {
        let (url, stub) = Stub::start().await;
        let home = tempfile::tempdir().unwrap();
        store(home.path(), &url, 600, 420);
        stub.queue(CELL_REVOKE, status, json!({}));
        let (output, text) = finish(node("sign-in.mjs", home.path(), &["--out", "codex"])).await;
        assert!(output.status.success(), "{status}: {text}");
        assert!(text.contains("until it expires"), "{status}: {text}");
        assert_eq!(stub.sent(REVOKE).len(), 1);
        assert!(!token_file(home.path()).exists(), "{status}");
    }
}

/// Codex runs `notify` without a shell, so the line itself has to find the
/// person's home directory. The program gets the turn as its last argument.
#[tokio::test(flavor = "multi_thread")]
async fn b1_the_codex_notify_line_runs_the_installed_hook() {
    let (url, stub) = Stub::start().await;
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".aicortex");
    std::fs::create_dir(&state).unwrap();
    std::os::unix::fs::symlink(CLIENTS_DIR, state.join("clients")).unwrap();
    store(&state, &url, 600, 420);
    let snippet = std::fs::read_to_string(Path::new(CLIENTS_DIR).join("codex/snippet.txt"));
    let snippet = snippet.unwrap().replace("{{public_url}}", &url);
    let line = snippet
        .lines()
        .find_map(|line| line.strip_prefix("notify = "))
        .unwrap();
    // An array of basic strings is written alike in TOML and JSON.
    let words: Vec<String> = serde_json::from_str(line).unwrap();
    let turn = hook(home.path(), &url)
        .get_args()
        .last()
        .unwrap()
        .to_owned();
    let mut command = Command::new(&words[0]);
    command
        .args(&words[1..])
        .arg(turn)
        .current_dir(home.path())
        .env("HOME", home.path())
        .env_remove("AICORTEX_HOME")
        .env_remove("AICORTEX_ACCESS_TOKEN")
        .env_remove("AICORTEX_TOKEN_FILE")
        .env_remove("AICORTEX_CAPTURE")
        .env_remove("AICORTEX_HOOK_LOG")
        .stdin(Stdio::null());
    let (output, text) = finish(command).await;
    assert!(output.status.success(), "{text}");
    assert_eq!(bearers(&stub), [Some("Bearer access-1".to_owned())]);
}

/// The scripts, the matrix and so the manifest (FR-007) name the same clients.
#[test]
fn b9_the_scripts_sign_in_the_clients_the_matrix_names() {
    let script = std::fs::read_to_string(Path::new(CLIENTS_DIR).join("tokens.mjs")).unwrap();
    let matrix = Matrix::shipped();
    let mut named = 0;
    for name in matrix.names() {
        if let Some(id) = &matrix.get(name).unwrap().hook_client {
            named += 1;
            assert!(script.contains(&format!("\"{id}\"")), "{id}");
            let readme = Path::new(CLIENTS_DIR).join(name).join("README.md");
            let readme = std::fs::read_to_string(readme).unwrap();
            assert!(readme.contains(&format!("sign-in.mjs {name}")), "{name}");
        }
    }
    assert_eq!(script.matches("\"aicortex-hook-").count(), named);
}
