# Configuration

[Documentation index](index.md) · 日本語: [configuration.ja.md](configuration.ja.md)

qjob is configured with environment variables, set in the environment or in an env file.

## Environment variables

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
| `QJOB_PEER_CHECK` | `on` or `off`: whether the daemon accepts a token, on a connection from its own host, only from a process of the token's user (see [Tokens and the user at the other end](administration.md#tokens-and-the-user-at-the-other-end)). | `on` |

`QJOB_DB_POOL_ENABLED` and `QJOB_DB_MAX_OVERFLOW` of the Python version are accepted and ignored: the pool is always used.

## Env file

Every command accepts `--env-file <FILE>` and reads variables from that file. The default is `.env` in the current directory.

- **Precedence.** Variables already in the environment win over the file.
- **Missing or broken files.** A missing file is ignored. A file named with `--env-file` that cannot be read, or that has a line that cannot be parsed, is an error (for `qjob admin daemon` with exit code 78, so that systemd does not restart it). For the default `.env`, such a line gives a warning and the other lines are used. The messages name the file and the line number, never the line.
- **The default `.env` must be yours.** It is read only when it belongs to the invoking user or to root and nobody else can write it (its group may, when that is the user's own primary group); otherwise it is ignored with a warning. Such a file decides where the token is sent and which database an admin command uses, and the current directory may be anyone's. A file named with `--env-file` is always read.
- **The file configures qjob only.** Its entries are not exported into the environment of the `qjob` process, so variables such as `HTTPS_PROXY` or `SSL_CERT_FILE` for the client must be set in the real environment. The one exception is the daemon, which passes its env file's entries to jobs (see [Runtime environment](job-scripts.md#runtime-environment)).
- **Syntax.** The file is read with dotenvy: every line is `NAME=value`, a comment or empty. Write values that contain `$`, spaces or backslashes in single quotes. The differences from python-dotenv are listed under [Changes from the Python version](migrating-from-python.md#changes-from-the-python-version).
