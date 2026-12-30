-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The results of jobs (RFC 0002, 7): the bytes are in the store of large files, below the job's id. As
-- migrations/sqlite/0014_results.sql.
CREATE TABLE plektaro_results (
    job     text NOT NULL REFERENCES plektaro_jobs (id) ON DELETE CASCADE,
    name    text NOT NULL,
    sha256  text NOT NULL,
    size    bigint NOT NULL,
    -- Whether its time is over: then only this row is left.
    removed boolean NOT NULL DEFAULT false,
    PRIMARY KEY (job, name)
);
-- Those whose time will come.
CREATE INDEX plektaro_results_kept ON plektaro_results (job) WHERE NOT removed;
