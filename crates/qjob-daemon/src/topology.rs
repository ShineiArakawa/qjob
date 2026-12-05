//! Detection of the host's NUMA layout from sysfs and procfs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use qjob_core::topology::{NumaNode, Topology};
use qjob_supervisor::cgroup::format_cpu_list;
use tracing::warn;

/// Most CPU IDs [`parse_cpu_list`] will expand.
const MAX_CPUS: usize = 65536;

/// Warns when the first `total_cpus` CPU IDs include some that `topology` does not show.
pub fn warn_unknown_cpus(topology: &Topology, total_cpus: u32) {
    let missing = topology.missing_cpus(total_cpus);
    if !missing.is_empty() {
        warn!(
            "the managed CPUs {} are on no NUMA node the host shows; they count as on the first \
             node",
            format_cpu_list(&missing)
        );
    }
}

/// Reads the topology below `root` (normally `/`). Whatever cannot be read counts as unknown.
///
/// Memory-only (CPU-less) nodes are kept, so a host with one CPU node plus a memory-only node
/// counts as multi-node for the "unknown GPU node" rule.
#[must_use]
pub fn detect(root: &Path) -> Topology {
    let system = root.join("sys/devices/system");
    let cpu_dir = system.join("cpu");

    let mut cpus_by_node: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for id in numbered_entries(&system.join("node"), "node") {
        let list = read_trimmed(&system.join(format!("node/node{id}/cpulist")));
        let cpus = parse_cpu_list(&list.unwrap_or_default())
            .into_iter()
            .filter(|&cpu| seen.insert(cpu))
            .collect();
        cpus_by_node.insert(id, cpus);
    }
    let online = read_trimmed(&cpu_dir.join("online"))
        .map(|text| parse_cpu_list(&text).into_iter().collect::<BTreeSet<u32>>())
        .filter(|set| !set.is_empty());
    if let Some(online) = &online {
        for cpus in cpus_by_node.values_mut() {
            cpus.retain(|cpu| online.contains(cpu));
        }
    }
    let leftovers: BTreeSet<u32> = numbered_entries(&cpu_dir, "cpu")
        .into_iter()
        .filter(|cpu| !seen.contains(cpu))
        .filter(|cpu| match &online {
            Some(online) => online.contains(cpu),
            None => cpu_dir.join(format!("cpu{cpu}/topology")).is_dir(),
        })
        .collect();
    if cpus_by_node.is_empty() && !leftovers.is_empty() {
        cpus_by_node.insert(0, BTreeSet::new());
    }
    if let Some(lowest) = cpus_by_node.values_mut().next() {
        lowest.extend(leftovers);
    }

    let node_ids: Vec<u32> = cpus_by_node.keys().copied().collect();
    let mut nodes: Vec<NumaNode> = cpus_by_node
        .into_iter()
        .map(|(id, cpus)| NumaNode {
            id,
            cores: group_cores(&cpu_dir, &cpus),
            gpus: Vec::new(),
            distances: read_distances(&system, id, &node_ids),
        })
        .collect();

    let mut floating_gpus = Vec::new();
    for (gpu, address) in (0u32..).zip(gpu_addresses(root)) {
        let numa_node =
            read_trimmed(&root.join(format!("sys/bus/pci/devices/{address}/numa_node")))
                .and_then(|text| text.parse::<u32>().ok());
        let target = match (nodes.as_mut_slice(), numa_node) {
            ([only], _) => Some(only),
            (all, Some(id)) => all.iter_mut().find(|node| node.id == id),
            _ => None,
        };
        match target {
            Some(node) => node.gpus.push(gpu),
            None => floating_gpus.push(gpu),
        }
    }
    Topology {
        nodes,
        floating_gpus,
    }
}

/// Numbers `N` of the entries named `<prefix><N>` in `dir`, ascending; empty if unreadable.
fn numbered_entries(dir: &Path, prefix: &str) -> BTreeSet<u32> {
    let Ok(entries) = fs::read_dir(dir) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let digits = name.to_str()?.strip_prefix(prefix)?;
            if digits.bytes().all(|b| b.is_ascii_digit()) {
                digits.parse().ok()
            } else {
                None
            }
        })
        .collect()
}

/// Content of a small text file without surrounding whitespace, or `None` if unreadable.
fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

/// Groups `cpus` into physical cores using the sibling lists in `<cpu_dir>/cpu<N>/topology`.
fn group_cores(cpu_dir: &Path, cpus: &BTreeSet<u32>) -> Vec<Vec<u32>> {
    let mut assigned = BTreeSet::new();
    let mut cores = Vec::new();
    for &cpu in cpus {
        if assigned.contains(&cpu) {
            continue;
        }
        let topology = cpu_dir.join(format!("cpu{cpu}/topology"));
        let siblings = ["core_cpus_list", "thread_siblings_list"]
            .iter()
            .find_map(|file| read_trimmed(&topology.join(file)))
            .map_or_else(Vec::new, |text| parse_cpu_list(&text));
        let mut core: Vec<u32> = siblings
            .into_iter()
            .filter(|sibling| cpus.contains(sibling) && !assigned.contains(sibling))
            .collect();
        if !core.contains(&cpu) {
            core.push(cpu);
            core.sort_unstable();
        }
        assigned.extend(core.iter().copied());
        cores.push(core);
    }
    cores
}

/// Distances of node `id` to every node in `node_ids`; empty unless the file matches the nodes.
fn read_distances(system: &Path, id: u32, node_ids: &[u32]) -> Vec<(u32, u32)> {
    let text = read_trimmed(&system.join(format!("node/node{id}/distance"))).unwrap_or_default();
    let values: Option<Vec<u32>> = text.split_whitespace().map(|v| v.parse().ok()).collect();
    match values {
        Some(values) if values.len() == node_ids.len() => {
            node_ids.iter().copied().zip(values).collect()
        }
        _ => Vec::new(),
    }
}

/// PCI addresses of the NVIDIA GPUs in ascending order; the rank is the GPU ID.
fn gpu_addresses(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root.join("proc/driver/nvidia/gpus")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    names
}

/// Parses a kernel CPU list: `"0-3,8,10-11"` gives `[0, 1, 2, 3, 8, 10, 11]`.
#[must_use]
pub fn parse_cpu_list(s: &str) -> Vec<u32> {
    let mut cpus = BTreeSet::new();
    for piece in s.split(',') {
        let piece = piece.trim();
        let (first, last) = match piece.split_once('-') {
            Some((a, b)) => (a.trim().parse::<u32>(), b.trim().parse::<u32>()),
            None => (piece.parse::<u32>(), piece.parse::<u32>()),
        };
        let (Ok(first), Ok(last)) = (first, last) else {
            continue;
        };
        for cpu in first..=last {
            if cpus.len() >= MAX_CPUS {
                return cpus.into_iter().collect();
            }
            cpus.insert(cpu);
        }
    }
    cpus.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    /// A fake sysfs / procfs tree in a temporary directory.
    struct FakeHost {
        dir: tempfile::TempDir,
    }

    impl FakeHost {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn write(&self, rel: &str, content: &str) {
            let path: PathBuf = self.root().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }

        fn node(&self, id: u32, cpulist: &str, distance: &str) {
            let base = format!("sys/devices/system/node/node{id}");
            self.write(&format!("{base}/cpulist"), &format!("{cpulist}\n"));
            self.write(&format!("{base}/distance"), &format!("{distance}\n"));
        }

        fn cpus(&self, range: std::ops::Range<u32>) {
            for cpu in range {
                fs::create_dir_all(
                    self.root()
                        .join(format!("sys/devices/system/cpu/cpu{cpu}/topology")),
                )
                .unwrap();
            }
        }

        fn siblings(&self, cpu: u32, file: &str, list: &str) {
            self.write(
                &format!("sys/devices/system/cpu/cpu{cpu}/topology/{file}"),
                &format!("{list}\n"),
            );
        }

        fn gpu(&self, addr: &str, numa_node: &str) {
            fs::create_dir_all(self.root().join("proc/driver/nvidia/gpus").join(addr)).unwrap();
            self.write(
                &format!("sys/bus/pci/devices/{addr}/numa_node"),
                &format!("{numa_node}\n"),
            );
        }

        fn this_host() -> Self {
            let host = Self::new();
            host.node(0, "0-19", "10");
            host.cpus(0..20);
            host.gpu("0000:02:00.0", "-1");
            host.gpu("0000:81:00.0", "-1");
            host
        }

        fn two_sockets() -> Self {
            let host = Self::new();
            host.node(0, "0-47", "10 21");
            host.node(1, "48-95", "21 10");
            host.cpus(0..96);
            // Higher addresses on node 0, the 4 lowest on node 1.
            for (i, bus) in [0x10, 0x20, 0x30, 0x40, 0x90, 0xa0, 0xb0, 0xc0]
                .into_iter()
                .enumerate()
            {
                host.gpu(
                    &format!("0000:{bus:02x}:00.0"),
                    if i < 4 { "1" } else { "0" },
                );
            }
            host
        }

        fn smt() -> Self {
            let host = Self::new();
            host.node(0, "0-7", "10");
            host.cpus(0..8);
            host
        }
    }

    fn smt_with(file: &str) -> Topology {
        let host = FakeHost::smt();
        for cpu in 0..8 {
            host.siblings(cpu, file, &format!("{},{}", cpu % 4, cpu % 4 + 4));
        }
        detect(host.root())
    }

    #[test]
    fn this_host() {
        let topo = detect(FakeHost::this_host().root());
        assert_eq!(topo.nodes.len(), 1);
        assert_eq!(topo.nodes[0].cores.len(), 20);
        assert_eq!(topo.nodes[0].gpus, vec![0, 1]);
        assert_eq!(topo.floating_gpus, Vec::<u32>::new());
    }

    #[test]
    fn two_sockets() {
        let topo = detect(FakeHost::two_sockets().root());
        assert_eq!(topo.nodes[1].gpus, vec![0, 1, 2, 3]);
        assert_eq!(topo.nodes[0].gpus, vec![4, 5, 6, 7]);
        assert_eq!(topo.distance(0, 1), 21);
        assert_eq!(topo.distance(1, 1), 10);
    }

    #[test]
    fn smt() {
        let expected: Vec<Vec<u32>> = (0..4).map(|i| vec![i, i + 4]).collect();
        assert_eq!(smt_with("core_cpus_list").nodes[0].cores, expected);
        assert_eq!(smt_with("thread_siblings_list").nodes[0].cores, expected);
    }

    #[test]
    fn core_cpus_list_wins_over_thread_siblings_list() {
        let host = FakeHost::smt();
        host.siblings(0, "core_cpus_list", "0,4");
        host.siblings(0, "thread_siblings_list", "0,1");
        let topo = detect(host.root());
        assert_eq!(topo.nodes[0].cores[0], vec![0, 4]);
    }

    #[test]
    fn siblings_outside_the_node_are_ignored() {
        let host = FakeHost::new();
        host.node(0, "0-1", "10 21");
        host.node(1, "2-3", "21 10");
        host.cpus(0..4);
        host.siblings(0, "core_cpus_list", "0,2");
        host.siblings(2, "core_cpus_list", "0,2");
        let topo = detect(host.root());
        assert_eq!(topo.nodes[0].cores, vec![vec![0], vec![1]]);
        assert_eq!(topo.nodes[1].cores, vec![vec![2], vec![3]]);
    }

    #[test]
    fn every_cpu_appears_exactly_once() {
        for host in [FakeHost::smt(), FakeHost::two_sockets()] {
            let topo = detect(host.root());
            let all: Vec<u32> = topo
                .nodes
                .iter()
                .flat_map(|node| node.cores.iter().flatten().copied())
                .collect();
            let unique: BTreeSet<u32> = all.iter().copied().collect();
            assert_eq!(all.len(), unique.len());
        }
        let topo = smt_with("core_cpus_list");
        let all: Vec<u32> = topo.nodes[0].cores.iter().flatten().copied().collect();
        assert_eq!(all.len(), 8);
        assert_eq!(
            all.iter().copied().collect::<BTreeSet<_>>(),
            (0..8).collect()
        );
    }

    #[test]
    fn cpu_without_directory_is_a_single_cpu_core() {
        let host = FakeHost::new();
        host.node(0, "0-2", "10");
        host.cpus(0..2);
        let topo = detect(host.root());
        assert_eq!(topo.nodes[0].cores, vec![vec![0], vec![1], vec![2]]);
    }

    #[test]
    fn cpu_listed_under_no_node_goes_to_the_lowest_node() {
        let host = FakeHost::new();
        host.node(1, "0-1", "10 20");
        host.node(3, "2-3", "20 10");
        host.cpus(0..6);
        let topo = detect(host.root());
        let cpus =
            |i: usize| -> Vec<u32> { topo.nodes[i].cores.iter().flatten().copied().collect() };
        assert_eq!(cpus(0), vec![0, 1, 4, 5]);
        assert_eq!(cpus(1), vec![2, 3]);
    }

    #[test]
    fn offline_cpu_listed_by_no_node_is_dropped_via_online_file() {
        let host = FakeHost::new();
        host.node(0, "0-2", "10");
        host.cpus(0..4);
        host.write("sys/devices/system/cpu/online", "0-2\n");
        let topo = detect(host.root());
        let cpus: Vec<u32> = topo.nodes[0].cores.iter().flatten().copied().collect();
        assert_eq!(cpus, vec![0, 1, 2]);
    }

    #[test]
    fn online_file_also_filters_node_listed_cpus() {
        let host = FakeHost::new();
        host.node(0, "0-3", "10");
        host.cpus(0..4);
        host.write("sys/devices/system/cpu/online", "0-1,3\n");
        let topo = detect(host.root());
        let cpus: Vec<u32> = topo.nodes[0].cores.iter().flatten().copied().collect();
        assert_eq!(cpus, vec![0, 1, 3]);
    }

    #[test]
    fn cpu_without_topology_directory_is_dropped_without_online_file() {
        let host = FakeHost::new();
        host.node(0, "0-2", "10");
        host.cpus(0..3);
        fs::create_dir_all(host.root().join("sys/devices/system/cpu/cpu3")).unwrap();
        let topo = detect(host.root());
        let cpus: Vec<u32> = topo.nodes[0].cores.iter().flatten().copied().collect();
        assert_eq!(cpus, vec![0, 1, 2]);
    }

    #[test]
    fn sparse_node_ids_map_distances_in_order() {
        let host = FakeHost::new();
        host.node(0, "0-1", "10 30");
        host.node(2, "2-3", "30 10");
        host.cpus(0..4);
        let topo = detect(host.root());
        assert_eq!(
            topo.nodes.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![0, 2]
        );
        assert_eq!(topo.distance(0, 2), 30);
        assert_eq!(topo.distance(2, 0), 30);
        assert_eq!(topo.nodes[1].distances, vec![(0, 30), (2, 10)]);
    }

    #[test]
    fn mismatched_distance_count_drops_the_distances() {
        let host = FakeHost::new();
        host.node(0, "0-1", "10 21 21");
        host.node(1, "2-3", "garbage");
        host.cpus(0..4);
        let topo = detect(host.root());
        assert_eq!(topo.nodes[0].distances, Vec::<(u32, u32)>::new());
        assert_eq!(topo.nodes[1].distances, Vec::<(u32, u32)>::new());
        assert_eq!(topo.distance(0, 1), 20);
    }

    #[test]
    fn unknown_gpu_node_on_multi_node_host() {
        let host = FakeHost::two_sockets();
        host.gpu("0000:10:00.0", "-1");
        let topo = detect(host.root());
        assert_eq!(topo.floating_gpus, vec![0]);
        assert_eq!(topo.nodes[1].gpus, vec![1, 2, 3]);
    }

    #[test]
    fn gpu_naming_a_missing_node_is_unknown() {
        let host = FakeHost::two_sockets();
        host.gpu("0000:10:00.0", "7");
        host.write("sys/bus/pci/devices/0000:20:00.0/numa_node", "junk");
        fs::remove_file(
            host.root()
                .join("sys/bus/pci/devices/0000:30:00.0/numa_node"),
        )
        .unwrap();
        let topo = detect(host.root());
        assert_eq!(topo.floating_gpus, vec![0, 1, 2]);
    }

    #[test]
    fn no_numa_directory() {
        let host = FakeHost::new();
        host.cpus(0..4);
        let topo = detect(host.root());
        assert_eq!(topo.nodes.len(), 1);
        assert_eq!(topo.nodes[0].id, 0);
        assert_eq!(
            topo.nodes[0].cores,
            vec![vec![0], vec![1], vec![2], vec![3]]
        );
    }

    #[test]
    fn no_nvidia() {
        let host = FakeHost::new();
        host.node(0, "0-3", "10");
        host.cpus(0..4);
        let topo = detect(host.root());
        assert_eq!(topo.nodes[0].gpus, Vec::<u32>::new());
        assert_eq!(topo.floating_gpus, Vec::<u32>::new());
    }

    #[test]
    fn empty_and_garbage_files_do_not_fail() {
        let host = FakeHost::new();
        host.write("sys/devices/system/node/node0/cpulist", "");
        host.write("sys/devices/system/node/node0/distance", "\u{0}\u{1}");
        host.write("sys/devices/system/node/nodeX/cpulist", "0-3");
        host.write("sys/devices/system/cpu/cpu0/topology/core_cpus_list", "%%%");
        let _ = detect(host.root());
        let _ = detect(&host.root().join("does-not-exist"));
    }

    #[test]
    fn parse_cpu_list_reads_ranges() {
        assert_eq!(parse_cpu_list(""), Vec::<u32>::new());
        assert_eq!(parse_cpu_list("5"), vec![5]);
        assert_eq!(parse_cpu_list("0-3,8,10-11\n"), vec![0, 1, 2, 3, 8, 10, 11]);
    }

    #[test]
    fn parse_cpu_list_is_safe_on_broken_input() {
        assert_eq!(parse_cpu_list("3,1,3,1-2"), vec![1, 2, 3]);
        assert_eq!(parse_cpu_list("a,2,-,3-,-4,5-b,7"), vec![2, 7]);
        assert_eq!(parse_cpu_list("9-3,1"), vec![1]);
        assert_eq!(
            parse_cpu_list("99999999999,4294967296-4294967297,6"),
            vec![6]
        );
        assert_eq!(parse_cpu_list(" 1 - 2 , 4 "), vec![1, 2, 4]);
        let huge = parse_cpu_list("0-4294967295");
        assert_eq!(huge.len(), MAX_CPUS);
        assert_eq!(huge.last(), Some(&(u32::try_from(MAX_CPUS).unwrap() - 1)));
        assert_eq!(
            parse_cpu_list("4294967290-4294967295"),
            (4_294_967_290..=u32::MAX).collect::<Vec<_>>()
        );
    }
}
