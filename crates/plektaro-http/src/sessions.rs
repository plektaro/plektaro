// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a server keeps the sessions after a login, so that they outlive a restart: in its database, SQLite or
//! PostgreSQL – kernoid-auth's own table there (`kernoid_auth_sessions`). Only the hash of a session's id is stored.

use std::sync::Arc;

use kernoid_auth::sessions::{DbSessions, Sessions, kernoid_db::Db, migrate};
use plektaro_service::Database;

/// The sessions of a server, in its accounts' database: makes their table, or takes over the one that is there.
pub async fn open(database: &Database) -> Result<Arc<dyn Sessions>, String> {
    Ok(Arc::new(kept(database).await?))
}

async fn kept(database: &Database) -> Result<DbSessions, String> {
    let db = match database {
        Database::Postgres(pool) => Db::from(pool.clone()),
        Database::Sqlite(pool) => Db::from(pool.clone()),
    };
    migrate(&db).await.map_err(|e| format!("the sessions' table: {e}"))?;
    Ok(DbSessions::new(db))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::{SignedDuration, Timestamp};
    use kernoid_auth::{relying::Principal, sessions::Session};

    fn session(subject: &str, sid: &str, lifetime: SignedDuration) -> Session {
        Session {
            principal: Principal {
                subject: subject.into(),
                tenant: None,
                roles: Default::default(),
                name: Some("Ada".into()),
                email: None,
                session: Some(sid.into()),
                service: false,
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
            let database = Database::open(&folder, None).await.unwrap();
            let Database::Sqlite(pool) = &database else { unreachable!() };
            (kept(&database).await.unwrap(), pool.clone())
        };
        let hour = SignedDuration::from_hours(1);
        {
            let (sessions, _) = sqlite().await;
            sessions.put("s1", session("ada", "p1", hour)).await.unwrap();
            sessions.put(SECRET, session("ada", "p2", hour)).await.unwrap();
            sessions.put("s3", session("lin", "p3", hour)).await.unwrap();
            sessions.put("old", session("lin", "p4", -hour)).await.unwrap();
            assert!(sessions.get("old").await.unwrap().is_none());
            assert_eq!(sessions.clean_up().await.unwrap(), 1);
        }
        // Opened again, as after a restart.
        let (sessions, pool) = sqlite().await;
        let s1 = sessions.get("s1").await.unwrap().unwrap();
        assert_eq!((s1.principal.subject.as_str(), s1.principal.name.as_deref()), ("ada", Some("Ada")));
        assert!(sessions.get("nobody").await.unwrap().is_none());
        assert_eq!(sessions.remove_logins(None, Some("p1")).await.unwrap(), 1);
        assert!(sessions.get("s1").await.unwrap().is_none() && sessions.get(SECRET).await.unwrap().is_some());
        assert_eq!(sessions.remove_logins(Some("ada"), None).await.unwrap(), 1);
        sessions.remove("s3").await.unwrap();
        assert!(sessions.get("s3").await.unwrap().is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // The id itself is nowhere in the file.
        pool.close().await;
        let bytes = std::fs::read(&file).unwrap_or_default();
        assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
        let _ = std::fs::remove_dir_all(&folder);
    }
}

#[cfg(test)]
mod postgres {
    use super::*;
    use jiff::{SignedDuration, Timestamp};
    use kernoid_auth::{relying::Principal, sessions::Session};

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
            service: false,
        };
        let session = Session {
            principal: principal.clone(),
            id_token: "token".into(),
            expires_at: Timestamp::now() + SignedDuration::from_hours(1),
        };
        sessions.put(&id, session).await.unwrap();
        assert_eq!(again.get(&id).await.unwrap().unwrap().principal, principal);
        assert_eq!(again.remove_logins(Some(&principal.subject), None).await.unwrap(), 1);
        assert!(sessions.get(&id).await.unwrap().is_none());
        assert!(Database::open(&folder, Some("mysql://x")).await.is_err());
    }
}
