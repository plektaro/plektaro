// SPDX-License-Identifier: AGPL-3.0-or-later
//! The accounts of a server: who someone is on it (a handle, like the owner of a repository), how they log in – with
//! an OpenID provider (kernoid or any other), with access tokens for git and the API, with SSH keys – and what they
//! may do.
//!
//! They are kept in one file in the server's folder, `.plektaro/accounts.json` – no name of an owner begins with a
//! dot, so it never meets a repository. Every change reads the file and writes it anew under a lock, so that the
//! server and `plektaro account` may change it at the same time. Secrets are kept only as their SHA-256.
//! OPEN: a database once a server has many accounts.

use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use plektaro_core::{NameError, Repo, name};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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

/// Why an account could not be read, made or changed.
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    /// Not a valid handle.
    #[error("not a valid handle: {0}")]
    Handle(#[from] NameError),
    /// The handle is someone else's.
    #[error("the handle {0} is taken")]
    Taken(String),
    /// There is no such account.
    #[error("no account {0}")]
    NoAccount(String),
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
    /// The file.
    #[error("the accounts' file: {0}")]
    Io(#[from] io::Error),
    /// The file is not what plektaro wrote.
    #[error("the accounts' file is broken: {0}")]
    Broken(#[from] serde_json::Error),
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

/// What is in the file.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    accounts: Vec<Account>,
    /// The last id of a key or a token.
    #[serde(default)]
    last_id: u64,
}

/// The accounts of the server whose folder is `root`.
#[derive(Debug, Clone)]
pub struct Accounts {
    file: PathBuf,
}

impl Accounts {
    /// The accounts kept in `root` (the server's folder of repositories).
    pub fn open(root: &Path) -> Self {
        Accounts { file: root.join(".plektaro").join("accounts.json") }
    }

    fn read_book(&self) -> Result<Book, AccountError> {
        match std::fs::read(&self.file) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Book::default()),
            Err(error) => Err(error.into()),
        }
    }

    /// Reads the book, changes it and writes it anew, under a lock that other processes respect too.
    fn change<T>(&self, change: impl FnOnce(&mut Book) -> Result<T, AccountError>) -> Result<T, AccountError> {
        let folder = self.file.parent().expect("a folder");
        std::fs::create_dir_all(folder)?;
        let lock = File::create(folder.join("accounts.lock"))?;
        lock.lock()?;
        let mut book = self.read_book()?;
        let result = change(&mut book)?;
        let next = folder.join("accounts.json.new");
        let mut file = private_file(&next)?;
        file.write_all(&serde_json::to_vec_pretty(&book)?)?;
        file.sync_all()?;
        std::fs::rename(&next, &self.file)?;
        Ok(result)
    }

    /// Every account, ordered by handle.
    pub fn list(&self) -> Result<Vec<Account>, AccountError> {
        let mut accounts = self.read_book()?.accounts;
        accounts.sort_by(|a, b| a.handle.cmp(&b.handle));
        Ok(accounts)
    }

    /// The account with this handle.
    pub fn get(&self, handle: &str) -> Result<Account, AccountError> {
        let book = self.read_book()?;
        book.accounts.into_iter().find(|a| a.handle == handle).ok_or_else(|| AccountError::NoAccount(handle.into()))
    }

    /// The account of a login at an OpenID provider, if it has one.
    pub fn by_login(&self, issuer: &str, subject: &str) -> Result<Option<Account>, AccountError> {
        let book = self.read_book()?;
        let found = |a: &&Account| a.login.as_ref().is_some_and(|l| l.issuer == issuer && l.subject == subject);
        Ok(book.accounts.iter().find(found).cloned())
    }

    /// Makes an account – for a login at an OpenID provider, or (`login` none) one that logs in with tokens and keys
    /// alone, made by the server's operator.
    pub fn create(&self, handle: &str, name: Option<&str>, login: Option<Login>) -> Result<Account, AccountError> {
        let handle = self::name(handle)?;
        self.change(|book| {
            if book.accounts.iter().any(|a| a.handle == handle) {
                return Err(AccountError::Taken(handle.clone()));
            }
            if let Some(login) = &login
                && let Some(has) = book.accounts.iter().find(|a| a.login.as_ref() == Some(login))
            {
                return Err(AccountError::HasAccount(has.handle.clone()));
            }
            let account = Account {
                handle: handle.clone(),
                name: name.map(str::to_owned),
                login,
                keys: Vec::new(),
                tokens: Vec::new(),
            };
            book.accounts.push(account.clone());
            Ok(account)
        })
    }

    /// Adds an SSH public key (a line of `id_ed25519.pub`, say) to an account.
    pub fn add_key(&self, handle: &str, title: &str, line: &str) -> Result<SshKey, AccountError> {
        let title = checked_title(title)?;
        let (key, fingerprint) = parse_key(line)?;
        self.change(|book| {
            if book.accounts.iter().flat_map(|a| &a.keys).any(|k| k.fingerprint == fingerprint) {
                return Err(AccountError::KeyTaken);
            }
            book.last_id += 1;
            let id = book.last_id;
            let account = find_mut(book, handle)?;
            let key = SshKey { id, title, key, fingerprint, created: now() };
            account.keys.push(key.clone());
            Ok(key)
        })
    }

    /// Removes a key of an account.
    pub fn remove_key(&self, handle: &str, id: u64) -> Result<SshKey, AccountError> {
        self.change(|book| {
            let keys = &mut find_mut(book, handle)?.keys;
            let at = keys.iter().position(|k| k.id == id).ok_or(AccountError::NotFound("key", id))?;
            Ok(keys.remove(at))
        })
    }

    /// The account an SSH key belongs to: `kind` and `base64` as `sshd` gives them to `AuthorizedKeysCommand`
    /// (`%t %k`).
    pub fn by_key(&self, kind: &str, base64: &str) -> Result<Option<(Account, SshKey)>, AccountError> {
        let Ok((_, fingerprint)) = parse_key(&format!("{kind} {base64}")) else { return Ok(None) };
        for account in self.read_book()?.accounts {
            if let Some(key) = account.keys.iter().find(|k| k.fingerprint == fingerprint).cloned() {
                return Ok(Some((account, key)));
            }
        }
        Ok(None)
    }

    /// Makes an access token for an account; the token is given once, as the second value, and never kept.
    pub fn add_token(&self, handle: &str, title: &str) -> Result<(Token, String), AccountError> {
        let title = checked_title(title)?;
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
        let secret = format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
        let hash = hash(&secret);
        self.change(|book| {
            book.last_id += 1;
            let id = book.last_id;
            let token = Token { id, title, hash, created: now() };
            find_mut(book, handle)?.tokens.push(token.clone());
            Ok((token, secret))
        })
    }

    /// Removes a token of an account.
    pub fn remove_token(&self, handle: &str, id: u64) -> Result<Token, AccountError> {
        self.change(|book| {
            let tokens = &mut find_mut(book, handle)?.tokens;
            let at = tokens.iter().position(|t| t.id == id).ok_or(AccountError::NotFound("token", id))?;
            Ok(tokens.remove(at))
        })
    }

    /// The account a token belongs to, if it is one.
    pub fn by_token(&self, secret: &str) -> Result<Option<Account>, AccountError> {
        if !secret.starts_with(TOKEN_PREFIX) {
            return Ok(None);
        }
        let hash = hash(secret);
        // The hashes are compared whole; a hash tells nothing about the token, so a comparison that stops early does
        // not either.
        Ok(self.read_book()?.accounts.into_iter().find(|a| a.tokens.iter().any(|t| t.hash == hash)))
    }
}

/// What someone wants to do with a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Clone and fetch.
    Read,
    /// Push.
    Write,
}

/// Whether `who` (an account's handle, or no one) may do `access` with `repo`. For now every repository is public
/// and only its owner writes. OPEN: private repositories, organisations, teams and collaborators.
pub fn may(who: Option<&str>, repo: &Repo, access: Access) -> bool {
    match access {
        Access::Read => true,
        Access::Write => who == Some(repo.owner.as_str()),
    }
}

fn find_mut<'a>(book: &'a mut Book, handle: &str) -> Result<&'a mut Account, AccountError> {
    book.accounts.iter_mut().find(|a| a.handle == handle).ok_or_else(|| AccountError::NoAccount(handle.into()))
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

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A new file only its owner may read.
fn private_file(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ada's key from ssh-keygen -t ed25519.
    const ADA_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBoTW9Y3o4m+gq4CnwYyvT4Bc6Jp4gL0d3Gq1R0+9Cki ada@laptop";

    fn folder(name: &str) -> PathBuf {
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

    #[test]
    fn accounts_keys_and_tokens() {
        let root = folder("book");
        let accounts = Accounts::open(&root);
        let login = Login { issuer: "https://id.example.org".into(), subject: "s-1".into() };
        let ada = accounts.create("ada", Some("Ada"), Some(login.clone())).unwrap();
        assert!(matches!(accounts.create("ada", None, None), Err(AccountError::Taken(_))));
        assert!(matches!(accounts.create("lin", None, Some(login.clone())), Err(AccountError::HasAccount(_))));
        assert!(matches!(accounts.create("Lin", None, None), Err(AccountError::Handle(_))));
        accounts.create("lin", None, None).unwrap();
        assert_eq!(accounts.by_login(&login.issuer, &login.subject).unwrap(), Some(ada));

        let key = accounts.add_key("ada", "laptop", ADA_KEY).unwrap();
        assert!(matches!(accounts.add_key("lin", "same", ADA_KEY), Err(AccountError::KeyTaken)));
        let (kind, base64) = key.key.split_once(' ').unwrap();
        assert_eq!(accounts.by_key(kind, base64).unwrap().unwrap().0.handle, "ada");
        assert_eq!(accounts.by_key("ssh-ed25519", "AAAA").unwrap(), None);

        let (token, secret) = accounts.add_token("ada", "git").unwrap();
        assert!(
            secret.starts_with(TOKEN_PREFIX) && !std::fs::read_to_string(&accounts.file).unwrap().contains(&secret)
        );
        assert_eq!(accounts.by_token(&secret).unwrap().unwrap().handle, "ada");
        assert_eq!(accounts.by_token("plk_nothing").unwrap(), None);
        accounts.remove_token("ada", token.id).unwrap();
        assert_eq!(accounts.by_token(&secret).unwrap(), None);
        accounts.remove_key("ada", key.id).unwrap();
        assert_eq!(accounts.by_key(kind, base64).unwrap(), None);
        assert!(matches!(accounts.remove_key("ada", key.id), Err(AccountError::NotFound(..))));
        assert_eq!(accounts.list().unwrap().iter().map(|a| a.handle.as_str()).collect::<Vec<_>>(), ["ada", "lin"]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&accounts.file).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn only_owners_write() {
        let repo = Repo::new("ada", "notes").unwrap();
        assert!(may(None, &repo, Access::Read));
        assert!(may(Some("ada"), &repo, Access::Write));
        assert!(!may(Some("lin"), &repo, Access::Write));
        assert!(!may(None, &repo, Access::Write));
    }
}
