# REST API

[Documentation index](index.md) · 日本語: [api.ja.md](api.ja.md)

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

A job record contains `id`, `user`, `name`, `status`, the request (`req_cpus`, `req_gpus`, `req_mem_mb`, `walltime_sec`, `priority`), the times (`submitted_at`, `started_at`, `finished_at`), `exit_code`, `workdir`, the log paths (`log_stdout`, `log_stderr`), `assigned_cpus`, `assigned_gpus`, `fail_reason`, `peak_mem_mb` (null when nothing was sampled), `script_path`, the absolute path of the script with symbolic links resolved, `reservation`, the reservation that a queued job belongs to or that started a running job (null for the shared pool), and `wait_reason`, why a queued job waits for more than its turn (`reservation_pending`, `exceeds_reservation` or `exceeds_shared`; otherwise null).

A reservation record contains `name`, `owner`, `members` (the owner included), `gpu_ids`, `cpu_ids`, `mem_mb`, `status` (`pending` or `active`), `created_at`, `activated_at`, `expires_at` (null without end, or before a `--for` reservation becomes active), `duration_sec` (the `--for` length while it has not started), the usage (`used_gpus`, `used_cpus`, `used_mem_mb`) and `free_gpu_ids`. A pending one adds what it waits for: `blockers` (each job with `job_id`, `user`, the `gpus` and `cpus` it holds and `ends_by`), `mem_shortfall_mb` and `ready_by` (null without estimate).

Errors are RFC 9457 problem documents (`application/problem+json`) with the message in `detail`. A missing or malformed `Authorization` header is a 401 with `Invalid or missing token.`; boolean query parameters accept only `true` and `false` (`all_users=1` is a 422); an oversized request body is a 413. For reservations, a caller whom the mode does not allow gets a 403, an unknown name a 404, an overlap with another reservation, a member of another reservation or a conflict with the resource settings a 409, a malformed value or one beyond a limit a 422, and an owner or member who is not an OS user a 400, as for `POST /auth/token`. The `detail` says what is in the way, such as the name, owner and end of the other reservation, or the most that can be asked for.

Example request:

```bash
curl -H "Authorization: Bearer $(cat ~/.config/qjob/token)" \
  http://127.0.0.1:8000/jobs
```
