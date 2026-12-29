//! What a report found and how well that was checked (spec 045 B-6, B-7, D-39).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use aicortex_types::coordination_finding::{Aspect, Finding, UNKNOWN, spec_spine_verification};
use aicortex_types::{CoordinationEvent, CoordinationPayload};
use serde_json::{Value, json};

const H1: &str = "cf2907b633ab7b09b345c734e2678b1c36faf355";
const H2: &str = "17ad18b3d4beb52f81b5f5252741ea0a6aa98ccb";

fn finding(aspect: &str, value: &str, commit: Option<&str>) -> Value {
    let mut finding = json!({
        "subject": { "host": "github.com", "repository": "R_1", "object": "pull-request", "id": "7" },
        "aspect": aspect,
        "value": value,
    });
    if let Some(commit) = commit {
        finding["commit"] = json!(commit);
    }
    finding
}

fn read(value: Value) -> Finding {
    serde_json::from_value(value).unwrap()
}

/// Why a value is refused.
fn refused(value: Value) -> String {
    serde_json::from_value::<Finding>(value)
        .unwrap_err()
        .to_string()
}

fn assessment() -> Value {
    json!({
        "integrity": { "outcome": "pass", "raw": "ok" },
        "signature": { "outcome": "pass" },
        "issuerTrust": { "outcome": "pass" },
        "subjectBinding": { "outcome": "pass" },
        "admission": "admit",
        "verifier": {
            "name": "spec-spine", "version": "0.33.0", "verb": "verify", "outputSchema": "1",
            "lookedAt": { "kind": "git", "repository": "https://github.com/statecrafting/rahi",
                "algorithm": "sha1", "commit": H1, "tree": H1 },
            "checkedAt": 1_700_000_000, "outputDigest": "sha256:00", "rootSet": "roots-1"
        }
    })
}

/// Each aspect has its own values, `unknown` is one of all, and a word of another
/// aspect is none.
#[test]
fn an_aspect_takes_its_own_values_and_unknown() {
    for aspect in Aspect::all() {
        let commit = aspect.is_of_a_commit().then_some(H1);
        for value in aspect.values().iter().chain([&UNKNOWN]) {
            let sent = finding(aspect.label(), value, commit);
            assert_eq!(serde_json::to_value(read(sent.clone())).unwrap(), sent);
        }
        let told = refused(finding(aspect.label(), "vellichor", commit));
        assert!(told.contains("finding.value") && !told.contains("vellichor"));
    }
    assert!(refused(finding("pull-request", "approved", None)).contains("finding.value"));
}

/// C09: that a pull request is merged replaces that it is open, and says nothing of
/// the spec.
#[test]
fn c09_only_like_propositions_are_compared() {
    let open = read(finding("pull-request", "open", None));
    let merged = read(finding("pull-request", "merged", None));
    let draft = read(finding("spec-status", "draft", Some(H1)));
    let approved = read(finding("spec-status", "approved", Some(H1)));
    assert!(open.is_comparable(&merged) && open.contradicts(&merged));
    assert!(!merged.is_comparable(&draft) && !merged.contradicts(&draft));
    assert!(draft.contradicts(&approved));
    let mut another = finding("pull-request", "merged", None);
    another["subject"]["id"] = json!("8");
    assert!(!open.is_comparable(&read(another)));
}

/// C10: a check is of one head, and what cannot be seen any more is unknown.
#[test]
fn c10_a_check_holds_for_its_own_commit() {
    let first = read(finding("check", "passed", Some(H1)));
    let second = read(finding("check", "failed", Some(H2)));
    assert!(!first.is_comparable(&second) && !first.contradicts(&second));
    let lost = read(finding("check", UNKNOWN, Some(H1)));
    assert!(first.is_comparable(&lost) && !first.contradicts(&lost));

    assert!(refused(finding("check", "passed", None)).contains("finding.commit"));
    for wrong in ["main", "cf2907b", &H1.to_uppercase()] {
        assert!(refused(finding("check", "passed", Some(wrong))).contains("finding.commit"));
    }
    assert!(refused(finding("pull-request", "open", Some(H1))).contains("finding.commit"));
}

/// The evidence of a finding is in the event, and of its commit.
#[test]
fn a_finding_points_at_evidence_of_its_commit() {
    let provider = |head: &str| {
        json!({ "kind": "provider", "host": "github.com", "repository": "R_1",
            "object": "check-run", "id": "9", "revision": "1", "head": head, "fetchedAt": 1 })
    };
    let event: CoordinationEvent = serde_json::from_value(json!({
        "specversion": "1.0", "id": "o", "source": "urn:test",
        "type": "aicortex.coordination.source-observed.v1",
        "dataschema": "urn:aicortex:coordination:1",
        "data": { "kind": "source-observed", "scope": "s", "conversation": "c",
            "producer": { "name": "cli", "version": "1" }, "actor": "a", "observedAt": 1,
            "evidence": [provider(H1), provider(H2),
                { "kind": "uncommitted", "repository": "urn:r", "checkout": "x" }] }
    }))
    .unwrap();
    let event: &CoordinationPayload = event.payload();
    for (commit, at, fits) in [
        (H1, 0, true),
        (H2, 1, true),
        (H2, 0, false),
        (H1, 2, false),
        (H1, 3, false),
    ] {
        let mut one = finding("check", "passed", Some(commit));
        one["evidence"] = json!([at]);
        assert_eq!(read(one).check_in(event).is_ok(), fits, "{commit} {at}");
    }
    let mut one = finding("pull-request", "open", None);
    one["evidence"] = json!([2]);
    assert!(read(one).check_in(event).is_ok());
}

/// B-7: the answers are read apart, their words do not mix, and none is better than
/// what it rests on.
#[test]
fn an_assessment_does_not_claim_more_than_was_checked() {
    let with = |changes: &[(&str, Value)]| {
        let mut assessment = assessment();
        for (at, value) in changes {
            *assessment.pointer_mut(at).unwrap() = value.clone();
        }
        let mut finding = finding("check", "passed", Some(H1));
        finding["assessment"] = assessment;
        finding
    };
    let sent = with(&[]);
    assert_eq!(serde_json::to_value(read(sent.clone())).unwrap(), sent);

    // Unsigned evidence may be let in, by somebody who trusts no issuer for it.
    let unsigned = ("/signature/outcome", json!("unsigned"));
    let untrusted = ("/issuerTrust/outcome", json!("unknown"));
    read(with(&[unsigned.clone(), untrusted]));
    assert!(refused(with(&[unsigned])).contains("issuerTrust"));
    assert!(refused(with(&[("/verifier/rootSet", Value::Null)])).contains("issuerTrust"));

    // A word of one question is no answer to another.
    for (at, word) in [
        ("/integrity/outcome", "unsigned"),
        ("/issuerTrust/outcome", "not-applicable"),
        ("/signature/outcome", "not-applicable"),
        ("/subjectBinding/outcome", "unsigned"),
    ] {
        refused(with(&[(at, json!(word))]));
    }
    read(with(&[(
        "/subjectBinding/outcome",
        json!("not-applicable"),
    )]));

    // What failed is not let in, and a refusal says why.
    let failed = ("/integrity/outcome", json!("fail"));
    assert!(refused(with(std::slice::from_ref(&failed))).contains("admission"));
    let refusal = ("/admission", json!("refuse"));
    assert!(refused(with(&[failed.clone(), refusal.clone()])).contains("reasonCodes"));
    let mut told = with(&[failed, refusal]);
    told["assessment"]["reasonCodes"] = json!(["digest-mismatch"]);
    read(told);
    let mut told = with(&[]);
    told["assessment"]["reasonCodes"] = json!(["none"]);
    assert!(refused(told).contains("reasonCodes"));

    let checkout = json!({ "kind": "uncommitted", "repository": "urn:r", "checkout": "x" });
    assert!(refused(with(&[("/verifier/lookedAt", checkout)])).contains("lookedAt"));
}

/// What `spec-spine verify` declares nothing about is not verified.
#[test]
fn a_spec_that_declares_nothing_is_not_verified() {
    for (said, read_as) in [
        ("passed", "pass"),
        ("failed", "fail"),
        ("not-declared", UNKNOWN),
        ("PASSED", UNKNOWN),
        ("", UNKNOWN),
    ] {
        assert_eq!(spec_spine_verification(said), read_as);
    }
}
