# Installation and setup

[Documentation index](index.md) · 日本語: [installation.ja.md](installation.ja.md)

This page takes a server from nothing to a running qjob: build the executable, prepare a PostgreSQL database, then run five `qjob admin` commands. To move from the Python version, read [Migrating from the Python version](migrating-from-python.md) first.

## Requirements

- Linux 5.4 or newer with systemd and cgroup v2. Every feature needs a host that uses only cgroup v2 (the unified hierarchy); where cgroup v1 still holds the controllers, qjob runs with the limits described in [Hosts with cgroup v1](#hosts-with-cgroup-v1).
- PostgreSQL.
- A Rust toolchain to build qjob. With [rustup](https://rustup.rs), the version named in `rust-toolchain.toml` is installed automatically. Nothing else is needed at run time.
- Root privileges for the daemon when jobs must run as their submitting OS users. A daemon started without root runs every job as its own user.

## Hosts with cgroup v1

Older distributions such as Ubuntu 20.04 run systemd in its hybrid setup: cgroup v2 is mounted at `/sys/fs/cgroup/unified` and only tracks processes, while cgroup v1 holds the controllers. On such a host `stat -fc %T /sys/fs/cgroup` prints `tmpfs`; on a host that uses only cgroup v2 it prints `cgroup2fs`.

qjob does not use cgroup v1. On a hybrid host it runs with these limits:

- **No memory limits.** `--mem` counts for scheduling but is not enforced. No job ends with reason `oom`, and no peak memory is recorded. `qjob resources` shows the limit as not enforced and `--enforce-mem on` is refused. While the setting is on, the daemon logs an error at each start; `qjob admin set-resources --enforce-mem off` records that the host runs without limits.
- **CPUs by affinity only.** Jobs are pinned to their CPUs with CPU affinity, without `cpuset`. A job can change its own affinity.

Everything else works as on a host with only cgroup v2: each job runs in its own cgroup below `qjob-jobs.service`, jobs survive a restart of the daemon, and every process of a job is killed when it ends, including those that left the job's session.

`qjob admin install` finds where cgroup v2 is mounted, writes that path into `qjob.service` and names the missing controllers in a warning. The limits need a host that is booted with only cgroup v2 (the kernel parameter `systemd.unified_cgroup_hierarchy=1`); everything else on the host that uses cgroups, such as a container runtime, must then support cgroup v2 as well. After such a change, run `qjob admin install` again, because the path of the job cgroup changes with the mount. On kernels before 5.14, qjob has been tested in the hybrid setup only.

Two more things differ on older systems, without any limit for the jobs:

- Before Linux 5.14 there is no `cgroup.kill`. qjob freezes the job's cgroup, sends SIGKILL to each of its processes and thaws it again.
- Before systemd 253, `systemctl reload systemd-logind` does not work. `qjob admin install` sends systemd-logind SIGHUP instead, on which it reads its configuration again.

## Build and install

```bash
git clone https://github.com/ShineiArakawa/qjob.git
cd qjob
cargo install --locked --path crates/qjob-cli
```

`cargo install` puts the executable in `~/.cargo/bin`. `qjob admin install` writes the absolute path of the executable it is run from into the systemd units, so first copy the executable to a place that root can run, such as `/usr/local/bin`:

```bash
sudo install -m 0755 ~/.cargo/bin/qjob /usr/local/bin/qjob
```

## PostgreSQL setup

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

An existing `/srv/qjob` keeps its mode, and an existing `/srv/qjob/.env` is left alone: check that only root can read it and that it holds `QJOB_DB_URL`.

qjob keeps its tables in its own schema, `qjob`, and creates nothing implicitly. The schema is created and updated only by `qjob admin migrate`:

```bash
qjob admin migrate --check    # changes nothing: reports the connection, the CREATE privilege and the pending migrations
qjob admin migrate            # shows what will be applied and asks for confirmation (--yes to skip)
```

`migrate` takes the scheduler's lock before it applies anything, so it refuses to run while a daemon is using the database. It never prints the database password. The daemon and `admin create-token` do not migrate; against an old or unknown schema they stop with a message that points to `qjob admin migrate`.

## Initial setup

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

- `qjob.service`, the daemon. It runs `qjob admin daemon --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service ...`, restarts on failure, and requires the second unit. The path is that of the jobs unit in the host's cgroup v2 hierarchy; on a [host with cgroup v1](#hosts-with-cgroup-v1) it starts with `/sys/fs/cgroup/unified`.
- `qjob-jobs.service`, the container of the jobs. It runs `qjob internal hold`, a process that only keeps the unit and its delegated cgroup alive. Every job runs in a cgroup below this unit.

It also writes a drop-in for systemd-logind that sets `RemoveIPC=no` (see [Logout and temporary files](administration.md#logout-and-temporary-files)), reloads systemd, and enables `qjob.service` for boot. `--no-logind-config` skips the logind part. The `--env-file` path is made absolute and written into the unit, so that `QJOB_DB_URL` and other variables are loaded. The options of the daemon can be pinned in the unit:

```bash
sudo qjob admin install --env-file /srv/qjob/.env \
  --host 127.0.0.1 --port 8000 --log-level info \
  --poll-interval 30 --max-workers 64 \
  --tls-cert /srv/qjob/tls/cert.pem --tls-key /srv/qjob/tls/key.pem
```

`qjob admin install` refuses to run while the units of the Python version (`qjob-server.service`, `qjob-scheduler.service`) exist; see [Migrating from the Python version](migrating-from-python.md). Use `systemctl cat qjob.service qjob-jobs.service` to see the result.

**Note on server binding:** By default, the daemon listens on `127.0.0.1:8000`. This is appropriate for single-node deployments where users access qjob on the same host. If binding to a non-local interface, place the service behind an appropriate network security boundary, and use TLS (see [TLS](administration.md#tls)).

### 3. Start the daemon

```bash
sudo qjob admin up
```

This starts `qjob.service`, and with it `qjob-jobs.service`. To stop the daemon, see [Daemon, jobs and restarts](administration.md#daemon-jobs-and-restarts). To remove the units (new and old) and the logind drop-in:

```bash
sudo qjob admin uninstall
```

`uninstall` asks for confirmation if `qjob-jobs.service` is active, because stopping it terminates the running jobs (`--yes` skips the question).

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

Multi-GPU jobs are placed only on consecutive GPU IDs (see [GPU placement](scheduling.md#gpu-placement)). When the configured IDs have gaps, the largest multi-GPU job is therefore limited by the longest run of consecutive IDs, and a job that requests more GPUs than that is rejected when it is submitted. With `0,2,5`, for example, no two IDs are consecutive, so a job cannot request two or more GPUs; with `0,1,2,5`, a job can request up to three.

GPU IDs are treated in ascending order, not in the order in which they were listed. Both `CUDA_VISIBLE_DEVICES` and the free GPU IDs that qjob reports are always ascending. Three places keep the order in which the administrator entered the IDs: the `GPU IDs` line of `qjob resources`, the output of `qjob admin set-resources` (which prints the same table), and the `gpu_ids` field of the API.

A maximum per-job walltime can also be configured:

```bash
qjob admin set-resources --max-walltime 24:00:00
```

If a maximum walltime is configured, submitted jobs without an explicit walltime inherit that maximum. Jobs requesting a longer walltime are rejected.

The memory limit of jobs can be switched with `--enforce-mem on|off` (see [Memory limits](job-lifecycle.md#memory-limits)). A change affects the jobs that start afterwards.

Who may create reservations, and how large and how long theirs may be, is set with `--reservation-mode`, `--reservation-max-gpus` and `--reservation-max-time` (see [Who may reserve](reservations.md#who-may-reserve)). While reservations exist, a change that would stop managing a GPU or CPU ID that a reservation holds, or set `--mem` below the memory that the reservations hold together, is refused with the names of the reservations in the way.

## Updating the executable

A running executable cannot be overwritten in place with `cp` ("Text file busy"). Replace the installed file with the coreutils `install` command, which writes a new file and renames it over the old one, and restart the daemon:

```bash
sudo install -m 0755 target/release/qjob /usr/local/bin/qjob
sudo systemctl restart qjob
```

Restarting `qjob.service` does not touch running jobs (see [Daemon, jobs and restarts](administration.md#daemon-jobs-and-restarts)). Supervisors that were started earlier keep running the old executable until their jobs finish. If the path of the executable changes, run `qjob admin install` again so that the units name the new path.
