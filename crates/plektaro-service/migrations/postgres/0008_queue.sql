-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Jobs that may run are handed out by kernoid's queue (KPR 0018; its tables queue_* are made by kernoid-platform, before
-- these are used); as migrations/sqlite/0010_queue.sql. plektaro_jobs keeps what the queue does not know: what a job needs, its
-- approval, its secrets. `ready` there means that the queue has it, or is about to: how it stands is asked there.
-- plektaro_job_logs keeps the logs of jobs from before.

-- What ran is lost to its runner, which knows it by another id. How far a deployment got no one knows.
UPDATE plektaro_jobs SET state = 'failed', error = 'the server was updated while it ran', finished = (extract(epoch FROM now()) * 1000)::bigint
    WHERE state = 'running' AND environment IS NOT NULL;
UPDATE plektaro_jobs SET state = 'ready', started = NULL WHERE state = 'running';
UPDATE plektaro_jobs SET attempts = 0, token_hash = NULL, masks = NULL, lease_until = NULL;

ALTER TABLE plektaro_jobs DROP COLUMN runner;
ALTER TABLE plektaro_jobs DROP COLUMN cancelling;
ALTER TABLE plektaro_jobs DROP COLUMN log_size;
-- Until when one instance of the server asks for its deployment.
ALTER TABLE plektaro_jobs RENAME COLUMN lease_until TO asking_until;
-- Its job in the queue; `attempts` is the attempt that was handed out last, `said_done` the one whose runner said that it
-- ended well.
ALTER TABLE plektaro_jobs ADD COLUMN queue_job text;
ALTER TABLE plektaro_jobs ADD COLUMN said_done bigint NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX plektaro_jobs_queue_job ON plektaro_jobs (queue_job);

-- The queue knows the runners, and here is which token each registered with. They register anew.
DROP TABLE plektaro_runners;
CREATE TABLE plektaro_runners (
    id    text PRIMARY KEY,
    token text NOT NULL REFERENCES plektaro_runner_tokens (id) ON DELETE CASCADE
);
