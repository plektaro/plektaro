-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Which repository holds which object of Git LFS (crates/plektaro-service/src/lfs.rs); the objects themselves are in
-- the store of large files, once for every repository. As migrations/sqlite/0003_lfs.sql.
CREATE TABLE plektaro_lfs_objects (
    owner   text   NOT NULL,
    name    text   NOT NULL,
    oid     text   NOT NULL CHECK (length(oid) = 64),
    size    bigint NOT NULL CHECK (size >= 0),
    created bigint NOT NULL,
    PRIMARY KEY (owner, name, oid)
);
