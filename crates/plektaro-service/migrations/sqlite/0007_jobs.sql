-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Jobs, the runners that run them, and the secrets of environments (crates/plektaro-service/src/jobs.rs, RFC 0002); as
-- migrations/postgres/0006_jobs.sql. Times are milliseconds since 1970.
ALTER TABLE plektaro_repos ADD COLUMN next_run INTEGER NOT NULL DEFAULT 1;
-- What a push started: the jobs of .plektaro/ci.toml at its commit, or why there are none (error).
CREATE TABLE plektaro_runs (
    owner     TEXT    NOT NULL,
    name      TEXT    NOT NULL,
    number    INTEGER NOT NULL,
    reference TEXT    NOT NULL,
    commit_id TEXT    NOT NULL,
    -- Who pushed, or started it again; none on an open server.
    by_handle TEXT,
    error     TEXT,
    created   INTEGER NOT NULL,
    PRIMARY KEY (owner, name, number),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
) STRICT;
CREATE INDEX plektaro_runs_commit ON plektaro_runs (owner, name, commit_id);
CREATE TABLE plektaro_jobs (
    id          TEXT    PRIMARY KEY,
    owner       TEXT    NOT NULL,
    name        TEXT    NOT NULL,
    run         INTEGER NOT NULL,
    position    INTEGER NOT NULL,
    title       TEXT    NOT NULL,
    -- What it runs, as JSON – without secrets, only their names.
    spec        TEXT    NOT NULL,
    environment TEXT,
    state       TEXT    NOT NULL CHECK (state IN
                    ('blocked', 'waiting', 'ready', 'running', 'done', 'failed', 'cancelled', 'skipped')),
    -- Its deployment_request in the work's log, and whether its end is reported there.
    request     TEXT,
    reported    INTEGER NOT NULL DEFAULT 0,
    error       TEXT,
    attempts    INTEGER NOT NULL DEFAULT 0,
    runner      TEXT,
    lease_until INTEGER,
    cancelling  INTEGER NOT NULL DEFAULT 0,
    -- The SHA-256 of the token the running job reads its repository with.
    token_hash  TEXT    UNIQUE,
    log_size    INTEGER NOT NULL DEFAULT 0,
    -- What must not show in its log: the secrets it was given, sealed, while it runs.
    masks       BLOB,
    created     INTEGER NOT NULL,
    started     INTEGER,
    finished    INTEGER,
    UNIQUE (owner, name, run, position),
    FOREIGN KEY (owner, name, run) REFERENCES plektaro_runs (owner, name, number) ON DELETE CASCADE
) STRICT;
CREATE INDEX plektaro_jobs_state ON plektaro_jobs (state);
CREATE TABLE plektaro_job_logs (
    job    TEXT    NOT NULL REFERENCES plektaro_jobs (id) ON DELETE CASCADE,
    seq    INTEGER NOT NULL,
    at     INTEGER NOT NULL,
    stream TEXT    NOT NULL,
    line   TEXT    NOT NULL,
    PRIMARY KEY (job, seq)
) STRICT;
-- What lets a runner in: its token as SHA-256, for the jobs of one owner's repositories.
CREATE TABLE plektaro_runner_tokens (
    id          TEXT    PRIMARY KEY,
    owner       TEXT    NOT NULL,
    title       TEXT    NOT NULL,
    hash        TEXT    NOT NULL UNIQUE,
    -- Only jobs that deploy to an environment, once approved.
    deployments INTEGER NOT NULL,
    created     INTEGER NOT NULL
) STRICT;
CREATE INDEX plektaro_runner_tokens_owner ON plektaro_runner_tokens (owner);
CREATE TABLE plektaro_runners (
    id           TEXT    PRIMARY KEY,
    token        TEXT    NOT NULL REFERENCES plektaro_runner_tokens (id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    -- JSON lists.
    capabilities TEXT    NOT NULL,
    kinds        TEXT    NOT NULL,
    version      TEXT    NOT NULL,
    last_seen    INTEGER NOT NULL
) STRICT;
-- The secrets of environments, sealed with the server's .plektaro/secrets.key.
CREATE TABLE plektaro_secrets (
    owner       TEXT    NOT NULL,
    name        TEXT    NOT NULL,
    environment TEXT    NOT NULL,
    title       TEXT    NOT NULL,
    sealed      BLOB    NOT NULL,
    updated     INTEGER NOT NULL,
    PRIMARY KEY (owner, name, environment, title),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
) STRICT;
