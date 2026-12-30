-- SPDX-License-Identifier: AGPL-3.0-or-later
-- What commits and annotated tags were called before their repository was converted to SHA-256 on its import
-- (crates/plektaro-service/src/former.rs); as migrations/postgres/0015_former_ids.sql.
CREATE TABLE plektaro_former_ids (
    owner  TEXT NOT NULL,
    name   TEXT NOT NULL,
    -- The SHA-1, 40 digits.
    former TEXT NOT NULL,
    -- The SHA-256, 64 digits.
    id     TEXT NOT NULL,
    PRIMARY KEY (owner, name, former),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
) STRICT;
CREATE INDEX plektaro_former_ids_id ON plektaro_former_ids (owner, name, id);
