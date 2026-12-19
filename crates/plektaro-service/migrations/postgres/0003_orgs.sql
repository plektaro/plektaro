-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Organisations, teams, repositories and who may do what with them (crates/plektaro-service/src/access.rs); as
-- migrations/sqlite/0004_orgs.sql. An organisation is an owner like a person, so both share one table and one
-- namespace of handles; an organisation has no login, keys or tokens.
ALTER TABLE plektaro_accounts ADD COLUMN kind text NOT NULL DEFAULT 'person' CHECK (kind IN ('person', 'org'));
-- The repositories of a server; their Git repositories are on disk (<owner>/<name>.git). The owner has no foreign
-- key: a server that ran open has repositories of owners without an account.
CREATE TABLE plektaro_repos (
    owner   text    NOT NULL,
    name    text    NOT NULL,
    private boolean NOT NULL DEFAULT false,
    created bigint NOT NULL,
    PRIMARY KEY (owner, name)
);
CREATE TABLE plektaro_org_members (
    org     text    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    handle  text    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    role    text    NOT NULL CHECK (role IN ('owner', 'member')),
    created bigint NOT NULL,
    PRIMARY KEY (org, handle)
);
CREATE INDEX plektaro_org_members_by_handle ON plektaro_org_members (handle);
CREATE TABLE plektaro_teams (
    org        text    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    name       text    NOT NULL,
    permission text    NOT NULL CHECK (permission IN ('read', 'write', 'admin')),
    -- Whether the team has every repository of the organisation, those made later too.
    all_repos  boolean NOT NULL DEFAULT false,
    created    bigint NOT NULL,
    PRIMARY KEY (org, name)
);
-- Only members of the organisation are in its teams; who leaves it leaves its teams.
CREATE TABLE plektaro_team_members (
    org    text NOT NULL,
    team   text NOT NULL,
    handle text NOT NULL,
    PRIMARY KEY (org, team, handle),
    FOREIGN KEY (org, team) REFERENCES plektaro_teams (org, name) ON DELETE CASCADE,
    FOREIGN KEY (org, handle) REFERENCES plektaro_org_members (org, handle) ON DELETE CASCADE
);
CREATE TABLE plektaro_team_repos (
    org  text NOT NULL,
    team text NOT NULL,
    name text NOT NULL,
    PRIMARY KEY (org, team, name),
    FOREIGN KEY (org, team) REFERENCES plektaro_teams (org, name) ON DELETE CASCADE,
    FOREIGN KEY (org, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
);
-- People given a permission on one repository.
CREATE TABLE plektaro_collaborators (
    owner      text    NOT NULL,
    name       text    NOT NULL,
    handle     text    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    permission text    NOT NULL CHECK (permission IN ('read', 'write', 'admin')),
    created    bigint NOT NULL,
    PRIMARY KEY (owner, name, handle),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
);
CREATE INDEX plektaro_collaborators_by_handle ON plektaro_collaborators (handle);
