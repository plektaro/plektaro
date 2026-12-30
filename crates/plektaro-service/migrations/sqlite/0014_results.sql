-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The results of jobs (RFC 0002, 7): the bytes are in the store of large files, below the job's id. As
-- migrations/postgres/0012_results.sql.
CREATE TABLE plektaro_results (
    job     TEXT NOT NULL REFERENCES plektaro_jobs (id) ON DELETE CASCADE,
    name    TEXT NOT NULL,
    sha256  TEXT NOT NULL,
    size    INTEGER NOT NULL,
    -- Whether its time is over: then only this row is left.
    removed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (job, name)
) STRICT;
-- Those whose time will come.
CREATE INDEX plektaro_results_kept ON plektaro_results (job) WHERE removed = 0;
