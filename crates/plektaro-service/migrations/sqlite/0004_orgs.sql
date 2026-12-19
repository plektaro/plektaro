-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Organisations, teams, repositories and who may do what with them (crates/plektaro-service/src/access.rs); as
-- migrations/postgres/0003_orgs.sql. An organisation is an owner like a person, so both share one table and one
-- namespace of handles; an organisation has no login, keys or tokens.
ALTER TABLE plektaro_accounts ADD COLUMN kind TEXT NOT NULL DEFAULT 'person' CHECK (kind IN ('person', 'org'));
-- The repositories of a server; their Git repositories are on disk (<owner>/<name>.git). The owner has no foreign
-- key: a server that ran open has repositories of owners without an account.
CREATE TABLE plektaro_repos (
    owner   TEXT    NOT NULL,
    name    TEXT    NOT NULL,
    private INTEGER NOT NULL DEFAULT 0 CHECK (private IN (0, 1)),
    created INTEGER NOT NULL,
    PRIMARY KEY (owner, name)
) STRICT;
CREATE TABLE plektaro_org_members (
    org     TEXT    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    handle  TEXT    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    role    TEXT    NOT NULL CHECK (role IN ('owner', 'member')),
    created INTEGER NOT NULL,
    PRIMARY KEY (org, handle)
) STRICT;
CREATE INDEX plektaro_org_members_by_handle ON plektaro_org_members (handle);
CREATE TABLE plektaro_teams (
    org        TEXT    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    permission TEXT    NOT NULL CHECK (permission IN ('read', 'write', 'admin')),
    -- Whether the team has every repository of the organisation, those made later too.
    all_repos  INTEGER NOT NULL DEFAULT 0 CHECK (all_repos IN (0, 1)),
    created    INTEGER NOT NULL,
    PRIMARY KEY (org, name)
) STRICT;
-- Only members of the organisation are in its teams; who leaves it leaves its teams.
CREATE TABLE plektaro_team_members (
    org    TEXT NOT NULL,
    team   TEXT NOT NULL,
    handle TEXT NOT NULL,
    PRIMARY KEY (org, team, handle),
    FOREIGN KEY (org, team) REFERENCES plektaro_teams (org, name) ON DELETE CASCADE,
    FOREIGN KEY (org, handle) REFERENCES plektaro_org_members (org, handle) ON DELETE CASCADE
) STRICT;
CREATE TABLE plektaro_team_repos (
    org  TEXT NOT NULL,
    team TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (org, team, name),
    FOREIGN KEY (org, team) REFERENCES plektaro_teams (org, name) ON DELETE CASCADE,
    FOREIGN KEY (org, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
) STRICT;
-- People given a permission on one repository.
CREATE TABLE plektaro_collaborators (
    owner      TEXT    NOT NULL,
    name       TEXT    NOT NULL,
    handle     TEXT    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    permission TEXT    NOT NULL CHECK (permission IN ('read', 'write', 'admin')),
    created    INTEGER NOT NULL,
    PRIMARY KEY (owner, name, handle),
    FOREIGN KEY (owner, name) REFERENCES plektaro_repos (owner, name) ON DELETE CASCADE
) STRICT;
CREATE INDEX plektaro_collaborators_by_handle ON plektaro_collaborators (handle);
