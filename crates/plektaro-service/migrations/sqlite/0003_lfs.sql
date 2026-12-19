-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Which repository holds which object of Git LFS (crates/plektaro-service/src/lfs.rs); the objects themselves are in
-- the store of large files, once for every repository. As migrations/postgres/0002_lfs.sql.
CREATE TABLE plektaro_lfs_objects (
    owner   TEXT    NOT NULL,
    name    TEXT    NOT NULL,
    oid     TEXT    NOT NULL CHECK (length(oid) = 64),
    size    INTEGER NOT NULL CHECK (size >= 0),
    created INTEGER NOT NULL,
    PRIMARY KEY (owner, name, oid)
) STRICT;
