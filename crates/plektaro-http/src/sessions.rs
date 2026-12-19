// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a server keeps the sessions after a login, so that they outlive a restart: in its database – SQLite in its
//! folder (the table `sessions`), or PostgreSQL (kernoid-auth's own table).

use std::sync::Arc;

use jiff::Timestamp;
use kernoid_auth::sessions::{BoxFuture, PgSessions, Session, Sessions};
use plektaro_service::Database;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};

/// The sessions of a server, in its accounts' database ([`Database::open`] brings SQLite's table up to date;
/// kernoid-auth keeps its own in PostgreSQL).
pub async fn open(database: &Database) -> Result<Arc<dyn Sessions>, String> {
    match database {
        Database::Postgres(pool) => {
            PgSessions::migrate(pool).await.map_err(|e| format!("the database's tables: {e}"))?;
            Ok(Arc::new(PgSessions::new(pool.clone())))
        }
        Database::Sqlite(pool) => Ok(Arc::new(SqliteSessions { pool: pool.clone() })),
    }
}

/// Sessions in SQLite. Only the hash of a session's id is stored.
#[derive(Debug, Clone)]
pub struct SqliteSessions {
    pool: SqlitePool,
}

impl SqliteSessions {
    /// Removes expired sessions; how many.
    pub async fn clean_up(&self) -> Result<u64, sqlx::Error> {
        let done = sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
            .bind(Timestamp::now().as_millisecond())
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected())
    }
}

fn id_hash(id: &str) -> Vec<u8> {
    Sha256::digest(id.as_bytes()).to_vec()
}

fn logged(result: Result<impl Sized, sqlx::Error>, what: &str) {
    if let Err(error) = result {
        eprintln!("plektaro: sessions: {what}: {error}");
    }
}

impl Sessions for SqliteSessions {
    fn put<'a>(&'a self, id: &'a str, session: Session) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let principal = serde_json::to_string(&session.principal).unwrap_or_default();
            let result = sqlx::query(
                "INSERT INTO sessions (id_hash, principal, id_token, subject, provider_session, expires_at)
                 VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT (id_hash) DO UPDATE SET principal = excluded.principal, id_token = excluded.id_token,
                   subject = excluded.subject, provider_session = excluded.provider_session,
                   expires_at = excluded.expires_at",
            )
            .bind(id_hash(id))
            .bind(principal)
            .bind(&session.id_token)
            .bind(&session.principal.subject)
            .bind(&session.principal.session)
            .bind(session.expires_at.as_millisecond())
            .execute(&self.pool)
            .await;
            logged(result, "storing a session");
        })
    }

    fn get<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Option<Session>> {
        Box::pin(async move {
            let row = sqlx::query(
                "SELECT principal, id_token, expires_at FROM sessions WHERE id_hash = ? AND expires_at > ?",
            )
            .bind(id_hash(id))
            .bind(Timestamp::now().as_millisecond())
            .fetch_optional(&self.pool)
            .await;
            let row = match row {
                Ok(row) => row?,
                Err(error) => {
                    eprintln!("plektaro: sessions: reading a session: {error}");
                    return None;
                }
            };
            let principal: String = row.try_get("principal").ok()?;
            Some(Session {
                principal: serde_json::from_str(&principal).ok()?,
                id_token: row.try_get("id_token").ok()?,
                expires_at: Timestamp::from_millisecond(row.try_get("expires_at").ok()?).ok()?,
            })
        })
    }

    fn remove<'a>(&'a self, id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let result =
                sqlx::query("DELETE FROM sessions WHERE id_hash = ?").bind(id_hash(id)).execute(&self.pool).await;
            logged(result, "removing a session");
        })
    }

    fn remove_logins<'a>(&'a self, subject: Option<&'a str>, session: Option<&'a str>) -> BoxFuture<'a, usize> {
        Box::pin(async move {
            let query = match (subject, session) {
                (_, Some(sid)) => sqlx::query("DELETE FROM sessions WHERE provider_session = ?").bind(sid),
                (Some(sub), None) => sqlx::query("DELETE FROM sessions WHERE subject = ?").bind(sub),
                (None, None) => return 0,
            };
            match query.execute(&self.pool).await {
                Ok(done) => done.rows_affected() as usize,
                Err(error) => {
                    eprintln!("plektaro: sessions: back-channel logout: {error}");
                    0
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::SignedDuration;
    use kernoid_auth::relying::Principal;

    fn session(subject: &str, sid: &str, lifetime: SignedDuration) -> Session {
        Session {
            principal: Principal {
                subject: subject.into(),
                tenant: None,
                roles: Default::default(),
                name: Some("Ada".into()),
                email: None,
                session: Some(sid.into()),
            },
            id_token: "token".into(),
            expires_at: Timestamp::now() + lifetime,
        }
    }

    const SECRET: &str = "session-id-that-only-the-cookie-holds";

    #[tokio::test]
    async fn sessions_outlive_a_restart_and_end_as_asked() {
        let folder = std::env::temp_dir().join(format!("plektaro-sessions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let file = plektaro_service::database_file(&folder);
        let sqlite = || async {
            let Database::Sqlite(pool) = Database::open(&folder, None).await.unwrap() else { unreachable!() };
            SqliteSessions { pool }
        };
        let hour = SignedDuration::from_hours(1);
        {
            let sessions = sqlite().await;
            sessions.put("s1", session("ada", "p1", hour)).await;
            sessions.put(SECRET, session("ada", "p2", hour)).await;
            sessions.put("s3", session("lin", "p3", hour)).await;
            sessions.put("old", session("lin", "p4", -hour)).await;
            assert!(sessions.get("old").await.is_none());
            assert_eq!(sessions.clean_up().await.unwrap(), 1);
        }
        // Opened again, as after a restart.
        let sessions = sqlite().await;
        let s1 = sessions.get("s1").await.unwrap();
        assert_eq!((s1.principal.subject.as_str(), s1.principal.name.as_deref()), ("ada", Some("Ada")));
        assert!(sessions.get("nobody").await.is_none());
        assert_eq!(sessions.remove_logins(None, Some("p1")).await, 1);
        assert!(sessions.get("s1").await.is_none() && sessions.get(SECRET).await.is_some());
        assert_eq!(sessions.remove_logins(Some("ada"), None).await, 1);
        sessions.remove("s3").await;
        assert!(sessions.get("s3").await.is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // The id itself is nowhere in the file.
        sessions.pool.close().await;
        let bytes = std::fs::read(&file).unwrap_or_default();
        assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
        let _ = std::fs::remove_dir_all(&folder);
    }
}

#[cfg(test)]
mod postgres {
    use super::*;
    use jiff::SignedDuration;
    use kernoid_auth::relying::Principal;

    /// Against a PostgreSQL database, if `PLEKTARO_TEST_DATABASE_URL` names one (CI does); otherwise skipped.
    #[tokio::test]
    async fn sessions_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let folder = std::env::temp_dir();
        let sessions = open(&Database::open(&folder, Some(&url)).await.unwrap()).await.unwrap();
        // Opened twice, as by two servers or after a restart: the migrations run once.
        let again = open(&Database::open(&folder, Some(&url)).await.unwrap()).await.unwrap();
        let id = format!("pg-session-{}", std::process::id());
        let principal = Principal {
            subject: format!("ada-{}", std::process::id()),
            tenant: None,
            roles: Default::default(),
            name: Some("Ada".into()),
            email: None,
            session: Some(format!("p-{}", std::process::id())),
        };
        let session = Session {
            principal: principal.clone(),
            id_token: "token".into(),
            expires_at: Timestamp::now() + SignedDuration::from_hours(1),
        };
        sessions.put(&id, session).await;
        assert_eq!(again.get(&id).await.unwrap().principal, principal);
        assert_eq!(again.remove_logins(Some(&principal.subject), None).await, 1);
        assert!(sessions.get(&id).await.is_none());
        assert!(Database::open(&folder, Some("mysql://x")).await.is_err());
    }
}
