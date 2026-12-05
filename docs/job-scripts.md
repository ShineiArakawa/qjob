# Job scripts

[Documentation index](index.md) · 日本語: [job-scripts.ja.md](job-scripts.ja.md)

A job script is an ordinary shell script. qjob reads `#QJOB` directives only from the leading contiguous comment block, after an optional shebang. Parsing stops at the first blank line or non-comment line. The daemon reads only the first 1 MiB of a script for directives, and the script must be a regular file.

Example:

```bash
#!/usr/bin/env bash
#QJOB --name train-vit
#QJOB --cpus 8 --gpus 1
#QJOB --mem 32G --walltime 08:00:00 --priority high

set -euo pipefail
python train.py
```

## Directive reference

| Directive | Meaning | Default |
| --- | --- | --- |
| `--name <NAME>` | Human-readable job name. If omitted, a random readable name is generated. A name with a control character (such as a terminal escape) is refused. | generated |
| `--cpus <N>` | Number of CPU cores requested. Must be greater than zero. | `1` |
| `--gpus <N>` | Number of GPU devices requested. Must be zero or greater. Two or more GPUs are placed on consecutive GPU IDs (see [GPU placement](scheduling.md#gpu-placement)). | `0` |
| `--mem <SIZE>` | Memory request, which is also the job's memory limit (see [Memory limits](job-lifecycle.md#memory-limits)). Accepts values such as `512M`, `8G`, or `1T`. A unitless value is interpreted as bytes. | `1G` |
| `--walltime <HH:MM:SS>` | Maximum wall-clock runtime. `MM:SS` is also accepted. | unlimited, or admin maximum if configured |
| `--priority <LEVEL\|N>` | Scheduling priority. `low`, `normal`, `high`, or integer `0` to `100`. | `normal` (`50`) |
| `--env <KEY[,KEY...]>` | Parsed as a list of environment variable names. It does not restrict the job's environment; it is accepted for compatibility. | none |

Options given to `qjob submit` (see below) override the same directives in the script.

Priority labels map to the following values:

| Label | Value |
| --- | ---: |
| `low` | 20 |
| `normal` | 50 |
| `high` | 80 |

## Runtime environment

qjob starts each job as `bash <script_path>`, as the submitting user (UID, GID and supplementary groups), in its own session and, with a job cgroup, in its own cgroup. The assigned CPUs are applied with `cpuset.cpus` and with CPU affinity.

The working directory is the submitter's current directory as sent by the CLI. If no working directory is supplied to the API, qjob uses the script's parent directory. Standard output and standard error are written next to the script, to `<script>.<job_id>.stdout.log` and `<script>.<job_id>.stderr.log`, created with mode 0600.

Because the script is run as `bash <script_path>` — neither a login nor an interactive shell — no `/etc/profile`, `~/.profile` or `~/.bashrc` is read by the job itself. The environment qjob builds is therefore the complete environment the script sees.

The following variables are injected into the job environment:

| Variable | Value |
| --- | --- |
| `QJOB_JOB_ID` | 12-character lowercase hexadecimal job ID. |
| `QJOB_JOB_NAME` | Job name. |
| `QJOB_USER` | Submitting username. |
| `CUDA_VISIBLE_DEVICES` | Comma-separated assigned GPU device IDs, or an empty string for CPU-only jobs. |
| `CUDA_DEVICE_ORDER` | `PCI_BUS_ID`, unless the daemon's environment or its env file sets it, in which case that value is kept. With `PCI_BUS_ID`, the device numbers in `CUDA_VISIBLE_DEVICES` match the numbering shown by `nvidia-smi`. |
| `HOME` | Home directory of the submitting user, from the password database. |
| `USER`, `LOGNAME` | Submitting username. |
| `SHELL` | Login shell of the submitting user. |
| `PATH` | The submitting user's login PATH (see below), not the minimal PATH systemd gives the daemon. |

`PATH` is resolved per user, in this order, and cached for the lifetime of the daemon:

1. `QJOB_JOB_PATH` from the daemon environment, when set. Use it to pin one PATH for every job.
2. The user's own login shell, probed once, when the user's first job starts, by running it directly as that user (not through PAM, so no logind session is opened). This applies `/etc/profile` and `~/.profile`, so conda, pyenv and `~/.local/bin` entries are picked up. A probe that fails falls back to the next entries for one minute and is then tried again. When the shell exits, everything the profile started in the probe's process group is killed, so background daemons launched from a shell profile do not survive the probe.
3. `ENV_PATH` (`ENV_SUPATH` for root) from `/etc/login.defs`.
4. A built-in fallback, `/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin`.

When `~/.local/bin` and `~/bin` exist and are not already present, they are put in front of the PATH found by entries 2 to 4. A PATH pinned with `QJOB_JOB_PATH` is used as it is.

The job otherwise begins from the daemon's environment plus the entries of the daemon's env file (`--env-file`; a variable of the real environment wins over the file), so variables set in the unit file or in the env file reach jobs. Left out are the variables that describe the daemon, the session that started it, or its database connection:

- systemd service state: `INVOCATION_ID`, `JOURNAL_STREAM`, `NOTIFY_SOCKET`, `LISTEN_*`, `WATCHDOG_*`, `*_DIRECTORY`.
- The session of whoever started the daemon: every `XDG_*` and `SSH_*` variable, `DBUS_SESSION_BUS_ADDRESS`, `SUDO_*`, `MAIL`, `PWD`, `OLDPWD`, `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `TMUX`, `TMUX_PANE`, `STY`, `KRB5CCNAME`, and the temporary-directory variables `TMPDIR`, `TMP`, `TEMP`, `TEMPDIR`, which may point to places that disappear at logout.
- The daemon's own interpreter settings: `VIRTUAL_ENV`, `PYTHONPATH`, `PYTHONHOME`, `CONDA_*`, `LD_PRELOAD`. Left in place, these hijack `python` inside every job.
- All `QJOB_*` variables of the daemon (database URL, admin list, token path, TLS settings, and so on). The job's own `QJOB_JOB_ID`, `QJOB_JOB_NAME` and `QJOB_USER` are added afterwards.
- The database connection defaults: `DATABASE_URL` and the `PG*` variables that libpq and sqlx read as connection settings, such as `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGPASSFILE`, `PGSERVICE` and the `PGSSL*` variables. Other `PG*` variables, such as `PGTZ`, are passed on.
