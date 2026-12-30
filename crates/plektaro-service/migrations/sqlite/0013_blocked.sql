-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Accounts the operator blocked, and since when (milliseconds since 1970-01-01 UTC); as
-- migrations/postgres/0011_blocked.sql.
ALTER TABLE plektaro_accounts ADD COLUMN blocked INTEGER;
