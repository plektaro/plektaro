-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The sessions after a login, in a server's SQLite database – as kernoid-auth keeps them in PostgreSQL: found by the
-- hash of their id, which itself is only in the browser's cookie.
CREATE TABLE sessions (
    id_hash          BLOB    PRIMARY KEY CHECK (length(id_hash) = 32),
    principal        TEXT    NOT NULL,
    id_token         TEXT    NOT NULL,
    -- From the principal, to end the sessions a back-channel logout names.
    subject          TEXT    NOT NULL,
    provider_session TEXT,
    -- Milliseconds since 1970-01-01 UTC.
    expires_at       INTEGER NOT NULL
) STRICT;
CREATE INDEX sessions_by_subject ON sessions (subject);
CREATE INDEX sessions_by_provider_session ON sessions (provider_session);
