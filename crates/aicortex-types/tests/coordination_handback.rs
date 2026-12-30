//! What a handback may say (spec 045 B-7, B-9, D-51).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use aicortex_types::coordination_handback::{Handback, RunOutcome};
use serde_json::{Value, json};

const HEAD: &str = "cf2907b633ab7b09b345c734e2678b1c36faf355";

fn handback() -> Value {
    json!({
        "lookedAt": { "kind": "git", "repository": "https://github.com/statecrafting/rahi",
            "algorithm": "sha1", "commit": HEAD, "tree": HEAD },
        "inspected": ["the sign-in page"],
        "changed": [{ "what": "src/slash.rs", "commit": HEAD }, { "what": "a note" }],
        "executed": [{ "command": "cargo test --locked", "outcome": "passed", "commit": HEAD }],
        "skipped": [{ "what": "the live suite", "reason": "no provider here" }],
        "reported": [{ "what": "the pull request is open", "by": "the provider" }]
    })
}

fn refused(value: Value) -> String {
    let error = serde_json::from_value::<Handback>(value).unwrap_err();
    error.to_string()
}

/// It is written as it was read, and only what was looked at is needed.
#[test]
fn a_handback_keeps_what_was_done_apart() {
    let read: Handback = serde_json::from_value(handback()).unwrap();
    assert_eq!(read.parts().executed[0].outcome, RunOutcome::Passed);
    assert_eq!(read.parts().changed[1].commit, None);
    assert_eq!(serde_json::to_value(&read).unwrap(), handback());
    let least = json!({ "lookedAt": handback()["lookedAt"] });
    let read: Handback = serde_json::from_value(least.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), least);
}

/// B-9: no field says "independently verified", and none of the others takes its place.
#[test]
fn a_field_that_is_not_one_of_these_is_refused() {
    for (at, name) in [
        ("", "verified"),
        ("", "independentlyVerified"),
        ("", "authorization"),
        ("/executed/0", "verified"),
        ("/reported/0", "verified"),
        ("/changed/0", "merged"),
        ("/skipped/0", "passed"),
    ] {
        let mut sent = handback();
        sent.pointer_mut(at).unwrap()[name] = json!(true);
        assert!(refused(sent).contains("unknown field"), "{at} {name}");
    }
}

/// Each field is checked, and a refusal names it.
#[test]
fn a_field_out_of_shape_is_refused_by_name() {
    let uncommitted = json!({ "kind": "uncommitted", "checkout": "run-1",
        "repository": "https://github.com/statecrafting/rahi" });
    for (at, wrong, field) in [
        ("/lookedAt", uncommitted, "handback.lookedAt"),
        ("/lookedAt/commit", json!("main"), "evidence.commit"),
        ("/inspected/0", json!(""), "handback.inspected"),
        ("/changed/0/what", json!("a\nb"), "handback.changed.what"),
        (
            "/changed/0/commit",
            json!("cf2907b"),
            "handback.changed.commit",
        ),
        (
            "/executed/0/command",
            json!(" ls"),
            "handback.executed.command",
        ),
        (
            "/executed/0/commit",
            json!("HEAD"),
            "handback.executed.commit",
        ),
        ("/executed/0/outcome", json!("skipped"), "outcome"),
        ("/skipped/0/what", json!(""), "handback.skipped.what"),
        ("/skipped/0/reason", json!(""), "handback.skipped.reason"),
        ("/reported/0/what", json!(""), "handback.reported.what"),
        ("/reported/0/by", json!(""), "handback.reported.by"),
    ] {
        let mut sent = handback();
        *sent.pointer_mut(at).unwrap() = wrong;
        let told = refused(sent);
        assert!(told.contains(field), "{at}: {told}");
    }
    let mut sent = handback();
    sent.as_object_mut().unwrap().remove("lookedAt");
    assert!(refused(sent).contains("lookedAt"));
    for list in ["inspected", "changed", "executed", "skipped", "reported"] {
        let mut sent = handback();
        let one = sent[list][0].clone();
        sent[list] = json!(vec![one; 65]);
        assert!(refused(sent).contains(&format!("handback.{list}")));
    }
}
