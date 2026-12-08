# Administration

[Documentation index](index.md) · 日本語: [administration.ja.md](administration.ja.md)

This page covers the administration of a running server: the admin commands, users and tokens, how the daemon and the jobs relate, and two optional setups. The first installation is described in [Installation and setup](installation.md), and the node's resources are set with `qjob admin set-resources` (see [Configure node resources](installation.md#5-configure-node-resources)).

## Command overview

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

## Users and tokens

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

## Running the daemon without systemd

For development or debugging, the daemon can be started directly without systemd:

```bash
sudo qjob --env-file /srv/qjob/.env admin daemon --host 127.0.0.1 --port 8000 \
  --state-dir /var/lib/qjob
```

`--job-cgroup` must name the cgroup of the jobs unit (`qjob-jobs.service`), in which the holder (`qjob internal hold`) runs in `holder/`; with any other cgroup the daemon ends as soon as it would start a job. Without `--job-cgroup` there is no job cgroup: jobs get CPU affinity only, there are no memory limits, and a process that a job leaves behind after calling `setsid` is not found when the job ends. A manually started daemon still lets jobs survive its own stop. Only one daemon may run per database: it holds a PostgreSQL advisory lock, and a second daemon (or a Python scheduler) exits instead of dispatching jobs concurrently.

`--state-dir` (`QJOB_STATE_DIR`) is where the daemon keeps the start instructions and the results of the jobs that are running. It defaults to `/var/lib/qjob` for root and to `$XDG_STATE_HOME/qjob` otherwise; the systemd unit gives it a private `StateDirectory`.

When the job cgroup lacks the `cpuset` controller, the daemon starts with a warning and pins jobs by CPU affinity only. When it lacks `memory`, memory limits cannot be enforced: `GET /resources` reports `mem_enforced: false`, `qjob resources` says so, and `--enforce-mem on` is refused. Both controllers are missing on a [host with cgroup v1](installation.md#hosts-with-cgroup-v1). Any other error while enabling the controllers stops the daemon with exit code 78, which means a configuration error; the unit does not restart on it (`RestartPreventExitStatus=78`). The same code is used for an outdated database schema.

## TLS

With `--tls-cert` and `--tls-key` (or `QJOB_TLS_CERT` and `QJOB_TLS_KEY`) the daemon serves HTTPS, TLS 1.3 only, with HTTP/2 or HTTP/1.1 negotiated by ALPN. Without them it serves plain HTTP. A client uses TLS when `QJOB_API_URL` starts with `https://`; a private certificate authority is given with `QJOB_CA_CERT` and is trusted in addition to the system roots. `QJOB_API_URL` must not contain a user name or password.
