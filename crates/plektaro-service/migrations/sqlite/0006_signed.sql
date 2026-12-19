-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Pull requests linked to their proposal in the work's log, and reviews signed into it (RFC 0001, 7.4): the event's
-- id and whose key signed it, a person of the work.
ALTER TABLE plektaro_pulls ADD COLUMN proposal TEXT;
ALTER TABLE plektaro_pull_reviews ADD COLUMN event TEXT;
ALTER TABLE plektaro_pull_reviews ADD COLUMN signer TEXT;
