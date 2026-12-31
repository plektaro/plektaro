-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Pull requests whose jobs are yet to start, as only so many of a branch have a run at the same time (RFC 0002, 2;
-- crates/plektaro-service/src/jobs/pulls.rs); as migrations/postgres/0017_pulls_due.sql.
-- From when on they may, in milliseconds since 1970 – none if there is nothing to start –, and who brought the commit.
ALTER TABLE plektaro_pulls ADD COLUMN run_due INTEGER;
ALTER TABLE plektaro_pulls ADD COLUMN run_by TEXT;
CREATE INDEX plektaro_pulls_due ON plektaro_pulls (run_due) WHERE run_due IS NOT NULL;
