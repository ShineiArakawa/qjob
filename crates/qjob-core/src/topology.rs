//! NUMA topology: nodes, their physical cores and attached GPUs.

use std::collections::BTreeSet;

/// Distance the kernel reports from a node to itself.
const LOCAL_DISTANCE: u32 = 10;
/// Distance assumed between two nodes when none is recorded.
const REMOTE_DISTANCE: u32 = 20;

/// One NUMA node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumaNode {
    /// Node ID.
    pub id: u32,
    /// Logical CPUs grouped by physical core, ascending within each core and across cores.
    pub cores: Vec<Vec<u32>>,
    /// GPUs attached to this node, ascending.
    pub gpus: Vec<u32>,
    /// `(other node ID, distance)` pairs.
    pub distances: Vec<(u32, u32)>,
}

impl NumaNode {
    /// Logical CPU IDs of the node.
    pub(crate) fn cpus(&self) -> impl Iterator<Item = u32> + '_ {
        self.cores.iter().flatten().copied()
    }
}

/// NUMA nodes of the host and the GPUs whose node is unknown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topology {
    /// Nodes in ascending ID order.
    pub nodes: Vec<NumaNode>,
    /// GPUs whose node is unknown, ascending.
    pub floating_gpus: Vec<u32>,
}

impl Topology {
    /// One node without SMT holding CPUs `0..total_cpus` and `gpu_ids`.
    #[must_use]
    pub fn flat(total_cpus: u32, gpu_ids: &[u32]) -> Self {
        let gpus: BTreeSet<u32> = gpu_ids.iter().copied().collect();
        Self {
            nodes: vec![NumaNode {
                id: 0,
                cores: (0..total_cpus).map(|cpu| vec![cpu]).collect(),
                gpus: gpus.into_iter().collect(),
                distances: Vec::new(),
            }],
            floating_gpus: Vec::new(),
        }
    }

    /// Restricts the topology to CPUs `0..total_cpus` and `gpu_ids`.
    ///
    /// Undetected CPUs join the first node as single-thread cores. Undetected GPUs float,
    /// unless there is only one node, which then takes them. Without any node this is [`Self::flat`].
    #[must_use]
    pub fn managed(&self, total_cpus: u32, gpu_ids: &[u32]) -> Self {
        if self.nodes.is_empty() {
            return Self::flat(total_cpus, gpu_ids);
        }
        let wanted: BTreeSet<u32> = gpu_ids.iter().copied().collect();
        let Self { mut nodes, .. } = self.restricted(&(0..total_cpus).collect(), &wanted);

        let attached: BTreeSet<u32> = nodes
            .iter()
            .flat_map(|node| node.gpus.iter().copied())
            .collect();
        let mut floating: Vec<u32> = wanted.difference(&attached).copied().collect();
        if let [only] = nodes.as_mut_slice() {
            only.gpus.append(&mut floating);
            only.gpus.sort_unstable();
        }

        let missing = self.missing_cpus(total_cpus);
        if let Some(first) = nodes.first_mut() {
            first.cores.extend(missing.into_iter().map(|cpu| vec![cpu]));
            first.cores.sort_by_key(|core| core.first().copied());
        }
        Self {
            nodes,
            floating_gpus: floating,
        }
    }

    /// Restricts the topology to `cpus` and `gpus`.
    ///
    /// Every node stays; a core left without CPUs is dropped.
    #[must_use]
    pub fn restricted(&self, cpus: &BTreeSet<u32>, gpus: &BTreeSet<u32>) -> Self {
        let listed = |ids: &[u32], wanted: &BTreeSet<u32>| -> Vec<u32> {
            ids.iter()
                .copied()
                .filter(|id| wanted.contains(id))
                .collect()
        };
        Self {
            nodes: self
                .nodes
                .iter()
                .map(|node| NumaNode {
                    id: node.id,
                    cores: node
                        .cores
                        .iter()
                        .map(|core| listed(core, cpus))
                        .filter(|core| !core.is_empty())
                        .collect(),
                    gpus: listed(&node.gpus, gpus),
                    distances: node.distances.clone(),
                })
                .collect(),
            floating_gpus: listed(&self.floating_gpus, gpus),
        }
    }

    /// CPU IDs in `0..total_cpus` that no node holds.
    #[must_use]
    pub fn missing_cpus(&self, total_cpus: u32) -> Vec<u32> {
        let known: BTreeSet<u32> = self.nodes.iter().flat_map(NumaNode::cpus).collect();
        (0..total_cpus).filter(|cpu| !known.contains(cpu)).collect()
    }

    /// ID of the node `gpu` is attached to, or `None` when it floats or is unknown.
    #[must_use]
    pub fn node_of_gpu(&self, gpu: u32) -> Option<u32> {
        self.nodes
            .iter()
            .find(|node| node.gpus.contains(&gpu))
            .map(|node| node.id)
    }

    /// Distance from node `a` to node `b`; 10 within a node and 20 across nodes when unrecorded.
    #[must_use]
    pub fn distance(&self, a: u32, b: u32) -> u32 {
        self.nodes
            .iter()
            .find(|node| node.id == a)
            .and_then(|node| node.distances.iter().find(|&&(to, _)| to == b))
            .map_or(
                if a == b {
                    LOCAL_DISTANCE
                } else {
                    REMOTE_DISTANCE
                },
                |&(_, distance)| distance,
            )
    }
}

/// Topologies shared by the topology and placement tests.
#[cfg(test)]
pub(crate) mod fixtures {
    use super::{NumaNode, Topology};

    /// Two sockets without SMT: CPUs 0–47 and GPUs 0–3 on node 0, CPUs 48–95 and GPUs 4–7 on node 1.
    pub(crate) fn two_socket() -> Topology {
        let node = |id: u32, cpus: std::ops::RangeInclusive<u32>, gpus| NumaNode {
            id,
            cores: cpus.map(|cpu| vec![cpu]).collect(),
            gpus,
            distances: vec![
                (0, if id == 0 { 10 } else { 21 }),
                (1, if id == 1 { 10 } else { 21 }),
            ],
        };
        Topology {
            nodes: vec![
                node(0, 0..=47, vec![0, 1, 2, 3]),
                node(1, 48..=95, vec![4, 5, 6, 7]),
            ],
            floating_gpus: Vec::new(),
        }
    }

    /// [`two_socket`] with GPUs 0–3 on node 1 and GPUs 4–7 on node 0.
    pub(crate) fn two_socket_swapped() -> Topology {
        let mut topo = two_socket();
        topo.nodes[0].gpus = vec![4, 5, 6, 7];
        topo.nodes[1].gpus = vec![0, 1, 2, 3];
        topo
    }

    /// Three nodes without SMT; node `i` holds CPUs `16i..16i+16` and GPUs `2i`, `2i + 1`.
    ///
    /// Nodes 1 and 2 are both 21 from node 0 but 31 from each other.
    pub(crate) fn three_node() -> Topology {
        let rows = [[10, 21, 21], [21, 10, 31], [21, 31, 10]];
        Topology {
            nodes: (0u32..)
                .zip(rows)
                .map(|(id, row)| NumaNode {
                    id,
                    cores: (16 * id..16 * (id + 1)).map(|cpu| vec![cpu]).collect(),
                    gpus: vec![2 * id, 2 * id + 1],
                    distances: (0u32..).zip(row).collect(),
                })
                .collect(),
            floating_gpus: Vec::new(),
        }
    }

    /// One node of 4 cores × 2 threads (core `i` holds CPUs `i` and `i + 4`), no GPUs.
    pub(crate) fn smt_single() -> Topology {
        Topology {
            nodes: vec![NumaNode {
                id: 0,
                cores: (0..4).map(|core| vec![core, core + 4]).collect(),
                gpus: Vec::new(),
                distances: vec![(0, 10)],
            }],
            floating_gpus: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::two_socket;
    use super::*;

    fn cpus_of(node: &NumaNode) -> Vec<u32> {
        node.cores.iter().flatten().copied().collect()
    }

    #[test]
    fn flat_has_one_single_thread_core_per_cpu() {
        let topo = Topology::flat(4, &[0, 1]);
        assert_eq!(topo.nodes.len(), 1);
        assert_eq!(
            topo.nodes[0].cores,
            vec![vec![0], vec![1], vec![2], vec![3]]
        );
        assert_eq!(topo.nodes[0].gpus, vec![0, 1]);
        assert_eq!(topo.floating_gpus, Vec::<u32>::new());
    }

    #[test]
    fn managed_keeps_only_configured_cpus_and_gpus() {
        let topo = two_socket().managed(60, &[0, 1, 4]);
        assert_eq!(cpus_of(&topo.nodes[0]), (0..=47).collect::<Vec<_>>());
        assert_eq!(cpus_of(&topo.nodes[1]), (48..=59).collect::<Vec<_>>());
        assert_eq!(topo.nodes[0].gpus, vec![0, 1]);
        assert_eq!(topo.nodes[1].gpus, vec![4]);
        assert_eq!(topo.floating_gpus, Vec::<u32>::new());
    }

    #[test]
    fn managed_puts_undetected_cpus_on_first_node() {
        let topo = Topology::flat(4, &[]).managed(6, &[]);
        assert_eq!(cpus_of(&topo.nodes[0]), vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn managed_keeps_cores_ascending_after_adding_undetected_cpus() {
        let mut detected = two_socket();
        detected.nodes[0].cores.retain(|core| core != &[5]);
        let topo = detected.managed(96, &[]);
        assert_eq!(cpus_of(&topo.nodes[0]), (0..=47).collect::<Vec<_>>());
    }

    #[test]
    fn managed_floats_undetected_gpus_on_multi_node_hosts() {
        let topo = two_socket().managed(96, &[3, 8]);
        assert_eq!(topo.nodes[0].gpus, vec![3]);
        assert_eq!(topo.nodes[1].gpus, Vec::<u32>::new());
        assert_eq!(topo.floating_gpus, vec![8]);
    }

    #[test]
    fn managed_attaches_floating_gpus_to_the_only_node() {
        let detected = Topology {
            floating_gpus: vec![2],
            ..Topology::flat(4, &[0])
        };
        let topo = detected.managed(4, &[0, 1, 2]);
        assert_eq!(topo.nodes[0].gpus, vec![0, 1, 2]);
        assert_eq!(topo.floating_gpus, Vec::<u32>::new());
    }

    #[test]
    fn managed_without_nodes_is_flat() {
        let empty = Topology {
            nodes: Vec::new(),
            floating_gpus: vec![0],
        };
        assert_eq!(empty.managed(2, &[0, 1]), Topology::flat(2, &[0, 1]));
    }

    #[test]
    fn restricted_keeps_only_listed_ids() {
        // 2 ノード × 2 コア × 2 スレッド。コア i は CPU i と i + 4 を持つ。GPU 4, 5 はノード不明。
        let node = |id: u32, cores: [[u32; 2]; 2], gpus: Vec<u32>| NumaNode {
            id,
            cores: cores.map(Vec::from).to_vec(),
            gpus,
            distances: vec![
                (0, if id == 0 { 10 } else { 21 }),
                (1, if id == 1 { 10 } else { 21 }),
            ],
        };
        let detected = Topology {
            nodes: vec![
                node(0, [[0, 4], [1, 5]], vec![0, 1]),
                node(1, [[2, 6], [3, 7]], vec![2, 3]),
            ],
            floating_gpus: vec![4, 5],
        };

        let topo = detected.restricted(&[0, 4, 5, 6].into(), &[1, 5].into());

        assert_eq!(
            topo,
            Topology {
                nodes: vec![
                    NumaNode {
                        cores: vec![vec![0, 4], vec![5]],
                        gpus: vec![1],
                        ..detected.nodes[0].clone()
                    },
                    NumaNode {
                        cores: vec![vec![6]],
                        gpus: vec![],
                        ..detected.nodes[1].clone()
                    },
                ],
                floating_gpus: vec![5],
            }
        );
    }

    #[test]
    fn missing_cpus_lists_undetected_ids() {
        assert_eq!(Topology::flat(4, &[]).missing_cpus(6), vec![4, 5]);
        assert_eq!(two_socket().missing_cpus(96), Vec::<u32>::new());
    }

    #[test]
    fn node_of_gpu_ignores_floating_gpus() {
        let mut topo = two_socket();
        topo.floating_gpus.push(8);
        assert_eq!(topo.node_of_gpu(2), Some(0));
        assert_eq!(topo.node_of_gpu(5), Some(1));
        assert_eq!(topo.node_of_gpu(8), None);
    }

    #[test]
    fn distance_uses_recorded_values_then_defaults() {
        let topo = two_socket();
        assert_eq!(topo.distance(0, 1), 21);
        assert_eq!(topo.distance(1, 1), 10);
        assert_eq!(topo.distance(0, 7), 20);
        assert_eq!(topo.distance(7, 7), 10);
    }
}
