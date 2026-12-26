#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use aicortex_claims::{
    AdmissionRef, AsOf, Certainty, ClaimHistory, ClaimRecord, HistoryRelation, ProjectionPolicy,
    Retraction, SlotState, SourceSeq, TxBound, TxStamp, UnresolvedTime, ValidBound, ValidTime,
    project,
};
use aicortex_types::{
    Actor, ActorId, AuthorityLevel, Bound, CivilDate, Claim, ClaimId, ClaimParts, ClaimRelation,
    ClaimValue, EpistemicStatus, Interval, Namespace, PredicateRef, ProposalId, Provenance,
    RelationKind, RelationTarget, Scope, SlotKey, SourceRef, SourceSystem, Stance, SubjectKey,
    SubjectKind, SubjectRef, SupersessionRule, TimePoint, TimeValue, TzName, ValidTimeMode, Zone,
    ZonedTime,
};
use rahi_types::{Sub, UnixSeconds};

fn at(value: u64) -> UnixSeconds {
    UnixSeconds::new(value)
}

fn point(day: u8, hour: u8, zone: Zone) -> TimePoint {
    TimePoint::exact(TimeValue::DateTime(
        ZonedTime::minute(CivilDate::ymd(2026, 10, day).unwrap(), hour, 0, zone).unwrap(),
    ))
}

fn claim(id: u128, predicate: &str, subject: &str, slot: Option<&str>, value: &str) -> Claim {
    let predicate = PredicateRef::parse(predicate).unwrap();
    Claim::new(ClaimParts {
        id: ClaimId::from_uuid(uuid::Uuid::from_u128(id)),
        scope: Scope::personal(Sub::new("traveler")),
        subject: SubjectRef {
            namespace: Namespace::new("travel").unwrap(),
            kind: SubjectKind::new("segment").unwrap(),
            key: SubjectKey::new(subject).unwrap(),
        },
        predicate,
        value: ClaimValue::Text(value.to_owned()),
        slot: slot.map(|value| SlotKey::new(value).unwrap()),
        epistemic: EpistemicStatus::plain(Stance::Asserted).unwrap(),
        provenance: Provenance::captured(
            SourceRef::new(SourceSystem::new("mail").unwrap()),
            at(1),
            at(2),
        ),
    })
}

fn record(
    claim: Claim,
    tx: u64,
    source_seq: Option<u64>,
    authority: AuthorityLevel,
    sourcing: aicortex_types::Sourcing,
    rule: SupersessionRule,
) -> ClaimRecord {
    ClaimRecord {
        claim,
        valid: ValidTime::Timeless,
        source_time: None,
        source_seq: source_seq.map(SourceSeq),
        tx: TxStamp {
            seq: tx,
            recorded_at: at(100 + tx),
        },
        authority,
        admission: AdmissionRef {
            proposal: ProposalId::from_uuid(uuid::Uuid::from_u128(10_000 + u128::from(tx))),
            policy_id: "claim-admission".to_owned(),
            policy_version: 1,
            sourcing,
        },
        supersession: rule,
        hostile_content: false,
        origin_erased: false,
    }
}

fn as_of() -> AsOf {
    AsOf {
        knowledge: TxBound::Sequence(u64::MAX),
        valid: ValidBound::Instant(point(3, 12, Zone::offset(0).unwrap())),
    }
}

fn projected(history: &ClaimHistory) -> aicortex_claims::CurrentView {
    project(history, as_of(), &ProjectionPolicy::v1()).unwrap()
}

#[test]
fn equal_values_corroborate_and_different_values_conflict_symmetrically() {
    let mut equal = ClaimHistory::new();
    equal
        .append_claim(record(
            claim(1, "travel:segment.departure@1", "s1", None, "10:00"),
            1,
            None,
            AuthorityLevel::Verified,
            aicortex_types::Sourcing::Supplier,
            SupersessionRule::BySourceOrder,
        ))
        .unwrap();
    equal
        .append_claim(record(
            claim(2, "travel:segment.departure@1", "s1", None, "10:00"),
            2,
            None,
            AuthorityLevel::Verified,
            aicortex_types::Sourcing::Supplier,
            SupersessionRule::BySourceOrder,
        ))
        .unwrap();
    let view = projected(&equal);
    let SlotState::Value(winners) = &view.slots[0].state else {
        panic!("equal values did not corroborate")
    };
    assert_eq!(winners.len(), 2);

    let mut conflict = equal;
    conflict
        .append_claim(record(
            claim(3, "travel:segment.departure@1", "s1", None, "11:00"),
            3,
            None,
            AuthorityLevel::Verified,
            aicortex_types::Sourcing::Supplier,
            SupersessionRule::BySourceOrder,
        ))
        .unwrap();
    let view = projected(&conflict);
    let SlotState::Conflicted(candidates) = &view.slots[0].state else {
        panic!("different tied values were selected")
    };
    assert_eq!(candidates.len(), 3);
    assert_eq!(view.conflict_proposals.len(), 2);
    assert!(
        view.conflict_proposals
            .iter()
            .all(|pair| pair.left < pair.right)
    );
}

#[test]
fn user_and_supplier_remain_conflicted_regardless_of_order_and_authority() {
    for reverse in [false, true] {
        let supplier = record(
            claim(11, "travel:segment.departure@1", "s1", None, "10:00"),
            if reverse { 2 } else { 1 },
            Some(99),
            AuthorityLevel::Verified,
            aicortex_types::Sourcing::Supplier,
            SupersessionRule::BySourceOrder,
        );
        let user = record(
            claim(12, "travel:segment.departure@1", "s1", None, "11:00"),
            if reverse { 1 } else { 2 },
            Some(1),
            AuthorityLevel::UserCorrected,
            aicortex_types::Sourcing::User,
            SupersessionRule::BySourceOrder,
        );
        let mut history = ClaimHistory::new();
        history.append_claim(supplier).unwrap();
        history.append_claim(user).unwrap();
        assert!(matches!(
            projected(&history).slots[0].state,
            SlotState::Conflicted(_)
        ));
    }
}

#[test]
fn cross_slot_is_refused_and_correction_is_append_only() {
    let first = record(
        claim(21, "travel:segment.seat@1", "s1", Some("traveler"), "14C"),
        1,
        None,
        AuthorityLevel::UserAsserted,
        aicortex_types::Sourcing::User,
        SupersessionRule::ExplicitOnly,
    );
    let second = record(
        claim(22, "travel:segment.seat@1", "s1", Some("companion"), "15C"),
        2,
        None,
        AuthorityLevel::UserCorrected,
        aicortex_types::Sourcing::User,
        SupersessionRule::ExplicitOnly,
    );
    let relation = ClaimRelation::new(
        second.claim.id,
        RelationKind::Supersedes,
        RelationTarget::Claim(first.claim.id),
        second.claim.provenance.clone(),
    )
    .unwrap();
    let mut history = ClaimHistory::new();
    history.append_claim(first.clone()).unwrap();
    history.append_claim(second).unwrap();
    assert!(
        history
            .append_relation(HistoryRelation {
                relation,
                authority: AuthorityLevel::UserCorrected,
                tx: TxStamp {
                    seq: 3,
                    recorded_at: at(103)
                }
            })
            .is_err()
    );

    let corrected = record(
        claim(23, "travel:segment.seat@1", "s1", Some("traveler"), "15A"),
        4,
        None,
        AuthorityLevel::UserCorrected,
        aicortex_types::Sourcing::User,
        SupersessionRule::ExplicitOnly,
    );
    let relation = ClaimRelation::new(
        corrected.claim.id,
        RelationKind::Supersedes,
        RelationTarget::Claim(first.claim.id),
        corrected.claim.provenance.clone(),
    )
    .unwrap();
    history.append_claim(corrected.clone()).unwrap();
    history
        .append_relation(HistoryRelation {
            relation,
            authority: AuthorityLevel::UserCorrected,
            tx: TxStamp {
                seq: 5,
                recorded_at: at(105),
            },
        })
        .unwrap();
    assert_eq!(history.claims().len(), 3);
    let view = projected(&history);
    let traveler = view
        .slots
        .iter()
        .find(|slot| {
            slot.slot
                .slot
                .as_ref()
                .is_some_and(|slot| slot.as_str() == "traveler")
        })
        .unwrap();
    let SlotState::Value(winners) = &traveler.state else {
        panic!("correction did not win")
    };
    assert_eq!(winners[0].claim_id, corrected.claim.id);
    assert_eq!(winners[0].superseded, vec![first.claim.id]);
}

#[test]
fn retraction_is_bound_by_knowledge_and_preserves_claim_bytes() {
    let original = record(
        claim(31, "travel:segment.departure@1", "s1", None, "10:00"),
        1,
        None,
        AuthorityLevel::Verified,
        aicortex_types::Sourcing::Supplier,
        SupersessionRule::ExplicitOnly,
    );
    let original_bytes = serde_json::to_vec(&original.claim).unwrap();
    let mut history = ClaimHistory::new();
    history.append_claim(original.clone()).unwrap();
    history
        .append_retraction(Retraction {
            target: original.claim.id,
            reason: "supplier withdrew it".to_owned(),
            by: Actor::human(ActorId::new("traveler").unwrap()),
            provenance: original.claim.provenance.clone(),
            tx: TxStamp {
                seq: 2,
                recorded_at: at(102),
            },
        })
        .unwrap();
    let early = project(
        &history,
        AsOf {
            knowledge: TxBound::Sequence(1),
            valid: as_of().valid,
        },
        &ProjectionPolicy::v1(),
    )
    .unwrap();
    assert!(matches!(early.slots[0].state, SlotState::Value(_)));
    assert!(matches!(
        projected(&history).slots[0].state,
        SlotState::Retracted
    ));
    assert_eq!(
        serde_json::to_vec(&history.claims()[&original.claim.id].claim).unwrap(),
        original_bytes
    );
}

#[test]
fn floating_and_day_precision_report_possible_and_definite() {
    let mut floating = record(
        claim(41, "travel:segment.departure@1", "s1", None, "floating"),
        1,
        None,
        AuthorityLevel::Verified,
        aicortex_types::Sourcing::Supplier,
        SupersessionRule::ExplicitOnly,
    );
    floating.valid = ValidTime::Explicit(Box::new(
        Interval::new(
            Bound::Inclusive(point(3, 8, Zone::Floating)),
            Bound::Exclusive(point(3, 10, Zone::Floating)),
        )
        .unwrap(),
    ));
    let mut history = ClaimHistory::new();
    history.append_claim(floating).unwrap();
    let view = projected(&history);
    let SlotState::Value(candidates) = &view.slots[0].state else {
        panic!("floating value absent")
    };
    assert_eq!(candidates[0].certainty, Certainty::Possible);

    let mut day = record(
        claim(42, "travel:segment.departure@1", "s2", None, "day"),
        2,
        None,
        AuthorityLevel::Verified,
        aicortex_types::Sourcing::Supplier,
        SupersessionRule::ExplicitOnly,
    );
    day.valid = ValidTime::Explicit(Box::new(
        Interval::new(
            Bound::Inclusive(TimePoint::exact(TimeValue::Date(
                CivilDate::ymd(2026, 10, 3).unwrap(),
            ))),
            Bound::Exclusive(TimePoint::exact(TimeValue::Date(
                CivilDate::ymd(2026, 10, 4).unwrap(),
            ))),
        )
        .unwrap(),
    ));
    history.append_claim(day).unwrap();
    let view = projected(&history);
    let definite = view
        .slots
        .iter()
        .find(|slot| slot.slot.subject_key == "s2")
        .unwrap();
    let SlotState::Value(candidates) = &definite.state else {
        panic!("day value absent")
    };
    assert_eq!(candidates[0].certainty, Certainty::Definite);
}

#[test]
fn policy_versions_change_identity_and_repeated_views_are_byte_identical() {
    let mut history = ClaimHistory::new();
    history
        .append_claim(record(
            claim(51, "travel:segment.departure@1", "s1", None, "10:00"),
            1,
            None,
            AuthorityLevel::Verified,
            aicortex_types::Sourcing::Supplier,
            SupersessionRule::ExplicitOnly,
        ))
        .unwrap();
    let first_history = history.clone();
    let second_history = history.clone();
    let first = std::thread::spawn(move || projected(&first_history))
        .join()
        .unwrap();
    let second = std::thread::spawn(move || projected(&second_history))
        .join()
        .unwrap();
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second).unwrap()
    );
    assert_eq!(first.digest, second.digest);
    let mut policy = ProjectionPolicy::v1();
    policy.version = "4".to_owned();
    policy.floating_window_seconds += 1;
    let changed = project(&history, as_of(), &policy).unwrap();
    assert_ne!(first.digest, changed.digest);
    assert_ne!(first.policy_digest, changed.policy_digest);
}

#[test]
fn valid_time_mode_validation_refuses_missing_explicit_or_source_time() {
    let record = record(
        claim(61, "travel:segment.departure@1", "s1", None, "10:00"),
        1,
        None,
        AuthorityLevel::Verified,
        aicortex_types::Sourcing::Supplier,
        SupersessionRule::ExplicitOnly,
    );
    assert!(record.validate_time(ValidTimeMode::Explicit).is_err());
    let mut sourced = record;
    sourced.valid = ValidTime::FromSourceTime;
    assert!(
        sourced
            .validate_time(ValidTimeMode::FromSourceTime)
            .is_err()
    );
}

fn minute(month: u8, day: u8, hour: u8, minute: u8, zone: Zone) -> TimePoint {
    TimePoint::exact(TimeValue::DateTime(
        ZonedTime::minute(
            CivilDate::ymd(2026, month, day).unwrap(),
            hour,
            minute,
            zone,
        )
        .unwrap(),
    ))
}

fn day_point(day: u8) -> TimePoint {
    TimePoint::exact(TimeValue::Date(CivilDate::ymd(2026, 10, day).unwrap()))
}

fn departure(id: u128, value: &str, rule: SupersessionRule) -> ClaimRecord {
    record(
        claim(id, "travel:segment.departure@1", "s1", None, value),
        u64::try_from(id).unwrap(),
        None,
        AuthorityLevel::Verified,
        aicortex_types::Sourcing::Supplier,
        rule,
    )
}

fn between(start: Bound, end: Bound) -> ValidTime {
    ValidTime::Explicit(Box::new(Interval::new(start, end).unwrap()))
}

fn history_of(records: impl IntoIterator<Item = ClaimRecord>) -> ClaimHistory {
    let mut history = ClaimHistory::new();
    for record in records {
        history.append_claim(record).unwrap();
    }
    history
}

fn state_at(history: &ClaimHistory, point: TimePoint) -> SlotState {
    let as_of = AsOf {
        knowledge: TxBound::Sequence(u64::MAX),
        valid: ValidBound::Instant(point),
    };
    let view = project(history, as_of, &ProjectionPolicy::v1()).unwrap();
    view.slots[0].state.clone()
}

fn winners(state: &SlotState) -> Vec<&str> {
    let (SlotState::Value(items) | SlotState::Conflicted(items)) = state else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| match &item.value {
            ClaimValue::Text(value) => value.as_str(),
            _ => panic!("not text"),
        })
        .collect()
}

fn iana(name: &str) -> Zone {
    Zone::Iana(TzName::new(name).unwrap())
}

#[test]
fn an_exclusive_end_does_not_cover_the_excluded_day() {
    let mut old = departure(1, "old", SupersessionRule::ExplicitOnly);
    old.valid = between(
        Bound::Inclusive(day_point(1)),
        Bound::Exclusive(day_point(5)),
    );
    let mut new = departure(2, "new", SupersessionRule::ExplicitOnly);
    new.valid = between(Bound::Inclusive(day_point(5)), Bound::Open);

    let alone = history_of([old.clone()]);
    assert_eq!(winners(&state_at(&alone, day_point(4))), ["old"]);
    assert_eq!(state_at(&alone, day_point(5)), SlotState::Absent);
    let noon = minute(10, 5, 12, 0, Zone::offset(0).unwrap());
    assert_eq!(state_at(&alone, noon.clone()), SlotState::Absent);

    let pair = history_of([old, new]);
    for point in [day_point(5), noon] {
        let state = state_at(&pair, point);
        assert!(matches!(state, SlotState::Value(_)), "{state:?}");
        assert_eq!(winners(&state), ["new"]);
    }
}

#[test]
fn an_exclusive_end_does_not_cover_the_excluded_minute() {
    let utc = || Zone::offset(0).unwrap();
    for zone in [utc(), iana("Europe/Warsaw")] {
        let at = |m| minute(10, 3, 10, m, zone.clone());
        let mut bounded = departure(1, "old", SupersessionRule::ExplicitOnly);
        bounded.valid = between(Bound::Inclusive(at(0)), Bound::Exclusive(at(30)));
        let history = history_of([bounded]);
        assert_eq!(winners(&state_at(&history, at(29))), ["old"]);
        assert_eq!(state_at(&history, at(30)), SlotState::Absent);

        let mut empty = departure(1, "empty", SupersessionRule::ExplicitOnly);
        empty.valid = between(Bound::Inclusive(at(0)), Bound::Exclusive(at(0)));
        assert_eq!(state_at(&history_of([empty]), at(0)), SlotState::Absent);
    }
}

#[test]
fn a_wall_time_just_before_a_spring_forward_gap_projects() {
    let new_york = || iana("America/New_York");
    let last = || minute(3, 8, 1, 59, new_york());
    let mut valid = departure(1, "valid", SupersessionRule::ExplicitOnly);
    valid.valid = between(Bound::Inclusive(last()), Bound::Open);
    assert_eq!(winners(&state_at(&history_of([valid]), last())), ["valid"]);

    let mut sourced = departure(1, "sourced", SupersessionRule::ExplicitOnly);
    sourced.valid = ValidTime::FromSourceTime;
    sourced.source_time = Some(last());
    assert_eq!(
        winners(&state_at(&history_of([sourced]), last())),
        ["sourced"]
    );

    let hour = TimePoint::exact(TimeValue::DateTime(
        ZonedTime::hour(CivilDate::ymd(2026, 3, 8).unwrap(), 1, new_york()).unwrap(),
    ));
    let mut hourly = departure(1, "hourly", SupersessionRule::ExplicitOnly);
    hourly.valid = between(Bound::Inclusive(hour), Bound::Open);
    assert_eq!(
        winners(&state_at(&history_of([hourly]), last())),
        ["hourly"]
    );
}

#[test]
fn a_retracted_claim_with_an_unresolvable_time_does_not_fail_the_view() {
    for zone in ["America/New_York", "Mars/Olympus"] {
        // 02:30 does not exist in New York on this date; Mars is no zone.
        let mut broken = departure(1, "broken", SupersessionRule::ExplicitOnly);
        broken.valid = between(
            Bound::Inclusive(minute(3, 8, 2, 30, iana(zone))),
            Bound::Open,
        );
        let sound = departure(2, "sound", SupersessionRule::ExplicitOnly);
        let provenance = broken.claim.provenance.clone();
        let target = broken.claim.id;
        let mut history = history_of([broken, sound]);
        history
            .append_retraction(Retraction {
                target,
                reason: "unreadable time".to_owned(),
                by: Actor::human(ActorId::new("traveler").unwrap()),
                provenance,
                tx: TxStamp {
                    seq: 3,
                    recorded_at: at(103),
                },
            })
            .unwrap();
        let noon = minute(10, 3, 12, 0, Zone::offset(0).unwrap());
        assert_eq!(winners(&state_at(&history, noon)), ["sound"]);
    }
}

/// Every assignment of claim ids 1..=3 to three records.
const PERMUTATIONS: [[u128; 3]; 6] = [
    [1, 2, 3],
    [1, 3, 2],
    [2, 1, 3],
    [2, 3, 1],
    [3, 1, 2],
    [3, 2, 1],
];

fn ordered(id: u128, value: &str, seq: Option<u64>, hour: u8) -> ClaimRecord {
    let mut item = departure(id, value, SupersessionRule::BySourceOrder);
    item.source_seq = seq.map(SourceSeq);
    item.source_time = Some(point(1, hour, Zone::offset(0).unwrap()));
    item
}

fn supersedes(history: &mut ClaimHistory, from: u128, to: u128, seq: u64) {
    let id = |value| ClaimId::from_uuid(uuid::Uuid::from_u128(value));
    let provenance = history.claims()[&id(from)].claim.provenance.clone();
    history
        .append_relation(HistoryRelation {
            relation: ClaimRelation::new(
                id(from),
                RelationKind::Supersedes,
                RelationTarget::Claim(id(to)),
                provenance,
            )
            .unwrap(),
            authority: AuthorityLevel::Verified,
            tx: TxStamp {
                seq,
                recorded_at: at(100 + seq),
            },
        })
        .unwrap();
}

fn sorted_winners(state: &SlotState) -> Vec<&str> {
    let mut values = winners(state);
    values.sort_unstable();
    values
}

#[test]
fn a_source_order_cycle_is_conflicted_never_empty() {
    let now = || minute(10, 3, 12, 0, Zone::offset(0).unwrap());
    for [a, b, c] in PERMUTATIONS {
        // a beats b on revision; b beats c, and c beats a, on source time.
        let history = history_of([
            ordered(a, "a", Some(2), 1),
            ordered(b, "b", Some(1), 3),
            ordered(c, "c", None, 2),
        ]);
        let state = state_at(&history, now());
        assert!(matches!(state, SlotState::Conflicted(_)), "{state:?}");
        assert_eq!(sorted_winners(&state), ["a", "b", "c"]);

        // A claim outside the cycle that nothing orders does not win it.
        let mut unordered = departure(4, "d", SupersessionRule::BySourceOrder);
        unordered.source_time = None;
        let mut history = history;
        history.append_claim(unordered).unwrap();
        assert_eq!(
            sorted_winners(&state_at(&history, now())),
            ["a", "b", "c", "d"]
        );
    }
}

/// D-22: a later source time wins only when it is later for certain.
#[test]
fn source_times_that_may_overlap_do_not_order() {
    let utc = || Zone::offset(0).unwrap();
    let now = || minute(10, 3, 12, 0, utc());
    let said = |id, value: &str, time| {
        let mut item = departure(id, value, SupersessionRule::BySourceOrder);
        item.source_time = Some(time);
        item
    };
    for (first, second, expected) in [
        // Fourteen hours either way: these may be the same moment.
        (
            minute(10, 1, 10, 0, Zone::Floating),
            minute(10, 1, 20, 0, Zone::Floating),
            vec!["a", "b"],
        ),
        (
            minute(10, 1, 10, 0, utc()),
            minute(10, 1, 20, 0, Zone::Floating),
            vec!["a", "b"],
        ),
        // Some time in the day that the exact time is in.
        (day_point(1), minute(10, 1, 20, 0, utc()), vec!["a", "b"]),
        // Later whatever the zone was.
        (
            minute(10, 1, 10, 0, Zone::Floating),
            minute(10, 3, 10, 0, Zone::Floating),
            vec!["b"],
        ),
        // Ranges that only touch do not overlap.
        (day_point(1), day_point(2), vec!["b"]),
        (
            minute(10, 1, 10, 0, utc()),
            minute(10, 1, 10, 1, utc()),
            vec!["b"],
        ),
    ] {
        for (a, b) in [(1, 2), (2, 1)] {
            let history = history_of([said(a, "a", first.clone()), said(b, "b", second.clone())]);
            let state = state_at(&history, now());
            assert_eq!(sorted_winners(&state), expected, "{first:?} {second:?}");
        }
    }
    // A revision number still decides.
    let mut newer = said(2, "b", minute(10, 1, 9, 0, Zone::Floating));
    let mut older = said(1, "a", minute(10, 1, 10, 0, Zone::Floating));
    (newer.source_seq, older.source_seq) = (Some(SourceSeq(2)), Some(SourceSeq(1)));
    assert_eq!(
        winners(&state_at(&history_of([older, newer]), now())),
        ["b"]
    );
}

/// B-8, D-17: each side is reduced by its own rules before the two are shown.
#[test]
fn a_value_its_own_side_withdrew_is_not_a_side_of_the_conflict() {
    use aicortex_types::Sourcing::{Supplier, User};
    let now = || minute(10, 3, 12, 0, Zone::offset(0).unwrap());
    let said = |id, value: &str, sourcing, seq, authority| {
        record(
            claim(id, "travel:segment.departure@1", "s1", None, value),
            u64::try_from(id).unwrap(),
            Some(seq),
            authority,
            sourcing,
            SupersessionRule::BySourceOrder,
        )
    };
    let (verified, corrected) = (AuthorityLevel::Verified, AuthorityLevel::UserCorrected);
    for [a, b, c] in PERMUTATIONS {
        let history = history_of([
            said(a, "10:00", Supplier, 1, verified),
            said(b, "11:00", Supplier, 2, verified),
            said(c, "12:00", User, 1, corrected),
        ]);
        let state = state_at(&history, now());
        assert!(matches!(state, SlotState::Conflicted(_)), "{state:?}");
        assert_eq!(sorted_winners(&state), ["11:00", "12:00"]);

        // The user's own earlier value goes the same way.
        let history = history_of([
            said(a, "10:00", Supplier, 5, verified),
            said(b, "11:00", User, 1, corrected),
            said(c, "12:00", User, 2, corrected),
        ]);
        assert_eq!(
            sorted_winners(&state_at(&history, now())),
            ["10:00", "12:00"]
        );

        // The two sides agree once the supplier has corrected itself.
        let history = history_of([
            said(a, "10:00", Supplier, 1, verified),
            said(b, "12:00", Supplier, 2, verified),
            said(c, "12:00", User, 1, corrected),
        ]);
        let state = state_at(&history, now());
        assert!(matches!(state, SlotState::Value(_)), "{state:?}");
        assert_eq!(winners(&state), ["12:00", "12:00"]);
    }
}

/// B-8, D-23: seed data belongs to neither side. It hides no side's claim,
/// whatever its authority or order, and a statement by the owner outranks it.
#[test]
fn a_seed_hides_neither_side_of_a_conflict() {
    use AuthorityLevel::{Extracted, Inferred, UserAsserted, UserCorrected, Verified};
    use aicortex_types::Sourcing::{Seed, Supplier, User};
    let now = || minute(10, 3, 12, 0, Zone::offset(0).unwrap());
    let said = |id, value: &str, sourcing, seq, authority| {
        record(
            claim(id, "travel:segment.departure@1", "s1", None, value),
            u64::try_from(id).unwrap(),
            Some(seq),
            authority,
            sourcing,
            SupersessionRule::BySourceOrder,
        )
    };
    for (seed, supplier, user) in [
        // Above the supplier's claim.
        (Extracted, Inferred, UserCorrected),
        // Level with it, and later.
        (Extracted, Extracted, UserCorrected),
        // A seed that another person has stated too can be above the owner's.
        (UserCorrected, Verified, UserAsserted),
    ] {
        for [a, b, c] in PERMUTATIONS {
            let of = |supplied: &str| {
                history_of([
                    said(a, "09:00", Seed, 9, seed),
                    said(b, supplied, Supplier, 1, supplier),
                    said(c, "12:00", User, 1, user),
                ])
            };
            let state = state_at(&of("10:00"), now());
            assert!(matches!(state, SlotState::Conflicted(_)), "{state:?}");
            assert_eq!(sorted_winners(&state), ["10:00", "12:00"], "{seed:?}");
            if seed < user {
                // The two sides agree, so the ordinary order decides.
                assert_eq!(winners(&state_at(&of("12:00"), now())), ["12:00"]);
            }
        }
    }
}

/// B-5, B-8, D-25: values that accumulate coexist. Neither authority, source
/// order nor who stated them removes one or makes a conflict, and only an
/// explicit correction or a retraction takes one away.
#[test]
fn values_that_accumulate_coexist() {
    use AuthorityLevel::{Inferred, UserCorrected, Verified};
    use aicortex_types::Sourcing::{Supplier, User};
    let now = || minute(10, 3, 12, 0, Zone::offset(0).unwrap());
    let said = |id, value: &str, sourcing, seq, authority| {
        record(
            claim(id, "travel:trip.note@1", "t1", Some("notes"), value),
            u64::try_from(id).unwrap(),
            Some(seq),
            authority,
            sourcing,
            SupersessionRule::Accumulate,
        )
    };
    for [a, b, c] in PERMUTATIONS {
        let mut history = history_of([
            said(a, "aisle", Supplier, 1, Inferred),
            said(b, "vegetarian", Supplier, 2, Verified),
            said(c, "early boarding", User, 3, UserCorrected),
        ]);
        let state = state_at(&history, now());
        assert!(matches!(state, SlotState::Value(_)), "{state:?}");
        assert_eq!(
            sorted_winners(&state),
            ["aisle", "early boarding", "vegetarian"]
        );
        let view = projected(&history);
        assert!(view.conflict_proposals.is_empty());

        supersedes(&mut history, b, a, 10);
        let state = state_at(&history, now());
        assert!(matches!(state, SlotState::Value(_)), "{state:?}");
        assert_eq!(sorted_winners(&state), ["early boarding", "vegetarian"]);
    }
}

/// B-5, D-25: a slot is the same whatever predicate version a claim was
/// written under, and the newest version's rule decides in it.
#[test]
fn a_slot_ignores_the_predicate_version() {
    use SupersessionRule::{BySourceOrder, ExplicitOnly};
    let now = || minute(10, 3, 12, 0, Zone::offset(0).unwrap());
    let said = |id, version, value: &str, seq, rule| {
        let predicate = format!("travel:segment.departure@{version}");
        record(
            claim(id, &predicate, "s1", None, value),
            u64::try_from(id).unwrap(),
            Some(seq),
            AuthorityLevel::Verified,
            aicortex_types::Sourcing::Supplier,
            rule,
        )
    };
    for (first, second) in [(1, 2), (2, 1)] {
        let of = |older, newer| {
            let history = history_of([
                said(first, 1, "10:00", 1, older),
                said(second, 2, "11:00", 2, newer),
            ]);
            assert_eq!(projected(&history).slots.len(), 1);
            state_at(&history, now())
        };
        assert_eq!(winners(&of(BySourceOrder, BySourceOrder)), ["11:00"]);
        assert_eq!(winners(&of(ExplicitOnly, BySourceOrder)), ["11:00"]);
        let state = of(BySourceOrder, ExplicitOnly);
        assert!(matches!(state, SlotState::Conflicted(_)), "{state:?}");

        // A correction written under the newer version reaches the older claim.
        let mut history = history_of([
            said(first, 1, "10:00", 1, ExplicitOnly),
            said(second, 2, "11:00", 1, ExplicitOnly),
        ]);
        supersedes(&mut history, second, first, 10);
        assert_eq!(winners(&state_at(&history, now())), ["11:00"]);
    }
}

#[test]
fn a_claim_above_a_source_order_cycle_still_wins_it() {
    let history = history_of([
        ordered(1, "a", Some(2), 1),
        ordered(2, "b", Some(1), 3),
        ordered(3, "c", None, 2),
        ordered(4, "d", Some(3), 4),
    ]);
    let state = state_at(&history, minute(10, 3, 12, 0, Zone::offset(0).unwrap()));
    assert!(matches!(state, SlotState::Value(_)), "{state:?}");
    assert_eq!(winners(&state), ["d"]);
}

#[test]
fn a_supersedes_cycle_is_conflicted_never_empty() {
    let now = || minute(10, 3, 12, 0, Zone::offset(0).unwrap());
    let mut history = history_of([
        departure(1, "a", SupersessionRule::ExplicitOnly),
        departure(2, "b", SupersessionRule::ExplicitOnly),
    ]);
    supersedes(&mut history, 1, 2, 3);
    supersedes(&mut history, 2, 1, 4);
    let state = state_at(&history, now());
    assert!(matches!(state, SlotState::Conflicted(_)), "{state:?}");
    assert_eq!(winners(&state), ["a", "b"]);
    let SlotState::Conflicted(items) = state else {
        unreachable!()
    };
    assert!(items.iter().all(|item| item.superseded.is_empty()));
}

#[test]
fn an_exclusive_start_covers_what_may_follow_the_excluded_point() {
    let utc = || Zone::offset(0).unwrap();
    let excluded = minute(10, 3, 10, 0, Zone::Floating);
    let mut floating = departure(1, "floating", SupersessionRule::ExplicitOnly);
    floating.valid = between(Bound::Exclusive(excluded), Bound::Open);
    let history = history_of([floating]);
    // Floating 10:00 may be as early as 20:00 UTC the day before.
    assert_eq!(
        winners(&state_at(&history, minute(10, 3, 0, 0, utc()))),
        ["floating"]
    );
    assert_eq!(
        state_at(&history, minute(10, 2, 19, 59, utc())),
        SlotState::Absent
    );

    let mut exact = departure(1, "exact", SupersessionRule::ExplicitOnly);
    exact.valid = between(Bound::Exclusive(minute(10, 3, 10, 0, utc())), Bound::Open);
    let history = history_of([exact]);
    assert_eq!(
        state_at(&history, minute(10, 3, 10, 0, utc())),
        SlotState::Absent
    );
    assert_eq!(
        winners(&state_at(&history, minute(10, 3, 10, 1, utc()))),
        ["exact"]
    );
}

#[test]
fn a_claim_with_an_unresolvable_time_is_named_and_hides_nothing_else() {
    for zone in ["America/New_York", "Mars/Olympus"] {
        let skipped = || minute(3, 8, 2, 30, iana(zone));
        let mut broken = departure(1, "broken", SupersessionRule::ExplicitOnly);
        broken.valid = between(Bound::Inclusive(skipped()), Bound::Open);
        let mut sourced = departure(2, "sourced", SupersessionRule::ExplicitOnly);
        sourced.valid = ValidTime::FromSourceTime;
        sourced.source_time = Some(skipped());
        let sound = departure(3, "sound", SupersessionRule::ExplicitOnly);
        let other = record(
            claim(4, "travel:segment.departure@1", "s2", None, "elsewhere"),
            4,
            None,
            AuthorityLevel::Verified,
            aicortex_types::Sourcing::Supplier,
            SupersessionRule::ExplicitOnly,
        );
        let mut alone = broken.clone();
        alone.claim = claim(5, "travel:segment.departure@1", "s3", None, "alone");
        alone.tx.seq = 5;
        let ids = [broken.claim.id, sourced.claim.id];
        let view = projected(&history_of([broken, sourced, sound, other, alone]));

        assert_eq!(view.slots.len(), 3);
        let named = |index: usize| -> Vec<_> {
            view.slots[index]
                .unresolved
                .iter()
                .map(|item| (item.claim_id, item.time))
                .collect()
        };
        assert_eq!(winners(&view.slots[0].state), ["sound"]);
        assert_eq!(
            named(0),
            [
                (ids[0], UnresolvedTime::Valid),
                (ids[1], UnresolvedTime::Valid)
            ]
        );
        assert!(!view.slots[0].unresolved[0].reason.is_empty());
        assert_eq!(winners(&view.slots[1].state), ["elsewhere"]);
        assert!(named(1).is_empty());
        assert_eq!(view.slots[2].state, SlotState::Absent);
        assert_eq!(named(2).len(), 1);
    }
}

#[test]
fn an_unresolvable_source_time_leaves_a_claim_unranked_not_hidden() {
    let skipped = || minute(3, 8, 2, 30, iana("America/New_York"));
    let build = |numbered: bool| {
        let mut broken = departure(1, "broken", SupersessionRule::BySourceOrder);
        broken.source_time = Some(skipped());
        let mut sound = departure(2, "sound", SupersessionRule::BySourceOrder);
        sound.source_time = Some(minute(3, 9, 12, 0, Zone::offset(0).unwrap()));
        broken.source_seq = numbered.then_some(SourceSeq(1));
        sound.source_seq = numbered.then_some(SourceSeq(2));
        projected(&history_of([broken, sound]))
    };
    // By time alone the two cannot be ordered, so both are shown.
    let view = build(false);
    assert_eq!(winners(&view.slots[0].state), ["broken", "sound"]);
    assert_eq!(view.slots[0].unresolved.len(), 1);
    assert_eq!(view.slots[0].unresolved[0].time, UnresolvedTime::Source);
    // Revision numbers decide without the time.
    let view = build(true);
    assert_eq!(winners(&view.slots[0].state), ["sound"]);
    assert!(view.slots[0].unresolved.is_empty());
}

#[test]
fn an_unresolvable_as_of_still_fails() {
    let history = history_of([departure(1, "sound", SupersessionRule::ExplicitOnly)]);
    let as_of = AsOf {
        knowledge: TxBound::Sequence(u64::MAX),
        valid: ValidBound::Instant(minute(3, 8, 2, 30, iana("America/New_York"))),
    };
    assert!(project(&history, as_of, &ProjectionPolicy::v1()).is_err());
}
