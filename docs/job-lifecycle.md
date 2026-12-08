# Job states and memory limits

[Documentation index](index.md) · 日本語: [job-lifecycle.ja.md](job-lifecycle.ja.md)

This page explains the states of a job, the reasons for a failure, and how a job's memory is limited. How a job is cancelled is described under [Cancel jobs](cli.md#cancel-jobs).

## Job states

qjob uses the following job states:

| State | Meaning |
| --- | --- |
| `queued` | The job has been accepted and is waiting for resources. |
| `running` | The daemon has assigned resources and started the job. |
| `cancelling` | Cancellation has been requested for a running job; termination is in progress. |
| `done` | The job's script exited with code `0`, and no other end state takes precedence (see below). |
| `failed` | The job did not finish with exit code `0`, was killed, or could not be started. |
| `cancelled` | The job was cancelled before completion. |

A `failed` job may carry a failure reason (`qjob status <job_id>` shows it as `Fail reason`; the API field is `fail_reason`):

| Reason | Meaning |
| --- | --- |
| `walltime` | The job exceeded its walltime and was killed. |
| `oom` | The job exceeded its memory limit and the kernel killed it (the whole job is killed together). |
| `spawn` | The job could not be started (for example, its user does not exist, the script could not be executed or its cgroup could not be created). When the host cannot start the job's supervisor at all, the job is not failed but goes back to the queue (see [Daemon, jobs and restarts](administration.md#daemon-jobs-and-restarts)). |
| `terminated` | The job was stopped by an external SIGTERM to its supervisor, such as a host shutdown or `qjob admin down --kill-jobs`. |
| `lost` | The supervisor disappeared without leaving a result (for example it was killed with SIGKILL). The job's processes are stopped. |

When a running job ends, the first of these rules that applies decides its state:

1. A job that was `cancelling` ends `cancelled`, whatever its exit code.
2. A job whose supervisor left no result ends `failed` with reason `lost`.
3. A job that could not be started, exceeded its walltime or was terminated ends `failed` with reason `spawn`, `walltime` or `terminated`, even if its script exited with code `0`.
4. A job in which the kernel killed processes for exceeding the memory limit, and whose script exited with a code other than `0`, ends `failed` with reason `oom`.
5. A job whose script exited with code `0` ends `done`, even if a process of the job was killed for exceeding the memory limit.
6. Any other job ends `failed` without a reason; the exit code is shown.

## Memory limits

Memory limits are enforced with cgroup v2 and are on by default.

- A job submitted without `--mem` is limited to 1 GB. The request is the limit: the job's `memory.max` is the requested size, swap is disabled for the job, and when the limit is exceeded the kernel kills the whole job (`memory.oom.group`). The job ends `failed` with reason `oom`, and the neighbouring jobs are not affected.
- Files that a job writes to tmpfs count toward its limit, because tmpfs memory cannot be reclaimed. On a host where `/tmp` is a tmpfs, files written to `/tmp` and to `/dev/shm` use the job's memory.
- The page cache is counted in the job's memory but is reclaimed when the limit is reached, so reading or writing many files makes I/O slower instead of causing an OOM kill.
- `qjob status <job_id>` shows `Peak memory`, the largest value of anonymous memory plus shared memory (tmpfs and shared mappings) that the supervisor sampled, every few seconds, while the job ran. The page cache is not part of it, so it is a good guide to the `--mem` that a similar job needs; a short spike between two samples can be missed. A job for which nothing was sampled shows no peak.
- The switch is `qjob admin set-resources --enforce-mem on|off`. It affects the jobs that start afterwards. Whether limits are really in effect is shown by `qjob resources` (and by `mem_enforced` in `GET /resources`): they are not when the job cgroup has no `memory` controller (as on a [host with cgroup v1](installation.md#hosts-with-cgroup-v1)), or when the daemon runs without `--job-cgroup`.
