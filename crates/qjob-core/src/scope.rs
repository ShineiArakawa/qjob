//! Scopes: each active reservation and the shared pool, planned on their own (design §6.7, §7).

use std::collections::BTreeSet;
use std::iter;

use jiff::Timestamp;

use crate::job::JobId;
use crate::reservation::{Holder, Reservation};
use crate::schedule::{Limits, PlanInput, QueuedJob, RunningJob, Start, is_satisfiable, plan};
use crate::topology::{NumaNode, Topology};

/// A queued job and the user who submitted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    /// The job.
    pub job: QueuedJob,
    /// User who owns it.
    pub user: String,
}

/// Everything one scheduling pass over all scopes looks at.
#[derive(Clone, Copy, Debug)]
pub struct ScopesInput<'a> {
    /// Current time.
    pub now: Timestamp,
    /// Managed resources of the whole node.
    pub node: &'a Limits,
    /// Host topology restricted to `node` (see [`Topology::managed`]).
    pub topology: &'a Topology,
    /// All reservations, oldest first, with `active` already settled.
    pub reservations: &'a [Reservation],
    /// Jobs holding resources.
    pub holders: &'a [Holder],
    /// Jobs waiting to start.
    pub queued: &'a [Waiting],
    /// Most jobs holding resources at once, across all scopes.
    pub max_workers: usize,
    /// Effective priority gained per hour of waiting.
    pub aging_factor: f64,
}

/// A job to start and the scope that starts it.
#[derive(Debug, PartialEq, Eq)]
pub struct ScopedStart {
    /// The job and the IDs it gets.
    pub start: Start,
    /// Reservation that starts it; `None` for the shared pool.
    pub reservation: Option<i64>,
}

/// Outcome of one scheduling pass over all scopes.
#[derive(Debug, PartialEq, Eq)]
pub struct ScopedPlan {
    /// Jobs to start: those of the active reservations, oldest first, then the shared pool's.
    pub starts: Vec<ScopedStart>,
    /// Queued jobs their scope can never satisfy, in scope order.
    pub unsatisfiable: Vec<JobId>,
}

/// Why a queued job waits beyond its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitReason {
    /// Its reservation is still pending.
    ReservationPending,
    /// It does not fit its reservation.
    ExceedsReservation,
    /// It does not fit the shared pool as the reservations leave it now.
    ExceedsShared,
}

/// The node less the IDs and memory of every reservation, pending ones included.
#[must_use]
pub fn shared_limits(node: &Limits, reservations: &[Reservation]) -> Limits {
    Limits {
        cpu_ids: node
            .cpu_ids
            .iter()
            .copied()
            .filter(|cpu| reservations.iter().all(|r| !r.cpus.contains(cpu)))
            .collect(),
        gpu_ids: node
            .gpu_ids
            .iter()
            .copied()
            .filter(|gpu| reservations.iter().all(|r| !r.gpus.contains(gpu)))
            .collect(),
        total_mem_mb: reservations
            .iter()
            .fold(node.total_mem_mb, |left, r| left.saturating_sub(r.mem_mb)),
        max_walltime_sec: node.max_walltime_sec,
    }
}

/// The reservation's IDs that `node` manages, its memory and the node's walltime limit.
#[must_use]
pub fn reservation_limits(node: &Limits, reservation: &Reservation) -> Limits {
    Limits {
        cpu_ids: reservation
            .cpus
            .intersection(&node.cpu_ids)
            .copied()
            .collect(),
        gpu_ids: reservation
            .gpus
            .iter()
            .copied()
            .filter(|gpu| node.gpu_ids.contains(gpu))
            .collect(),
        total_mem_mb: reservation.mem_mb,
        max_walltime_sec: node.max_walltime_sec,
    }
}

/// Plans each active reservation, oldest first, then the shared pool, each by [`plan`].
///
/// A queued job goes to the reservation its user is a member of, or else to the shared pool;
/// one whose reservation is pending goes nowhere. The scopes start at most `max_workers` less
/// the holders between them.
#[must_use]
pub fn plan_scopes(input: &ScopesInput<'_>) -> ScopedPlan {
    let shared = iter::once((None, shared_limits(input.node, input.reservations)));
    let mut scopes: Vec<Scope> = input
        .reservations
        .iter()
        .filter(|r| r.active)
        .map(|r| (Some(r.id), reservation_limits(input.node, r)))
        .chain(shared)
        .map(|(reservation, limits)| Scope::new(reservation, limits, input.topology))
        .collect();
    for waiting in input.queued {
        let reservation = match reservation_of(&waiting.user, input.reservations) {
            Some(r) if !r.active => continue,
            home => home.map(|r| r.id),
        };
        if let Some(scope) = scopes.iter_mut().find(|s| s.reservation == reservation) {
            scope.queued.push(waiting.job.clone());
        }
    }

    let mut slots = input.max_workers.saturating_sub(input.holders.len());
    let mut planned = ScopedPlan {
        starts: Vec::new(),
        unsatisfiable: Vec::new(),
    };
    for scope in &scopes {
        let plan = plan(&PlanInput {
            now: input.now,
            limits: &scope.limits,
            topology: &scope.topology,
            running: &scope.running(input.holders),
            queued: &scope.queued,
            slots,
            aging_factor: input.aging_factor,
        });
        slots = slots.saturating_sub(plan.starts.len());
        planned
            .starts
            .extend(plan.starts.into_iter().map(|start| ScopedStart {
                start,
                reservation: scope.reservation,
            }));
        planned.unsatisfiable.extend(plan.unsatisfiable);
    }
    planned
}

/// Why `user`'s queued `job` waits beyond its turn, or `None` when it only waits its turn.
///
/// A member's pending reservation is reported before whether the job fits; fitting means
/// [`is_satisfiable`] against [`reservation_limits`] or [`shared_limits`].
#[must_use]
pub fn wait_reason(
    job: &QueuedJob,
    user: &str,
    node: &Limits,
    reservations: &[Reservation],
) -> Option<WaitReason> {
    match reservation_of(user, reservations) {
        Some(r) if !r.active => Some(WaitReason::ReservationPending),
        Some(r) => (!is_satisfiable(job, &reservation_limits(node, r)))
            .then_some(WaitReason::ExceedsReservation),
        None => (!is_satisfiable(job, &shared_limits(node, reservations)))
            .then_some(WaitReason::ExceedsShared),
    }
}

/// The reservation `user` is a member of, the oldest if several.
fn reservation_of<'a>(user: &str, reservations: &'a [Reservation]) -> Option<&'a Reservation> {
    reservations.iter().find(|r| r.members.contains(user))
}

/// One scheduling unit: an active reservation or the shared pool.
struct Scope {
    /// Reservation ID; `None` for the shared pool.
    reservation: Option<i64>,
    limits: Limits,
    topology: Topology,
    queued: Vec<QueuedJob>,
}

impl Scope {
    /// A scope on `limits` less the CPUs `topology` lacks, with an empty queue.
    fn new(reservation: Option<i64>, mut limits: Limits, topology: &Topology) -> Self {
        let gpus: BTreeSet<u32> = limits.gpu_ids.iter().copied().collect();
        let topology = topology.restricted(&limits.cpu_ids, &gpus);
        limits.cpu_ids = topology.nodes.iter().flat_map(NumaNode::cpus).collect();
        Self {
            reservation,
            limits,
            topology,
            queued: Vec::new(),
        }
    }

    /// The holders it started, and the others on its IDs with their memory as 0.
    fn running(&self, holders: &[Holder]) -> Vec<RunningJob> {
        holders
            .iter()
            .filter_map(|holder| {
                if holder.started_by == self.reservation {
                    Some(holder.job.clone())
                } else {
                    self.holds_ids_of(&holder.job).then(|| RunningJob {
                        mem_mb: 0,
                        ..holder.job.clone()
                    })
                }
            })
            .collect()
    }

    /// Whether `job` holds any of its CPU or GPU IDs.
    fn holds_ids_of(&self, job: &RunningJob) -> bool {
        job.cpus.iter().any(|cpu| self.limits.cpu_ids.contains(cpu))
            || job.gpus.iter().any(|gpu| self.limits.gpu_ids.contains(gpu))
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::ops::Range;

    use rstest::rstest;

    use super::*;
    use crate::schedule::AGING_FACTOR;

    fn now() -> Timestamp {
        "2026-12-05T00:00:00Z".parse().unwrap()
    }

    /// `name` (at most 6 bytes) in hex, padded with zeros to a job ID.
    fn id(name: &str) -> JobId {
        let hex = name.bytes().fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        });
        format!("{hex:0<12}").parse().unwrap()
    }

    /// The node of [`lab`] with 64 GB.
    fn node() -> Limits {
        Limits::node(32, vec![0, 1, 2, 3], 65_536, None)
    }

    /// One node without SMT: CPUs 0–31 and GPUs 0–3.
    fn lab() -> Topology {
        Topology::flat(32, &[0, 1, 2, 3])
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

    /// Reservation 1 of araka: GPUs 2, 3, CPUs 16–31 and 32 GB.
    fn arakas(active: bool) -> Reservation {
        reservation(1, &[2, 3], 16..32, 32_768, &["araka"], active)
    }

    /// `user`'s job `name` at priority 50 without walltime, submitted at [`now`].
    fn waiting(name: &str, user: &str, cpus: u32, gpus: u32, mem_mb: u32) -> Waiting {
        Waiting {
            job: QueuedJob {
                id: id(name),
                cpus,
                gpus,
                mem_mb,
                walltime_sec: None,
                priority: 50,
                submitted_at: now(),
            },
            user: user.to_owned(),
        }
    }

    /// `user`'s job `name` without walltime, started at [`now`] by `started_by`.
    fn holder(
        name: &str,
        user: &str,
        cpus: Range<u32>,
        gpus: &[u32],
        mem_mb: u32,
        started_by: Option<i64>,
    ) -> Holder {
        Holder {
            job: RunningJob {
                id: id(name),
                cpus: cpus.collect(),
                gpus: gpus.to_vec(),
                mem_mb,
                walltime_sec: None,
                started_at: Some(now()),
                cancelling: false,
            },
            user: user.to_owned(),
            started_by,
        }
    }

    fn input<'a>(
        node: &'a Limits,
        topology: &'a Topology,
        reservations: &'a [Reservation],
        holders: &'a [Holder],
        queued: &'a [Waiting],
    ) -> ScopesInput<'a> {
        ScopesInput {
            now: now(),
            node,
            topology,
            reservations,
            holders,
            queued,
            max_workers: 64,
            aging_factor: AGING_FACTOR,
        }
    }

    /// Plans on [`node`] and [`lab`].
    fn scoped(reservations: &[Reservation], holders: &[Holder], queued: &[Waiting]) -> ScopedPlan {
        plan_scopes(&input(&node(), &lab(), reservations, holders, queued))
    }

    /// Each start's job and scope, in start order.
    fn started(plan: &ScopedPlan) -> Vec<(JobId, Option<i64>)> {
        plan.starts
            .iter()
            .map(|scoped| (scoped.start.id.clone(), scoped.reservation))
            .collect()
    }

    #[test]
    fn limits_split_the_node() {
        let node = Limits {
            max_walltime_sec: Some(3600),
            ..node()
        };
        let all = [
            arakas(true),
            reservation(2, &[0], 0..8, 16_384, &["sato"], false),
        ];
        assert_eq!(
            reservation_limits(&node, &all[0]),
            Limits {
                cpu_ids: (16..32).collect(),
                gpu_ids: vec![2, 3],
                total_mem_mb: 32_768,
                max_walltime_sec: Some(3600)
            }
        );
        assert_eq!(
            shared_limits(&node, &all),
            Limits {
                cpu_ids: (8..16).collect(),
                gpu_ids: vec![1],
                total_mem_mb: 16_384,
                max_walltime_sec: Some(3600)
            }
        );
        let greedy = reservation(3, &[1], 8..10, 32_768, &["kato"], false);
        let overbooked = [&all[..], &[greedy]].concat();
        assert_eq!(shared_limits(&node, &overbooked).total_mem_mb, 0);
    }

    #[test]
    fn members_start_inside_and_others_outside() {
        let queued = [
            waiting("araka", "araka", 4, 1, 1024),
            waiting("suzuki", "suzuki", 4, 1, 1024),
        ];
        let plan = scoped(&[arakas(true)], &[], &queued);
        let [inside, outside] = plan.starts.as_slice() else {
            panic!("expected two starts: {plan:?}");
        };
        assert_eq!(
            (&inside.start.id, inside.reservation),
            (&id("araka"), Some(1))
        );
        assert!(matches!(inside.start.gpus[..], [2 | 3]));
        assert_eq!(inside.start.cpus.len(), 4);
        assert!(inside.start.cpus.iter().all(|cpu| (16..32).contains(cpu)));
        assert_eq!(
            (&outside.start.id, outside.reservation),
            (&id("suzuki"), None)
        );
        assert!(matches!(outside.start.gpus[..], [0 | 1]));
        assert_eq!(outside.start.cpus.len(), 4);
        assert!(outside.start.cpus.iter().all(|cpu| (0..16).contains(cpu)));
        assert_eq!(plan.unsatisfiable, vec![]);
    }

    #[test]
    fn a_blocked_head_in_one_scope_does_not_stall_another() {
        // araka のジョブが GPU 2 を持つ。2 枚の先頭が詰まり、後ろの 1 枚のジョブも(walltime がなく)待つ。
        let holders = [holder("held", "araka", 16..20, &[2], 1024, Some(1))];
        let queued = [
            waiting("wide", "araka", 4, 2, 1024),
            waiting("behind", "araka", 4, 1, 1024),
            waiting("suzuki", "suzuki", 4, 1, 1024),
        ];
        let plan = scoped(&[arakas(true)], &holders, &queued);
        assert_eq!(started(&plan), [(id("suzuki"), None)]);
        assert_eq!(plan.unsatisfiable, vec![]);

        // 逆向き: suzuki のジョブが GPU 0 を持ち、共有分の 2 枚の先頭が詰まる。
        let holders = [holder("held", "suzuki", 0..4, &[0], 1024, None)];
        let queued = [
            waiting("wide", "suzuki", 4, 2, 1024),
            waiting("behind", "suzuki", 4, 1, 1024),
            waiting("araka", "araka", 4, 1, 1024),
        ];
        let plan = scoped(&[arakas(true)], &holders, &queued);
        assert_eq!(started(&plan), [(id("araka"), Some(1))]);
        assert_eq!(plan.unsatisfiable, vec![]);
    }

    #[test]
    fn members_of_a_pending_reservation_wait() {
        // 共有分の GPU 0, 1 は空いている。GPU 8 枚のジョブはどの枠にも収まらない。
        let queued = [
            waiting("small", "araka", 4, 1, 1024),
            waiting("huge", "araka", 4, 8, 1024),
        ];
        assert_eq!(
            scoped(&[arakas(false)], &[], &queued),
            ScopedPlan {
                starts: vec![],
                unsatisfiable: vec![]
            }
        );

        // 有効になれば、同じジョブが起動し、報告される。
        let plan = scoped(&[arakas(true)], &[], &queued);
        assert_eq!(started(&plan), [(id("small"), Some(1))]);
        assert_eq!(plan.unsatisfiable, vec![id("huge")]);
    }

    #[test]
    fn pending_reservations_shrink_the_shared_pool() {
        // 待機中の予約が GPU 2, 3、CPU 16-31、64 GB のうち 32 GB を押さえている。
        let queued = [
            waiting("first", "suzuki", 4, 1, 1024),
            waiting("second", "suzuki", 4, 1, 1024),
            waiting("third", "suzuki", 4, 1, 1024),
            waiting("memory", "suzuki", 1, 0, 40_000),
        ];
        let plan = scoped(&[arakas(false)], &[], &queued);
        assert_eq!(started(&plan), [(id("first"), None), (id("second"), None)]);
        for scoped in &plan.starts {
            assert!(scoped.start.gpus.iter().all(|&gpu| gpu < 2));
            assert!(scoped.start.cpus.iter().all(|&cpu| cpu < 16));
        }
        assert_eq!(plan.unsatisfiable, vec![id("memory")]);
    }

    #[test]
    fn a_members_job_too_large_for_the_reservation_does_not_stall_it() {
        let queued = [
            waiting("large", "araka", 4, 3, 1024),
            waiting("small", "araka", 4, 1, 1024),
        ];
        let plan = scoped(&[arakas(true)], &[], &queued);
        assert_eq!(started(&plan), [(id("small"), Some(1))]);
        assert_eq!(plan.unsatisfiable, vec![id("large")]);
    }

    #[test]
    fn an_empty_shared_pool_starts_nothing_and_does_not_panic() {
        let everything = [reservation(
            1,
            &[0, 1, 2, 3],
            0..32,
            65_536,
            &["araka"],
            true,
        )];
        assert_eq!(
            shared_limits(&node(), &everything),
            Limits {
                cpu_ids: BTreeSet::new(),
                gpu_ids: vec![],
                total_mem_mb: 0,
                max_walltime_sec: None
            }
        );
        let queued = [
            waiting("suzuki", "suzuki", 1, 0, 512),
            waiting("araka", "araka", 1, 0, 512),
        ];
        let plan = scoped(&everything, &[], &queued);
        assert_eq!(started(&plan), [(id("araka"), Some(1))]);
        assert_eq!(plan.unsatisfiable, vec![id("suzuki")]);
    }

    /// The reservation lists CPUs 16–39, but the topology has only 0–31: with 32 CPUs the node
    /// does not manage 32–39 either, with 40 it does. The 17-CPU job comes first; were 32–39
    /// counted, it would block the queue instead of being skipped.
    #[rstest]
    #[case::outside_the_node(32)]
    #[case::outside_the_topology_only(40)]
    fn reservation_ids_missing_from_the_topology_are_ignored(#[case] node_cpus: u32) {
        let node = Limits::node(node_cpus, vec![0, 1, 2, 3], 65_536, None);
        let all = [reservation(1, &[2, 3], 16..40, 32_768, &["araka"], true)];
        let queued = [
            waiting("wide", "araka", 17, 0, 1024),
            waiting("fits", "araka", 16, 0, 1024),
        ];
        let plan = plan_scopes(&input(&node, &lab(), &all, &[], &queued));
        assert_eq!(
            plan.starts,
            vec![ScopedStart {
                start: Start {
                    id: id("fits"),
                    cpus: (16..32).collect(),
                    gpus: vec![]
                },
                reservation: Some(1)
            }]
        );
        assert_eq!(plan.unsatisfiable, vec![id("wide")]);
    }

    #[test]
    fn max_workers_bounds_the_total_across_scopes() {
        let holders = [
            holder("one", "kato", 0..2, &[], 512, None),
            holder("two", "kato", 2..4, &[], 512, None),
        ];
        let queued = [
            waiting("suzuki", "suzuki", 1, 1, 512),
            waiting("araka", "araka", 1, 1, 512),
        ];
        let all = [arakas(true)];
        let (node, topology) = (node(), lab());
        let started_with = |max_workers| {
            started(&plan_scopes(&ScopesInput {
                max_workers,
                ..input(&node, &topology, &all, &holders, &queued)
            }))
        };
        assert_eq!(started_with(3), [(id("araka"), Some(1))]);
        assert_eq!(
            started_with(4),
            [(id("araka"), Some(1)), (id("suzuki"), None)]
        );
    }

    #[test]
    fn memory_counts_in_the_scope_that_started_the_job() {
        // 16 GB のうち予約に 8 GB、共有分に 8 GB。araka のジョブが予約の GPU 2 と 8 GB を持つ。
        let node = Limits::node(32, vec![0, 1, 2, 3], 16_384, None);
        let topology = lab();
        let all = [reservation(1, &[2, 3], 16..32, 8192, &["araka"], true)];
        let queued = [
            waiting("araka", "araka", 4, 1, 4096),
            waiting("suzuki", "suzuki", 1, 0, 4096),
        ];
        let planned_when_held_by = |started_by| {
            let holders = [holder("held", "araka", 16..20, &[2], 8192, started_by)];
            plan_scopes(&input(&node, &topology, &all, &holders, &queued))
        };
        // 有効化の前に共有分で起動したジョブ: メモリは共有分に数え、予約の中のジョブを止めない。
        // 番号は予約の中で持ち続けるので、新しいジョブは GPU 2 と CPU 16-19 を避ける。
        let plan = planned_when_held_by(None);
        assert_eq!(started(&plan), [(id("araka"), Some(1))]);
        assert_eq!(plan.starts[0].start.gpus, [3]);
        assert!(
            plan.starts[0]
                .start
                .cpus
                .iter()
                .all(|cpu| (20..32).contains(cpu))
        );
        // 予約が起動したジョブ: メモリは予約に数える。
        let plan = planned_when_held_by(Some(1));
        assert_eq!(started(&plan), [(id("suzuki"), None)]);
    }

    #[rstest]
    #[case::pending("araka", false, 1, Some(WaitReason::ReservationPending))]
    #[case::pending_before_too_big("araka", false, 3, Some(WaitReason::ReservationPending))]
    #[case::too_big_inside("araka", true, 3, Some(WaitReason::ExceedsReservation))]
    #[case::fits_inside("araka", true, 2, None)]
    #[case::too_big_outside("suzuki", true, 3, Some(WaitReason::ExceedsShared))]
    #[case::too_big_beside_a_pending_one("suzuki", false, 3, Some(WaitReason::ExceedsShared))]
    #[case::ordinary("suzuki", true, 1, None)]
    fn wait_reasons(
        #[case] user: &str,
        #[case] active: bool,
        #[case] gpus: u32,
        #[case] expected: Option<WaitReason>,
    ) {
        let job = waiting("job", user, 4, gpus, 1024).job;
        assert_eq!(
            wait_reason(&job, user, &node(), &[arakas(active)]),
            expected
        );
    }

    mod properties {
        use jiff::SignedDuration;
        use proptest::collection::vec;
        use proptest::option;
        use proptest::prelude::*;
        use proptest::sample::subsequence;

        use super::*;

        /// `u0`–`u2` are members of reservations 0–2 when those exist; `u3` never is.
        const USERS: [&str; 4] = ["u0", "u1", "u2", "u3"];

        fn numbered(index: usize) -> JobId {
            format!("{index:012x}").parse().unwrap()
        }

        /// One node without SMT holding exactly the IDs of `limits`.
        fn flat(limits: &Limits) -> Topology {
            let end = limits.cpu_ids.last().map_or(0, |&cpu| cpu + 1);
            let gpus: BTreeSet<u32> = limits.gpu_ids.iter().copied().collect();
            Topology::flat(end, &limits.gpu_ids).restricted(&limits.cpu_ids, &gpus)
        }

        fn any_node() -> impl Strategy<Value = Limits> {
            (
                0u32..12,
                subsequence((0u32..6).collect::<Vec<_>>(), 0..=6),
                0u32..16_384,
            )
                .prop_map(|(cpus, gpus, mem_mb)| Limits::node(cpus, gpus, mem_mb, None))
        }

        /// A node and up to three reservations on disjoint IDs of it; reservation `i` has ID `i`
        /// and member `u{i}`.
        fn any_node_and_reservations() -> impl Strategy<Value = (Limits, Vec<Reservation>)> {
            any_node().prop_flat_map(|node| {
                let (cpus, gpus): (Vec<u32>, Vec<u32>) =
                    (node.cpu_ids.iter().copied().collect(), node.gpu_ids.clone());
                // An owner of 3 or more than the reservations there are leaves the ID shared.
                let reservations = (
                    0usize..=3,
                    vec(0usize..4, cpus.len()),
                    vec(0usize..4, gpus.len()),
                    vec((0u32..8192, any::<bool>()), 3),
                )
                    .prop_map(move |(count, cpu_owners, gpu_owners, rest)| {
                        let owned = |ids: &[u32], owners: &[usize], index| {
                            ids.iter()
                                .zip(owners)
                                .filter(|&(_, &owner)| owner == index)
                                .map(|(&id, _)| id)
                                .collect()
                        };
                        (0i64..)
                            .zip(rest)
                            .take(count)
                            .enumerate()
                            .map(|(index, (id, (mem_mb, active)))| Reservation {
                                id,
                                gpus: owned(&gpus, &gpu_owners, index),
                                cpus: owned(&cpus, &cpu_owners, index),
                                mem_mb,
                                members: [USERS[index].to_owned()].into(),
                                active,
                            })
                            .collect()
                    });
                (Just(node), reservations)
            })
        }

        /// Holders whose IDs may overlap each other or lie outside the node, started by the
        /// shared pool or by a reservation below `reservations`.
        fn any_holders(reservations: i64) -> impl Strategy<Value = Vec<Holder>> {
            let job = (
                subsequence((0u32..16).collect::<Vec<_>>(), 0..=4),
                subsequence((0u32..8).collect::<Vec<_>>(), 0..=3),
                0u32..4096,
                option::of(0u32..2000),
                any::<bool>(),
                0usize..4,
                option::of(0i64..3),
            );
            vec(job, 0..4).prop_map(move |jobs| {
                jobs.into_iter()
                    .enumerate()
                    .map(
                        |(index, (cpus, gpus, mem_mb, walltime_sec, cancelling, user, by))| {
                            Holder {
                                job: RunningJob {
                                    id: numbered(index),
                                    cpus,
                                    gpus,
                                    mem_mb,
                                    walltime_sec,
                                    started_at: Some(now()),
                                    cancelling,
                                },
                                user: USERS[user].to_owned(),
                                started_by: by.filter(|&by| by < reservations),
                            }
                        },
                    )
                    .collect()
            })
        }

        fn any_queued() -> impl Strategy<Value = Vec<Waiting>> {
            let job = (
                0u32..6,
                0u32..4,
                0u32..4096,
                option::of(0u32..3000),
                0u8..=100,
                0i64..100_000,
                0usize..4,
            );
            vec(job, 0..8).prop_map(|jobs| {
                jobs.into_iter()
                    .enumerate()
                    .map(
                        |(index, (cpus, gpus, mem_mb, walltime_sec, priority, waited, user))| {
                            Waiting {
                                job: QueuedJob {
                                    id: numbered(100 + index),
                                    cpus,
                                    gpus,
                                    mem_mb,
                                    walltime_sec,
                                    priority,
                                    submitted_at: now() - SignedDuration::from_secs(waited),
                                },
                                user: USERS[user].to_owned(),
                            }
                        },
                    )
                    .collect()
            })
        }

        proptest! {
            /// With no reservation the shared pool is the node, and the plan is `plan()`'s.
            #[test]
            fn without_reservations_the_result_equals_plan(
                node in any_node(),
                holders in any_holders(0),
                queued in any_queued(),
                max_workers in 0usize..8,
                aging_factor in 0.0f64..20.0,
            ) {
                let topology = flat(&node);
                let running: Vec<RunningJob> = holders.iter().map(|holder| holder.job.clone()).collect();
                let jobs: Vec<QueuedJob> = queued.iter().map(|waiting| waiting.job.clone()).collect();
                let expected = plan(&PlanInput {
                    now: now(),
                    limits: &node,
                    topology: &topology,
                    running: &running,
                    queued: &jobs,
                    slots: max_workers.saturating_sub(running.len()),
                    aging_factor,
                });
                let scoped = plan_scopes(&ScopesInput {
                    max_workers,
                    aging_factor,
                    ..input(&node, &topology, &[], &holders, &queued)
                });
                prop_assert_eq!(
                    scoped.starts.iter().map(|scoped| &scoped.start).collect::<Vec<_>>(),
                    expected.starts.iter().collect::<Vec<_>>()
                );
                prop_assert!(scoped.starts.iter().all(|scoped| scoped.reservation.is_none()));
                prop_assert_eq!(scoped.unsatisfiable, expected.unsatisfiable);
            }

            /// The reservations' limits and the shared pool's split the node, and every start uses
            /// only IDs of its own user's scope, scope by scope, within `max_workers`.
            #[test]
            fn scopes_split_the_node_and_starts_stay_inside(
                (node, reservations) in any_node_and_reservations(),
                holders in any_holders(3),
                queued in any_queued(),
                max_workers in 0usize..8,
                aging_factor in 0.0f64..20.0,
            ) {
                let shared = shared_limits(&node, &reservations);
                let mut cpus = BTreeSet::new();
                let mut gpus = BTreeSet::new();
                for limits in reservations
                    .iter()
                    .map(|reservation| reservation_limits(&node, reservation))
                    .chain([shared.clone()])
                {
                    for cpu in limits.cpu_ids {
                        prop_assert!(cpus.insert(cpu), "CPU {} in two scopes", cpu);
                    }
                    for gpu in limits.gpu_ids {
                        prop_assert!(gpus.insert(gpu), "GPU {} in two scopes", gpu);
                    }
                }
                prop_assert_eq!(&cpus, &node.cpu_ids);
                prop_assert_eq!(gpus, node.gpu_ids.iter().copied().collect::<BTreeSet<_>>());
                let reserved: u64 = reservations.iter().map(|reservation| u64::from(reservation.mem_mb)).sum();
                prop_assert_eq!(
                    u64::from(shared.total_mem_mb),
                    u64::from(node.total_mem_mb).saturating_sub(reserved)
                );

                let topology = flat(&node);
                let plan = plan_scopes(&ScopesInput {
                    max_workers,
                    aging_factor,
                    ..input(&node, &topology, &reservations, &holders, &queued)
                });
                prop_assert!(plan.starts.len() <= max_workers.saturating_sub(holders.len()));
                // Reservation IDs ascend in slice order and the shared pool comes last.
                let order = |scoped: &ScopedStart| scoped.reservation.unwrap_or(i64::MAX);
                prop_assert!(plan.starts.windows(2).all(|pair| order(&pair[0]) <= order(&pair[1])));
                for scoped in &plan.starts {
                    let waiting = queued.iter().find(|waiting| waiting.job.id == scoped.start.id).unwrap();
                    let home = reservations.iter().find(|reservation| reservation.members.contains(&waiting.user));
                    prop_assert_eq!(scoped.reservation, home.map(|reservation| reservation.id));
                    let limits = match home {
                        Some(reservation) => {
                            prop_assert!(reservation.active);
                            reservation_limits(&node, reservation)
                        }
                        None => shared.clone(),
                    };
                    prop_assert!(scoped.start.cpus.iter().all(|cpu| limits.cpu_ids.contains(cpu)));
                    prop_assert!(scoped.start.gpus.iter().all(|gpu| limits.gpu_ids.contains(gpu)));
                }
                // Every holder on a scope's IDs is in that scope's plan, so no ID is given twice.
                let mut cpus_in_use: BTreeSet<u32> = holders.iter().flat_map(|holder| holder.job.cpus.clone()).collect();
                let mut gpus_in_use: BTreeSet<u32> = holders.iter().flat_map(|holder| holder.job.gpus.clone()).collect();
                for scoped in &plan.starts {
                    for &cpu in &scoped.start.cpus {
                        prop_assert!(cpus_in_use.insert(cpu), "CPU {} given while in use", cpu);
                    }
                    for &gpu in &scoped.start.gpus {
                        prop_assert!(gpus_in_use.insert(gpu), "GPU {} given while in use", gpu);
                    }
                }
                for waiting in &queued {
                    let pending = reservations
                        .iter()
                        .any(|reservation| !reservation.active && reservation.members.contains(&waiting.user));
                    if pending {
                        prop_assert!(!plan.unsatisfiable.contains(&waiting.job.id));
                    }
                }
            }
        }
    }
}
