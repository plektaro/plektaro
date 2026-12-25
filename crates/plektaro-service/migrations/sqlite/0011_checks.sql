-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Whether how a job ended was looked at for the work's log: a rule may ask for it as a check (RFC 0001, 7.7). As
-- migrations/postgres/0009_checks.sql. No rule asked for those that are over.
ALTER TABLE plektaro_jobs ADD COLUMN checked INTEGER NOT NULL DEFAULT 0;
UPDATE plektaro_jobs SET checked = 1 WHERE state IN ('done', 'failed', 'cancelled', 'skipped');
CREATE INDEX plektaro_jobs_unchecked ON plektaro_jobs (finished) WHERE checked = 0;
