//! The tables of durable coordination (spec 045 B-3, B-4, D-11, D-24).
//!
//! Every text that somebody wrote is in `coordination_object`: the bytes an
//! occurrence arrived in, what a request asks for, and what a resolver found. The
//! other tables hold names, states and numbers, so that content is erased in one
//! place. `coordination_finding` is the exception: it holds what a report found, so
//! that this outlives the report, and is erased with the request. `coordination_settlement`
//! holds the reason of who settled a conflict, and goes with the bytes that brought it.
//!
//! `coordination_head` has one row for each scope that somebody was let into. Its
//! `seq` moves with every write to the scope's coordination and its `epoch` is new
//! after an erasure. A write commits only while both are what it read.
//!
//! An event with a `version` is a step that this store took. One without is what
//! somebody reported, and an observation has no request either. One that is `archived` is
//! history that somebody imported; what its archive says of it is in
//! `coordination_history`.

use rahi_store::{Migration, Statement, TxnBuilder, Value};

/// The schema version of the coordination tables.
pub const VERSION: u32 = crate::recall_trace_table::TRACE_MEMORY_VERSION + 1;
/// The schema version of what reading by position needs (D-28).
pub const READING_VERSION: u32 = VERSION + 1;
/// The schema version of what waking recipients again needs (D-29).
pub const WAKEUP_VERSION: u32 = READING_VERSION + 1;
/// The schema version of the erasure of one request (D-30).
pub const ERASURE_VERSION: u32 = WAKEUP_VERSION + 1;
/// The schema version of what counting reports needs (D-37).
pub const REPORT_VERSION: u32 = ERASURE_VERSION + 1;
/// The schema version of what reports found (D-40).
pub const FINDING_VERSION: u32 = REPORT_VERSION + 1;
/// The schema version of correcting and settling what was found (D-42).
pub const SETTLEMENT_VERSION: u32 = FINDING_VERSION + 1;
/// The schema version of imported history (D-45).
pub const HISTORY_VERSION: u32 = SETTLEMENT_VERSION + 1;

/// The tables, in the order an erasure empties them.
const TABLES: [&str; 11] = [
    "coordination_head",
    "coordination_grant",
    "coordination_object",
    "coordination_event",
    "coordination_delivery",
    "coordination_dependency",
    "coordination_request",
    "coordination_cursor",
    "coordination_settlement",
    "coordination_finding",
    "coordination_history",
];

/// Create the coordination tables.
///
/// Not declared additive (spec 046 B-2): an older binary would erase a scope and
/// leave its coordination.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex coordination",
        "CREATE TABLE coordination_head (
            scope_id TEXT PRIMARY KEY,
            epoch TEXT NOT NULL,
            seq INTEGER NOT NULL CHECK (seq >= 0)
        );
        CREATE TABLE coordination_grant (
            scope_id TEXT NOT NULL,
            subject TEXT NOT NULL,
            client TEXT NOT NULL,
            role TEXT NOT NULL CHECK (role IN ('owner', 'recipient', 'resolver')),
            repository TEXT NOT NULL,
            may_cancel INTEGER NOT NULL CHECK (may_cancel IN (0, 1)),
            granted_by TEXT NOT NULL,
            granted INTEGER NOT NULL,
            CHECK (role = 'recipient' OR repository = ''),
            PRIMARY KEY (scope_id, subject, client, role, repository)
        );
        CREATE TABLE coordination_object (
            scope_id TEXT NOT NULL,
            object_id TEXT NOT NULL,
            kind TEXT NOT NULL CHECK (kind IN ('original', 'content', 'resolution')),
            bytes BLOB NOT NULL,
            algorithm TEXT NOT NULL,
            digest TEXT NOT NULL,
            PRIMARY KEY (scope_id, object_id)
        );
        CREATE TABLE coordination_event (
            scope_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            subject TEXT NOT NULL,
            client TEXT NOT NULL,
            source TEXT NOT NULL,
            event_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            conversation TEXT NOT NULL,
            request_id TEXT,
            revision INTEGER,
            version INTEGER,
            work TEXT,
            run TEXT,
            original TEXT NOT NULL,
            recorded INTEGER NOT NULL,
            CHECK ((request_id IS NULL) = (revision IS NULL)),
            CHECK ((version IS NULL) = (work IS NULL)),
            CHECK (version IS NULL OR request_id IS NOT NULL),
            PRIMARY KEY (scope_id, seq)
        );
        CREATE UNIQUE INDEX coordination_event_identity
            ON coordination_event (scope_id, subject, client, source, event_id);
        CREATE INDEX coordination_event_request
            ON coordination_event (scope_id, request_id, seq);
        CREATE TABLE coordination_request (
            scope_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK (revision > 0),
            version INTEGER NOT NULL CHECK (version > 0),
            conversation TEXT NOT NULL,
            created_by TEXT NOT NULL,
            work TEXT NOT NULL CHECK (work IN ('open', 'accepted', 'blocked', 'reported',
                'resolved', 'cancelled', 'superseded')),
            assignee INTEGER,
            assignee_subject TEXT,
            resolved_by TEXT,
            stopped INTEGER NOT NULL CHECK (stopped IN (0, 1)),
            content TEXT NOT NULL,
            resolution TEXT,
            created INTEGER NOT NULL,
            changed INTEGER NOT NULL,
            CHECK ((assignee IS NULL) = (assignee_subject IS NULL)),
            CHECK ((resolved_by IS NULL) = (resolution IS NULL)),
            CHECK ((work = 'resolved') = (resolved_by IS NOT NULL)),
            PRIMARY KEY (scope_id, request_id, revision)
        );
        CREATE INDEX coordination_request_work
            ON coordination_request (scope_id, work, changed);
        CREATE TABLE coordination_delivery (
            scope_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            revision INTEGER NOT NULL,
            recipient INTEGER NOT NULL,
            repository TEXT NOT NULL,
            state TEXT NOT NULL CHECK (state IN
                ('pending', 'delivered', 'acknowledged', 'declined')),
            changed INTEGER NOT NULL,
            PRIMARY KEY (scope_id, request_id, revision, recipient)
        );
        CREATE INDEX coordination_delivery_state
            ON coordination_delivery (scope_id, repository, state);
        CREATE TABLE coordination_dependency (
            scope_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            revision INTEGER NOT NULL,
            on_request TEXT NOT NULL,
            on_revision INTEGER NOT NULL,
            PRIMARY KEY (scope_id, request_id, on_request)
        )",
    )
}

/// Add how far each consumer read, and up to where events were removed.
///
/// `pruned` is the watermark: events up to it may be gone. A cursor belongs to one
/// epoch and to what its consumer could see (`view`).
///
/// Not declared additive (spec 046 B-2): an older binary would erase a scope and
/// leave its cursors.
#[must_use]
pub fn reading_migration() -> Migration {
    Migration::new(
        READING_VERSION,
        "aicortex coordination reading",
        "ALTER TABLE coordination_head ADD COLUMN pruned INTEGER NOT NULL DEFAULT 0;
        CREATE TABLE coordination_cursor (
            scope_id TEXT NOT NULL,
            subject TEXT NOT NULL,
            client TEXT NOT NULL,
            consumer TEXT NOT NULL,
            epoch TEXT NOT NULL,
            view TEXT NOT NULL,
            served INTEGER NOT NULL,
            confirmed INTEGER NOT NULL CHECK (confirmed BETWEEN 0 AND served),
            PRIMARY KEY (scope_id, subject, client, consumer)
        )",
    )
}

/// Add when a delivery's recipients are woken again. Without a `due`, nobody is.
///
/// Additive (spec 046 B-2): columns with defaults, in rows that an older binary
/// already erases. What it writes has no `due`, so it only wakes nobody again.
#[must_use]
pub fn wakeup_migration() -> Migration {
    Migration::new(
        WAKEUP_VERSION,
        "aicortex coordination wakeups",
        "ALTER TABLE coordination_delivery ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE coordination_delivery ADD COLUMN due INTEGER;
        ALTER TABLE coordination_delivery ADD COLUMN dead INTEGER NOT NULL DEFAULT 0
            CHECK (dead IN (0, 1));
        UPDATE coordination_delivery SET due = 0 WHERE state = 'pending';
        CREATE INDEX coordination_delivery_due ON coordination_delivery (due)
            WHERE state = 'pending' AND due IS NOT NULL",
    )
    .additive()
}

/// Add when what a request says was erased.
///
/// Not declared additive (spec 046 B-2): an older binary would take a request
/// without its text for one that does not exist.
#[must_use]
pub fn erasure_migration() -> Migration {
    Migration::new(
        ERASURE_VERSION,
        "aicortex coordination erasure",
        "ALTER TABLE coordination_request ADD COLUMN erased INTEGER",
    )
}

/// Index what was reported, which is counted before each report.
///
/// Additive (spec 046 B-2): an index, which an older binary keeps up by itself.
#[must_use]
pub fn report_migration() -> Migration {
    Migration::new(
        REPORT_VERSION,
        "aicortex coordination reports",
        "CREATE INDEX coordination_event_report ON coordination_event (scope_id, seq)
            WHERE version IS NULL",
    )
    .additive()
}

/// Add what reports found, and which of it stands.
///
/// A finding goes with its scope's head. One that came with a request also names the
/// bytes of its report in `original` and goes with those, which the erasure of the
/// request deletes. What removes bytes for another reason lets go of them first.
///
/// Not declared additive (spec 046 B-2): it is more than a table and its indexes,
/// since it adds to what a deletion does.
#[must_use]
pub fn finding_migration() -> Migration {
    Migration::new(
        FINDING_VERSION,
        "aicortex coordination findings",
        "CREATE TABLE coordination_finding (
            scope_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            place INTEGER NOT NULL,
            request_id TEXT,
            subject TEXT NOT NULL,
            client TEXT NOT NULL,
            run TEXT,
            about TEXT NOT NULL,
            value TEXT NOT NULL,
            observed INTEGER NOT NULL,
            admitted INTEGER NOT NULL CHECK (admitted IN (0, 1)),
            stands INTEGER NOT NULL CHECK (stands IN (0, 1)),
            finding TEXT NOT NULL,
            original TEXT,
            PRIMARY KEY (scope_id, seq, place),
            FOREIGN KEY (scope_id) REFERENCES coordination_head (scope_id) ON DELETE CASCADE,
            FOREIGN KEY (scope_id, original)
                REFERENCES coordination_object (scope_id, object_id) ON DELETE CASCADE
        );
        CREATE INDEX coordination_finding_stands ON coordination_finding (scope_id, about)
            WHERE stands = 1;
        CREATE INDEX coordination_finding_request ON coordination_finding (scope_id, request_id);
        CREATE INDEX coordination_finding_original ON coordination_finding (scope_id, original);
        CREATE INDEX coordination_finding_about ON coordination_finding (scope_id, about)",
    )
}

/// Add who settled a conflict and which finding was kept, and what its own sender took
/// back.
///
/// A settlement has a row for each finding that it was about. The rows go with the
/// scope's head, with the bytes that brought them, and each with its finding. Each names
/// the next one, and the last the first, so that they all go with any; and the bytes
/// name the one that has `anchor`, so that these go too.
///
/// Not declared additive (spec 046 B-2): an older binary would decide what stands
/// without these.
#[must_use]
pub fn settlement_migration() -> Migration {
    Migration::new(
        SETTLEMENT_VERSION,
        "aicortex coordination settlements",
        "ALTER TABLE coordination_finding ADD COLUMN withdrawn INTEGER;
        CREATE TABLE coordination_settlement (
            scope_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            finding_seq INTEGER NOT NULL,
            finding_place INTEGER NOT NULL,
            about TEXT NOT NULL,
            kept INTEGER NOT NULL CHECK (kept IN (0, 1)),
            reason TEXT NOT NULL,
            original TEXT NOT NULL,
            next_seq INTEGER NOT NULL,
            next_place INTEGER NOT NULL,
            anchor TEXT UNIQUE,
            PRIMARY KEY (scope_id, seq, finding_seq, finding_place),
            FOREIGN KEY (scope_id, seq, next_seq, next_place)
                REFERENCES coordination_settlement (scope_id, seq, finding_seq, finding_place)
                ON DELETE CASCADE,
            FOREIGN KEY (scope_id) REFERENCES coordination_head (scope_id) ON DELETE CASCADE,
            FOREIGN KEY (scope_id, original)
                REFERENCES coordination_object (scope_id, object_id) ON DELETE CASCADE,
            FOREIGN KEY (scope_id, finding_seq, finding_place)
                REFERENCES coordination_finding (scope_id, seq, place) ON DELETE CASCADE
        );
        ALTER TABLE coordination_object ADD COLUMN settlement TEXT
            REFERENCES coordination_settlement (anchor) ON DELETE CASCADE;
        CREATE INDEX coordination_object_settlement ON coordination_object (settlement);
        CREATE INDEX coordination_settlement_next
            ON coordination_settlement (scope_id, seq, next_seq, next_place);
        CREATE INDEX coordination_settlement_about ON coordination_settlement (scope_id, about);
        CREATE INDEX coordination_settlement_original
            ON coordination_settlement (scope_id, original);
        CREATE INDEX coordination_settlement_finding
            ON coordination_settlement (scope_id, finding_seq, finding_place)",
    )
}

/// Add history that came in an archive: which events are, and what the archive says of
/// each.
///
/// The mark is on the event, so that it outlives what was said. A row of
/// `coordination_history` goes with its scope's head and with the bytes of its event.
///
/// Not declared additive (spec 046 B-2): an older binary would take history for what
/// was reported to this scope.
#[must_use]
pub fn history_migration() -> Migration {
    Migration::new(
        HISTORY_VERSION,
        "aicortex coordination history",
        "ALTER TABLE coordination_event ADD COLUMN archived INTEGER NOT NULL DEFAULT 0
            CHECK (archived IN (0, 1));
        DROP INDEX coordination_event_report;
        CREATE INDEX coordination_event_report ON coordination_event (scope_id, seq)
            WHERE version IS NULL AND archived = 0 AND kind <> 'content-erased';
        CREATE TABLE coordination_history (
            scope_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            archive TEXT NOT NULL,
            said_by TEXT NOT NULL,
            said_client TEXT NOT NULL,
            source TEXT NOT NULL,
            event_id TEXT NOT NULL,
            said_seq INTEGER NOT NULL,
            said_recorded INTEGER NOT NULL,
            said_revision INTEGER,
            said_version INTEGER,
            said_work TEXT,
            size INTEGER NOT NULL,
            original TEXT NOT NULL,
            CHECK ((said_version IS NULL) = (said_work IS NULL)),
            PRIMARY KEY (scope_id, seq),
            FOREIGN KEY (scope_id) REFERENCES coordination_head (scope_id) ON DELETE CASCADE,
            FOREIGN KEY (scope_id, original)
                REFERENCES coordination_object (scope_id, object_id) ON DELETE CASCADE
        );
        CREATE UNIQUE INDEX coordination_history_identity
            ON coordination_history (scope_id, said_by, said_client, source, event_id);
        CREATE INDEX coordination_history_original ON coordination_history (scope_id, original);
        CREATE INDEX coordination_history_size ON coordination_history (scope_id, archive, size)",
    )
}

/// Remove all coordination of a scope (scope erasure, 014 B-9). The head goes
/// with it, so a write that was prepared before cannot commit after.
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    for table in TABLES {
        txn.push(Statement::with_params(
            format!("DELETE FROM {table} WHERE scope_id = ?1"),
            vec![Value::from(scope_id)],
        ));
    }
}
