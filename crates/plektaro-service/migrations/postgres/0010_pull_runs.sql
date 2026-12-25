-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Runs of pull requests, and runs that a later commit made pointless (RFC 0002, 3); as
-- migrations/sqlite/0012_pull_runs.sql.
-- The pull request it is of, and the ref that is to be brought into; none for a push.
ALTER TABLE plektaro_runs ADD COLUMN pull bigint;
ALTER TABLE plektaro_runs ADD COLUMN base text;
-- Whether it was stopped as its branch had moved on.
ALTER TABLE plektaro_runs ADD COLUMN superseded boolean NOT NULL DEFAULT false;
CREATE INDEX plektaro_runs_reference ON plektaro_runs (owner, name, reference);
