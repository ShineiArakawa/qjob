-- Schema of a qjob v1.4.0 (Python) database, as created by SQLAlchemy create_all.
-- Captured with pg_dump --schema-only from PostgreSQL 18; structure only, no data.
-- Baseline for the upgrade test of the Rust migrations.


CREATE TABLE public.api_tokens (
    id integer NOT NULL,
    username character varying(64) NOT NULL,
    token_hash character varying(64) NOT NULL,
    created_at timestamp with time zone NOT NULL
);

CREATE SEQUENCE public.api_tokens_id_seq
    AS integer
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.api_tokens_id_seq OWNED BY public.api_tokens.id;

CREATE TABLE public.jobs (
    id character varying(12) NOT NULL,
    "user" character varying(64) NOT NULL,
    name character varying(128),
    script_path text NOT NULL,
    workdir text,
    status character varying(16) NOT NULL,
    req_cpus integer NOT NULL,
    req_gpus integer NOT NULL,
    req_mem_mb integer NOT NULL,
    walltime_sec integer,
    priority integer NOT NULL,
    submitted_at timestamp with time zone NOT NULL,
    started_at timestamp with time zone,
    finished_at timestamp with time zone,
    exit_code integer,
    pid integer,
    assigned_cpus text,
    assigned_gpus text,
    log_stdout text,
    log_stderr text
);

CREATE TABLE public.resources (
    id integer NOT NULL,
    total_cpus integer NOT NULL,
    total_gpus integer NOT NULL,
    gpu_ids text NOT NULL,
    total_mem_mb integer NOT NULL,
    max_walltime_sec integer,
    used_cpus integer NOT NULL,
    used_gpus integer NOT NULL,
    used_mem_mb integer NOT NULL,
    updated_at timestamp with time zone NOT NULL
);

ALTER TABLE ONLY public.api_tokens ALTER COLUMN id SET DEFAULT nextval('public.api_tokens_id_seq'::regclass);

ALTER TABLE ONLY public.api_tokens
    ADD CONSTRAINT api_tokens_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.api_tokens
    ADD CONSTRAINT api_tokens_token_hash_key UNIQUE (token_hash);

ALTER TABLE ONLY public.jobs
    ADD CONSTRAINT jobs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.resources
    ADD CONSTRAINT resources_pkey PRIMARY KEY (id);

CREATE INDEX ix_api_tokens_username ON public.api_tokens USING btree (username);

CREATE INDEX ix_jobs_priority ON public.jobs USING btree (priority);

CREATE INDEX ix_jobs_status ON public.jobs USING btree (status);

CREATE INDEX ix_jobs_status_submitted_at ON public.jobs USING btree (status, submitted_at);

CREATE INDEX ix_jobs_submitted_at ON public.jobs USING btree (submitted_at);

CREATE INDEX ix_jobs_user ON public.jobs USING btree ("user");

CREATE INDEX ix_jobs_user_status_submitted_at ON public.jobs USING btree ("user", status, submitted_at);

CREATE INDEX ix_jobs_user_submitted_at ON public.jobs USING btree ("user", submitted_at);

