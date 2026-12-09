---
name: qjob
description: >
  Use when about to run GPU or other long-running work — training, sweeps, batch
  inference or generation, long evaluations, any `python` / `uv run` command that
  touches CUDA — on a host where the `qjob` scheduler is installed. Also use when the
  user mentions qjob, a job queue, submitting / queueing / scheduling a run, checking
  job status or logs, cancelling a job, reserving GPUs, or asks how much GPU / CPU /
  memory is free.
  Consult it before starting such a command directly in the shell.
---

# qjob — single-node job scheduler (2.x)

qjob queues ordinary bash scripts on **one** host and hands out CPUs, GPUs, and memory
as counted resources. A job that declares `--gpus 1` gets a GPU to itself; the next GPU
job waits in `queued` instead of fighting it for VRAM. A job is also confined to its
CPUs, and its `--mem` is a hard limit.

This file describes qjob **2.x** (the Rust implementation). GPU count, memory, the
walltime limit, and the memory limit switch differ between hosts and are
admin-configurable. Read them; never assume them.

## Preflight

Once per session, before relying on anything below:

```bash
command -v qjob && qjob --version   # 2.x prints "qjob 2.<minor>.<patch>", e.g. "qjob 2.0.0"
qjob resources     # TOTAL / USED / FREE; free GPU IDs; memory limit; max walltime
qjob reservation list   # who has reserved which GPUs until when; "No reservations." if none
```

Run `qjob reservation list` again before each submission that needs GPUs: reservations
change where a job may run (see *Reservations*).

`qjob 1.x.y` is the older Python version, which this file does not describe: there
`--mem` is not enforced, jobs have no `Fail reason` or `Peak memory`, and stopping or
restarting the scheduler kills every running job. Use a skill written for 1.x there.

| Result | Action |
| --- | --- |
| `qjob` not found | Check `systemctl is-active qjob qjob-scheduler` (the 2.x and 1.x daemon units). Any `active` → the CLI is just not on PATH; ask the user where it lives. Otherwise this host has no scheduler: the skill does not apply, run work normally. |
| `error: No API token found at <path>. …` | Ask the user to get a token from the qjob admin and save it to that path (default `~/.config/qjob/token`) with mode 600. |
| `error: API request failed [401]: Invalid or missing token.`, or `error: Cannot connect to the qjob API at …` | Token invalid or daemon down. Tell the user. Do not work around it by launching GPU work directly, and do not start or restart the services yourself. |
| `warning: cannot parse line N of .env; the line is ignored.` | Harmless: every `qjob` command reads `.env` in the current directory (see *Traps*). |
| `warning: .env belongs to another user; the file is ignored …` (or `can be written by other users`) | qjob does not trust a `.env` that someone else owns or can write. Harmless unless the directory's `.env` was meant to configure qjob; then pass it with `--env-file`. |
| `error: API request failed [403]: This token belongs to '<a>', but the request comes from a process of '<b>' on this host.` | The command runs as another OS user than the token's owner (e.g. as root, or in a container). Run `qjob` as the token's user; do not copy someone else's token. Tell the user. |

`Memory limit` in `qjob resources` is `on` when `--mem` is enforced; `off`, or
`on (not enforced: memory cgroup unavailable)`, means `--mem` is accounting only, as in 1.x.

## When to submit, and when not to

Submit anything that holds a GPU — or many cores, or lots of RAM — for more than a
minute or two: training, sweeps, batch generation, long evaluations. Even
medium-length work benefits:

- **Jobs outlive the session.** Jobs run under their own system unit, outside any login
  session: they survive the end of this session, the terminal, the SSH connection, a
  logout, and a restart or upgrade of the qjob daemon. A foreground `uv run` does not.
- **The queue is the only coordination point.** Work started directly is invisible to
  the scheduler, which will dispatch a queued GPU job onto the same device.

Skip qjob for short CPU-only work: unit tests, analysis scripts, plotting, `--help`,
`nvidia-smi`. A sub-minute GPU smoke test may run directly only when `qjob resources`
shows **every** GPU free, `qjob reservation list` shows `No reservations.`, and
`qjob status --all-users --state queued` shows nobody waiting; otherwise submit it with
`--priority high` and a short `--walltime`.

## Workflow

1. Write a job script with `#QJOB` directives in a persistent directory you own (logs
   are written next to it). `qjob submit` warns (`warning: <path> is under <dir>, which
   may be cleaned up …`) when the script or the current directory is under `/tmp`,
   `/var/tmp`, `/dev/shm`, `/run`, `$TMPDIR`, or `$XDG_RUNTIME_DIR`: move them.
2. `qjob submit path/to/job.sh` → prints `Submitted job <id>` (12 lowercase hex
   characters) and a one-row job table; warnings and errors (non-zero exit) go to
   stderr. Capture the id with `id=$(qjob submit job.sh | awk '/^Submitted job / {print $3}')`.
3. Tell the user the job id, then **do not block on it**: wait in the background
   (*Waiting without blocking*) or check later with `qjob status <id>`.

## Writing the job script

qjob runs the script as `bash <script>` and reads `#QJOB` directives **only from the
leading contiguous comment block**: `#!` lines are skipped, and the first line that does
not start with `#` (a blank line, an indented line, any command) ends the block. A
directive after it is silently ignored — the classic way a CUDA job ends up running
with `--gpus 0`. A trailing `# comment` on a `#QJOB` line is an error, only the first
1 MiB is searched for directives, and the script must be a regular file.

```bash
#!/usr/bin/env bash
#QJOB --name sweep-lr --cpus 8 --gpus 1
#QJOB --mem 16G --walltime 08:00:00 --priority normal

set -euo pipefail
cd /absolute/path/to/project   # the job starts wherever `qjob submit` was run
export PYTHONUNBUFFERED=1      # otherwise print() reaches the log late, in large blocks

exec uv run python train.py --config configs/sweep.yaml
```

`exec` makes the program itself the job's main process, so walltime and cancel signals
reach it; when the main process exits, qjob kills whatever is left of the job.

| Directive | Meaning | Default |
| --- | --- | --- |
| `--name <NAME>` | Shown in `qjob status`; exposed as `$QJOB_JOB_NAME`. No control characters | generated |
| `--cpus <N>` | Logical CPUs (hardware threads), pinned with cpuset and CPU affinity | `1` |
| `--gpus <N>` | GPUs on consecutive IDs, assigned via `CUDA_VISIBLE_DEVICES` | `0` |
| `--mem <SIZE>` | Hard limit for the whole job: `512M`, `16G`, `1.5G`, `1T` (1024-based, any case, optional `B`). A bare number means **bytes** | `1G` |
| `--walltime <HH:MM:SS>` | Hard runtime cap; `MM:SS` also accepted, hours may exceed 24 | admin max, else none |
| `--priority <low\|normal\|high\|0-100>` | `low` = 20, `normal` = 50, `high` = 80 | `normal` |

The same options given to `qjob submit` (`qjob submit job.sh --gpus 2 --name lr-3e-4`)
override the script's directives; directives not overridden keep the script's values.

## Sizing the request

A request the host can never satisfy is rejected at submit time (`error: API request
failed [422]: …`) rather than queued forever: more CPUs, GPUs, or memory than the host
manages, more GPUs than its longest run of consecutive GPU IDs, or a walltime above the
admin maximum. Within those limits each resource behaves differently:

**`--gpus` is the lock that matters.** A CUDA job declared with `--gpus 0` never waits
for a GPU and gets `CUDA_VISIBLE_DEVICES=""`: it either sees no device or, if the code
enumerates devices itself, lands on another job's VRAM. Anything that calls `.cuda()` /
`.to("cuda")` needs `--gpus 1` or more. A multi-GPU job needs a block of consecutive
free GPU IDs (`GPU block` in `qjob resources`), so it can wait even when enough GPUs are
free in number. Inside the job the assigned devices are renumbered from 0, so use
`cuda` / `cuda:0`, and size multi-GPU launchers (`torchrun --nproc_per_node`) to match
`--gpus`; never hard-code a physical GPU index.

**`--cpus` is enforced.** The job is confined to its CPUs (cpuset and CPU affinity),
taken near its GPUs (same NUMA node) where possible, whole cores first. `nproc` reports
the requested count (Python's `os.cpu_count()` does not; use
`len(os.sched_getaffinity(0))`). Under-request and DataLoader workers, ffmpeg, and
compilation crawl; over-request and you idle cores another job could use.
`num_workers` + 1–2 is a reasonable start.

**`--mem` is a hard limit** (when `Memory limit` is `on`, the default) for the whole job —
all its processes together, DataLoader workers and `torchrun` ranks included — with no
swap; without `--mem` the job gets 1 GB. Going over kills **all** of the job at once: it
ends `failed` with `Fail reason: oom`, usually `Exit code: -9`. Files in `/dev/shm`, or
in `/tmp` where that is a tmpfs, count toward the limit, as do batches DataLoader workers
pass through shared memory; the page cache does not cause the kill (it is reclaimed, so
heavy I/O only slows down). Request what the job really needs, no more (an
over-request keeps other jobs waiting): size it from a finished run's `Peak memory`
(`qjob status <id>`), the highest 5-second sample of anonymous plus shared memory
(tmpfs files, shared mappings) over all its processes, page cache excluded, plus ~25 %
for spikes between samples; for a new workload, run a short trial with generous `--mem`
first. Write `16G`, never `16000`: a bare number is bytes (the job gets 1 MB). Put big
scratch files on disk: jobs get no `TMPDIR`, so set one in the script.

**`--walltime` is a hard kill.** At expiry qjob sends SIGTERM to the job's process group,
kills every process left in the job 10 s later, and the job ends `failed` with
`Fail reason: walltime` whatever its exit code. Set it generously (2–3× the expected
runtime) but do set it: only a job with a walltime can be backfilled past a blocked job,
and running jobs without one can stall the whole queue. A run longer than the admin
maximum must resume from checkpoints and be submitted in segments. To keep work across
the kill, checkpoint periodically. A SIGTERM handler helps only if all of these hold:

- The program is `exec`'d. Otherwise bash dies at once on SIGTERM, and once the main
  process is gone qjob kills the rest of the job immediately, mid-save.
- The handler just sets a flag that the main loop checks every step: under `uv run` the
  signal can arrive twice.
- The save finishes within 10 s.

**Priority ages.** `effective = min(100, base + 5 × hours_waiting)`, so a `low` (20) job
overtakes a fresh `normal` (50) after 6 hours. Use `high` to slip a short job into a
long queue, not as a default.

## Reservations

A reservation sets GPU IDs, CPU IDs, and memory aside for its members until a deadline.
The members' jobs run only inside it; everyone else's jobs run only in the rest, the
*shared pool*. `qjob reservation list` shows `NAME OWNER MEMBERS STATE GPUS CPUS MEM
UNTIL`, one reservation per line; `qjob reservation show [NAME]` shows one in detail
(without `NAME`: the one you belong to).

- **You are a member** (your user name is in `MEMBERS`): every job you submit goes into
  that reservation, with no way to opt out, and must fit it: its CPU count, its longest
  run of consecutive GPU IDs, its memory. A job that does not is rejected at submit
  (`… is out of bounds (…) in reservation '<name>'.`). While the reservation is
  `pending` (waiting for other users' jobs on its IDs to end), your jobs wait even if
  other GPUs are free.
- **You are not a member**: size the request for the shared pool, the `shared` row of the
  `SCOPE` table that `qjob resources` adds when reservations exist. The first table of
  `qjob resources` covers the whole node, so a GPU it lists as free may be reserved.
  A job bigger than the shared pool is accepted but waits until a reservation ends.
- **Never start GPU work directly on a reserved GPU** that is not yours.
- **Create, change, or release a reservation only when the user asks for it.** It takes
  GPUs away from everyone else until its deadline. Then: `qjob reservation create --gpus N
  --for 1d` (or `--gpu-ids 2,3`; `--until 2026-12-12T18:00` is local time; `--for` counts
  from when it becomes active), `qjob reservation update`, `qjob reservation release`.
  Here a bare `--mem` number is **megabytes**. Depending on the host's settings, only
  admins may create one; other users are limited in GPUs and duration and get at most
  their GPUs' share of CPUs and memory. `release` and `leave` ask for confirmation;
  pass `--yes` only once the user has confirmed.

## Waiting without blocking

Never sit in a foreground polling loop. Two patterns:

**Wait in the background.** Run this with the Bash tool's `run_in_background: true`; the
harness notifies you when it exits, and you keep working meanwhile. It prints the job
record and log tails, and exits 0 for `done`, 1 for `failed` / `cancelled`, 2 for an
unknown id or an unreachable API at the start (a daemon restart later only delays it).
For several jobs, start one background waiter per id.

```bash
# `qjob status <id>` prints "Label : value" lines, labels padded to 12 columns,
# e.g. "Status       : running"; it exits 1 for an unknown id or an unreachable API.
id=<job_id>
qjob status "$id" >/dev/null || exit 2
until s=$(qjob status "$id" | awk '/^Status/ {print $3}'); [[ $s =~ ^(done|failed|cancelled)$ ]]; do sleep 30; done
qjob status "$id"; echo '--- stdout (tail) ---'; qjob log "$id" | tail -n 40; echo
[[ $s == done ]] || { echo '--- stderr (tail) ---'; qjob log "$id" --stderr | tail -n 40; exit 1; }
```

**Stream progress.** When the user wants to watch a run live, follow the logs with the
Monitor tool if it is available; their names are fixed at submit, so this works while the
job is queued. Follow stderr too (tracebacks go there) and match failure signatures as
well as progress. An `oom`, walltime, or cancel kill usually writes nothing: the logs
just stop, which looks exactly like "still running", so check `qjob status <id>` then.

```bash
tail -F <dir>/job.sh.<id>.stdout.log <dir>/job.sh.<id>.stderr.log \
  | grep -E --line-buffered "step |loss=|Traceback|Error|CUDA out of memory|Killed"
```

## Checking on jobs

```bash
qjob status                        # your latest 20 jobs (-n N up to 1000, --all for all)
qjob status <id>                   # full record of any job (below)
qjob status --state queued,running # also cancelling, done, failed, cancelled
qjob status --since 24h --sort priority   # 30m, 1.5d, 2026-05-01, 2026-05-01T09:00:00
qjob status --all-users --state queued    # everyone's queue
qjob log <id>                      # stdout tail (last 1 MiB)
qjob log <id> --stderr             # stderr tail (-e) — tracebacks live here
qjob cancel <id> [<id> ...]        # queued: dropped; running: SIGTERM, all killed after 10 s
```

Output is drawn as boxed tables (`│` between cells; no colors when piped). Lists show
`ID USER NAME STATUS CPU GPU PRI SCRIPT` (`PRI` is the base priority, `SCRIPT`
the script's absolute path; an `RSV` column with the reservation comes before `SCRIPT`
when a listed job belongs to one), newest first unless `--sort` says otherwise. Times are
printed in the host's local time zone with the offset of their own date, so daylight
saving time is applied (`2026-05-01 21:00:00+09:00`; prefix `TZ=UTC` for UTC); a `--since`
date or time without an offset is local time too. `qjob status <id>` prints `ID`, `Name`, `User`, `Status`, `CPUs`, `GPUs`,
`Memory` (the request, as `16G`), `Walltime`, `Priority`, `Submitted`, `Started`, `Finished`,
`Exit code`, `Fail reason`, `Peak memory`, `Script`, `Workdir`, `Stdout log`,
`Stderr log` (the walltime, fail reason, and peak rows only when set; `—` for other
missing values). Once started,
`CPUs` / `GPUs` add the assigned IDs (`│ GPUs │ 2 (IDs 2-3) │`, as `nvidia-smi`
numbers them). `Exit code` is `-N` when signal N ended the main process.

A job in a reservation adds a `Reservation` row after `Status`, and a queued job that
waits for more than its turn adds a `Waiting` row that says why:

| `Waiting` | Meaning → what to do |
| --- | --- |
| `reservation is pending` | Its reservation waits for other users' jobs on its IDs to end; the job starts once it is active. Its `Estimate` line in `qjob reservation show` says `ready by <time> at the latest`, or `no estimate` when a job it waits for has no walltime. Nothing to fix; tell the user. |
| `does not fit the reservation` | The job asks for more than its reservation holds: the reservation was made smaller after the job was submitted, or the job's user became a member after submitting it (it was checked against the whole node then). Cancel and resubmit smaller, or ask the user to have the reservation enlarged. |
| `does not fit the shared pool` | The job asks for more than the reservations leave unreserved now. It starts when a reservation ends or shrinks; or cancel and resubmit smaller. |
| no `Waiting` row | Ordinary queueing behind other jobs. |

`qjob log` exits 0 with `Log not yet available for job '<id>' (status: queued).` before
the job starts; a log over 1 MiB starts with `[log truncated: …]`. `qjob cancel` cancels
nothing if any id is unknown, prints `Cancelled job <id>` per job, and exits 1 if any id
failed (not yours, already ended or `cancelling`). `qjob cancel --all` cancels **every**
queued and running job you own; use it only when the user asks for exactly that.
`qjob dash` is an interactive TUI (API only, needs a terminal, `--refresh` ≥ 0.1 s) —
suggest it to the user rather than running it yourself.

States: `queued` → `running` → `done` (exit 0) / `failed` / `cancelled`. `cancelling`
is transient while a running job is torn down; its resources are released only once
every process of the job has exited.

**Diagnosing a failure:** `qjob status <id>` gives the fail reason, exit code, peak
memory, and exact log paths; read stderr before theorising.

| `Fail reason` / exit code | Usual cause → what to do |
| --- | --- |
| `oom` | The job (tmpfs files included) went over `--mem`; `Peak memory` may read lower, the last spike falling between samples → raise `--mem` or use less (fewer workers, smaller batches, no scratch in `/dev/shm` or a tmpfs `/tmp`) |
| `walltime` | Ran past `Walltime` → longer walltime within the admin max, or resume from a checkpoint |
| `spawn` | Never started (`Exit code` `—`, logs may not exist): workdir gone, log files not creatable next to the script, account or cgroup problem → fix paths and permissions; if they look right, tell the user |
| `terminated` | Stopped from outside: host shutdown, or the admin stopped all jobs → not the job's fault; resubmit or resume |
| `lost` | Its supervisor vanished without a result; the job's processes were stopped → resubmit; tell the user if it recurs |
| none, `127` / `126` | Command not found or not executable — a tool outside the job's PATH (run the env probe below) — or the script was deleted or made unreadable before the job started |
| none, `-9` / `137` | SIGKILLed by something other than qjob's limits, e.g. the kernel when `Memory limit` is not `on` |
| none, `1` or other | The script's own failure; read stderr |

## The environment a job runs in

Jobs run as `bash <script>` — neither login nor interactive — as you, in a new session,
so the job itself reads no `~/.bashrc`, `~/.profile`, or `/etc/profile`. Nothing from the
submitting shell is forwarded either: an activated venv, earlier `export`s, a
`CUDA_VISIBLE_DEVICES` you set, `FOO=1 qjob submit job.sh`, and a `.env` file all fail
to reach the job. What it does see:

| Variable | Value |
| --- | --- |
| `HOME`, `USER`, `LOGNAME`, `SHELL` | The submitting user's, from the password database |
| `PATH` | The user's **login** PATH, probed once per user by running their login shell with `-l -c`, with `~/.local/bin` and `~/bin` prepended when they exist. An admin may pin one PATH for all jobs instead |
| `CUDA_VISIBLE_DEVICES` | Assigned GPU IDs, comma-separated; empty string for `--gpus 0` |
| `CUDA_DEVICE_ORDER` | `PCI_BUS_ID` unless the daemon's environment or env file sets it, so IDs match `nvidia-smi` |
| `QJOB_JOB_ID`, `QJOB_JOB_NAME`, `QJOB_USER` | Job metadata |
| everything else | The daemon's environment and env file, minus systemd state, session variables (`TMPDIR`, `TMP`, `TEMP`, `XDG_*`, `SSH_*`, `DISPLAY`, `SUDO_*`, …), interpreter variables (`VIRTUAL_ENV`, `PYTHONPATH`, `CONDA_*`, `LD_PRELOAD`, …), the daemon's own `QJOB_*` settings, and `DATABASE_URL` / `PG*` connection settings |

The login PATH comes from a *non-interactive* login shell: `~/.profile` additions and
`~/.local/bin` are included, but anything added only in `~/.bashrc` (`conda init`, nvm,
and many installers) usually is not, because a stock `~/.bashrc` returns early when the
shell is non-interactive. `uv` and other `~/.local/bin` tools need no `export PATH=…`
preamble; such boilerplate in existing scripts can be left alone but not copied. For
tools that live only on the `~/.bashrc` PATH, export PATH in the script or call the
tool by absolute path. Anything else the job needs (`PYTORCH_CUDA_ALLOC_CONF`,
`HF_HOME`, API keys, a `TMPDIR`) must be set inside the script. For conda:
`eval "$(conda shell.bash hook)" && conda activate <env>`.

**Probe instead of guessing.** On a new host, or after an exit 127, submit a throwaway
probe and read its log with `qjob log <id>`:

```bash
mkdir -p ~/qjob-probe && cat > ~/qjob-probe/env.sh <<'EOF'
#!/usr/bin/env bash
#QJOB --name env-probe --cpus 1 --gpus 0 --mem 256M --walltime 00:02:00
env | sort
nproc; command -v uv python python3 conda nvidia-smi || true
EOF
qjob submit ~/qjob-probe/env.sh
```

## Traps

- **Logs are `<script>.<job_id>.stdout.log` / `.stderr.log`, next to the script**
  (symlinks resolved), created as you when the job starts, so the directory must be
  writable by you (else `spawn`). Resubmitting one script never clobbers earlier logs.
- **qjob stores the script's path, not its contents.** Directives are fixed at submit,
  but `bash` reads the body when the job *starts*, so editing a script while its job is
  queued changes what runs. For a sweep, write one script per job, or submit one
  unchanging script several times with `--name <variant>` and branch on
  `$QJOB_JOB_NAME` inside it. Per-submission env vars and script arguments are not
  supported.

  ```bash
  # in sweep.sh:  exec uv run python train.py --lr "${QJOB_JOB_NAME#lr-}"
  for lr in 1e-4 3e-4 1e-3; do qjob submit sweep.sh --name "lr-$lr"; done
  ```
- **The job starts in the directory `qjob submit` ran from.** `cd` to an absolute path
  in the script. If that directory is gone when the job starts, it fails with `spawn`.
- **Nothing outlives the job's main process.** Whatever is left when it exits (`cmd &`,
  `nohup`, `setsid`, a tmux server) is killed; `wait` for background work in the script.
- **A daemon restart leaves jobs alone, but some actions end every job of every user**
  (`terminated`): stopping the jobs unit (`qjob-jobs`), `qjob admin down --kill-jobs`, a
  host shutdown. Never run `qjob admin …`, or stop or restart the `qjob` / `qjob-jobs`
  units, without the user's explicit go-ahead.
- **The login PATH is cached for the daemon's lifetime.** A tool installed or a
  `~/.profile` edited later is invisible to jobs; call new tools by absolute path.
- **`.env` in the current directory is read by every `qjob` command**, for qjob's own
  settings (`QJOB_*`); a bad line only warns. Nothing in it reaches the job. A `.env`
  that another user owns or can write is ignored with a warning.
- **`--env` is accepted and ignored.** It neither forwards nor filters anything.
- **The script must exist on the qjob host.** Nothing is uploaded, so a script or
  current directory that exists only in a container or on a mount the host cannot see is
  rejected at submit (`Script not found: …`, `Working directory not found: …`).
