# qjob

日本語: [README.ja.md](README.ja.md)

> [!NOTE]
> The `main` branch now holds qjob 2.x, which is written in Rust. The earlier Python implementation (qjob 1.x) has moved to the [`release/python`](https://github.com/ShineiArakawa/qjob/tree/release/python) branch. To move a server from the Python version to this one, see [Migrating from the Python version](docs/migrating-from-python.md).

qjob is a lightweight job scheduler for a single GPU server that several people share. You write an ordinary shell script, state what it needs (CPUs, GPUs, memory, time) in `#QJOB` comment lines, and submit it. qjob keeps the jobs in a queue and starts each one when the resources it asked for are free, so that users do not collide on the same GPUs.

It is meant for the shared server of a research lab, where a full HPC scheduler such as Slurm is more than is needed.

## 1. Features

- **Jobs are plain shell scripts.** The requests are `#QJOB` comment lines at the top of the script. There is nothing else to learn.
- **Each job gets its own resources.** A job is given its GPUs through `CUDA_VISIBLE_DEVICES`, is pinned to its CPU cores, and has a memory limit. A job that exceeds its memory is stopped without affecting the others.
- **Fair queueing.** Jobs have priorities, waiting jobs gain priority over time, and short jobs are fitted into gaps without delaying the job at the head of the queue.
- **Placement that follows the hardware.** A multi-GPU job gets consecutive GPU IDs, and its CPUs come from the NUMA node of its GPUs.
- **Reservations.** GPUs, CPUs and memory can be set aside for a group of users until a deadline.
- **Jobs survive maintenance.** Jobs run as the submitting user and keep running while the qjob daemon is restarted or upgraded.
- **One executable.** `qjob` is the command-line client, the daemon and a live terminal dashboard. The daemon also offers a REST API.

## 2. Requirements

- Linux 5.4 or newer with systemd and cgroup v2. On a host where cgroup v1 still holds the controllers, qjob runs without memory limits (see [Hosts with cgroup v1](docs/installation.md#hosts-with-cgroup-v1))
- PostgreSQL
- A Rust toolchain, to build qjob ([rustup](https://rustup.rs) installs the right version automatically)
- Root privileges, to install the service

## 3. Installation

An administrator does these steps once per server. [Installation and setup](docs/installation.md) explains each step and its options.

### 3.1 Build the executable

```bash
git clone https://github.com/ShineiArakawa/qjob.git
cd qjob
cargo install --locked --path crates/qjob-cli
sudo install -m 0755 ~/.cargo/bin/qjob /usr/local/bin/qjob
```

### 3.2 Create the database and the settings file

Create a PostgreSQL user and database for qjob:

```bash
sudo -u postgres psql -c "CREATE USER qjob WITH PASSWORD 'your_password'"
sudo -u postgres psql -c "CREATE DATABASE qjob OWNER qjob"
```

Write the database URL and the name of the administrator into `/srv/qjob/.env`, a file that only root can read. Replace `your_password` and `alice`:

```bash
sudo mkdir -p /srv/qjob
sudo sh -c 'umask 077; cat >> /srv/qjob/.env' <<'EOF'
QJOB_DB_URL=postgresql://qjob:your_password@localhost:5432/qjob
QJOB_ADMIN_USERS=alice
EOF
```

### 3.3 Start the service

```bash
sudo qjob --env-file /srv/qjob/.env admin migrate    # create the tables
sudo qjob admin install --env-file /srv/qjob/.env    # write the systemd units
sudo qjob admin up                                   # start the daemon
```

### 3.4 Register the users and the resources

Every user needs a token. Create one for the administrator and for each user; it is saved in the user's `~/.config/qjob/token`:

```bash
sudo qjob --env-file /srv/qjob/.env admin create-token alice
```

Then, as the administrator, tell qjob which resources it manages, and check the result:

```bash
qjob admin set-resources --cpus 32 --gpus 4 --mem 256G --max-walltime 24:00:00
qjob resources
```

## 4. Usage

### 4.1 Write a job script

A job script is a shell script whose first lines say what the job needs:

```bash
#!/usr/bin/env bash
#QJOB --name train-vit
#QJOB --cpus 8 --gpus 1
#QJOB --mem 32G --walltime 08:00:00

set -euo pipefail
python train.py
```

| Directive | Meaning | Default |
| --- | --- | --- |
| `--name <NAME>` | Name of the job | generated |
| `--cpus <N>` | Number of CPU cores | `1` |
| `--gpus <N>` | Number of GPUs | `0` |
| `--mem <SIZE>` | Memory limit, such as `512M` or `32G` | `1G` |
| `--walltime <HH:MM:SS>` | Longest running time; the job is stopped after it | the server's maximum, or unlimited |
| `--priority <LEVEL>` | Priority in the queue: `low`, `normal`, `high`, or a number from `0` to `100` | `normal` |

The `#QJOB` lines must come before the first blank line. More in [Job scripts](docs/job-scripts.md); sample scripts are in [`examples/`](examples).

### 4.2 Submit a job and follow it

```bash
qjob submit train.sh       # put the job in the queue; prints the job ID
qjob status                # list your jobs
qjob status <job_id>       # show one job in detail
qjob log <job_id>          # print the job's output (--stderr for its error output)
qjob cancel <job_id>       # cancel the job
```

The job runs as you, in the directory you submitted it from. Its output is written next to the script, to `train.sh.<job_id>.stdout.log` and `train.sh.<job_id>.stderr.log`.

### 4.3 Look at the server

```bash
qjob resources             # total, used and free CPUs, GPUs and memory
qjob status --all-users    # the jobs of every user
qjob dash                  # live dashboard (quit with q)
```

### 4.4 Reserve resources

A reservation sets GPUs aside for some users until a deadline. This example reserves two GPUs for three days, for you and bob:

```bash
qjob reservation create --gpus 2 --for 3d --member bob
qjob reservation list
```

By default only administrators can create reservations. See [Resource reservations](docs/reservations.md).

## 5. Documentation

The detailed documentation is in [`docs/`](docs/index.md):

| Page | Contents |
| --- | --- |
| [Installation and setup](docs/installation.md) | Every installation step in detail, and how to update qjob |
| [Job scripts](docs/job-scripts.md) | All directives, and the environment a job runs in |
| [Command line](docs/cli.md) | Every user command and its options |
| [Job states and memory limits](docs/job-lifecycle.md) | What the states mean and why a job failed |
| [Resource reservations](docs/reservations.md) | Creating and managing reservations |
| [Scheduling](docs/scheduling.md) | How qjob decides which job starts, and on which GPUs and CPUs |
| [Administration](docs/administration.md) | Admin commands, tokens, restarts, TLS |
| [Configuration](docs/configuration.md) | Environment variables and the env file |
| [REST API](docs/api.md) | The endpoints behind the command line |
| [Operational notes and limitations](docs/limitations.md) | What qjob does not do |
| [Migrating from the Python version](docs/migrating-from-python.md) | Moving a server from qjob 1.x |

The repository also contains [`skills/qjob/`](skills/qjob), a skill that teaches [Claude Code](https://claude.com/claude-code) to run long or GPU work through qjob. Copy the directory to `~/.claude/skills/qjob` to use it.
