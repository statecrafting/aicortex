//! AC-2 of spec 045: a request between two people and their two clients, through the real
//! `aicortex serve` and a real rauthy, over a restart and with a worker that is away.
//!
//! Nothing of the identity is stubbed: rauthy signs each token after a login with PKCE.
//! The second person is made for the run, with a password that is random and never shown.
//!
//! Without `AICORTEX_TEST_RAUTHY_URL` the test skips, and with `AICORTEX_REQUIRE_RAUTHY=1`
//! a skip is a failure. With `AICORTEX_TEST_EVIDENCE` the run writes there, as JSON, what
//! ran and what was answered, without a token or a password.

#![forbid(unsafe_code)]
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
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use aicortex::Aicortex;
use aicortex_store::ScopeId;
use aicortex_types::{ProjectKey, Scope};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rahi_kernel::Manifest;
use rahi_ops::KeySet;
use rahi_types::{Config, Sub};
use reqwest::{Method, StatusCode};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde_json::{Value, json};

const FIRST: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3d01";
const SECOND: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3d02";
const REPOSITORY: &str = "github.com/quillfeather/lantern";
const COMMIT: &str = "cf2907b633ab7b09b345c734e2678b1c36faf355";
const SCOPES: [&str; 3] = [
    "coordination.read",
    "coordination.write",
    "coordination.admin",
];

/// AC-2: request, acknowledgment, acceptance, report and resolution are five events of
/// two people. The worker is away when it is asked and again when it is asked for more,
/// and the process ends in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_two_clients_a_restart_and_a_worker_that_was_away() {
    let Some(env) = live::LiveEnv::from_env("ac2") else {
        return;
    };
    let root = tempfile::tempdir().expect("a temporary root");
    let cell = Deployment::prepare(root.path(), &env).await;
    let serving = cell.serve().await;

    let rauthy = live::Rauthy::new(&env);
    for scope in SCOPES {
        rauthy.create_scope(scope).await;
    }
    let asker = Person::signed_in(&env, "aicortex-asker", &SCOPES).await;
    let other = second_person(&env).await;
    let worker = Person::signed_in(&other, "aicortex-worker", &SCOPES[..2]).await;
    assert_ne!(asker.subject, worker.subject);
    assert_ne!(asker.client, worker.client);

    let on = Board::of(&cell, &asker);
    // The owner of the scope lets each in for its own part, the worker by one client.
    for (who, client, role, repository) in [
        (&asker, None, "owner", None),
        (&asker, None, "resolver", None),
        (&worker, Some(&worker.client), "recipient", Some(REPOSITORY)),
    ] {
        let grant = json!({ "subject": who.subject, "client": client, "role": role,
            "repository": repository });
        let told = on.send(&asker, Method::PUT, "grants", grant).await;
        assert_eq!(told, (StatusCode::OK, json!({ "changed": true })), "{role}");
    }

    // The worker looks, sees nothing, and goes away. Then it is asked.
    let start = on.inbox(&worker).await;
    assert_eq!(start["requests"], json!([]));
    assert_eq!(start["scope"], on.scope);
    let start = start["position"].as_str().unwrap().to_owned();
    let created = on.creates(&asker, FIRST).await;
    assert_eq!(created["work"], "open");

    // It comes back, reads on from where it was, and takes the work. It is gone again
    // before it confirms anything.
    let kinds = ["request-created"];
    assert_eq!(on.kinds_after(&worker, &start).await, kinds);
    let (status, told) = on.step(&worker, FIRST, "work-accepted", 1, me()).await;
    assert_eq!(
        (status, &told["code"]),
        (StatusCode::CONFLICT, &json!("delivery_state")),
        "nothing is delivered before it is fetched"
    );
    on.fetched(&worker, FIRST).await;
    let (status, receipt) = on
        .step(&worker, FIRST, "delivery-acknowledged", 1, me())
        .await;
    assert_eq!(
        (status, &receipt["work"]),
        (StatusCode::OK, &json!("open")),
        "an acknowledgment accepts nothing: {receipt}"
    );
    let (status, told) = on.step(&worker, FIRST, "work-accepted", 1, me()).await;
    assert_eq!(
        (status, &told["work"]),
        (StatusCode::OK, &json!("accepted")),
        "{told}"
    );

    drop(serving);
    let refused = cell.http.get(format!("{}/readyz", cell.origin)).send();
    assert!(refused.await.is_err(), "the process is still there");
    cell.mark("stopped");
    let serving = cell.serve().await;
    cell.mark("started");

    // The asker asks for more while the worker is still away.
    on.creates(&asker, SECOND).await;
    // What was sent before the restart has its first receipt again.
    let (status, mut again) = on
        .step(&worker, FIRST, "delivery-acknowledged", 1, me())
        .await;
    assert_eq!((status, &again["repeated"]), (StatusCode::OK, &json!(true)));
    again["repeated"] = json!(false);
    assert_eq!(again, receipt);

    // It reads on from its old position: all of it, once, and in order.
    let kinds = [
        "request-created",
        "delivery-acknowledged",
        "work-accepted",
        "request-created",
    ];
    assert_eq!(on.kinds_after(&worker, &start).await, kinds);
    let next = on.after(&worker, &start).await["next"].clone();
    let confirm = json!({ "consumer": "main", "position": next });
    let told = on
        .send(&worker, Method::POST, "cursor", confirm.clone())
        .await;
    assert_eq!(
        (told.0, &told.1["code"]),
        (StatusCode::CONFLICT, &json!("not_fetched"))
    );
    on.fetched(&worker, SECOND).await;
    let told = on.send(&worker, Method::POST, "cursor", confirm).await;
    assert_eq!(told.0, StatusCode::OK, "{}", told.1);
    let (_, told) = on.get(&worker, "changes", "&consumer=main").await;
    assert_eq!(told["changes"], json!([]), "there is nothing left");

    // A report resolves nothing, and who works does not resolve.
    let (status, told) = on.step(&worker, FIRST, "work-reported", 2, json!({})).await;
    assert_eq!(
        (status, &told["work"]),
        (StatusCode::OK, &json!("reported")),
        "{told}"
    );
    let found = json!({ "disposition": { "accepted": ["fixed"], "exceptions": {} } });
    let (status, told) = on
        .step(&worker, FIRST, "request-resolved", 3, found.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{told}");
    let (status, told) = on.step(&asker, FIRST, "request-resolved", 3, found).await;
    assert_eq!(
        (status, &told["work"]),
        (StatusCode::OK, &json!("resolved")),
        "{told}"
    );

    // Both read the same end.
    for who in [&asker, &worker] {
        let (status, told) = on.get(who, &one(FIRST), "&revision=1").await;
        assert_eq!(
            (status, &told["work"]),
            (StatusCode::OK, &json!("resolved"))
        );
        let (status, told) = on.get(who, &one(SECOND), "&revision=1").await;
        assert_eq!((status, &told["work"]), (StatusCode::OK, &json!("open")));
    }
    let inbox = on.inbox(&worker).await;
    assert_eq!(inbox["requests"].as_array().unwrap().len(), 1, "{inbox}");
    assert_eq!(inbox["requests"][0]["request"]["id"], SECOND);
    drop(serving);
    cell.keep_evidence(&[&asker, &worker]);
}

/// The first recipient, which is the worker.
fn me() -> Value {
    json!({ "recipient": 0 })
}

fn one(request: &str) -> String {
    format!("requests/{request}")
}

/// Somebody who signed in through a client of their own.
struct Person {
    subject: String,
    client: String,
    token: String,
}

impl Person {
    async fn signed_in(env: &live::LiveEnv, name: &str, scopes: &[&str]) -> Self {
        let rauthy = live::Rauthy::new(env);
        let client = rauthy.register(name).await;
        rauthy
            .configure_client(&client, &[&env.origin], scopes)
            .await;
        let token = rauthy.login(&client, scopes).await;
        let said = live::claims(&token);
        assert_eq!(said["azp"], client);
        Self {
            subject: said["sub"].as_str().expect("a subject").to_owned(),
            client,
            token,
        }
    }
}

/// Make another person in the rauthy of `env`, who signs in with a password.
async fn second_person(env: &live::LiveEnv) -> live::LiveEnv {
    let mut random = [0_u8; 24];
    SystemRandom::new().fill(&mut random).expect("randomness");
    let password = format!("Aa1!{}", URL_SAFE_NO_PAD.encode(random));
    let email = "worker@localhost.test";
    let names = json!({ "email": email, "given_name": "Worker", "family_name": "Lantern",
        "language": "en", "roles": [] });
    let http = reqwest::Client::default();
    let send = async |method: Method, path: String, body: &Value| {
        let request = http
            .request(method, format!("{}/auth/v1/{path}", env.origin))
            .header("user-agent", "aicortex-live")
            .header("authorization", format!("API-Key {}", env.api_key))
            .header("content-type", "application/json");
        let answer = request.body(body.to_string()).send().await.unwrap();
        let status = answer.status();
        let said = answer.text().await.unwrap();
        assert!(
            status.is_success(),
            "the second person: {path}: {status} {said}"
        );
        serde_json::from_str::<Value>(&said).expect("a person")
    };
    let made = send(Method::POST, "users".to_owned(), &names).await;
    let mut ready = names;
    ready["password"] = json!(password);
    ready["enabled"] = json!(true);
    ready["email_verified"] = json!(true);
    let id = made["id"].as_str().expect("an id");
    send(Method::PUT, format!("users/{id}"), &ready).await;
    let mut other = env.clone();
    other.user = email.to_owned();
    other.password = password;
    other
}

/// One scope of a person, and what is sent about it.
struct Board<'a> {
    cell: &'a Deployment,
    owner: String,
    scope: String,
}

impl<'a> Board<'a> {
    fn of(cell: &'a Deployment, owner: &Person) -> Self {
        let scope = Scope::project(
            Sub::new(&*owner.subject),
            ProjectKey::new("almanac").unwrap(),
        );
        Self {
            cell,
            owner: owner.subject.clone(),
            scope: ScopeId::of(&scope).as_str().to_owned(),
        }
    }

    async fn send(
        &self,
        who: &Person,
        method: Method,
        path: &str,
        mut body: Value,
    ) -> (StatusCode, Value) {
        body["scope"] = json!({ "kind": "project", "project": "almanac", "owner": self.owner });
        self.cell.ask(who, method, path, Some(body)).await
    }

    async fn get(&self, who: &Person, path: &str, more: &str) -> (StatusCode, Value) {
        let path = format!("{path}?project=almanac&owner={}{more}", self.owner);
        self.cell.ask(who, Method::GET, &path, None).await
    }

    async fn inbox(&self, who: &Person) -> Value {
        let (status, told) = self.get(who, "inbox", "&consumer=main").await;
        assert_eq!(status, StatusCode::OK, "{told}");
        told
    }

    async fn fetched(&self, who: &Person, request: &str) {
        let (status, told) = self.get(who, &one(request), "&revision=1").await;
        assert_eq!(status, StatusCode::OK, "{told}");
    }

    async fn after(&self, who: &Person, position: &str) -> Value {
        let more = format!("&consumer=main&after={position}");
        let (status, told) = self.get(who, "changes", &more).await;
        assert_eq!(status, StatusCode::OK, "{told}");
        told
    }

    async fn kinds_after(&self, who: &Person, position: &str) -> Vec<String> {
        let told = self.after(who, position).await;
        let changes = told["changes"].as_array().unwrap().iter();
        changes
            .map(|one| one["kind"].as_str().unwrap().to_owned())
            .collect()
    }

    fn event(&self, who: &Person, kind: &str, request: &str, version: Option<u64>) -> Value {
        let mut data = json!({
            "kind": kind, "scope": self.scope, "conversation": "lantern",
            "request": { "id": request, "revision": 1 },
            "producer": { "name": "aicortex-live", "version": "1" },
            "actor": who.subject, "observedAt": 1_767_200_000
        });
        if let Some(version) = version {
            data["expectedVersion"] = json!(version);
        }
        json!({
            "specversion": "1.0", "id": format!("{kind}-{request}"),
            "source": "urn:test:live", "type": format!("aicortex.coordination.{kind}.v1"),
            "dataschema": "urn:aicortex:coordination:1", "data": data
        })
    }

    async fn creates(&self, who: &Person, request: &str) -> Value {
        let content = json!({
            "owner": who.subject,
            "recipients": [{ "repository": REPOSITORY }],
            "subject": "the lantern does not light",
            "baseline": {
                "kind": "git", "repository": format!("https://{REPOSITORY}"),
                "algorithm": "sha1", "commit": COMMIT, "tree": COMMIT
            },
            "requestedResult": "a lantern that lights",
            "acceptance": [{ "id": "fixed", "text": "it lights" }],
            "priority": "normal"
        });
        let event = self.event(who, "request-created", request, None);
        let body = json!({ "event": event, "content": content });
        let (status, told) = self.send(who, Method::POST, "requests", body).await;
        assert_eq!(status, StatusCode::CREATED, "{told}");
        told
    }

    async fn step(
        &self,
        who: &Person,
        request: &str,
        kind: &str,
        version: u64,
        mut body: Value,
    ) -> (StatusCode, Value) {
        body["event"] = self.event(who, kind, request, Some(version));
        let path = format!("{}/transitions", one(request));
        self.send(who, Method::POST, &path, body).await
    }
}

/// How long the process may take to be ready.
const READY_WITHIN: Duration = Duration::from_secs(180);

/// The real binary over one data directory, beside a rauthy that it did not start.
struct Deployment {
    env: BTreeMap<String, String>,
    log: PathBuf,
    origin: String,
    http: reqwest::Client,
    /// Each request and its answer, as far as it may be kept, and when the process ended
    /// and began again among them.
    answers: Mutex<Vec<Value>>,
}

impl Deployment {
    async fn prepare(root: &Path, live: &live::LiveEnv) -> Self {
        let loopback = || format!("127.0.0.1:{}", free_port());
        let listen = loopback();
        let env: BTreeMap<String, String> = [
            ("RAHI_PUBLIC_URL", live.origin.clone()),
            ("RAHI_LISTEN_ADDR", listen.clone()),
            ("RAHI_DATA_DIR", root.join("data").display().to_string()),
            ("RAHI_HIQLITE_API_ADDR", loopback()),
            ("RAHI_HIQLITE_RAFT_ADDR", loopback()),
            ("RAHI_RAUTHY_ADDR", live.loopback_addr()),
            ("RAHI_RAUTHY_MODE", "required".to_owned()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
        for verb in ["first-boot", "migrate"] {
            let output = command(&env).arg(verb).output().unwrap();
            let complaint = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{verb}: {complaint}");
        }
        // What `supervise` does for a rauthy that it started.
        let token = root.join("data/keys/rauthy_admin_token");
        std::fs::write(token, &live.api_key).expect("the admin token is kept");
        let config = Config::from_env(&env).expect("the environment is well formed");
        let manifest = Manifest::parse(Aicortex::MANIFEST).expect("the manifest parses");
        rahi_ops::supervise::custody_client(&config, &KeySet::of(&config), &manifest)
            .await
            .expect("the cell's own client is registered");
        Self {
            env,
            log: root.join("serve.log"),
            origin: format!("http://{listen}"),
            http: reqwest::Client::default(),
            answers: Mutex::default(),
        }
    }

    async fn serve(&self) -> Serving {
        let log = std::fs::File::create(&self.log).unwrap();
        let child = command(&self.env)
            .arg("serve")
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .expect("serve starts");
        let mut serving = Serving(child);
        let deadline = Instant::now() + READY_WITHIN;
        loop {
            if let Some(status) = serving.0.try_wait().unwrap() {
                panic!("serve ended with {status}:\n{}", self.said());
            }
            let answer = self.http.get(format!("{}/readyz", self.origin));
            let answer = answer.timeout(Duration::from_secs(5)).send();
            if answer.await.is_ok_and(|answer| answer.status() == 200) {
                return serving;
            }
            assert!(Instant::now() < deadline, "not ready:\n{}", self.said());
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn ask(
        &self,
        who: &Person,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let url = format!("{}/api/v1/coordination/{path}", self.origin);
        let mut request = self.http.request(method.clone(), url);
        request = request.bearer_auth(&who.token);
        if let Some(body) = &body {
            let json = "application/json";
            request = request.header("content-type", json).body(body.to_string());
        }
        let answer = request.send().await.expect("the cell answers");
        let status = answer.status();
        let said = answer.text().await.unwrap();
        let said: Value = serde_json::from_str(&said).unwrap_or(Value::Null);
        self.answers.lock().unwrap().push(json!({
            "client": who.client, "asked": format!("{method} {path}"), "sent": body,
            "status": status.as_u16(), "answer": said,
        }));
        (status, said)
    }

    fn mark(&self, process: &str) {
        let mark = json!({ "process": process });
        self.answers.lock().unwrap().push(mark);
    }

    /// Write what ran and what was answered to where the run asks for it.
    fn keep_evidence(&self, people: &[&Person]) {
        let Ok(path) = std::env::var("AICORTEX_TEST_EVIDENCE") else {
            return;
        };
        let binary = std::fs::read(env!("CARGO_BIN_EXE_aicortex")).unwrap();
        let hash = digest(&SHA256, &binary);
        let hash: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let who = people.iter();
        let who: Vec<_> = who
            .map(|one| json!({ "subject": one.subject, "client": one.client }))
            .collect();
        let kept = json!({
            "binary_sha256": hash,
            "rauthy_image": std::env::var("AICORTEX_TEST_RAUTHY_IMAGE").ok(),
            "identity": "signed by rauthy after a login with PKCE; nothing is stubbed",
            "people": who,
            "answers": *self.answers.lock().unwrap(),
        });
        let text = serde_json::to_string_pretty(&kept).unwrap();
        for one in people {
            assert!(!text.contains(&one.token), "a token is never kept");
        }
        std::fs::write(path, text).expect("the evidence is written");
    }

    fn said(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

struct Serving(Child);

impl Drop for Serving {
    fn drop(&mut self) {
        // The signal a deployment stops it with, so the store closes.
        let id = self.0.id().to_string();
        let _ = Command::new("kill").args(["-TERM", &id]).status();
        for _ in 0..200 {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(env: &BTreeMap<String, String>) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aicortex"));
    command.env_clear().envs(env);
    command
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    listener.local_addr().unwrap().port()
}
