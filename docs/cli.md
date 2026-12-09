# Command line

[Documentation index](index.md) · 日本語: [cli.ja.md](cli.ja.md)

This page describes the commands that every user runs.

| Command | Purpose |
| --- | --- |
| [`qjob submit <script>`](#submit-a-job) | Put a job script in the queue. |
| [`qjob status [job_id]`](#show-job-status) | List your jobs, or show one in detail. |
| [`qjob cancel <job_id>...`](#cancel-jobs) | Cancel queued or running jobs. |
| [`qjob log <job_id>`](#read-logs) | Print the end of a job's output. |
| [`qjob resources`](#show-resources) | Show the node's resources and what is free. |
| [`qjob dash`](#open-the-dashboard) | Open the live dashboard. |
| [`qjob completions <shell>`](#shell-completion) | Print the shell completion hook. |
| `qjob reservation ...` | Set resources aside for a group of users: see [Resource reservations](reservations.md). |
| `qjob admin ...` | Administer the server: see [Administration](administration.md). |

The commands talk to the daemon at `QJOB_API_URL` (default `http://127.0.0.1:8000`) and send the token stored in `~/.config/qjob/token`. Every command accepts `--env-file <FILE>` (default `.env` in the current directory); see [Configuration](configuration.md).

Lists and details are drawn as tables in boxes. On a terminal, states are colored (`running` in cyan, `queued` in yellow, `done` in green, `failed` in red), and a table wider than the terminal shortens its long values: a script path loses its start, keeping the file name, and a value in `qjob status <job_id>` or `qjob reservation show` continues on the next line. When the output goes to a pipe or a file, or `NO_COLOR` is set, colors are left out and nothing is shortened; `CLICOLOR_FORCE=1` keeps the colors.

Times are printed in the local time zone of the machine that runs `qjob`, which is the `TZ` environment variable or else `/etc/localtime`, followed by the UTC offset the time has on its own date. In a zone with daylight saving time, a time in summer carries the summer offset and a time in winter the standard one: in New York, `2026-07-01 08:00:00-04:00` and `2026-12-01 07:00:00-05:00`. Run a command with `TZ=UTC` to see the times in UTC.

## Submit a job

```bash
qjob submit train.sh
```

The CLI validates the script locally and then sends its absolute path and the current working directory to the daemon. The script must be accessible on the server where the daemon runs. The daemon resolves the paths and reads the directives again, as the submitting user: a daemon running as root starts a helper process (`qjob internal inspect`) with the submitter's UID, GID and groups for that, so a path that the submitter may not read or enter is reported as not found, exactly as the submitter would see it. The `qjob` executable must therefore be one that every user can run. A job whose script path, working directory or name contains a control character is refused (422): these are printed in other users' terminals.

`qjob submit` warns, without refusing, when the script or the working directory is in a place that is cleaned up when a login session ends: `/tmp`, `/var/tmp`, `/dev/shm`, `/run`, `$TMPDIR` or `$XDG_RUNTIME_DIR`. Keep job scripts, logs and working directories in persistent directories.

Directives can be overridden from the command line without editing the script. `qjob submit` accepts `--name`, `--cpus`, `--gpus`, `--mem`, `--walltime`, `--priority`, and `--env`, with the same values as the `#QJOB` directives. Options given on the command line take precedence over the script's directives; directives that are not overridden keep the script's values.

```bash
qjob submit train.sh --cpus 4 --mem 8G --priority high
```

## Show job status

```bash
qjob status
qjob status <job_id>
qjob status --state running
qjob status --state queued,running
qjob status --since 24h
qjob status --since 2026-05-01
qjob status --limit 50
qjob status --sort priority
qjob status --all
```

Without a job ID, `qjob status` lists the caller's own jobs, one per line with the absolute path of the script last: by default the 20 most recently submitted, newest first. Use `-n/--limit N` to show a different number of jobs (at most 1000), `--all` to fetch all matching jobs, `--sort submitted|started|finished|priority|user` to change ordering, or `--since` to show jobs submitted after a relative duration (`30m`, `24h`, `7d`) or an ISO date or date and time. A date, or a date and time without a UTC offset, is read in the local time zone (a date stands for its midnight); one with an offset, such as `Z` or `+09:00`, is taken as given. The times in the output are local time.

`qjob status <job_id>` shows one job in detail: the requested CPUs and GPUs with the IDs that were assigned, the memory request, the walltime, the times, the exit code, the script, the working directory and the log files. A failed job also shows its `Fail reason`, and a job with a recorded peak shows `Peak memory` (see [Memory limits](job-lifecycle.md#memory-limits)). A job of a reservation shows it in a `Reservation` row, and a queued job that waits for more than its turn says why in a `Waiting` row (see [Jobs in a reservation](reservations.md#jobs-in-a-reservation)). When a listed job belongs to a reservation, the list gets an `RSV` column with the reservation's name (`—` for the shared pool).

```text
$ qjob status --all-users
╭──────────────┬──────┬───────────────┬─────────┬─────┬─────┬─────┬───────┬─────────────────────────╮
│ ID           │ USER │ NAME          │ STATUS  │ CPU │ GPU │ PRI │ RSV   │ SCRIPT                  │
├──────────────┼──────┼───────────────┼─────────┼─────┼─────┼─────┼───────┼─────────────────────────┤
│ 7aa12586157f │ bob  │ train         │ queued  │   4 │   1 │  50 │ alice │ /home/bob/work/train.sh │
│ 3c41d9e07b2a │ bob  │ preprocess    │ running │   4 │   0 │  50 │ —     │ /home/bob/work/prep.sh  │
│ e5b0a2f8c913 │ bob  │ eval-baseline │ done    │   8 │   1 │  50 │ —     │ /home/bob/work/eval.sh  │
╰──────────────┴──────┴───────────────┴─────────┴─────┴─────┴─────┴───────┴─────────────────────────╯
```

Additional filters:

```bash
qjob status --user alice
qjob status --all-users
qjob status --all-users --all
```

`--all-users` lists the jobs of every user and `--user USER` those of one user; any user may use both. Whose jobs "the caller's own" are is decided by the daemon, from the token: the CLI does not send `$USER`. Seeing is open to everyone; cancelling a job and reading its log are for its owner and for administrators. The CLI writes control characters in names and paths as `\xNN`.

## Cancel jobs

```bash
qjob cancel <job_id>
qjob cancel <job_id_1> <job_id_2>
qjob cancel --all
```

`qjob cancel --all` cancels the caller's own queued and running jobs, for an administrator too. The CLI first asks the daemon who the caller is (`GET /auth/whoami`) and cancels only jobs of that user; it refuses to run against a daemon that is too old to answer.

Queued jobs move directly to `cancelled`. Running jobs move to `cancelling`, and the job's supervisor sends SIGTERM to the job's process group: the script's main process and the processes it started that have not left that group. If the main process has not exited 10 seconds later, every process of the job is killed, by killing its cgroup (or with SIGKILL to the process group when there is no job cgroup). Whenever the main process exits, within those 10 seconds or when the job ends on its own, whatever is left of the job is killed at once (without a job cgroup, what is left in its process group). A job that exceeds its walltime is stopped the same way. A job is reported as finished only when its cgroup is empty: a job whose processes cannot die (for example processes stuck in a driver) stays `running` or `cancelling` and keeps its CPUs and GPUs until they do.

## Read logs

```bash
qjob log <job_id>
qjob log <job_id> --stderr
```

The API returns a bounded tail of the selected log stream. The default maximum is 1 MiB, and the server-side upper bound is 16 MiB. Only the job's owner and administrators get a log. The daemon serves a log only when the log file belongs to the job's user; a job whose user no longer has an account gets a 403. The log files themselves are created with mode 0600, so other users cannot read them on the file system either.

## Show resources

```bash
qjob resources
```

This prints configured totals, current usage and free resources with a usage bar (green, yellow from 80%, red from 95%; memory in gigabytes), then configured GPU IDs, the GPU IDs that are free right now, the size of the largest block of consecutive free GPU IDs, whether the memory limit is on (and effective), the configured maximum walltime, and who may create reservations (the `Reservations` row: `admin only`, or `self-service` with its limits; see [Who may reserve](reservations.md#who-may-reserve)). When the host has two or more NUMA nodes, a per-node table follows with the CPUs and GPUs of each node and how many are free.

The free IDs are on the `Free GPU IDs` line (`—` when none is free) and the largest block is on the `GPU block` line. A job that requests GPUs needs a free block at least as large as its GPU request: if `GPU block` is smaller than the request, the job waits even when the `GPUs` row shows enough free devices. The `GPUs` row is a count, whereas the two GPU lines are computed from the GPUs assigned to running (and cancelling) jobs; they can disagree for as long as a job keeps running on GPU IDs that a reconfiguration removed from the configured list.

When reservations exist (see [Resource reservations](reservations.md)), a table of the scopes follows: the shared pool and each reservation, with its GPU IDs, its CPU IDs (as ranges), its memory and, under `USED`, how much of it running jobs hold. GPUs and CPUs count the scope's IDs that running jobs hold; memory counts the jobs that the scope started. The first table still describes the whole node, so a GPU listed as free there may belong to a reservation. Without reservations, the output is as before.

```text
$ qjob resources
╭──────────┬───────┬──────┬──────┬───────────────────────────╮
│ RESOURCE │ TOTAL │ USED │ FREE │ USAGE                     │
├──────────┼───────┼──────┼──────┼───────────────────────────┤
│ CPUs     │    16 │    4 │   12 │ █████░░░░░░░░░░░░░░░  25% │
│ GPUs     │     4 │    1 │    3 │ █████░░░░░░░░░░░░░░░  25% │
│ Memory   │   64G │   1G │  63G │ ░░░░░░░░░░░░░░░░░░░░   2% │
╰──────────┴───────┴──────┴──────┴───────────────────────────╯

╭──────────────┬─────────────────────────────────────────────╮
│ GPU IDs      │ 0,1,2,3                                     │
│ Free GPU IDs │ 1,2,3                                       │
│ GPU block    │ 3 (largest run of consecutive free GPU IDs) │
│ Memory limit │ on                                          │
│ Walltime     │ 24:00:00                                    │
│ Reservations │ self-service (at most 2 GPUs, at most 7d)   │
╰──────────────┴─────────────────────────────────────────────╯

╭────────┬──────┬───────┬─────┬──────────────────────────╮
│ SCOPE  │ GPUS │ CPUS  │ MEM │ USED                     │
├────────┼──────┼───────┼─────┼──────────────────────────┤
│ shared │ 3    │ 12-15 │ 16G │ GPU 0/1, CPU 0/4, 1G/16G │
│ alice  │ 0-1  │ 0-7   │ 32G │ GPU 1/2, CPU 4/8, 0G/32G │
│ dave   │ 2    │ 8-11  │ 16G │ GPU 0/1, CPU 0/4, 0G/16G │
╰────────┴──────┴───────┴─────┴──────────────────────────╯
```

Here a job of carol, started in the shared pool before alice reserved GPUs 0 and 1, still runs on GPU 0 and CPUs 0-3: its IDs count in `alice`, its 1 GB of memory in `shared`.

## Open the dashboard

```bash
qjob dash
qjob dash --refresh 1.0
```

The dashboard gets its data from the REST API only, so it needs your API token and `QJOB_API_URL`; it needs no database URL. It needs a terminal, and `--refresh` is at least 0.1 seconds. Quit with `q` or Ctrl-C.

The Resources pane has a `Free IDs` row that lists the GPU IDs that are free right now (`—` when none is free), followed by `max block N`, the size of the largest block of consecutive free IDs. The row is not shown when no GPUs are configured.

When reservations exist, a Reservations pane lists them with their members, state, GPU IDs, end (`Until`) and, for a pending one, the time by which it should be active (`Ready by`, or `no estimate`). Without reservations the pane is not shown.

## Shell completion

`qjob completions bash|zsh|fish` prints a short hook that asks `qjob` itself for the candidates on every Tab. Load it when the shell starts:

```bash
eval "$(qjob completions bash)"          # ~/.bashrc
eval "$(qjob completions zsh)"           # ~/.zshrc, after compinit
qjob completions fish | source           # ~/.config/fish/config.fish
```

Besides the commands and options, it completes the IDs of your own jobs for `status`, `log` and `cancel` (for `cancel`, only queued and running ones; zsh and fish also show each job's name and state), the states of `status --state` and `admin list-jobs --status`, and the keys of `--sort`. The job IDs come from the daemon, reached with the same settings as `qjob status` (including an `--env-file` already on the line); when it does not answer within 2 seconds, no IDs are offered. Load the hook anew at each start instead of saving it to a file: the hook and the executable must come from the same version.
