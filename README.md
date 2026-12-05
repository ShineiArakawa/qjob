# qjob

日本語: [README.ja.md](README.ja.md)

qjob is a lightweight job scheduler for single-node lab-scale GPU servers. It allows users to submit ordinary shell scripts annotated with `#QJOB` directives, and dispatches them while accounting for CPU cores, GPU devices, memory, walltime, user ownership, and job priority.

The project is intended for small to medium shared GPU servers used in research laboratories, where a full HPC scheduler may be unnecessary but unmanaged execution can easily lead to resource conflicts.

qjob 2.0 is a Rust implementation. It is one executable, `qjob`, that serves as the command-line client, the daemon (REST API and scheduler) and the per-job supervisor. If you run the earlier Python version, read [Migrating from the Python version](#migrating-from-the-python-version) and [Changes from the Python version](#changes-from-the-python-version).

## Main Features

- Shell-script based submission using leading `#QJOB` comments.
- Per-job requests for CPU cores, GPU count, memory, walltime, and priority.
- Priority aging and EASY-style backfilling.
- PostgreSQL-backed persistent job and resource state, with explicit schema migrations (`qjob admin migrate`).
- REST API with Bearer-token authentication, RFC 9457 error documents, an OpenAPI 3.1 description, and optional TLS 1.3.
- One daemon, run by systemd (`qjob.service`), plus a second unit (`qjob-jobs.service`) that holds the jobs. Jobs keep running when the daemon is stopped, restarted or upgraded.
- Jobs run as the submitting OS user, in their own cgroup v2 group: CPUs are pinned with `cpuset`, memory is limited (on by default), and a job's processes are cleaned up when it ends.
- NUMA-aware placement: CPUs are taken from the NUMA nodes of the assigned GPUs where possible.
- GPU assignment through `CUDA_VISIBLE_DEVICES`; multi-GPU jobs are placed on a block of consecutive GPU IDs.
- Resource reservations: GPU IDs, CPU IDs and memory set aside for a group of users until a deadline. Their jobs run only inside the reservation, other users' jobs stay out, and everyone can see who holds what until when (see [Resource reservations](#resource-reservations)).
- Failure reasons (`walltime`, `oom`, `spawn`, `terminated`, `lost`) and peak memory use are recorded per job.
- Terminal dashboard (`qjob dash`) that uses only the REST API.

## Requirements

- Linux 5.14 or newer (the supervisor kills a job's cgroup with `cgroup.kill`), with cgroup v2 (the unified hierarchy) and systemd.
- PostgreSQL.
- A Rust toolchain to build qjob (see `rust-toolchain.toml`). There is no runtime dependency on Python, `taskset` or `uv`.
- Root privileges for the daemon when jobs must run as their submitting OS users. A daemon started without root runs every job as its own user.

## Installation

```bash
git clone <repository-url>
cd qjob
cargo install --path crates/qjob-cli
```

`cargo install` puts the executable in `~/.cargo/bin`. `qjob admin install` writes the absolute path of the executable it is run from into the systemd units, so first copy the executable to a place that root can run, such as `/usr/local/bin`:

```bash
sudo install -m 0755 ~/.cargo/bin/qjob /usr/local/bin/qjob
```

### Shell completion

`qjob completions bash|zsh|fish` prints a short hook that asks `qjob` itself for the candidates on every Tab. Load it when the shell starts:

```bash
eval "$(qjob completions bash)"          # ~/.bashrc
eval "$(qjob completions zsh)"           # ~/.zshrc, after compinit
qjob completions fish | source           # ~/.config/fish/config.fish
```

Besides the commands and options, it completes the IDs of your own jobs for `status`, `log` and `cancel` (for `cancel`, only queued and running ones; zsh and fish also show each job's name and state), the states of `status --state` and `admin list-jobs --status`, and the keys of `--sort`. The job IDs come from the daemon, reached with the same settings as `qjob status` (including an `--env-file` already on the line); when it does not answer within 2 seconds, no IDs are offered. Load the hook anew at each start instead of saving it to a file: the hook and the executable must come from the same version.

### Updating the executable

A running executable cannot be overwritten in place with `cp` ("Text file busy"). Replace the installed file with the coreutils `install` command, which writes a new file and renames it over the old one, and restart the daemon:

```bash
sudo install -m 0755 target/release/qjob /usr/local/bin/qjob
sudo systemctl restart qjob
```

Restarting `qjob.service` does not touch running jobs (see [Daemon, jobs and restarts](#daemon-jobs-and-restarts)). Supervisors that were started earlier keep running the old executable until their jobs finish. If the path of the executable changes, run `qjob admin install` again so that the units name the new path.

## PostgreSQL Setup

Create a PostgreSQL database and user for qjob:

```bash
sudo apt update
sudo apt install -y postgresql postgresql-contrib
sudo systemctl enable --now postgresql
sudo -u postgres psql
```

Inside `psql`:

```sql
CREATE USER qjob WITH PASSWORD 'your_password';
CREATE DATABASE qjob OWNER qjob;
\q
```

The database must use the `UTF8` encoding, which is PostgreSQL's default on a system with a UTF-8 locale; check an existing database with `SHOW server_encoding;`.

Put the database URL where every qjob command that touches the database will find it, for example in an env file that only root can read:

```bash
sudo mkdir -p /srv/qjob
if sudo test -e /srv/qjob/.env; then
  echo "STOP: /srv/qjob/.env exists; edit it instead of replacing it" >&2
else
  sudo install -m 0600 /dev/null /srv/qjob/.env
  echo 'QJOB_DB_URL=postgresql://qjob:your_password@localhost:5432/qjob' | sudo tee /srv/qjob/.env >/dev/null
fi
```

An existing `/srv/qjob` keeps its mode, and an existing `/srv/qjob/.env` (for example the Python version's) is left alone: check that only root can read it and that it holds `QJOB_DB_URL`.

The URL may also be written in the form `postgresql+psycopg://...` used by the Python version; the `+psycopg` is ignored.

qjob keeps its tables in its own schema, `qjob`, and creates nothing implicitly. The schema is created and updated only by `qjob admin migrate`:

```bash
qjob admin migrate --check    # changes nothing: reports the connection, the CREATE privilege and the pending migrations
qjob admin migrate            # shows what will be applied and asks for confirmation (--yes to skip)
```

`migrate` takes the scheduler's lock before it applies anything, so it refuses to run while a daemon (or a Python scheduler) is using the database. It never prints the database password and never touches the tables of the Python version. The daemon and `admin create-token` do not migrate; against an old or unknown schema they stop with a message that points to `qjob admin migrate`.

## Initial Administrative Setup

The daemon should normally be run as root. This allows qjob to start each job under the submitting OS user's UID and GID.

A new installation takes these commands, in this order: `migrate`, `install`, `up`, `create-token`, `set-resources`.

### 1. Create the schema

```bash
sudo qjob --env-file /srv/qjob/.env admin migrate
```

### 2. Install the systemd units

```bash
sudo qjob admin install --env-file /srv/qjob/.env
```

This writes two units:

- `qjob.service`, the daemon. It runs `qjob admin daemon --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service ...`, restarts on failure, and requires the second unit.
- `qjob-jobs.service`, the container of the jobs. It runs `qjob internal hold`, a process that only keeps the unit and its delegated cgroup alive. Every job runs in a cgroup below this unit.

It also writes a drop-in for systemd-logind that sets `RemoveIPC=no` (see [Logout and temporary files](#logout-and-temporary-files)), reloads systemd, and enables `qjob.service` for boot. `--no-logind-config` skips the logind part. The `--env-file` path is made absolute and written into the unit, so that `QJOB_DB_URL` and other variables are loaded. The options of the daemon can be pinned in the unit:

```bash
sudo qjob admin install --env-file /srv/qjob/.env \
  --host 127.0.0.1 --port 8000 --log-level info \
  --poll-interval 30 --max-workers 64 \
  --tls-cert /srv/qjob/tls/cert.pem --tls-key /srv/qjob/tls/key.pem
```

`qjob admin install` refuses to run while the units of the Python version (`qjob-server.service`, `qjob-scheduler.service`) exist; see [Migrating from the Python version](#migrating-from-the-python-version). Use `systemctl cat qjob.service qjob-jobs.service` to see the result.

**Note on server binding:** By default, the daemon listens on `127.0.0.1:8000`. This is appropriate for single-node deployments where users access qjob on the same host. If binding to a non-local interface, place the service behind an appropriate network security boundary, and use TLS (see [TLS](#tls)).

### 3. Start the daemon

```bash
sudo qjob admin up
```

This starts `qjob.service`, and with it `qjob-jobs.service`. To stop the daemon, see [Daemon, jobs and restarts](#daemon-jobs-and-restarts). To remove the units (new and old) and the logind drop-in:

```bash
sudo qjob admin uninstall
```

`uninstall` asks for confirmation if `qjob-jobs.service` or the Python `qjob-scheduler.service` is active, because stopping either of them terminates the running jobs (`--yes` skips the question).

### 4. Create an admin token

Create the first token directly in the database, before any user can use the API:

```bash
sudo qjob --env-file /srv/qjob/.env admin create-token <admin_username>
```

This creates a token for an existing OS user, stores only its SHA-256 hash in the database, writes the raw token to `~/.config/qjob/token` under the target user's home directory (with the target user's identity), and prints it once. Root is needed only to create a token for another user. `QJOB_TOKEN_PATH` applies only to the token of the invoking user.

Administrative users are determined by either:

- the `QJOB_ADMIN_USERS` environment variable, a comma-separated list of usernames (set it in the env file the daemon reads); or
- membership in the OS group `qjob_admin`.

If `QJOB_ADMIN_USERS` is not set, `root` is treated as the default admin user.

### 5. Configure node resources

As an admin user, set the total resources managed by qjob:

```bash
qjob admin set-resources --cpus 32 --gpus 4 --mem 1T
```

`--mem` accepts `64G`, `512M` and the like; unlike `qjob submit --mem`, a bare number given to `set-resources --mem` is megabytes, not bytes.

`--gpus` manages GPU IDs `0..N-1`. To manage a non-contiguous or explicit device set, use `--gpu-ids`:

```bash
qjob admin set-resources --gpu-ids 0,2,5
```

Multi-GPU jobs are placed only on consecutive GPU IDs (see [GPU placement](#gpu-placement)). When the configured IDs have gaps, the largest multi-GPU job is therefore limited by the longest run of consecutive IDs, and a job that requests more GPUs than that is rejected when it is submitted. With `0,2,5`, for example, no two IDs are consecutive, so a job cannot request two or more GPUs; with `0,1,2,5`, a job can request up to three.

GPU IDs are treated in ascending order, not in the order in which they were listed. Both `CUDA_VISIBLE_DEVICES` and the free GPU IDs that qjob reports are always ascending. Three places keep the order in which the administrator entered the IDs: the `GPU IDs` line of `qjob resources`, the output of `qjob admin set-resources` (which prints the same table), and the `gpu_ids` field of the API.

A maximum per-job walltime can also be configured:

```bash
qjob admin set-resources --max-walltime 24:00:00
```

If a maximum walltime is configured, submitted jobs without an explicit walltime inherit that maximum. Jobs requesting a longer walltime are rejected.

The memory limit of jobs can be switched with `--enforce-mem on|off` (see [Memory limits](#memory-limits)). A change affects the jobs that start afterwards.

Who may create reservations, and how large and how long theirs may be, is set with `--reservation-mode`, `--reservation-max-gpus` and `--reservation-max-time` (see [Who may reserve](#who-may-reserve)). While reservations exist, a change that would stop managing a GPU or CPU ID that a reservation holds, or set `--mem` below the memory that the reservations hold together, is refused with the names of the reservations in the way.

### Starting the daemon manually (development / one-off)

For development or debugging, the daemon can be started directly without systemd:

```bash
sudo qjob --env-file /srv/qjob/.env admin daemon --host 127.0.0.1 --port 8000 \
  --state-dir /var/lib/qjob
```

`--job-cgroup` must name the cgroup of the jobs unit (`qjob-jobs.service`), in which the holder (`qjob internal hold`) runs in `holder/`; with any other cgroup the daemon ends as soon as it would start a job. Without `--job-cgroup` there is no job cgroup: jobs get CPU affinity only, there are no memory limits, and a process that a job leaves behind after calling `setsid` is not found when the job ends. A manually started daemon still lets jobs survive its own stop. Only one daemon may run per database: it holds a PostgreSQL advisory lock, and a second daemon (or a Python scheduler) exits instead of dispatching jobs concurrently.

`--state-dir` (`QJOB_STATE_DIR`) is where the daemon keeps the start instructions and the results of the jobs that are running. It defaults to `/var/lib/qjob` for root and to `$XDG_STATE_HOME/qjob` otherwise; the systemd unit gives it a private `StateDirectory`.

When the job cgroup lacks the `cpuset` controller, the daemon starts with a warning and pins jobs by CPU affinity only. When it lacks `memory`, memory limits cannot be enforced: `GET /resources` reports `mem_enforced: false`, `qjob resources` says so, and `--enforce-mem on` is refused. Any other error while enabling the controllers stops the daemon with exit code 78, which means a configuration error; the unit does not restart on it (`RestartPreventExitStatus=78`). The same code is used for an outdated database schema.

### TLS

With `--tls-cert` and `--tls-key` (or `QJOB_TLS_CERT` and `QJOB_TLS_KEY`) the daemon serves HTTPS, TLS 1.3 only, with HTTP/2 or HTTP/1.1 negotiated by ALPN. Without them it serves plain HTTP. A client uses TLS when `QJOB_API_URL` starts with `https://`; a private certificate authority is given with `QJOB_CA_CERT` and is trusted in addition to the system roots. `QJOB_API_URL` must not contain a user name or password.

## Migrating from the Python version

The Rust version uses a new database schema (`qjob`) beside the Python tables (`public`), and different systemd units. **Running and queued jobs are not carried over**, and neither are tokens or the resource settings. Plan a maintenance window.

Who runs what: `qjob admin migrate`, `install`, `uninstall`, `up`, `down` and `create-token` for other users are run by root (`sudo`), with the database URL taken from the root-only env file (`--env-file /srv/qjob/.env`). `qjob admin list-jobs` (step 2) and `qjob admin set-resources` (step 5) are run by the admin user: `list-jobs` with the Python executable and the existing token, `set-resources` with the Rust executable and the new token created in step 5. Before step 1, install the Rust `qjob` (see [Installation](#installation)) and make sure that the `qjob` found first on `PATH` is the new one, **for root as well** (`sudo which qjob`; `sudo` may use a different `PATH` than your shell, in which case give the full path `/usr/local/bin/qjob`). The Python executable is typically in a virtual environment and has the same name; `qjob --version` prints `2.0.0` for this version. `qjob admin install` writes the path of the executable it is run from into the units.

**Tokens are overwritten.** `create-token` replaces `~/.config/qjob/token` of the target user (by rename). After steps 5 and 6, the token files of the admin and of every user you reissued hold tokens that the Python database does not know. Back up the token files first (`cp -p ~/.config/qjob/token ~/.config/qjob/token.python`, for every user, or have each user do it) before you start.

**The env file is read by another parser.** The Rust version reads `/srv/qjob/.env` with dotenvy instead of python-dotenv (see the syntax row in [Changes from the Python version](#changes-from-the-python-version)), and a file named with `--env-file` must parse completely. Before step 1, check the file: values that contain `$`, spaces or backslashes belong in single quotes, and every line must be `NAME=value`, a comment or empty. Check also the variables that jobs rely on, such as `CUDA_DEVICE_ORDER`, `HF_HOME` or proxy settings: the daemon passes the file's entries to jobs as the Python version did, but no longer `DATABASE_URL` or the `PG*` connection variables, so set those in the job scripts that need them. Step 1 reads the same file: a database URL that dotenvy reads differently, for example a password with a `$` in it, shows there as a wrong `Database:` line or as a connection or authentication error.

1. Check the connection and the privileges first. This changes nothing and can run while the Python version is in service:

   ```bash
   qjob --env-file /srv/qjob/.env admin migrate --check
   ```

   If the database user lacks the `CREATE` privilege on the database, the command says how to grant it.

2. Make sure that no job is running or queued, then stop both Python services. Running and queued jobs are not carried over to the new version: stopping the Python services terminates the running jobs, and queued jobs are lost. Let them finish, or cancel them, first. The Python server is still the one running, and its own client is the one known to match it, so run the two `list-jobs` commands, and `cancel` if you need it (`/path/to/python/qjob cancel <job_id> ...`), with the Python executable, by its full path:

   ```bash
   /path/to/python/qjob admin list-jobs --status running
   /path/to/python/qjob admin list-jobs --status queued
   sudo systemctl stop qjob-scheduler.service qjob-server.service
   ```

3. Create the new schema. The Python tables stay as they are:

   ```bash
   sudo qjob --env-file /srv/qjob/.env admin migrate
   ```

4. Remove the old units and install the new ones:

   ```bash
   sudo qjob admin uninstall
   sudo qjob admin install --env-file /srv/qjob/.env
   ```

5. Start the daemon, create your admin token (the new schema has no tokens yet), and enter the resource settings again:

   ```bash
   sudo qjob admin up
   sudo qjob --env-file /srv/qjob/.env admin create-token <admin_username>
   qjob admin set-resources --cpus 32 --gpus 4 --mem 1T --max-walltime 24:00:00
   ```

6. Issue the tokens of the other users again:

   ```bash
   sudo qjob --env-file /srv/qjob/.env admin create-token alice
   ```

7. When everything works, drop the Python tables from the database (`jobs`, `resources` and `api_tokens` in the `public` schema, and `alembic_version` if it exists), for example with `psql`. Keep them until then: they are your way back.

To go back to the Python version: run `sudo qjob admin uninstall` with the Rust executable (it removes the new units and the logind drop-in, and stops the jobs), then, with the **Python** executable (use its full path, so that the units name it), run `sudo /path/to/python/qjob admin install --svc-env-file /absolute/path/to/.env` and `sudo /path/to/python/qjob admin up`. The Python tables were never changed, so its data and tokens are intact, but the token files on disk are now the Rust ones: restore the backed-up `~/.config/qjob/token` of each user. If a file was not backed up, the Python version cannot issue a new token while the old one exists: delete that user's row from the Python version's table `public.api_tokens`, in the database that the Python `QJOB_DB_URL` points at (`DELETE FROM public.api_tokens WHERE username = '<user>';` in `psql`), first, then run `qjob admin create-token <user>` with the Python executable. Jobs that were running when the Python services were stopped are gone.

## User Management

All API operations except `/health`, `/docs` and `/openapi.json` require a Bearer token. Users normally store their token at:

```text
~/.config/qjob/token
```

The token file should be readable only by the user:

```bash
chmod 600 ~/.config/qjob/token
```

A different path can be specified with `QJOB_TOKEN_PATH`.

### Tokens and the user at the other end

A token alone only proves that the caller knows it. For a connection that starts on the host of the daemon, the daemon also asks the kernel which user owns the client's socket (over `NETLINK_SOCK_DIAG`, as `ss` does) and accepts the token only from a process of the token's own user. A token that another local user has got hold of is refused with a 403, and the attempt is logged with the token's user and the uid of the process. Root is no exception: root's processes are accepted with root's token only. A client on another host cannot be identified this way and is accepted on its token, so use TLS there.

The check is on by default. Two setups need it off, with `QJOB_PEER_CHECK=off` in the daemon's env file: a reverse proxy on the same host (every request then comes from the proxy's user), and clients that run under another uid than the token's user, such as root inside a container that shares the host's network. The daemon logs a warning at start-up when the check is off.

### Issue a token through the API

After the daemon is running, an admin can create a token for a user:

```bash
qjob admin init-token --username alice
```

If `--username` is omitted, a token is created for the current OS user and saved automatically to `~/.config/qjob/token`. If another username is given, the raw token is printed once and should be delivered to that user securely.

The target username must exist as an OS user. A user can have only one active token; an existing token must be revoked manually in the database before a new one can be issued.

## Writing Job Scripts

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

### Directive Reference

| Directive | Meaning | Default |
| --- | --- | --- |
| `--name <NAME>` | Human-readable job name. If omitted, a random readable name is generated. A name with a control character (such as a terminal escape) is refused. | generated |
| `--cpus <N>` | Number of CPU cores requested. Must be greater than zero. | `1` |
| `--gpus <N>` | Number of GPU devices requested. Must be zero or greater. Two or more GPUs are placed on consecutive GPU IDs (see [GPU placement](#gpu-placement)). | `0` |
| `--mem <SIZE>` | Memory request, which is also the job's memory limit (see [Memory limits](#memory-limits)). Accepts values such as `512M`, `8G`, or `1T`. A unitless value is interpreted as bytes. | `1G` |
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

## Runtime Environment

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

The job otherwise begins from the daemon's environment plus the entries of the daemon's env file (`--env-file`; a variable of the real environment wins over the file), so variables set in the unit file or in the env file reach jobs, as with the Python version. Left out are the variables that describe the daemon, the session that started it, or its database connection:

- systemd service state: `INVOCATION_ID`, `JOURNAL_STREAM`, `NOTIFY_SOCKET`, `LISTEN_*`, `WATCHDOG_*`, `*_DIRECTORY`.
- The session of whoever started the daemon: every `XDG_*` and `SSH_*` variable, `DBUS_SESSION_BUS_ADDRESS`, `SUDO_*`, `MAIL`, `PWD`, `OLDPWD`, `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `TMUX`, `TMUX_PANE`, `STY`, `KRB5CCNAME`, and the temporary-directory variables `TMPDIR`, `TMP`, `TEMP`, `TEMPDIR`, which may point to places that disappear at logout.
- The daemon's own interpreter settings: `VIRTUAL_ENV`, `PYTHONPATH`, `PYTHONHOME`, `CONDA_*`, `LD_PRELOAD`. Left in place, these hijack `python` inside every job.
- All `QJOB_*` variables of the daemon (database URL, admin list, token path, TLS settings, and so on). The job's own `QJOB_JOB_ID`, `QJOB_JOB_NAME` and `QJOB_USER` are added afterwards.
- The database connection defaults: `DATABASE_URL` and the `PG*` variables that libpq and sqlx read as connection settings, such as `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGPASSFILE`, `PGSERVICE` and the `PGSSL*` variables. Other `PG*` variables, such as `PGTZ`, are passed on.

## Command Line Usage

Every command accepts `--env-file <FILE>` (default `.env` in the current directory). A missing file is ignored. A file named with `--env-file` that cannot be read, or that has a line that cannot be parsed, is an error (for `qjob admin daemon` with exit code 78, so that systemd does not restart it); the default `.env` gives a warning instead, and its other lines are used. The messages name the file and the line number, never the line. Variables already in the environment win over the file. The file configures qjob itself: its entries are not exported into the environment of the `qjob` process, so variables such as `HTTPS_PROXY` or `SSL_CERT_FILE` for the client must be set in the real environment. The one place where the entries reach other programs is the daemon, which passes its env file's entries to jobs (see [Runtime Environment](#runtime-environment)). The file is read with dotenvy, whose syntax differs from python-dotenv's in a few points (see [Changes from the Python version](#changes-from-the-python-version)).

Timestamps are printed in UTC.

### Submit a job

```bash
qjob submit train.sh
```

The CLI validates the script locally and then sends its absolute path and the current working directory to the daemon. The script must be accessible on the server where the daemon runs. The daemon resolves the paths and reads the directives again, as the submitting user: a daemon running as root starts a helper process (`qjob internal inspect`) with the submitter's UID, GID and groups for that, so a path that the submitter may not read or enter is reported as not found, exactly as the submitter would see it. The `qjob` executable must therefore be one that every user can run. A job whose script path, working directory or name contains a control character is refused (422): these are printed in other users' terminals.

`qjob submit` warns, without refusing, when the script or the working directory is in a place that is cleaned up when a login session ends: `/tmp`, `/var/tmp`, `/dev/shm`, `/run`, `$TMPDIR` or `$XDG_RUNTIME_DIR`. Keep job scripts, logs and working directories in persistent directories.

Directives can be overridden from the command line without editing the script. `qjob submit` accepts `--name`, `--cpus`, `--gpus`, `--mem`, `--walltime`, `--priority`, and `--env`, with the same values as the `#QJOB` directives. Options given on the command line take precedence over the script's directives; directives that are not overridden keep the script's values.

```bash
qjob submit train.sh --cpus 4 --mem 8G --priority high
```

### Show job status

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

Without a job ID, `qjob status` lists the caller's own jobs, one per line with the absolute path of the script last: by default the 20 most recently submitted, newest first. Use `-n/--limit N` to show a different number of jobs (at most 1000), `--all` to fetch all matching jobs, `--sort submitted|started|finished|priority|user` to change ordering, or `--since` to show jobs submitted after a relative duration (`30m`, `24h`, `7d`) or an ISO date or date and time. A date, or a date and time without a UTC offset, is read in the local time zone (a date stands for its midnight); one with an offset, such as `Z` or `+09:00`, is taken as given. The times in the output are UTC.

`qjob status <job_id>` shows one job in detail: the requested CPUs and GPUs with the IDs that were assigned, the memory request, the walltime, the times, the exit code, the script, the working directory and the log files. A failed job also shows its `Fail reason`, and a job with a recorded peak shows `Peak memory` (see [Memory limits](#memory-limits)). A job of a reservation shows it in a `Reservation` row, and a queued job that waits for more than its turn says why in a `Waiting` row (see [Jobs in a reservation](#jobs-in-a-reservation)). When a listed job belongs to a reservation, the list gets an `RSV` column with the reservation's name (`—` for the shared pool).

Additional filters:

```bash
qjob status --user alice
qjob status --all-users
qjob status --all-users --all
```

`--all-users` lists the jobs of every user and `--user USER` those of one user; any user may use both. Whose jobs "the caller's own" are is decided by the daemon, from the token: the CLI does not send `$USER`. Seeing is open to everyone; cancelling a job and reading its log are for its owner and for administrators. The CLI writes control characters in names and paths as `\xNN`.

### Cancel jobs

```bash
qjob cancel <job_id>
qjob cancel <job_id_1> <job_id_2>
qjob cancel --all
```

`qjob cancel --all` cancels the caller's own queued and running jobs, for an administrator too. The CLI first asks the daemon who the caller is (`GET /auth/whoami`) and cancels only jobs of that user; it refuses to run against a daemon that is too old to answer.

Queued jobs move directly to `cancelled`. Running jobs move to `cancelling`, and the job's supervisor sends SIGTERM to the job's process group: the script's main process and the processes it started that have not left that group. If the main process has not exited 10 seconds later, every process of the job is killed, with `cgroup.kill` (or with SIGKILL to the process group when there is no job cgroup). Whenever the main process exits, within those 10 seconds or when the job ends on its own, whatever is left of the job is killed at once (without a job cgroup, what is left in its process group). A job that exceeds its walltime is stopped the same way. A job is reported as finished only when its cgroup is empty: a job whose processes cannot die (for example processes stuck in a driver) stays `running` or `cancelling` and keeps its CPUs and GPUs until they do.

### Read logs

```bash
qjob log <job_id>
qjob log <job_id> --stderr
```

The API returns a bounded tail of the selected log stream. The default maximum is 1 MiB, and the server-side upper bound is 16 MiB. Only the job's owner and administrators get a log. The daemon serves a log only when the log file belongs to the job's user; a job whose user no longer has an account gets a 403. The log files themselves are created with mode 0600, so other users cannot read them on the file system either.

### Show resources

```bash
qjob resources
```

This prints configured totals, current usage, free resources, configured GPU IDs, the GPU IDs that are free right now, the size of the largest block of consecutive free GPU IDs, whether the memory limit is on (and effective), the configured maximum walltime, and who may create reservations (the `Reservations` row: `admin only`, or `self-service` with its limits; see [Who may reserve](#who-may-reserve)). When the host has two or more NUMA nodes, a per-node table follows with the CPUs and GPUs of each node and how many are free.

The free IDs are on the `Free GPU IDs` line (`—` when none is free) and the largest block is on the `GPU block` line. A job that requests GPUs needs a free block at least as large as its GPU request: if `GPU block` is smaller than the request, the job waits even when the `GPUs` row shows enough free devices. The `GPUs` row is a count, whereas the two GPU lines are computed from the GPUs assigned to running (and cancelling) jobs; they can disagree for as long as a job keeps running on GPU IDs that a reconfiguration removed from the configured list.

When reservations exist (see [Resource reservations](#resource-reservations)), a table of the scopes follows: the shared pool and each reservation, with its GPU IDs, its CPU IDs (as ranges), its memory and, under `USED`, how much of it running jobs hold. GPUs and CPUs count the scope's IDs that running jobs hold; memory counts the jobs that the scope started. The first table still describes the whole node, so a GPU listed as free there may belong to a reservation. Without reservations, the output is as before.

```text
$ qjob resources
RESOURCE           TOTAL      USED      FREE
--------------------------------------------
CPUs                  16         4        12
GPUs                   4         1         3
GPU IDs          0,1,2,3
Free GPU IDs       1,2,3
GPU block              3  (largest run of consecutive free GPU IDs)
Memory(MB)         65536      1024     64512
Memory limit          on
Walltime        24:00:00
Reservations  self-service (at most 2 GPUs, at most 7d)

SCOPE   GPUS  CPUS   MEM  USED
--------------------------------------------------
shared  3     12-15  16G  GPU 0/1, CPU 0/4, 1G/16G
alice   0-1   0-7    32G  GPU 1/2, CPU 4/8, 0G/32G
dave    2     8-11   16G  GPU 0/1, CPU 0/4, 0G/16G
```

Here a job of carol, started in the shared pool before alice reserved GPUs 0 and 1, still runs on GPU 0 and CPUs 0-3: its IDs count in `alice`, its 1 GB of memory in `shared`.

### Open the dashboard

```bash
qjob dash
qjob dash --refresh 1.0
```

The dashboard gets its data from the REST API only, so it needs your API token and `QJOB_API_URL`; it needs no database URL. It needs a terminal, and `--refresh` is at least 0.1 seconds. Quit with `q` or Ctrl-C.

The Resources pane has a `Free IDs` row that lists the GPU IDs that are free right now (`—` when none is free), followed by `max block N`, the size of the largest block of consecutive free IDs. The row is not shown when no GPUs are configured.

When reservations exist, a Reservations pane lists them with their members, state, GPU IDs, end (`Until`) and, for a pending one, the time by which it should be active (`Ready by`, or `no estimate`). Without reservations the pane is not shown.

## Resource reservations

On a busy server, users often agree among themselves who uses which GPUs: "I take GPUs 2 and 3 until Friday". A reservation records such an agreement in qjob, and the scheduler keeps to it. It sets GPU IDs, CPU IDs and an amount of memory aside for its members until a deadline: the members' jobs run only inside the reservation, and the jobs of other users do not run there. Everyone can see who holds what and until when.

- A reservation has a name, an owner, members, one or more GPU IDs, CPU IDs, memory and an end. The owner is always one of the members. A user can be a member of one reservation at a time.
- What no reservation holds is the *shared pool*. Users without a reservation use it through the queue as before. Reservations may take every GPU and leave the shared pool empty.
- A reservation takes effect when it is created; it cannot be made for a later time. It is *pending* until no job of another user holds its IDs any more, then *active* (see [Pending reservations](#pending-reservations)).
- First come, first served: a request that overlaps an existing reservation, or that adds a user who is already a member of another one, is refused (409) with the name, owner and end of that reservation.

Who may create and change reservations depends on the reservation mode (see [Who may reserve](#who-may-reserve)). In the default mode, `admin`, only administrators can; everyone can list and show them.

### Creating a reservation

```bash
qjob reservation create --gpu-ids 2,3 --until 2026-12-12T18:00
qjob reservation create --gpus 2 --for 3d --member bob --member carol
qjob reservation list
qjob reservation show [NAME]
```

The GPUs are named with `--gpu-ids`, or counted with `--gpus N`. Named IDs need not be consecutive, but a job inside can then use at most as many GPUs as the longest run of consecutive IDs. With `--gpus N`, qjob picks N consecutive managed GPU IDs that no reservation holds, and fixes them at creation. It prefers, in this order: the block that will be free soonest (one that is free now first, one without an estimate last), the block that spans the fewest NUMA nodes, the shortest run of unreserved IDs (best fit), a block at the end of a run, and the lowest ID. If no block is possible, the request is refused with the list of the reservations.

`--name` names the reservation; the default is the owner's user name. A name has at most 64 characters and no control character, contains no `/` and is not `.` or `..`. `--member USER` adds a member besides the owner (repeat it for more). Owners and members must exist as OS users (an unknown one is refused with a 400), but need no token. An administrator can create a reservation for another user with `--owner USER`. The commands that take a `NAME` act, without it, on the reservation you belong to.

`create` and `update` print the reservation as `show` does. In this example, a job of carol runs on GPU 0 and CPUs 0-3 of a host with 16 CPUs, GPU IDs 0-3 and 64 GB of memory, and alice, on a host whose local time is UTC+9, reserves GPUs 0 and 1 for herself and bob:

```text
$ qjob reservation create --gpu-ids 0,1 --until 12-12T18:00 --member bob
Created reservation alice
Name         : alice
Owner        : alice
Members      : alice, bob
Status       : pending
GPUs         : 0-1 (1 in use, free: 1)
CPUs         : 0-7 (4 in use)
Memory       : 32768 MB (0 MB in use)
Created      : 2026-12-05 13:41:48.752674+00:00
Activated    : —
Until        : 2026-12-12 09:00:00+00:00
Waiting for  : job fd2caa786177 (carol): GPU 0, CPU 0-3 (ends by 2026-12-05 15:41:43.266211+00:00)
Estimate     : ready by 2026-12-05 15:41:43.266211+00:00 at the latest
```

`in use` counts the reservation's IDs that running jobs hold, whoever they belong to, and the memory of the jobs it started. Then dave takes one GPU for three days, and qjob picks GPU 2, which is free; the reservation is active at once:

```text
$ qjob reservation create --gpus 1 --for 3d
Created reservation dave
...
$ qjob reservation list
NAME   OWNER  MEMBERS     STATE    GPUS  CPUS  MEM  UNTIL
--------------------------------------------------------------------------
alice  alice  alice, bob  pending  0-1   0-7   32G  2026-12-12 09:00+00:00
                          waiting for job fd2caa786177 (carol): GPU 0, CPU 0-3
                          ready by 2026-12-05 15:42+00:00 at the latest
dave   dave   dave        active   2     8-11  16G  2026-12-08 13:41+00:00

Mode: self (at most 2 GPUs, at most 7d per reservation)
```

The last line gives the reservation mode and its limits (see [Who may reserve](#who-may-reserve)); it is there also when the list is empty.

### CPUs and memory

When `--cpus` and `--mem` are left out, a reservation gets the share of its GPUs.

- **CPU count.** On each NUMA node, the physical cores, in ascending order, are divided evenly among the managed GPUs of that node; the share of a GPU, its *partition*, is a run of whole cores with all their threads. It depends only on the resource settings and the topology. A reservation gets, by default, as many CPUs as the partitions of its GPUs have. On a host with 32 CPUs and 4 GPUs on one node, that is 8 CPUs per GPU. On the two-node host of [NUMA-aware placement](#numa-aware-placement) (node 0 with CPUs 0-47 and GPUs 0-3, node 1 with CPUs 48-95 and GPUs 4-7), GPU 0 has CPUs 0-11, GPU 1 CPUs 12-23 and GPU 4 CPUs 48-59. A GPU whose node is unknown, on a host with several nodes, has no partition and counts as the managed CPUs divided by the managed GPUs.
- **CPU IDs.** `--cpus N` sets the count. The IDs are chosen at creation: from the partitions of the reservation's GPUs first, core by core in ascending order and in proportion to the GPUs on each node; when those are not enough, from what is left of the partitions of reserved GPUs on the same node, then from the partitions of unreserved GPUs on the same node (highest GPU ID first, to keep the low IDs whole for later reservations), then from the nearest other nodes. Only CPUs that no other reservation holds are taken; if there are not enough, the request is refused. The IDs stay as they are afterwards, even when the resource settings or the detected topology change.
- **Memory** is an amount, not bound to a NUMA node. The default is `⌊total memory × the reservation's GPUs ÷ managed GPUs⌋`. `--mem` takes `250G`, `512M` and the like; as for `qjob admin set-resources`, a bare number is **megabytes** (for `qjob submit --mem` it is bytes). The reservations together cannot hold more than the total memory: a request beyond it is refused with the most that can be asked for.

Users who are not administrators may ask for fewer CPUs or less memory than the share of their GPUs, but not for more, so that a single GPU cannot tie up a large part of the node. Administrators may ask for more.

### Deadlines

A reservation needs an end: give exactly one of these options. Only administrators may make one without end, with `--forever`.

| Option | End |
| --- | --- |
| `--until TIME` | At that time. A date (`2026-12-12`, meaning its midnight) or a date and time without an offset (`2026-12-12T18:00`) is local time; one with an offset (`2026-12-12T18:00Z`, `2026-12-12T18:00+09:00`) is taken as given. The year may be left out (`12-12T18:00`): it is then the next time that date comes in local time, this year or next; `02-29` is refused when that year has no 29 February. |
| `--for DURATION` | That long after the reservation first becomes active, in whole days, hours and minutes (`3d`, `12h`, `90m`, `1d12h`). Time spent pending does not count. |
| `--forever` | Never. Administrators only. |

Times are printed in UTC: in full by `show`, `create` and `update`; to the minute by the list, `qjob submit` and the dashboard, where `ready by` is rounded up so that it stays an upper bound. Until a `--for` reservation becomes active, its end shows as `3d after ready`.

When the end comes, the daemon removes the reservation at its next scheduling pass, at most `--poll-interval` seconds (default 30) later; a reservation with `--until` ends at that time even if it is still pending. Running jobs are not touched: they run to their end and count in the shared pool from then on. The members' queued jobs move to the shared queue.

### Pending reservations

The GPU IDs, CPU IDs and memory of a reservation leave the shared pool when it is created, pending or not, so no new job of another user starts on them. The reservation is pending while either of these holds:

- A running or `cancelling` job holds one of its GPU or CPU IDs, and the job is neither a member's nor one that the reservation started. qjob never stops a job for a reservation: it waits for the job to end.
- The jobs of the shared pool use more memory than the shared pool keeps once the reservation is taken out. This is rarely the case.

While a reservation is pending, nobody uses it, not even the part of it that is free: the members' queued jobs wait, and do not start in the shared pool meanwhile. The daemon checks the pending reservations, oldest first, at every scheduling pass and activates those whose conditions hold; `create` checks too, so a reservation on free IDs is active from the start. A member's job that already runs on the reservation's IDs does not keep it pending, but those IDs are not free inside the reservation until the job ends.

Below a pending reservation, the list says what it waits for:

| Line | Meaning |
| --- | --- |
| `waiting for job <id> (<user>): GPU 0, CPU 0-3` | A job of another user holds these IDs of the reservation. |
| `waiting for 8G of shared memory` | The jobs of the shared pool use this much more memory than the pool keeps. |
| `ready by <time> at the latest` | The latest time at which the reservation should become active: the later of the end of the walltime of the last job it waits for and the time at which the jobs of the shared pool, ending at their walltimes, leave enough memory. It becomes active earlier if the jobs end earlier. |
| `no estimate: job <id> has no walltime` | It waits for a job without walltime, so no time can be given. |

`qjob reservation show` gives the same with the end of each job. A reservation that waits for a job without walltime keeps its IDs and memory out of the shared pool, with no estimate, until that job ends. qjob does not resolve this by itself: the owner can release the reservation; an administrator can release it, cancel the job, or set a maximum walltime (`qjob admin set-resources --max-walltime`) so that later jobs have one.

### Jobs in a reservation

- A member's queued job belongs to the member's reservation; everyone else's belongs to the shared pool. This is decided again at every scheduling pass, so creating, releasing or ending a reservation and adding or removing members apply to the queued jobs at once. A member cannot send a job to the shared pool instead.
- A running job stays where it started. A job that its user started in the shared pool before joining a reservation, or in a reservation before leaving it, runs to its end there.
- `qjob submit` checks a member's job against the size of the reservation: its CPUs, its longest run of consecutive GPU IDs and its memory. A job that cannot fit is refused (422) with the name of the reservation and the bounds, for example `Requested GPU count 2 is out of bounds (0–1) in reservation 'alice'.` Other jobs are checked against the whole node, as before, and are not refused because the shared pool is small for the time being.
- `qjob submit` names the reservation that a job joins and, while it is pending, when it should be ready:

  ```text
  $ qjob submit train.sh
  Submitted job 7aa12586157f
  Reservation: alice (pending, ready by 2026-12-05 15:42+00:00 at the latest)
  ```

- A queued job that its reservation, or the shared pool as the reservations leave it now, cannot hold is skipped without holding up the jobs behind it, like a job that the configuration can never satisfy (see [GPU placement](#gpu-placement)). It stays `queued` and starts once its scope can hold it. This happens when a reservation is created or made smaller after the job was submitted, or when reservations leave the shared pool small for a while.

`qjob status <job_id>` shows the reservation of a job in a `Reservation` row: for a queued job, the one it belongs to; for a running job, the one that started it, while that exists. A queued job that waits for more than its turn says why in a `Waiting` row:

| `Waiting` | Meaning |
| --- | --- |
| `reservation is pending` | The job's reservation is not active yet. |
| `does not fit the reservation` | The job asks for more than its reservation holds. |
| `does not fit the shared pool` | The job asks for more than the shared pool holds now. |

```text
$ qjob status 7aa12586157f
ID           : 7aa12586157f
Name         : train
User         : bob
Status       : queued
Reservation  : alice
Waiting      : reservation is pending
...
```

### Changing, leaving and releasing

```bash
qjob reservation update [NAME] --until 2026-12-19T18:00
qjob reservation update [NAME] --add-member carol --remove-member bob
qjob reservation update [NAME] --gpu-ids 2,3,4 [--cpus N] [--mem SIZE]
qjob reservation leave [--yes]
qjob reservation release [NAME] [--yes]
```

- `--until`, `--for` and `--forever` replace the end. `--for` given to an active reservation counts from the moment of the change.
- `--add-member` and `--remove-member` change the members. The owner cannot be removed; to give a reservation to someone else, an administrator releases it and creates it again. A member who is added does not have to agree; in `self` mode, a member can leave.
- `--gpu-ids`, `--cpus` and `--mem` change the resources; `--gpus N` is for `create` only. Without `--gpu-ids`, what is not given stays as it is. With new GPU IDs, a `--cpus` or `--mem` that is left out is reset to the share of the new GPUs (give it to keep the current value). The CPU IDs are chosen again by the rules above, the CPUs that the reservation holds now counting as free. IDs taken out return to the shared pool at once; jobs of the reservation that run on them go on to their end, and their memory still counts in the reservation. The memory cannot be set below what the reservation's running jobs use (409).
- A change of resources can send an active reservation back to pending, for example when a job of another user runs on a GPU that was added. Its running jobs go on; its queued jobs wait until it is active again. A change of resources never moves an end that is already fixed. Giving `--for` to a reservation that a change sent back to pending clears its end: the duration counts again from when it becomes active.
- `leave` takes you out of the members of your reservation; the owner cannot leave. `release` deletes a reservation: its running jobs go on and count in the shared pool, its members' queued jobs move to the shared queue. Both ask for confirmation unless `--yes` is given.

```text
$ qjob reservation release dave --yes
Released reservation dave
```

Creating, changing and releasing a reservation each happen in one transaction under the lock that a scheduling pass takes, so no job of another user can slip in halfway, and each wakes the scheduler. The daemon logs a line when a reservation is created, activated, changed, released or removed at its end (`journalctl -u qjob | grep reservation`).

### Who may reserve

An administrator chooses one of two modes with `qjob admin set-resources --reservation-mode admin|self`:

| Operation | `admin` mode (default) | `self` mode |
| --- | --- | --- |
| List and show | everyone | everyone |
| Create | administrators | everyone, as the owner |
| Change, add or remove members, release | administrators | the owner and administrators |
| Leave | administrators | the member (not the owner) |

Administrators can do all of this in both modes, for every reservation, and only they can name another owner (`--owner`) or make a reservation without end (`--forever`). Two limits bind the users who are not administrators:

```bash
qjob admin set-resources --reservation-mode self --reservation-max-gpus 2 --reservation-max-time 7d
qjob admin set-resources --reservation-max-gpus none --reservation-max-time none   # no limits
```

`--reservation-max-gpus N` is the most GPUs one reservation may hold; since a user can belong to only one reservation, it is also a limit per user. `--reservation-max-time DURATION` (written as for `--for`) is the longest a reservation may last, checked when it is created or changed: `--until` must be at most that far ahead, and `--for` at most that long. Switching the mode or changing a limit leaves the existing reservations as they are. The current mode and limits are on the last line of `qjob reservation list` and on the `Reservations` row of `qjob resources`.

`self` mode assumes that the users trust each other: an owner can add any user as a member without asking, which moves that user's queued jobs into the reservation until they leave it with `qjob reservation leave`. When you enable `self` mode, set `--reservation-max-gpus` and `--reservation-max-time` too: without them, one user can reserve every GPU and renew the reservation without bound.

## Administrative Commands

| Command | Purpose |
| --- | --- |
| `qjob admin migrate [--check] [--yes]` | Create or update the database schema. Requires the database URL. |
| `qjob admin install` | Write the systemd units and the logind drop-in, reload systemd, and enable `qjob.service`. Requires root. |
| `qjob admin uninstall [--yes]` | Stop, disable, and remove the units (new and Python) and the logind drop-in. Requires root. |
| `qjob admin up` | Start `qjob.service` (and with it `qjob-jobs.service`). Requires root. |
| `qjob admin down [--kill-jobs]` | Stop `qjob.service`; running jobs keep running. With `--kill-jobs`, also stop `qjob-jobs.service`, which terminates all running jobs. Requires root. |
| `qjob admin create-token <username>` | Create a token directly in the database. Used for bootstrap or recovery; root is needed for another user. |
| `qjob admin init-token [--username USER]` | Create a token through the API. Requires an admin token. |
| `qjob admin set-resources` | Update total CPUs, GPU count or GPU IDs, memory, maximum walltime, the memory limit switch, or who may create reservations and their limits (`--reservation-mode admin\|self`, `--reservation-max-gpus N\|none`, `--reservation-max-time DURATION\|none`). Requires admin privileges. |
| `qjob admin list-jobs [--status STATE]` | List jobs across all users. Any user may run it; it is `qjob status --all-users --all`. |
| `qjob admin daemon` | Run the daemon directly, without systemd. Requires root for multi-user execution. |
| `qjob completions <bash\|zsh\|fish>` | Print the shell completion hook (see [Shell completion](#shell-completion)). |

## Job Lifecycle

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
| `spawn` | The job could not be started (for example, its user does not exist, the script could not be executed or its cgroup could not be created). When the host cannot start the job's supervisor at all, the job is not failed but goes back to the queue (see [Daemon, jobs and restarts](#daemon-jobs-and-restarts)). |
| `terminated` | The job was stopped by an external SIGTERM to its supervisor, such as a host shutdown or `qjob admin down --kill-jobs`. |
| `lost` | The supervisor disappeared without leaving a result (for example it was killed with SIGKILL). The job's processes are stopped. |

When a running job ends, the first of these rules that applies decides its state:

1. A job that was `cancelling` ends `cancelled`, whatever its exit code.
2. A job whose supervisor left no result ends `failed` with reason `lost`.
3. A job that could not be started, exceeded its walltime or was terminated ends `failed` with reason `spawn`, `walltime` or `terminated`, even if its script exited with code `0`.
4. A job in which the kernel killed processes for exceeding the memory limit, and whose script exited with a code other than `0`, ends `failed` with reason `oom`.
5. A job whose script exited with code `0` ends `done`, even if a process of the job was killed for exceeding the memory limit.
6. Any other job ends `failed` without a reason; the exit code is shown.

## Daemon, jobs and restarts

Every job is watched by its own small supervisor process, which runs in the cgroup of `qjob-jobs.service`, outside the job's cgroup. The daemon and the jobs are separate units, so:

- Stopping or restarting the daemon (`systemctl restart qjob`, `qjob admin down`, an upgrade of the executable) never signals a job. Jobs keep running under `qjob-jobs.service`, their limits stay in force, and queued jobs wait until the next start. Results of jobs that finished in the meantime are collected at the next start.
- `qjob admin down --kill-jobs`, or stopping `qjob-jobs.service`, terminates all running jobs; they end `failed` with reason `terminated`. A host shutdown does the same.
- A job cannot prevent its result from being recorded by killing all of its own processes or by running out of memory, because its supervisor is outside its cgroup.
- If the jobs unit stops while the daemon runs (for example because its holder died), systemd terminates the running jobs; they are recorded `failed` with reason `terminated` (or `lost` when a supervisor was killed before it could write the result), by the running daemon if it sees their supervisors end, otherwise at its next start. Queued jobs stay queued: before a scheduling pass starts jobs, the daemon checks that the jobs unit can take them. The daemon then exits with an error, and systemd restarts it and, through `Requires=`, the jobs unit; the queued jobs start once both are back. The daemon never silently carries on without limits.
- The same holds for any failure of the host to start a job's supervisor, such as a state directory that cannot be written or a missing executable: no job is failed for it. The job, and the other jobs that its scheduling pass was about to start, go back to the queue, and the daemon exits with an error at once. A failure that lasts gives a restart loop that loses no job (`journalctl -u qjob` shows the cause).

On start, the daemon compares the database with what is actually running and corrects the difference: a job that the database calls running but whose supervisor is gone is marked `failed` with reason `lost`.

### Logout and temporary files

systemd-logind, with `RemoveIPC=yes` (the default on some distributions), deletes a user's files in `/dev/shm` and System V IPC objects when the user's last login session ends. Jobs do not belong to a login session, so this would break jobs that use shared memory by name or keep data in `/dev/shm` when the user logs out. `qjob admin install` therefore switches `RemoveIPC` off in a logind drop-in (unless `--no-logind-config`), and the daemon warns at start-up if the effective value is still on. For the same reason, jobs do not inherit session variables such as `TMPDIR` and `XDG_RUNTIME_DIR`, and `qjob submit` warns about volatile directories.

## Memory limits

Memory limits are enforced with cgroup v2 and are on by default.

- A job submitted without `--mem` is limited to 1 GB. The request is the limit: the job's `memory.max` is the requested size, swap is disabled for the job, and when the limit is exceeded the kernel kills the whole job (`memory.oom.group`). The job ends `failed` with reason `oom`, and the neighbouring jobs are not affected.
- Files that a job writes to tmpfs count toward its limit, because tmpfs memory cannot be reclaimed. On a host where `/tmp` is a tmpfs, files written to `/tmp` and to `/dev/shm` use the job's memory.
- The page cache is counted in the job's memory but is reclaimed when the limit is reached, so reading or writing many files makes I/O slower instead of causing an OOM kill.
- `qjob status <job_id>` shows `Peak memory`, the largest value of anonymous memory plus shared memory (tmpfs and shared mappings) that the supervisor sampled, every few seconds, while the job ran. The page cache is not part of it, so it is a good guide to the `--mem` that a similar job needs; a short spike between two samples can be missed. A job for which nothing was sampled shows no peak.
- The switch is `qjob admin set-resources --enforce-mem on|off`. It affects the jobs that start afterwards. Whether limits are really in effect is shown by `qjob resources` (and by `mem_enforced` in `GET /resources`): they are not when the job cgroup has no `memory` controller, or when the daemon runs without `--job-cgroup`.

## Scheduling Model

The daemon performs a scheduling pass every `--poll-interval` seconds (default 30) and whenever a job is submitted or cancelled or has finished, or a reservation is created, changed or released. A pass:

1. Reconciles finished jobs and releases their resources.
2. Removes the reservations whose end has passed, and activates the pending reservations that no longer wait for anything (see [Resource reservations](#resource-reservations)).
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

### GPU placement

A job that requests GPUs is placed on a block of consecutive GPU IDs, and every ID in the block must be one of the configured GPU IDs. For example, GPUs 2 and 3 form a valid block for a two-GPU job, but GPUs 1 and 3 do not, even when both are free. Among the possible blocks, qjob prefers the ones that keep the job close to its CPUs (see [NUMA-aware placement](#numa-aware-placement)) and leave the large free runs intact. On a host with one NUMA node the block is chosen as follows:

- Among the runs of consecutive free IDs that are long enough, the shortest one is used (best fit), so that longer runs stay available for larger jobs. A one-GPU job therefore takes an isolated free GPU in preference to a GPU inside a longer run.
- Within a run, a block at either end of the run is preferred to one in the middle, because taking the middle splits the run in two.
- If several candidates are still equal, the one with the lowest starting ID is used.

For example, with GPUs 0 to 3 configured and GPU 2 busy, the free runs are `0,1` and `3`: a one-GPU job is placed on GPU 3 and a two-GPU job on GPUs 0 and 1.

Because a block is required, a job can wait even though enough GPUs are free in number. With GPUs 0 to 3 configured and GPUs 1 and 2 busy, GPUs 0 and 3 are free but not consecutive, so a two-GPU job waits. Such a job holds up the jobs behind it like any other blocked head job: only EASY-style backfilling can start them, and a backfilled job needs a block of consecutive free GPU IDs of its own.

Backfilling depends on an estimate of when the blocked job can start, which comes from the walltimes of the running jobs. When no estimate is possible, for example because the running jobs have no walltime, nothing behind the blocked job is started and the whole queue waits. Setting a maximum walltime with `qjob admin set-resources --max-walltime` is therefore recommended: jobs submitted without a walltime then inherit it.

A queued job that the current configuration can never satisfy is skipped instead of blocking the queue. This can happen when the administrator changes the node resources after the job was submitted, for example with a smaller `--cpus` or `--mem`, or with a `--gpu-ids` list that has shorter runs of consecutive IDs, because submission only rejects requests that the configuration at that moment cannot satisfy. The same holds for a job that its reservation, or the shared pool as the reservations leave it, cannot hold (see [Jobs in a reservation](#jobs-in-a-reservation)). The skipped job stays `queued` and starts once the configuration allows it. The daemon logs a warning for a skipped job, with a message that begins `Skipping job <job_id>` and, when reservations exist, names the scope the job does not fit; with systemd:

```bash
journalctl -u qjob | grep "Skipping job"
```

### NUMA-aware placement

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

## REST API Summary

The CLI uses the REST API internally. All endpoints except the last three require a Bearer token.

| Method | Path | Purpose |
| --- | --- | --- |
| `POST` | `/auth/token` | Create a token for an OS user. Admin only. |
| `GET` | `/auth/whoami` | The user the caller's token belongs to, and whether that user is an admin. |
| `POST` | `/jobs` | Submit a job. |
| `GET` | `/jobs` | List jobs with optional filters: the caller's own, those of `user`, or everyone's with `all_users=true`. |
| `GET` | `/jobs/{job_id}` | Get a job record. |
| `DELETE` | `/jobs/{job_id}` | Cancel a job. |
| `GET` | `/jobs/{job_id}/log` | Read stdout or stderr log tail. |
| `GET` | `/resources` | Read configured and used resources, the free GPU IDs, the largest block of consecutive free GPU IDs, the memory limit settings (`enforce_mem`, `mem_enforced`), the NUMA nodes, the reservation settings (`reservation_mode`, `reservation_max_gpus`, `reservation_max_sec`) and the shared pool (`shared`). The other fields describe the whole node. |
| `PUT` | `/resources` | Update resource limits and the reservation settings (`reservation_mode`; `reservation_max_gpus` and `reservation_max_sec`, where 0 removes the limit). Admin only. A change that would stop managing a reserved GPU or CPU ID, or leave less memory than the reservations hold, is refused (409). |
| `GET` | `/reservations` | List the reservations, and the reservation settings (`mode`, `max_gpus`, `max_sec`). |
| `POST` | `/reservations` | Create a reservation. Admin only in `admin` mode; anyone, as the owner, in `self` mode. |
| `GET` | `/reservations/{name}` | Get one reservation. |
| `PATCH` | `/reservations/{name}` | Change a reservation; only the fields given change. A request that only removes the caller from the members is a leave. |
| `DELETE` | `/reservations/{name}` | Release a reservation. |
| `GET` | `/health` | Liveness check. No token. |
| `GET` | `/openapi.json` | The OpenAPI 3.1 description. No token. |
| `GET` | `/docs` | Interactive documentation (Scalar UI). No token; its page loads a script from a CDN. |

A job record contains, besides the fields of the Python version, `walltime_sec`, `assigned_cpus`, `assigned_gpus`, `fail_reason`, `peak_mem_mb` (null when nothing was sampled), `script_path`, the absolute path of the script with symbolic links resolved, `reservation`, the reservation that a queued job belongs to or that started a running job (null for the shared pool), and `wait_reason`, why a queued job waits for more than its turn (`reservation_pending`, `exceeds_reservation` or `exceeds_shared`; otherwise null).

A reservation record contains `name`, `owner`, `members` (the owner included), `gpu_ids`, `cpu_ids`, `mem_mb`, `status` (`pending` or `active`), `created_at`, `activated_at`, `expires_at` (null without end, or before a `--for` reservation becomes active), `duration_sec` (the `--for` length while it has not started), the usage (`used_gpus`, `used_cpus`, `used_mem_mb`) and `free_gpu_ids`. A pending one adds what it waits for: `blockers` (each job with `job_id`, `user`, the `gpus` and `cpus` it holds and `ends_by`), `mem_shortfall_mb` and `ready_by` (null without estimate).

Errors are RFC 9457 problem documents (`application/problem+json`) with the message in `detail`. A missing or malformed `Authorization` header is a 401 with `Invalid or missing token.`; boolean query parameters accept only `true` and `false` (`all_users=1` is a 422); an oversized request body is a 413. For reservations, a caller whom the mode does not allow gets a 403, an unknown name a 404, an overlap with another reservation, a member of another reservation or a conflict with the resource settings a 409, a malformed value or one beyond a limit a 422, and an owner or member who is not an OS user a 400, as for `POST /auth/token`. The `detail` says what is in the way, such as the name, owner and end of the other reservation, or the most that can be asked for.

Example request:

```bash
curl -H "Authorization: Bearer $(cat ~/.config/qjob/token)" \
  http://127.0.0.1:8000/jobs
```

## Environment Variables

| Variable | Description | Default |
| --- | --- | --- |
| `QJOB_DB_URL` | PostgreSQL URL (`postgresql://` or `postgresql+psycopg://`). Required for `admin daemon`, `admin migrate` and `admin create-token`. | none |
| `QJOB_DB_POOL_SIZE` | Size of the database connection pool of the daemon. | `5` |
| `QJOB_API_URL` | Base URL used by the CLI. Must not contain credentials. | `http://127.0.0.1:8000` |
| `QJOB_TOKEN_PATH` | Path to the local API token file. | `~/.config/qjob/token` |
| `QJOB_CA_CERT` | PEM file of a certificate authority to trust, in addition to the system roots, for `https://` URLs. | none |
| `QJOB_ADMIN_USERS` | Comma-separated admin usernames. | `root` |
| `QJOB_JOB_PATH` | PATH given to every job, bypassing the per-user login-shell probe. | none |
| `QJOB_STATE_DIR` | State directory of the daemon (same as `--state-dir`). | `/var/lib/qjob` for root, else `$XDG_STATE_HOME/qjob` |
| `QJOB_JOB_CGROUP` | Delegated cgroup v2 directory in which jobs run (same as `--job-cgroup`): the cgroup of the jobs unit, whose `holder/` holds `qjob internal hold`. | none |
| `QJOB_TLS_CERT`, `QJOB_TLS_KEY` | PEM certificate chain and private key; the daemon serves HTTPS when both are set. | none |
| `QJOB_PEER_CHECK` | `on` or `off`: whether the daemon accepts a token, on a connection from its own host, only from a process of the token's user (see [Tokens and the user at the other end](#tokens-and-the-user-at-the-other-end)). | `on` |

`QJOB_DB_POOL_ENABLED` and `QJOB_DB_MAX_OVERFLOW` of the Python version are accepted and ignored: the pool is always used.

The `--env-file` option (default `.env`) loads variables from a file if it exists. Variables already set in the environment win. The default `.env` of the current directory is read only when it belongs to the invoking user or to root and nobody else can write it (its group may, when that is the user's own primary group); otherwise it is ignored with a warning. Such a file decides where the token is sent and which database an admin command uses, and the current directory may be anyone's. A file named with `--env-file` is always read. How errors in the file are handled, and what reaches jobs, is described under [Command Line Usage](#command-line-usage) and [Runtime Environment](#runtime-environment).

## Changes from the Python version

| Item | Python version | This version |
| --- | --- | --- |
| Daemon | `admin serve` (API) and `admin scheduler`, two processes and two units | `admin daemon`, one process (`qjob.service`), plus `qjob-jobs.service` for the jobs |
| Database schema | created implicitly at start-up | created and updated by `qjob admin migrate` only, in the `qjob` schema |
| `--workers` | number of uvicorn workers | removed |
| `admin install` | two units; `--enable/--no-enable` | two units and a logind drop-in; `--enable/--no-enable` removed; `--no-logind-config`, `--tls-cert`, `--tls-key` added |
| `admin down` | stops both services; jobs stop too | stops only the daemon; jobs keep running; `--kill-jobs` stops them too |
| `admin daemon` | | `--job-cgroup`, `--state-dir`, `--tls-cert`, `--tls-key` |
| `admin set-resources` | | `--enforce-mem on\|off`, `--reservation-mode admin\|self`, `--reservation-max-gpus`, `--reservation-max-time` |
| Reservations | | `qjob reservation create\|list\|show\|update\|leave\|release` (see [Resource reservations](#resource-reservations)) |
| Memory | accounted for by request only | enforced by cgroup v2 by default; peak memory recorded |
| CPU pinning | `taskset` | `cpuset` and CPU affinity |
| GPU and CPU choice | consecutive GPU IDs, lowest CPU IDs | NUMA-aware (see above) |
| Job processes | in the scheduler's cgroup; a restart stops them | in `qjob-jobs.service`; a daemon restart does not |
| `submit` | | warns about scripts and directories in temporary locations |
| Job names | any text | a name with a control character is refused (422); so is a script path or a working directory with one |
| Submitted script and working directory | read and resolved by the server, as root | read and resolved as the submitting user, by a helper process; a user without an OS account cannot submit (403) |
| Tokens | accepted from anyone who presents them | on connections from the daemon's own host, accepted only from a process of the token's user (`QJOB_PEER_CHECK`) |
| Job lists (`GET /jobs`) | an admin gets every user's jobs unless `user` is given; `user` is ignored for other users | the caller's own jobs for everyone; `user` works for everyone; the CLI no longer sends `$USER` |
| `cancel --all` | the jobs of `$USER`; every user's for an admin without `$USER` | the jobs of the token's user, as `GET /auth/whoami` names them |
| Log files | mode 0644 | mode 0600 |
| Default `.env` | read from the current directory whoever owns it | read only when it belongs to the user or root and nobody else can write it |
| `status <id>` | | also shows walltime, assigned CPU and GPU IDs, failure reason, peak memory and the script, and for a job of a reservation the reservation and why it waits |
| Job lists of `status`, `submit` and `admin list-jobs` | | a last column, `SCRIPT`, with the script's absolute path; an `RSV` column when a listed job belongs to a reservation |
| `resources` | | shows the memory limit state, a per-NUMA-node table and, when reservations exist, a per-scope table |
| `dash` | connects to the database at start-up | uses only the API; no database URL needed; shows the reservations |
| Shell completion | typer's `--install-completion`; job IDs of every user | `qjob completions <shell>` prints a hook that asks `qjob` on every Tab; job IDs of the current user only |
| Output | uncolored messages starting with `Error:` / `Warning:`; help formatted by typer and rich | colored on a terminal with cargo's palette: the help, the `error:` / `warning:` prefixes and the status word of success messages such as `Submitted`; `NO_COLOR` and `CLICOLOR_FORCE` are respected |
| API errors | JSON `{"detail": ...}` | RFC 9457 `application/problem+json`, with the same `detail` text and status codes, except that a missing or malformed `Authorization` header answers `Invalid or missing token.` instead of `Not authenticated` |
| `PUT /resources` | | refuses values the database cannot store (above 2147483647), more than 1024 GPUs (`total_gpus` or the length of `gpu_ids`) and `total_cpus` above 8192 (422); a job's walltime is bounded the same way when no maximum is set |
| API | | TLS, `/health`, `/openapi.json` (3.1), `/docs`, `/auth/whoami`, `/reservations` |
| Environment | | `QJOB_TLS_CERT`, `QJOB_TLS_KEY`, `QJOB_CA_CERT`, `QJOB_STATE_DIR`, `QJOB_JOB_CGROUP`, `QJOB_PEER_CHECK` added; `QJOB_DB_POOL_ENABLED`, `QJOB_DB_MAX_OVERFLOW` ignored; `DATABASE_URL` and the `PG*` connection variables of the daemon no longer reach jobs |
| Env file of the CLI | exported into the environment (`load_dotenv`) | read but not exported: `qjob` takes from it, when the real environment lacks them, only the variables it reads itself (the `QJOB_*` settings, `HOME`, the user name variables `LOGNAME`, `USER`, `LNAME` and `USERNAME`, `XDG_STATE_HOME`, and `TMPDIR`/`XDG_RUNTIME_DIR` for the warnings of `submit`); other entries have no effect on the `qjob` process, so proxy or CA variables for the client (`HTTPS_PROXY`, `SSL_CERT_FILE`, ...) must be set in the real environment. The daemon still passes its env file's entries to jobs |
| Env file errors | a line that cannot be parsed is skipped with a warning | the same for the default `.env`; a file named with `--env-file` must parse completely (exit code 78 for `admin daemon`) |
| Env file syntax | python-dotenv | dotenvy: `$NAME` is expanded also without braces (python-dotenv expands only `${NAME}`), and the name ends at the first character that is not a letter or digit (`$MY_VAR` is `$MY` followed by `_VAR`); an unquoted value must not contain spaces; outside single quotes a backslash must start an escape dotenvy knows. Write values that contain `$`, spaces or backslashes in single quotes: dotenvy takes them literally, and so does python-dotenv unless the value contains `${`, `\\` or `\'`. A single-quoted value must not end with a backslash (`'abc\'`): dotenvy then reads the following lines into the entry and rejects it with them, and python-dotenv cannot read it either |
| Version | 1.4.0 | 2.0.0 |

## Performance

Measured with `scripts/measure.sh` on a release build (`lto = "fat"`, `codegen-units = 1`). The script starts its own daemon, not the systemd units: a non-root daemon without `--job-cgroup` (so no cgroup work), on `127.0.0.1`, with a throw-away database. The daemon is idle, 10 seconds after it started; the supervisor is measured with one running job (`sleep 60`), 3 seconds after the job started; `qjob status` is called 100 times in a row with that job running, and the time is the mean wall-clock time of one call, from starting the process to its exit (it includes starting the executable, the HTTP request to the daemon and printing the table).

| Measurement | Result | Target |
| --- | ---: | ---: |
| Daemon resident memory (RSS), idle | 12.9 MB | 50 MB |
| Supervisor resident memory (RSS), one running job | 6.7 MB | 5 MB |
| `qjob status`, mean of 100 calls | 5.5 ms | 20 ms |

The 5 MB target for the supervisor's RSS is **not met**. RSS counts every resident page the process maps, including the pages of the shared `qjob` executable, which all supervisors (and the daemon and the CLI) map from the same file. Three more numbers from `/proc/<pid>/smaps_rollup` show what an additional job really costs:

| Process | RSS | Pss | Private | Anonymous |
| --- | ---: | ---: | ---: | ---: |
| Daemon, idle | 12.9 MB | 10.1 MB | 10.1 MB | 2.6 MB |
| Supervisor, one job running | 6.7 MB | 2.6 MB | 0.8 MB | 0.7 MB |
| Supervisor, two jobs running | 6.7 MB | 2.0 MB | 0.8 MB | 0.7 MB |

Pss (proportional set size) divides each shared page by the number of processes that map it, so it is the share of the machine's memory that the process accounts for; the Pss of the first supervisor fell from 2.6 to 2.0 MB when a second one started. Private memory (private clean plus private dirty pages) is what is freed when only that process exits, and anonymous memory is its own heap and stack. Each additional running job therefore costs under 1 MB of memory that no other process shares, plus its share of the common pages. The supervisor nevertheless stays part of the single `qjob` executable: a separate small executable would save only the pages that all supervisors share, a few megabytes in total however many jobs run, and would make installation and updates more complicated.

Run `cargo build --release && scripts/dev-env.sh scripts/measure.sh` to repeat the measurement. It never touches an installed qjob or port 8000, and removes its database and temporary files when it ends.

## Operational Notes and Limitations

- qjob is a single-node scheduler. It does not schedule across multiple machines.
- Without a job cgroup (a daemon started without `--job-cgroup`, as in development), there are no memory limits and no cgroup clean-up: a job's child that calls `setsid` is not caught when the job ends.
- GPU assignment is implemented through `CUDA_VISIBLE_DEVICES`; qjob does not enforce GPU memory limits or prevent a process from opening a GPU it was not assigned.
- CPUs are pinned (`cpuset`, CPU affinity), but CPU time is not limited by a quota.
- The backfill window is estimated from CPU, GPU, and memory counts and ignores the requirement for consecutive GPU IDs, which can only make the estimate earlier than the time the blocked job can actually start. Jobs launched earlier in the same scheduling pass, jobs that are not yet marked as started, and `cancelling` jobs are counted as releases: a `cancelling` job releases its resources at once, the others after their walltime. The estimate is a lower bound on the blocked job's start, and backfilling therefore does not delay the blocked job, only if every job releases its resources at the time the estimate expects, which for a job with a walltime is the end of its walltime. A running job without a walltime, unless it is `cancelling`, is expected never to release its resources: when the blocked job cannot fit without them, there is no estimate, and nothing behind the blocked job is started.
- With reservations, the backfill window of each scope takes the scope's current size as fixed: it does not foresee that a reservation ends, becomes active or is changed, which makes the shared pool or the reservation larger or smaller. That backfilling does not delay the blocked job therefore holds only while the scopes keep their size, just as it holds only while an administrator leaves the resource settings alone. A job that the shared pool cannot hold for the time being has no estimate while it is skipped; once the pool can hold it, it is scheduled by its effective priority like any other job and may have to wait for the jobs that run at that moment.
- A pending reservation that waits for a job without walltime has no estimate and keeps its GPUs, CPUs and memory out of the shared pool until that job ends. qjob does not resolve this by itself: the owner or an administrator has to act (see [Pending reservations](#pending-reservations)).
- Reservations constrain scheduling only. There is no cgroup or device control per reservation beyond the limits that every job gets (`cpuset`, the memory limit, `CUDA_VISIBLE_DEVICES`), and a process started outside qjob can use any GPU, reserved or not, as before. Ended reservations are not kept: once a reservation is gone, its jobs no longer show which reservation they ran in; the daemon's log records the creation, activation, changes, release and end of each reservation.
- Job logs are written next to the submitted script. Make sure that directory is persistent and writable by the user.
- The submitted script path must be meaningful on the server host. qjob does not upload script contents.
- Each user currently has at most one active API token.
- A token is tied to its user only for clients on the daemon's own host (see [Tokens and the user at the other end](#tokens-and-the-user-at-the-other-end)). There is no command to revoke a token and tokens do not expire: to revoke one, delete its row from the table `qjob.tokens`.

## Documents and checks

- `docs/smoke-test.md`: the procedure for the checks that need root on the real host (installing the units, restarts, cgroup limits, reservations, logout).
- `docs/python-test-map.md`: how each test of the Python version corresponds to a test of this version.
- `scripts/check.sh` runs formatting, lints and all tests against a private development database. `scripts/test-cgroup.sh` runs the cgroup tests in a transient unit of the user's service manager. `scripts/test-root-docker.sh` runs the root-only tests that need neither network nor host cgroups in a container.

## Claude Code Skill

`skills/qjob/SKILL.md` is a skill for Claude Code. It teaches Claude to run long or GPU work through the queue instead of starting it directly: how to write a job script, submit it, follow it and read a failure. To use it, copy the directory `skills/qjob` to `~/.claude/skills/qjob` (for one user) or to `.claude/skills/qjob` of a project. It describes qjob 2.x.

## Minimal Example

Create `train.sh`:

```bash
#!/usr/bin/env bash
#QJOB --name example
#QJOB --cpus 2 --gpus 1
#QJOB --mem 8G --walltime 00:30:00 --priority normal

set -euo pipefail

echo "job id: ${QJOB_JOB_ID}"
echo "visible GPUs: ${CUDA_VISIBLE_DEVICES}"
python train.py
```

Submit and monitor:

```bash
qjob submit train.sh
qjob status
qjob log <job_id>
```
