//! The coordination event, read and refused (spec 045 B-2, B-3, B-6).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use aicortex_types::{
    CoordinationEvent, CoordinationKind, CoordinationPayload, DeliveryState, EvidenceRef,
    ExtensionValue, RequestContent, WorkState,
};
use serde_json::{Value, json};

const COMMIT: &str = "cf2907b633ab7b09b345c734e2678b1c36faf355";

/// A report about a request, with every optional part.
fn report() -> Value {
    json!({
        "specversion": "1.0",
        "id": "handback-7",
        "source": "https://cli.example/runs",
        "type": "aicortex.coordination.work-reported.v1",
        "dataschema": "urn:aicortex:coordination:1",
        "datacontenttype": "application/json",
        "subject": "a handback",
        "time": "2026-12-27T20:00:00Z",
        "traceparent": "00-ab-cd-01",
        "attempt": 2,
        "data": {
            "kind": "work-reported",
            "scope": "scope-x",
            "conversation": "case-1",
            "request": { "id": "request-q", "revision": 2 },
            "producer": { "name": "statecraft-cli", "version": "1.4.0" },
            "actor": "agent-a",
            "run": "run-1",
            "recipients": [
                { "repository": "github.com/statecrafting/rahi" },
                { "scope": "scope-y", "role": "resolver" }
            ],
            "correlation": "release-3",
            "causation": { "source": "/requests", "id": "created-1" },
            "expectedVersion": 4,
            "supersedes": [{ "source": "https://cli.example/runs", "id": "handback-6" }],
            "evidence": [
                {
                    "kind": "git",
                    "repository": "https://github.com/statecrafting/rahi",
                    "algorithm": "sha1",
                    "commit": COMMIT,
                    "tree": COMMIT,
                    "path": "README.md",
                    "blob": COMMIT,
                    "branch": "main"
                },
                {
                    "kind": "uncommitted",
                    "repository": "https://github.com/statecrafting/rahi",
                    "checkout": "run-1"
                },
                {
                    "kind": "provider",
                    "host": "github.com",
                    "repository": "R_1",
                    "object": "pull-request",
                    "id": "PR_9",
                    "revision": "W/abc",
                    "head": COMMIT,
                    "fetchedAt": 1_798_400_000,
                    "url": "https://github.com/statecrafting/rahi/pull/9"
                }
            ],
            "body": "body-1",
            "observedAt": 1_798_400_100,
            "occurredAt": 1_798_400_050
        }
    })
}

/// What reading `event` is refused with. It is read from text, as it arrives.
fn refusal(event: &Value) -> String {
    serde_json::from_str::<CoordinationEvent>(&event.to_string())
        .expect_err("it is refused")
        .to_string()
}

/// The report with `data.<field>` set, or taken out for `null`.
fn with(field: &str, value: Value) -> Value {
    let mut event = report();
    let data = event["data"].as_object_mut().unwrap();
    if value.is_null() {
        data.remove(field);
    } else {
        data.insert(field.to_owned(), value);
    }
    event
}

/// The report as an event of `kind`.
fn as_kind(mut event: Value, kind: &str) -> Value {
    event["type"] = json!(format!("aicortex.coordination.{kind}.v1"));
    event["data"]["kind"] = json!(kind);
    event
}

#[test]
fn an_event_reads_back_what_was_sent() {
    let event: CoordinationEvent = serde_json::from_value(report()).unwrap();
    assert_eq!(serde_json::to_value(&event).unwrap(), report());
    assert_eq!(event.identity().id.as_str(), "handback-7");
    assert_eq!(event.subject(), Some("a handback"));
    assert_eq!(event.time(), Some("2026-12-27T20:00:00Z"));
    let evidence = event.payload().parts().evidence.iter();
    let mutable: Vec<_> = evidence.map(EvidenceRef::is_mutable).collect();
    assert_eq!(mutable, [false, true, false]);
}

#[test]
fn every_kind_has_its_own_type() {
    assert_eq!(CoordinationKind::all().len(), 13);
    for kind in CoordinationKind::all() {
        let event = as_kind(report(), kind.label());
        let read: CoordinationEvent = serde_json::from_value(event).unwrap();
        assert_eq!(read.payload().parts().kind, *kind);
    }
    let mut event = report();
    event["type"] = json!("aicortex.coordination.request-resolved.v1");
    assert!(refusal(&event).starts_with("type: "), "{}", refusal(&event));
}

/// B-2: another version, an unknown field or an unknown kind is refused by name.
#[test]
fn what_version_1_does_not_have_is_refused() {
    for (attribute, value) in [
        ("specversion", "0.3"),
        ("dataschema", "urn:aicortex:coordination:2"),
        ("datacontenttype", "text/plain"),
        ("source", "https://user:hidden@cli.example/runs"),
    ] {
        let mut event = report();
        event[attribute] = json!(value);
        let said = refusal(&event);
        assert!(said.starts_with(&format!("{attribute}: ")), "{said}");
        assert!(!said.contains("hidden"), "{said}");
    }
    assert!(refusal(&with("approved", json!(true))).contains("`approved`"));
    let said = refusal(&as_kind(report(), "work-approved"));
    assert!(said.contains("kind: \"work-approved\""), "{said}");
}

/// B-2: an extension is kept apart, whatever it is called.
#[test]
fn an_extension_never_reaches_the_payload() {
    let mut event = report();
    event["role"] = json!("owner");
    event["actor"] = json!("somebody");
    let read: CoordinationEvent = serde_json::from_value(event).unwrap();
    assert_eq!(read.payload().parts().actor.as_str(), "agent-a");
    let kept: Vec<_> = read.extensions().iter().collect();
    assert_eq!(kept.len(), 4);
    assert_eq!(kept[0].0, "actor");
    assert_eq!(kept[1], ("attempt", &ExtensionValue::Integer(2)));

    for (name, value) in [
        ("data_base64", json!("AA==")),
        ("Trace", json!("x")),
        ("nested", json!({ "a": 1 })),
        ("large", json!(5_000_000_000_u64)),
    ] {
        let mut event = report();
        event[name] = value;
        assert!(refusal(&event).starts_with("extension: "), "{name}");
    }
    let twice = report().to_string().replacen('{', "{\"attempt\":1,", 1);
    let said = serde_json::from_str::<CoordinationEvent>(&twice).unwrap_err();
    assert!(said.to_string().starts_with("extension: "), "{said}");
}

#[test]
fn a_kind_says_what_it_needs() {
    let missing = |event: &Value, field: &str| {
        let said = refusal(event);
        assert!(said.starts_with(&format!("{field}: required by")), "{said}");
    };
    for kind in CoordinationKind::all() {
        let event = as_kind(with("request", Value::Null), kind.label());
        if kind.names_request() {
            missing(&event, "request");
        } else {
            serde_json::from_value::<CoordinationEvent>(event).unwrap();
        }
    }
    let event = as_kind(with("evidence", Value::Null), "source-observed");
    missing(&event, "evidence");
    let event = as_kind(with("supersedes", Value::Null), "observation-corrected");
    missing(&event, "supersedes");
    assert!(refusal(&with("observedAt", Value::Null)).contains("observedAt"));
    let zero = with("request", json!({ "id": "request-q", "revision": 0 }));
    assert!(refusal(&zero).contains("nonzero"), "{}", refusal(&zero));
}

#[test]
fn a_list_is_bounded_and_a_recipient_is_somebody() {
    for (value, field) in [
        (with("recipients", json!([{}])), "recipients"),
        (
            with("recipients", json!(vec![json!({ "role": "owner" }); 65])),
            "recipients",
        ),
        (
            with(
                "evidence",
                json!(vec![report()["data"]["evidence"][1].clone(); 257]),
            ),
            "evidence",
        ),
    ] {
        assert!(refusal(&value).starts_with(&format!("{field}: ")));
    }
}

/// B-6: a branch or a short id is no identity, and a URL has no credential.
#[test]
fn evidence_names_one_revision() {
    for (item, field, value) in [
        (0, "commit", json!("main")),
        (0, "commit", json!(&COMMIT[..12])),
        (0, "algorithm", json!("sha256")),
        (0, "path", Value::Null),
        (
            2,
            "url",
            json!("https://x-access-token:hidden@github.com/a/b"),
        ),
        (2, "revision", json!("")),
        (2, "verified", json!(true)),
    ] {
        let mut event = report();
        event["data"]["evidence"][item][field] = value;
        let said = refusal(&event);
        assert!(
            said.contains("evidence.") || said.contains("`verified`"),
            "{said}"
        );
        assert!(!said.contains("hidden"), "{said}");
    }
}

/// The check is the same for a payload that was built and not read.
#[test]
fn a_built_payload_is_checked_too() {
    let read: CoordinationEvent = serde_json::from_value(report()).unwrap();
    let mut parts = read.payload().parts().clone();
    parts.request = None;
    assert!(CoordinationPayload::new(parts).is_err());
    let mut parts = read.payload().parts().clone();
    if let Some(EvidenceRef::Git { tree, .. }) = parts.evidence.first_mut() {
        *tree = "main".to_owned();
    }
    assert!(CoordinationPayload::new(parts).is_err());
}

/// C21: two processes of one client and one person are told apart.
#[test]
fn c21_two_runs_of_one_actor_are_told_apart() {
    let read = |event: Value| serde_json::from_value::<CoordinationEvent>(event).unwrap();
    let (one, two) = (read(report()), read(with("run", json!("run-2"))));
    let (one, two) = (one.payload().parts(), two.payload().parts());
    assert_eq!((&one.actor, &one.producer), (&two.actor, &two.producer));
    assert_ne!(one.run, two.run);
}

/// C22: a report is not a resolution, and an acknowledgment is not acceptance.
#[test]
fn c22_the_states_are_words_of_their_own() {
    let ends: Vec<_> = WorkState::all()
        .iter()
        .filter(|state| state.is_terminal())
        .map(|state| state.label())
        .collect();
    assert_eq!(ends, ["resolved", "cancelled", "superseded"]);
    assert_eq!(DeliveryState::all().len(), 4);
    assert!("accepted".parse::<DeliveryState>().is_err());
    assert!("acknowledged".parse::<WorkState>().is_err());
}

/// The content of a request, with every optional part.
fn request() -> Value {
    json!({
        "owner": "owner-1",
        "recipients": [{ "repository": "github.com/statecrafting/rahi" }],
        "subject": "the trailing slash",
        "baseline": report()["data"]["evidence"][0],
        "requestedResult": "a fix and its test",
        "acceptance": [
            { "id": "fixed", "text": "both forms sign in", "humanDecision": false },
            { "id": "agreed", "text": "the owner has seen it", "humanDecision": true }
        ],
        "priority": "high",
        "deadline": 1_798_500_000,
        "dependencies": [{ "id": "request-p", "revision": 1 }],
        "evidenceNeeded": ["the check run of the fix"],
        "machineResolvable": false,
        "follows": { "id": "request-o", "revision": 3 }
    })
}

#[test]
fn the_content_of_a_request_reads_back_as_it_was_written() {
    let read: RequestContent = serde_json::from_value(request()).unwrap();
    assert!(read.needs_human());
    assert_eq!(serde_json::to_value(&read).unwrap(), request());
}

#[test]
fn a_request_out_of_shape_is_refused_by_the_name_of_its_field() {
    let rahi = json!({ "repository": "github.com/statecrafting/rahi" });
    let site = json!({ "repository": "github.com/statecrafting/site" });
    let criterion = request()["acceptance"][0].clone();
    let uncommitted = report()["data"]["evidence"][1].clone();
    let waits = json!({ "id": "request-p", "revision": 2 });
    for (field, value, says) in [
        ("recipients", json!([]), "recipients: required by a request"),
        ("recipients", json!([{}]), "recipients: names nobody"),
        (
            "recipients",
            json!([rahi, rahi]),
            "recipients: names one twice",
        ),
        (
            "recipients",
            json!([rahi, site]),
            "more than one repository",
        ),
        ("acceptance", json!([]), "acceptance: required by a request"),
        (
            "acceptance",
            json!([criterion, criterion]),
            "acceptance.id: is used twice",
        ),
        ("baseline", uncommitted, "baseline: can change"),
        ("requestedResult", json!(""), "requestedResult: is empty"),
        ("evidenceNeeded", json!([" x"]), "evidenceNeeded: is padded"),
        (
            "dependencies",
            json!([waits, waits]),
            "names one request twice",
        ),
        (
            "dependencies",
            json!([{ "id": "p", "revision": 0 }]),
            "nonzero",
        ),
        (
            "priority",
            json!("asap"),
            "priority: \"asap\" is not one of",
        ),
        (
            "machineResolvable",
            json!(true),
            "machineResolvable: contradicts",
        ),
        ("approvedBy", json!("a human"), "unknown field `approvedBy`"),
    ] {
        let mut wrong = request();
        wrong[field] = value;
        let refused = serde_json::from_value::<RequestContent>(wrong)
            .expect_err(field)
            .to_string();
        assert!(refused.contains(says), "{field}: {refused}");
    }
}
