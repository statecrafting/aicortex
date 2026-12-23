//! FR-003 and FR-005: every metric against values worked out by hand.
//!
//! A value that is not exact in binary is held between two bounds one unit
//! apart in the sixth decimal, so nothing here computes with floats: the
//! arithmetic is in the comments.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::time::Duration;

use aicortex_eval::metrics::{ndcg_at, no_answer, precision_at, recall_at, reciprocal_rank};
use aicortex_eval::{Grades, Latency, QueryScores, Rate, Summary};
use aicortex_types::MemoryId;

fn id(n: u32) -> MemoryId {
    MemoryId::parse(&format!("019b0000-0000-7000-8000-{n:012}")).unwrap()
}

fn list(ids: &[u32]) -> Vec<MemoryId> {
    ids.iter().copied().map(id).collect()
}

fn grades(entries: &[(u32, u8)]) -> Grades {
    entries.iter().map(|(n, grade)| (id(*n), *grade)).collect()
}

#[track_caller]
fn between(value: Option<f64>, low: f64, high: f64) {
    let value = value.expect("the metric is defined");
    assert!(low < value && value < high, "{value} not in {low}..{high}");
}

/// Six results. Memory 2 (grade 3) is second, memory 4 (grade 1) is fourth,
/// memory 9 (grade 2) was missed, memory 5 was judged irrelevant. So R = 3.
fn worked() -> (Vec<MemoryId>, Grades) {
    (
        list(&[1, 2, 3, 4, 5, 6]),
        grades(&[(2, 3), (4, 1), (9, 2), (5, 0)]),
    )
}

#[test]
fn fr003_metrics_match_hand_computed_values() {
    let (ranked, judged) = worked();
    // Found at 5: memories 2 and 4 of three. 2/3 = 0.666666...
    between(recall_at(&ranked, &judged, 5), 0.666_666, 0.666_667);
    // Only position 1, which holds nothing.
    assert_eq!(recall_at(&ranked, &judged, 1), Some(0.0));
    // Position 2 adds one of three. 1/3 = 0.333333...
    between(recall_at(&ranked, &judged, 2), 0.333_333, 0.333_334);
    // Two of five positions.
    assert_eq!(precision_at(&ranked, &judged, 5), Some(0.4));
    // The first relevant memory is at position 2.
    assert_eq!(reciprocal_rank(&ranked, &judged), Some(0.5));
    // log2(3) = 1.584963, log2(5) = 2.321928.
    // DCG  = (2^3-1)/log2(3) + (2^1-1)/log2(5) = 4.416508 + 0.430677
    //      = 4.847185
    // IDCG = 7/log2(2) + 3/log2(3) + 1/log2(4) = 7 + 1.892789 + 0.5
    //      = 9.392789
    // 4.847185 / 9.392789 = 0.516054
    between(ndcg_at(&ranked, &judged, 10), 0.516_053, 0.516_055);
}

#[test]
fn a_perfect_list_scores_one() {
    let judged = grades(&[(1, 3), (2, 2), (3, 1)]);
    let ranked = list(&[1, 2, 3]);
    assert_eq!(recall_at(&ranked, &judged, 5), Some(1.0));
    assert_eq!(reciprocal_rank(&ranked, &judged), Some(1.0));
    assert_eq!(ndcg_at(&ranked, &judged, 10), Some(1.0));
    // Three of five positions: a short list is not forgiven.
    assert_eq!(precision_at(&ranked, &judged, 5), Some(0.6));
}

#[test]
fn a_larger_k_than_the_list_changes_nothing_but_precision() {
    let (ranked, judged) = worked();
    let at_six = recall_at(&ranked, &judged, 6);
    assert_eq!(recall_at(&ranked, &judged, 20), at_six);
    assert_eq!(recall_at(&ranked, &judged, usize::MAX), at_six);
    // Two hits over 20 positions.
    assert_eq!(precision_at(&ranked, &judged, 20), Some(0.1));
}

#[test]
fn more_relevant_memories_than_k_keep_recall_below_one() {
    let judged = grades(&[
        (1, 1),
        (2, 1),
        (3, 1),
        (4, 1),
        (5, 1),
        (6, 1),
        (7, 1),
        (8, 1),
    ]);
    let ranked = list(&[1, 2, 3, 4, 5, 6]);
    // Five of eight, although all five positions are right.
    assert_eq!(recall_at(&ranked, &judged, 5), Some(0.625));
    assert_eq!(precision_at(&ranked, &judged, 5), Some(1.0));
    // The ideal list is cut at k as well, so nDCG at 5 is whole.
    assert_eq!(ndcg_at(&ranked, &judged, 5), Some(1.0));
}

#[test]
fn an_empty_list_scores_zero_when_something_was_relevant() {
    let judged = grades(&[(1, 2)]);
    assert_eq!(recall_at(&[], &judged, 5), Some(0.0));
    assert_eq!(precision_at(&[], &judged, 5), Some(0.0));
    assert_eq!(reciprocal_rank(&[], &judged), Some(0.0));
    assert_eq!(ndcg_at(&[], &judged, 10), Some(0.0));
    assert_eq!(no_answer(&[], &judged), None);
}

#[test]
fn nothing_relevant_or_no_positions_is_undefined() {
    let ranked = list(&[1, 2]);
    // Judged and found irrelevant is the same as not judged.
    for judged in [Grades::new(), grades(&[(1, 0)])] {
        assert_eq!(recall_at(&ranked, &judged, 5), None);
        assert_eq!(precision_at(&ranked, &judged, 5), None);
        assert_eq!(reciprocal_rank(&ranked, &judged), None);
        assert_eq!(ndcg_at(&ranked, &judged, 10), None);
    }
    let judged = grades(&[(1, 1)]);
    assert_eq!(recall_at(&ranked, &judged, 0), None);
    assert_eq!(precision_at(&ranked, &judged, 0), None);
    assert_eq!(ndcg_at(&ranked, &judged, 0), None);
}

#[test]
fn fr005_any_result_scores_zero_for_a_no_answer_query() {
    for judged in [Grades::new(), grades(&[(1, 0)])] {
        assert_eq!(no_answer(&[], &judged), Some(1.0));
        assert_eq!(no_answer(&list(&[7]), &judged), Some(0.0));
        assert_eq!(no_answer(&list(&[1, 2, 3]), &judged), Some(0.0));
    }
}

#[test]
fn a_repeated_id_counts_once_and_keeps_its_position() {
    let judged = grades(&[(1, 1), (2, 1)]);
    let ranked = list(&[1, 1, 2]);
    assert_eq!(recall_at(&ranked, &judged, 2), Some(0.5));
    assert_eq!(recall_at(&ranked, &judged, 3), Some(1.0));
    // DCG  = 1/log2(2) + 0 + 1/log2(4) = 1.5
    // IDCG = 1/log2(2) + 1/log2(3)     = 1.630930
    // 1.5 / 1.630930 = 0.919721
    between(ndcg_at(&ranked, &judged, 10), 0.919_720, 0.919_722);
}

#[test]
fn equal_grades_may_swap_without_moving_ndcg() {
    let judged = grades(&[(1, 2), (2, 2), (3, 1)]);
    assert_eq!(
        ndcg_at(&list(&[1, 2, 3]), &judged, 10),
        ndcg_at(&list(&[2, 1, 3]), &judged, 10),
    );
}

#[test]
fn a_summary_averages_each_metric_over_the_queries_it_is_defined_for() {
    let (ranked, judged) = worked();
    let none = Grades::new();
    let scores: BTreeMap<String, QueryScores> = [
        ("worked", QueryScores::of(&ranked, &judged, true)),
        (
            "perfect",
            QueryScores::of(&list(&[1]), &grades(&[(1, 3)]), false),
        ),
        ("silent", QueryScores::of(&[], &none, false)),
        ("noisy", QueryScores::of(&list(&[1]), &none, false)),
    ]
    .into_iter()
    .map(|(name, score)| (name.to_owned(), score))
    .collect();
    let summary = Summary::of(&scores);

    assert_eq!((summary.queries, summary.no_answer_queries), (4, 2));
    // (2/3 + 1) / 2 = 0.833333..., at every cutoff.
    between(summary.recall_at_5, 0.833_333, 0.833_334);
    between(summary.recall_at_10, 0.833_333, 0.833_334);
    between(summary.recall_at_20, 0.833_333, 0.833_334);
    // (2/5 + 1/5) / 2 = 0.3
    between(summary.precision_at_5, 0.299_999, 0.300_001);
    // (1/2 + 1) / 2
    assert_eq!(summary.mrr, Some(0.75));
    // (0.516054 + 1) / 2 = 0.758027
    between(summary.ndcg_at_10, 0.758_026, 0.758_028);
    // One of two no-answer queries stayed empty; one of four was truncated.
    assert_eq!(summary.no_answer_rate, Some(0.5));
    assert_eq!(summary.truncation_rate, Some(0.25));
}

#[test]
fn a_summary_of_nothing_is_undefined_and_not_zero() {
    let summary = Summary::of(&BTreeMap::new());
    assert_eq!((summary.queries, summary.no_answer_queries), (0, 0));
    for value in [
        summary.recall_at_5,
        summary.recall_at_10,
        summary.recall_at_20,
        summary.precision_at_5,
        summary.mrr,
        summary.ndcg_at_10,
        summary.no_answer_rate,
        summary.truncation_rate,
    ] {
        assert_eq!(value, None);
    }
}

#[test]
fn latency_percentiles_are_nearest_rank() {
    let of = |millis: Vec<u64>| {
        let samples: Vec<Duration> = millis.into_iter().map(Duration::from_millis).collect();
        Latency::of(&samples).map(|l| (l.p50.as_millis(), l.p95.as_millis(), l.p99.as_millis()))
    };
    assert_eq!(of(vec![]), None);
    assert_eq!(of(vec![7]), Some((7, 7, 7)));
    // n = 10, unsorted: positions ceil(5) = 5, ceil(9.5) = 10, ceil(9.9) = 10.
    assert_eq!(of((1..=10).rev().collect()), Some((5, 10, 10)));
    // n = 200: positions 100, 190 and 198.
    assert_eq!(of((1..=200).collect()), Some((100, 190, 198)));
}

#[test]
fn wilson_intervals_match_hand_computed_values() {
    // z^2 = 3.841459. For 5 of 10:
    // center = (0.5 + 3.841459/20) / 1.3841459 = 0.692073 / 1.384146 = 0.5
    // spread = 1.959964 * sqrt(0.025 + 3.841459/400) / 1.384146
    //        = 1.959964 * 0.186021 / 1.384146 = 0.263407
    let half = Rate::wilson_95(5, 10).unwrap();
    assert_eq!(half.rate, 0.5);
    between(Some(half.low), 0.236_592, 0.236_594);
    between(Some(half.high), 0.763_406, 0.763_408);

    // For 0 of n the upper bound is z^2 / (n + z^2) = 3.841459 / 13.841459
    // = 0.277533, and n of n is its mirror image.
    let zero = Rate::wilson_95(0, 10).unwrap();
    assert_eq!((zero.rate, zero.low), (0.0, 0.0));
    between(Some(zero.high), 0.277_532, 0.277_534);
    let all = Rate::wilson_95(10, 10).unwrap();
    assert_eq!((all.rate, all.high), (1.0, 1.0));
    between(Some(all.low), 0.722_466, 0.722_468);

    assert_eq!(Rate::wilson_95(0, 0), None);
    assert_eq!(Rate::wilson_95(3, 2), None);
    assert!(Rate::wilson_95(1, 29).unwrap().small_sample);
    assert!(!Rate::wilson_95(1, 30).unwrap().small_sample);
}
