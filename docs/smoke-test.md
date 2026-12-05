# Smoke test on the real host

日本語: [smoke-test.ja.md](smoke-test.ja.md)

This is the procedure for the checks that need root on the real host: privilege dropping, `cpuset`, system units, restarts, the recovery after the holder process dies, reservations between two users, logind and SSH logout. The automated tests cannot do these, because the development environment has no root. Each step gives the commands to copy and the result to expect.

> **WARNING: most of this procedure changes the system.**
>
> - **Part A** (steps 1 to 3) does not install or change anything, and does not touch the installed services, their units or the production database. It does start things: a container that runs tests as root (step 1), the test suite run as root on the host (step 2), a transient system unit `qjob-smoke-cgroup.service` with delegated cgroups and units named `qjob-test-jobs-root-*` that the tests create and remove (step 3), and a throw-away PostgreSQL role with a database of its own, which creates and drops test databases. The tests start processes as root and as the user `nobody`. Run it when the host is quiet.
> - **Part B** (steps 4 to 15) installs systemd units, writes a systemd-logind drop-in, starts and stops services, and sets limits. **`qjob admin install` refuses to run while the units of the Python version (`qjob-server.service`, `qjob-scheduler.service`) exist, and `qjob admin uninstall` removes them. Running Part B on a host that runs the Python version therefore takes the production qjob out of service, and stopping its scheduler terminates the jobs that are running.** Do Part B only in the planned maintenance window, with no running or queued job, and read "Going back" at the end first.
> - Part B uses a test database and a test port (8100) wherever a step allows it, so that it does not touch production data. The units, the logind drop-in and the cgroups are system-wide and cannot be separated from production.
> - Steps 5 to 14 need a second terminal: from step 5 on, your own shell and a shell of the test account are open side by side (steps 11 and 12 use both). Step 12 needs a third terminal, for a shell of a second test account. Step 14 needs an SSH login to the host as the test account. Step 15 removes what Part B installed.

Prerequisites: `jq`, `curl`, `docker` (step 1 only), `systemd-run`, `busctl`, `loginctl`, `pgrep`, `ssh` (step 14; your public key for the test account is installed in step 4, after the account is created), `sudo`, the Rust toolchain, and PostgreSQL with `psql` run through `sudo -u postgres`.

Conventions used below: `qjobsmoke` is a **dedicated test account created in step 4** (not a real user: step 5 overwrites her token file), who submits jobs, and `qjobsmoke2` a second one, created with her, for the reservation of step 12; `/srv/qjob` is a persistent directory (not `/tmp`), `qjob_smoke` is the test database, and `QJOB` is the executable under test.

```bash
cd /path/to/qjob                      # the checkout of the Rust version
cargo build --release
export QJOB=/usr/local/bin/qjob       # where Part B installs it
```

---

## Part A. Root-only automated tests (no system change)

### 1. The root-only tests that need neither the network nor host cgroups

```bash
scripts/test-root-docker.sh
```

It builds the test executables, then runs three groups as root in a container with `--network none`: `credentials_are_dropped` (qjob-spawn), the `root_` token-file tests (qjob), and `runs_as_a_numeric_identity` (supervise). It needs Docker and the image `ubuntu:26.04` locally.

Expected: the summary ends with

```text
== Summary (ubuntu:26.04, as root, --network none)
qjob-spawn credentials_are_dropped         1 passed, 0 failed, exit 0: ok
qjob root_ (token files)                   3 passed, 0 failed, exit 0: ok
supervise runs_as_a_numeric_identity       1 passed, 0 failed, exit 0: ok
all groups passed
```

and the exit status is 0. The command fails if a test fails or a group runs no test.

### 2. All tests marked `requires root`, on the host

The tests that use a database need a PostgreSQL role that may create databases; `sqlx::test` creates and drops one database per test. It keeps its bookkeeping (the schema `_sqlx_test`) in the database that `DATABASE_URL` names, so the role needs a database of its own: it may not create a schema in `postgres`. Create a throw-away role and its database (never use the production role); the check stops you if a name is taken:

```bash
if sudo -u postgres psql -tAc "SELECT 1 FROM pg_roles WHERE rolname = 'qjobtest' UNION ALL SELECT 1 FROM pg_database WHERE datname = 'qjobtest'" | grep -q 1; then
  echo "STOP: a PostgreSQL role or database qjobtest already exists; do not continue (the end of Part A would drop it). Choose another name everywhere." >&2
else
  sudo -u postgres psql -v ON_ERROR_STOP=1 \
    -c "CREATE ROLE qjobtest LOGIN CREATEDB PASSWORD 'testpass'" \
    -c "COMMENT ON ROLE qjobtest IS 'qjob-smoke-test'" \
    -c "CREATE DATABASE qjobtest OWNER qjobtest" \
    -c "COMMENT ON DATABASE qjobtest IS 'qjob-smoke-test'" && echo "created qjobtest"
fi
export DATABASE_URL=postgres://qjobtest:testpass@127.0.0.1:5432/qjobtest
```

If it printed `STOP`, do not run anything below. The comments mark the role and the database as created here; the end of Part A drops only a role with this mark, together with its databases.

Build as yourself, so that nothing is built as root, then run as root. Both commands go through `sudo` with the same preserved variables, so that the build sees the environment root will see. A variable that a build script watches and `sudo` drops (for example `PKG_CONFIG_PATH`, which `aws-lc-sys` watches) would otherwise make root recompile and leave root-owned files in `target/`. The seven cgroup tests that run in the user's service manager (`scripts/test-cgroup.sh`) and the two root cgroup tests (step 3) are skipped here:

```bash
export SQLX_OFFLINE=true RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup} CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
KEEP=DATABASE_URL,SQLX_OFFLINE,PATH,RUSTUP_HOME,CARGO_HOME,CARGO_TARGET_DIR
sudo --preserve-env=$KEEP -u "$USER" env HOME="$HOME" cargo test --workspace --no-run
git status --short target | head -n 1                 # target/ is ignored; nothing to commit
sudo --preserve-env=$KEEP env HOME="$HOME" CARGO_NET_OFFLINE=true \
  cargo test --workspace -- --ignored \
  --skip holder_moves_into_subgroup --skip memory_limit_kills_the_job \
  --skip peak_memory_is_recorded --skip page_cache_does_not_inflate_the_peak \
  --skip escaped_processes_are_killed --skip limits_survive_daemon_restart \
  --skip stopping_the_jobs_unit_terminates_jobs \
  --skip cpuset_is_applied --skip job_runs_as_its_owner
find target ! -user "$USER" | head -n 3               # expect no output: nothing root-owned
```

Expected: the root run compiles nothing (no `Compiling` line), every `test result:` line says `ok` with `0 failed`, and these tests are among the passed ones: `credentials_are_dropped`, `runs_as_a_numeric_identity`, `root_writes_the_file_as_the_account`, `root_does_not_follow_a_planted_symlink_into_root_territory`, `root_does_not_write_through_a_symlinked_token_file`. If `find` prints paths, give them back with `sudo chown -R "$USER": target` and report the `Compiling` lines of the root run.

### 3. The two root cgroup tests

`cpuset_is_applied` (the job's `cpuset.cpus` equals the assigned CPUs) and `job_runs_as_its_owner` (the job runs as the submitting user and its logs belong to that user) must run as root in a delegated unit of the system manager. Build the test executable as yourself, then run it in a transient unit:

```bash
BIN=$(SQLX_OFFLINE=true cargo test -p qjob --test cgroup --no-run --message-format=json 2>/dev/null |
  jq -r 'select(.reason == "compiler-artifact" and .profile.test == true and .target.name == "cgroup") | .executable')
sudo --preserve-env=DATABASE_URL systemd-run --wait --collect --pipe --quiet --same-dir \
  --unit qjob-smoke-cgroup -p Delegate=yes -p RuntimeMaxSec=300 \
  -E DATABASE_URL -E SQLX_OFFLINE=true \
  "$BIN" --ignored --exact cpuset_is_applied job_runs_as_its_owner --test-threads 1
```

Expected: `test result: ok. 2 passed; 0 failed; ...` and exit status 0. The tests create their own units named `qjob-test-jobs-root-*`; `systemctl list-units 'qjob-test-*'` shows none afterwards.

Drop the role and its databases when you are done with Part A and do not need them any more. Every database the role owns was created by step 2 or by the tests: `qjobtest`, and any `_sqlx_test_*` that a failed test left behind.

```bash
if sudo -u postgres psql -tAc "SELECT shobj_description(oid, 'pg_authid') FROM pg_roles WHERE rolname = 'qjobtest'" | grep -qx qjob-smoke-test; then
  for db in $(sudo -u postgres psql -tAc "SELECT datname FROM pg_database WHERE datdba = 'qjobtest'::regrole"); do
    sudo -u postgres dropdb "$db" && echo "dropped database $db"
  done
  sudo -u postgres psql -c "DROP OWNED BY qjobtest" -c "DROP ROLE qjobtest"
else
  echo "qjobtest was not created by step 2 of this procedure: not dropped" >&2
fi
unset DATABASE_URL KEEP
```

Expected: `dropped database qjobtest` (and one line for each leftover `_sqlx_test_*`), `DROP OWNED` and `DROP ROLE`; `sudo -u postgres psql -tAc "SELECT count(*) FROM pg_roles WHERE rolname = 'qjobtest'"` then prints `0`.

---

## Part B. The installed system (changes the system)

Before you begin: no job is running or queued, you have a backup of the production database (`pg_dump`), and you have read "Going back". Your shell needs the settings of the first block of this document (the checkout as the current directory, and `QJOB`); if you start Part B in a new shell, run that block again first.

### 4. A test database and the migration

First create the two dedicated test accounts (the check stops you if a name is taken), then the test database and an env file for it. The daemon will read this file, so `QJOB_ADMIN_USERS` names the admin of the test.

```bash
if id qjobsmoke >/dev/null 2>&1 || id qjobsmoke2 >/dev/null 2>&1; then
  echo "STOP: the account qjobsmoke or qjobsmoke2 already exists; do not continue (step 15 would remove it). Choose other names everywhere." >&2
else
  sudo useradd -m -s /bin/bash -c qjob-smoke-test-account qjobsmoke && echo "created qjobsmoke"
  sudo useradd -m -s /bin/bash -c qjob-smoke-test-account qjobsmoke2 && echo "created qjobsmoke2"
fi
```

If it printed `STOP`, do not run anything below. Otherwise it printed `created qjobsmoke` and `created qjobsmoke2`; the accounts' comment field marks them as created here, and step 15 removes only an account that has this mark.

Install your SSH public key for qjobsmoke now, for the SSH login of step 14 (`/path/to/your_key.pub` stands for your public key file on this host). As in step 15, it is installed only for an account that has this mark:

```bash
if getent passwd qjobsmoke | grep -q ':qjob-smoke-test-account:'; then
  sudo install -d -m 0700 -o qjobsmoke -g "$(id -gn qjobsmoke)" ~qjobsmoke/.ssh
  sudo install -m 0600 -o qjobsmoke -g "$(id -gn qjobsmoke)" /path/to/your_key.pub ~qjobsmoke/.ssh/authorized_keys
else
  echo "qjobsmoke was not created by step 4 of this procedure: no key installed" >&2
fi
```

Then the test role and database, and the test directory, with the same kind of check:

```bash
if sudo -u postgres psql -tAc "SELECT 1 FROM pg_roles WHERE rolname = 'qjob_smoke' UNION ALL SELECT 1 FROM pg_database WHERE datname = 'qjob_smoke'" | grep -q 1; then
  echo "STOP: a PostgreSQL role or database qjob_smoke already exists; do not continue (step 15 would drop it)." >&2
elif sudo test -e /srv/qjob/smoke -o -e /srv/qjob/smoke.env; then
  echo "STOP: /srv/qjob/smoke or /srv/qjob/smoke.env already exists; do not continue (step 15 would remove it)." >&2
else
  sudo -u postgres psql -v ON_ERROR_STOP=1 \
    -c "CREATE ROLE qjob_smoke LOGIN PASSWORD 'smokepass'" \
    -c "COMMENT ON ROLE qjob_smoke IS 'qjob-smoke-test'" \
    -c "CREATE DATABASE qjob_smoke OWNER qjob_smoke" \
    -c "COMMENT ON DATABASE qjob_smoke IS 'qjob-smoke-test'" && echo "created qjob_smoke"
fi
```

If it printed `STOP`, do not run anything below; otherwise it printed `created qjob_smoke`. The comments mark the role and the database as created here; step 15 drops only what has this mark. An existing `/srv/qjob` is used as it is (its mode is not changed):

```bash
sudo mkdir -p /srv/qjob
sudo install -d -m 0755 -o qjobsmoke -g "$(id -gn qjobsmoke)" /srv/qjob/smoke
sudo install -m 0600 /dev/null /srv/qjob/smoke.env
sudo tee /srv/qjob/smoke.env >/dev/null <<'EOF'
QJOB_DB_URL=postgresql://qjob_smoke:smokepass@127.0.0.1:5432/qjob_smoke
QJOB_ADMIN_USERS=qjobsmoke
EOF
sudo install -m 0755 target/release/qjob "$QJOB"
```

Check, then migrate:

```bash
sudo "$QJOB" --env-file /srv/qjob/smoke.env admin migrate --check
sudo "$QJOB" --env-file /srv/qjob/smoke.env admin migrate
```

Expected for `--check`: a `Database:` line with the host and database name and no password, `CREATE privilege: yes`, and a `Pending migrations (N):` list; exit status 0; nothing is created (run `--check` again and it lists the same migrations). Expected for `migrate`: the same listing, the question `Apply these migrations? [y/N]`, and after `y`, `Applied N migration(s).` A third run (`migrate --check`) says `The schema is up to date.`

### 5. Install, start, token, resources

If the Python units exist, `install` stops with a message that names the unit and tells you to run `qjob admin uninstall` first. That is the point of no return of the window: uninstalling removes the Python units and stops their jobs.

```bash
sudo "$QJOB" admin uninstall           # only when the Python units exist; answer y
sudo "$QJOB" admin install --env-file /srv/qjob/smoke.env --port 8100 --poll-interval 2
systemctl cat qjob.service qjob-jobs.service
sudo "$QJOB" admin up
sudo "$QJOB" --env-file /srv/qjob/smoke.env admin create-token qjobsmoke
```

From here on, keep two shells: yours, for the commands that start with `sudo`, and a second one for qjobsmoke, who is the admin of this test (`QJOB_ADMIN_USERS`), for the `qjob` commands of the test (qjobsmoke does not need `sudo` rights). Each code block below says in which of the two it runs; a variable set in one shell does not exist in the other. Open the shell for qjobsmoke in a second terminal and keep it for the following steps:

```bash
sudo -u qjobsmoke -H bash --login
export QJOB_API_URL=http://127.0.0.1:8100
export QJOB=/usr/local/bin/qjob
cd /srv/qjob/smoke
$QJOB admin set-resources --cpus 8 --gpus 2 --mem 16G --max-walltime 01:00:00
```

Adjust `--cpus`, `--gpus` and `--mem` to the host (at least 4 CPUs are needed below); `--cpus` must not exceed the CPUs the host has.

Expected:

- `install` prints `Written /etc/systemd/system/qjob-jobs.service`, `Written /etc/systemd/system/qjob.service`, `Written /etc/systemd/logind.conf.d/50-qjob.conf`, `Reloaded systemd daemon.`, a line about `RemoveIPC=no` and `Service enabled (will start on boot).`
- `systemctl cat` shows `qjob-jobs.service` with `Type=notify`, `ExecStart=/usr/local/bin/qjob internal hold`, `Delegate=yes`, `OOMPolicy=continue`, `OOMScoreAdjust=-1000`, and `qjob.service` with `Requires=qjob-jobs.service`, `ExecStart=/usr/local/bin/qjob --env-file /srv/qjob/smoke.env admin daemon --job-cgroup /sys/fs/cgroup/system.slice/qjob-jobs.service --host 127.0.0.1 --port 8100 ...`, `Restart=on-failure`, `RestartPreventExitStatus=78`, `KillMode=mixed`, `StateDirectory=qjob`.
- `up` prints `qjob started.`; `systemctl is-active qjob.service qjob-jobs.service` prints `active` twice; `sudo systemctl status qjob` shows a `Status:` line such as `0 running, 0 queued`.
- `create-token` prints `Token for qjobsmoke: ...` and `Token saved to` qjobsmoke's `~/.config/qjob/token`; the file belongs to qjobsmoke.
- `set-resources` prints `Resources updated.` and a table whose `Memory limit` row says `on` (not `on (not enforced: ...)`).

In the test account's shell:

```bash
$QJOB resources
```

In your shell:

```bash
sudo journalctl -u qjob --since "5 min ago" --no-pager | tail -n 20
```

Expected: no `ERROR` line. There may be a warning if the job cgroup lacks `cpuset`; then the `cpuset:` check of step 6 does not apply (the rest of step 6 is still done), and `cpuset.cpus` checks in later steps are skipped.

### 6. A job gets the CPUs, GPUs and identity it was assigned

In the test account's shell:

```bash
cat > assign.sh <<'EOF'
#!/usr/bin/env bash
#QJOB --name assign --cpus 2 --gpus 1 --mem 512M
id
nproc
echo "cpuset: $(cat /sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/cpuset.cpus.effective)"
echo "CUDA_VISIBLE_DEVICES=$CUDA_VISIBLE_DEVICES"
echo "CUDA_DEVICE_ORDER=$CUDA_DEVICE_ORDER"
sleep 5
EOF
$QJOB submit assign.sh
```

Note the job ID from `Submitted job <id>`, wait for the job to finish, then, in the same shell:

```bash
JOB=<id>
$QJOB status $JOB
$QJOB log $JOB
```

Expected:

- `status` prints one `label : value` line per field, with the labels padded to 12 characters, including `Status       : done`, `CPUs         : 2 (IDs a,b)`, `GPUs         : 1 (IDs g)`, `Memory       : 512 MB`, and a `Peak memory  : <n> MB` line (the job is short, so the line can be missing if no sample was taken).
- The log shows `uid=<qjobsmoke's uid>(qjobsmoke) gid=...` with qjobsmoke's groups (not root), `2` for `nproc`, a `cpuset:` line that lists exactly the CPUs of `status` (for example `4-5`), and `CUDA_VISIBLE_DEVICES=g` with the GPU ID of `status`, and `CUDA_DEVICE_ORDER=PCI_BUS_ID`.
- On a host with several NUMA nodes, `qjob resources` shows a per-node table, and the assigned CPUs are on the node of the assigned GPU (compare with `lscpu -e=CPU,NODE`, `nvidia-smi topo -m`).

### 7. A job over its memory limit is killed alone

In the test account's shell, submit a job that stays running as the neighbour, then one that exceeds its limit (`tail /dev/zero` reads an endless line into memory):

```bash
printf '#!/usr/bin/env bash\n#QJOB --name neighbour --mem 256M\nsleep 300\n' > neighbour.sh
printf '#!/usr/bin/env bash\n#QJOB --name hog --mem 256M\ntail /dev/zero\n' > hog.sh
$QJOB submit neighbour.sh
$QJOB submit hog.sh
sleep 15
$QJOB status
$QJOB status <hog id>
```

Expected (the table columns are `ID`, `NAME`, `STATUS`, ...): `hog` is `failed`; its detail shows `Fail reason  : oom` and `Peak memory  : <n> MB` with n close to 256; `neighbour` is still `running`. `sudo journalctl -u qjob --since "2 min ago"` shows no error. Cancel the neighbour (`$QJOB cancel <neighbour id>`) before you continue.

### 8. Limits survive a restart of the daemon and `daemon-reexec`

In the test account's shell, start a job that stays running and note its cgroup:

```bash
printf '#!/usr/bin/env bash\n#QJOB --name stay --cpus 2 --mem 300M\nsleep 600\n' > stay.sh
$QJOB submit stay.sh
STAY=<id>
CG=/sys/fs/cgroup/system.slice/qjob-jobs.service/job-$STAY
cat $CG/memory.max $CG/cpuset.cpus | tee /tmp/before.txt
```

Expected: `memory.max` is `314572800` (300 MiB) and `cpuset.cpus` lists two CPUs (the same as `status $STAY`).

Then, in your shell, where `STAY` and `CG` do not exist yet: assign the job ID you noted to `STAY` and set `CG` as above, then restart:

```bash
STAY=<id>
CG=/sys/fs/cgroup/system.slice/qjob-jobs.service/job-$STAY
sudo systemctl restart qjob
sleep 10
cat $CG/memory.max $CG/cpuset.cpus | diff - /tmp/before.txt && echo same
sudo systemctl daemon-reexec
sleep 5
cat $CG/memory.max $CG/cpuset.cpus | diff - /tmp/before.txt && echo same
```

Then, in the test account's shell:

```bash
$QJOB status $STAY
```

Expected: `same` twice; the job is still `running` with the same process (`pgrep -u qjobsmoke -f 'sleep 600'` prints the same PID before and after); `systemctl is-active qjob-jobs.service` stays `active`. Remove `/tmp/before.txt` in the test account's shell, which owns it. Leave `stay` running for the next step.

### 9. The holder process dies

The process of `qjob-jobs.service` keeps the unit alive. If it dies, systemd stops the unit and terminates its jobs; the daemon notices, exits and is restarted, and the unit is created again. Queued jobs must stay queued through this, and must not be failed by a daemon that tries to start them in a unit that is going away.

First queue, in the test account's shell, two jobs that cannot start yet: each asks for all the memory, of which `stay` holds 300 MB.

```bash
MEM=$(curl -s -H "Authorization: Bearer $(cat ~/.config/qjob/token)" "$QJOB_API_URL/resources" | jq .total_mem_mb)
printf '#!/usr/bin/env bash\n#QJOB --name wait --mem %sM\nsleep 10\n' "$MEM" > wait.sh
$QJOB submit wait.sh
$QJOB submit wait.sh
$QJOB status
```

Expected: both `wait` jobs are `queued`. Note their IDs and assign them in the same shell (`W1=<first id>`, `W2=<second id>`). Then, in your shell, kill the holder:

```bash
sudo systemctl show -p MainPID qjob-jobs.service
sudo kill -9 $(systemctl show -p MainPID --value qjob-jobs.service)
sleep 20
systemctl is-active qjob.service qjob-jobs.service
systemctl show -p MainPID qjob-jobs.service
sudo journalctl -u qjob --since "1 min ago" --no-pager | tail -n 20
```

Then, in the test account's shell:

```bash
$QJOB status $STAY
$QJOB status
```

Expected: both units are `active` again after at most 20 seconds, `MainPID` of the jobs unit is a new number, the journal shows the daemon exiting with an error about the job cgroup (`is gone` or `cannot take jobs`) and being restarted (`Restart=on-failure`, 5 seconds), and `stay` is `failed` with `Fail reason` `terminated` or `lost`. No `sleep 600` process of qjobsmoke remains (`pgrep -u qjobsmoke -f 'sleep 600'` prints nothing). Neither `wait` job is `failed`, and the journal has no `cannot start the job` line for them: each is `queued`, `running` or `done`. They start once the daemon is back, one after the other, and both are done within a minute. Check it in the test account's shell:

```bash
$QJOB status $W1
$QJOB status $W2
```

Expected: both `Status       : done`. A new job runs normally (`$QJOB submit assign.sh` ends `done`).

### 10. `qjob admin down` does not stop jobs; `--kill-jobs` does

In the test account's shell:

```bash
printf '#!/usr/bin/env bash\n#QJOB --name long --mem 128M\nsleep 900\n' > long.sh
$QJOB submit long.sh
LONG=<id>
```

In your shell, note when this step starts (step 13 reads the journal from there; `STEP10` exists only in this shell), then stop the daemon:

```bash
STEP10=$(date '+%Y-%m-%d %H:%M:%S')
sudo "$QJOB" admin down
systemctl is-active qjob.service qjob-jobs.service
pgrep -u qjobsmoke -f 'sleep 900'
sudo "$QJOB" admin up
sleep 10
```

Then, in the test account's shell:

```bash
$QJOB status $LONG
```

Expected: `down` prints `qjob stopped; running jobs continue. Use ...`; the daemon is `inactive` and the jobs unit `active`; the `sleep 900` process is still there; after `up`, the job is still `running` (its original start time).

In your shell:

```bash
sudo "$QJOB" admin down --kill-jobs
systemctl is-active qjob.service qjob-jobs.service
pgrep -u qjobsmoke -f 'sleep 900'
sudo "$QJOB" admin up
sleep 15
```

Then, in the test account's shell:

```bash
$QJOB status $LONG
```

Expected: `down --kill-jobs` prints `qjob stopped; all running jobs were terminated.`; both units are `inactive`; no `sleep 900` process remains; after `up`, `long` is `failed` with `Fail reason  : terminated`.

### 11. `qjob dash` leaves the terminal usable

Run this in the test account's shell, in a real terminal (not in a pipe), once for each way of leaving. After each, type a few characters and check that they are echoed, the cursor is visible and the screen is back to the normal one with your earlier output.

```bash
$QJOB dash --refresh 1        # leave with q
$QJOB dash --refresh 1        # leave with Ctrl-C
$QJOB dash --refresh 1        # leave with: sudo kill -TERM <pid> from your shell
```

For the third, use your shell, in the other terminal: find the PID with `pgrep -u qjobsmoke -f 'qjob dash'` and send the signal with `sudo kill -TERM <pid>` (the process belongs to qjobsmoke).

Expected: the dashboard shows the header, `Resources`/`Statistics`, `Running`, `Queued`, `Recently Completed` and a footer, and refreshes every second; in all three cases the shell prompt comes back with a normal terminal (`stty -a` shows `echo` and `icanon`). A broken terminal after any of them is a failure; run `reset` and report it.

### 12. A reservation waits for another user's job, then holds its members' jobs

Two users take part: qjobsmoke, the admin of the test, runs a job on a GPU, and qjobsmoke2, an ordinary user, reserves that GPU in `self` mode. The reservation must wait for the job, become active when it ends, run qjobsmoke2's job on its own GPU and CPUs only, and end by itself without stopping that job. Two GPU IDs are enough (`--gpus 2` in step 5); they need not be real GPUs, because only `CUDA_VISIBLE_DEVICES` and the job's `cpuset` are checked.

In your shell, note when this step starts (the journal checks at its end begin there; `STEP12` exists only in this shell), then give qjobsmoke2 a token and a directory:

```bash
STEP12=$(date '+%Y-%m-%d %H:%M:%S')
sudo "$QJOB" --env-file /srv/qjob/smoke.env admin create-token qjobsmoke2
sudo install -d -m 0755 -o qjobsmoke2 -g "$(id -gn qjobsmoke2)" /srv/qjob/smoke/other
```

Expected: `Token for qjobsmoke2: ...` and `Token saved to` qjobsmoke2's `~/.config/qjob/token`.

In the test account's shell, let users reserve, with limits, and start a job that holds a GPU for ten minutes:

```bash
$QJOB admin set-resources --reservation-mode self --reservation-max-gpus 1 --reservation-max-time 1h
printf '#!/usr/bin/env bash\n#QJOB --name hold --gpus 1 --cpus 2 --mem 256M --walltime 00:10:00\nsleep 600\n' > hold.sh
$QJOB submit hold.sh
HOLD=<id>
$QJOB status $HOLD
```

Expected: `set-resources` prints `Resources updated.` and the resources with the row `Reservations  self-service (at most 1 GPU, at most 1h)`; `hold` is `running`. Note the GPU ID of its `GPUs` line (`GPUs         : 1 (IDs g)`) and its CPU IDs.

Open a shell for qjobsmoke2 in a third terminal; keep it until the end of this step. Set `G` to the GPU ID `g` you noted, then try three requests that the limits refuse, and one that they allow:

```bash
sudo -u qjobsmoke2 -H bash --login
export QJOB_API_URL=http://127.0.0.1:8100
export QJOB=/usr/local/bin/qjob
cd /srv/qjob/smoke/other
G=<g>
$QJOB reservation create --gpus 2 --for 10m
$QJOB reservation create --gpu-ids $G --for 2h
$QJOB reservation create --gpu-ids $G --forever
$QJOB reservation create --gpu-ids $G --for 3m
```

Expected: the first three exit with status 1 and print `error: Requested GPU count 2 exceeds the limit of 1 per reservation.`, `error: Requested duration 7200 s exceeds the limit of 3600 s per reservation.` and `error: Only administrators may make a reservation without end.` The fourth prints `Created reservation qjobsmoke2` and the reservation: `Status       : pending`, `GPUs         : g (1 in use, free: —)`, the CPUs of GPU `g`'s share (with `--cpus 8 --gpus 2` on a host with one NUMA node, four of them), `Until        : 3m after ready`, a `Waiting for  :` line that names the job `$HOLD` of qjobsmoke by its ID, its GPU `g` and those of its CPUs that are in the reservation, and `ends by` ten minutes after its start, and `Estimate     : ready by` the same time.

Still in qjobsmoke2's shell, submit a job into the reservation:

```bash
cat > rsv.sh <<'EOF'
#!/usr/bin/env bash
#QJOB --name rsv --gpus 1 --cpus 1 --mem 256M --walltime 00:10:00
echo "CUDA_VISIBLE_DEVICES=$CUDA_VISIBLE_DEVICES"
echo "cpuset: $(cat /sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/cpuset.cpus.effective)"
sleep 400
EOF
$QJOB submit rsv.sh
RSV=<id>
sleep 5
$QJOB status $RSV
$QJOB reservation list
```

Expected: `submit` prints `Reservation: qjobsmoke2 (pending, ready by <time> at the latest)` below `Submitted job <id>`. The job stays `queued`, though the other GPU is free: `status` shows `Reservation  : qjobsmoke2` and `Waiting      : reservation is pending`. The list shows the reservation `pending`, and below it `waiting for job <hold id> (qjobsmoke): GPU g, ...` and `ready by <time> at the latest`.

In the test account's shell, end the job that holds the GPU:

```bash
$QJOB cancel $HOLD
sleep 10
$QJOB resources
```

Expected: `resources` shows a `SCOPE` table with a `shared` row (the other GPU and the CPUs that are not reserved) and a `qjobsmoke2` row (GPU `g`, its CPUs, `GPU 1/1` in use).

In qjobsmoke2's shell:

```bash
$QJOB reservation show
$QJOB status $RSV
$QJOB log $RSV
```

Expected: `show` prints `Status       : active`, an `Activated` time a few seconds after the cancel, and `Until` three minutes after it. The job is `running` with `GPUs         : 1 (IDs g)` and one CPU of the reservation's CPUs on its `CPUs` line. The log shows `CUDA_VISIBLE_DEVICES=g` and a `cpuset:` line with exactly that CPU.

Wait until the reservation has ended, still in qjobsmoke2's shell:

```bash
sleep 200
$QJOB reservation list
$QJOB status $RSV
$QJOB cancel $RSV
```

Expected: `No reservations.`, then `Mode: self (at most 1 GPU, at most 1h per reservation)`; the job is still `running` (the end of a reservation does not stop its jobs) until it is cancelled. Then leave qjobsmoke2's shell: type `exit` in that terminal only.

In your shell, read the daemon's journal from the start of this step on:

```bash
sudo journalctl -u qjob --since "$STEP12" --no-pager | grep reservation
sudo journalctl -u qjob --since "$STEP12" --no-pager | grep ERROR || echo "no ERROR line"
```

Expected: for `qjobsmoke2`, `created the reservation`, `activated the reservation: ...` and `removed the reservation: its deadline has passed`; then `no ERROR line`.

### 13. logind

In your shell:

```bash
busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager RemoveIPC
cat /etc/systemd/logind.conf.d/50-qjob.conf
sudo journalctl -u qjob --since "$STEP10" --no-pager | grep -i RemoveIPC || echo "no RemoveIPC warning"
```

Expected: `b false`; the file contains `[Login]` and `RemoveIPC=no`; no `RemoveIPC` warning in the journal since step 10, whose `admin up` started the daemon twice (the daemon warns at start-up when the effective value is still `yes`).

### 14. A job survives the logout of its submitter

This reproduces "logging out removes the files in the temporary directory and the job stops". It needs a login by SSH and no other session of qjobsmoke (check with `loginctl list-sessions`, `who`, and close terminals, `tmux` and `screen` sessions of qjobsmoke; `sudo -u qjobsmoke` shells do not count as login sessions but close them too).

On your workstation, log in over SSH as qjobsmoke and submit:

```bash
ssh qjobsmoke@<host>
export QJOB_API_URL=http://127.0.0.1:8100
cd /srv/qjob/smoke
cat > shm.sh <<'EOF'
#!/usr/bin/env bash
#QJOB --name shm-check --mem 256M --walltime 00:10:00
echo "written by the job" > /dev/shm/qjob-smoke-$QJOB_JOB_ID
sleep 120
cat /dev/shm/qjob-smoke-$QJOB_JOB_ID
rm -f /dev/shm/qjob-smoke-$QJOB_JOB_ID
EOF
/usr/local/bin/qjob submit shm.sh
```

Note the job ID, wait until `/usr/local/bin/qjob status <id>` shows `running` and `ls /dev/shm/qjob-smoke-*` shows the file, then **log out of every session of qjobsmoke** (`exit` in all of them; confirm in your shell with `loginctl list-sessions` that qjobsmoke has none). Wait 150 seconds, then log in again over SSH as qjobsmoke. Set `QJOB_API_URL` again before anything else: a new login has none of the earlier exports, and without it the client uses its default address `http://127.0.0.1:8000`, the port of the production installation.

```bash
export QJOB_API_URL=http://127.0.0.1:8100
/usr/local/bin/qjob status <id>
/usr/local/bin/qjob log <id>
```

Expected: `Status       : done`, `Exit code    : 0`, and the log is `written by the job`. If the job failed with `cat: ... No such file or directory`, logind removed the file when the last session ended; check step 13 and `loginctl show-session`.

### 15. Clean up

If a shell of the test account is still open (step 14 asked you to close them), leave it: type `exit` in that shell only, never in yours, which holds `$QJOB`. Then, in your shell, check that `QJOB` names the executable under test:

```bash
if [ -x "${QJOB:-}" ] && "$QJOB" --version | grep -q '^qjob 2\.'; then
  echo "QJOB=$QJOB"
else
  echo "STOP: QJOB does not name the Rust qjob; run: export QJOB=/usr/local/bin/qjob, then this check again" >&2
fi
```

If it printed `STOP`, do not run anything below until the check prints `QJOB=...`. Otherwise `sudo "$QJOB"` runs nothing, the units keep running with the test database open, and only the files are removed.

The block below removes the test directory and the executable only once the units are gone. The executable has to go because a user whose `PATH` lists `/usr/local/bin` first would otherwise run the 2.x client against the production installation of the Python version.

```bash
sudo "$QJOB" admin uninstall --yes
systemctl list-units 'qjob*' --all --no-pager
ls /etc/systemd/system | grep -i qjob || echo "no qjob units"
ls /etc/systemd/logind.conf.d 2>/dev/null | grep qjob || echo "no qjob logind drop-in"
if sudo -u postgres psql -tAc "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = 'qjob_smoke'" | grep -qx qjob-smoke-test; then
  sudo -u postgres psql -c "DROP DATABASE qjob_smoke"
else
  echo "the database qjob_smoke was not created by step 4 of this procedure: not dropped" >&2
fi
if sudo -u postgres psql -tAc "SELECT shobj_description(oid, 'pg_authid') FROM pg_roles WHERE rolname = 'qjob_smoke'" | grep -qx qjob-smoke-test; then
  sudo -u postgres psql -c "DROP ROLE qjob_smoke"
else
  echo "the role qjob_smoke was not created by step 4 of this procedure: not dropped" >&2
fi
if [ -e /etc/systemd/system/qjob.service ] || [ -e /etc/systemd/system/qjob-jobs.service ]; then
  echo "the qjob units are still installed: /srv/qjob/smoke and $QJOB kept; run uninstall again" >&2
else
  sudo rm -rf /srv/qjob/smoke /srv/qjob/smoke.env
  sudo rm "$QJOB" && echo "removed $QJOB"
fi
```

Expected: `uninstall` stops both units and prints `Removed ...` for every file it removes (`Not found, skipping` for those that do not exist) and `Services uninstalled.`; no unit named `qjob*` remains; no logind drop-in remains; `DROP DATABASE` and `DROP ROLE` (the test database and role are gone); `removed /usr/local/bin/qjob`, after which `command -v qjob` no longer prints `/usr/local/bin/qjob`. The `RemoveIPC` setting returns to what it was before.

Last, the test accounts. `userdel` fails while a process of the account runs, so check first, in your shell:

```bash
pgrep -u qjobsmoke,qjobsmoke2 -l || echo "no process of qjobsmoke or qjobsmoke2"
```

Expected: `no process of qjobsmoke or qjobsmoke2`. If processes are listed (a shell, an SSH session, the account's `systemd --user` that lingers for a few seconds after its last logout), close them, or end them with `sudo pkill -KILL -u qjobsmoke,qjobsmoke2`, and check again. Then, in your shell:

```bash
for account in qjobsmoke qjobsmoke2; do
  if getent passwd "$account" | grep -q ':qjob-smoke-test-account:'; then
    sudo userdel -r "$account"
  else
    echo "$account was not created by step 4 of this procedure: not removed" >&2
  fi
done
id qjobsmoke; id qjobsmoke2
```

Expected: `id: 'qjobsmoke': no such user` and `id: 'qjobsmoke2': no such user` (exit status 1): the accounts and their home directories are gone.

---

## Going back to the Python version

Part B replaces the Python units. If the test fails and you must restore production:

1. `sudo "$QJOB" admin uninstall --yes` (step 15).
2. With the **Python** executable (its full path, so that the units name it), install its units again: `sudo /path/to/python/qjob admin install --svc-env-file /absolute/path/to/.env` and `sudo /path/to/python/qjob admin up`, as that version's README describes. Its tables were never changed (the Rust version works in the `qjob` schema), so no data has to be restored, and because the test used only the accounts `qjobsmoke` and `qjobsmoke2` (which `userdel -r` removes), no real user's token file `~/.config/qjob/token` was overwritten (if you used a real account instead, restore its backed-up token file, or delete its row in the Python `api_tokens` table and issue a new token with the Python `create-token`); jobs that were running when the Python services were stopped are gone.

## Result

Record for each step: the date, the host, the output that differed from "Expected", and the version (`qjob --version`). A failed step is a defect to report, with the output of `sudo journalctl -u qjob -u qjob-jobs --since "<start of step>"`.
