-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Pull requests, their comments and reviews (crates/plektaro-service/src/pulls.rs); as
-- migrations/sqlite/0005_pulls.sql. Authors are handles without a foreign key: what someone wrote stays when their
-- account goes, and an open server has no accounts (then the author is NULL).
-- The next number of a repository, for its pull requests – and its issues later, which share the numbers.
ALTER TABLE plektaro_repos ADD COLUMN next_number bigint NOT NULL DEFAULT 1;
CREATE TABLE plektaro_pulls (
    owner        text   NOT NULL,
    name         text   NOT NULL,
    number       bigint NOT NULL,
    title        text   NOT NULL,
    body         text   NOT NULL,
    author       text,
    -- The branches: what it asks to be brought in (head) and where (base).
    base         text   NOT NULL,
    head         text   NOT NULL,
    state        text   NOT NULL CHECK (state IN ('open', 'closed', 'merged')),
    -- Where the head stood when it was merged or closed, and the commit that merged it.
    head_commit  text,
    merge_commit text,
    closed_by    text,
    created      bigint NOT NULL,
    updated      bigint NOT NULL,
    PRIMARY KEY (owner, name, number),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
);
CREATE TABLE plektaro_pull_reviews (
    id        bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    owner     text   NOT NULL,
    name      text   NOT NULL,
    number    bigint NOT NULL,
    author    text,
    verdict   text   NOT NULL CHECK (verdict IN ('approve', 'changes', 'comment')),
    body      text   NOT NULL,
    -- The commit the verdict is on: a review holds for exactly that head (RFC 0001, 7.4).
    commit_id text   NOT NULL,
    created   bigint NOT NULL,
    FOREIGN KEY (owner, name, number) REFERENCES plektaro_pulls (owner, name, number) ON DELETE CASCADE
);
CREATE INDEX plektaro_pull_reviews_of ON plektaro_pull_reviews (owner, name, number);
-- Comments on the pull request, or on a line of its diff (path, line, side, commit).
CREATE TABLE plektaro_pull_comments (
    id        bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    owner     text   NOT NULL,
    name      text   NOT NULL,
    number    bigint NOT NULL,
    author    text,
    body      text   NOT NULL,
    path      text,
    line      bigint,
    side      text   CHECK (side IN ('old', 'new')),
    commit_id text,
    created   bigint NOT NULL,
    FOREIGN KEY (owner, name, number) REFERENCES plektaro_pulls (owner, name, number) ON DELETE CASCADE
);
CREATE INDEX plektaro_pull_comments_of ON plektaro_pull_comments (owner, name, number);
