//! The schema names this library creates, and the check a host runs before it
//! installs them (spec 053 D-12).
//!
//! The library's tables carry plain names, and versions 1 to 8 create them
//! with `IF NOT EXISTS`. In a store where the host already has a table called
//! `predicate_registry`, that statement does nothing, the chassis records the
//! migration as applied, and the library fails later on a column that is not
//! there. Those versions are frozen, so the answer is a question asked before
//! they run: does a name we are about to create already belong to somebody
//! else?

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use rahi_types::Error;
use serde::Deserialize;

use crate::embedding_memory::ReadStore;
use crate::host::AICORTEX_MIGRATION_SET_NAME;
use crate::migrations::{COORDINATION_VERSION, migrations};

/// Every table and index name, with the versions whose SQL creates it.
///
/// Read from the migrations themselves, so a migration appended later is
/// covered without a second list to keep.
static CREATED: LazyLock<BTreeMap<&'static str, BTreeSet<u32>>> = LazyLock::new(|| {
    let mut created: BTreeMap<&'static str, BTreeSet<u32>> = BTreeMap::new();
    for migration in migrations() {
        // The chassis's own tables: the `rahi.coordination` set a host must
        // also install creates them, and sharing them is the intent.
        if migration.version == COORDINATION_VERSION {
            continue;
        }
        for name in created_names(&migration.sql) {
            created.entry(name).or_default().insert(migration.version);
        }
    }
    created
});

static NAMES: LazyLock<Vec<&'static str>> = LazyLock::new(|| CREATED.keys().copied().collect());

/// The names `sql` creates with `CREATE [UNIQUE] TABLE|INDEX`.
fn created_names(sql: &'static str) -> Vec<&'static str> {
    let mut names = Vec::new();
    let mut words = sql
        .split(|c: char| c.is_whitespace() || c == '(' || c == ';')
        .filter(|word| !word.is_empty())
        .peekable();
    while let Some(word) = words.next() {
        if word != "CREATE" {
            continue;
        }
        words.next_if_eq(&"UNIQUE");
        if !matches!(words.next(), Some("TABLE" | "INDEX")) {
            continue;
        }
        for skipped in ["IF", "NOT", "EXISTS"] {
            words.next_if_eq(&skipped);
        }
        names.extend(words.next());
    }
    names
}

/// Every table and index name the `aicortex` migration set creates, sorted.
///
/// Part of the host contract: a host names none of its own tables, views, or
/// indexes any of these, in any letter case. The list includes the names a
/// migration uses only while it runs. It leaves out the chassis's own tables,
/// which the `rahi.*` sets create. A later release may add names.
///
/// [`host_schema_preflight`] sees only what a store already holds. On an empty
/// store the chassis applies this library before the host's own migrations,
/// where a host's `CREATE TABLE IF NOT EXISTS` on one of these names would
/// silently share the library's table, so a host checks its own names against
/// this list.
#[must_use]
pub fn reserved_schema_names() -> &'static [&'static str] {
    NAMES.as_slice()
}

/// What the store holds, folded to lower case: SQLite's names are not case
/// sensitive. Tables, views, and indexes share one namespace; triggers do not.
const OBJECTS_SQL: &str = "SELECT type AS kind, lower(name) AS name FROM sqlite_master
    WHERE type IN ('table', 'view', 'index') ORDER BY name";

const SET_VERSIONS_SQL: &str = "SELECT version, name FROM schema_set_version WHERE set_name = ?1";

/// Version and name only: a store written before the chassis recorded
/// checksums has no column for them.
const APP_VERSIONS_SQL: &str = "SELECT version, name FROM schema_version";

#[derive(Debug, Deserialize)]
struct ObjectRow {
    kind: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct VersionRow {
    version: i64,
    name: String,
}

/// Refuse a store where a name this library would create is already taken by
/// something this library did not create (spec 053 D-12).
///
/// A host runs it before `migrate_sets`, on every start or deploy: it only
/// reads, and it passes on an empty store, on a store the `aicortex` set has
/// migrated to any version, and on one the standalone cell's `app` history
/// has. It takes a [`ReadStore`], so it also runs inside a cell's
/// `preflight_checks`, which are given a read-only view.
///
/// A name counts as the library's when a recorded migration creates it. The
/// check therefore cannot find a collision in a store that was migrated over
/// one before this check existed: the history there says the library's
/// migration ran.
///
/// # Errors
///
/// [`Error::Conflict`] naming every taken name; the store's error when a read
/// fails.
pub async fn host_schema_preflight(store: &impl ReadStore) -> Result<(), Error> {
    let objects: Vec<ObjectRow> = store.query_consistent(OBJECTS_SQL, Vec::new()).await?;
    let holds = |table: &str| objects.iter().any(|object| object.name == table);

    let mut recorded: BTreeSet<u32> = BTreeSet::new();
    if holds("schema_set_version") {
        let rows: Vec<VersionRow> = store
            .query_consistent(SET_VERSIONS_SQL, vec![AICORTEX_MIGRATION_SET_NAME.into()])
            .await?;
        recorded.extend(
            rows.iter()
                .filter_map(|row| u32::try_from(row.version).ok()),
        );
    }
    if holds("schema_version") {
        // `app` is whichever cell owns the store. Only a row that is one of
        // our migrations by version and name says the standalone cell ran it.
        let rows: Vec<VersionRow> = store.query_consistent(APP_VERSIONS_SQL, Vec::new()).await?;
        recorded.extend(
            migrations()
                .iter()
                .filter(|ours| {
                    rows.iter()
                        .any(|row| row.version == i64::from(ours.version) && row.name == ours.name)
                })
                .map(|ours| ours.version),
        );
    }

    let taken: Vec<String> = objects
        .iter()
        .filter(|object| {
            CREATED
                .get(object.name.as_str())
                .is_some_and(|versions| versions.is_disjoint(&recorded))
        })
        .map(|object| format!("{} {}", object.kind, object.name))
        .collect();
    if taken.is_empty() {
        return Ok(());
    }
    Err(Error::Conflict(format!(
        "this store already holds schema names the {AICORTEX_MIGRATION_SET_NAME} migration set \
         creates, and that set did not create them: {}. Rename them before migrating",
        taken.join(", ")
    )))
}
