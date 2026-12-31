// SPDX-License-Identifier: AGPL-3.0-or-later
//! Git over SSH, the way Gitea and Forgejo do it with OpenSSH: the system's `sshd` takes the connection and asks
//! `plektaro ssh keys` (`AuthorizedKeysCommand`) whose key it is; the answer lets the key run one command only,
//! `plektaro ssh serve --account <handle>`, which reads what the client asked for (`SSH_ORIGINAL_COMMAND`), checks it
//! and becomes `git upload-pack` or `git receive-pack`. sshd stays the one who speaks SSH – plektaro has no SSH code
//! of its own. OPEN: a built-in SSH server (russh needs ml-kem 0.3, kernoid's cryptography 0.2).

use std::path::Path;

use plektaro_core::Repo;
use plektaro_git::{Repositories, Service};

use crate::{AppError, Permission, Storage, StorageLimits, accounts::Accounts};

/// A client's request over SSH: a service and a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshRequest {
    pub service: Service,
    pub repo: Repo,
}

impl SshRequest {
    /// What git sends as the command: `git-upload-pack '/ada/notes.git'`, also `git upload-pack 'ada/notes'`.
    pub fn parse(command: &str) -> Result<Self, AppError> {
        let refused = || AppError::Work("only git upload-pack and git receive-pack on a repository".into());
        let (program, path) = command.trim().split_once(' ').ok_or_else(refused)?;
        let (program, path) = match program {
            "git" => path.trim_start().split_once(' ').ok_or_else(refused)?,
            _ => (program.strip_prefix("git-").ok_or_else(refused)?, path),
        };
        let service = Service::from_name(&format!("git-{program}")).ok_or_else(refused)?;
        let path = path.trim();
        let path = path.strip_prefix('\'').and_then(|p| p.strip_suffix('\'')).unwrap_or(path);
        let path = path.strip_prefix('/').unwrap_or(path);
        let path = path.strip_suffix('/').unwrap_or(path);
        let (owner, name) = path.split_once('/').ok_or_else(refused)?;
        let repo = Repo::new(owner, name.strip_suffix(".git").unwrap_or(name))?;
        Ok(SshRequest { service, repo })
    }
}

/// The command that serves an SSH client of `account`: `request` is `SSH_ORIGINAL_COMMAND`, `protocol` the client's
/// `GIT_PROTOCOL` (if sshd lets it through, `AcceptEnv GIT_PROTOCOL`). Run it with the connection as its input and
/// output.
pub async fn ssh_command(
    data: &Path,
    accounts: &Accounts,
    account: &str,
    request: &str,
    protocol: Option<&str>,
    database: Option<&str>,
) -> Result<std::process::Command, AppError> {
    let request = SshRequest::parse(request)?;
    let account = accounts.get(account).await.map_err(|e| AppError::Work(e.to_string()))?;
    if account.blocked.is_some() {
        return Err(crate::AccountError::Blocked(account.handle).into());
    }
    let needed = match request.service {
        Service::UploadPack => Permission::Read,
        Service::ReceivePack => Permission::Write,
    };
    accounts.require(Some(&account.handle), &request.repo, needed).await?;
    let mut repositories = Repositories::open(data)?.with_hook_env(crate::hook_env(data, database)?);
    if request.service == Service::ReceivePack {
        // As for a push over HTTP; the server told its limits when it started.
        let limits = StorageLimits::told(data).map_err(plektaro_git::GitError::from)?;
        let storage = Storage::new(limits, data, accounts.database().clone());
        repositories = repositories.with_push_max(storage.push(&request.repo.owner).await?);
    }
    let key = crate::server_key_file(data);
    if key.exists() {
        repositories = repositories.with_server_key(key);
    }
    Ok(repositories.direct(&request.repo, request.service, protocol, Some(&account.handle))?)
}

/// The line `sshd` gets from `AuthorizedKeysCommand` for a key of an account – it may only run `ssh serve` –, or none.
/// `program` is plektaro's path, `data` the server's folder; `kind` and `key` are `%t %k`.
pub async fn authorized_key(
    program: &Path,
    data: &Path,
    accounts: &Accounts,
    kind: &str,
    key: &str,
) -> Result<Option<String>, AppError> {
    let Some((account, key)) = accounts.by_key(kind, key).await.map_err(|error| AppError::Work(error.to_string()))?
    else {
        return Ok(None);
    };
    let quote = |path: &Path| -> Result<String, AppError> {
        let text = path.to_str().ok_or_else(|| AppError::Work("a path that is not UTF-8".into()))?;
        // Within the double quotes of authorized_keys, and then the shell sshd runs the command with.
        if text.chars().any(|c| matches!(c, '"' | '\'' | '\\') || c.is_control()) {
            return Err(AppError::Work(format!("a path sshd cannot be given: {text}")));
        }
        Ok(format!("'{text}'"))
    };
    let command = format!("{} ssh serve --data {} --account {}", quote(program)?, quote(data)?, account.handle);
    Ok(Some(format!("command=\"{command}\",restrict {}", key.key)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_parsed() {
        let notes = Repo::new("ada", "notes").unwrap();
        for (text, service) in [
            ("git-upload-pack '/ada/notes.git'", Service::UploadPack),
            ("git-receive-pack 'ada/notes.git'", Service::ReceivePack),
            ("git upload-pack '/ada/notes'", Service::UploadPack),
            ("git-upload-pack '/ada/notes.git/'", Service::UploadPack),
        ] {
            assert_eq!(SshRequest::parse(text).unwrap(), SshRequest { service, repo: notes.clone() }, "{text}");
        }
        for bad in [
            "sh -c id",
            "git-upload-archive '/ada/notes.git'",
            "git-upload-pack '/ada/../etc.git'",
            "git-upload-pack '/notes.git'",
            "git-upload-pack '/ada/notes/x.git'",
            "git-upload-pack",
        ] {
            assert!(SshRequest::parse(bad).is_err(), "{bad}");
        }
    }
}
