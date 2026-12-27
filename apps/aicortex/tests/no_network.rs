//! FR-001 and FR-006 (spec 041): with the shipped manifest, `aicortex serve`
//! captures, embeds, extracts, curates and recalls, and keeps its queries where
//! a scope's owner asked for that, without one attempt to leave the machine.
//!
//! The real binary runs twice over one data directory: the first run captures,
//! embeds and extracts, and the second, whose curation schedule starts with a
//! round, splits a long memory and recalls. A stub on loopback stands in for
//! rauthy's documents, and signs the tokens.
//!
//! On Linux all of it happens in a network namespace that has a loopback device
//! and no route. The kernel counts what a namespace could not route and every
//! UDP datagram, a name lookup's included, so the test reads those counters
//! rather than sampling sockets: an attempt is seen however short it was. It
//! ends by making such attempts itself, to show that they are counted. Elsewhere
//! the same cycle runs without the namespace.

#![forbid(unsafe_code)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use aicortex::Aicortex;
use aicortex_embed::{EmbeddingConfig, NoTransport, operator};
use axum::Json;
use axum::handler::HandlerWithoutStateExt;
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rahi_cli::Booted;
use rahi_idp::{IdpConfig, Resource};
use rahi_kernel::Manifest;
use rahi_ops::KeySet;
use rahi_types::{Config, Sub};
use reqwest::Method;
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::rsa::PublicKeyComponents;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use safetensors::Dtype;
use safetensors::tensor::TensorView;
use serde_json::{Value, json};

const TOKENIZER: &str = r#"{
  "normalizer": {"type": "BertNormalizer", "lowercase": true},
  "pre_tokenizer": {"type": "BertPreTokenizer"},
  "model": {"type": "WordPiece", "unk_token": "[UNK]",
            "vocab": {"[UNK]": 0, "red": 1, "green": 2, "blue": 3}}
}"#;

/// Two names for the extractor, and a word the tokenizer knows.
const SHORT: &str = "Alice works at Acme. Her favourite colour is red.";

/// Long enough for the atomizer at its smallest setting.
const LONG: &str = "The green room is where the weekly planning takes place every Monday morning. \
    The blue room is kept free for visitors who arrive without an appointment. \
    The archive in the cellar is only opened for the auditors in the month of March. \
    The spare keys hang behind the front desk next to the list of telephone numbers.";

/// Which test makes this file its own child process inside the namespace.
const CHILD: &str = "fr001_child_runs_the_cycle";
const INSIDE: &str = "AICORTEX_TEST_NO_ROUTE";

/// FR-001 and FR-006, inside a namespace with no route.
#[cfg(target_os = "linux")]
#[test]
fn fr001_fr006_a_full_cycle_makes_no_outbound_attempt() {
    let probe = |command: &mut Command| {
        let quiet = command.stdout(Stdio::null()).stderr(Stdio::null());
        quiet.status().is_ok_and(|status| status.success())
    };
    let user = ["--user", "--map-root-user", "--net"];
    let mut unshare = if probe(Command::new("unshare").args(user).arg("true")) {
        let mut unshare = Command::new("unshare");
        unshare.args(user);
        unshare
    } else if std::env::var_os("CI").is_some() {
        // A runner whose kernel keeps user namespaces from ordinary processes.
        let mut unshare = Command::new("sudo");
        unshare.args(["-n", "unshare", "--net"]);
        unshare
    } else {
        panic!(
            "this test needs a network namespace: allow unprivileged user namespaces, \
             or run it as root"
        );
    };
    let output = unshare
        .args(["sh", "-c", "ip link set lo up && exec \"$@\"", "sh", "env"])
        .arg(format!("{INSIDE}=1"))
        .arg(std::env::current_exe().unwrap())
        .args([CHILD, "--exact", "--nocapture"])
        .output()
        .expect("unshare runs");
    let said = String::from_utf8_lossy(&output.stdout);
    let complaint = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}\n{complaint}");
    assert!(said.contains("no attempt to leave"), "{said}\n{complaint}");
}

/// The child: the cycle, and then what the namespace's kernel counted. In an
/// ordinary run of the tests it does nothing.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_child_runs_the_cycle() {
    if std::env::var_os(INSIDE).is_none() {
        return;
    }
    let routes = std::fs::read_to_string("/proc/net/route").unwrap();
    assert_eq!(routes.lines().count(), 1, "there is a route: {routes}");
    cycle().await;
    assert_eq!(attempts(), BTreeMap::new(), "something tried to leave");

    // The counters see an attempt of each kind.
    let before = attempts();
    let connected = tokio::net::TcpStream::connect("192.0.2.1:443").await;
    assert!(connected.is_err());
    let connected = attempts();
    assert_ne!(connected, before, "a connection was not counted");
    let found = tokio::net::lookup_host("models.invalid:443").await;
    assert!(found.is_err());
    assert_ne!(attempts(), connected, "a name lookup was not counted");
    println!("no attempt to leave");
}

/// What this namespace could not route, and every datagram it sent, by counter,
/// without the zeros. The cycle itself speaks TCP on loopback alone.
#[cfg(target_os = "linux")]
fn attempts() -> BTreeMap<String, u64> {
    const COUNTED: [&str; 5] = [
        "Ip.OutNoRoutes",
        "Udp.OutDatagrams",
        "Udp.NoPorts",
        "Ip6OutNoRoutes",
        "Udp6OutDatagrams",
    ];
    let mut counters = BTreeMap::new();
    let table = std::fs::read_to_string("/proc/net/snmp").unwrap();
    let lines: Vec<&str> = table.lines().collect();
    for pair in lines.chunks(2) {
        let (group, names) = pair[0].split_once(':').unwrap();
        let values = pair[1].split_once(':').unwrap().1;
        for (name, value) in names.split_whitespace().zip(values.split_whitespace()) {
            counters.insert(format!("{group}.{name}"), value.to_owned());
        }
    }
    // Absent where the kernel has no IPv6, which then has nothing to count.
    let six = std::fs::read_to_string("/proc/net/snmp6").unwrap_or_default();
    for line in six.lines() {
        if let Some((name, value)) = line.split_once(char::is_whitespace) {
            counters.insert(name.to_owned(), value.trim().to_owned());
        }
    }
    assert!(counters.contains_key(COUNTED[0]), "{counters:?}");
    COUNTED
        .iter()
        .filter_map(|name| Some((*name, counters.get(*name)?.parse().ok()?)))
        .filter(|(_, count)| *count != 0)
        .map(|(name, count)| (name.to_owned(), count))
        .collect()
}

/// Elsewhere there is no namespace to run in, and the cycle still has to work.
#[cfg(not(target_os = "linux"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_child_runs_the_cycle() {
    let _ = (CHILD, INSIDE);
    cycle().await;
}

/// The cycle, over again on fresh ports when another process took one between
/// the moment it was chosen and the moment it was bound.
async fn cycle() {
    for _ in 0..5 {
        if cycle_on_fresh_ports().await.is_some() {
            return;
        }
    }
    panic!("a port was taken in every attempt");
}

/// How long one step may take.
const READY_WITHIN: Duration = Duration::from_secs(120);

/// What a process says that found its port taken.
const TAKEN: &str = "Address already in use";

/// Capture, embed, extract, curate and recall through `aicortex serve`. `None`
/// when a port was taken.
async fn cycle_on_fresh_ports() -> Option<()> {
    let manifest = Manifest::parse(Aicortex::MANIFEST).expect("the shipped manifest parses");
    assert!(manifest.resources.egress.is_empty());
    let root = tempfile::tempdir().expect("a temporary root");
    let issuer = Issuer::start().await;
    let cell = Deployment::prepare(root.path(), &issuer, &manifest).await?;

    let serving = cell.serve().await?;
    let on = json!({ "enabled": true });
    cell.ok(Method::PUT, "/query-capture", Some(on)).await;
    let mut ids = Vec::new();
    for text in [SHORT, LONG] {
        let body = json!({ "candidates": [{ "kind": "observation", "text": text }] });
        let said = cell.ok(Method::POST, "/capture", Some(body)).await;
        ids.push(said["results"][0]["id"].as_str().expect("an id").to_owned());
    }
    cell.until("the extracted entities", async || {
        let found = cell.ok(Method::GET, "/entities", None).await;
        found.to_string().contains("Acme")
    })
    .await;
    // The vector channel ranks a memory only by an embedding of it.
    cell.until("the embeddings", async || {
        let found = cell.search("red").await;
        ranked(&found, "vector") == ids.len()
    })
    .await;
    let split = json!({ "enabled": true, "thresholds": {
        "atomize_over_bytes": 200, "atomize_min_bytes": 1, "atomize_max_bytes": 200,
    } });
    let atomize = "/curation/workers/atomize";
    cell.ok(Method::PUT, atomize, Some(split)).await;
    drop(serving);

    let serving = cell.serve().await?;
    cell.until("the curation run", async || {
        let view = cell.ok(Method::GET, "/curation", None).await;
        let runs = view["runs"].as_array().unwrap();
        runs.iter().any(|run| {
            run["worker"] == "atomize"
                && run["state"] == "completed"
                && run["created"].as_u64().is_some_and(|made| made > 1)
        })
    })
    .await;
    let found = cell.search("Where do the spare keys hang?").await;
    let hits = found["hits"].as_array().unwrap();
    assert!(!hits.is_empty(), "{found}");
    assert!(
        hits.iter().all(|hit| hit["id"] != json!(ids[1])),
        "the memory that was split is still recalled: {found}"
    );
    let status = cell.ok(Method::GET, "/status", None).await;
    assert_eq!(status["egress"], json!([]));
    assert_eq!(status["features"], json!([]));
    assert_eq!(status["outbound_calls"], json!({}));
    let kept = &status["query_capture"][0];
    assert_eq!(kept["enabled"], true, "{status}");
    assert!(kept["held"].as_u64().unwrap() > 1, "{status}");
    drop(serving);
    Some(())
}

/// How many memories `channel` ranked, by the trace of an answer.
fn ranked(found: &Value, channel: &str) -> usize {
    let channels = found["trace"]["per_channel"].as_array().unwrap();
    let found = channels.iter().find(|at| at["channel"] == channel).unwrap();
    usize::try_from(found["count"].as_u64().unwrap()).unwrap()
}

/// The keys of a stand-in for rauthy, and where it answers.
struct Issuer {
    pair: RsaKeyPair,
    address: String,
    origin: String,
}

const KEY_ID: &str = "no-network-test";

impl Issuer {
    async fn start() -> Self {
        // `ring` signs with an RSA key and does not make one.
        let made = Command::new("openssl")
            .args(["genpkey", "-algorithm", "RSA"])
            .args(["-pkeyopt", "rsa_keygen_bits:2048"])
            .stderr(Stdio::null())
            .output()
            .expect("openssl runs");
        let pem = String::from_utf8(made.stdout).unwrap();
        let body: String = pem.lines().filter(|line| !line.starts_with('-')).collect();
        let pair = RsaKeyPair::from_pkcs8(&STANDARD.decode(body).unwrap()).unwrap();
        let public = PublicKeyComponents::<Vec<u8>>::from(pair.public());
        let keys = json!({ "keys": [{
            "kty": "RSA", "alg": "RS256", "use": "sig", "kid": KEY_ID,
            "n": URL_SAFE_NO_PAD.encode(&public.n), "e": URL_SAFE_NO_PAD.encode(&public.e),
        }] });

        let origin = format!("http://127.0.0.1:{}", free_port());
        let env = BTreeMap::from([("RAHI_PUBLIC_URL", origin.as_str())]);
        let idp = IdpConfig::derive(&Config::from_env(&env).unwrap(), "aicortex").unwrap();
        let at = |path: &str| format!("{}{path}", idp.issuer);
        let document = json!({
            "issuer": idp.issuer,
            "authorization_endpoint": at("oidc/authorize"),
            "token_endpoint": at("oidc/token"),
            "userinfo_endpoint": at("oidc/userinfo"),
            "end_session_endpoint": at("oidc/logout"),
            "jwks_uri": at("oidc/certs"),
        });
        let answer = async move |uri: Uri| match uri.path() {
            rahi_idp::DISCOVERY_PATH => Json(document).into_response(),
            "/auth/v1/oidc/certs" => Json(keys).into_response(),
            "/auth/v1/health" => "ok".into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, answer.into_make_service()).await });
        Self {
            pair,
            address,
            origin,
        }
    }

    /// An access token of one person for the cell at `config`.
    fn token(&self, config: &Config) -> String {
        let idp = IdpConfig::derive(config, "aicortex").unwrap();
        let resource = Resource::derive(&idp).unwrap();
        let now = aicortex_embed::unix_now().get();
        let part = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let input = [
            part(json!({ "alg": "RS256", "typ": "JWT", "kid": KEY_ID })),
            part(json!({
                "iss": resource.authorization_server(),
                "aud": ["test-client", self.origin],
                "sub": "sub-alice", "azp": "test-client",
                "iat": now, "nbf": now, "exp": now + 600,
                "jti": "no-network",
                "scope": "memory.read memory.write memory.admin",
            })),
        ]
        .join(".");
        let mut signature = vec![0_u8; self.pair.public().modulus_len()];
        let random = SystemRandom::new();
        self.pair
            .sign(&RSA_PKCS1_SHA256, &random, input.as_bytes(), &mut signature)
            .unwrap();
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature))
    }
}

struct Deployment {
    env: BTreeMap<String, String>,
    log: std::path::PathBuf,
    origin: String,
    token: String,
    http: reqwest::Client,
}

impl Deployment {
    /// Keys, schema, the client secret, and the local model in place and active.
    /// `None` when a port was taken.
    async fn prepare(root: &Path, issuer: &Issuer, manifest: &Manifest) -> Option<Self> {
        let models = root.join("models");
        std::fs::create_dir_all(&models).unwrap();
        let weights = weights();
        std::fs::write(models.join("model.safetensors"), &weights).unwrap();
        std::fs::write(models.join("tokenizer.json"), TOKENIZER).unwrap();
        let listen = issuer.origin.strip_prefix("http://").unwrap();
        let loopback = || format!("127.0.0.1:{}", free_port());
        let env: BTreeMap<String, String> = [
            ("PATH", std::env::var("PATH").unwrap_or_default()),
            ("RAHI_PUBLIC_URL", issuer.origin.clone()),
            ("RAHI_LISTEN_ADDR", listen.to_owned()),
            ("RAHI_DATA_DIR", root.join("data").display().to_string()),
            ("RAHI_HIQLITE_API_ADDR", loopback()),
            ("RAHI_HIQLITE_RAFT_ADDR", loopback()),
            ("RAHI_RAUTHY_ADDR", issuer.address.clone()),
            ("RAHI_RAUTHY_MODE", "required".to_owned()),
            ("AICORTEX_EMBED_PROVIDER", "local".to_owned()),
            ("AICORTEX_EMBED_MODEL", "static-no-network".to_owned()),
            ("AICORTEX_EMBED_DIMS", "2".to_owned()),
            ("AICORTEX_EMBED_MODELS_DIR", models.display().to_string()),
            (
                "AICORTEX_EMBED_WEIGHTS_FILE",
                "model.safetensors".to_owned(),
            ),
            (
                "AICORTEX_EMBED_WEIGHTS_URL",
                "https://models.invalid/m".to_owned(),
            ),
            ("AICORTEX_EMBED_WEIGHTS_SHA256", sha(&weights)),
            ("AICORTEX_EMBED_TOKENIZER_FILE", "tokenizer.json".to_owned()),
            (
                "AICORTEX_EMBED_TOKENIZER_URL",
                "https://models.invalid/t".to_owned(),
            ),
            ("AICORTEX_EMBED_TOKENIZER_SHA256", sha(TOKENIZER.as_bytes())),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
        for verb in ["first-boot", "migrate"] {
            let output = command(&env).arg(verb).output().unwrap();
            let complaint = String::from_utf8_lossy(&output.stderr);
            if complaint.contains(TAKEN) {
                return None;
            }
            assert!(output.status.success(), "{verb}: {complaint}");
        }
        let config = Config::from_env(&env).unwrap();
        let secret = KeySet::of(&config).path(rahi_ops::CLIENT_SECRET_FILE);
        std::fs::write(secret, "of the stand-in, which asks for none").unwrap();

        // What the operator's activation route calls (015 D-21).
        let booted = match Booted::open::<Aicortex>(&env).await {
            Ok(booted) => booted,
            Err(error) if error.message().contains(TAKEN) => return None,
            Err(error) => panic!("the deployment does not open: {error}"),
        };
        operator::activate_configured(
            &EmbeddingConfig::from_env(&env).unwrap(),
            manifest,
            None,
            &Sub::new("aicortex-operator"),
            NoTransport,
            &booted.store.handle(),
            aicortex_embed::unix_now(),
        )
        .await
        .expect("the local model activates");
        booted.store.shutdown().await.expect("the store closes");
        Some(Self {
            token: issuer.token(&config),
            env,
            log: root.join("serve.log"),
            origin: issuer.origin.clone(),
            http: reqwest::Client::default(),
        })
    }

    /// `aicortex serve`, once it is ready. `None` when a port was taken.
    async fn serve(&self) -> Option<Serving> {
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
            // One that has ended says why, and nothing is worth waiting for.
            if let Some(status) = serving.0.try_wait().unwrap() {
                let said = self.said();
                assert!(said.contains(TAKEN), "serve ended with {status}:\n{said}");
                return None;
            }
            // Whoever took the port may accept a connection and never answer.
            let answer = self.http.get(format!("{}/readyz", self.origin));
            let answer = answer.timeout(Duration::from_secs(5)).send();
            if answer.await.is_ok_and(|answer| answer.status() == 200) {
                return Some(serving);
            }
            assert!(Instant::now() < deadline, "not ready:\n{}", self.said());
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let url = format!("{}/api/v1{path}", self.origin);
        let mut request = self.http.request(method, url).bearer_auth(&self.token);
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let answer = request.send().await.expect("the cell answers");
        let status = answer.status();
        let said = answer.text().await.unwrap();
        assert!(
            status.is_success(),
            "{path}: {status} {said}\n{}",
            self.said()
        );
        serde_json::from_str(&said).unwrap()
    }

    async fn search(&self, query: &str) -> Value {
        let body = json!({ "query": query });
        self.ok(Method::POST, "/search", Some(body)).await
    }

    async fn until(&self, what: &str, condition: impl AsyncFn() -> bool) {
        let deadline = Instant::now() + READY_WITHIN;
        while !condition().await {
            assert!(Instant::now() < deadline, "no {what}:\n{}", self.said());
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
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

fn weights() -> Vec<u8> {
    let data: Vec<u8> = [9.0_f32, 9.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let view = TensorView::new(Dtype::F32, vec![4, 2], &data).unwrap();
    let tensors = [(aicortex_embed::static_model::EMBEDDINGS_TENSOR, view)];
    safetensors::serialize(tensors, None).unwrap()
}

fn sha(bytes: &[u8]) -> String {
    let hash = digest(&SHA256, bytes);
    let bytes = hash.as_ref().iter();
    bytes.map(|byte| format!("{byte:02x}")).collect()
}
