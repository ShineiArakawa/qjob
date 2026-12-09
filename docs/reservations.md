# Resource reservations

[Documentation index](index.md) · 日本語: [reservations.ja.md](reservations.ja.md)

On a busy server, users often agree among themselves who uses which GPUs: "I take GPUs 2 and 3 until Friday". A reservation records such an agreement in qjob, and the scheduler keeps to it. It sets GPU IDs, CPU IDs and an amount of memory aside for its members until a deadline: the members' jobs run only inside the reservation, and the jobs of other users do not run there. Everyone can see who holds what and until when.

- A reservation has a name, an owner, members, one or more GPU IDs, CPU IDs, memory and an end. The owner is always one of the members. A user can be a member of one reservation at a time.
- What no reservation holds is the *shared pool*. Users without a reservation use it through the queue as before. Reservations may take every GPU and leave the shared pool empty.
- A reservation takes effect when it is created; it cannot be made for a later time. It is *pending* until no job of another user holds its IDs any more, then *active* (see [Pending reservations](#pending-reservations)).
- First come, first served: a request that overlaps an existing reservation, or that adds a user who is already a member of another one, is refused (409) with the name, owner and end of that reservation.

Who may create and change reservations depends on the reservation mode (see [Who may reserve](#who-may-reserve)). In the default mode, `admin`, only administrators can; everyone can list and show them.

## Creating a reservation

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
╭─────────────┬──────────────────────────────────────────────────────────────────────────────╮
│ Name        │ alice                                                                        │
│ Owner       │ alice                                                                        │
│ Members     │ alice, bob                                                                   │
│ Status      │ pending                                                                      │
│ GPUs        │ 0-1 (1 in use, free: 1)                                                      │
│ CPUs        │ 0-7 (4 in use)                                                               │
│ Memory      │ 32G (0G in use)                                                              │
│ Created     │ 2026-12-05 22:41:48+09:00                                                    │
│ Activated   │ —                                                                            │
│ Until       │ 2026-12-12 18:00:00+09:00                                                    │
│ Waiting for │ job fd2caa786177 (carol): GPU 0, CPU 0-3 (ends by 2026-12-06 00:41:44+09:00) │
│ Estimate    │ ready by 2026-12-06 00:41:44+09:00 at the latest                             │
╰─────────────┴──────────────────────────────────────────────────────────────────────────────╯
```

`in use` counts the reservation's IDs that running jobs hold, whoever they belong to, and the memory of the jobs it started. Then dave takes one GPU for three days, and qjob picks GPU 2, which is free; the reservation is active at once:

```text
$ qjob reservation create --gpus 1 --for 3d
Created reservation dave
...
$ qjob reservation list
╭───────┬───────┬────────────┬─────────┬──────┬──────┬─────┬────────────────────────╮
│ NAME  │ OWNER │ MEMBERS    │ STATE   │ GPUS │ CPUS │ MEM │ UNTIL                  │
├───────┼───────┼────────────┼─────────┼──────┼──────┼─────┼────────────────────────┤
│ alice │ alice │ alice, bob │ pending │ 0-1  │ 0-7  │ 32G │ 2026-12-12 18:00+09:00 │
│   ↳ waiting for job fd2caa786177 (carol): GPU 0, CPU 0-3                          │
│   ↳ ready by 2026-12-06 00:42+09:00 at the latest                                 │
├───────┬───────┬────────────┬─────────┬──────┬──────┬─────┬────────────────────────┤
│ dave  │ dave  │ dave       │ active  │ 2    │ 8-11 │ 16G │ 2026-12-08 22:41+09:00 │
╰───────┴───────┴────────────┴─────────┴──────┴──────┴─────┴────────────────────────╯

Mode: self (at most 2 GPUs, at most 7d per reservation)
```

The last line gives the reservation mode and its limits (see [Who may reserve](#who-may-reserve)); it is there also when the list is empty.

## CPUs and memory

When `--cpus` and `--mem` are left out, a reservation gets the share of its GPUs.

- **CPU count.** On each NUMA node, the physical cores, in ascending order, are divided evenly among the managed GPUs of that node; the share of a GPU, its *partition*, is a run of whole cores with all their threads. It depends only on the resource settings and the topology. A reservation gets, by default, as many CPUs as the partitions of its GPUs have. On a host with 32 CPUs and 4 GPUs on one node, that is 8 CPUs per GPU. On the two-node host of [NUMA-aware placement](scheduling.md#numa-aware-placement) (node 0 with CPUs 0-47 and GPUs 0-3, node 1 with CPUs 48-95 and GPUs 4-7), GPU 0 has CPUs 0-11, GPU 1 CPUs 12-23 and GPU 4 CPUs 48-59. A GPU whose node is unknown, on a host with several nodes, has no partition and counts as the managed CPUs divided by the managed GPUs.
- **CPU IDs.** `--cpus N` sets the count. The IDs are chosen at creation: from the partitions of the reservation's GPUs first, core by core in ascending order and in proportion to the GPUs on each node; when those are not enough, from what is left of the partitions of reserved GPUs on the same node, then from the partitions of unreserved GPUs on the same node (highest GPU ID first, to keep the low IDs whole for later reservations), then from the nearest other nodes. Only CPUs that no other reservation holds are taken; if there are not enough, the request is refused. The IDs stay as they are afterwards, even when the resource settings or the detected topology change.
- **Memory** is an amount, not bound to a NUMA node. The default is `⌊total memory × the reservation's GPUs ÷ managed GPUs⌋`. `--mem` takes `250G`, `512M` and the like; as for `qjob admin set-resources`, a bare number is **megabytes** (for `qjob submit --mem` it is bytes). The reservations together cannot hold more than the total memory: a request beyond it is refused with the most that can be asked for.

Users who are not administrators may ask for fewer CPUs or less memory than the share of their GPUs, but not for more, so that a single GPU cannot tie up a large part of the node. Administrators may ask for more.

## Deadlines

A reservation needs an end: give exactly one of these options. Only administrators may make one without end, with `--forever`.

| Option | End |
| --- | --- |
| `--until TIME` | At that time. A date (`2026-12-12`, meaning its midnight) or a date and time without an offset (`2026-12-12T18:00`) is local time; one with an offset (`2026-12-12T18:00Z`, `2026-12-12T18:00+09:00`) is taken as given. The year may be left out (`12-12T18:00`): it is then the next time that date comes in local time, this year or next; `02-29` is refused when that year has no 29 February. |
| `--for DURATION` | That long after the reservation first becomes active, in whole days, hours and minutes (`3d`, `12h`, `90m`, `1d12h`). Time spent pending does not count. |
| `--forever` | Never. Administrators only. |

Times are printed in local time with their UTC offset (see [Command line](cli.md)): to the second by `show`, `create` and `update`; to the minute by the list, `qjob submit` and the dashboard. `ready by` and `ends by` are rounded up, so that they stay upper bounds. Until a `--for` reservation becomes active, its end shows as `3d after ready`.

When the end comes, the daemon removes the reservation at its next scheduling pass, at most `--poll-interval` seconds (default 30) later; a reservation with `--until` ends at that time even if it is still pending. Running jobs are not touched: they run to their end and count in the shared pool from then on. The members' queued jobs move to the shared queue.

## Pending reservations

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

## Jobs in a reservation

- A member's queued job belongs to the member's reservation; everyone else's belongs to the shared pool. This is decided again at every scheduling pass, so creating, releasing or ending a reservation and adding or removing members apply to the queued jobs at once. A member cannot send a job to the shared pool instead.
- A running job stays where it started. A job that its user started in the shared pool before joining a reservation, or in a reservation before leaving it, runs to its end there.
- `qjob submit` checks a member's job against the size of the reservation: its CPUs, its longest run of consecutive GPU IDs and its memory. A job that cannot fit is refused (422) with the name of the reservation and the bounds, for example `Requested GPU count 2 is out of bounds (0–1) in reservation 'alice'.` Other jobs are checked against the whole node, as before, and are not refused because the shared pool is small for the time being.
- `qjob submit` names the reservation that a job joins and, while it is pending, when it should be ready:

  ```text
  $ qjob submit train.sh
  Submitted job 7aa12586157f
  Reservation: alice (pending, ready by 2026-12-06 00:42+09:00 at the latest)
  ```

- A queued job that its reservation, or the shared pool as the reservations leave it now, cannot hold is skipped without holding up the jobs behind it, like a job that the configuration can never satisfy (see [GPU placement](scheduling.md#gpu-placement)). It stays `queued` and starts once its scope can hold it. This happens when a reservation is created or made smaller after the job was submitted, or when reservations leave the shared pool small for a while.

`qjob status <job_id>` shows the reservation of a job in a `Reservation` row: for a queued job, the one it belongs to; for a running job, the one that started it, while that exists. A queued job that waits for more than its turn says why in a `Waiting` row:

| `Waiting` | Meaning |
| --- | --- |
| `reservation is pending` | The job's reservation is not active yet. |
| `does not fit the reservation` | The job asks for more than its reservation holds. |
| `does not fit the shared pool` | The job asks for more than the shared pool holds now. |

```text
$ qjob status 7aa12586157f
╭─────────────┬───────────────────────────╮
│ ID          │ 7aa12586157f              │
│ Name        │ train                     │
│ User        │ bob                       │
│ Status      │ queued                    │
│ Reservation │ alice                     │
│ Waiting     │ reservation is pending    │
│ CPUs        │ 4                         │
...
```

## Changing, leaving and releasing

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

## Who may reserve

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
