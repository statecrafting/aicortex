//! The verdicts of the product's readiness checks (spec 043 B-6, D-20). The
//! served answer is tested in `metrics.rs`.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

use aicortex::readiness::{COUNT_VALID_FOR, DeadLetterCount, model_verdict};
use aicortex_embed::{EmbeddingConfig, ModelId, ModelRevision};
use rahi_types::UnixSeconds;

const SECOND: Duration = Duration::from_secs(1);

fn says(count: &DeadLetterCount, at: Instant) -> Option<String> {
    count.verdict(at).err().map(|e| e.to_string())
}

#[test]
fn b6_no_count_passes_only_for_the_first_minutes() {
    let start = Instant::now();
    let count = DeadLetterCount::new(start);
    assert_eq!(says(&count, start), None);
    assert_eq!(says(&count, start + COUNT_VALID_FOR), None);
    let late = says(&count, start + COUNT_VALID_FOR + SECOND).unwrap();
    assert!(late.contains("not counted"), "{late}");
}

#[test]
fn b6_a_partial_count_of_none_does_not_renew_the_time() {
    let start = Instant::now();
    let count = DeadLetterCount::new(start);
    let end = start + COUNT_VALID_FOR;
    count.record(0, false, end);
    assert_eq!(says(&count, end), None);
    assert!(says(&count, end + SECOND).is_some());

    count.record(0, true, end + SECOND);
    assert_eq!(says(&count, end + SECOND), None);
    assert_eq!(says(&count, end + SECOND + COUNT_VALID_FOR), None);
    assert!(says(&count, end + SECOND * 2 + COUNT_VALID_FOR).is_some());
}

#[test]
fn b6_one_dead_letter_fails_until_a_whole_count_finds_none() {
    let start = Instant::now();
    for whole in [true, false] {
        let count = DeadLetterCount::new(start);
        count.record(1, whole, start);
        let found = says(&count, start).unwrap();
        assert!(found.contains("1 dead letter"), "{found}");
        // A partial count that found none did not look everywhere.
        count.record(0, false, start);
        assert!(says(&count, start).is_some());
        count.record(0, true, start);
        assert_eq!(says(&count, start), None);
    }
}

fn config(pairs: &[(&str, &str)]) -> EmbeddingConfig {
    let env: BTreeMap<String, String> = pairs
        .iter()
        .map(|(name, value)| (format!("AICORTEX_EMBED_{name}"), (*value).to_owned()))
        .collect();
    EmbeddingConfig::from_env(&env).unwrap()
}

fn local(models: &Path) -> EmbeddingConfig {
    let digest = "0".repeat(64);
    config(&[
        ("PROVIDER", "local"),
        ("MODEL", "model-a"),
        ("DIMS", "4"),
        ("MODELS_DIR", models.to_str().unwrap()),
        ("WEIGHTS_FILE", "a.safetensors"),
        ("WEIGHTS_URL", "https://models.example/a.safetensors"),
        ("WEIGHTS_SHA256", &digest),
        ("TOKENIZER_FILE", "a.json"),
        ("TOKENIZER_URL", "https://models.example/a.json"),
        ("TOKENIZER_SHA256", &digest),
    ])
}

fn active(config: &EmbeddingConfig, id: &str) -> ModelRevision {
    let shape = config.shape().unwrap();
    ModelRevision {
        model_id: ModelId::new(id).unwrap(),
        revision: 1,
        dims: shape.dims,
        normalized: shape.normalized,
        first_seen: UnixSeconds::new(1),
        active: true,
    }
}

#[test]
fn b6_the_active_model_must_be_one_this_process_can_serve() {
    let models = tempfile::tempdir().unwrap();
    let local = local(models.path());
    let model = active(&local, "model-a");
    let says = |config: &EmbeddingConfig, model: Option<&ModelRevision>| {
        model_verdict(config, model).err().map(|e| e.to_string())
    };

    // No active model: nothing to resolve, with or without a provider.
    assert_eq!(says(&EmbeddingConfig::Disabled, None), None);
    assert_eq!(says(&local, None), None);

    let absent = says(&local, Some(&model)).unwrap();
    assert!(absent.contains("absent"), "{absent}");
    for file in ["a.safetensors", "a.json"] {
        assert!(says(&local, Some(&model)).is_some());
        std::fs::write(models.path().join(file), b"x").unwrap();
    }
    assert_eq!(says(&local, Some(&model)), None);

    let mut wider = model.clone();
    wider.dims += 1;
    for (config, model) in [
        (&EmbeddingConfig::Disabled, &model),
        (&local, &active(&local, "model-b")),
        (&local, &wider),
    ] {
        let other = says(config, Some(model)).unwrap();
        assert!(other.contains("not configured to serve"), "{other}");
    }

    // This build has no transport for a remote provider (015 D-27).
    let remote = config(&[
        ("PROVIDER", "remote"),
        ("MODEL", "model-a"),
        ("DIMS", "4"),
        ("ENDPOINT", "https://models.example/v1/embeddings"),
    ]);
    assert!(says(&remote, Some(&active(&remote, "model-a"))).is_some());
}
