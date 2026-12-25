-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Runs of pull requests, and runs that a later commit made pointless (RFC 0002, 3); as
-- migrations/postgres/0010_pull_runs.sql.
-- The pull request it is of, and the ref that is to be brought into; none for a push.
ALTER TABLE plektaro_runs ADD COLUMN pull INTEGER;
ALTER TABLE plektaro_runs ADD COLUMN base TEXT;
-- Whether it was stopped as its branch had moved on.
ALTER TABLE plektaro_runs ADD COLUMN superseded INTEGER NOT NULL DEFAULT 0;
CREATE INDEX plektaro_runs_reference ON plektaro_runs (owner, name, reference);
