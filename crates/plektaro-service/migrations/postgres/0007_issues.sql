-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Issues, their comments and labels (crates/plektaro-service/src/issues.rs); as migrations/sqlite/0008_issues.sql.
-- They share their numbers with the pull requests of their repository (plektaro_repos.next_number). Authors as there:
-- handles without a foreign key, or – for what was imported – a name elsewhere, such as octocat@github.com.
CREATE TABLE plektaro_issues (
    owner     TEXT    NOT NULL,
    name      TEXT    NOT NULL,
    number    bigint NOT NULL,
    title     TEXT    NOT NULL,
    body      TEXT    NOT NULL,
    author    TEXT,
    state     TEXT    NOT NULL CHECK (state IN ('open', 'done', 'dropped')),
    closed_by TEXT,
    created   bigint NOT NULL,
    updated   bigint NOT NULL,
    PRIMARY KEY (owner, name, number),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
);
CREATE TABLE plektaro_issue_comments (
    id      bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    owner   TEXT    NOT NULL,
    name    TEXT    NOT NULL,
    number  bigint NOT NULL,
    author  TEXT,
    body    TEXT    NOT NULL,
    created bigint NOT NULL,
    FOREIGN KEY (owner, name, number) REFERENCES plektaro_issues (owner, name, number) ON DELETE CASCADE
);
CREATE INDEX plektaro_issue_comments_of ON plektaro_issue_comments (owner, name, number);
CREATE TABLE plektaro_labels (
    owner       TEXT NOT NULL,
    name        TEXT NOT NULL,
    label       TEXT NOT NULL,
    -- Six hexadecimal digits.
    color       TEXT NOT NULL,
    description TEXT NOT NULL,
    PRIMARY KEY (owner, name, label),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
);
CREATE TABLE plektaro_issue_labels (
    owner  TEXT    NOT NULL,
    name   TEXT    NOT NULL,
    number bigint NOT NULL,
    label  TEXT    NOT NULL,
    PRIMARY KEY (owner, name, number, label),
    FOREIGN KEY (owner, name, number) REFERENCES plektaro_issues (owner, name, number) ON DELETE CASCADE,
    FOREIGN KEY (owner, name, label) REFERENCES plektaro_labels (owner, name, label) ON DELETE CASCADE
);
