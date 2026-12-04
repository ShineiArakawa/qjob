CREATE SCHEMA IF NOT EXISTS qjob;

CREATE TABLE qjob.tokens (
    username   text        PRIMARY KEY,
    token_hash text        NOT NULL UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE qjob.resources (
    id               boolean     PRIMARY KEY DEFAULT true CHECK (id),
    total_cpus       integer     NOT NULL DEFAULT 1,
    gpu_ids          integer[]   NOT NULL DEFAULT '{}',
    total_mem_mb     integer     NOT NULL DEFAULT 1024,
    max_walltime_sec integer,
    enforce_mem      boolean     NOT NULL DEFAULT true,
    updated_at       timestamptz NOT NULL DEFAULT now()
);
INSERT INTO qjob.resources DEFAULT VALUES;

CREATE TABLE qjob.jobs (
    id            text        PRIMARY KEY CHECK (id ~ '^[0-9a-f]{12}$'),
    username      text        NOT NULL,
    name          text,
    script_path   text        NOT NULL,
    workdir       text,
    status        text        NOT NULL DEFAULT 'queued'
                  CHECK (status IN ('queued', 'running', 'cancelling', 'done', 'failed', 'cancelled')),
    fail_reason   text        CHECK (fail_reason IN ('walltime', 'oom', 'spawn', 'terminated', 'lost')),
    req_cpus      integer     NOT NULL DEFAULT 1,
    req_gpus      integer     NOT NULL DEFAULT 0,
    req_mem_mb    integer     NOT NULL DEFAULT 1024,
    walltime_sec  integer,
    priority      integer     NOT NULL DEFAULT 50,
    submitted_at  timestamptz NOT NULL DEFAULT now(),
    started_at    timestamptz,
    finished_at   timestamptz,
    exit_code     integer,
    assigned_cpus integer[]   NOT NULL DEFAULT '{}',
    assigned_gpus integer[]   NOT NULL DEFAULT '{}',
    peak_mem_mb   integer,
    log_stdout    text,
    log_stderr    text
);
CREATE INDEX jobs_queued_idx         ON qjob.jobs (submitted_at) WHERE status = 'queued';
CREATE INDEX jobs_active_idx         ON qjob.jobs (id) WHERE status IN ('running', 'cancelling');
CREATE INDEX jobs_submitted_idx      ON qjob.jobs (submitted_at DESC);
CREATE INDEX jobs_user_submitted_idx ON qjob.jobs (username, submitted_at DESC);
