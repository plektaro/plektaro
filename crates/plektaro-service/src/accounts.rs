// SPDX-License-Identifier: AGPL-3.0-or-later
//! The accounts of a server: who someone is on it (a handle, like the owner of a repository), how they log in – with
//! an OpenID provider (kernoid or any other), with access tokens for git and the API, with SSH keys – and what they
//! may do.
//!
//! They are kept in the server's database ([`Database`]): SQLite in its folder, or PostgreSQL. Secrets are kept only as
//! their SHA-256. A server that kept them in `.plektaro/accounts.json` before has them imported once, into a database
//! without accounts; the file is then renamed `accounts.json.imported`.

use std::{io, path::Path};

use kernoid_codec::base64::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use plektaro_core::{NameError, name};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::database::{Database, DatabaseError, with_pool};

/// What every access token begins with, so that it is recognised – by plektaro, and by tools that look for secrets.
pub const TOKEN_PREFIX: &str = "plk_";

/// The kinds of SSH keys an account may add: OpenSSH's, without DSA.
const KEY_TYPES: [&str; 7] = [
    "ssh-ed25519",
    "sk-ssh-ed25519@openssh.com",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ecdsa-sha2-nistp256@openssh.com",
    "ssh-rsa",
];

/// What stands at the top of a server's addresses beside the owners: no account and no organisation can have it.
const RESERVED: [&str; 6] = ["api", "assets", "auth", "favicon.svg", "licenses.txt", "scim"];

/// The handle of a new account or organisation.
pub(crate) fn new_handle(text: &str) -> Result<String, AccountError> {
    let handle = name(text)?;
    if RESERVED.contains(&handle.as_str()) { Err(AccountError::Reserved(handle)) } else { Ok(handle) }
}

/// Why an account could not be read, made or changed.
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    /// Not a valid handle.
    #[error("not a valid handle: {0}")]
    Handle(#[from] NameError),
    /// The web app and the API answer at this address themselves.
    #[error("the handle {0} is an address of the server itself")]
    Reserved(String),
    /// The handle is someone else's.
    #[error("the handle {0} is taken")]
    Taken(String),
    /// There is no such account.
    #[error("no account {0}")]
    NoAccount(String),
    /// The operator blocked the account, or the provider's directory says that they are no longer active.
    #[error("the account {0} is blocked")]
    Blocked(String),
    /// The provider's directory says that whoever logs in is not active.
    #[error("your login is not active")]
    Inactive,
    /// This login has an account already.
    #[error("this login has the account {0} already")]
    HasAccount(String),
    /// Not an SSH public key that plektaro takes.
    #[error("not an SSH public key: {0}")]
    Key(&'static str),
    /// The key belongs to an account already.
    #[error("this key is added already")]
    KeyTaken,
    /// No key or token with this id.
    #[error("no {0} {1}")]
    NotFound(&'static str, u64),
    /// A title that is empty or too long.
    #[error("a title needs 1 to 100 characters")]
    Title,
    /// The database.
    #[error("the accounts: {0}")]
    Database(#[from] sqlx::Error),
    /// The database could not be opened.
    #[error(transparent)]
    Open(#[from] DatabaseError),
    /// Not an organisation of this server.
    #[error("no organisation {0}")]
    NoOrg(String),
    /// A handle of an organisation where a person's is needed.
    #[error("{0} is an organisation, not a person")]
    NotPerson(String),
    /// Not a member of the organisation.
    #[error("{0} is not a member of {1}")]
    NotMember(String, String),
    /// An organisation keeps at least one owner.
    #[error("{0} would have no owner")]
    LastOwner(String),
    /// No such team.
    #[error("no team {0}")]
    NoTeam(String),
    /// No such repository – or one the caller may not see.
    #[error("no repository {0}/{1}")]
    NoRepo(String, String),
    /// The repository is there already.
    #[error("the repository {0}/{1} exists already")]
    RepoExists(String, String),
    /// Not a collaborator of the repository.
    #[error("{0} is not a collaborator")]
    NotCollaborator(String),
    /// Not allowed.
    #[error("{0}")]
    Forbidden(String),
    /// The file of accounts from before the database.
    #[error("the accounts' file: {0}")]
    Import(String),
}

/// Someone on this server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// Who they are here – the owner of their repositories.
    pub handle: String,
    /// Their name, to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Their login at the OpenID provider, if they log in there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<Login>,
    #[serde(default)]
    pub keys: Vec<SshKey>,
    #[serde(default)]
    pub tokens: Vec<Token>,
    /// Since when it is kept out – by the operator, or by the provider's directory ([`crate::People`]) –, in milliseconds
    /// since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<u64>,
}

impl Account {
    /// The account, unless it is blocked.
    fn let_in(self) -> Result<Self, AccountError> {
        if self.blocked.is_some() { Err(AccountError::Blocked(self.handle)) } else { Ok(self) }
    }
}

/// A login at an OpenID provider: the provider and its subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub issuer: String,
    pub subject: String,
}

/// An SSH public key of an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshKey {
    pub id: u64,
    pub title: String,
    /// The key as OpenSSH writes it, without its comment: `<type> <base64>`.
    pub key: String,
    /// As OpenSSH shows it: `SHA256:` and the unpadded base64 of the key's SHA-256.
    pub fingerprint: String,
    /// When it was added, in milliseconds since 1970.
    pub created: u64,
}

/// An access token of an account; only its hash is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    pub id: u64,
    pub title: String,
    /// The SHA-256 of the token, in hexadecimal.
    pub hash: String,
    pub created: u64,
}

/// What `.plektaro/accounts.json` held, before the database.
#[derive(Debug, Default, Deserialize)]
struct Book {
    #[serde(default)]
    accounts: Vec<Account>,
}

/// The accounts of a server.
#[derive(Debug, Clone)]
pub struct Accounts {
    database: Database,
}

const KEYS: &str = "SELECT id, title, key, fingerprint, created FROM plektaro_ssh_keys WHERE handle = $1 ORDER BY id";
const TOKENS: &str = "SELECT id, title, hash, created FROM plektaro_tokens WHERE handle = $1 ORDER BY id";

fn account_of<R: Row>(row: &R) -> Result<Account, sqlx::Error>
where
    for<'r> &'r str: sqlx::ColumnIndex<R>,
    for<'r> String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> Option<String>: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> Option<i64>: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    let issuer: Option<String> = row.try_get("issuer")?;
    let subject: Option<String> = row.try_get("subject")?;
    Ok(Account {
        handle: row.try_get("handle")?,
        name: row.try_get("name")?,
        login: issuer.zip(subject).map(|(issuer, subject)| Login { issuer, subject }),
        keys: Vec::new(),
        tokens: Vec::new(),
        blocked: row.try_get::<Option<i64>, _>("blocked")?.map(|at| at as u64),
    })
}

fn key_of<R: Row>(row: &R) -> Result<SshKey, sqlx::Error>
where
    for<'r> &'r str: sqlx::ColumnIndex<R>,
    for<'r> String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> i64: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    Ok(SshKey {
        id: row.try_get::<i64, _>("id")? as u64,
        title: row.try_get("title")?,
        key: row.try_get("key")?,
        fingerprint: row.try_get("fingerprint")?,
        created: row.try_get::<i64, _>("created")? as u64,
    })
}

fn token_of<R: Row>(row: &R) -> Result<Token, sqlx::Error>
where
    for<'r> &'r str: sqlx::ColumnIndex<R>,
    for<'r> String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> i64: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    Ok(Token {
        id: row.try_get::<i64, _>("id")? as u64,
        title: row.try_get("title")?,
        hash: row.try_get("hash")?,
        created: row.try_get::<i64, _>("created")? as u64,
    })
}

impl Accounts {
    /// The accounts in `database`; imports `.plektaro/accounts.json` from the server's folder `data` into a database
    /// without accounts.
    pub async fn open(database: Database, data: &Path) -> Result<Self, AccountError> {
        let accounts = Accounts { database };
        accounts.import(data).await?;
        Ok(accounts)
    }

    /// The accounts of the server with the folder `data`, in the database `url` names (see
    /// [`crate::database_url`]) or in SQLite in the folder.
    pub async fn connect(data: &Path, url: Option<&str>) -> Result<Self, AccountError> {
        Accounts::open(Database::open(data, url).await?, data).await
    }

    /// The database they are kept in.
    pub fn database(&self) -> &Database {
        &self.database
    }

    async fn import(&self, data: &Path) -> Result<(), AccountError> {
        let file = data.join(".plektaro").join("accounts.json");
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(AccountError::Import(format!("{}: {error}", file.display()))),
        };
        let book: Book = serde_json::from_slice(&bytes).map_err(|e| AccountError::Import(e.to_string()))?;
        with_pool!(&self.database, pool => {
            let mut tx = pool.begin().await?;
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM plektaro_accounts").fetch_one(&mut *tx).await?;
            if count > 0 {
                return Err(AccountError::Import(format!(
                    "{} is still there, but the database has accounts already – move it away",
                    file.display()
                )));
            }
            for account in &book.accounts {
                let (issuer, subject) = account.login.clone().map(|l| (l.issuer, l.subject)).unzip();
                sqlx::query("INSERT INTO plektaro_accounts (handle, name, issuer, subject, created) VALUES ($1, $2, $3, $4, $5)")
                    .bind(&account.handle).bind(&account.name).bind(issuer).bind(subject).bind(now())
                    .execute(&mut *tx).await?;
                for key in &account.keys {
                    sqlx::query("INSERT INTO plektaro_ssh_keys (handle, title, key, fingerprint, created) VALUES ($1, $2, $3, $4, $5)")
                        .bind(&account.handle).bind(&key.title).bind(&key.key).bind(&key.fingerprint).bind(key.created as i64)
                        .execute(&mut *tx).await?;
                }
                for token in &account.tokens {
                    sqlx::query("INSERT INTO plektaro_tokens (handle, title, hash, created) VALUES ($1, $2, $3, $4)")
                        .bind(&account.handle).bind(&token.title).bind(&token.hash).bind(token.created as i64)
                        .execute(&mut *tx).await?;
                }
            }
            tx.commit().await?;
        });
        let moved = file.with_extension("json.imported");
        std::fs::rename(&file, &moved).map_err(|e| AccountError::Import(format!("{}: {e}", file.display())))?;
        eprintln!(
            "plektaro: imported {} accounts into the database; the file is now {}",
            book.accounts.len(),
            moved.display()
        );
        Ok(())
    }

    /// The account in `row`, with its keys and tokens.
    async fn complete(&self, mut account: Account) -> Result<Account, AccountError> {
        with_pool!(&self.database, pool => {
            for row in sqlx::query(KEYS).bind(&account.handle).fetch_all(pool).await? {
                account.keys.push(key_of(&row)?);
            }
            for row in sqlx::query(TOKENS).bind(&account.handle).fetch_all(pool).await? {
                account.tokens.push(token_of(&row)?);
            }
        });
        Ok(account)
    }

    /// The account with this handle, if there is one.
    async fn find(&self, handle: &str) -> Result<Option<Account>, AccountError> {
        let found = with_pool!(&self.database, pool => {
            let row = sqlx::query("SELECT handle, name, issuer, subject, (SELECT since FROM plektaro_blocked b WHERE b.handle = plektaro_accounts.handle) AS blocked FROM plektaro_accounts WHERE handle = $1 AND kind = 'person'").bind(handle).fetch_optional(pool).await?;
            row.as_ref().map(account_of).transpose()?
        });
        match found {
            Some(account) => Ok(Some(self.complete(account).await?)),
            None => Ok(None),
        }
    }

    /// Every account, ordered by handle.
    pub async fn list(&self) -> Result<Vec<Account>, AccountError> {
        let accounts = with_pool!(&self.database, pool => {
            let rows = sqlx::query("SELECT handle, name, issuer, subject, (SELECT since FROM plektaro_blocked b WHERE b.handle = plektaro_accounts.handle) AS blocked FROM plektaro_accounts WHERE kind = 'person' ORDER BY handle").fetch_all(pool).await?;
            rows.iter().map(account_of).collect::<Result<Vec<_>, _>>()?
        });
        let mut complete = Vec::with_capacity(accounts.len());
        for account in accounts {
            complete.push(self.complete(account).await?);
        }
        Ok(complete)
    }

    /// The account with this handle.
    pub async fn get(&self, handle: &str) -> Result<Account, AccountError> {
        self.find(handle).await?.ok_or_else(|| AccountError::NoAccount(handle.into()))
    }

    /// Whether `handle` may own repositories: an account or an organisation; an error if there is neither.
    pub async fn holds(&self, handle: &str) -> Result<(), AccountError> {
        let found: Option<String> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT handle FROM plektaro_accounts WHERE handle = $1")
                .bind(handle).fetch_optional(pool).await?
        });
        found.map(|_| ()).ok_or_else(|| AccountError::NoAccount(handle.into()))
    }

    /// Keeps someone out, or lets them in again: a blocked account logs in with nothing – no session, token or SSH key –
    /// and its runners get no jobs. What belongs to it stays as it is. Whom the provider's directory keeps out stays out.
    pub async fn set_blocked(&self, handle: &str, blocked: bool) -> Result<(), AccountError> {
        self.get(handle).await?;
        with_pool!(&self.database, pool => {
            // One that is blocked stays blocked since then.
            sqlx::query("UPDATE plektaro_accounts SET blocked = CASE WHEN $2 THEN COALESCE(blocked, $3) END WHERE handle = $1")
                .bind(handle).bind(blocked).bind(now()).execute(pool).await?;
        });
        Ok(())
    }

    /// The account of a login at an OpenID provider, if it has one; an error if it is blocked.
    pub async fn by_login(&self, issuer: &str, subject: &str) -> Result<Option<Account>, AccountError> {
        let handle: Option<String> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT handle FROM plektaro_accounts WHERE issuer = $1 AND subject = $2")
                .bind(issuer).bind(subject).fetch_optional(pool).await?
        });
        match handle {
            Some(handle) => self.find(&handle).await?.map(Account::let_in).transpose(),
            None => Ok(None),
        }
    }

    /// Makes an account – for a login at an OpenID provider, or (`login` none) one that logs in with tokens and keys
    /// alone, made by the server's operator.
    pub async fn create(
        &self,
        handle: &str,
        name: Option<&str>,
        login: Option<Login>,
    ) -> Result<Account, AccountError> {
        let handle = new_handle(handle)?;
        let (issuer, subject) = login.clone().map(|l| (l.issuer, l.subject)).unzip();
        // One that is closed at this very moment is blocked with it: that is asked at every use.
        let closed: Option<i64> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT deactivated FROM plektaro_people WHERE issuer = $1 AND subject = $2")
                .bind(&issuer).bind(&subject).fetch_optional(pool).await?.flatten()
        });
        if closed.is_some() {
            return Err(AccountError::Inactive);
        }
        let inserted = with_pool!(&self.database, pool => {
            sqlx::query("INSERT INTO plektaro_accounts (handle, name, issuer, subject, created) VALUES ($1, $2, $3, $4, $5)")
                .bind(&handle).bind(name).bind(&issuer).bind(&subject).bind(now())
                .execute(pool).await.map(|_| ())
        });
        match inserted {
            Ok(_) => Ok(Account {
                handle,
                name: name.map(str::to_owned),
                login,
                keys: Vec::new(),
                tokens: Vec::new(),
                blocked: None,
            }),
            // The database keeps handles and logins unique; which of the two was taken:
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
                if let Some(login) = &login
                    && let Some(has) = self.by_login(&login.issuer, &login.subject).await?
                {
                    return Err(AccountError::HasAccount(has.handle));
                }
                Err(AccountError::Taken(handle))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Adds an SSH public key (a line of `id_ed25519.pub`, say) to an account.
    pub async fn add_key(&self, handle: &str, title: &str, line: &str) -> Result<SshKey, AccountError> {
        let title = checked_title(title)?;
        let (key, fingerprint) = parse_key(line)?;
        self.get(handle).await?;
        let created = now();
        let inserted = with_pool!(&self.database, pool => {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO plektaro_ssh_keys (handle, title, key, fingerprint, created) VALUES ($1, $2, $3, $4, $5)
                 RETURNING id",
            )
            .bind(handle).bind(&title).bind(&key).bind(&fingerprint).bind(created)
            .fetch_one(pool).await
        });
        match inserted {
            Ok(id) => Ok(SshKey { id: id as u64, title, key, fingerprint, created: created as u64 }),
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => Err(AccountError::KeyTaken),
            // The account went away meanwhile.
            Err(sqlx::Error::Database(error)) if error.is_foreign_key_violation() => {
                Err(AccountError::NoAccount(handle.into()))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Removes a key of an account.
    pub async fn remove_key(&self, handle: &str, id: u64) -> Result<SshKey, AccountError> {
        self.get(handle).await?;
        let row = with_pool!(&self.database, pool => {
            let row = sqlx::query(
                "DELETE FROM plektaro_ssh_keys WHERE handle = $1 AND id = $2 RETURNING id, title, key, fingerprint, created",
            )
            .bind(handle).bind(id as i64).fetch_optional(pool).await?;
            row.as_ref().map(key_of).transpose()?
        });
        row.ok_or(AccountError::NotFound("key", id))
    }

    /// The account an SSH key belongs to: `kind` and `base64` as `sshd` gives them to `AuthorizedKeysCommand`
    /// (`%t %k`); none if it is blocked.
    pub async fn by_key(&self, kind: &str, base64: &str) -> Result<Option<(Account, SshKey)>, AccountError> {
        let Ok((_, fingerprint)) = parse_key(&format!("{kind} {base64}")) else { return Ok(None) };
        let handle: Option<String> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT handle FROM plektaro_ssh_keys WHERE fingerprint = $1")
                .bind(&fingerprint).fetch_optional(pool).await?
        });
        let Some(account) = (match handle {
            Some(handle) => self.find(&handle).await?,
            None => None,
        })
        .filter(|account| account.blocked.is_none()) else {
            return Ok(None);
        };
        let key = account.keys.iter().find(|k| k.fingerprint == fingerprint).cloned();
        Ok(key.map(|key| (account, key)))
    }

    /// Makes an access token for an account; the token is given once, as the second value, and never kept.
    pub async fn add_token(&self, handle: &str, title: &str) -> Result<(Token, String), AccountError> {
        let title = checked_title(title)?;
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|error| AccountError::Import(error.to_string()))?;
        let secret = format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
        let hash = hash(&secret);
        self.get(handle).await?;
        let created = now();
        let id = with_pool!(&self.database, pool => {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO plektaro_tokens (handle, title, hash, created) VALUES ($1, $2, $3, $4) RETURNING id",
            )
            .bind(handle).bind(&title).bind(&hash).bind(created)
            .fetch_one(pool).await?
        });
        Ok((Token { id: id as u64, title, hash, created: created as u64 }, secret))
    }

    /// Removes a token of an account.
    pub async fn remove_token(&self, handle: &str, id: u64) -> Result<Token, AccountError> {
        self.get(handle).await?;
        let row = with_pool!(&self.database, pool => {
            let row = sqlx::query("DELETE FROM plektaro_tokens WHERE handle = $1 AND id = $2 RETURNING id, title, hash, created")
                .bind(handle).bind(id as i64).fetch_optional(pool).await?;
            row.as_ref().map(token_of).transpose()?
        });
        row.ok_or(AccountError::NotFound("token", id))
    }

    /// The account a token belongs to, if it is one; an error if it is blocked.
    pub async fn by_token(&self, secret: &str) -> Result<Option<Account>, AccountError> {
        if !secret.starts_with(TOKEN_PREFIX) {
            return Ok(None);
        }
        // Looked up by its hash: the hash tells nothing about the token, so neither does the time the lookup takes.
        let handle: Option<String> = with_pool!(&self.database, pool => {
            sqlx::query_scalar("SELECT handle FROM plektaro_tokens WHERE hash = $1").bind(hash(secret)).fetch_optional(pool).await?
        });
        match handle {
            Some(handle) => self.find(&handle).await?.map(Account::let_in).transpose(),
            None => Ok(None),
        }
    }
}

fn checked_title(title: &str) -> Result<String, AccountError> {
    let title = title.trim();
    match (1..=100).contains(&title.chars().count()) && !title.chars().any(char::is_control) {
        true => Ok(title.to_owned()),
        false => Err(AccountError::Title),
    }
}

/// A key in OpenSSH's format (`<type> <base64> [comment]`) without its comment, and its fingerprint.
pub fn parse_key(line: &str) -> Result<(String, String), AccountError> {
    let mut parts = line.split_ascii_whitespace();
    let (Some(kind), Some(encoded)) = (parts.next(), parts.next()) else {
        return Err(AccountError::Key("expected '<type> <base64> [comment]'"));
    };
    if !KEY_TYPES.contains(&kind) {
        return Err(AccountError::Key("not a kind of key plektaro takes"));
    }
    let blob = STANDARD.decode(encoded).map_err(|_| AccountError::Key("not base64"))?;
    // The key begins with its type again: a 32-bit length and the name.
    let named = blob.len() >= 4 && {
        let length = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]) as usize;
        blob.get(4..4 + length) == Some(kind.as_bytes())
    };
    if !named || blob.len() > 16 << 10 {
        return Err(AccountError::Key("the key does not match its type"));
    }
    let fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(&blob)));
    Ok((format!("{kind} {}", STANDARD.encode(&blob)), fingerprint))
}

fn hash(secret: &str) -> String {
    Sha256::digest(secret.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ada's key from ssh-keygen -t ed25519.
    const ADA_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBoTW9Y3o4m+gq4CnwYyvT4Bc6Jp4gL0d3Gq1R0+9Cki ada@laptop";

    fn folder(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("plektaro-accounts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn keys_are_parsed_as_openssh_does() {
        let (key, fingerprint) = parse_key(ADA_KEY).unwrap();
        assert_eq!(key, "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBoTW9Y3o4m+gq4CnwYyvT4Bc6Jp4gL0d3Gq1R0+9Cki");
        assert!(fingerprint.starts_with("SHA256:") && fingerprint.len() == 7 + 43, "{fingerprint}");
        assert!(parse_key("ssh-dss AAAAB3NzaC1kc3M=").is_err());
        assert!(parse_key("ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIBoTW9Y3o4m+gq4CnwYyvT4Bc6Jp4gL0d3Gq1R0+9Cki").is_err());
        assert!(parse_key("ssh-ed25519 not-base64!").is_err());
        assert!(parse_key("ssh-ed25519").is_err());
    }

    /// What every database must do with accounts.
    async fn exercise(accounts: &Accounts) {
        let login = Login { issuer: "https://id.example.org".into(), subject: "s-1".into() };
        let ada = accounts.create("ada", Some("Ada"), Some(login.clone())).await.unwrap();
        assert!(matches!(accounts.create("ada", None, None).await, Err(AccountError::Taken(_))));
        assert!(matches!(accounts.create("lin", None, Some(login.clone())).await, Err(AccountError::HasAccount(_))));
        assert!(matches!(accounts.create("Lin", None, None).await, Err(AccountError::Handle(_))));
        assert!(matches!(accounts.create("assets", None, None).await, Err(AccountError::Reserved(_))));
        accounts.create("lin", None, None).await.unwrap();
        assert_eq!(accounts.by_login(&login.issuer, &login.subject).await.unwrap(), Some(ada));
        assert!(matches!(accounts.get("kim").await, Err(AccountError::NoAccount(_))));

        let key = accounts.add_key("ada", "laptop", ADA_KEY).await.unwrap();
        assert!(matches!(accounts.add_key("lin", "same", ADA_KEY).await, Err(AccountError::KeyTaken)));
        assert!(matches!(accounts.add_key("kim", "laptop", ADA_KEY).await, Err(AccountError::NoAccount(_))));
        let (kind, base64) = key.key.split_once(' ').unwrap();
        assert_eq!(accounts.by_key(kind, base64).await.unwrap().unwrap().0.handle, "ada");
        assert_eq!(accounts.by_key("ssh-ed25519", "AAAA").await.unwrap(), None);

        let (token, secret) = accounts.add_token("ada", "git").await.unwrap();
        assert!(secret.starts_with(TOKEN_PREFIX));
        let found = accounts.by_token(&secret).await.unwrap().unwrap();
        assert_eq!((found.handle.as_str(), found.keys.len(), found.tokens.len()), ("ada", 1, 1));
        assert_eq!(accounts.by_token("plk_nothing").await.unwrap(), None);
        // Blocked, nothing lets her in, and all of it is there again afterwards.
        accounts.set_blocked("ada", true).await.unwrap();
        let since = accounts.get("ada").await.unwrap().blocked;
        accounts.set_blocked("ada", true).await.unwrap();
        assert!(since.is_some() && accounts.get("ada").await.unwrap().blocked == since);
        assert!(matches!(accounts.by_token(&secret).await, Err(AccountError::Blocked(_))));
        assert!(matches!(accounts.by_login(&login.issuer, &login.subject).await, Err(AccountError::Blocked(_))));
        assert_eq!(accounts.by_key(kind, base64).await.unwrap(), None);
        assert_eq!(accounts.get("lin").await.unwrap().blocked, None);
        assert!(matches!(accounts.set_blocked("kim", true).await, Err(AccountError::NoAccount(_))));
        accounts.set_blocked("ada", false).await.unwrap();
        assert_eq!(accounts.by_token(&secret).await.unwrap().unwrap().handle, "ada");
        assert!(accounts.by_key(kind, base64).await.unwrap().is_some());
        accounts.remove_token("ada", token.id).await.unwrap();
        assert_eq!(accounts.by_token(&secret).await.unwrap(), None);
        assert!(matches!(accounts.remove_key("lin", key.id).await, Err(AccountError::NotFound(..))));
        accounts.remove_key("ada", key.id).await.unwrap();
        assert_eq!(accounts.by_key(kind, base64).await.unwrap(), None);
        assert!(matches!(accounts.remove_key("ada", key.id).await, Err(AccountError::NotFound(..))));
        let handles: Vec<String> = accounts.list().await.unwrap().into_iter().map(|a| a.handle).collect();
        assert_eq!(handles, ["ada", "lin"]);
    }

    #[tokio::test]
    async fn accounts_in_sqlite() {
        let root = folder("sqlite");
        let accounts = Accounts::connect(&root, None).await.unwrap();
        exercise(&accounts).await;
        let file = crate::database::database_file(&root);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Opened again, by another program or after a restart.
        drop(accounts);
        let accounts = Accounts::connect(&root, None).await.unwrap();
        assert_eq!(accounts.list().await.unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Against a PostgreSQL database, if `PLEKTARO_TEST_DATABASE_URL` names one (CI does); otherwise skipped. It
    /// empties the accounts' tables first.
    #[tokio::test]
    async fn accounts_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let root = folder("postgres");
        let _one = crate::database::POSTGRES_TESTS.lock().await;
        let accounts = Accounts::connect(&root, Some(&url)).await.unwrap();
        let Database::Postgres(pool) = accounts.database() else { panic!("not PostgreSQL") };
        sqlx::query("DELETE FROM plektaro_accounts").execute(pool).await.unwrap();
        exercise(&accounts).await;
        // Its tables are made once.
        Accounts::connect(&root, Some(&url)).await.unwrap();
        assert!(!crate::database::database_file(&root).exists());
    }

    #[tokio::test]
    async fn the_file_of_accounts_is_imported_once() {
        let root = folder("import");
        std::fs::create_dir_all(root.join(".plektaro")).unwrap();
        let (_, fingerprint) = parse_key(ADA_KEY).unwrap();
        let book = serde_json::json!({"accounts": [
            {"handle": "ada", "name": "Ada", "login": {"issuer": "https://id.example.org", "subject": "s-1"},
             "keys": [{"id": 1, "title": "laptop", "key": ADA_KEY.rsplit_once(' ').unwrap().0,
                       "fingerprint": fingerprint, "created": 5}],
             "tokens": [{"id": 2, "title": "git", "hash": hash("plk_old"), "created": 6}]},
            {"handle": "lin"}
        ], "last_id": 2});
        std::fs::write(root.join(".plektaro/accounts.json"), book.to_string()).unwrap();
        let accounts = Accounts::connect(&root, None).await.unwrap();
        assert_eq!(accounts.by_token("plk_old").await.unwrap().unwrap().handle, "ada");
        assert_eq!(accounts.get("ada").await.unwrap().keys[0].fingerprint, fingerprint);
        assert_eq!(accounts.list().await.unwrap().len(), 2);
        assert!(!root.join(".plektaro/accounts.json").exists());
        assert!(root.join(".plektaro/accounts.json.imported").exists());
        // A file that turns up again is not imported over accounts there are.
        std::fs::copy(root.join(".plektaro/accounts.json.imported"), root.join(".plektaro/accounts.json")).unwrap();
        assert!(matches!(Accounts::connect(&root, None).await, Err(AccountError::Import(_))));
        let _ = std::fs::remove_dir_all(&root);
    }
}
