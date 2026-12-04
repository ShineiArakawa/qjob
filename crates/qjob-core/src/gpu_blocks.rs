//! Contiguous GPU block selection.

/// Splits `ids` into maximal runs of consecutive IDs, ascending and deduplicated.
#[must_use]
pub fn contiguous_runs(ids: impl IntoIterator<Item = u32>) -> Vec<Vec<u32>> {
    let mut sorted: Vec<u32> = ids.into_iter().collect();
    sorted.sort_unstable();
    sorted.dedup();

    let mut runs: Vec<Vec<u32>> = Vec::new();
    for id in sorted {
        match runs.last_mut() {
            Some(run) if run.last().is_some_and(|&last| last + 1 == id) => run.push(id),
            _ => runs.push(vec![id]),
        }
    }
    runs
}

/// Picks `count` consecutive IDs from the shortest run that fits (lowest start on ties).
///
/// Returns `Some(vec![])` for `count == 0` and `None` when no run is long enough.
#[must_use]
pub fn find_contiguous_block(
    free: impl IntoIterator<Item = u32>,
    count: usize,
) -> Option<Vec<u32>> {
    if count == 0 {
        return Some(Vec::new());
    }
    let mut best = contiguous_runs(free)
        .into_iter()
        .filter(|run| run.len() >= count)
        .min_by_key(|run| (run.len(), run[0]))?;
    best.truncate(count);
    Some(best)
}

/// Length of the longest run of consecutive IDs in `ids`, or 0 when empty.
#[must_use]
pub fn max_contiguous_run(ids: impl IntoIterator<Item = u32>) -> usize {
    contiguous_runs(ids).iter().map(Vec::len).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    mod contiguous_runs_tests {
        use super::*;

        #[test]
        fn empty_input_gives_no_runs() {
            assert_eq!(contiguous_runs([]), Vec::<Vec<u32>>::new());
        }

        #[test]
        fn unsorted_input_with_duplicate_is_normalised() {
            assert_eq!(
                contiguous_runs([3, 1, 2, 7, 5, 6, 1]),
                vec![vec![1, 2, 3], vec![5, 6, 7]]
            );
        }

        #[test]
        fn isolated_ids_form_single_element_runs() {
            assert_eq!(contiguous_runs([0, 2, 4]), vec![vec![0], vec![2], vec![4]]);
        }
    }

    mod find_contiguous_block_tests {
        use super::*;

        #[test]
        fn zero_count_returns_empty() {
            assert_eq!(find_contiguous_block([0, 1], 0), Some(vec![]));
        }

        #[test]
        fn zero_count_with_no_free_ids_returns_empty() {
            assert_eq!(find_contiguous_block([], 0), Some(vec![]));
        }

        #[test]
        fn no_free_ids_returns_none() {
            assert_eq!(find_contiguous_block([], 1), None);
        }

        #[test]
        fn block_starts_at_beginning_of_run() {
            assert_eq!(find_contiguous_block([0, 1, 2, 3], 2), Some(vec![0, 1]));
        }

        #[test]
        fn prefers_shortest_run_that_fits() {
            assert_eq!(find_contiguous_block([0, 1, 2, 4, 5], 2), Some(vec![4, 5]));
        }

        #[test]
        fn single_gpu_prefers_isolated_gpu() {
            assert_eq!(find_contiguous_block([0, 2, 3, 4, 5], 1), Some(vec![0]));
        }

        #[test]
        fn single_gpu_prefers_isolated_gpu_over_lowest_id() {
            assert_eq!(find_contiguous_block([0, 1, 3], 1), Some(vec![3]));
        }

        #[test]
        fn equal_length_runs_pick_lowest_starting_id() {
            assert_eq!(find_contiguous_block([0, 1, 3, 4], 2), Some(vec![0, 1]));
        }

        #[test]
        fn unsorted_input_returns_ascending_block() {
            assert_eq!(find_contiguous_block([5, 4, 3], 3), Some(vec![3, 4, 5]));
        }

        #[test]
        fn no_run_long_enough_returns_none() {
            assert_eq!(find_contiguous_block([0, 2, 5], 2), None);
        }

        #[test]
        fn count_exceeding_free_ids_returns_none() {
            assert_eq!(find_contiguous_block([0, 1], 3), None);
        }

        #[test]
        fn duplicate_and_unsorted_input() {
            assert_eq!(find_contiguous_block([3, 3, 2], 2), Some(vec![2, 3]));
        }

        #[test]
        fn accepts_set() {
            let free: std::collections::HashSet<u32> = [0, 1, 2, 3].into();
            assert_eq!(find_contiguous_block(free, 2), Some(vec![0, 1]));
        }
    }

    mod max_contiguous_run_tests {
        use super::*;

        #[test]
        fn empty_input_gives_zero() {
            assert_eq!(max_contiguous_run([]), 0);
        }

        #[test]
        fn isolated_ids_give_one() {
            assert_eq!(max_contiguous_run([0, 2, 5]), 1);
        }

        #[test]
        fn longest_run_wins() {
            assert_eq!(max_contiguous_run([0, 1, 3, 4, 5]), 3);
        }
    }

    /// Every subset of GPUs 0..8 as a sorted id list.
    fn all_subsets() -> impl Iterator<Item = Vec<u32>> {
        (0u32..1 << 8).map(|mask| (0..8).filter(|bit| mask >> bit & 1 == 1).collect())
    }

    mod exhaustive_subsets {
        use super::*;

        #[test]
        fn block_found_exactly_when_a_long_enough_run_exists() {
            for subset in all_subsets() {
                for count in 1..=8 {
                    let found = find_contiguous_block(subset.iter().copied(), count).is_some();
                    let expected = count <= max_contiguous_run(subset.iter().copied());
                    assert_eq!(found, expected, "subset={subset:?}, count={count}");
                }
            }
        }

        #[test]
        fn found_block_is_consecutive_free_ids_of_requested_length() {
            for subset in all_subsets() {
                for count in 1..=8 {
                    let Some(block) = find_contiguous_block(subset.iter().copied(), count) else {
                        continue;
                    };
                    let context = format!("subset={subset:?}, count={count}, block={block:?}");
                    assert_eq!(block.len(), count, "{context}");
                    assert!(block.windows(2).all(|w| w[1] - w[0] == 1), "{context}");
                    assert!(block.iter().all(|id| subset.contains(id)), "{context}");
                }
            }
        }
    }
}
