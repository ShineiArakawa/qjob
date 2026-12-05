# qjob documentation

日本語: [index.ja.md](index.ja.md) · [Back to the README](../README.md)

The [README](../README.md) gives an overview and the shortest path to a working installation. The pages below explain each topic in detail.

## For users

| Page | Contents |
| --- | --- |
| [Job scripts](job-scripts.md) | The `#QJOB` directives, and the environment a job runs in (variables, `PATH`, working directory, log files) |
| [Command line](cli.md) | `submit`, `status`, `cancel`, `log`, `resources`, `dash`, and shell completion |
| [Job states and memory limits](job-lifecycle.md) | The states of a job, the reasons for a failure, the memory limit and the recorded peak |
| [Resource reservations](reservations.md) | Setting GPUs, CPUs and memory aside for a group of users until a deadline |

## For administrators

| Page | Contents |
| --- | --- |
| [Installation and setup](installation.md) | Requirements, building, PostgreSQL, the five setup commands, updating the executable |
| [Administration](administration.md) | The admin commands, users and tokens, the daemon and restarts, running without systemd, TLS |
| [Configuration](configuration.md) | Environment variables and the env file |
| [Migrating from the Python version](migrating-from-python.md) | Moving a server from qjob 1.x to 2.x, and what changed |

## Reference

| Page | Contents |
| --- | --- |
| [Scheduling](scheduling.md) | Priority and aging, backfilling, GPU placement, NUMA-aware placement |
| [REST API](api.md) | Endpoints, records and errors |
| [Operational notes and limitations](limitations.md) | What qjob does not do, and what to keep in mind |

## Find a topic

| I want to… | Read |
| --- | --- |
| request GPUs, memory or time for a job | [Directive reference](job-scripts.md#directive-reference) |
| use my conda environment or my `PATH` in a job | [Runtime environment](job-scripts.md#runtime-environment) |
| see what is free on the server | [Show resources](cli.md#show-resources) |
| know why my job is still queued | [Scheduling](scheduling.md), [GPU placement](scheduling.md#gpu-placement), [Jobs in a reservation](reservations.md#jobs-in-a-reservation) |
| know why my job failed | [Job states](job-lifecycle.md#job-states) |
| choose the right `--mem` | [Memory limits](job-lifecycle.md#memory-limits) |
| keep GPUs for my group until a deadline | [Resource reservations](reservations.md) |
| add a user | [Users and tokens](administration.md#users-and-tokens) |
| change the CPUs, GPUs or memory that qjob manages | [Configure node resources](installation.md#5-configure-node-resources) |
| let users create reservations themselves | [Who may reserve](reservations.md#who-may-reserve) |
| update qjob without stopping the jobs | [Updating the executable](installation.md#updating-the-executable), [Daemon, jobs and restarts](administration.md#daemon-jobs-and-restarts) |
| serve the API over HTTPS | [TLS](administration.md#tls) |
| call qjob from a program | [REST API](api.md) |
