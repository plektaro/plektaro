-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The accounts of a server (crates/plektaro-service/src/accounts.rs); as migrations/sqlite/0002_accounts.sql.
-- Secrets only as their SHA-256; times in milliseconds since 1970-01-01 UTC. The sessions after a login are
-- kernoid-auth's own table (kernoid_auth_sessions), with its own migrations.
CREATE TABLE plektaro_accounts (
    handle  text   PRIMARY KEY,
    name    text,
    -- The login at an OpenID provider, if the account has one.
    issuer  text,
    subject text,
    created bigint NOT NULL,
    UNIQUE (issuer, subject),
    CHECK ((issuer IS NULL) = (subject IS NULL))
);
CREATE TABLE plektaro_ssh_keys (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    handle      text   NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    title       text   NOT NULL,
    key         text   NOT NULL,
    fingerprint text   NOT NULL UNIQUE,
    created     bigint NOT NULL
);
CREATE INDEX plektaro_ssh_keys_by_handle ON plektaro_ssh_keys (handle);
CREATE TABLE plektaro_tokens (
    id      bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    handle  text   NOT NULL REFERENCES plektaro_accounts (handle) ON DELETE CASCADE,
    title   text   NOT NULL,
    hash    text   NOT NULL UNIQUE,
    created bigint NOT NULL
);
CREATE INDEX plektaro_tokens_by_handle ON plektaro_tokens (handle);
