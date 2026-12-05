//! Scheduling plan: which queued jobs start now and on which CPUs and GPUs.

use std::collections::BTreeSet;

use jiff::Timestamp;

use crate::gpu_blocks::max_contiguous_run;
use crate::job::JobId;
use crate::placement::{Placement, Request, place};
use crate::topology::Topology;

/// Effective priority a queued job gains per hour of waiting.
pub const AGING_FACTOR: f64 = 5.0;
/// Share of the head's backfill window a backfilled job's walltime may fill.
pub const BACKFILL_MARGIN: f64 = 0.9;

/// Ceiling of the effective priority.
const MAX_PRIORITY: f64 = 100.0;
const SECS_PER_HOUR: f64 = 3600.0;

/// Resources one plan may use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Managed CPU IDs.
    pub cpu_ids: BTreeSet<u32>,
    /// Managed GPU IDs.
    pub gpu_ids: Vec<u32>,
    /// Managed memory in MB.
    pub total_mem_mb: u32,
    /// Longest walltime a job may request; `None` for no limit.
    pub max_walltime_sec: Option<u32>,
}

impl Limits {
    /// The whole node: CPUs `0..total_cpus` and `gpu_ids`.
    #[must_use]
    pub fn node(
        total_cpus: u32,
        gpu_ids: Vec<u32>,
        total_mem_mb: u32,
        max_walltime_sec: Option<u32>,
    ) -> Self {
        Self {
            cpu_ids: (0..total_cpus).collect(),
            gpu_ids,
            total_mem_mb,
            max_walltime_sec,
        }
    }
}

/// A job holding resources: `running` or `cancelling`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningJob {
    /// Job ID.
    pub id: JobId,
    /// CPU IDs it holds.
    pub cpus: Vec<u32>,
    /// GPU IDs it holds.
    pub gpus: Vec<u32>,
    /// Memory it holds, in MB.
    pub mem_mb: u32,
    /// Walltime limit in seconds; `None` for no limit.
    pub walltime_sec: Option<u32>,
    /// Start time; `None` when not recorded yet.
    pub started_at: Option<Timestamp>,
    /// Whether it is `cancelling`.
    pub cancelling: bool,
}

/// A `queued` job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedJob {
    /// Job ID.
    pub id: JobId,
    /// CPUs requested.
    pub cpus: u32,
    /// GPUs requested, as one block of consecutive IDs.
    pub gpus: u32,
    /// Memory requested, in MB.
    pub mem_mb: u32,
    /// Walltime limit in seconds; `None` for no limit.
    pub walltime_sec: Option<u32>,
    /// Base priority, 0-100.
    pub priority: u8,
    /// Submission time.
    pub submitted_at: Timestamp,
}

/// Everything one scheduling pass looks at.
#[derive(Clone, Copy, Debug)]
pub struct PlanInput<'a> {
    /// Current time.
    pub now: Timestamp,
    /// Managed resources.
    pub limits: &'a Limits,
    /// Host topology restricted to `limits` (see [`Topology::managed`] and
    /// [`Topology::restricted`]).
    pub topology: &'a Topology,
    /// Jobs holding resources.
    pub running: &'a [RunningJob],
    /// Jobs waiting to start.
    pub queued: &'a [QueuedJob],
    /// Most jobs this plan may start.
    pub slots: usize,
    /// Effective priority gained per hour of waiting.
    pub aging_factor: f64,
}

/// A job to start and the IDs it gets.
#[derive(Debug, PartialEq, Eq)]
pub struct Start {
    /// Job ID.
    pub id: JobId,
    /// CPU IDs, ascending.
    pub cpus: Vec<u32>,
    /// Consecutive GPU IDs, ascending.
    pub gpus: Vec<u32>,
}

/// Outcome of one scheduling pass.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// Jobs to start, in start order.
    pub starts: Vec<Start>,
    /// Queued jobs the limits can never satisfy, in queue order.
    pub unsatisfiable: Vec<JobId>,
}

/// `priority` plus `aging_factor` per hour waited since `submitted_at`, capped at 100.
#[must_use]
pub fn effective_priority(
    priority: u8,
    submitted_at: Timestamp,
    now: Timestamp,
    aging_factor: f64,
) -> f64 {
    let waited_hours = now.duration_since(submitted_at).as_secs_f64() / SECS_PER_HOUR;
    (f64::from(priority) + aging_factor * waited_hours).min(MAX_PRIORITY)
}

/// Whether `job` would fit `limits` with nothing else running.
#[must_use]
pub fn is_satisfiable(job: &QueuedJob, limits: &Limits) -> bool {
    job.cpus as usize <= limits.cpu_ids.len()
        && job.mem_mb <= limits.total_mem_mb
        && job.gpus as usize <= max_contiguous_run(limits.gpu_ids.iter().copied())
}

/// Picks the jobs to start now: queue order with aging, then EASY backfill behind the first
/// job that does not fit.
///
/// Usage is derived from `running`; each start reduces what later jobs see.
#[must_use]
pub fn plan(input: &PlanInput<'_>) -> Plan {
    let (queue, unsatisfiable) = queue(input);
    let mut pool = Pool::new(input);
    let mut started: Vec<(&QueuedJob, Placement)> = Vec::new();

    for (index, &head) in queue.iter().enumerate() {
        if started.len() >= input.slots {
            break;
        }
        if let Some(placement) = pool.fit(head) {
            pool.hold(&placement.cpus, &placement.gpus, head.mem_mb);
            started.push((head, placement));
            continue;
        }
        // The first job that does not fit is the only one backfill must not delay.
        if let Some(window) = backfill_window(head, &pool, releases(input, &started)) {
            let limit = window * BACKFILL_MARGIN;
            let backfill = queue[index + 1..]
                .iter()
                .filter(|job| job.walltime_sec.is_some_and(|sec| f64::from(sec) <= limit));
            for &job in backfill {
                if started.len() >= input.slots {
                    break;
                }
                if let Some(placement) = pool.fit(job) {
                    pool.hold(&placement.cpus, &placement.gpus, job.mem_mb);
                    started.push((job, placement));
                }
            }
        }
        break;
    }

    let starts = started
        .into_iter()
        .map(|(job, placement)| Start {
            id: job.id.clone(),
            cpus: placement.cpus,
            gpus: placement.gpus,
        })
        .collect();
    Plan {
        starts,
        unsatisfiable,
    }
}

/// Satisfiable queued jobs in scheduling order, and the IDs of the others.
///
/// Order: effective priority descending, submission ascending, base priority descending,
/// then input order.
fn queue<'a>(input: &PlanInput<'a>) -> (Vec<&'a QueuedJob>, Vec<JobId>) {
    let mut ranked: Vec<(f64, &QueuedJob)> = input
        .queued
        .iter()
        .map(|job| {
            let priority = effective_priority(
                job.priority,
                job.submitted_at,
                input.now,
                input.aging_factor,
            );
            (priority, job)
        })
        .collect();
    ranked.sort_by(|(a_priority, a), (b_priority, b)| {
        b_priority
            .total_cmp(a_priority)
            .then(a.submitted_at.cmp(&b.submitted_at))
            .then(b.priority.cmp(&a.priority))
    });
    let (fit, unfit): (Vec<&QueuedJob>, Vec<&QueuedJob>) = ranked
        .into_iter()
        .map(|(_, job)| job)
        .partition(|job| is_satisfiable(job, input.limits));
    (fit, unfit.into_iter().map(|job| job.id.clone()).collect())
}

/// Managed resources still free at this point of the plan.
struct Pool<'a> {
    limits: &'a Limits,
    topology: &'a Topology,
    cpus: BTreeSet<u32>,
    gpus: BTreeSet<u32>,
    used_mem_mb: u64,
}

impl<'a> Pool<'a> {
    fn new(input: &PlanInput<'a>) -> Self {
        let mut pool = Self {
            limits: input.limits,
            topology: input.topology,
            cpus: input.limits.cpu_ids.clone(),
            gpus: input.limits.gpu_ids.iter().copied().collect(),
            used_mem_mb: 0,
        };
        for job in input.running {
            pool.hold(&job.cpus, &job.gpus, job.mem_mb);
        }
        pool
    }

    /// Marks the IDs and memory as used; unmanaged IDs are ignored.
    fn hold(&mut self, cpus: &[u32], gpus: &[u32], mem_mb: u32) {
        for cpu in cpus {
            self.cpus.remove(cpu);
        }
        for gpu in gpus {
            self.gpus.remove(gpu);
        }
        self.used_mem_mb += u64::from(mem_mb);
    }

    /// Free memory when `used_mem_mb` is in use.
    fn free_mem_mb(&self, used_mem_mb: u64) -> u64 {
        u64::from(self.limits.total_mem_mb).saturating_sub(used_mem_mb)
    }

    /// Where `job` would run now, or `None` if it does not fit.
    fn fit(&self, job: &QueuedJob) -> Option<Placement> {
        if u64::from(job.mem_mb) > self.free_mem_mb(self.used_mem_mb) {
            return None;
        }
        let req = Request {
            cpus: job.cpus,
            gpus: job.gpus,
        };
        place(self.topology, &self.cpus, &self.gpus, req)
    }
}

/// Resources a job gives back `after_sec` seconds from now.
struct Release<'a> {
    after_sec: f64,
    cpus: &'a [u32],
    gpus: &'a [u32],
    mem_mb: u32,
}

/// Expected releases: `cancelling` jobs at once, others at their walltime; jobs without
/// walltime never.
///
/// Jobs started earlier in the plan run for their full walltime.
fn releases<'a>(
    input: &PlanInput<'a>,
    started: &'a [(&'a QueuedJob, Placement)],
) -> Vec<Release<'a>> {
    let running = input.running.iter().filter_map(|job| {
        let after_sec = if job.cancelling {
            0.0
        } else {
            let walltime = f64::from(job.walltime_sec?);
            match job.started_at {
                Some(at) => (walltime - input.now.duration_since(at).as_secs_f64()).max(0.0),
                None => walltime,
            }
        };
        Some(Release {
            after_sec,
            cpus: &job.cpus,
            gpus: &job.gpus,
            mem_mb: job.mem_mb,
        })
    });
    let new = started.iter().filter_map(|(job, placement)| {
        Some(Release {
            after_sec: f64::from(job.walltime_sec?),
            cpus: &placement.cpus,
            gpus: &placement.gpus,
            mem_mb: job.mem_mb,
        })
    });
    running.chain(new).collect()
}

/// Seconds until `head` fits by CPU, GPU and memory counts, or `None` if `releases` never
/// make room.
///
/// GPU contiguity is ignored, so the window never ends after the head could really start.
fn backfill_window(
    head: &QueuedJob,
    pool: &Pool<'_>,
    mut releases: Vec<Release<'_>>,
) -> Option<f64> {
    releases.sort_by(|a, b| a.after_sec.total_cmp(&b.after_sec));
    let limits = pool.limits;
    let mut cpus = pool.cpus.clone();
    let mut gpus = pool.gpus.clone();
    let mut used_mem_mb = pool.used_mem_mb;
    releases.into_iter().find_map(|release| {
        cpus.extend(
            release
                .cpus
                .iter()
                .filter(|cpu| limits.cpu_ids.contains(cpu)),
        );
        gpus.extend(
            release
                .gpus
                .iter()
                .filter(|gpu| limits.gpu_ids.contains(gpu)),
        );
        used_mem_mb = used_mem_mb.saturating_sub(u64::from(release.mem_mb));
        let fits = head.cpus as usize <= cpus.len()
            && head.gpus as usize <= gpus.len()
            && u64::from(head.mem_mb) <= pool.free_mem_mb(used_mem_mb);
        fits.then_some(release.after_sec)
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fmt::Write as _;

    use jiff::{SignedDuration, Timestamp};
    use rstest::rstest;

    use super::*;
    use crate::topology::Topology;

    fn now() -> Timestamp {
        "2026-12-05T00:00:00Z".parse().unwrap()
    }

    /// `secs` seconds before [`now`].
    fn ago(secs: i64) -> Timestamp {
        now() - SignedDuration::from_secs(secs)
    }

    fn hours_ago(hours: i64) -> Timestamp {
        now() - SignedDuration::from_hours(hours)
    }

    /// `name` itself when it is a job ID, otherwise its bytes in hex padded with zeros.
    fn id(name: &str) -> JobId {
        name.parse().unwrap_or_else(|_| {
            let mut hex = name.bytes().fold(String::new(), |mut hex, byte| {
                write!(hex, "{byte:02x}").unwrap();
                hex
            });
            while hex.len() < 12 {
                hex.push('0');
            }
            hex.parse().unwrap()
        })
    }

    fn limits(total_cpus: u32, gpu_ids: &[u32], total_mem_mb: u32) -> Limits {
        Limits::node(total_cpus, gpu_ids.to_vec(), total_mem_mb, None)
    }

    /// One node without SMT holding exactly the IDs of `limits`.
    fn flat(limits: &Limits) -> Topology {
        let end = limits.cpu_ids.last().map_or(0, |&cpu| cpu + 1);
        let gpus: BTreeSet<u32> = limits.gpu_ids.iter().copied().collect();
        Topology::flat(end, &limits.gpu_ids).restricted(&limits.cpu_ids, &gpus)
    }

    /// A running job without walltime that started at [`now`].
    fn running_job(name: &str, cpus: &[u32], gpus: &[u32], mem_mb: u32) -> RunningJob {
        RunningJob {
            id: id(name),
            cpus: cpus.to_vec(),
            gpus: gpus.to_vec(),
            mem_mb,
            walltime_sec: None,
            started_at: Some(now()),
            cancelling: false,
        }
    }

    /// A queued job at priority 50 without walltime, submitted at [`now`].
    fn queued_job(name: &str, cpus: u32, gpus: u32, mem_mb: u32) -> QueuedJob {
        QueuedJob {
            id: id(name),
            cpus,
            gpus,
            mem_mb,
            walltime_sec: None,
            priority: 50,
            submitted_at: now(),
        }
    }

    fn input<'a>(
        limits: &'a Limits,
        topology: &'a Topology,
        running: &'a [RunningJob],
        queued: &'a [QueuedJob],
    ) -> PlanInput<'a> {
        PlanInput {
            now: now(),
            limits,
            topology,
            running,
            queued,
            slots: 64,
            aging_factor: AGING_FACTOR,
        }
    }

    /// Plans on a flat topology matching `limits`, with `max_workers` counting `running`.
    fn plan_on(
        limits: &Limits,
        running: &[RunningJob],
        queued: &[QueuedJob],
        max_workers: usize,
    ) -> Plan {
        let topology = flat(limits);
        plan(&PlanInput {
            slots: max_workers.saturating_sub(running.len()),
            ..input(limits, &topology, running, queued)
        })
    }

    fn start(name: &str, cpus: &[u32], gpus: &[u32]) -> Start {
        Start {
            id: id(name),
            cpus: cpus.to_vec(),
            gpus: gpus.to_vec(),
        }
    }

    #[test]
    fn running_job_on_unmanaged_ids_is_tolerated() {
        // GPU 設定を [0, 1] から [0] に縮めたあと。実行中ジョブは GPU 1 と CPU 6,7 を使っている。
        let limits = Limits::node(4, vec![0], 8192, None);
        let running = [running_job("aaaaaaaaaaaa", &[6, 7], &[1], 1024)];
        let queued = [queued_job("bbbbbbbbbbbb", 2, 1, 1024)];
        let plan = plan(&input(&limits, &Topology::flat(4, &[0]), &running, &queued));
        assert_eq!(
            plan.starts,
            vec![Start {
                id: id("bbbbbbbbbbbb"),
                cpus: vec![0, 1],
                gpus: vec![0]
            }]
        );
    }

    #[test]
    fn plan_uses_only_the_cpu_ids_of_the_limits() {
        let limits = Limits {
            cpu_ids: (24..48).collect(),
            gpu_ids: vec![2, 3],
            total_mem_mb: 8192,
            max_walltime_sec: None,
        };
        let topology =
            Topology::flat(48, &[0, 1, 2, 3]).restricted(&limits.cpu_ids, &[2, 3].into());
        let queued = [queued_job("aaaaaaaaaaaa", 2, 1, 1024)];
        let plan = plan(&input(&limits, &topology, &[], &queued));
        assert_eq!(plan.starts, vec![start("aaaaaaaaaaaa", &[24, 25], &[2])]);
    }

    #[test]
    fn empty_limits_start_nothing_and_report_the_job() {
        let limits = Limits {
            cpu_ids: BTreeSet::new(),
            gpu_ids: vec![],
            total_mem_mb: 0,
            max_walltime_sec: None,
        };
        let topology = Topology::flat(4, &[0]).restricted(&BTreeSet::new(), &BTreeSet::new());
        let queued = [queued_job("aaaaaaaaaaaa", 1, 0, 1)];
        let plan = plan(&input(&limits, &topology, &[], &queued));
        assert_eq!(plan.starts, vec![]);
        assert_eq!(plan.unsatisfiable, vec![id("aaaaaaaaaaaa")]);
    }

    #[test]
    fn slots_cap_the_starts_without_counting_running_jobs() {
        let limits = Limits::node(8, vec![], 8192, None);
        let topology = Topology::flat(8, &[]);
        let running = [
            running_job("r1", &[0], &[], 512),
            running_job("r2", &[1], &[], 512),
            running_job("r3", &[2], &[], 512),
        ];
        let queued = [queued_job("a", 1, 0, 512), queued_job("b", 1, 0, 512)];
        let plan = plan(&PlanInput {
            slots: 1,
            ..input(&limits, &topology, &running, &queued)
        });
        assert_eq!(plan.starts, vec![start("a", &[3], &[])]);
    }

    mod effective_priority_tests {
        use super::*;

        #[test]
        fn returns_base_priority_when_no_wait() {
            assert_eq!(effective_priority(50, now(), now(), 5.0), 50.0);
        }

        #[test]
        fn priority_increases_with_wait_time() {
            assert_eq!(effective_priority(50, hours_ago(1), now(), 5.0), 55.0);
        }

        #[test]
        fn priority_capped_at_100() {
            assert_eq!(effective_priority(50, hours_ago(1000), now(), 100.0), 100.0);
        }

        #[test]
        fn higher_aging_factor_gives_higher_priority() {
            let slow = effective_priority(50, hours_ago(2), now(), 1.0);
            let fast = effective_priority(50, hours_ago(2), now(), 10.0);
            assert!(fast > slow);
        }

        #[test]
        fn linear_growth_not_quadratic() {
            assert_eq!(effective_priority(0, hours_ago(1), now(), 5.0), 5.0);
            assert_eq!(effective_priority(0, hours_ago(2), now(), 5.0), 10.0);
        }

        #[test]
        fn multiple_calls_do_not_compound() {
            let first = effective_priority(50, hours_ago(1), now(), 5.0);
            let second = effective_priority(50, hours_ago(1), now(), 5.0);
            assert_eq!(first, second);
        }
    }

    mod estimate_backfill_window {
        use super::*;

        /// Backfill window of `head` with nothing started yet in the plan.
        fn window(limits: &Limits, running: &[RunningJob], head: &QueuedJob) -> Option<f64> {
            let topology = flat(limits);
            let input = input(limits, &topology, running, &[]);
            backfill_window(head, &Pool::new(&input), releases(&input, &[]))
        }

        #[test]
        fn returns_none_when_no_running_jobs() {
            let head = queued_job("head", 8, 0, 512);
            assert_eq!(window(&limits(8, &[], 65536), &[], &head), None);
        }

        #[test]
        fn returns_none_when_running_jobs_have_no_walltime() {
            let running = [running_job("r", &[0, 1, 2, 3], &[], 512)];
            let head = queued_job("head", 4, 0, 512);
            assert_eq!(window(&limits(4, &[], 65536), &running, &head), None);
        }

        #[test]
        fn returns_remaining_walltime_of_blocking_job() {
            let running = [RunningJob {
                walltime_sec: Some(3600),
                started_at: Some(ago(600)),
                ..running_job("r", &[0, 1, 2, 3], &[], 512)
            }];
            let head = queued_job("head", 4, 0, 512);
            assert_eq!(
                window(&limits(4, &[], 65536), &running, &head),
                Some(3000.0)
            );
        }

        #[test]
        fn uses_earliest_sufficient_release() {
            let running = [
                RunningJob {
                    walltime_sec: Some(1000),
                    ..running_job("r1", &[0], &[], 512)
                },
                RunningJob {
                    walltime_sec: Some(2000),
                    ..running_job("r2", &[1], &[], 512)
                },
            ];
            let head = queued_job("head", 2, 0, 512);
            assert_eq!(
                window(&limits(2, &[], 65536), &running, &head),
                Some(2000.0)
            );
        }

        #[test]
        fn cancelling_job_counts_as_immediate_release() {
            let running = [RunningJob {
                cancelling: true,
                ..running_job("r", &[0], &[0, 1], 512)
            }];
            let head = queued_job("head", 1, 2, 512);
            assert_eq!(
                window(&limits(16, &[0, 1], 65536), &running, &head),
                Some(0.0)
            );
        }

        #[test]
        fn unstarted_running_job_counts_with_full_walltime() {
            let running = [RunningJob {
                walltime_sec: Some(600),
                started_at: None,
                ..running_job("r", &[0], &[0, 1], 512)
            }];
            let head = queued_job("head", 1, 2, 512);
            assert_eq!(
                window(&limits(16, &[0, 1], 65536), &running, &head),
                Some(600.0)
            );
        }

        #[test]
        fn releases_of_unmanaged_ids_are_not_counted() {
            let running = [
                RunningJob {
                    walltime_sec: Some(100),
                    ..running_job("old", &[6, 7], &[1], 512)
                },
                running_job("r", &[0, 1], &[0], 512),
            ];
            let limits = limits(4, &[0], 65536);
            assert_eq!(
                window(&limits, &running, &queued_job("cpus", 4, 0, 512)),
                None
            );
            assert_eq!(
                window(&limits, &running, &queued_job("gpu", 1, 1, 512)),
                None
            );
        }
    }

    mod find_backfill_jobs {
        use super::*;

        /// IDs started behind a 16-CPU head that a job on CPUs 0-7 blocks for 1000 s.
        ///
        /// Jobs of at most 900 s backfill on the 8 free CPUs.
        fn backfilled(candidates: &[QueuedJob], max_workers: usize) -> Vec<JobId> {
            let cpus: Vec<u32> = (0..8).collect();
            let running = [RunningJob {
                walltime_sec: Some(1000),
                ..running_job("r", &cpus, &[], 512)
            }];
            let mut queued = vec![QueuedJob {
                priority: 90,
                ..queued_job("head", 16, 0, 512)
            }];
            queued.extend_from_slice(candidates);
            plan_on(&limits(16, &[], 65536), &running, &queued, max_workers)
                .starts
                .into_iter()
                .map(|start| start.id)
                .collect()
        }

        fn candidate(name: &str, walltime_sec: Option<u32>) -> QueuedJob {
            QueuedJob {
                walltime_sec,
                ..queued_job(name, 1, 0, 512)
            }
        }

        #[test]
        fn job_with_walltime_within_window_is_selected() {
            assert_eq!(
                backfilled(&[candidate("bf", Some(600))], 10),
                vec![id("bf")]
            );
        }

        #[test]
        fn walltime_at_window_margin_is_selected() {
            assert_eq!(
                backfilled(&[candidate("bf", Some(900))], 10),
                vec![id("bf")]
            );
        }

        #[test]
        fn job_without_walltime_is_excluded() {
            assert_eq!(backfilled(&[candidate("bf", None)], 10), vec![]);
        }

        #[test]
        fn job_exceeding_window_is_excluded() {
            assert_eq!(backfilled(&[candidate("bf", Some(950))], 10), vec![]);
        }

        #[test]
        fn slots_remaining_limits_results() {
            let jobs = ["j1", "j2", "j3", "j4", "j5"].map(|name| candidate(name, Some(300)));
            assert_eq!(backfilled(&jobs, 3), vec![id("j1"), id("j2")]);
        }

        #[test]
        fn multiple_eligible_jobs_all_selected() {
            let jobs = [
                candidate("j1", Some(100)),
                candidate("j2", Some(200)),
                candidate("j3", Some(300)),
            ];
            assert_eq!(backfilled(&jobs, 10), vec![id("j1"), id("j2"), id("j3")]);
        }

        #[test]
        fn find_backfill_jobs_without_slot_limit() {
            let mut jobs: Vec<QueuedJob> = ["j1", "j2", "j3", "j4", "j5"]
                .map(|name| candidate(name, Some(300)))
                .to_vec();
            jobs.push(candidate("past", Some(950)));
            assert_eq!(
                backfilled(&jobs, 64),
                ["j1", "j2", "j3", "j4", "j5"].map(id).to_vec()
            );
        }
    }

    mod tick_allocation {
        use super::*;

        #[test]
        fn same_tick_cpu_allocations_are_disjoint() {
            let queued = [queued_job("a", 2, 0, 512), queued_job("b", 2, 0, 512)];
            let plan = plan_on(&limits(4, &[], 4096), &[], &queued, 2);
            assert_eq!(
                plan.starts,
                vec![start("a", &[0, 1], &[]), start("b", &[2, 3], &[])]
            );
        }

        #[test]
        fn same_tick_gpu_allocations_are_disjoint() {
            let queued = [queued_job("a", 1, 1, 512), queued_job("b", 1, 1, 512)];
            let plan = plan_on(&limits(2, &[0, 1], 4096), &[], &queued, 2);
            assert_eq!(
                plan.starts,
                vec![start("a", &[0], &[0]), start("b", &[1], &[1])]
            );
        }

        #[test]
        fn gpu_allocations_use_configured_device_ids() {
            let queued = [queued_job("job", 1, 2, 512)];
            let plan = plan_on(&limits(1, &[4, 5], 4096), &[], &queued, 1);
            assert_eq!(plan.starts, vec![start("job", &[0], &[4, 5])]);
        }

        #[test]
        fn launched_job_is_in_starts() {
            let queued = [queued_job("job", 1, 0, 512)];
            let plan = plan_on(&limits(1, &[], 1024), &[], &queued, 1);
            assert_eq!(plan.starts, vec![start("job", &[0], &[])]);
        }

        #[test]
        fn running_reservation_prevents_second_tick_relaunch() {
            let limits = limits(1, &[], 1024);
            let first = plan_on(&limits, &[], &[queued_job("job", 1, 0, 512)], 2);
            assert_eq!(first.starts, vec![start("job", &[0], &[])]);

            let running = [running_job("job", &[0], &[], 512)];
            let second = plan_on(&limits, &running, &[queued_job("other", 1, 0, 512)], 2);
            assert_eq!(second.starts, vec![]);
        }
    }

    mod contiguous_gpu_allocation {
        use super::*;

        fn gpu_limits(gpu_ids: &[u32]) -> Limits {
            limits(16, gpu_ids, 65536)
        }

        /// A running job on CPU 0 and `gpus` with a 3600 s walltime.
        fn holder(gpus: &[u32]) -> RunningJob {
            RunningJob {
                walltime_sec: Some(3600),
                ..running_job("x", &[0], gpus, 512)
            }
        }

        fn gpu_job(name: &str, gpus: u32, priority: u8, walltime_sec: Option<u32>) -> QueuedJob {
            QueuedJob {
                walltime_sec,
                priority,
                ..queued_job(name, 1, gpus, 512)
            }
        }

        #[test]
        fn multi_gpu_job_gets_contiguous_block_when_fragmented() {
            let plan = plan_on(
                &gpu_limits(&[0, 1, 2, 3]),
                &[holder(&[1])],
                &[gpu_job("job", 2, 50, None)],
                10,
            );
            assert_eq!(plan.starts, vec![start("job", &[1], &[2, 3])]);
        }

        #[test]
        fn multi_gpu_job_waits_without_contiguous_block() {
            let running = [
                running_job("x", &[0], &[1], 512),
                running_job("y", &[1], &[2], 512),
            ];
            let queued = [
                gpu_job("wide", 2, 90, None),
                gpu_job("narrow", 1, 10, Some(60)),
            ];
            let plan = plan_on(&gpu_limits(&[0, 1, 2, 3]), &running, &queued, 10);
            assert_eq!(plan.starts, vec![]);
        }

        #[test]
        fn stale_free_set_regression() {
            let queued = [
                gpu_job("first", 2, 90, None),
                gpu_job("second", 2, 80, None),
                gpu_job("third", 2, 70, None),
            ];
            let gpu_ids: Vec<u32> = (0..8).collect();
            let plan = plan_on(&gpu_limits(&gpu_ids), &[holder(&[3, 4])], &queued, 10);
            assert_eq!(
                plan.starts,
                vec![
                    start("first", &[1], &[0, 1]),
                    start("second", &[2], &[5, 6])
                ]
            );
        }

        #[test]
        fn same_tick_double_gpu_jobs_get_disjoint_blocks() {
            let queued = [
                gpu_job("first", 2, 90, None),
                gpu_job("second", 2, 80, None),
            ];
            let plan = plan_on(&gpu_limits(&[0, 1, 2, 3]), &[], &queued, 10);
            assert_eq!(
                plan.starts,
                vec![
                    start("first", &[0], &[0, 1]),
                    start("second", &[1], &[2, 3])
                ]
            );
        }

        #[test]
        fn cancelling_job_gpus_are_occupied() {
            let running = [RunningJob {
                cancelling: true,
                ..holder(&[0, 1])
            }];
            let plan = plan_on(
                &gpu_limits(&[0, 1, 2, 3]),
                &running,
                &[gpu_job("job", 2, 50, None)],
                10,
            );
            assert_eq!(plan.starts, vec![start("job", &[1], &[2, 3])]);
        }

        #[test]
        fn cpu_only_job_starts_when_all_gpus_busy() {
            let plan = plan_on(
                &gpu_limits(&[0, 1]),
                &[holder(&[0, 1])],
                &[gpu_job("job", 0, 50, None)],
                10,
            );
            assert_eq!(plan.starts, vec![start("job", &[1], &[])]);
        }

        #[test]
        fn single_gpu_job_prefers_isolated_gpu() {
            let plan = plan_on(
                &gpu_limits(&[0, 1, 2, 3]),
                &[holder(&[2])],
                &[gpu_job("job", 1, 50, None)],
                10,
            );
            assert_eq!(plan.starts, vec![start("job", &[1], &[3])]);
        }

        #[test]
        fn unsorted_configured_ids() {
            let plan = plan_on(
                &gpu_limits(&[3, 2, 1, 0]),
                &[],
                &[gpu_job("job", 2, 50, None)],
                10,
            );
            assert_eq!(plan.starts, vec![start("job", &[0], &[0, 1])]);
        }

        #[test]
        fn backfill_jobs_get_disjoint_contiguous_blocks() {
            let gpu_ids: Vec<u32> = (0..6).collect();
            let running = [RunningJob {
                walltime_sec: Some(120),
                ..running_job("x", &[0, 1], &[1], 512)
            }];
            let queued = [
                QueuedJob {
                    priority: 90,
                    ..queued_job("head", 4, 0, 512)
                },
                gpu_job("a", 2, 50, Some(100)),
                gpu_job("b", 2, 40, Some(100)),
            ];
            let plan = plan_on(&limits(4, &gpu_ids, 65536), &running, &queued, 10);
            assert_eq!(
                plan.starts,
                vec![start("a", &[2], &[2, 3]), start("b", &[3], &[4, 5])]
            );
        }

        #[test]
        fn same_tick_launch_shortens_the_backfill_window() {
            let gpu_ids: Vec<u32> = (0..6).collect();
            let running = [RunningJob {
                walltime_sec: Some(1000),
                ..running_job("x", &[0], &[1], 512)
            }];
            let queued = [
                gpu_job("j", 2, 90, Some(100)),
                gpu_job("h", 3, 80, None),
                gpu_job("b", 2, 70, Some(800)),
            ];
            let plan = plan_on(&gpu_limits(&gpu_ids), &running, &queued, 10);
            assert_eq!(plan.starts, vec![start("j", &[1], &[2, 3])]);
        }
    }

    mod unsatisfiable_jobs {
        use super::*;

        fn wide_and_narrow() -> [QueuedJob; 2] {
            [
                QueuedJob {
                    priority: 90,
                    ..queued_job("wide", 1, 2, 512)
                },
                QueuedJob {
                    priority: 10,
                    ..queued_job("narrow", 1, 1, 512)
                },
            ]
        }

        #[test]
        fn unsatisfiable_gpu_job_is_skipped() {
            let limits = limits(16, &[0, 2, 5], 65536);
            let [wide, narrow] = wide_and_narrow();
            let first = plan_on(&limits, &[], &[wide.clone(), narrow], 10);
            assert_eq!(first.starts, vec![start("narrow", &[0], &[0])]);
            assert_eq!(first.unsatisfiable, vec![id("wide")]);

            let running = [running_job("narrow", &[0], &[0], 512)];
            let second = plan_on(&limits, &running, &[wide], 10);
            assert_eq!(second.starts, vec![]);
            assert_eq!(second.unsatisfiable, vec![id("wide")]);
        }

        #[test]
        fn skipped_job_runs_after_configuration_change() {
            let [wide, narrow] = wide_and_narrow();
            let first = plan_on(
                &limits(16, &[0, 2, 5], 65536),
                &[],
                &[wide.clone(), narrow],
                10,
            );
            assert_eq!(first.starts, vec![start("narrow", &[0], &[0])]);

            let running = [running_job("narrow", &[0], &[0], 512)];
            let second = plan_on(&limits(16, &[0, 1, 2], 65536), &running, &[wide], 10);
            assert_eq!(second.starts, vec![start("wide", &[1], &[1, 2])]);
            assert_eq!(second.unsatisfiable, vec![]);
        }

        #[test]
        fn warning_repeats_when_job_becomes_unsatisfiable_again() {
            let wide = queued_job("wide", 1, 2, 512);
            assert!(!is_satisfiable(&wide, &limits(16, &[0, 2, 5], 65536)));
            assert!(is_satisfiable(&wide, &limits(16, &[0, 1, 2], 65536)));
            assert!(!is_satisfiable(&wide, &limits(16, &[0, 2, 5], 65536)));
        }

        #[test]
        fn unsatisfiable_cpu_and_memory_jobs_are_skipped() {
            let queued = [
                QueuedJob {
                    priority: 90,
                    ..queued_job("cpus", 4, 0, 512)
                },
                QueuedJob {
                    priority: 80,
                    ..queued_job("mem", 1, 0, 8192)
                },
                QueuedJob {
                    priority: 10,
                    ..queued_job("fits", 1, 0, 512)
                },
            ];
            let plan = plan_on(&limits(2, &[], 4096), &[], &queued, 10);
            assert_eq!(plan.starts, vec![start("fits", &[0], &[])]);
            assert_eq!(plan.unsatisfiable, vec![id("cpus"), id("mem")]);
        }

        #[test]
        fn more_gpus_than_configured_is_unsatisfiable() {
            let queued = [
                QueuedJob {
                    priority: 90,
                    ..queued_job("wide", 1, 2, 512)
                },
                QueuedJob {
                    priority: 10,
                    ..queued_job("cpu", 1, 0, 512)
                },
            ];
            let plan = plan_on(&limits(16, &[0], 65536), &[], &queued, 10);
            assert_eq!(plan.starts, vec![start("cpu", &[0], &[])]);
            assert_eq!(plan.unsatisfiable, vec![id("wide")]);
        }
    }

    mod backfill_with_gpu_blocks {
        use super::*;

        /// GPUs 0-3 with x on GPU 1 and y on GPU 2, then the 2-GPU head and `candidates`.
        ///
        /// x runs for `x_walltime_sec`, y has no walltime, so only 0 and 3 are free.
        fn behind_blocked_head(
            x_walltime_sec: Option<u32>,
            candidates: &[QueuedJob],
            max_workers: usize,
        ) -> Plan {
            let running = [
                RunningJob {
                    walltime_sec: x_walltime_sec,
                    ..running_job("x", &[0], &[1], 512)
                },
                running_job("y", &[1], &[2], 512),
            ];
            let mut queued = vec![QueuedJob {
                priority: 90,
                ..queued_job("head", 1, 2, 512)
            }];
            queued.extend_from_slice(candidates);
            plan_on(
                &limits(16, &[0, 1, 2, 3], 65536),
                &running,
                &queued,
                max_workers,
            )
        }

        fn candidate(name: &str, gpus: u32, priority: u8, walltime_sec: u32) -> QueuedJob {
            QueuedJob {
                priority,
                walltime_sec: Some(walltime_sec),
                ..queued_job(name, 1, gpus, 512)
            }
        }

        #[test]
        fn backfill_respects_contiguity_and_window() {
            let candidates = [
                candidate("b1", 1, 50, 800),
                candidate("b2", 1, 47, 1000),
                candidate("b3", 1, 45, 800),
            ];
            let plan = behind_blocked_head(Some(1000), &candidates, 10);
            assert_eq!(
                plan.starts,
                vec![start("b1", &[2], &[0]), start("b3", &[3], &[3])]
            );
        }

        #[test]
        fn no_backfill_when_reservation_unknown() {
            let candidates = [
                candidate("b1", 1, 50, 800),
                candidate("b3", 1, 45, 800),
                candidate("b2", 1, 40, 1000),
            ];
            let plan = behind_blocked_head(None, &candidates, 10);
            assert_eq!(plan.starts, vec![]);
        }

        #[test]
        fn unfit_backfill_candidate_does_not_consume_slot() {
            let candidates = [candidate("c1", 2, 60, 100), candidate("c2", 1, 50, 100)];
            let plan = behind_blocked_head(Some(1000), &candidates, 3);
            assert_eq!(plan.starts, vec![start("c2", &[2], &[0])]);
        }

        #[test]
        fn backfill_stops_at_worker_slot_limit() {
            let candidates = [candidate("d1", 1, 60, 100), candidate("d2", 1, 50, 100)];
            let plan = behind_blocked_head(Some(1000), &candidates, 3);
            assert_eq!(plan.starts, vec![start("d1", &[2], &[0])]);
        }
    }

    mod scheduler_aging_factor {
        use super::*;

        #[test]
        fn default_aging_factor() {
            assert_eq!(AGING_FACTOR, 5.0);
        }

        #[test]
        fn custom_aging_factor() {
            let limits = limits(1, &[], 4096);
            let topology = Topology::flat(1, &[]);
            let queued = [
                QueuedJob {
                    priority: 20,
                    submitted_at: hours_ago(10),
                    ..queued_job("old", 1, 0, 512)
                },
                QueuedJob {
                    priority: 80,
                    ..queued_job("new", 1, 0, 512)
                },
            ];
            let first_started = |aging_factor| {
                let plan = plan(&PlanInput {
                    aging_factor,
                    ..input(&limits, &topology, &[], &queued)
                });
                plan.starts
                    .into_iter()
                    .map(|start| start.id)
                    .collect::<Vec<_>>()
            };
            assert_eq!(first_started(5.0), vec![id("new")]);
            assert_eq!(first_started(10.0), vec![id("old")]);
        }
    }

    mod aging_integration {
        use super::*;

        #[test]
        fn aged_job_sorts_above_newer_high_priority_job() {
            let queued = [
                QueuedJob {
                    priority: 80,
                    ..queued_job("new", 1, 0, 512)
                },
                QueuedJob {
                    priority: 20,
                    submitted_at: hours_ago(24),
                    ..queued_job("old", 1, 0, 512)
                },
            ];
            let plan = plan_on(&limits(1, &[], 4096), &[], &queued, 10);
            assert_eq!(plan.starts, vec![start("old", &[0], &[])]);
        }
    }

    mod easy_backfill_single_reservation {
        use super::*;

        #[test]
        fn breaks_at_first_blocked_head_when_reservation_unknown() {
            let running = [
                running_job("r1", &[0, 1, 2], &[], 512),
                RunningJob {
                    walltime_sec: Some(60),
                    ..running_job("r2", &[3], &[], 512)
                },
            ];
            let queued = [
                QueuedJob {
                    priority: 90,
                    ..queued_job("head0", 4, 0, 512)
                },
                QueuedJob {
                    priority: 70,
                    ..queued_job("head1", 3, 0, 512)
                },
                QueuedJob {
                    priority: 60,
                    walltime_sec: Some(50),
                    ..queued_job("bf", 2, 0, 512)
                },
            ];
            let plan = plan_on(&limits(6, &[], 65536), &running, &queued, 10);
            assert_eq!(plan.starts, vec![]);
        }

        #[test]
        fn backfill_is_launched_when_head_has_estimable_window() {
            let running = [RunningJob {
                walltime_sec: Some(120),
                ..running_job("r", &[0, 1], &[], 512)
            }];
            let queued = [
                QueuedJob {
                    priority: 90,
                    ..queued_job("head0", 4, 0, 512)
                },
                QueuedJob {
                    priority: 50,
                    walltime_sec: Some(100),
                    ..queued_job("bf", 2, 0, 512)
                },
            ];
            let plan = plan_on(&limits(4, &[], 65536), &running, &queued, 10);
            assert_eq!(plan.starts, vec![start("bf", &[2, 3], &[])]);
        }
    }

    mod fetch_queued_ordering {
        use super::*;

        #[test]
        fn higher_priority_first() {
            let queued = [
                QueuedJob {
                    priority: 20,
                    ..queued_job("low", 1, 0, 512)
                },
                QueuedJob {
                    priority: 80,
                    ..queued_job("high", 1, 0, 512)
                },
            ];
            let plan = plan_on(&limits(1, &[], 4096), &[], &queued, 10);
            assert_eq!(plan.starts, vec![start("high", &[0], &[])]);
        }

        #[test]
        fn same_priority_earlier_submission_first() {
            let limits = limits(1, &[], 4096);
            let topology = Topology::flat(1, &[]);
            let queued = [
                QueuedJob {
                    submitted_at: "2025-01-02T00:00:00Z".parse().unwrap(),
                    ..queued_job("late", 1, 0, 512)
                },
                QueuedJob {
                    submitted_at: "2025-01-01T00:00:00Z".parse().unwrap(),
                    ..queued_job("early", 1, 0, 512)
                },
            ];
            let plan = plan(&PlanInput {
                aging_factor: 0.0,
                ..input(&limits, &topology, &[], &queued)
            });
            assert_eq!(plan.starts, vec![start("early", &[0], &[])]);
        }

        #[test]
        fn equal_effective_priority_and_submission_falls_back_to_base_priority() {
            let queued = [
                QueuedJob {
                    priority: 20,
                    submitted_at: hours_ago(1000),
                    ..queued_job("low", 1, 0, 512)
                },
                QueuedJob {
                    priority: 80,
                    submitted_at: hours_ago(1000),
                    ..queued_job("high", 1, 0, 512)
                },
            ];
            let plan = plan_on(&limits(1, &[], 4096), &[], &queued, 10);
            assert_eq!(plan.starts, vec![start("high", &[0], &[])]);
        }
    }

    /// Situations the Python resource-pool counter tests described.
    mod resource_usage {
        use super::*;

        #[test]
        fn idle_node_offers_all_resources() {
            let queued = [queued_job("job", 8, 2, 16384)];
            let plan = plan_on(&limits(8, &[0, 1], 16384), &[], &queued, 10);
            let cpus: Vec<u32> = (0..8).collect();
            assert_eq!(plan.starts, vec![start("job", &cpus, &[0, 1])]);
        }

        /// A job holds CPU 0, GPU 0 and 4096 of 8192 MB; `cpus`/`gpus`/`mem_mb` are requested.
        #[rstest]
        #[case::fits_exactly(3, 1, 4096, true)]
        #[case::too_many_cpus(4, 0, 512, false)]
        #[case::too_many_gpus(1, 2, 512, false)]
        #[case::too_much_memory(1, 0, 4097, false)]
        fn starts_only_when_every_resource_is_free(
            #[case] cpus: u32,
            #[case] gpus: u32,
            #[case] mem_mb: u32,
            #[case] started: bool,
        ) {
            let running = [running_job("r", &[0], &[0], 4096)];
            let queued = [queued_job("job", cpus, gpus, mem_mb)];
            let plan = plan_on(&limits(4, &[0, 1], 8192), &running, &queued, 10);
            assert_eq!(!plan.starts.is_empty(), started);
        }

        #[test]
        fn same_plan_starts_use_up_cpus() {
            let queued = [queued_job("a", 3, 0, 512), queued_job("b", 2, 0, 512)];
            let plan = plan_on(&limits(4, &[], 8192), &[], &queued, 10);
            assert_eq!(plan.starts, vec![start("a", &[0, 1, 2], &[])]);
        }

        #[test]
        fn same_plan_starts_use_up_memory() {
            let queued = [queued_job("a", 1, 0, 6144), queued_job("b", 1, 0, 4096)];
            let plan = plan_on(&limits(4, &[], 8192), &[], &queued, 10);
            assert_eq!(plan.starts, vec![start("a", &[0], &[])]);
        }

        #[test]
        fn finished_job_frees_its_resources() {
            let limits = limits(4, &[0, 1], 8192);
            let queued = [queued_job("b", 4, 2, 8192)];
            let running = [running_job("a", &[0, 1, 2, 3], &[0, 1], 8192)];
            assert_eq!(plan_on(&limits, &running, &queued, 10).starts, vec![]);
            assert_eq!(
                plan_on(&limits, &[], &queued, 10).starts,
                vec![start("b", &[0, 1, 2, 3], &[0, 1])]
            );
        }

        #[test]
        fn running_job_ids_are_not_offered() {
            let running = [running_job("r", &[3, 1], &[], 512)];
            let queued = [queued_job("job", 2, 0, 512)];
            let plan = plan_on(&limits(4, &[], 8192), &running, &queued, 10);
            assert_eq!(plan.starts, vec![start("job", &[0, 2], &[])]);
        }
    }

    mod properties {
        use std::ops::Range;

        use proptest::collection::vec;
        use proptest::option;
        use proptest::prelude::*;
        use proptest::sample::subsequence;

        use super::*;

        fn numbered(index: usize) -> JobId {
            format!("{index:012x}").parse().unwrap()
        }

        /// Up to `max` distinct IDs from `range`.
        fn some_ids(range: Range<u32>, max: usize) -> impl Strategy<Value = Vec<u32>> {
            subsequence(range.collect::<Vec<_>>(), 0..=max)
        }

        fn any_limits() -> impl Strategy<Value = Limits> {
            (0u32..12, some_ids(0..6, 6), 0u32..8192).prop_map(
                |(total_cpus, gpu_ids, total_mem_mb)| {
                    Limits::node(total_cpus, gpu_ids, total_mem_mb, None)
                },
            )
        }

        /// Running jobs whose IDs may overlap each other or lie outside the limits.
        fn any_running() -> impl Strategy<Value = Vec<RunningJob>> {
            let job = (
                some_ids(0..16, 4),
                some_ids(0..8, 3),
                0u32..4096,
                option::of(0u32..2000),
                option::of(-100i64..4000),
                any::<bool>(),
            );
            vec(job, 0..4).prop_map(|jobs| {
                jobs.into_iter()
                    .enumerate()
                    .map(
                        |(index, (cpus, gpus, mem_mb, walltime_sec, started, cancelling))| {
                            RunningJob {
                                id: numbered(index),
                                cpus,
                                gpus,
                                mem_mb,
                                walltime_sec,
                                started_at: started.map(ago),
                                cancelling,
                            }
                        },
                    )
                    .collect()
            })
        }

        fn any_queued() -> impl Strategy<Value = Vec<QueuedJob>> {
            let job = (
                0u32..6,
                0u32..4,
                0u32..4096,
                option::of(0u32..3000),
                0u8..=100,
                0i64..100_000,
            );
            vec(job, 0..8).prop_map(|jobs| {
                jobs.into_iter()
                    .enumerate()
                    .map(
                        |(index, (cpus, gpus, mem_mb, walltime_sec, priority, waited))| QueuedJob {
                            id: numbered(100 + index),
                            cpus,
                            gpus,
                            mem_mb,
                            walltime_sec,
                            priority,
                            submitted_at: ago(waited),
                        },
                    )
                    .collect()
            })
        }

        proptest! {
            /// Each start is a distinct satisfiable queued job on free, unshared IDs, within the slots.
            #[test]
            fn starts_fit_free_resources(
                limits in any_limits(),
                running in any_running(),
                queued in any_queued(),
                max_workers in 0usize..8,
                aging_factor in 0.0f64..20.0,
            ) {
                let topology = flat(&limits);
                let plan = plan(&PlanInput {
                    slots: max_workers.saturating_sub(running.len()),
                    aging_factor,
                    ..input(&limits, &topology, &running, &queued)
                });

                let held_cpus: BTreeSet<u32> = running.iter().flat_map(|job| job.cpus.clone()).collect();
                let held_gpus: BTreeSet<u32> = running.iter().flat_map(|job| job.gpus.clone()).collect();
                let held_mem: u64 = running.iter().map(|job| u64::from(job.mem_mb)).sum();
                prop_assert!(plan.starts.len() <= max_workers.saturating_sub(running.len()));

                let mut ids = BTreeSet::new();
                let mut cpus = BTreeSet::new();
                let mut gpus = BTreeSet::new();
                let mut mem = 0u64;
                for start in &plan.starts {
                    let job = queued.iter().find(|job| job.id == start.id).expect("starts come from the queue");
                    prop_assert!(ids.insert(&start.id));
                    prop_assert!(is_satisfiable(job, &limits));
                    prop_assert_eq!(start.cpus.len(), job.cpus as usize);
                    prop_assert_eq!(start.gpus.len(), job.gpus as usize);
                    prop_assert!(start.gpus.windows(2).all(|pair| pair[1] == pair[0] + 1));
                    for &cpu in &start.cpus {
                        prop_assert!(limits.cpu_ids.contains(&cpu) && !held_cpus.contains(&cpu) && cpus.insert(cpu));
                    }
                    for &gpu in &start.gpus {
                        prop_assert!(limits.gpu_ids.contains(&gpu) && !held_gpus.contains(&gpu) && gpus.insert(gpu));
                    }
                    mem += u64::from(job.mem_mb);
                }
                prop_assert!(mem <= u64::from(limits.total_mem_mb).saturating_sub(held_mem));

                let unsatisfiable: BTreeSet<&JobId> = queued
                    .iter()
                    .filter(|job| !is_satisfiable(job, &limits))
                    .map(|job| &job.id)
                    .collect();
                prop_assert_eq!(plan.unsatisfiable.iter().collect::<BTreeSet<_>>(), unsatisfiable);
            }
        }
    }
}
