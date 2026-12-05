//! Reservations: the IDs a reservation gets and what it waits for (design §6.2–§6.5).

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::iter;
use std::num::NonZeroUsize;
use std::str::FromStr;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::gpu_blocks::contiguous_runs;
use crate::job::{JobId, ParseError};
use crate::placement::{Slot, nearest, pick_cpus, share_by_window};
use crate::schedule::RunningJob;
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

/// One reservation; slices of them run from the oldest to the newest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    /// Reservation ID.
    pub id: i64,
    /// GPU IDs.
    pub gpus: BTreeSet<u32>,
    /// CPU IDs.
    pub cpus: BTreeSet<u32>,
    /// Memory in MB.
    pub mem_mb: u32,
    /// Users whose jobs run in it.
    pub members: BTreeSet<String>,
    /// Whether it is `active` rather than `pending`.
    pub active: bool,
}

/// A job holding resources (`running` or `cancelling`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// The job.
    pub job: RunningJob,
    /// User who owns it.
    pub user: String,
    /// Reservation that started it; `None` for the shared pool.
    pub started_by: Option<i64>,
}

impl Holder {
    /// When the job ends at the latest: `now` when cancelling, otherwise its walltime from its
    /// start (or from `now` before it is recorded) but not before `now`; `None` without walltime.
    #[must_use]
    pub fn ends_by(&self, now: Timestamp) -> Option<Timestamp> {
        if self.job.cancelling {
            return Some(now);
        }
        let walltime = SignedDuration::from_secs(i64::from(self.job.walltime_sec?));
        Some((self.job.started_at.unwrap_or(now) + walltime).max(now))
    }

    /// The job as a blocker of `gpus` and `cpus`, or `None` when it holds none of them.
    fn blocking(
        &self,
        gpus: &BTreeSet<u32>,
        cpus: &BTreeSet<u32>,
        now: Timestamp,
    ) -> Option<Blocker> {
        let overlap = |held: &[u32], ids: &BTreeSet<u32>| {
            let mut both: Vec<u32> = held.iter().copied().filter(|id| ids.contains(id)).collect();
            both.sort_unstable();
            both
        };
        let (gpus, cpus) = (overlap(&self.job.gpus, gpus), overlap(&self.job.cpus, cpus));
        (!gpus.is_empty() || !cpus.is_empty()).then(|| Blocker {
            job: self.job.id.clone(),
            user: self.user.clone(),
            gpus,
            cpus,
            ends_by: self.ends_by(now),
        })
    }
}

/// A job holding IDs of a reservation it does not run in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocker {
    /// Job ID.
    pub job: JobId,
    /// User who owns it.
    pub user: String,
    /// GPU IDs it shares with the reservation, ascending.
    pub gpus: Vec<u32>,
    /// CPU IDs it shares with the reservation, ascending.
    pub cpus: Vec<u32>,
    /// When it ends at the latest (see [`Holder::ends_by`]).
    pub ends_by: Option<Timestamp>,
}

/// When a reservation can become active, ordered from the soonest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadyBy {
    /// Nothing to wait for.
    Now,
    /// At this time at the latest.
    At(Timestamp),
    /// It waits for a job without walltime.
    Unknown,
}

impl ReadyBy {
    /// Waiting for a job that ends by `end`.
    fn of(end: Option<Timestamp>) -> Self {
        end.map_or(Self::Unknown, Self::At)
    }

    /// Waiting for jobs that end by `ends`.
    fn latest(ends: impl IntoIterator<Item = Option<Timestamp>>) -> Self {
        ends.into_iter().map(Self::of).max().unwrap_or(Self::Now)
    }
}

/// What a reservation waits for before it becomes active (design §6.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readiness {
    /// Blocking jobs, in the order of the holders.
    pub blockers: Vec<Blocker>,
    /// Memory the shared pool's jobs must still free, in MB.
    pub mem_shortfall_mb: u32,
    /// When both are expected to clear.
    pub ready_by: ReadyBy,
}

impl Readiness {
    /// Whether the reservation can become active now.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.blockers.is_empty() && self.mem_shortfall_mb == 0
    }
}

/// What `all[index]` waits for by the rules of design §6.2 and §6.4.
///
/// Jobs of its members and jobs it started do not block it. Its memory fits once the shared
/// pool's jobs use no more than `total_mem_mb` less the active reservations and the pending
/// ones up to `index`; they are expected to free memory in the order they end.
///
/// # Panics
///
/// Panics if `index` is out of bounds for `all`.
#[must_use]
pub fn readiness(
    total_mem_mb: u32,
    all: &[Reservation],
    index: usize,
    holders: &[Holder],
    now: Timestamp,
) -> Readiness {
    let target = &all[index];
    let blockers: Vec<Blocker> = holders
        .iter()
        .filter(|holder| {
            !target.members.contains(&holder.user) && holder.started_by != Some(target.id)
        })
        .filter_map(|holder| holder.blocking(&target.gpus, &target.cpus, now))
        .collect();

    let reserved: u64 = all
        .iter()
        .enumerate()
        .filter(|&(position, reservation)| reservation.active || position <= index)
        .map(|(_, reservation)| u64::from(reservation.mem_mb))
        .sum();
    let mut shared: Vec<(ReadyBy, u32)> = holders
        .iter()
        .filter(|holder| holder.started_by.is_none())
        .map(|holder| (ReadyBy::of(holder.ends_by(now)), holder.job.mem_mb))
        .collect();
    let used: u64 = shared.iter().map(|&(_, mem_mb)| u64::from(mem_mb)).sum();
    let shortfall = (used + reserved).saturating_sub(u64::from(total_mem_mb));

    let memory_ready_by = if shortfall == 0 {
        ReadyBy::Now
    } else {
        shared.sort_unstable();
        let mut freed = 0;
        shared
            .into_iter()
            .find_map(|(end, mem_mb)| {
                freed += u64::from(mem_mb);
                (freed >= shortfall).then_some(end)
            })
            .unwrap_or(ReadyBy::Unknown)
    };
    let ready_by = ReadyBy::latest(blockers.iter().map(|blocker| blocker.ends_by));
    Readiness {
        blockers,
        mem_shortfall_mb: u32::try_from(shortfall).unwrap_or(u32::MAX),
        ready_by: ready_by.max(memory_ready_by),
    }
}

/// GPU and CPU IDs chosen for a new reservation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// Consecutive GPU IDs, ascending.
    pub gpus: Vec<u32>,
    /// CPU IDs, ascending.
    pub cpus: Vec<u32>,
}

/// Picks `count` consecutive GPUs of `topo` that no reservation in `all` holds, and their CPUs,
/// by design §6.3.
///
/// Each window of `count` within a run of such GPUs gets `cpus` CPUs (by default the size of its
/// partitions) from [`choose_cpus`]; windows that cannot have them are dropped. The rest are
/// compared by when the jobs of `holders` on their IDs end, nodes spanned, length of the run,
/// being off the run's ends, and first ID. Every job of `holders` on a window's IDs counts, so
/// leave out those of the reservation's members.
/// Returns `None` when no window is left or `count` is 0.
#[must_use]
#[expect(
    clippy::similar_names,
    reason = "the CPU and GPU sets are parallel inputs"
)]
pub fn choose_block(
    topo: &Topology,
    count: u32,
    cpus: Option<u32>,
    all: &[Reservation],
    holders: &[Holder],
    now: Timestamp,
) -> Option<Block> {
    let count = NonZeroUsize::new(count as usize)?;
    let reserved_gpus: BTreeSet<u32> = all.iter().flat_map(|other| &other.gpus).copied().collect();
    let reserved_cpus: BTreeSet<u32> = all.iter().flat_map(|other| &other.cpus).copied().collect();
    let taken = Taken {
        cpus: &reserved_cpus,
        gpus: &reserved_gpus,
    };
    let unreserved = topo
        .nodes
        .iter()
        .flat_map(|node| &node.gpus)
        .chain(&topo.floating_gpus)
        .copied()
        .filter(|gpu| !reserved_gpus.contains(gpu));

    contiguous_runs(unreserved)
        .iter()
        .flat_map(|run| {
            run.windows(count.get())
                .enumerate()
                .map(move |(offset, window)| (run, offset, window))
        })
        .filter_map(|(run, offset, window)| {
            let wanted = cpus.unwrap_or_else(|| default_cpus(topo, window));
            let picked = choose_cpus(topo, window, wanted, taken)?;
            let block = Block {
                gpus: window.to_vec(),
                cpus: picked,
            };
            let ids = |ids: &[u32]| ids.iter().copied().collect::<BTreeSet<u32>>();
            let (gpu_set, cpu_set) = (ids(&block.gpus), ids(&block.cpus));
            let ready_by = ReadyBy::latest(
                holders
                    .iter()
                    .filter_map(|holder| holder.blocking(&gpu_set, &cpu_set, now))
                    .map(|blocker| blocker.ends_by),
            );
            let spanned = topo
                .nodes
                .iter()
                .filter(|node| node.gpus.iter().any(|gpu| window.contains(gpu)))
                .count();
            let inner = offset > 0 && offset + window.len() < run.len();
            Some(((ready_by, spanned, run.len(), inner, window[0]), block))
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, block)| block)
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use jiff::SignedDuration;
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

    /// Three nodes without SMT; node `n` holds CPUs `16n..16n + 16`, node 0 GPUs 0, 1, node 1 none
    /// and node 2 GPUs 2, 3. Node 2 is nearer to node 0 than node 1 is.
    fn gpu_less_middle() -> Topology {
        let rows = [[10, 31, 21], [31, 10, 21], [21, 21, 10]];
        let gpus = [vec![0, 1], vec![], vec![2, 3]];
        Topology {
            nodes: (0u32..)
                .zip(rows)
                .zip(gpus)
                .map(|((id, row), gpus)| NumaNode {
                    id,
                    cores: (16 * id..16 * id + 16).map(|cpu| vec![cpu]).collect(),
                    gpus,
                    distances: (0u32..).zip(row).collect(),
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
    fn a_nearer_node_comes_first_and_a_gpu_less_node_gives_its_lowest_cpus() {
        // ノード 0 の 16 個、近いノード 2 の 16 個、遠い GPU なしのノード 1 の先頭 4 個。
        let cpus: Vec<u32> = (0..20).chain(32..48).collect();
        assert_eq!(
            choose_cpus(&gpu_less_middle(), &[0], 36, none()),
            Some(cpus)
        );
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
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(json, format!("\"{}\"", mode.as_str()));
            assert_eq!(
                serde_json::from_str::<ReservationMode>(&json).unwrap(),
                mode
            );
        }
        assert!("bogus".parse::<ReservationMode>().is_err());
    }

    fn now() -> Timestamp {
        "2026-12-05T00:00:00Z".parse().unwrap()
    }

    fn hours(hours: i64) -> SignedDuration {
        SignedDuration::from_hours(hours)
    }

    fn id(hex: &str) -> JobId {
        hex.parse().unwrap()
    }

    fn reservation(
        id: i64,
        gpus: &[u32],
        cpus: Range<u32>,
        mem_mb: u32,
        members: &[&str],
        active: bool,
    ) -> Reservation {
        Reservation {
            id,
            gpus: gpus.iter().copied().collect(),
            cpus: cpus.collect(),
            mem_mb,
            members: members.iter().map(|&member| member.to_owned()).collect(),
            active,
        }
    }

    /// `user`'s job `job`, started at [`now`] and running for `walltime`.
    fn holder(
        job: &str,
        user: &str,
        cpus: Range<u32>,
        gpus: &[u32],
        mem_mb: u32,
        walltime: Option<SignedDuration>,
        started_by: Option<i64>,
    ) -> Holder {
        Holder {
            job: RunningJob {
                id: id(job),
                cpus: cpus.collect(),
                gpus: gpus.to_vec(),
                mem_mb,
                walltime_sec: walltime.map(|walltime| walltime.as_secs().try_into().unwrap()),
                started_at: Some(now()),
                cancelling: false,
            },
            user: user.to_owned(),
            started_by,
        }
    }

    /// 設計書 付録 A の 1: suzuki のジョブが共有分で GPU 1 と CPU 0-7 を持ち、14 時間後に終わる。
    fn suzuki_on_gpu_1() -> Holder {
        holder(
            "3f2a91c0d4e7",
            "suzuki",
            0..8,
            &[1],
            16_000,
            Some(hours(14)),
            None,
        )
    }

    #[test]
    fn a_foreign_job_blocks_until_its_walltime() {
        // 設計書 付録 A の 3: suzuki のジョブが GPU 1 と CPU 0-7 を持つ。
        let all = [reservation(
            1,
            &[0, 1],
            0..24,
            250_000,
            &["araka", "sato"],
            false,
        )];
        let holders = [holder(
            "3f2a91c0d4e7",
            "suzuki",
            0..8,
            &[1],
            16_000,
            Some(hours(14)),
            None,
        )];
        let r = readiness(1_000_000, &all, 0, &holders, now());
        assert_eq!(
            r.blockers,
            vec![Blocker {
                job: id("3f2a91c0d4e7"),
                user: "suzuki".into(),
                gpus: vec![1],
                cpus: (0..8).collect(),
                ends_by: Some(now() + hours(14))
            }]
        );
        assert_eq!(r.ready_by, ReadyBy::At(now() + hours(14)));
        assert!(!r.is_ready());
    }

    #[rstest]
    #[case::member("sato", None)] // メンバーのジョブ
    #[case::own("tanaka", Some(1))] // 外れたメンバーの、この予約が起動したジョブ
    fn these_jobs_do_not_block(#[case] user: &str, #[case] started_by: Option<i64>) {
        let all = [reservation(
            1,
            &[0, 1],
            0..24,
            250_000,
            &["araka", "sato"],
            false,
        )];
        let holders = [holder(
            "3f2a91c0d4e7",
            user,
            0..8,
            &[1],
            16_000,
            Some(hours(14)),
            started_by,
        )];
        let r = readiness(1_000_000, &all, 0, &holders, now());
        assert_eq!(
            r,
            Readiness {
                blockers: vec![],
                mem_shortfall_mb: 0,
                ready_by: ReadyBy::Now
            }
        );
        assert!(r.is_ready());
    }

    /// A job of another user that holds CPUs of the reservation and none of its GPUs blocks it.
    #[test]
    fn a_job_on_its_cpus_alone_blocks() {
        let all = [reservation(1, &[0, 1], 0..24, 250_000, &["araka"], false)];
        let holders = [holder(
            "aaaaaaaaaaaa",
            "kato",
            16..20,
            &[],
            1_000,
            Some(hours(1)),
            None,
        )];
        let r = readiness(1_000_000, &all, 0, &holders, now());
        assert_eq!(
            r.blockers,
            vec![Blocker {
                job: id("aaaaaaaaaaaa"),
                user: "kato".into(),
                gpus: vec![],
                cpus: (16..20).collect(),
                ends_by: Some(now() + hours(1))
            }]
        );
        assert_eq!(r.ready_by, ReadyBy::At(now() + hours(1)));
        assert!(!r.is_ready());
    }

    /// A blocker names only the IDs it shares with the reservation, not all it holds.
    #[test]
    fn a_blocker_lists_only_the_ids_it_shares() {
        let all = [reservation(1, &[0, 1], 0..24, 250_000, &["araka"], false)];
        let holders = [holder(
            "bbbbbbbbbbbb",
            "kato",
            20..30,
            &[1, 2],
            1_000,
            Some(hours(2)),
            None,
        )];
        let r = readiness(1_000_000, &all, 0, &holders, now());
        assert_eq!(
            r.blockers,
            vec![Blocker {
                job: id("bbbbbbbbbbbb"),
                user: "kato".into(),
                gpus: vec![1],
                cpus: (20..24).collect(),
                ends_by: Some(now() + hours(2))
            }]
        );
    }

    #[test]
    fn a_job_another_reservation_started_blocks() {
        // 予約 1 が GPU 1-3 から 2-3 に縮み、GPU 1 にそのジョブが残っている。後から GPU 0,1 を取った予約 2 を塞ぐ。
        let all = [
            reservation(1, &[2, 3], 24..48, 250_000, &["tanaka"], true),
            reservation(2, &[0, 1], 0..24, 250_000, &["araka"], false),
        ];
        let holders = [holder(
            "aaaaaaaaaaaa",
            "tanaka",
            8..16,
            &[1],
            16_000,
            Some(hours(3)),
            Some(1),
        )];
        let r = readiness(1_000_000, &all, 1, &holders, now());
        assert_eq!(
            r.blockers,
            vec![Blocker {
                job: id("aaaaaaaaaaaa"),
                user: "tanaka".into(),
                gpus: vec![1],
                cpus: (8..16).collect(),
                ends_by: Some(now() + hours(3))
            }]
        );
        assert_eq!(r.ready_by, ReadyBy::At(now() + hours(3)));
    }

    #[test]
    fn a_job_without_walltime_makes_the_time_unknown() {
        let all = [reservation(
            1,
            &[0, 1],
            0..24,
            250_000,
            &["araka", "sato"],
            false,
        )];
        let holders = [
            suzuki_on_gpu_1(),
            holder("bbbbbbbbbbbb", "kato", 8..12, &[0], 8_000, None, None),
        ];
        let r = readiness(1_000_000, &all, 0, &holders, now());
        assert_eq!(
            r.blockers
                .iter()
                .map(|blocker| blocker.ends_by)
                .collect::<Vec<_>>(),
            [Some(now() + hours(14)), None]
        );
        assert_eq!(r.ready_by, ReadyBy::Unknown);
        assert!(!r.is_ready());
    }

    #[test]
    fn a_cancelling_job_is_expected_to_end_now() {
        let all = [reservation(
            1,
            &[0, 1],
            0..24,
            250_000,
            &["araka", "sato"],
            false,
        )];
        let mut suzuki = suzuki_on_gpu_1();
        suzuki.job.cancelling = true;
        let r = readiness(1_000_000, &all, 0, &[suzuki], now());
        assert_eq!(r.blockers[0].ends_by, Some(now()));
        assert_eq!(r.ready_by, ReadyBy::At(now()));
        assert!(!r.is_ready());
    }

    #[test]
    fn a_job_ends_at_its_walltime_but_not_before_now() {
        let ends_by = |started_at: Option<Timestamp>| {
            let mut suzuki = suzuki_on_gpu_1();
            suzuki.job.started_at = started_at;
            suzuki.ends_by(now())
        };
        assert_eq!(ends_by(Some(now() - hours(2))), Some(now() + hours(12)));
        assert_eq!(ends_by(None), Some(now() + hours(14)));
        assert_eq!(ends_by(Some(now() - hours(15))), Some(now()));
    }

    #[test]
    fn memory_waits_for_shared_jobs_in_creation_order() {
        // total 1000。共有分のジョブが 600 を使用(walltime あり)。予約 A(400、先)と B(300、後)はともに pending。
        // A: 600 <= 1000 - 400 → 不足 0。B: 600 <= 1000 - 400 - 300 が偽 → 不足 300、ready_by はそのジョブの終了時刻。
        let all = [
            reservation(1, &[0], 0..8, 400, &["araka"], false),
            reservation(2, &[1], 8..16, 300, &["sato"], false),
        ];
        let holders = [holder(
            "cccccccccccc",
            "suzuki",
            24..32,
            &[3],
            600,
            Some(hours(2)),
            None,
        )];
        let first = readiness(1000, &all, 0, &holders, now());
        assert_eq!((first.mem_shortfall_mb, first.ready_by), (0, ReadyBy::Now));
        assert!(first.is_ready());
        let second = readiness(1000, &all, 1, &holders, now());
        assert_eq!(
            (second.mem_shortfall_mb, second.ready_by),
            (300, ReadyBy::At(now() + hours(2)))
        );
        assert_eq!(second.blockers, vec![]);
        assert!(!second.is_ready());
    }

    /// 後から作られた有効な予約 C も差し引く。共有分のジョブは 300(1 時間)、400(3 時間)、
    /// 100(walltime なし)の計 800。C が起動した 150 は数えない。
    #[rstest]
    #[case::enough_at_three_hours(200, 400, ReadyBy::At(now() + hours(3)))] // 1 時間で 300、3 時間で 700 空く
    #[case::short_until_the_endless_job(550, 750, ReadyBy::Unknown)] // walltime のある 2 つでは 700 しか空かない
    fn memory_frees_as_shared_jobs_end_earliest_first(
        #[case] active_mem_mb: u32,
        #[case] shortfall: u32,
        #[case] ready_by: ReadyBy,
    ) {
        let all = [
            reservation(1, &[0], 0..8, 400, &["araka"], false),
            reservation(2, &[3], 24..32, active_mem_mb, &["tanaka"], true),
        ];
        let holders = [
            holder(
                "dddddddddddd",
                "suzuki",
                8..10,
                &[],
                400,
                Some(hours(3)),
                None,
            ),
            holder("eeeeeeeeeeee", "kato", 10..12, &[], 100, None, None),
            holder(
                "ffffffffffff",
                "suzuki",
                12..14,
                &[],
                300,
                Some(hours(1)),
                None,
            ),
            holder("abababababab", "tanaka", 24..26, &[3], 150, None, Some(2)),
        ];
        let r = readiness(1000, &all, 0, &holders, now());
        assert_eq!((r.mem_shortfall_mb, r.ready_by), (shortfall, ready_by));
        assert_eq!(r.blockers, vec![]);
    }

    #[test]
    fn ready_by_orders_now_then_time_then_unknown() {
        assert!(ReadyBy::Now < ReadyBy::At(now()));
        assert!(ReadyBy::At(now()) < ReadyBy::At(now() + hours(1)));
        assert!(ReadyBy::At(now() + hours(1)) < ReadyBy::Unknown);
    }

    #[test]
    fn the_block_at_the_end_of_the_free_run_wins() {
        // 設計書 付録 A の 2: two_nodes()、suzuki のジョブが GPU 1 を持つ。--gpus 2 → GPU 6,7 と CPU 72-95。
        let block = choose_block(&two_nodes(), 2, None, &[], &[suzuki_on_gpu_1()], now()).unwrap();
        assert_eq!((block.gpus, block.cpus), (vec![6, 7], (72..96).collect()));
    }

    #[test]
    fn a_busy_block_is_chosen_only_when_nothing_is_free() {
        // GPU i のジョブは CPU 8i..8i+8 を持つ。GPU 0 は walltime なし、GPU 1-3 は 5、2、3 時間後に終わる。
        let walltimes = [None, Some(hours(5)), Some(hours(2)), Some(hours(3))];
        let holders: Vec<Holder> = (0u32..)
            .zip(walltimes)
            .map(|(gpu, walltime)| {
                let job = format!("{gpu:012x}");
                holder(
                    &job,
                    "suzuki",
                    8 * gpu..8 * gpu + 8,
                    &[gpu],
                    1_000,
                    walltime,
                    None,
                )
            })
            .collect();
        let block = choose_block(&lab(), 1, None, &[], &holders, now()).unwrap();
        assert_eq!(
            block,
            Block {
                gpus: vec![2],
                cpus: (16..24).collect()
            }
        );

        let without_gpu_1 = [&holders[..1], &holders[2..]].concat();
        let block = choose_block(&lab(), 1, None, &[], &without_gpu_1, now()).unwrap();
        assert_eq!(
            block,
            Block {
                gpus: vec![1],
                cpus: (8..16).collect()
            }
        );
    }

    /// Among blocks free alike, one on a single node beats one across nodes, even in a longer
    /// run of unreserved GPUs.
    #[test]
    fn a_block_on_one_node_beats_a_shorter_run_across_nodes() {
        // Node 0 holds CPUs 0-7 and GPUs 0-3, node 1 CPUs 8-19 and GPUs 4-9: two CPUs per GPU.
        let node = |id, cpus: Range<u32>, gpus: Range<u32>| NumaNode {
            id,
            cores: cpus.map(|cpu| vec![cpu]).collect(),
            gpus: gpus.collect(),
            distances: Vec::new(),
        };
        let topo = Topology {
            nodes: vec![node(0, 0..8, 0..4), node(1, 8..20, 4..10)],
            floating_gpus: Vec::new(),
        };
        // The runs left are 3-4, across the nodes, and 6-9 on node 1.
        let all = [
            reservation(1, &[0, 1, 2], 0..6, 1_000, &["araka"], true),
            reservation(2, &[5], 10..12, 1_000, &["sato"], true),
        ];
        assert_eq!(
            choose_block(&topo, 2, None, &all, &[], now()),
            Some(Block {
                gpus: vec![6, 7],
                cpus: (12..16).collect()
            })
        );
    }

    /// Among blocks free alike on one node each, one in the shortest run of unreserved GPUs wins
    /// (best fit), even over a lower ID at the end of a run.
    #[test]
    fn the_shortest_run_wins() {
        // GPUs 4-5 reserved leave the runs 0-3 and 6-7.
        let all = [reservation(1, &[4, 5], 48..72, 500_000, &["araka"], true)];
        assert_eq!(
            choose_block(&two_nodes(), 2, None, &all, &[], now()),
            Some(Block {
                gpus: vec![6, 7],
                cpus: (72..96).collect()
            })
        );
    }

    #[test]
    fn reserved_gpus_are_not_candidates() {
        // GPU 4-7 が予約済み。予約がなければ付録 A の 2 と同じく 6,7 が選ばれる。
        let all = [reservation(
            1,
            &[4, 5, 6, 7],
            48..96,
            500_000,
            &["araka"],
            true,
        )];
        let holders = [suzuki_on_gpu_1()];
        let choose = |count| choose_block(&two_nodes(), count, None, &all, &holders, now());
        assert_eq!(
            choose(2),
            Some(Block {
                gpus: vec![2, 3],
                cpus: (24..48).collect()
            })
        );
        assert_eq!(
            choose(4),
            Some(Block {
                gpus: vec![0, 1, 2, 3],
                cpus: (0..48).collect()
            })
        );
        assert_eq!(choose(5), None);
        assert_eq!(choose(0), None);
    }

    #[test]
    fn windows_without_enough_cpus_are_dropped() {
        // CPU 10 個を GPU 4 枚で分けると区画は 2、3、2、3 個。予約に入っていない CPU は 8 と 9 だけなので、
        // 3 個要る GPU 1 の窓は捨てられ、ほかの窓は残る。
        let topo = Topology::flat(10, &[0, 1, 2, 3]);
        let all = [reservation(1, &[3], 0..8, 1_000, &["araka"], true)];
        assert_eq!(
            choose_block(&topo, 1, None, &all, &[], now()),
            Some(Block {
                gpus: vec![0],
                cpus: vec![8, 9]
            })
        );
        assert_eq!(choose_block(&topo, 1, Some(3), &all, &[], now()), None);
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
            topo in prop_oneof![Just(two_nodes()), Just(smt()), Just(lab()), Just(gpu_less_middle())],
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
