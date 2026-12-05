//! NUMA-aware choice of the CPU and GPU IDs a job runs on.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use crate::gpu_blocks::contiguous_runs;
use crate::topology::{NumaNode, Topology};

/// Resources a job asks for.
#[derive(Clone, Copy, Debug)]
pub struct Request {
    /// Number of logical CPUs.
    pub cpus: u32,
    /// Number of GPUs.
    pub gpus: u32,
}

/// CPU and GPU IDs chosen for a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    /// Logical CPU IDs, ascending.
    pub cpus: Vec<u32>,
    /// Consecutive GPU IDs, ascending.
    pub gpus: Vec<u32>,
}

/// Picks CPUs and a consecutive GPU block for `req` by the rules of design §7.4.
///
/// Returns `None` only when too few CPUs are free or no free GPU run is long enough.
/// Free CPUs outside `topo` are ignored; free GPUs outside it count as floating.
#[must_use]
#[expect(
    clippy::similar_names,
    reason = "the CPU and GPU sets are parallel inputs"
)]
pub fn place(
    topo: &Topology,
    free_cpus: &BTreeSet<u32>,
    free_gpus: &BTreeSet<u32>,
    req: Request,
) -> Option<Placement> {
    let cpus = req.cpus as usize;
    let mut slots: Vec<Slot<'_>> = topo
        .nodes
        .iter()
        .map(|node| Slot::new(node, free_cpus))
        .collect();
    if slots.iter().map(|slot| slot.free).sum::<usize>() < cpus {
        return None;
    }

    let gpus = match NonZeroUsize::new(req.gpus as usize) {
        Some(count) => choose_window(&slots, free_gpus, count, cpus)?,
        None => Vec::new(),
    };
    if slots.iter().any(|slot| slot.window_gpus(&gpus) > 0) {
        share_by_window(topo, &mut slots, &gpus, cpus);
    } else {
        share_without_gpus(topo, &mut slots, free_gpus, cpus);
    }

    let mut picked: Vec<u32> = slots
        .iter()
        .flat_map(|slot| pick_cpus(&slot.node.cores, free_cpus, slot.take))
        .collect();
    picked.sort_unstable();
    Some(Placement { cpus: picked, gpus })
}

/// A node, how many of its CPUs are free, and how many the job takes.
pub(crate) struct Slot<'a> {
    pub(crate) node: &'a NumaNode,
    free: usize,
    pub(crate) take: usize,
}

impl<'a> Slot<'a> {
    pub(crate) fn new(node: &'a NumaNode, free_cpus: &BTreeSet<u32>) -> Self {
        let free = node.cpus().filter(|cpu| free_cpus.contains(cpu)).count();
        Self {
            node,
            free,
            take: 0,
        }
    }

    /// GPUs of `window` attached to this node.
    fn window_gpus(&self, window: &[u32]) -> usize {
        window
            .iter()
            .filter(|gpu| self.node.gpus.contains(gpu))
            .count()
    }

    /// Free CPUs not taken yet.
    fn spare(&self) -> usize {
        self.free - self.take
    }
}

/// The window of `count` free consecutive GPUs with the smallest
/// (nodes spanned, local CPU shortfall, run length, off the run's ends, first ID).
fn choose_window(
    slots: &[Slot<'_>],
    free_gpus: &BTreeSet<u32>,
    count: NonZeroUsize,
    cpus: usize,
) -> Option<Vec<u32>> {
    let runs = contiguous_runs(free_gpus.iter().copied());
    runs.iter()
        .flat_map(|run| {
            run.windows(count.get())
                .enumerate()
                .map(move |(offset, window)| {
                    let inner = offset > 0 && offset + window.len() < run.len();
                    let key = (locality(slots, window, cpus), run.len(), inner, window[0]);
                    (key, window)
                })
        })
        .min_by_key(|&(key, _)| key)
        .map(|(_, window)| window.to_vec())
}

/// Nodes `window` spans and how many of `cpus` they cannot supply; `(0, 0)` when every GPU floats.
fn locality(slots: &[Slot<'_>], window: &[u32], cpus: usize) -> (usize, usize) {
    let (spanned, local) = slots
        .iter()
        .filter(|slot| slot.window_gpus(window) > 0)
        .fold((0, 0), |(spanned, local), slot| {
            (spanned + 1, local + slot.free)
        });
    if spanned == 0 {
        (0, 0)
    } else {
        (spanned, cpus.saturating_sub(local))
    }
}

/// GPU job: CPUs from the window's nodes first, then from the nodes nearest to them.
pub(crate) fn share_by_window(
    topo: &Topology,
    slots: &mut [Slot<'_>],
    window: &[u32],
    cpus: usize,
) {
    split_by_gpus(slots, window, cpus);
    let anchors: Vec<u32> = slots
        .iter()
        .filter(|slot| slot.window_gpus(window) > 0)
        .map(|slot| slot.node.id)
        .collect();
    let mut left = cpus - slots.iter().map(|slot| slot.take).sum::<usize>();
    for in_window in [true, false] {
        let mut order: Vec<&mut Slot<'_>> = slots
            .iter_mut()
            .filter(|slot| anchors.contains(&slot.node.id) == in_window)
            .collect();
        order.sort_by_key(|slot| {
            let near = nearest(topo, slot.node.id, &anchors);
            (near, Reverse(slot.spare()), slot.node.id)
        });
        for slot in order {
            let more = left.min(slot.spare());
            slot.take += more;
            left -= more;
        }
    }
}

/// Shares `cpus` among nodes in proportion to their GPUs in `window`, capped by free CPUs.
///
/// Rounding follows the largest remainder method, ties going to the lower node ID.
fn split_by_gpus(slots: &mut [Slot<'_>], window: &[u32], cpus: usize) {
    let weighted: Vec<(usize, &mut Slot<'_>)> = slots
        .iter_mut()
        .map(|slot| (slot.window_gpus(window), slot))
        .collect();
    let Some(gpus) = NonZeroUsize::new(weighted.iter().map(|(weight, _)| weight).sum()) else {
        return;
    };
    let mut remainders: Vec<(usize, &mut Slot<'_>)> = weighted
        .into_iter()
        .map(|(weight, slot)| {
            // Both factors are at most `u32::MAX`, so the product fits in a 64-bit `usize`.
            let scaled = cpus * weight;
            slot.take = scaled / gpus;
            (scaled % gpus, slot)
        })
        .collect();
    remainders.sort_by_key(|(remainder, slot)| (Reverse(*remainder), slot.node.id));
    let short = cpus - remainders.iter().map(|(_, slot)| slot.take).sum::<usize>();
    for (_, slot) in remainders.into_iter().take(short) {
        slot.take += 1;
    }
    for slot in slots {
        slot.take = slot.take.min(slot.free);
    }
}

/// CPU-only job: the best single node that fits, else nodes added outward from the freest one.
fn share_without_gpus(
    topo: &Topology,
    slots: &mut [Slot<'_>],
    free_gpus: &BTreeSet<u32>,
    cpus: usize,
) {
    let fitting = slots
        .iter_mut()
        .filter(|slot| slot.free >= cpus)
        .min_by_key(|slot| {
            let unreserved = slot.free - reserve(slot, free_gpus);
            (
                cpus.saturating_sub(unreserved),
                slot.free - cpus,
                slot.node.id,
            )
        });
    if let Some(slot) = fitting {
        slot.take = cpus;
        return;
    }

    let mut chosen: Vec<u32> = Vec::new();
    let mut left = cpus;
    while left > 0 {
        let Some(slot) = slots
            .iter_mut()
            .filter(|slot| !chosen.contains(&slot.node.id))
            .min_by_key(|slot| {
                let near = nearest(topo, slot.node.id, &chosen);
                (near, Reverse(slot.free), slot.node.id)
            })
        else {
            break;
        };
        chosen.push(slot.node.id);
        slot.take = left.min(slot.free);
        left -= slot.take;
    }
}

/// CPUs to keep free for the node's idle GPUs: idle GPUs × ⌊managed CPUs ÷ managed GPUs⌋,
/// at most its free CPUs.
fn reserve(slot: &Slot<'_>, free_gpus: &BTreeSet<u32>) -> usize {
    let node = slot.node;
    let per_gpu = node
        .cpus()
        .count()
        .checked_div(node.gpus.len())
        .unwrap_or(0);
    let idle = node
        .gpus
        .iter()
        .filter(|gpu| free_gpus.contains(gpu))
        .count();
    slot.free.min(idle * per_gpu)
}

/// Shortest distance from node `id` to any of `anchors`; 0 without anchors.
pub(crate) fn nearest(topo: &Topology, id: u32, anchors: &[u32]) -> u32 {
    anchors
        .iter()
        .map(|&anchor| topo.distance(id, anchor))
        .min()
        .unwrap_or(0)
}

/// The first `count` free CPUs of `cores`, taking fully free cores before partly free ones.
pub(crate) fn pick_cpus<'a>(
    cores: impl IntoIterator<Item = &'a Vec<u32>>,
    free_cpus: &BTreeSet<u32>,
    count: usize,
) -> impl Iterator<Item = u32> {
    let (whole, partial): (Vec<&Vec<u32>>, Vec<&Vec<u32>>) = cores
        .into_iter()
        .partition(|core| core.iter().all(|cpu| free_cpus.contains(cpu)));
    whole
        .into_iter()
        .chain(partial)
        .flatten()
        .copied()
        .filter(|cpu| free_cpus.contains(cpu))
        .take(count)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::ops::RangeInclusive;

    use proptest::prelude::*;
    use proptest::sample::subsequence;
    use rstest::rstest;

    use super::*;
    use crate::gpu_blocks::find_contiguous_block;
    use crate::topology::Topology;
    use crate::topology::fixtures::{smt_single, three_node, two_socket, two_socket_swapped};

    /// `topo` with `gpu` detached from its node and floating.
    fn with_floating(mut topo: Topology, gpu: u32) -> Topology {
        for node in &mut topo.nodes {
            node.gpus.retain(|&attached| attached != gpu);
        }
        topo.floating_gpus.push(gpu);
        topo
    }

    fn all_cpus(topo: &Topology) -> BTreeSet<u32> {
        topo.nodes
            .iter()
            .flat_map(|node| node.cores.iter().flatten().copied())
            .collect()
    }

    fn all_gpus(topo: &Topology) -> BTreeSet<u32> {
        let attached = topo.nodes.iter().flat_map(|node| node.gpus.iter().copied());
        attached.chain(topo.floating_gpus.iter().copied()).collect()
    }

    /// `free_*: None` means every CPU or GPU of `topo` is free; `expected` is `(gpus, cpus)`.
    #[rstest]
    #[case::empty_two_gpus(two_socket(), None, None, (24, 2), Some((vec![0, 1], (0..=23).collect())))]
    #[case::node0_gpus_busy(
        two_socket(),
        Some((24..=95).collect()),
        Some((4..=7).collect()),
        (24, 2),
        Some((vec![4, 5], (48..=71).collect()))
    )]
    #[case::avoid_straddling(
        two_socket(),
        None,
        Some((2..=7).collect()),
        (48, 4),
        Some((vec![4, 5, 6, 7], (48..=95).collect()))
    )]
    #[case::cpu_only_empty(two_socket(), None, None, (8, 0), Some((vec![], (0..=7).collect())))]
    #[case::swapped_gpus(
        two_socket_swapped(),
        None,
        None,
        (24, 2),
        Some((vec![0, 1], (48..=71).collect()))
    )]
    #[case::prefer_node_with_cpus(
        two_socket(),
        Some((0..=9).chain(48..=95).collect()),
        None,
        (24, 2),
        Some((vec![6, 7], (48..=71).collect()))
    )]
    #[case::spill_to_other_node(two_socket(), None, None, (60, 1), Some((vec![0], (0..=59).collect())))]
    #[case::cpu_only_spares_gpu_cores(
        two_socket(),
        Some((28..=95).collect()),
        Some((4..=7).collect()),
        (8, 0),
        Some((vec![], (28..=35).collect()))
    )]
    #[case::cpu_only_spanning(two_socket(), None, None, (60, 0), Some((vec![], (0..=59).collect())))]
    #[case::split_across_window(
        two_socket(),
        None,
        Some(vec![3, 4]),
        (5, 2),
        Some((vec![3, 4], vec![0, 1, 2, 48, 49]))
    )]
    #[case::smt_whole_core(smt_single(), None, None, (2, 0), Some((vec![], vec![0, 4])))]
    #[case::smt_odd_request(
        smt_single(),
        Some(vec![1, 2, 3, 5, 6, 7]),
        None,
        (3, 0),
        Some((vec![], vec![1, 2, 5]))
    )]
    #[case::too_many_cpus(two_socket(), Some((0..=3).collect()), None, (5, 0), None)]
    #[case::no_gpu_run(two_socket(), None, Some(vec![0, 2, 4]), (1, 2), None)]
    #[case::spill_prefers_freer_of_equally_near(
        three_node(),
        Some((0..=19).chain(32..=41).collect()),
        Some(vec![0]),
        (20, 1),
        Some((vec![0], (0..=15).chain(32..=35).collect()))
    )]
    #[case::spill_tie_goes_to_lower_id(
        three_node(),
        Some((0..=21).chain(32..=37).collect()),
        Some(vec![0]),
        (20, 1),
        Some((vec![0], (0..=19).collect()))
    )]
    #[case::spill_prefers_nearer_over_freer(
        three_node(),
        Some((0..=3).chain(16..=47).collect()),
        Some(vec![2]),
        (20, 1),
        Some((vec![2], (0..=3).chain(16..=31).collect()))
    )]
    #[case::cpu_only_grows_from_freest_by_distance(
        three_node(),
        Some((0..=7).chain(16..=27).chain(32..=47).collect()),
        None,
        (20, 0),
        Some((vec![], (0..=3).chain(32..=47).collect()))
    )]
    #[case::cpu_only_growth_prefers_freer_of_equally_near(
        three_node(),
        Some((0..=19).chain(32..=41).collect()),
        None,
        (20, 0),
        Some((vec![], (0..=15).chain(32..=35).collect()))
    )]
    #[case::cpu_only_growth_tie_goes_to_lower_id(
        three_node(),
        Some((0..=21).chain(32..=37).collect()),
        None,
        (20, 0),
        Some((vec![], (0..=19).collect()))
    )]
    #[case::top_up_within_window(
        two_socket(),
        Some((0..=1).chain(48..=95).collect()),
        Some(vec![3, 4]),
        (10, 2),
        Some((vec![3, 4], (0..=1).chain(48..=55).collect()))
    )]
    #[case::top_up_within_window_before_other_nodes(
        three_node(),
        Some((0..=1).chain(16..=47).collect()),
        Some(vec![1, 2]),
        (10, 2),
        Some((vec![1, 2], (0..=1).chain(16..=23).collect()))
    )]
    #[case::mixed_window_with_floating_gpu(
        with_floating(two_socket(), 3),
        None,
        Some(vec![3, 4]),
        (10, 2),
        Some((vec![3, 4], (48..=57).collect()))
    )]
    fn places_by_the_rules(
        #[case] topo: Topology,
        #[case] free_cpus: Option<Vec<u32>>,
        #[case] free_gpus: Option<Vec<u32>>,
        #[case] request: (u32, u32),
        #[case] expected: Option<(Vec<u32>, Vec<u32>)>,
    ) {
        let free_cpus = free_cpus.map_or_else(|| all_cpus(&topo), BTreeSet::from_iter);
        let free_gpus = free_gpus.map_or_else(|| all_gpus(&topo), BTreeSet::from_iter);
        let (cpus, gpus) = request;
        let expected = expected.map(|(gpus, cpus)| Placement { cpus, gpus });
        assert_eq!(
            place(&topo, &free_cpus, &free_gpus, Request { cpus, gpus }),
            expected
        );
    }

    #[test]
    fn floating_gpus_use_cpu_only_rule() {
        let mut topo = two_socket();
        for node in &mut topo.nodes {
            node.gpus.clear();
        }
        topo.floating_gpus = (0..=7).collect();
        let placed = place(
            &topo,
            &all_cpus(&topo),
            &all_gpus(&topo),
            Request { cpus: 8, gpus: 1 },
        );
        assert_eq!(
            placed,
            Some(Placement {
                cpus: (0..=7).collect(),
                gpus: vec![0]
            })
        );
    }

    #[test]
    fn zero_cpus_gives_empty_cpu_list() {
        let topo = two_socket();
        let placed = place(
            &topo,
            &BTreeSet::new(),
            &all_gpus(&topo),
            Request { cpus: 0, gpus: 1 },
        );
        assert_eq!(
            placed,
            Some(Placement {
                cpus: vec![],
                gpus: vec![0]
            })
        );
    }

    /// An arbitrary subset of `ids` as a set.
    fn subset(ids: Vec<u32>) -> impl Strategy<Value = BTreeSet<u32>> {
        let len = ids.len();
        subsequence(ids, 0..=len).prop_map(BTreeSet::from_iter)
    }

    fn request(
        cpus: RangeInclusive<u32>,
        gpus: RangeInclusive<u32>,
    ) -> impl Strategy<Value = Request> {
        (cpus, gpus).prop_map(|(cpus, gpus)| Request { cpus, gpus })
    }

    /// A flat topology with arbitrary GPU IDs, free sets inside it, and a request.
    fn flat_case() -> impl Strategy<Value = (Topology, BTreeSet<u32>, BTreeSet<u32>, Request)> {
        (
            0u32..=24,
            subsequence((0u32..12).collect::<Vec<_>>(), 0..=12),
        )
            .prop_flat_map(|(total_cpus, gpu_ids)| {
                let topo = Topology::flat(total_cpus, &gpu_ids);
                let max_gpus = u32::try_from(gpu_ids.len()).unwrap_or(u32::MAX) + 1;
                (
                    Just(topo),
                    subset((0..total_cpus).collect()),
                    subset(gpu_ids),
                    request(0..=total_cpus + 2, 0..=max_gpus),
                )
            })
    }

    proptest! {
        /// Returned IDs are free, match the request in number, and the GPUs are consecutive.
        #[test]
        fn placement_respects_request(
            free_cpus in subset((0..96).collect()),
            free_gpus in subset((0..8).collect()),
            req in request(0..=100, 0..=9),
        ) {
            let topo = two_socket();
            if let Some(p) = place(&topo, &free_cpus, &free_gpus, req) {
                prop_assert_eq!(p.cpus.len(), req.cpus as usize);
                prop_assert_eq!(p.gpus.len(), req.gpus as usize);
                prop_assert!(p.cpus.iter().all(|c| free_cpus.contains(c)));
                prop_assert!(p.cpus.windows(2).all(|w| w[0] < w[1]));
                prop_assert!(p.gpus.windows(2).all(|w| w[1] == w[0] + 1));
                prop_assert!(p.gpus.iter().all(|g| free_gpus.contains(g)));
            } else {
                let enough_cpus = free_cpus.len() >= req.cpus as usize;
                let enough_gpus =
                    find_contiguous_block(free_gpus.iter().copied(), req.gpus as usize).is_some();
                prop_assert!(!(enough_cpus && enough_gpus));
            }
        }

        /// On a single node without SMT the choice matches the Python rule.
        #[test]
        fn flat_topology_matches_legacy_rule((topo, free_cpus, free_gpus, req) in flat_case()) {
            let legacy_gpus = find_contiguous_block(free_gpus.iter().copied(), req.gpus as usize);
            let legacy_cpus: Vec<u32> = free_cpus.iter().copied().take(req.cpus as usize).collect();
            match place(&topo, &free_cpus, &free_gpus, req) {
                Some(p) => {
                    prop_assert_eq!(Some(p.gpus), legacy_gpus);
                    prop_assert_eq!(p.cpus, legacy_cpus);
                }
                None => prop_assert!(legacy_gpus.is_none() || legacy_cpus.len() < req.cpus as usize),
            }
        }
    }
}
