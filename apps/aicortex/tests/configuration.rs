//! `docs/configuration.md` against what the code reads (spec 043 B-4, FR-002).
//!
//! There is no single config type: the product reads its settings in several
//! crates and the chassis has its own (D-6). So the product's settings are the
//! quoted `AICORTEX_` names in the sources, and the chassis's are its public
//! constants.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rahi_types::Config;

const DOCUMENT: &str = include_str!("../../../docs/configuration.md");

/// The columns of a settings table after the name.
const COLUMNS: [&str; 4] = ["default", "accepts", "while running", "owner"];

/// Each setting's row, by name.
fn rows() -> BTreeMap<&'static str, Vec<&'static str>> {
    let mut rows = BTreeMap::new();
    for line in DOCUMENT.lines().filter(|line| line.starts_with("| `")) {
        let mut cells = line.trim_matches('|').split(" | ").map(str::trim);
        let name = cells.next().unwrap().trim_matches('`');
        let before = rows.insert(name, cells.collect());
        assert!(before.is_none(), "{name} has two rows");
    }
    rows
}

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|kind| kind == "rs") {
            found.push(path);
        }
    }
}

/// The quoted `AICORTEX_` names in `text`, comments left out.
fn quoted_settings(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(|line| line.split('"').skip(1).step_by(2))
        .filter(|name| {
            name.strip_prefix("AICORTEX_").is_some_and(|rest| {
                !rest.is_empty()
                    && rest.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
        })
        .map(str::to_owned)
        .collect()
}

fn product_settings() -> BTreeSet<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    sources(&root.join("apps/aicortex/src"), &mut files);
    for entry in std::fs::read_dir(root.join("crates")).unwrap() {
        let source = entry.unwrap().path().join("src");
        if source.is_dir() {
            sources(&source, &mut files);
        }
    }
    files
        .iter()
        .flat_map(|path| quoted_settings(&std::fs::read_to_string(path).unwrap()))
        .collect()
}

/// The variables that fill the chassis's `Config`. The pattern has no rest, so
/// a field that rahi adds stops this from compiling until it is named here.
fn config_settings(config: Config) -> Vec<&'static str> {
    let Config {
        public_url: _,
        data_dir: _,
        hiqlite:
            rahi_types::HiqliteConfig {
                api_addr: _,
                raft_addr: _,
            },
        rauthy_addr: _,
        // Derived from the public URL.
        cookie_scheme: _,
        trusted_proxy_hops: _,
        otlp_endpoint: _,
    } = config;
    vec![
        rahi_types::config::ENV_PUBLIC_URL,
        rahi_types::config::ENV_DATA_DIR,
        rahi_types::config::ENV_HIQLITE_API_ADDR,
        rahi_types::config::ENV_HIQLITE_RAFT_ADDR,
        rahi_types::config::ENV_RAUTHY_ADDR,
        rahi_types::config::ENV_TRUSTED_PROXY_HOPS,
        rahi_types::config::ENV_OTLP_ENDPOINT,
    ]
}

fn chassis_settings() -> BTreeSet<&'static str> {
    let env = BTreeMap::from([(rahi_types::config::ENV_PUBLIC_URL, "https://memory.example")]);
    let mut settings = config_settings(Config::from_env(&env).unwrap());
    settings.extend([
        rahi_cli::serve::ENV_LISTEN_ADDR,
        rahi_cli::serve::ENV_RAUTHY_MODE,
        rahi_cli::serve::ENV_LEDGER_ARCHIVE_DIR,
        rahi_cli::serve::ENV_MAX_CONCURRENT_STREAMS,
        rahi_cli::serve::ENV_STREAM_DRAIN_TIMEOUT,
        rahi_cli::serve::ENV_STATIC_DIR,
        rahi_cli::serve::ENV_DENIAL_DRAIN_TIMEOUT,
        rahi_edge::obs::ENV_RING_CAPACITY,
        rahi_idp::back_channel::ENV_RAUTHY_URL,
        rahi_idp::back_channel::ENV_RAUTHY_CA,
        rahi_idp::registration::ENV_REGISTRATION,
        rahi_idp::registration::ENV_REGISTRATION_INTERVAL,
        rahi_ops::ENV_HIQ_NODES,
        rahi_ops::ENV_STORE_CLIENT,
        rahi_ops::migrate::ENV_DEPLOYMENT_REFS,
        rahi_ops::rauthy_env::ENV_HQL_RAFT_PORT,
        rahi_ops::rauthy_env::ENV_HQL_API_PORT,
        rahi_ops::rauthy_env::ENV_NODE_ID,
        rahi_ops::rauthy_env::ENV_POD_INDEX,
        rahi_ops::rauthy_env::ENV_RAUTHY_HQL_NODES,
        rahi_ops::rauthy_env::ENV_RAUTHY_HQL_LISTEN_ADDR,
        rahi_ops::rauthy_env::ENV_RAUTHY_TRUSTED_PROXIES,
        rahi_ops::backup::ENV_S3_ENDPOINT,
        rahi_ops::backup::ENV_S3_REGION,
        rahi_ops::backup::ENV_S3_ACCESS_KEY,
        rahi_ops::backup::ENV_S3_SECRET_KEY,
        rahi_ops::backup::ENV_S3_PATH_STYLE,
        rahi_ops::binding::ENV_ARTIFACT_IMAGE,
        rahi_ops::binding::ENV_POD_NAME,
        rahi_ops::binding::ENV_RAUTHY_IMAGE,
        rahi_ops::supervise::ENV_RAUTHY_BIN,
    ]);
    settings.into_iter().collect()
}

/// FR-002: what the code reads and what the document describes are the same.
#[test]
fn fr002_every_setting_has_a_row_and_every_row_is_a_setting() {
    let product = product_settings();
    assert!(product.len() >= 23, "only {} settings read", product.len());
    let mut read: BTreeSet<&str> = product.iter().map(String::as_str).collect();
    read.extend(chassis_settings());
    let documented: BTreeSet<&str> = rows().into_keys().collect();
    let missing: Vec<_> = read.difference(&documented).collect();
    let unknown: Vec<_> = documented.difference(&read).collect();
    assert!(
        missing.is_empty() && unknown.is_empty(),
        "not in docs/configuration.md: {missing:?}; documented and not read: {unknown:?}"
    );
}

/// B-4: each row answers the four questions.
#[test]
fn b4_every_row_states_default_range_reload_and_owner() {
    for (name, cells) in rows() {
        assert_eq!(cells.len(), COLUMNS.len(), "{name}: {cells:?}");
        for (cell, column) in cells.iter().zip(COLUMNS) {
            assert!(!cell.is_empty(), "{name} does not state its {column}");
        }
        assert!(
            cells
                .get(2)
                .is_some_and(|when| ["restart", "next command"].contains(when)),
            "{name}: {cells:?}"
        );
    }
}

/// B-4: the defaults that the code names are the documented ones.
#[test]
fn b4_the_documented_defaults_are_the_codes() {
    let rows = rows();
    for (name, default) in [
        (
            rahi_cli::serve::ENV_LISTEN_ADDR,
            rahi_cli::serve::DEFAULT_LISTEN_ADDR.to_owned(),
        ),
        (
            rahi_cli::serve::ENV_LEDGER_ARCHIVE_DIR,
            rahi_cli::serve::DEFAULT_LEDGER_ARCHIVE_DIR.to_owned(),
        ),
        (
            rahi_cli::serve::ENV_DENIAL_DRAIN_TIMEOUT,
            rahi_cli::serve::DEFAULT_DENIAL_DRAIN_TIMEOUT
                .as_secs()
                .to_string(),
        ),
        (
            rahi_cli::serve::ENV_MAX_CONCURRENT_STREAMS,
            rahi_edge::StreamOptions::default()
                .max_concurrent_streams
                .to_string(),
        ),
        (
            rahi_cli::serve::ENV_STREAM_DRAIN_TIMEOUT,
            rahi_edge::StreamOptions::default()
                .drain_timeout
                .as_secs()
                .to_string(),
        ),
        (
            rahi_edge::obs::ENV_RING_CAPACITY,
            rahi_edge::obs::DEFAULT_CAPACITY.to_string(),
        ),
        (
            rahi_idp::registration::ENV_REGISTRATION,
            rahi_idp::Registration::default().as_str().to_owned(),
        ),
        (
            rahi_types::config::ENV_DATA_DIR,
            rahi_types::config::DEFAULT_DATA_DIR.to_owned(),
        ),
        (
            rahi_types::config::ENV_HIQLITE_API_ADDR,
            rahi_types::config::DEFAULT_HIQLITE_API_ADDR.to_owned(),
        ),
        (
            rahi_types::config::ENV_HIQLITE_RAFT_ADDR,
            rahi_types::config::DEFAULT_HIQLITE_RAFT_ADDR.to_owned(),
        ),
        (
            rahi_types::config::ENV_RAUTHY_ADDR,
            rahi_types::config::DEFAULT_RAUTHY_ADDR.to_owned(),
        ),
        (
            rahi_ops::rauthy_env::ENV_HQL_RAFT_PORT,
            rahi_ops::rauthy_env::DEFAULT_HQL_RAFT_PORT.to_string(),
        ),
        (
            rahi_ops::rauthy_env::ENV_HQL_API_PORT,
            rahi_ops::rauthy_env::DEFAULT_HQL_API_PORT.to_string(),
        ),
        (
            rahi_ops::supervise::ENV_RAUTHY_BIN,
            rahi_ops::supervise::DEFAULT_RAUTHY_BIN.to_owned(),
        ),
        (
            aicortex_embed::config::ENV_MAX_TOKENS,
            aicortex_embed::static_model::DEFAULT_MAX_TOKENS.to_string(),
        ),
    ] {
        let stated = rows.get(name).and_then(|cells| cells.first()).unwrap();
        assert!(
            stated.starts_with(&format!("`{default}`")),
            "{name}: the code's default is {default}, the document says {stated}"
        );
    }
}

/// B-9, FR-006: the document names the registration setting and its values.
#[test]
fn fr006_the_document_explains_who_may_register_a_client() {
    for value in ["open", "token", "off"] {
        assert!(DOCUMENT.contains(&format!("- `{value}`: ")), "{value}");
    }
}

#[test]
fn a_quoted_name_is_a_setting_and_a_mentioned_one_is_not() {
    let found = quoted_settings(
        "let a = env.get(\"AICORTEX_ONE\");\n// \"AICORTEX_TWO\"\nformat!(\"AICORTEX_THREE is wrong\")",
    );
    assert_eq!(found, BTreeSet::from(["AICORTEX_ONE".to_owned()]));
}
