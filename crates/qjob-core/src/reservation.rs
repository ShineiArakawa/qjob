//! Reservations: the CPU partitions of GPUs and the CPU IDs a reservation gets (design §6.3, §6.4).

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::iter;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::job::ParseError;
use crate::placement::{Slot, nearest, pick_cpus, share_by_window};
use crate::topology::{NumaNode, Topology};

/// Who may create and manage reservations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReservationMode {
    /// Administrators only.
    #[default]
    Admin,
    /// Any user, for a reservation they own.
    #[serde(rename = "self")]
    SelfService,
}

impl ReservationMode {
    /// The lowercase name used in the database and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::SelfService => "self",
        }
    }
}

impl FromStr for ReservationMode {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "admin" => Ok(Self::Admin),
            "self" => Ok(Self::SelfService),
            _ => Err(ParseError::new("reservation mode", s)),
        }
    }
}

/// IDs other reservations hold.
#[derive(Clone, Copy, Debug)]
pub struct Taken<'a> {
    /// CPU IDs.
    pub cpus: &'a BTreeSet<u32>,
    /// GPU IDs.
    pub gpus: &'a BTreeSet<u32>,
}

/// CPUs of `gpu`'s partition, ascending; empty when the GPU has no node.
///
/// A node's `C` physical cores are split evenly among its `G` GPUs:
/// the `i`th GPU holds every thread of cores `⌊i·C/G⌋..⌊(i+1)·C/G⌋`.
#[must_use]
pub fn partition(topo: &Topology, gpu: u32) -> Vec<u32> {
    let mut cpus: Vec<u32> = partition_cores(topo, gpu)
        .unwrap_or_default()
        .iter()
        .flatten()
        .copied()
        .collect();
    cpus.sort_unstable();
    cpus
}

/// Default CPU count for a reservation of `gpus`: the size of their partitions, at least 1.
///
/// A GPU without a node counts as the topology's CPUs ÷ its GPUs.
#[must_use]
pub fn default_cpus(topo: &Topology, gpus: &[u32]) -> u32 {
    let gpu_count =
        topo.nodes.iter().map(|node| node.gpus.len()).sum::<usize>() + topo.floating_gpus.len();
    let per_gpu = topo
        .nodes
        .iter()
        .map(|node| node.cpus().count())
        .sum::<usize>()
        .checked_div(gpu_count)
        .unwrap_or(0);
    let total: usize = gpus
        .iter()
        .map(|&gpu| {
            partition_cores(topo, gpu).map_or(per_gpu, |cores| cores.iter().map(Vec::len).sum())
        })
        .sum();
    u32::try_from(total.max(1)).unwrap_or(u32::MAX)
}

/// Default memory for a reservation of `gpus` out of `managed_gpus`: `⌊total × gpus ÷ managed⌋`.
#[must_use]
pub fn default_mem_mb(total_mem_mb: u32, gpus: usize, managed_gpus: usize) -> u32 {
    let share = (u64::from(total_mem_mb) * gpus as u64)
        .checked_div(managed_gpus as u64)
        .unwrap_or(0);
    u32::try_from(share).unwrap_or(u32::MAX)
}

/// Picks `count` CPU IDs, ascending, for a reservation of `gpus` by the rules of design §6.3.
///
/// When the free part of the GPUs' own partitions suffices, it is shared among their nodes as for
/// a GPU job. Otherwise all of it is taken and the rest made up from the other partitions of the
/// same nodes, then from the other nodes by distance.
/// Returns `None` when fewer than `count` CPUs are outside `taken.cpus`.
#[must_use]
pub fn choose_cpus(
    topo: &Topology,
    gpus: &[u32],
    count: u32,
    taken: Taken<'_>,
) -> Option<Vec<u32>> {
    let count = count as usize;
    let free: BTreeSet<u32> = topo
        .nodes
        .iter()
        .flat_map(NumaNode::cpus)
        .filter(|cpu| !taken.cpus.contains(cpu))
        .collect();
    let own: BTreeSet<u32> = gpus
        .iter()
        .filter_map(|&gpu| partition_cores(topo, gpu))
        .flatten()
        .flatten()
        .copied()
        .filter(|cpu| free.contains(cpu))
        .collect();

    let mut picked: Vec<u32> = if count <= own.len() {
        let mut slots: Vec<Slot<'_>> = topo
            .nodes
            .iter()
            .map(|node| Slot::new(node, &own))
            .collect();
        share_by_window(topo, &mut slots, gpus, count);
        slots
            .iter()
            .flat_map(|slot| pick_cpus(&slot.node.cores, &own, slot.take))
            .collect()
    } else {
        let mut picked: Vec<u32> = own.into_iter().collect();
        for cores in make_up_order(topo, gpus, taken.gpus) {
            picked.extend(pick_cpus(cores, &free, count - picked.len()));
        }
        picked
    };
    picked.sort_unstable();
    (picked.len() == count).then_some(picked)
}

/// Units of cores, in the order they make up a shortfall of a reservation of `gpus`.
///
/// The nodes of `gpus` together, then each other node by distance, give in turn
/// the partitions of `reserved` GPUs (ascending), those of unreserved GPUs
/// (descending, top core first) and the cores of a node without GPUs.
fn make_up_order<'a>(
    topo: &'a Topology,
    gpus: &[u32],
    reserved: &BTreeSet<u32>,
) -> Vec<Vec<&'a Vec<u32>>> {
    let (homes, mut others): (Vec<&NumaNode>, Vec<&NumaNode>) = topo
        .nodes
        .iter()
        .partition(|node| node.gpus.iter().any(|gpu| gpus.contains(gpu)));
    let anchors: Vec<u32> = homes.iter().map(|node| node.id).collect();
    others.sort_by_key(|node| (nearest(topo, node.id, &anchors), node.id));

    let mut order = Vec::new();
    for group in iter::once(homes).chain(others.into_iter().map(|node| vec![node])) {
        let (mut held, mut unreserved): (Vec<_>, Vec<_>) = group
            .iter()
            .flat_map(|&node| {
                (0..node.gpus.len()).map(move |index| (node.gpus[index], share(node, index)))
            })
            .filter(|(gpu, _)| !gpus.contains(gpu))
            .partition(|(gpu, _)| reserved.contains(gpu));
        held.sort_by_key(|&(gpu, _)| gpu);
        unreserved.sort_by_key(|&(gpu, _)| Reverse(gpu));
        order.extend(held.into_iter().map(|(_, cores)| cores.iter().collect()));
        order.extend(
            unreserved
                .into_iter()
                .map(|(_, cores)| cores.iter().rev().collect()),
        );
        order.extend(
            group
                .iter()
                .filter(|node| node.gpus.is_empty())
                .map(|node| node.cores.iter().collect()),
        );
    }
    order
}

/// Cores of `gpu`'s partition, or `None` when the GPU has no node.
fn partition_cores(topo: &Topology, gpu: u32) -> Option<&[Vec<u32>]> {
    topo.nodes.iter().find_map(|node| {
        let index = node.gpus.iter().position(|&id| id == gpu)?;
        Some(share(node, index))
    })
}

/// Cores of the partition of the node's `index`th GPU.
fn share(node: &NumaNode, index: usize) -> &[Vec<u32>] {
    let (cores, gpus) = (node.cores.len(), node.gpus.len());
    &node.cores[index * cores / gpus..(index + 1) * cores / gpus]
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use proptest::prelude::*;
    use proptest::sample::subsequence;
    use rstest::rstest;

    use super::*;
    use crate::topology::fixtures::two_socket as two_nodes;

    /// One node without SMT: CPUs 0–31 and GPUs 0–3.
    fn lab() -> Topology {
        Topology::flat(32, &[0, 1, 2, 3])
    }

    /// Two nodes of 8 cores × 2 threads; node `n` holds cores `8n..8n + 8` and GPUs `2n`, `2n + 1`,
    /// and core `i` is CPUs `i` and `i + 16`.
    fn smt() -> Topology {
        Topology {
            nodes: (0u32..2)
                .map(|id| NumaNode {
                    id,
                    cores: (8 * id..8 * id + 8)
                        .map(|core| vec![core, core + 16])
                        .collect(),
                    gpus: vec![2 * id, 2 * id + 1],
                    distances: Vec::new(),
                })
                .collect(),
            floating_gpus: Vec::new(),
        }
    }

    /// No other reservation.
    fn none() -> Taken<'static> {
        static EMPTY: BTreeSet<u32> = BTreeSet::new();
        Taken {
            cpus: &EMPTY,
            gpus: &EMPTY,
        }
    }

    #[rstest]
    #[case(0, 0..12)]
    #[case(1, 12..24)]
    #[case(4, 48..60)]
    fn partition_splits_a_node_evenly(#[case] gpu: u32, #[case] cpus: Range<u32>) {
        assert_eq!(partition(&two_nodes(), gpu), cpus.collect::<Vec<_>>());
    }

    #[test]
    fn partition_holds_whole_cores() {
        assert_eq!(partition(&smt(), 0), [0, 1, 2, 3, 16, 17, 18, 19]);
        assert_eq!(partition(&smt(), 3), [12, 13, 14, 15, 28, 29, 30, 31]);
    }

    #[test]
    fn defaults_follow_the_gpu_share() {
        assert_eq!(default_cpus(&two_nodes(), &[0, 1]), 24);
        assert_eq!(default_mem_mb(1_000_000, 2, 8), 250_000);
        assert_eq!(
            choose_cpus(&two_nodes(), &[0, 1], 24, none()),
            Some((0..24).collect())
        );
    }

    #[test]
    fn fewer_cpus_come_from_the_start_of_the_partitions() {
        assert_eq!(
            choose_cpus(&two_nodes(), &[0, 1], 12, none()),
            Some((0..12).collect())
        );
    }

    #[test]
    fn a_block_across_nodes_shares_by_gpu_count() {
        let cpus: Vec<u32> = (36..42).chain(48..54).collect();
        assert_eq!(choose_cpus(&two_nodes(), &[3, 4], 12, none()), Some(cpus));
    }

    #[test]
    fn extra_cpus_come_from_the_highest_unreserved_partition() {
        // 設計書のレビューで出た例: GPU 3 に 16 個。GPU 0 の区画(0-7)には手を付けない。
        assert_eq!(
            choose_cpus(&lab(), &[3], 16, none()),
            Some((16..32).collect())
        );
    }

    #[test]
    fn a_taken_partition_is_made_up_from_a_reserved_gpus_leftover() {
        let (cpus, gpus) = ((0..8).collect(), [3].into());
        let taken = Taken {
            cpus: &cpus,
            gpus: &gpus,
        };
        assert_eq!(default_cpus(&lab(), &[0]), 8);
        assert_eq!(
            choose_cpus(&lab(), &[0], 8, taken),
            Some((24..32).collect())
        );
    }

    #[test]
    fn too_few_unreserved_cpus_is_none() {
        let (cpus, gpus) = ((0..30).collect(), [1, 2, 3].into());
        assert_eq!(
            choose_cpus(
                &lab(),
                &[0],
                8,
                Taken {
                    cpus: &cpus,
                    gpus: &gpus
                }
            ),
            None
        );
    }

    #[test]
    fn smt_cores_are_taken_whole() {
        assert_eq!(choose_cpus(&smt(), &[0], 3, none()), Some(vec![0, 1, 16]));
        assert_eq!(
            choose_cpus(&smt(), &[0], 10, none()),
            Some(vec![0, 1, 2, 3, 7, 16, 17, 18, 19, 23])
        );
        let (cpus, gpus) = ([16].into(), BTreeSet::new());
        let taken = Taken {
            cpus: &cpus,
            gpus: &gpus,
        };
        assert_eq!(choose_cpus(&smt(), &[0], 2, taken), Some(vec![1, 17]));
    }

    #[test]
    fn a_far_node_makes_up_what_the_near_one_lacks() {
        let cpus: Vec<u32> = (0..48).chain(84..96).collect();
        assert_eq!(choose_cpus(&two_nodes(), &[0], 60, none()), Some(cpus));
    }

    #[test]
    fn a_gpu_without_a_node_gets_the_average_share() {
        let topo = Topology {
            floating_gpus: vec![8],
            ..two_nodes()
        };
        assert_eq!(partition(&topo, 8), Vec::<u32>::new());
        assert_eq!(default_cpus(&topo, &[8]), 10);
        assert_eq!(default_cpus(&topo, &[0, 8]), 22);
        assert_eq!(
            choose_cpus(&topo, &[8], 10, none()),
            Some((38..48).collect())
        );
    }

    #[test]
    fn default_cpus_is_at_least_one_when_cores_are_fewer_than_gpus() {
        let topo = Topology::flat(2, &[0, 1, 2, 3]);
        assert_eq!(partition(&topo, 0), Vec::<u32>::new());
        assert_eq!(default_cpus(&topo, &[0]), 1);
        assert_eq!(default_cpus(&topo, &[1, 3]), 2);
    }

    #[test]
    fn mode_round_trips_through_text_and_json() {
        assert_eq!(ReservationMode::default(), ReservationMode::Admin);
        assert_eq!(ReservationMode::Admin.as_str(), "admin");
        assert_eq!(ReservationMode::SelfService.as_str(), "self");
        for mode in [ReservationMode::Admin, ReservationMode::SelfService] {
            assert_eq!(mode.as_str().parse::<ReservationMode>().unwrap(), mode);
            assert_eq!(
                serde_json::to_string(&mode).unwrap(),
                format!("\"{}\"", mode.as_str())
            );
        }
        assert!("bogus".parse::<ReservationMode>().is_err());
    }

    /// An arbitrary subset of `ids` as a set.
    fn subset(ids: Vec<u32>) -> impl Strategy<Value = BTreeSet<u32>> {
        let len = ids.len();
        subsequence(ids, 0..=len).prop_map(BTreeSet::from_iter)
    }

    proptest! {
        /// The CPUs are `count` distinct free IDs, from the own partitions first;
        /// `None` only when fewer than `count` are free.
        #[test]
        fn choice_respects_count_and_taken(
            topo in prop_oneof![Just(two_nodes()), Just(smt()), Just(lab())],
            gpus in subsequence((0u32..8).collect::<Vec<_>>(), 1..=8),
            cpus in subset((0..96).collect()),
            held in subset((0..8).collect()),
            count in 0u32..=100,
        ) {
            let free: BTreeSet<u32> =
                topo.nodes.iter().flat_map(NumaNode::cpus).filter(|cpu| !cpus.contains(cpu)).collect();
            let own: BTreeSet<u32> =
                gpus.iter().flat_map(|&gpu| partition(&topo, gpu)).filter(|cpu| free.contains(cpu)).collect();
            let taken = Taken { cpus: &cpus, gpus: &held };
            match choose_cpus(&topo, &gpus, count, taken) {
                Some(picked) => {
                    prop_assert_eq!(picked.len(), count as usize);
                    prop_assert!(picked.windows(2).all(|pair| pair[0] < pair[1]));
                    prop_assert!(picked.iter().all(|cpu| free.contains(cpu)));
                    if picked.len() <= own.len() {
                        prop_assert!(picked.iter().all(|cpu| own.contains(cpu)));
                    } else {
                        prop_assert!(own.iter().all(|cpu| picked.contains(cpu)));
                    }
                }
                None => prop_assert!(free.len() < count as usize),
            }
        }
    }
}
