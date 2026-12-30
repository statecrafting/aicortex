//! The fixture of nine repositories, from the first dispatch to the third (spec 045 B-9,
//! FR-012). `fixtures/scenarios.md` says what it expects.

use super::*;

/// The recipients, under names that mean nothing. The subject that works for each has the
/// same one. [`SITE`] is the one that the fixture calls the site.
const NINE: [&str; 9] = [
    "acorn", "birch", "cedar", "daisy", "elder", "fern", "gorse", "hazel", "iris",
];
/// Commits of no repository.
const HEAD: &str = "1111111111111111111111111111111111111111";
const NEXT: &str = "2222222222222222222222222222222222222222";
const SITE: usize = 7;
const SILENT: usize = 8;
const WHERE: &str = "project=almanac&owner=quillfeather";

fn id(at: usize) -> String {
    format!("0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3d{at:02}")
}

fn asked_of(at: usize, result: &str) -> Value {
    let mut asked = content();
    asked["recipients"] = json!([{ "repository": NINE[at] }]);
    asked["requestedResult"] = json!(result);
    asked["baseline"]["repository"] = json!("https://example.org/meadow");
    asked["baseline"]["commit"] = json!(HEAD);
    asked["baseline"]["tree"] = json!(HEAD);
    asked["subject"] = json!("a small change");
    asked
}

/// `opened`, with a grant for each of the nine.
async fn nine() -> Cell {
    let cell = opened().await;
    let grants = NINE.map(|name| {
        let with = [&scope_id(), name].map(rahi_store::Value::from);
        rahi_store::Statement::with_params(
            "INSERT INTO coordination_grant (scope_id, subject, client, role, repository,
                 may_cancel, granted_by, granted)
             VALUES (?1, ?2, '', 'recipient', ?2, 0, 'quillfeather', 1)",
            with.to_vec(),
        )
    });
    cell.store.handle().txn(grants.to_vec()).await.unwrap();
    cell
}

/// One dispatch to all nine.
#[derive(Debug, Default)]
struct Round {
    /// The packets, by the place of their repository.
    packets: Vec<(usize, Value)>,
    /// The places of those that have none.
    unchanged: Vec<usize>,
    /// Where the next one starts.
    position: String,
}

impl Round {
    /// Which repositories have a packet, and of which revision.
    fn asks(&self) -> Vec<(usize, u64)> {
        let revision = |packet: &Value| packet["request"]["revision"].as_u64().unwrap();
        let packets = self.packets.iter();
        packets
            .map(|(at, packet)| (*at, revision(packet)))
            .collect()
    }
}

/// The owner renders the packets of all nine after a position. It is handed to nobody by
/// that.
async fn dispatch(cell: &Cell, after: Option<&str>) -> Round {
    let mut round = Round::default();
    for (at, name) in NINE.iter().enumerate() {
        let mut path = format!("packets?{WHERE}&consumer=nine&repository={name}");
        if let Some(after) = after {
            path = format!("{path}&after={after}");
        }
        let (status, told) = get(cell, "asker", &path).await;
        assert_eq!(status, StatusCode::OK, "{told}");
        assert_eq!(told["omitted"], json!([]));
        let list = |list: &str| told[list].as_array().unwrap().clone();
        for packet in list("packets") {
            assert_eq!(packet["request"]["id"], id(at));
            assert_eq!(packet["authorization"], "none_held_here");
            round.packets.push((at, packet));
        }
        for one in list("unchanged") {
            assert_eq!(one["id"], id(at));
            round.unchanged.push(at);
        }
        if at == 0 {
            // What comes while the others are rendered is in the next round too.
            round.position = told["position"].as_str().unwrap().to_owned();
        }
    }
    round
}

async fn act(cell: &Cell, by: &str, kind: &str, at: usize, version: Option<u64>, rest: Value) {
    let body = sent(by, kind, &id(at), version, &rest);
    let path = format!("{REQUESTS}/{}/transitions", id(at));
    let (status, told) = post(cell, &path, &person(by), &body).await;
    assert_eq!(status, StatusCode::OK, "{kind} {at}: {told}");
}

/// The recipient takes its own packet, which delivers it, and says that it has it.
async fn acknowledges(cell: &Cell, at: usize) {
    let name = NINE[at];
    let path = format!("packets?{WHERE}&consumer=own&repository={name}");
    let (_, told) = get(cell, name, &path).await;
    let packets = told["packets"].as_array().unwrap();
    assert_eq!(packets.len(), 1, "{told}");
    assert_eq!(packets[0]["delivery"], "delivered");
    let rest = json!({ "recipient": 0 });
    let mut body = sent(name, "delivery-acknowledged", &id(at), None, &rest);
    let revision = &packets[0]["request"]["revision"];
    body["event"]["data"]["request"]["revision"] = revision.clone();
    body["event"]["id"] = json!(format!("received-{at}-{revision}"));
    let path = format!("{REQUESTS}/{}/transitions", id(at));
    let (status, told) = post(cell, &path, &person(name), &body).await;
    assert_eq!(status, StatusCode::OK, "{at}: {told}");
}

/// Report from outside, with what `rest` has besides the event. Returns the receipt.
async fn reports(cell: &Cell, by: &str, kind: &str, at: usize, name: &str, rest: &Value) -> Value {
    let mut body = sent(by, kind, &id(at), None, rest);
    body["event"]["id"] = json!(name);
    body["event"]["data"]["evidence"] = json!([{ "kind": "uncommitted", "checkout": "run-1",
        "repository": "https://example.org/meadow" }]);
    let (status, told) = post(cell, INGEST, &person(by), &body).await;
    assert_eq!(status, StatusCode::CREATED, "{told}");
    told
}

fn found_of(object: &str, aspect: &str, value: &str, commit: Option<&str>) -> Value {
    let mut finding = json!({
        "subject": { "host": "example.org", "repository": "meadow", "object": object, "id": "one" },
        "aspect": aspect, "value": value
    });
    if let Some(commit) = commit {
        finding["commit"] = json!(commit);
    }
    finding
}

/// A handback that ran something and has a claim from somebody else.
fn handback(claim: &str) -> Value {
    json!({
        "lookedAt": { "kind": "git", "repository": "https://example.org/meadow",
            "algorithm": "sha1", "commit": HEAD, "tree": HEAD },
        "changed": [{ "what": "the record", "commit": NEXT }],
        "executed": [{ "command": "run the checks", "outcome": "passed", "commit": NEXT }],
        "reported": [{ "what": claim, "by": "the owner" }]
    })
}

/// How many handbacks each of the nine has, none of which is verified.
async fn came_back(cell: &Cell) -> Vec<usize> {
    let mut all = Vec::new();
    for (at, name) in NINE.iter().enumerate() {
        let path = format!("requests/{}/handbacks?{WHERE}", id(at));
        let (status, told) = get(cell, "asker", &path).await;
        assert_eq!(status, StatusCode::OK, "{told}");
        let reports = told["reports"].as_array().unwrap();
        for one in reports {
            assert_eq!(
                (&one["handback"], &one["step"]),
                (&json!("given"), &json!(false))
            );
            assert_eq!((&one["by"], &one["revision"]), (&json!(name), &json!(1)));
            assert_eq!(one["verified"], json!([]));
        }
        all.push(reports.len());
    }
    all
}

/// Each open request with its revision, its work and its one delivery.
async fn stand(cell: &Cell) -> Vec<(String, u64, String, String)> {
    let sent = view(cell, "asker", "outbox", "").await;
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let requests = sent["requests"].as_array().unwrap().iter();
    let mut all: Vec<_> = requests
        .map(|one| {
            assert_eq!(one["deliveries"].as_array().unwrap().len(), 1);
            let request = &one["request"];
            let revision = request["revision"].as_u64().unwrap();
            let delivery = text(&one["deliveries"][0]["state"]);
            (text(&request["id"]), revision, text(&one["work"]), delivery)
        })
        .collect();
    all.sort();
    all
}

/// What stands for `r`, as aspect and value.
async fn known(cell: &Cell) -> Vec<(String, String)> {
    let (status, told) = get(cell, "r", &format!("findings?{WHERE}")).await;
    assert_eq!(status, StatusCode::OK, "{told}");
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let known = told["known"].as_array().unwrap().iter();
    let mut all: Vec<_> = known
        .flat_map(|one| {
            let findings = one["findings"].as_array().unwrap().iter();
            findings.map(|it| (text(&one["aspect"]), text(&it["value"])))
        })
        .collect();
    all.sort();
    all
}

/// FR-012: one packet for each recipient; a later update of the site; and after that only
/// what changed or is not answered. No request is there twice, and no approval that a
/// handback tells of changes what anybody may do or what is built.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr012_nine_repositories_are_asked_again_only_for_what_changed() {
    let cell = nine().await;
    for at in 0..NINE.len() {
        let rest = json!({ "content": asked_of(at, "a first result") });
        let body = sent("asker", "request-created", &id(at), None, &rest);
        // Sent twice, it is one request.
        for status in [StatusCode::CREATED, StatusCode::OK] {
            let done = post(&cell, REQUESTS, &person("asker"), &body).await;
            assert_eq!(done.0, status, "{}", done.1);
        }
    }
    let grants = cell.rows("coordination_grant").await;
    let first = dispatch(&cell, None).await;
    let each: Vec<_> = (0..NINE.len()).map(|at| (at, 1)).collect();
    assert_eq!(first.asks(), each);
    assert_eq!(first.unchanged, Vec::<usize>::new());
    for (at, packet) in &first.packets {
        assert_eq!(packet["delivery"], "pending");
        let said = opened_envelope(&packet["said"], &id(*at));
        assert_eq!(said["repository"], NINE[*at]);
        assert_eq!(said["content"]["requestedResult"], "a first result");
        assert_eq!(said["content"]["acceptance"][0]["id"], "fixed");
    }

    // One handback each. All but the last also say that they have the request.
    for (at, name) in NINE.iter().enumerate() {
        if at != SILENT {
            acknowledges(&cell, at).await;
        }
        let rest = json!({ "handback": handback("it may be published") });
        let told = reports(&cell, name, "work-reported", at, "first", &rest).await;
        assert_eq!(told["relation"], "current");
    }
    assert_eq!(came_back(&cell).await, [1; 9]);

    // The site again: a record is approved on its branch, and nothing is built for it. The
    // provider says that the pull request with the approval is still open.
    let before = dispatch(&cell, None).await.position;
    let rest = json!({
        "handback": handback("the record is approved"),
        "findings": [
            found_of("spec", "spec-status", "approved", Some(NEXT)),
            found_of("spec", "implementation", "n-a", Some(NEXT)),
        ]
    });
    reports(&cell, NINE[SITE], "work-reported", SITE, "second", &rest).await;
    // Its own handback is an answer and asks nothing of it again.
    let answered = dispatch(&cell, Some(&before)).await;
    assert_eq!(answered.asks(), [(SILENT, 1)]);
    let open = json!({ "findings": [found_of("pull-request", "pull-request", "open", None)] });
    reports(&cell, "r", "source-observed", SITE, "provider", &open).await;

    let mut expected = [1; 9];
    expected[SITE] = 2;
    assert_eq!(came_back(&cell).await, expected);
    let stood = stand(&cell).await;
    let as_asked = |at: usize, revision: u64, delivery: &str| {
        (id(at), revision, "open".to_owned(), delivery.to_owned())
    };
    let nine: Vec<_> = (0..NINE.len())
        .map(|at| {
            let answered = if at == SILENT {
                "pending"
            } else {
                "acknowledged"
            };
            as_asked(at, 1, answered)
        })
        .collect();
    assert_eq!(
        stood, nine,
        "no request twice, and none moved by a handback"
    );
    // Nothing is merged, released or deployed, and nothing is built: only what was said.
    let said = [
        ("implementation", "n-a"),
        ("pull-request", "open"),
        ("spec-status", "approved"),
    ];
    let said = said.map(|(aspect, value)| (aspect.to_owned(), value.to_owned()));
    assert_eq!(known(&cell).await, said);
    assert_eq!(cell.rows("coordination_grant").await, grants);

    // The second dispatch has what changed and what is not answered. The provider's word is
    // what moved the site's request.
    let second = dispatch(&cell, Some(&before)).await;
    assert_eq!(second.asks(), [(SITE, 1), (SILENT, 1)]);
    assert_eq!(second.unchanged, [0, 1, 2, 3, 4, 5, 6]);

    // The owner decides, and three are asked for something else.
    acknowledges(&cell, SILENT).await;
    for at in 0..3 {
        let rest = json!({ "content": asked_of(at, "another result") });
        act(&cell, "asker", "request-revised", at, Some(1), rest).await;
    }
    let third = dispatch(&cell, Some(&second.position)).await;
    assert_eq!(third.asks(), [(0, 2), (1, 2), (2, 2)]);
    assert_eq!(third.unchanged, [3, 4, 5, 6, SITE, SILENT]);
    for (at, packet) in &third.packets {
        assert_eq!(packet["delivery"], "pending");
        let said = opened_envelope(&packet["said"], &id(*at));
        assert_eq!(said["content"]["requestedResult"], "another result");
    }
    let nine: Vec<_> = (0..NINE.len())
        .map(|at| match at {
            0..3 => as_asked(at, 2, "pending"),
            _ => as_asked(at, 1, "acknowledged"),
        })
        .collect();
    assert_eq!(stand(&cell).await, nine);
    // What came back before answers the revision before, and is still there.
    let late = json!({ "handback": handback("it was approved") });
    let told = reports(&cell, NINE[0], "work-reported", 0, "late", &late).await;
    assert_eq!(told["relation"], "earlier_revision");
    expected[0] = 2;
    assert_eq!(came_back(&cell).await, expected);

    // When the three have answered too, there is nothing to dispatch.
    for at in 0..3 {
        acknowledges(&cell, at).await;
    }
    let last = dispatch(&cell, Some(&third.position)).await;
    assert_eq!(last.asks(), []);
    assert_eq!(last.unchanged, [0, 1, 2, 3, 4, 5, 6, SITE, SILENT]);
    assert_eq!(cell.rows("coordination_grant").await, grants);
    cell.shutdown().await;
}
