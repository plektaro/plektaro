// SPDX-License-Identifier: AGPL-3.0-or-later
//! People as the OpenID provider's directory says they are, sent with SCIM (RFC 7644, `plektaro-api/src/scim.rs`): who is
//! no longer active there is kept out here, with tokens and SSH keys too. A person is known by their login – the
//! directory's `externalId` is the `sub` of the login –, and may be known before they have an account. Whom the operator
//! blocked stays blocked whatever the directory says, and the other way round.

use kernoid_crypt::secret;

use crate::{
    accounts::now,
    database::{Database, with_pool},
};

/// Why a person could not be read or kept.
#[derive(Debug, thiserror::Error)]
pub enum PersonError {
    /// The directory has this login already.
    #[error("there is a user with this externalId")]
    Exists,
    /// No person with this id.
    #[error("no such user")]
    NotFound,
    #[error("the directory's people: {0}")]
    Database(#[from] sqlx::Error),
    #[error("no randomness")]
    Random,
}

/// A person in the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    /// What the directory calls them here.
    pub id: String,
    /// The `sub` of their login.
    pub subject: String,
    pub user_name: String,
    pub display_name: Option<String>,
    pub active: bool,
}

/// By what a person is looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wanted {
    Everyone,
    Subject(String),
    /// Whatever its case.
    UserName(String),
}

/// The people of one provider, cheap to clone.
#[derive(Debug, Clone)]
pub struct People {
    database: Database,
    issuer: String,
}

type Row = (String, String, String, Option<String>, Option<i64>);

fn person((id, subject, user_name, display_name, deactivated): Row) -> Person {
    Person { id, subject, user_name, display_name, active: deactivated.is_none() }
}

impl People {
    /// Those who log in at `issuer`.
    pub fn new(database: Database, issuer: &str) -> Self {
        People { database, issuer: issuer.to_owned() }
    }

    /// How many there are, and `count` of them from the `skip`th on.
    pub async fn list(&self, wanted: &Wanted, skip: u32, count: u32) -> Result<(u64, Vec<Person>), PersonError> {
        let (subject, name) = match wanted {
            Wanted::Everyone => (None, None),
            Wanted::Subject(subject) => (Some(subject.as_str()), None),
            Wanted::UserName(name) => (None, Some(name.as_str())),
        };
        let (total, rows): (i64, Vec<Row>) = with_pool!(&self.database, pool => {
            let total = sqlx::query_scalar(
                "SELECT count(*) FROM plektaro_people WHERE issuer = $1 AND id IS NOT NULL
                     AND (CAST($2 AS TEXT) IS NULL OR subject = $2)
                     AND (CAST($3 AS TEXT) IS NULL OR lower(user_name) = lower($3))",
            )
            .bind(&self.issuer).bind(subject).bind(name).fetch_one(pool).await?;
            let rows = sqlx::query_as(
                "SELECT id, subject, user_name, display_name, deactivated FROM plektaro_people
                 WHERE issuer = $1 AND id IS NOT NULL
                     AND (CAST($2 AS TEXT) IS NULL OR subject = $2)
                     AND (CAST($3 AS TEXT) IS NULL OR lower(user_name) = lower($3))
                 ORDER BY subject LIMIT $4 OFFSET $5",
            )
            .bind(&self.issuer).bind(subject).bind(name).bind(i64::from(count)).bind(i64::from(skip))
            .fetch_all(pool).await?;
            (total, rows)
        });
        Ok((total as u64, rows.into_iter().map(person).collect()))
    }

    /// The person with this id.
    pub async fn get(&self, id: &str) -> Result<Person, PersonError> {
        let row: Option<Row> = with_pool!(&self.database, pool => {
            sqlx::query_as("SELECT id, subject, user_name, display_name, deactivated FROM plektaro_people
                 WHERE issuer = $1 AND id = $2")
                .bind(&self.issuer).bind(id).fetch_optional(pool).await?
        });
        row.map(person).ok_or(PersonError::NotFound)
    }

    /// Takes in someone the directory did not have yet, or had deleted.
    pub async fn add(
        &self,
        subject: &str,
        user_name: &str,
        display_name: Option<&str>,
        active: bool,
    ) -> Result<Person, PersonError> {
        let id = secret::token().map_err(|_| PersonError::Random)?;
        let done = with_pool!(&self.database, pool => {
            sqlx::query(
                "INSERT INTO plektaro_people (issuer, subject, id, user_name, display_name, deactivated)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (issuer, subject) DO UPDATE SET id = excluded.id, user_name = excluded.user_name,
                     display_name = excluded.display_name, deactivated = excluded.deactivated
                 WHERE plektaro_people.id IS NULL",
            )
            .bind(&self.issuer).bind(subject).bind(&id).bind(user_name).bind(display_name)
            .bind((!active).then(now))
            .execute(pool).await?.rows_affected()
        });
        if done == 0 {
            return Err(PersonError::Exists);
        }
        self.get(&id).await
    }

    /// Keeps `person` as it is now; its id and login stay.
    pub async fn change(&self, person: &Person) -> Result<(), PersonError> {
        let done = with_pool!(&self.database, pool => {
            // Who is not active is so since the first time it was said.
            sqlx::query(
                "UPDATE plektaro_people SET user_name = $3, display_name = $4,
                     deactivated = CASE WHEN $5 THEN NULL ELSE COALESCE(deactivated, $6) END
                 WHERE issuer = $1 AND id = $2",
            )
            .bind(&self.issuer).bind(&person.id).bind(&person.user_name).bind(&person.display_name)
            .bind(person.active).bind(now())
            .execute(pool).await?.rows_affected()
        });
        if done == 0 { Err(PersonError::NotFound) } else { Ok(()) }
    }

    /// Forgets what the directory says of someone it deleted. Their login stays closed: what they made here is not the
    /// directory's, and their tokens would work again else.
    pub async fn remove(&self, id: &str) -> Result<(), PersonError> {
        let done = with_pool!(&self.database, pool => {
            sqlx::query(
                "UPDATE plektaro_people SET id = NULL, user_name = '', display_name = NULL,
                     deactivated = COALESCE(deactivated, $3)
                 WHERE issuer = $1 AND id = $2",
            )
            .bind(&self.issuer).bind(id).bind(now())
            .execute(pool).await?.rows_affected()
        });
        if done == 0 { Err(PersonError::NotFound) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountError, Accounts, Jobs, Login, accounts::Account};

    const ISSUER: &str = "https://id.example.org";
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBoTW9Y3o4m+gq4CnwYyvT4Bc6Jp4gL0d3Gq1R0+9Cki";

    async fn exercise(accounts: &Accounts, folder: &std::path::Path) {
        let people = People::new(accounts.database().clone(), ISSUER);
        let login = |subject: &str| Login { issuer: ISSUER.into(), subject: subject.into() };
        let blocked = |account: Result<Account, AccountError>| account.unwrap().blocked.is_some();
        accounts.create("ada", None, Some(login("s-1"))).await.unwrap();
        let token = accounts.add_token("ada", "git").await.unwrap().1;
        accounts.add_key("ada", "laptop", KEY).await.unwrap();
        let (kind, key) = KEY.split_once(' ').unwrap();
        let git = crate::Workspace::open(folder.join("repos")).unwrap().git().unwrap();
        let jobs = Jobs::open(git, accounts.database().clone(), folder).unwrap();
        let runner = jobs.add_runner_token("ada", "hers", false).await.unwrap().1;
        // One of the same name at another provider, or of the operator's, is someone else.
        accounts
            .create("other", None, Some(Login { issuer: "https://other".into(), subject: "s-1".into() }))
            .await
            .unwrap();
        accounts.create("lin", None, None).await.unwrap();

        let mut ada = people.add("s-1", "ada@example.org", Some("Ada"), true).await.unwrap();
        assert!(ada.active && matches!(people.add("s-1", "x", None, true).await, Err(PersonError::Exists)));
        assert!(accounts.by_token(&token).await.unwrap().is_some());

        ada.active = false;
        people.change(&ada).await.unwrap();
        assert!(matches!(accounts.by_token(&token).await, Err(AccountError::Blocked(_))));
        assert!(matches!(accounts.by_login(ISSUER, "s-1").await, Err(AccountError::Blocked(_))));
        assert_eq!(accounts.by_key(kind, key).await.unwrap(), None);
        assert_eq!(jobs.runner_token(&runner).await.unwrap(), None);
        assert!(!blocked(accounts.get("other").await) && !blocked(accounts.get("lin").await));
        let since = accounts.get("ada").await.unwrap().blocked;
        people.change(&ada).await.unwrap();
        assert_eq!(accounts.get("ada").await.unwrap().blocked, since);
        // The operator cannot let in whom the directory keeps out …
        accounts.set_blocked("ada", false).await.unwrap();
        assert!(blocked(accounts.get("ada").await));
        // … nor the directory whom the operator keeps out.
        accounts.set_blocked("ada", true).await.unwrap();
        ada.active = true;
        people.change(&ada).await.unwrap();
        assert!(blocked(accounts.get("ada").await));
        accounts.set_blocked("ada", false).await.unwrap();
        assert!(accounts.by_token(&token).await.unwrap().is_some());
        assert!(accounts.by_key(kind, key).await.unwrap().is_some());
        assert!(jobs.runner_token(&runner).await.unwrap().is_some());

        // Someone who is not active makes no account; later they do.
        let mut kim = people.add("s-2", "kim@example.org", None, false).await.unwrap();
        assert!(matches!(accounts.create("kim", None, Some(login("s-2"))).await, Err(AccountError::Inactive)));
        kim.active = true;
        people.change(&kim).await.unwrap();
        accounts.create("kim", None, Some(login("s-2"))).await.unwrap();

        // They are found and paged.
        let everyone = people.list(&Wanted::Everyone, 0, 1).await.unwrap();
        assert_eq!((everyone.0, everyone.1), (2, vec![ada.clone()]));
        assert_eq!(people.list(&Wanted::Everyone, 1, 100).await.unwrap().1, std::slice::from_ref(&kim));
        assert_eq!(people.list(&Wanted::Subject("s-2".into()), 0, 100).await.unwrap(), (1, vec![kim]));
        assert_eq!(
            people.list(&Wanted::UserName("ADA@example.org".into()), 0, 100).await.unwrap(),
            (1, vec![ada.clone()])
        );
        assert_eq!(people.list(&Wanted::Subject("s-3".into()), 0, 100).await.unwrap(), (0, vec![]));
        let elsewhere = People::new(accounts.database().clone(), "https://other");
        assert!(matches!(elsewhere.get(&ada.id).await, Err(PersonError::NotFound)));

        // Deleted there, they are closed here, and come back as someone new to the directory.
        people.remove(&ada.id).await.unwrap();
        assert!(blocked(accounts.get("ada").await));
        assert!(matches!(people.get(&ada.id).await, Err(PersonError::NotFound)));
        assert!(matches!(people.change(&ada).await, Err(PersonError::NotFound)));
        assert!(matches!(people.remove(&ada.id).await, Err(PersonError::NotFound)));
        assert_eq!(people.list(&Wanted::Everyone, 0, 100).await.unwrap().0, 1);
        let again = people.add("s-1", "ada@example.org", None, true).await.unwrap();
        assert!(again.id != ada.id && accounts.by_token(&token).await.unwrap().is_some());
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("plektaro-people-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join(".plektaro")).unwrap();
        path
    }

    #[tokio::test]
    async fn people_in_sqlite() {
        let root = folder("sqlite");
        exercise(&Accounts::connect(&root, None).await.unwrap(), &root).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// As `accounts_in_postgres`.
    #[tokio::test]
    async fn people_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let root = folder("postgres");
        let _one = crate::database::POSTGRES_TESTS.lock().await;
        let accounts = Accounts::connect(&root, Some(&url)).await.unwrap();
        let Database::Postgres(pool) = accounts.database() else { panic!("not PostgreSQL") };
        for table in ["plektaro_accounts", "plektaro_people"] {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}"))).execute(pool).await.unwrap();
        }
        exercise(&accounts, &root).await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
