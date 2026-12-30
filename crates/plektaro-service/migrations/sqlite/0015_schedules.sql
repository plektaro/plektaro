-- SPDX-License-Identifier: AGPL-3.0-or-later
-- What started a run, and jobs that run by themselves (RFC 0002, 2; crates/plektaro-service/src/jobs/schedules.rs); as
-- migrations/postgres/0013_schedules.sql. Times are milliseconds since 1970.
-- push, pull, schedule or manual; of a schedule its cron expression, of one started by hand the job.
ALTER TABLE plektaro_runs ADD COLUMN event TEXT NOT NULL DEFAULT 'push';
ALTER TABLE plektaro_runs ADD COLUMN selected TEXT;
-- Where a push found the ref; none if it made it.
ALTER TABLE plektaro_runs ADD COLUMN before TEXT;
UPDATE plektaro_runs SET event = 'pull' WHERE pull IS NOT NULL;
CREATE TABLE plektaro_schedules (
    owner     TEXT    NOT NULL,
    name      TEXT    NOT NULL,
    cron      TEXT    NOT NULL,
    next      INTEGER NOT NULL,
    -- Whose push brought the default branch where it stands; none on an open server.
    by_handle TEXT,
    PRIMARY KEY (owner, name, cron),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
) STRICT;
CREATE INDEX plektaro_schedules_next ON plektaro_schedules (next);
