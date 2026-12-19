-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Pull requests, their comments and reviews (crates/plektaro-service/src/pulls.rs); as
-- migrations/postgres/0004_pulls.sql. Authors are handles without a foreign key: what someone wrote stays when their
-- account goes, and an open server has no accounts (then the author is NULL).
-- The next number of a repository, for its pull requests – and its issues later, which share the numbers.
ALTER TABLE plektaro_repos ADD COLUMN next_number INTEGER NOT NULL DEFAULT 1;
CREATE TABLE plektaro_pulls (
    owner        TEXT    NOT NULL,
    name         TEXT    NOT NULL,
    number       INTEGER NOT NULL,
    title        TEXT    NOT NULL,
    body         TEXT    NOT NULL,
    author       TEXT,
    -- The branches: what it asks to be brought in (head) and where (base).
    base         TEXT    NOT NULL,
    head         TEXT    NOT NULL,
    state        TEXT    NOT NULL CHECK (state IN ('open', 'closed', 'merged')),
    -- Where the head stood when it was merged or closed, and the commit that merged it.
    head_commit  TEXT,
    merge_commit TEXT,
    closed_by    TEXT,
    created      INTEGER NOT NULL,
    updated      INTEGER NOT NULL,
    PRIMARY KEY (owner, name, number),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
) STRICT;
CREATE TABLE plektaro_pull_reviews (
    id        INTEGER PRIMARY KEY,
    owner     TEXT    NOT NULL,
    name      TEXT    NOT NULL,
    number    INTEGER NOT NULL,
    author    TEXT,
    verdict   TEXT    NOT NULL CHECK (verdict IN ('approve', 'changes', 'comment')),
    body      TEXT    NOT NULL,
    -- The commit the verdict is on: a review holds for exactly that head (RFC 0001, 7.4).
    commit_id TEXT    NOT NULL,
    created   INTEGER NOT NULL,
    FOREIGN KEY (owner, name, number) REFERENCES plektaro_pulls (owner, name, number) ON DELETE CASCADE
) STRICT;
CREATE INDEX plektaro_pull_reviews_of ON plektaro_pull_reviews (owner, name, number);
-- Comments on the pull request, or on a line of its diff (path, line, side, commit).
CREATE TABLE plektaro_pull_comments (
    id        INTEGER PRIMARY KEY,
    owner     TEXT    NOT NULL,
    name      TEXT    NOT NULL,
    number    INTEGER NOT NULL,
    author    TEXT,
    body      TEXT    NOT NULL,
    path      TEXT,
    line      INTEGER,
    side      TEXT    CHECK (side IN ('old', 'new')),
    commit_id TEXT,
    created   INTEGER NOT NULL,
    FOREIGN KEY (owner, name, number) REFERENCES plektaro_pulls (owner, name, number) ON DELETE CASCADE
) STRICT;
CREATE INDEX plektaro_pull_comments_of ON plektaro_pull_comments (owner, name, number);
