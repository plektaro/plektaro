-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Jobs, the runners that run them, and the secrets of environments (crates/plektaro-service/src/jobs.rs, RFC 0002); as
-- migrations/sqlite/0007_jobs.sql. Times are milliseconds since 1970.
ALTER TABLE plektaro_repos ADD COLUMN next_run bigint NOT NULL DEFAULT 1;
-- What a push started: the jobs of .plektaro/ci.toml at its commit, or why there are none (error).
CREATE TABLE plektaro_runs (
    owner     text    NOT NULL,
    name      text    NOT NULL,
    number    bigint NOT NULL,
    reference text    NOT NULL,
    commit_id text    NOT NULL,
    -- Who pushed, or started it again; none on an open server.
    by_handle text,
    error     text,
    created   bigint NOT NULL,
    PRIMARY KEY (owner, name, number),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
);
CREATE INDEX plektaro_runs_commit ON plektaro_runs (owner, name, commit_id);
CREATE TABLE plektaro_jobs (
    id          text    PRIMARY KEY,
    owner       text    NOT NULL,
    name        text    NOT NULL,
    run         bigint NOT NULL,
    position    bigint NOT NULL,
    title       text    NOT NULL,
    -- What it runs, as JSON – without secrets, only their names.
    spec        text    NOT NULL,
    environment text,
    state       text    NOT NULL CHECK (state IN
                    ('blocked', 'waiting', 'ready', 'running', 'done', 'failed', 'cancelled', 'skipped')),
    -- Its deployment_request in the work's log, and whether its end is reported there.
    request     text,
    reported    boolean NOT NULL DEFAULT false,
    error       text,
    attempts    bigint NOT NULL DEFAULT 0,
    runner      text,
    lease_until bigint,
    cancelling  boolean NOT NULL DEFAULT false,
    -- The SHA-256 of the token the running job reads its repository with.
    token_hash  text    UNIQUE,
    log_size    bigint NOT NULL DEFAULT 0,
    -- What must not show in its log: the secrets it was given, sealed, while it runs.
    masks       bytea,
    created     bigint NOT NULL,
    started     bigint,
    finished    bigint,
    UNIQUE (owner, name, run, position),
    FOREIGN KEY (owner, name, run) REFERENCES plektaro_runs (owner, name, number) ON DELETE CASCADE
);
CREATE INDEX plektaro_jobs_state ON plektaro_jobs (state);
CREATE TABLE plektaro_job_logs (
    job    text    NOT NULL REFERENCES plektaro_jobs (id) ON DELETE CASCADE,
    seq    bigint NOT NULL,
    at     bigint NOT NULL,
    stream text    NOT NULL,
    line   text    NOT NULL,
    PRIMARY KEY (job, seq)
);
-- What lets a runner in: its token as SHA-256, for the jobs of one owner's repositories.
CREATE TABLE plektaro_runner_tokens (
    id          text    PRIMARY KEY,
    owner       text    NOT NULL,
    title       text    NOT NULL,
    hash        text    NOT NULL UNIQUE,
    -- Only jobs that deploy to an environment, once approved.
    deployments boolean NOT NULL,
    created     bigint NOT NULL
);
CREATE INDEX plektaro_runner_tokens_owner ON plektaro_runner_tokens (owner);
CREATE TABLE plektaro_runners (
    id           text    PRIMARY KEY,
    token        text    NOT NULL REFERENCES plektaro_runner_tokens (id) ON DELETE CASCADE,
    name         text    NOT NULL,
    -- JSON lists.
    capabilities text    NOT NULL,
    kinds        text    NOT NULL,
    version      text    NOT NULL,
    last_seen    bigint NOT NULL
);
-- The secrets of environments, sealed with the server's .plektaro/secrets.key.
CREATE TABLE plektaro_secrets (
    owner       text    NOT NULL,
    name        text    NOT NULL,
    environment text    NOT NULL,
    title       text    NOT NULL,
    sealed      bytea    NOT NULL,
    updated     bigint NOT NULL,
    PRIMARY KEY (owner, name, environment, title),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
);
