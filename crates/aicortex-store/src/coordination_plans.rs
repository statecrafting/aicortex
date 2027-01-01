//! How the reads of coordination reach their rows (spec 045 AC-5, D-58).
//!
//! The reads that a caller waits for go through [`ask`], which passes them on. The unit
//! tests of this crate look there at what was asked, and have SQLite explain it.

use std::borrow::Cow;

use rahi_store::{StoreHandle, Value};
use rahi_types::Error;
use serde::de::DeserializeOwned;

/// Run a query of coordination through the leader.
pub(crate) async fn ask<T: DeserializeOwned>(
    store: &StoreHandle,
    sql: impl Into<Cow<'static, str>>,
    with: Vec<Value>,
) -> Result<Vec<T>, Error> {
    let sql = sql.into();
    #[cfg(test)]
    tests::note(&sql, with.len());
    store.query_consistent(sql, with).await
}

#[cfg(test)]
use crate::erasure::test_support as common;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
#[path = "../tests/coordination_support/mod.rs"]
mod coordination_support;

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    use aicortex_types::coordination_finding::{Aspect, Finding, UNKNOWN};
    use aicortex_types::{RequestContent, RequestId, RequestRef, Scope};
    use rahi_store::{StoreHandle, Value};
    use serde_json::json;

    use super::{
        common::{self, Fixture},
        coordination_support::*,
    };
    use crate::coordination_tables::{FINDING_VERSION, SETTLEMENT_VERSION};
    use crate::{
        Action, CoordinationEraser, CoordinationFindings, CoordinationReader, CoordinationReports,
        Occurrence, Presence, Read, Reported, Sender, Settling, attention,
    };

    tokio::task_local! {
        /// The text of each query of this test, and how many values it takes. Never a
        /// value.
        static ASKED: RefCell<BTreeMap<String, usize>>;
    }

    /// Keep what is asked, when the test that asks wants it.
    pub(super) fn note(sql: &str, values: usize) {
        let flat = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        // Every other test asks outside of `ASKED`.
        let _ = ASKED.try_with(|asked| asked.borrow_mut().insert(flat, values));
    }

    /// Every read that goes through [`super::ask`], by a piece of its text that no other
    /// has.
    const READS: [(&str, &str); 28] = [
        (
            "the open requests are counted",
            "SELECT COUNT(*) AS count FROM coordination_request WHERE scope_id",
        ),
        (
            "a request that is followed",
            "SELECT work FROM coordination_request WHERE scope_id",
        ),
        (
            "the repositories with a recipient",
            "SELECT DISTINCT repository FROM",
        ),
        ("what a request waits for", "WITH RECURSIVE reached"),
        (
            "the grants of a sender",
            "SELECT role, repository, may_cancel FROM",
        ),
        (
            "whether a request is erased",
            "AND erased IS NOT NULL UNION ALL",
        ),
        (
            "whether an event came before",
            "AS same FROM coordination_event",
        ),
        ("a request", "r.assignee_subject, r.resolved_by"),
        (
            "its deliveries",
            "SELECT state FROM coordination_delivery WHERE scope_id",
        ),
        (
            "the own reports that one corrects",
            "event_id = ?5 AND version IS NULL",
        ),
        ("how a request stands to a report", "SELECT MAX(n.revision)"),
        (
            "the reports that a settlement ends",
            "AND seq IN (SELECT value FROM json_each(?4))",
        ),
        (
            "whether a settlement needs a person",
            "r.request_id IN ( SELECT request_id FROM",
        ),
        (
            "what stands about a thing",
            "about = ?2 AND stands = 1 ORDER BY",
        ),
        (
            "what a correction leaves",
            "about = ?2 AND withdrawn IS NULL",
        ),
        ("the settlements about a thing", "s.about = ?2 GROUP BY"),
        ("what an erasure leaves", "AS restored FROM"),
        (
            "the settlements that it leaves",
            "s.about IN ( SELECT about FROM",
        ),
        ("the open requests", "'seq', (SELECT MIN(e.seq)"),
        ("whether a caller sees all", "SELECT 'all' FROM sees"),
        ("the changes", "'claim', json("),
        ("what moved", "'moved', ?6 IS NULL"),
        ("one request", "'content', CAST(o.bytes AS TEXT)"),
        ("what a consumer did not fetch", "AND e.seq <= ?6"),
        ("the attention", "'all_conflicts'"),
        ("what is known", "HAVING COUNT(*) > ?8"),
        ("the history of a thing", "f.about = ?8"),
        ("the handbacks", "'reports', json("),
    ];

    /// The reads that weigh all that stands in a scope, which its index holds alone.
    const WEIGHS_ALL_THAT_STANDS: [&str; 2] = ["the attention", "what is known"];

    /// The files with reads of coordination that do not go through [`super::ask`], and how
    /// many: of grants, of wakeups, of room, of imported history, of an erasure's
    /// beginning, of the head, and of how many reports there are. What a statement that
    /// writes reads is not explained here either.
    const NOT_ASKED_HERE: [(&str, usize); 7] = [
        ("erasure", 2),
        ("grants", 2),
        ("history", 5),
        ("repo", 1),
        ("report", 1),
        ("room", 2),
        ("wakeups", 3),
    ];

    /// The names by which a query has the tables that `of` begins the name of.
    fn names<'s>(sql: &'s str, of: &str) -> BTreeSet<&'s str> {
        let words: Vec<&str> = sql.split([' ', '(', ')', ',']).collect();
        let mut names = BTreeSet::new();
        for pair in words.windows(3) {
            if matches!(pair[0], "FROM" | "JOIN") && pair[1].starts_with(of) {
                let word = pair[2];
                let named = !word.is_empty() && word.chars().all(|c| c.is_ascii_lowercase());
                names.insert(if named { word } else { pair[1] });
            }
        }
        names
    }

    /// What is wrong with how SQLite reaches the rows of a query.
    fn faults(read: &str, sql: &str, plan: &[String]) -> Vec<String> {
        let tables = names(sql, "coordination_");
        let mut by_thing = names(sql, "coordination_finding");
        by_thing.extend(names(sql, "coordination_settlement"));
        let mut faults = Vec::new();
        let mut scans: BTreeMap<&str, usize> = BTreeMap::new();
        for step in plan {
            let mut words = step.split(' ');
            let (how, name) = (words.next().unwrap(), words.next().unwrap_or_default());
            if how == "SCAN" && tables.contains(name) {
                *scans.entry(name).or_default() += 1;
            }
            let all_that_stands = WEIGHS_ALL_THAT_STANDS.contains(&read)
                && step.contains(" coordination_finding_stands ");
            if how == "SEARCH"
                && by_thing.contains(name)
                && step.contains("(scope_id=?)")
                && !all_that_stands
            {
                faults.push(format!("{read}: walks a whole scope: {step}"));
            }
        }
        // A name may also be that of a query within, which is read from end to end.
        for (name, scans) in scans {
            let within = sql.matches(&format!(") {name})")).count();
            if scans > within {
                faults.push(format!("{read}: reads all of the table {name}"));
            }
        }
        faults
    }

    /// The findings of one report, which may correct others of its sender.
    struct Told<'t> {
        by: &'t str,
        id: &'t str,
        about: Option<&'t str>,
        corrects: &'t [&'t str],
    }

    impl Told<'_> {
        fn sent(&self, scope: &Scope) -> Sent {
            let any = crate::Asked::Act(Action::Report);
            let what = ("work-reported", "p", None);
            let mut sent = Sent::new(scope, (self.by, self.id), what, any);
            let mut event = serde_json::to_value(&sent.event).unwrap();
            let kind = if self.corrects.is_empty() {
                "source-observed"
            } else {
                "observation-corrected"
            };
            event["type"] = json!(format!("aicortex.coordination.{kind}.v1"));
            let source = event["source"].clone();
            let named = self.corrects.iter();
            let named: Vec<_> = named
                .map(|id| json!({ "source": source, "id": id }))
                .collect();
            let data = event["data"].as_object_mut().unwrap();
            data.insert("kind".to_owned(), json!(kind));
            data.insert(
                "evidence".to_owned(),
                json!([{ "kind": "uncommitted", "checkout": "run-1",
                    "repository": "https://github.com/statecrafting/rahi" }]),
            );
            if !named.is_empty() {
                data.insert("supersedes".to_owned(), json!(named));
            }
            data.remove("request");
            if let Some(request) = self.about {
                let about = json!({ "id": request, "revision": 1 });
                data.insert("request".to_owned(), about);
            }
            sent.original = serde_json::to_vec(&json!({ "event": event })).unwrap();
            sent.event = serde_json::from_value(event).unwrap();
            sent
        }

        async fn keep(&self, store: &StoreHandle, scope: &Scope, value: &str) -> u64 {
            let sent = self.sent(scope);
            let occurrence = Occurrence {
                event: &sent.event,
                findings: &[spec(value)],
                original: &sent.original,
            };
            let by = sender(self.by);
            let kept = CoordinationReports::record(store, scope, &by, occurrence, NOW).await;
            found(kept.unwrap()).seq
        }
    }

    fn found<T: std::fmt::Debug>(read: Read<T>) -> T {
        match read {
            Read::Found(found) => found,
            other => panic!("not read: {other:?}"),
        }
    }

    /// That the specification of one commit has this status.
    fn spec(value: &str) -> Finding {
        serde_json::from_value(json!({
            "subject": { "host": "github.com", "repository": "R_1", "object": "spec", "id": "7" },
            "aspect": Aspect::SpecStatus.label(),
            "value": value,
            "commit": "cf2907b633ab7b09b345c734e2678b1c36faf355",
        }))
        .unwrap()
    }

    /// Requests that follow and wait for each other, and a step of one.
    async fn requests(store: &StoreHandle, scope: &Scope) {
        opened(store, scope).await;
        let first = Sent::create(scope, "old", content(&[], "a fix"));
        recorded(store, scope, "asker", &first).await;
        let over = "UPDATE coordination_request SET work = 'cancelled'";
        run(store, over, vec![]).await;
        let create = Sent::create(scope, "p", content(&[], "a fix"));
        recorded(store, scope, "asker", &create).await;
        let mut next = serde_json::to_value(content(&["p"], "a fix")).unwrap();
        next["follows"] = json!({ "id": "old", "revision": 1 });
        let next: RequestContent = serde_json::from_value(next).unwrap();
        recorded(store, scope, "asker", &Sent::create(scope, "q", next)).await;
        delivered(store).await;
        let step = Action::Acknowledge { recipient: 0 };
        let step = Sent::step(scope, "a", "delivery-acknowledged", 1, step);
        recorded(store, scope, "a", &step).await;
    }

    /// Two that disagree, one that takes its word back and says it again, and a decision.
    async fn findings(store: &StoreHandle, scope: &Scope) {
        let told = |by, id, about, corrects| Told {
            by,
            id,
            about,
            corrects,
        };
        let first = told("r", "1", None, &[]);
        first.keep(store, scope, "draft").await;
        let other = told("a", "2", Some("p"), &[]);
        let other = other.keep(store, scope, "approved").await;
        let again = told("r", "3", None, &["1"]);
        let again = again.keep(store, scope, "draft").await;
        // One that is no person, so that the store looks whether it needs one.
        let by = Sender {
            presence: Presence::SignedIn,
            ..sender("r")
        };
        let decision = told("r", "4", None, &["3"]).sent(scope);
        let settling = Settling {
            event: &decision.event,
            like: &spec(UNKNOWN),
            keep: Some(other),
            saw: &BTreeSet::from([other, again]),
            reason: "the file says so",
            original: &decision.original,
        };
        let settled: Read<Reported> = CoordinationReports::settle(store, scope, &by, settling, NOW)
            .await
            .unwrap();
        found(settled);
    }

    /// What callers read, and an erasure at the end.
    async fn readers(store: &StoreHandle, scope: &Scope) {
        let (a, r) = (sender("a"), sender("r"));
        let p = RequestId::new("p").unwrap();
        let of = RequestRef {
            id: p.clone(),
            revision: serde_json::from_value(json!(1)).unwrap(),
        };
        let at = CoordinationReader::snapshot(store, scope, &a, "desk").await;
        let at = found(at.unwrap()).position;
        let changes = CoordinationReader::changes(store, scope, &a, "desk", None, 10).await;
        found(changes.unwrap());
        let moved = CoordinationReader::moved(store, scope, &a, Some(&at)).await;
        assert_eq!(found(moved.unwrap()).len(), 2);
        let fetched = CoordinationReader::fetch(store, scope, &a, &of, NOW).await;
        found(fetched.unwrap());
        let confirmed = CoordinationReader::confirm(store, scope, &a, "desk", &at).await;
        found(confirmed.unwrap());
        let all = CoordinationReader::sees_all(store, scope, &r).await;
        assert!(all.unwrap());
        found(attention(store, scope, &r).await.unwrap());
        let known = CoordinationFindings::known(store, scope, &r, false, 0, 10).await;
        assert_eq!(found(known.unwrap()).len(), 1);
        let like = spec(UNKNOWN);
        let history = CoordinationFindings::history(store, scope, &r, &like, 0, 10).await;
        assert_eq!(found(history.unwrap()).len(), 3);
        let handbacks = CoordinationReader::handbacks(store, scope, &r, &p, 0, 10).await;
        found(handbacks.unwrap());
        let owner = sender(scope.owner.as_str());
        let erased = CoordinationEraser::erase(store, scope, &owner, &p, NOW).await;
        erased.unwrap();
    }

    /// No read that a caller waits for reads a whole table of coordination, and none that
    /// asks about one thing walks all that was found in the scope (AC-5). Each of them is
    /// asked here: one that is not fails this, and so does one that nobody named.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ac5_every_read_reaches_its_rows_by_an_index() {
        #[derive(serde::Deserialize)]
        struct Step {
            detail: String,
        }
        let node = Fixture::migrated().await;
        let (store, scope) = (node.handle(), scope("almanac"));
        let asked = ASKED
            .scope(RefCell::default(), async {
                requests(&store, &scope).await;
                findings(&store, &scope).await;
                readers(&store, &scope).await;
                ASKED.with(RefCell::take)
            })
            .await;

        let mut wrong = Vec::new();
        for (read, piece) in READS {
            if !asked.keys().any(|sql| sql.contains(piece)) {
                wrong.push(format!("{read}: was not asked"));
            }
        }
        for (sql, values) in &asked {
            let of: Vec<_> = READS.iter().filter(|(_, one)| sql.contains(one)).collect();
            let [(read, _)] = of[..] else {
                wrong.push(format!("has {} names: {sql}", of.len()));
                continue;
            };
            let explain = format!("EXPLAIN QUERY PLAN {sql}");
            let none = vec![Value::Null; *values];
            let plan: Vec<Step> = store.query_consistent(explain, none).await.unwrap();
            let plan: Vec<String> = plan.into_iter().map(|step| step.detail).collect();
            assert!(!plan.is_empty(), "{read}: the planner said nothing");
            wrong.extend(faults(read, sql, &plan));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        node.shutdown().await;
    }

    /// A read that names an index fails without it. So a store has each of them, whichever
    /// schema it comes from: the first that shipped, or the last before the findings or
    /// the settlements.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ac5_a_store_of_any_earlier_schema_gets_the_indexes_that_a_read_names() {
        #[derive(serde::Deserialize)]
        struct Name {
            name: String,
        }
        let all = crate::migrations();
        for next in [2, FINDING_VERSION, SETTLEMENT_VERSION] {
            let node = common::open().await;
            let store = node.handle();
            let cut = all.iter().position(|one| one.version == next).unwrap();
            let before = store.migrate(&all[..cut]).await.unwrap();
            assert_eq!(before.current, next - 1);
            store.migrate(all).await.unwrap();
            let sql = "SELECT name FROM sqlite_master WHERE type = 'index'";
            let there: Vec<Name> = store.query_consistent(sql, vec![]).await.unwrap();
            for index in [
                "coordination_finding_about",
                "coordination_finding_request",
                "coordination_finding_stands",
                "coordination_settlement_about",
            ] {
                let has = there.iter().any(|one| one.name == index);
                assert!(has, "from schema {}: no {index}", next - 1);
            }
            node.shutdown().await;
        }
    }

    /// How often a source calls `name`, however the call is written. A line of comment and
    /// the definition are no call.
    fn calls(source: &str, name: &str) -> usize {
        let code = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"));
        code.map(|line| {
            let parts: Vec<&str> = line.split(name).collect();
            let called = |pair: &&[&str]| {
                let (before, after) = (pair[0], pair[1]);
                !before.ends_with(|c: char| c.is_alphanumeric() || c == '_')
                    && !before.ends_with("fn ")
                    && (after.starts_with('(') || after.starts_with("::<"))
            };
            parts.windows(2).filter(called).count()
        })
        .sum()
    }

    #[test]
    fn ac5_a_call_counts_however_it_is_written() {
        for call in [
            "ask(store, sql, vec![]).await",
            "    let rows: Vec<Row> = ask(",
            "    ask::<Row>(store, sql, vec![]).await?;",
            "    crate::coordination_plans::ask(store, sql, vec![]).await?;",
        ] {
            assert_eq!(calls(call, "ask"), 1, "{call}");
        }
        assert_eq!(calls("(ask(a).await?, ask(b).await?)", "ask"), 2);
        for other in [
            "    /// Goes through ask(store).",
            "pub(crate) async fn ask(",
            "use crate::coordination_plans::ask;",
            "    task(one); ask_twice(two);",
        ] {
            assert_eq!(calls(other, "ask"), 0, "{other}");
        }
    }

    /// Whoever adds a read of coordination names it above, or says here that it is not
    /// explained.
    #[test]
    fn ac5_every_read_in_the_source_is_named() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let (mut asked, mut others) = (0, BTreeMap::new());
        for file in std::fs::read_dir(src).unwrap() {
            let file = file.unwrap();
            let name = file.file_name().into_string().unwrap();
            let Some(name) = name.strip_prefix("coordination_") else {
                continue;
            };
            let name = name.trim_end_matches(".rs").to_owned();
            if name == "plans" {
                continue;
            }
            let source = std::fs::read_to_string(file.path()).unwrap();
            let count = |piece| source.matches(piece).count();
            asked += ["ask", "rows", "look", "look_at"]
                .map(|name| calls(&source, name))
                .iter()
                .sum::<usize>();
            let direct = count(".query_consistent(") + count(".query(");
            if direct > 0 {
                others.insert(name, direct);
            }
        }
        // `rows` and `look` go through `ask`, and `look_at` through `look`.
        let passed_on = 3;
        // `known` and `history` share one.
        assert_eq!(asked - passed_on + 1, READS.len());
        let named = NOT_ASKED_HERE.map(|(file, count)| (file.to_owned(), count));
        assert_eq!(others, BTreeMap::from(named));
    }
}
