-- SPDX-License-Identifier: AGPL-3.0-or-later
-- How many runs of an owner may wait, and how much is kept of the logs of their jobs
-- (crates/plektaro-service/src/jobs/logs.rs, RFC 0002, 8); as migrations/postgres/0018_job_limits.sql.
-- The runs that are not over.
CREATE VIEW plektaro_open_runs AS
    SELECT DISTINCT owner, name, run FROM plektaro_jobs WHERE state IN ('blocked', 'waiting', 'ready', 'running');
-- What the log of a job takes in the database, in bytes; none of a job from before, until the server measured it.
ALTER TABLE plektaro_jobs ADD COLUMN log_size INTEGER;
-- Whether its log was removed to make room for later ones.
ALTER TABLE plektaro_jobs ADD COLUMN log_removed INTEGER NOT NULL DEFAULT 0;
-- The attempt whose log ends early, as there was no room.
ALTER TABLE plektaro_jobs ADD COLUMN log_ended INTEGER;
CREATE INDEX plektaro_jobs_logs ON plektaro_jobs (owner, finished) WHERE log_size > 0;
CREATE INDEX plektaro_jobs_unmeasured ON plektaro_jobs (id) WHERE log_size IS NULL;
