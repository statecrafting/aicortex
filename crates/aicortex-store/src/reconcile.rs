//! Holding one scope to the erasure rules in force (spec 014 B-12).
//!
//! An operator asks for it. It removes and marks only what an erasure would
//! remove or mark, in transactions of bounded size, and erases no memory. A
//! tombstone and the receipt of an erasure are permanent, so what the reads
//! choose is still right when the writes commit. A row that was handled is not
//! chosen again, which is why an interrupted run is simply asked for again.

use std::collections::BTreeMap;

use aicortex_types::{MemoryId, ProjectKey, Scope, ScopeKind, ShareKey, WorkKey};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::curation_tables::ATOMIZER;
use crate::decision_ref::validate_decision;
use crate::erasure::{
    Authority, Eraser, Receipt, SCOPE_HAS_WORK_SQL, blank, erasure_lease_key, json_error,
    nonnegative,
};
use crate::graph_tables;
use crate::recall_trace_table as traces;
use crate::scope_repo::ScopeId;

/// The decision kind a run that changed something is appended under (B-12).
pub const KIND_RECONCILE: &str = "memory.erase_reconcile";

/// What a run's receipt names where another names a memory. No memory id has
/// this form, and a scope erasure names nothing.
pub(crate) const RECONCILE_TARGET: &str = "reconcile";

/// How many memories, or review items, one transaction of a run covers.
pub const RECONCILE_BATCH: u32 = 50;

/// How often in a row the same rows can come back after they were changed
/// (D-38). A writer can bring some back, but not all of them this often.
const REPEATS: u32 = 5;

/// `cascading` holds the target of each cascading erasure of the scope, with
/// its Decision, and `cascaded` every memory such an erasure removed.
const ERASURES: &str = "WITH receipt AS MATERIALIZED (
        SELECT target, decision_id, decision FROM erasure_receipt
        WHERE scope_id = ?1 AND CASE WHEN json_valid(decision)
            THEN json_extract(decision, '$.payload.cascade') = 1 ELSE 0 END),
    cascading AS MATERIALIZED (SELECT target AS id, decision_id FROM receipt),
    cascaded AS MATERIALIZED (
        SELECT id, decision_id FROM cascading
        UNION SELECT each.value, receipt.decision_id
        FROM receipt, json_each(receipt.decision, '$.payload.cascaded') AS each)";

/// An edge that no memory states any more, by the name the edge has in the
/// statement around it.
macro_rules! unsourced {
    ($edge:literal) => {
        concat!(
            "NOT EXISTS (SELECT 1 FROM edge_source s WHERE s.scope_id = ?1 AND s.edge_id = ",
            $edge,
            " AND NOT EXISTS (SELECT 1 FROM memory g WHERE g.scope_id = ?1
                AND g.id = s.memory_id AND g.status = 'erased'))"
        )
    };
}

/// The claims citing a memory of the list `?2`.
const CITING: &str = "(SELECT claim_id FROM claim_source WHERE scope_id = ?1
    AND source_memory_id IN (SELECT value FROM json_each(?2)))";

/// The live memories derived from the target of a cascading erasure, and the
/// live parts of an erased memory. A run erases no memory, so it counts and
/// marks them, and their owner decides.
const REMAINING: &str = "SELECT COUNT(DISTINCT m.id) AS count FROM memory_derivation d
    JOIN memory m ON m.scope_id = d.scope_id AND m.id = d.memory_id
    JOIN memory g ON g.scope_id = d.scope_id AND g.id = d.parent_id
    WHERE d.scope_id = ?1 AND m.status <> 'erased' AND g.status = 'erased' AND (
        d.parent_id IN (SELECT id FROM cascading)
        OR EXISTS (SELECT 1 FROM provenance p WHERE p.scope_id = d.scope_id
            AND p.memory_id = d.memory_id AND p.extractor_name = ?2))";

/// A retraction that is JSON and is not erased.
const READABLE: &str = "CASE WHEN json_valid(document) THEN document <> 'null' ELSE 0 END";

/// A retraction still holding words, or the detail of where they came from.
const WORDED: &str = "CASE WHEN json_valid(document) THEN
    json_extract(document, '$.reason') IS NOT ''
    OR json_extract(document, '$.provenance.source.system') IS NOT 'erased'
    OR json_type(document, '$.provenance.spans') IS NOT NULL ELSE 0 END";

/// One kind of row a run looks for.
///
/// `rows` selects each such row as `k`, with the memory or item it is found by
/// as `id`. The dry run counts it and the run is driven by it, so the two
/// cannot disagree. `write` takes the scope as `?1` and a list of ids as `?2`,
/// and the rows its first statement changes are the ones counted.
struct Part {
    /// The name its count has in the answer and in the Decision.
    name: &'static str,
    /// Its rows are the text index's postings.
    postings: bool,
    rows: String,
    write: Vec<String>,
}

/// The rows of `table` that name an erased memory in `memory`.
fn gone(table: &str, scope: &str, memory: &str, also: &str) -> String {
    format!(
        "SELECT t.rowid AS k, t.{memory} AS id FROM {table} t
         JOIN memory g ON g.scope_id = t.{scope} AND g.id = t.{memory}
         WHERE t.{scope} = ?1 AND g.status = 'erased'{also}"
    )
}

fn swept(name: &'static str, table: &str, scope: &str, memory: &str) -> Part {
    Part {
        name,
        postings: false,
        rows: gone(table, scope, memory, ""),
        write: vec![format!(
            "DELETE FROM {table} WHERE {scope} = ?1
             AND {memory} IN (SELECT value FROM json_each(?2))"
        )],
    }
}

/// The rows of a claim table that belong to a claim citing a memory of
/// `cited_in`, while `open` holds for them.
fn of_claims(table: &str, claim: &str, cited_in: &str, open: &str) -> String {
    format!(
        "SELECT t.rowid AS k, s.source_memory_id AS id FROM {table} t
         JOIN claim_source s ON s.scope_id = t.scope_id AND s.claim_id = t.{claim}
         WHERE t.scope_id = ?1 AND ({open}) AND s.source_memory_id IN ({cited_in})"
    )
}

/// The claim cites no memory that a cascade removed: the row is not already
/// one of another part.
fn not_of_a_cascade(claim: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM claim_source o WHERE o.scope_id = ?1 AND o.claim_id = {claim}
            AND o.source_memory_id IN (SELECT id FROM cascaded))"
    )
}

/// Whether the scope still has its owner's name although an erasure of it is
/// finished and nothing was written to it since (D-24, D-37).
///
/// What a run removes itself does not count as written, or the dry run would
/// not foresee the names. Nor does a recall trace, which a search leaves.
fn named_but_empty() -> String {
    let mut work = SCOPE_HAS_WORK_SQL.replace(
        "UNION ALL SELECT scope_id FROM recall_trace WHERE scope_id = ?1",
        "",
    );
    for table in ["decision_key", "ingest_item", "embedding_pass_marker"] {
        let all = format!("FROM {table} WHERE scope_id = ?1");
        let others = format!(
            "{all} AND memory_id NOT IN (SELECT id FROM memory
                WHERE scope_id = ?1 AND status = 'erased')"
        );
        work = work.replace(&all, &others);
    }
    format!(
        "EXISTS (SELECT 1 FROM scope WHERE scope_id = ?1 AND owner <> '')
         AND EXISTS (SELECT 1 FROM erasure_receipt
            WHERE scope_id = ?1 AND target = '' AND ready = 1)
         AND NOT EXISTS ({work})"
    )
}

/// The scope of [`blank`], as JSON, for the kind the row of the scope has.
fn blank_scope() -> Result<String, Error> {
    let kinds = [
        ScopeKind::Personal,
        ScopeKind::Project {
            project: ProjectKey::new("x")?,
        },
        ScopeKind::Shared {
            share: ShareKey::new("x")?,
        },
        ScopeKind::Working {
            work: WorkKey::new("x")?,
        },
    ];
    let mut cases = String::new();
    for kind in kinds {
        let label = kind.label();
        let owner = Sub::new("x");
        let blank = serde_json::to_string(&blank(&Scope { owner, kind })?).map_err(json_error)?;
        cases.push_str(&format!(" WHEN '{label}' THEN '{blank}'"));
    }
    Ok(format!(
        "json(CASE (SELECT kind FROM scope WHERE scope_id = ?1){cases} END)"
    ))
}

/// What names the owner of an erased scope (D-24). The row of the scope is the
/// last, because the others are found while it has the name.
fn scope_names() -> Result<Vec<Part>, Error> {
    let empty = named_but_empty();
    let blank = blank_scope()?;
    let part = |rows: String, write: String| Part {
        name: "scope_names",
        postings: false,
        rows: format!("{rows} AND {empty}"),
        write: vec![format!("{write} AND {empty}")],
    };
    let tombstone = format!(
        "status = 'erased' AND CASE WHEN json_valid(record)
            THEN json_extract(record, '$.scope') IS NOT {blank} ELSE 1 END"
    );
    let unnamed = "(SELECT owner || '/' || kind FROM scope WHERE scope_id = ?1)";
    let receipt = format!(
        "target NOT IN ('', '{RECONCILE_TARGET}') AND delivered = 1
         AND CASE WHEN json_valid(decision)
            THEN json_extract(decision, '$.payload.scope') IS NOT {unnamed} ELSE 1 END"
    );
    let notice = "kind = 'memory' AND name IN (SELECT id FROM memory WHERE scope_id = ?1)";
    let listed = "IN (SELECT value FROM json_each(?2))";
    Ok(vec![
        part(
            format!("SELECT id AS k, id FROM memory WHERE scope_id = ?1 AND {tombstone}"),
            format!(
                "UPDATE memory SET record = json_set(
                    CASE WHEN json_valid(record) THEN record ELSE '{{}}' END, '$.scope', {blank})
                 WHERE scope_id = ?1 AND id {listed} AND {tombstone}"
            ),
        ),
        part(
            format!(
                "SELECT target AS k, target AS id FROM erasure_receipt WHERE scope_id = ?1 AND {receipt}"
            ),
            format!(
                "UPDATE erasure_receipt SET decision = CASE WHEN json_valid(decision)
                    THEN json_set(decision, '$.payload.scope', {unnamed}) ELSE '{{}}' END
                 WHERE scope_id = ?1 AND target {listed} AND {receipt}"
            ),
        ),
        part(
            format!("SELECT outbox.id AS k, name AS id FROM outbox WHERE {notice}"),
            format!("DELETE FROM outbox WHERE name {listed} AND {notice}"),
        ),
        part(
            "SELECT memory_id AS k, memory_id AS id FROM promotion WHERE scope_id = ?1".to_owned(),
            format!("DELETE FROM promotion WHERE scope_id = ?1 AND memory_id {listed}"),
        ),
        part(
            "SELECT scope_id AS k, scope_id AS id FROM scope WHERE scope_id = ?1".to_owned(),
            format!(
                "UPDATE scope SET owner = '', key = scope_id
                 WHERE scope_id = ?1 AND scope_id {listed}"
            ),
        ),
    ])
}

/// Every part, in the order a run takes them. A part that finds its rows
/// through another table precedes the part that empties that table.
fn parts(eraser: &Eraser) -> Result<Vec<Part>, Error> {
    const CASCADED: &str = "SELECT id FROM cascaded";
    const GONE: &str = "SELECT id FROM memory WHERE scope_id = ?1 AND status = 'erased'";
    let mut parts = vec![
        // The words of a reviewer (D-25, D-26), before the edges' sources go.
        Part {
            name: "review_reasons",
            postings: false,
            rows: format!(
                "SELECT i.item_id AS k, i.item_id AS id FROM review_item i
                 WHERE i.scope_id = ?1 AND i.reason IS NOT NULL AND (
                    EXISTS (SELECT 1 FROM review_source r JOIN memory g
                        ON g.scope_id = r.scope_id AND g.id = r.memory_id
                        WHERE r.scope_id = ?1 AND r.item_id = i.item_id AND g.status = 'erased')
                    OR (i.kind = 'contradiction' AND i.state = 'resolved' AND EXISTS (
                        SELECT 1 FROM contradiction c WHERE c.scope_id = ?1
                            AND c.contradiction_id = i.subject
                            AND ({} OR {}))))",
                unsourced!("c.edge_a"),
                unsourced!("c.edge_b")
            ),
            write: vec![
                "UPDATE review_item SET reason = NULL WHERE scope_id = ?1
                    AND reason IS NOT NULL AND item_id IN (SELECT value FROM json_each(?2))"
                    .to_owned(),
                "DELETE FROM review_source WHERE scope_id = ?1
                    AND item_id IN (SELECT value FROM json_each(?2))"
                    .to_owned(),
            ],
        },
        // Marks of derived memories (B-8).
        Part {
            name: "memories_marked",
            postings: false,
            rows: "SELECT m.id AS k, g.id AS id FROM memory_derivation d
                   JOIN memory m ON m.scope_id = d.scope_id AND m.id = d.memory_id
                   JOIN memory g ON g.scope_id = d.scope_id AND g.id = d.parent_id
                   WHERE d.scope_id = ?1 AND g.status = 'erased'
                     AND m.status <> 'erased' AND m.origin_erased = 0"
                .to_owned(),
            write: vec![crate::erasure::MARK_DERIVED_SQL.to_owned()],
        },
        // What claims hold of a memory that a cascade removed (052 B-12).
        Part {
            name: "claim_relations",
            postings: false,
            rows: of_claims(
                "claim_relation",
                "from_claim_id",
                CASCADED,
                "t.document IS NOT NULL",
            ),
            write: vec![format!(
                "UPDATE claim_relation SET document = NULL WHERE scope_id = ?1
                 AND document IS NOT NULL AND from_claim_id IN {CITING}"
            )],
        },
        Part {
            name: "claim_admissions",
            postings: false,
            rows: of_claims(
                "claim_admission",
                "claim_id",
                CASCADED,
                "t.evidence <> '[]' OR t.relations <> '[]'",
            ),
            write: vec![format!(
                "UPDATE claim_admission SET evidence = '[]', relations = '[]'
                 WHERE scope_id = ?1 AND (evidence <> '[]' OR relations <> '[]')
                    AND claim_id IN {CITING}"
            )],
        },
    ];
    parts.extend([
        // What a proposal that cites an erased memory led to (051 B-2).
        Part {
            name: "claim_admissions",
            postings: false,
            rows: format!(
                "SELECT a.claim_id AS k, g.id AS id FROM claim_admission a
                 JOIN memory g ON g.scope_id = a.scope_id AND g.status = 'erased'
                 LEFT JOIN claim_proposal p ON p.scope_id = a.scope_id
                    AND p.proposal_id = a.proposal_id
                 WHERE a.scope_id = ?1 AND (a.evidence <> '[]' OR a.relations <> '[]')
                    AND (instr(a.evidence, g.id) > 0 OR instr(p.document, g.id) > 0)
                    AND {}",
                not_of_a_cascade("a.claim_id")
            ),
            write: vec![
                "UPDATE claim_admission SET evidence = '[]', relations = '[]'
                 WHERE scope_id = ?1 AND (evidence <> '[]' OR relations <> '[]') AND (
                    EXISTS (SELECT 1 FROM json_each(?2) WHERE instr(evidence, value) > 0)
                    OR proposal_id IN (SELECT proposal_id FROM claim_proposal
                        WHERE scope_id = ?1 AND EXISTS (SELECT 1 FROM json_each(?2)
                            WHERE instr(document, value) > 0)))"
                    .to_owned(),
            ],
        },
        Part {
            name: "claim_retractions",
            postings: false,
            rows: of_claims(
                "claim_retraction",
                "target_claim_id",
                CASCADED,
                "t.document <> 'null'",
            ),
            write: vec![format!(
                "UPDATE claim_retraction SET document = 'null' WHERE scope_id = ?1
                 AND document <> 'null' AND target_claim_id IN {CITING}"
            )],
        },
        // The words of a retraction that cites such a memory (052 D-20).
        Part {
            name: "claim_retractions",
            postings: false,
            rows: format!(
                "SELECT t.rowid AS k, c.id AS id FROM claim_retraction t JOIN cascaded c
                 WHERE t.scope_id = ?1 AND {READABLE} AND {WORDED} AND {} AND (
                    EXISTS (SELECT 1 FROM json_each(t.document, '$.provenance.derived_from') e
                        WHERE e.value = c.id)
                    OR EXISTS (SELECT 1 FROM json_each(t.document, '$.provenance.spans') e
                        WHERE json_extract(e.value, '$.source') = c.id))",
                not_of_a_cascade("t.target_claim_id")
            ),
            write: vec![format!(
                "{} AND {WORDED}",
                crate::erasure::REDACT_CITING_RETRACTIONS_SQL.replace("?3", "'erased'")
            )],
        },
        Part {
            name: "claims_erased",
            postings: false,
            rows: of_claims("claim_history", "claim_id", CASCADED, "t.erased = 0"),
            write: vec![crate::erasure::ERASE_SOURCE_CLAIMS_SQL.to_owned()],
        },
        Part {
            name: "claims_marked",
            postings: false,
            rows: of_claims(
                "claim_history",
                "claim_id",
                GONE,
                &format!(
                    "t.erased = 0 AND t.origin_erased = 0 AND {}",
                    not_of_a_cascade("t.claim_id")
                ),
            ),
            write: vec![format!(
                "UPDATE claim_history SET origin_erased = 1 WHERE scope_id = ?1
                 AND erased = 0 AND origin_erased = 0 AND claim_id IN {CITING}"
            )],
        },
        Part {
            name: "proposals",
            postings: false,
            rows: "SELECT p.proposal_id AS k, g.id AS id FROM claim_proposal p
                   JOIN memory g ON g.scope_id = p.scope_id AND g.status = 'erased'
                   WHERE p.scope_id = ?1 AND p.document <> 'null'
                     AND instr(p.document, g.id) > 0"
                .to_owned(),
            write: vec![
                "UPDATE claim_proposal SET document = 'null' WHERE scope_id = ?1
                 AND document <> 'null' AND EXISTS (
                    SELECT 1 FROM json_each(?2) WHERE instr(document, value) > 0)"
                    .to_owned(),
            ],
        },
        // What names an erased memory (B-7, B-11).
        swept("source_mappings", "ingest_item", "scope_id", "memory_id"),
        swept(
            "pass_markers",
            "embedding_pass_marker",
            "scope_id",
            "memory_id",
        ),
        Part {
            name: IMPORT_MAPPINGS,
            postings: false,
            rows: gone(
                "import_map",
                "scope_id",
                "local_id",
                " AND t.kind = 'memories'",
            ),
            write: Vec::new(),
        },
    ]);
    parts.extend(eraser.derivatives().iter().map(|derivative| Part {
        postings: derivative.table == "chunk_token",
        ..swept(
            "derivative_rows",
            derivative.table,
            derivative.scope_column,
            derivative.memory_column,
        )
    }));
    // After the derivatives: a key takes the rows that refer to it with it,
    // uncounted.
    parts.push(swept(
        "digest_keys",
        "decision_key",
        "scope_id",
        "memory_id",
    ));
    // An edge without a source (017 FR-006), once the sources above are gone.
    parts.push(Part {
        name: "edges_marked",
        postings: false,
        rows: format!(
            "SELECT e.edge_id AS k, e.edge_id AS id FROM edge e
             WHERE e.scope_id = ?1 AND e.status <> 'origin_erased' AND {}",
            unsourced!("e.edge_id")
        ),
        write: vec![
            "UPDATE edge SET status = 'origin_erased',
                object_literal = CASE WHEN object_literal IS NOT NULL THEN '' END
             WHERE scope_id = ?1 AND status <> 'origin_erased'
                AND edge_id IN (SELECT value FROM json_each(?2))
                AND NOT EXISTS (SELECT 1 FROM edge_source
                    WHERE edge_source.scope_id = ?1 AND edge_source.edge_id = edge.edge_id)"
                .to_owned(),
        ],
    });
    // The ids in stored recall traces (018 B-6).
    parts.push(Part {
        name: RECALL_TRACES,
        postings: false,
        rows: traces::NAMING_ERASED_SQL.to_owned(),
        write: vec![
            traces::REMOVE_ERASED_SQL.to_owned(),
            traces::UNLIST_ERASED_SQL.to_owned(),
        ],
    });
    // The names no remaining memory states (017 B-11). Nothing of a scope in
    // which nothing was erased.
    let erased = "EXISTS (SELECT 1 FROM memory WHERE scope_id = ?1 AND status = 'erased')";
    parts.push(Part {
        name: "names",
        postings: false,
        rows: format!("{} AND {erased}", graph_tables::UNSTATED_ALIASES_SQL),
        write: vec![
            graph_tables::REMOVE_UNSTATED_SQL.to_owned(),
            graph_tables::RENAME_LISTED_SQL.to_owned(),
        ],
    });
    parts.push(Part {
        name: "names",
        postings: false,
        rows: format!("{} AND {erased}", graph_tables::MISNAMED_SQL),
        write: vec![graph_tables::RENAME_LISTED_SQL.to_owned()],
    });
    // Nothing says which memory a vector came from, so all of them go, and
    // only when that is asked for.
    parts.push(Part {
        name: ENTITY_VECTORS,
        postings: false,
        rows: format!(
            "SELECT e.entity_id AS k, e.entity_id AS id FROM entity e
             WHERE e.scope_id = ?1 AND e.vector IS NOT NULL AND {erased}"
        ),
        write: vec![
            "UPDATE entity SET vector_model = NULL, vector_revision = NULL, vector_dims = NULL,
                vector_normalized = NULL, vector = NULL
             WHERE scope_id = ?1 AND vector IS NOT NULL
                AND entity_id IN (SELECT value FROM json_each(?2))"
                .to_owned(),
        ],
    });
    parts.extend(scope_names()?);
    Ok(parts)
}

const ENTITY_VECTORS: &str = "entity_vectors";
const RECALL_TRACES: &str = "recall_traces";
const IMPORT_MAPPINGS: &str = "import_mappings";

/// What a run did, or what a dry run says it would do (B-12): counts only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciled {
    /// The rows removed or marked, by part. Every part is named, also at zero.
    pub counts: BTreeMap<&'static str, u64>,
    /// The live memories derived from the target of a cascading erasure, and
    /// the live parts of an erased memory. A run marks them, and their owner
    /// decides.
    pub remaining: u64,
    /// The entities with a vector that a run asked to remove vectors would
    /// clear. In `counts` they are zero unless that was asked for.
    pub entity_vectors: u64,
    /// The Decision of a run that changed something.
    pub decision: Option<DecisionId>,
}

impl Reconciled {
    /// Whether nothing was found that a run changes.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.counts.values().all(|count| *count == 0)
    }
}

#[derive(Debug, Deserialize)]
struct CountRow {
    count: i64,
}

#[derive(Debug, Deserialize)]
struct FoundRow {
    id: String,
    decision_id: Option<String>,
}

impl Eraser {
    /// Hold the scope to the erasure rules in force, for an operator (B-12).
    ///
    /// Works under the lease of a scope erasure. An unfinished run is
    /// continued, under the Decision it began with, and its counts cover both.
    /// With `vectors`, the vector of every entity goes too, if anything of the
    /// scope was erased: until a mention brings another, such an entity is
    /// matched by its names alone.
    ///
    /// # Errors
    ///
    /// The store's error. What was committed stays, and the same call goes on.
    pub async fn reconcile(
        &self,
        store: &StoreHandle,
        scope_id: &str,
        operator: &Authority,
        vectors: bool,
        now: UnixSeconds,
    ) -> Result<Reconciled, Error> {
        let scope = &ScopeId::stored(scope_id);
        let lease = store.lease(&erasure_lease_key(scope)).await?;
        let result = self
            .reconcile_leased(store, scope, operator, vectors, now)
            .await;
        lease.release().await;
        result
    }

    /// What [`Eraser::reconcile`] would change now. It writes nothing and
    /// takes no lease.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn reconcile_dry_run(
        &self,
        store: &StoreHandle,
        scope_id: &str,
        vectors: bool,
    ) -> Result<Reconciled, Error> {
        let scope = &ScopeId::stored(scope_id);
        let mut counts = BTreeMap::new();
        let mut entity_vectors = 0;
        for part in parts(self)? {
            let sql = format!(
                "{ERASURES} SELECT COUNT(DISTINCT k) AS count FROM ({})",
                part.rows
            );
            let found = count(store, sql, vec![Value::from(scope)]).await?;
            let counted = counts.entry(part.name).or_insert(0);
            if part.name == ENTITY_VECTORS {
                entity_vectors = found;
                if !vectors {
                    continue;
                }
            }
            *counted += found;
        }
        Ok(Reconciled {
            counts,
            remaining: remaining(store, scope).await?,
            entity_vectors,
            decision: None,
        })
    }

    async fn reconcile_leased(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        operator: &Authority,
        vectors: bool,
        now: UnixSeconds,
    ) -> Result<Reconciled, Error> {
        let open = self
            .receipt(store, scope, RECONCILE_TARGET)
            .await?
            .filter(|receipt| receipt.delivered == 0);
        if open.is_none() {
            let found = self
                .reconcile_dry_run(store, scope.as_str(), vectors)
                .await?;
            if found.is_clean() {
                return Ok(found);
            }
            store.txn(begin(scope, operator, &found)?).await?;
        }
        let begun = self
            .required_receipt(store, scope, RECONCILE_TARGET)
            .await?;
        if begun.ready == 0 {
            for part in parts(self)? {
                if part.name == ENTITY_VECTORS && !vectors {
                    continue;
                }
                self.reconcile_part(store, scope, &begun.decision_id, &part)
                    .await?;
            }
            store
                .txn(vec![Statement::with_params(
                    "UPDATE erasure_receipt SET ready = 1
                     WHERE scope_id = ?1 AND target = ?2 AND decision_id = ?3",
                    vec![
                        Value::from(scope),
                        Value::from(RECONCILE_TARGET),
                        Value::from(begun.decision_id.clone()),
                    ],
                )])
                .await?;
        }
        let receipt = self
            .required_receipt(store, scope, RECONCILE_TARGET)
            .await?;
        let totals = self.journal(store, scope, &receipt.decision_id).await?;
        let decision = self
            .deliver(store, scope, RECONCILE_TARGET, &receipt, &totals, now)
            .await?;
        let after = self.reconcile_dry_run(store, scope.as_str(), false).await?;
        Ok(Reconciled {
            counts: counted(self, &receipt)?,
            remaining: after.remaining,
            entity_vectors: after.entity_vectors,
            decision: Some(decision.id),
        })
    }

    /// The transactions of `part`, until it finds nothing it can change (D-38).
    ///
    /// A step that changed nothing may only have come too late, so what is
    /// found next decides: the same rows are ones the part rightly leaves.
    async fn reconcile_part(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        operation: &str,
        part: &Part,
    ) -> Result<(), Error> {
        let mut last: Vec<FoundRow> = Vec::new();
        let mut changed = false;
        let mut repeats = 0;
        loop {
            let rows = Self::find(store, scope, part).await?;
            if rows.is_empty() {
                return Ok(());
            }
            if rows
                .iter()
                .map(|row| &row.id)
                .eq(last.iter().map(|row| &row.id))
            {
                if !changed {
                    return Ok(());
                }
                repeats += 1;
                if repeats == REPEATS {
                    return Err(Error::Integrity(format!(
                        "the run makes no progress at {}: the same rows came back {REPEATS} \
                         times. What it did stays, and its count of them can be too high",
                        part.name
                    )));
                }
            } else {
                repeats = 0;
            }
            changed = self
                .reconcile_step(store, scope, operation, part, &rows)
                .await?;
            last = rows;
        }
    }

    /// The rows the next transaction of `part` covers.
    async fn find(
        store: &StoreHandle,
        scope: &ScopeId,
        part: &Part,
    ) -> Result<Vec<FoundRow>, Error> {
        let batch = if part.name == RECALL_TRACES {
            traces::TRACE_BATCH
        } else {
            RECONCILE_BATCH
        };
        store
            .query_consistent(
                format!(
                    "{ERASURES} SELECT id, (SELECT MIN(decision_id) FROM cascaded
                        WHERE cascaded.id = found.id) AS decision_id
                     FROM (SELECT DISTINCT id FROM ({}) ORDER BY id LIMIT ?2) AS found",
                    part.rows
                ),
                vec![Value::from(scope), Value::Integer(i64::from(batch))],
            )
            .await
    }

    /// One transaction of `part`, over `rows`. False when it changed nothing.
    async fn reconcile_step(
        &self,
        store: &StoreHandle,
        scope: &ScopeId,
        operation: &str,
        part: &Part,
        rows: &[FoundRow],
    ) -> Result<bool, Error> {
        // The first statement stops a run whose lease another has taken over
        // and finished.
        let mut statements = vec![Statement::with_params(
            "UPDATE erasure_receipt SET ready = CASE
                WHEN decision_id = ?1 AND ready = 0 THEN 0 ELSE NULL END
             WHERE scope_id = ?2 AND target = ?3",
            vec![
                Value::from(operation),
                Value::from(scope),
                Value::from(RECONCILE_TARGET),
            ],
        )];
        let tally = Statement::with_params(
            format!(
                "UPDATE erasure_receipt SET decision = json_set(decision, '$.payload.counts.{0}',
                    json_extract(decision, '$.payload.counts.{0}') + changes())
                 WHERE scope_id = ?1 AND target = ?2",
                part.name
            ),
            vec![Value::from(scope), Value::from(RECONCILE_TARGET)],
        );
        let mut counted_at = Vec::new();
        if part.name == IMPORT_MAPPINGS {
            for row in rows {
                let mut txn = TxnBuilder::new();
                crate::import_tables::stage_memory_erasure(
                    &mut txn,
                    scope.as_str(),
                    core::slice::from_ref(&row.id),
                    row.decision_id.as_deref(),
                )?;
                // Its last statement removes the mapping.
                statements.extend(txn.into_statements());
                counted_at.push(statements.len() - 1);
                statements.push(tally.clone());
            }
        }
        if part.postings {
            // The counts of the text index, in the transaction that removes
            // the postings they are of (016 B-5).
            let mut txn = TxnBuilder::new();
            for row in rows {
                crate::text_postings::stage_uncount_memory(&mut txn, scope.as_str(), &row.id, None);
            }
            statements.extend(txn.into_statements());
        }
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        let ids = serde_json::to_string(&ids).map_err(json_error)?;
        for (at, sql) in part.write.iter().enumerate() {
            statements.push(Statement::with_params(
                sql.clone(),
                vec![Value::from(scope), Value::from(ids.clone())],
            ));
            if at == 0 {
                counted_at.push(statements.len() - 1);
                statements.push(tally.clone());
            }
        }
        let results = store.txn(statements).await?;
        self.after_commit()?;
        Ok(counted_at.iter().any(|at| {
            results
                .get(*at)
                .is_some_and(|result| result.rows_affected > 0)
        }))
    }
}

/// Open a run: its receipt holds the Decision, whose counts each transaction
/// adds to.
fn begin(
    scope: &ScopeId,
    operator: &Authority,
    found: &Reconciled,
) -> Result<Vec<Statement>, Error> {
    let zeros: BTreeMap<_, _> = found.counts.keys().map(|name| (*name, 0)).collect();
    let decision = Decision::new(
        DecisionId::new(format!("{KIND_RECONCILE}-{}", MemoryId::now_v7())),
        DecisionKind::new(KIND_RECONCILE),
        operator.subject().clone(),
        Outcome::Allow,
        "a scope was held to the erasure rules in force",
    )
    .with_payload(serde_json::json!({
        "scope": scope.as_str(),
        "authority": operator.subject().as_str(),
        "reason_code": operator.reason_code(),
        "counts": zeros,
    }));
    validate_decision(&decision)?;
    Ok(vec![
        Statement::with_params(
            "DELETE FROM erasure_receipt WHERE scope_id = ?1 AND target = ?2 AND delivered = 1",
            vec![Value::from(scope), Value::from(RECONCILE_TARGET)],
        ),
        Statement::with_params(
            "INSERT INTO erasure_receipt (scope_id, target, decision_id, decision)
             VALUES (?1, ?2, ?3, ?4)",
            vec![
                Value::from(scope),
                Value::from(RECONCILE_TARGET),
                Value::from(decision.id.as_str()),
                Value::from(serde_json::to_string(&decision).map_err(json_error)?),
            ],
        ),
    ])
}

/// The counts in a run's receipt.
fn counted(eraser: &Eraser, receipt: &Receipt) -> Result<BTreeMap<&'static str, u64>, Error> {
    let value: serde_json::Value = serde_json::from_str(&receipt.decision).map_err(json_error)?;
    parts(eraser)?
        .into_iter()
        .map(|part| {
            value
                .pointer(&format!("/payload/counts/{}", part.name))
                .and_then(serde_json::Value::as_u64)
                .map(|count| (part.name, count))
                .ok_or_else(|| Error::Integrity("a run's receipt lacks a count".into()))
        })
        .collect()
}

async fn count(store: &StoreHandle, sql: String, params: Vec<Value>) -> Result<u64, Error> {
    let rows: Vec<CountRow> = store.query_consistent(sql, params).await?;
    Ok(rows.first().map_or(0, |row| nonnegative(row.count)))
}

async fn remaining(store: &StoreHandle, scope: &ScopeId) -> Result<u64, Error> {
    count(
        store,
        format!("{ERASURES} {REMAINING}"),
        vec![Value::from(scope), Value::from(ATOMIZER)],
    )
    .await
}
