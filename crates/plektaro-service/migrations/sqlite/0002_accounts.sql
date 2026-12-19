-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The accounts of a server (crates/plektaro-service/src/accounts.rs); as migrations/postgres/0001_accounts.sql.
-- Secrets only as their SHA-256; times in milliseconds since 1970-01-01 UTC.
CREATE TABLE plektaro_accounts (
    handle  TEXT    PRIMARY KEY,
    name    TEXT,
    -- The login at an OpenID provider, if the account has one.
    issuer  TEXT,
    subject TEXT,
    created INTEGER NOT NULL,
    UNIQUE (issuer, subject),
    CHECK ((issuer IS NULL) = (subject IS NULL))
) STRICT;
CREATE TABLE plektaro_ssh_keys (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    handle      TEXT    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    title       TEXT    NOT NULL,
    key         TEXT    NOT NULL,
    fingerprint TEXT    NOT NULL UNIQUE,
    created     INTEGER NOT NULL
) STRICT;
CREATE INDEX plektaro_ssh_keys_by_handle ON plektaro_ssh_keys (handle);
CREATE TABLE plektaro_tokens (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    handle  TEXT    NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    title   TEXT    NOT NULL,
    hash    TEXT    NOT NULL UNIQUE,
    created INTEGER NOT NULL
) STRICT;
CREATE INDEX plektaro_tokens_by_handle ON plektaro_tokens (handle);
