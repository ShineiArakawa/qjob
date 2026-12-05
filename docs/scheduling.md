# Scheduling

[Documentation index](index.md) · 日本語: [scheduling.ja.md](scheduling.ja.md)

The daemon performs a scheduling pass every `--poll-interval` seconds (default 30) and whenever a job is submitted or cancelled or has finished, or a reservation is created, changed or released. A pass:

1. Reconciles finished jobs and releases their resources.
2. Removes the reservations whose end has passed, and activates the pending reservations that no longer wait for anything (see [Resource reservations](reservations.md)).
3. Fetches queued jobs and divides the node into scopes: each active reservation, with the queued jobs of its members, and the shared pool, with the queued jobs of everyone else. The jobs of the members of a pending reservation are in no scope and wait.
4. Schedules each scope in turn, the active reservations oldest first and the shared pool last, as if it were a node of its own:
   1. Sorts candidates by effective priority and submission time.
   2. Dispatches jobs that fit within the scope's free CPUs, GPUs and memory and can be given a block of consecutive free GPU IDs of the scope (see [GPU placement](#gpu-placement)). At most `--max-workers` jobs (default 64) run at once on the whole node.
   3. Applies EASY-style backfilling when the head job is blocked and a safe backfill window can be estimated from running jobs with known walltime.

A blocked job in one scope therefore never holds up the jobs of another. Without reservations, the shared pool is the whole node and a pass does exactly what it did before reservations existed.

Effective priority is computed as:

```text
effective_priority = min(100, base_priority + aging_factor * waiting_hours)
```

The aging factor is 5 priority points per waiting hour. A backfilled job must fit within 90 % of the estimated backfill window.

The resources in use are derived from the running jobs in the database, not from counters, so they cannot drift.

## GPU placement

A job that requests GPUs is placed on a block of consecutive GPU IDs, and every ID in the block must be one of the configured GPU IDs. For example, GPUs 2 and 3 form a valid block for a two-GPU job, but GPUs 1 and 3 do not, even when both are free. Among the possible blocks, qjob prefers the ones that keep the job close to its CPUs (see [NUMA-aware placement](#numa-aware-placement)) and leave the large free runs intact. On a host with one NUMA node the block is chosen as follows:

- Among the runs of consecutive free IDs that are long enough, the shortest one is used (best fit), so that longer runs stay available for larger jobs. A one-GPU job therefore takes an isolated free GPU in preference to a GPU inside a longer run.
- Within a run, a block at either end of the run is preferred to one in the middle, because taking the middle splits the run in two.
- If several candidates are still equal, the one with the lowest starting ID is used.

For example, with GPUs 0 to 3 configured and GPU 2 busy, the free runs are `0,1` and `3`: a one-GPU job is placed on GPU 3 and a two-GPU job on GPUs 0 and 1.

Because a block is required, a job can wait even though enough GPUs are free in number. With GPUs 0 to 3 configured and GPUs 1 and 2 busy, GPUs 0 and 3 are free but not consecutive, so a two-GPU job waits. Such a job holds up the jobs behind it like any other blocked head job: only EASY-style backfilling can start them, and a backfilled job needs a block of consecutive free GPU IDs of its own.

Backfilling depends on an estimate of when the blocked job can start, which comes from the walltimes of the running jobs. When no estimate is possible, for example because the running jobs have no walltime, nothing behind the blocked job is started and the whole queue waits. Setting a maximum walltime with `qjob admin set-resources --max-walltime` is therefore recommended: jobs submitted without a walltime then inherit it.

A queued job that the current configuration can never satisfy is skipped instead of blocking the queue. This can happen when the administrator changes the node resources after the job was submitted, for example with a smaller `--cpus` or `--mem`, or with a `--gpu-ids` list that has shorter runs of consecutive IDs, because submission only rejects requests that the configuration at that moment cannot satisfy. The same holds for a job that its reservation, or the shared pool as the reservations leave it, cannot hold (see [Jobs in a reservation](reservations.md#jobs-in-a-reservation)). The skipped job stays `queued` and starts once the configuration allows it. The daemon logs a warning for a skipped job, with a message that begins `Skipping job <job_id>` and, when reservations exist, names the scope the job does not fit; with systemd:

```bash
journalctl -u qjob | grep "Skipping job"
```

## NUMA-aware placement

At start-up the daemon reads the NUMA topology from sysfs: the nodes and their CPUs, the distances between nodes, the hyper-threads of each physical core, and the node each NVIDIA GPU is attached to (GPUs are numbered in PCI bus order, the same as `CUDA_DEVICE_ORDER=PCI_BUS_ID`). Memory-only nodes (nodes without CPUs) are kept as nodes without CPUs: they are listed in the per-node table, and they count when deciding whether the host has one node or several, which matters for GPUs whose node is unknown (see the last point below). The result is shown by `qjob resources` and `GET /resources`. Placement only chooses *which* IDs a job gets; whether a job can start is decided as described above.

- **GPU jobs.** Among the candidate blocks, the one that spans the fewest NUMA nodes is taken first, then the one that leaves the fewest CPUs short on its own nodes, then best fit, then a block at the end of a run, then the lowest ID. The CPUs come from the nodes of the assigned GPUs (in proportion to the number of GPUs on each node when a block spans several), then from the nearest other nodes. Locality is a preference only: when the local node has no free CPUs, the job starts with CPUs of another node instead of waiting.
- **CPU-only jobs.** The CPUs next to free GPUs are kept for GPU jobs where possible: a node that can hold the job without using up the CPUs it reserves for its free GPUs is chosen first.
- **Inside a node,** whole physical cores are used in ascending ID order, a core with all its threads free first, and the threads of one core go to the same job. A core is shared with another job only when nothing else is free.
- **Memory** is not bound to a node (`cpuset.mems` is not written); with pinned CPUs the kernel allocates from the local node by default.
- When the node of a GPU cannot be determined, the GPU belongs to the only node on a host with one node, and to "any node" on a host with several.

Example: a host with two sockets of 48 cores each and 8 GPUs, where node 0 has CPUs 0-47 and GPUs 0-3, and node 1 has CPUs 48-95 and GPUs 4-7:

| Situation | Request | Assignment |
| --- | --- | --- |
| Empty node | 2 GPUs, 24 CPUs | GPUs 0-1, CPUs 0-23 |
| GPUs 0-3 busy | 2 GPUs, 24 CPUs | GPUs 4-5, CPUs 48-71 |
| Free GPUs 2-7 | 4 GPUs, 48 CPUs | GPUs 4-7, CPUs 48-95 (the block 2-5 would span two nodes) |
