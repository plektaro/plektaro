-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Whether how a job ended was looked at for the work's log: a rule may ask for it as a check (RFC 0001, 7.7). As
-- migrations/sqlite/0011_checks.sql. No rule asked for those that are over.
ALTER TABLE plektaro_jobs ADD COLUMN checked boolean NOT NULL DEFAULT false;
UPDATE plektaro_jobs SET checked = true WHERE state IN ('done', 'failed', 'cancelled', 'skipped');
CREATE INDEX plektaro_jobs_unchecked ON plektaro_jobs (finished) WHERE NOT checked;
