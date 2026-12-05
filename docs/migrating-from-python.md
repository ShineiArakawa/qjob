# Migrating from the Python version

[Documentation index](index.md) · 日本語: [migrating-from-python.ja.md](migrating-from-python.ja.md)

qjob 1.x was written in Python and remains available on the `release/python` branch. qjob 2.0 is a Rust implementation. This page describes how to move a server from one to the other, and lists what changed.

The Rust version uses a new database schema (`qjob`) beside the Python tables (`public`), and different systemd units. **Running and queued jobs are not carried over**, and neither are tokens or the resource settings. Plan a maintenance window.

Who runs what: `qjob admin migrate`, `install`, `uninstall`, `up`, `down` and `create-token` for other users are run by root (`sudo`), with the database URL taken from the root-only env file (`--env-file /srv/qjob/.env`). `qjob admin list-jobs` (step 2) and `qjob admin set-resources` (step 5) are run by the admin user: `list-jobs` with the Python executable and the existing token, `set-resources` with the Rust executable and the new token created in step 5. Before step 1, install the Rust `qjob` (see [Installation](installation.md#build-and-install)) and make sure that the `qjob` found first on `PATH` is the new one, **for root as well** (`sudo which qjob`; `sudo` may use a different `PATH` than your shell, in which case give the full path `/usr/local/bin/qjob`). The Python executable is typically in a virtual environment and has the same name; `qjob --version` prints `2.0.0` for this version. `qjob admin install` writes the path of the executable it is run from into the units.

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
| Reservations | | `qjob reservation create\|list\|show\|update\|leave\|release` (see [Resource reservations](reservations.md)) |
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
