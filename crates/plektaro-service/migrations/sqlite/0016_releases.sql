-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Releases and their files (crates/plektaro-service/src/releases.rs); as migrations/postgres/0014_releases.sql. Times are
-- milliseconds since 1970. The bytes are in the store of large files, below releases/<id>/.
CREATE TABLE plektaro_releases (
    id         TEXT    NOT NULL PRIMARY KEY,
    owner      TEXT    NOT NULL,
    name       TEXT    NOT NULL,
    tag        TEXT    NOT NULL,
    -- Where the tag was when it was published; of a draft, when that was made.
    commit_id  TEXT    NOT NULL,
    title      TEXT    NOT NULL,
    notes      TEXT    NOT NULL,
    prerelease INTEGER NOT NULL CHECK (prerelease IN (0, 1)),
    -- A handle without a foreign key, or a name elsewhere, such as octocat@github.com.
    author     TEXT,
    created    INTEGER NOT NULL,
    -- None while it is a draft. From then on its files do not change.
    published  INTEGER,
    UNIQUE (owner, name, tag),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
) STRICT;
CREATE TABLE plektaro_release_files (
    release_id TEXT    NOT NULL REFERENCES plektaro_releases (id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    sha256     TEXT    NOT NULL,
    size       INTEGER NOT NULL,
    PRIMARY KEY (release_id, name)
) STRICT;
