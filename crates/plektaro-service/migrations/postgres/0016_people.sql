-- SPDX-License-Identifier: AGPL-3.0-or-later
-- People as the OpenID provider's directory says they are (SCIM, crates/plektaro-service/src/people.rs); as
-- migrations/sqlite/0018_people.sql. Times in milliseconds since 1970-01-01 UTC.
CREATE TABLE plektaro_people (
    -- The login, as in plektaro_accounts; the person need not have an account yet.
    issuer       text NOT NULL,
    subject      text NOT NULL,
    -- What the directory calls them here; none once it deleted them. Then only the login stays, and that it is closed.
    id           text UNIQUE,
    user_name    text NOT NULL,
    display_name text,
    -- Since when they are not active.
    deactivated  bigint,
    PRIMARY KEY (issuer, subject)
);
-- Who is kept out, and since when: by the operator, or by the directory.
CREATE VIEW plektaro_blocked AS
    SELECT a.handle AS handle, COALESCE(a.blocked, p.deactivated) AS since
    FROM plektaro_accounts a LEFT JOIN plektaro_people p ON p.issuer = a.issuer AND p.subject = a.subject
    WHERE a.blocked IS NOT NULL OR p.deactivated IS NOT NULL;
