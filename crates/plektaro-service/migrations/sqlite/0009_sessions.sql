-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The sessions after a login are in kernoid-auth's own table now, as in PostgreSQL (kernoid_auth_sessions, made when
-- the server starts). Those kept here last hours: people log in again once.
DROP TABLE sessions;
