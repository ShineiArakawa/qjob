ALTER TABLE qjob.resources
    ADD COLUMN reservation_mode     text    NOT NULL DEFAULT 'admin'
        CHECK (reservation_mode IN ('admin', 'self')),
    ADD COLUMN reservation_max_gpus integer,
    ADD COLUMN reservation_max_sec  integer;

CREATE TABLE qjob.reservations (
    id           bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name         text        NOT NULL UNIQUE,
    owner        text        NOT NULL,
    gpu_ids      integer[]   NOT NULL CHECK (cardinality(gpu_ids) >= 1),
    cpu_ids      integer[]   NOT NULL CHECK (cardinality(cpu_ids) >= 1),
    mem_mb       integer     NOT NULL CHECK (mem_mb > 0),
    status       text        NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'active')),
    duration_sec integer,     -- only a pending reservation made with --for has it
    expires_at   timestamptz, -- NULL: no expiry, or a --for reservation waiting to activate
    created_at   timestamptz NOT NULL DEFAULT now(),
    activated_at timestamptz
);

CREATE TABLE qjob.reservation_members (
    username       text   PRIMARY KEY,  -- a user belongs to at most one reservation
    reservation_id bigint NOT NULL REFERENCES qjob.reservations ON DELETE CASCADE
);

ALTER TABLE qjob.jobs
    ADD COLUMN reservation_id bigint REFERENCES qjob.reservations ON DELETE SET NULL;

-- Deleting a reservation looks up the jobs it started, for ON DELETE SET NULL.
CREATE INDEX jobs_reservation_idx ON qjob.jobs (reservation_id) WHERE reservation_id IS NOT NULL;
