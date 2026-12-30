// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who works on a server's folder: servers, programs sshd starts, imports and backups, all at the same time – or one
//! alone, who exchanges a whole repository.

use std::{fs::File, fs::TryLockError, path::Path};

/// Held as long as the folder is used.
#[derive(Debug)]
pub struct InUse(#[expect(dead_code, reason = "held for its lock")] Option<File>);

/// Makes nothing in a folder that is no server's.
fn lock_file(data: &Path) -> std::io::Result<File> {
    File::options().create(true).truncate(false).write(true).open(data.join(".plektaro").join("in-use"))
}

/// Uses the server's folder `data` beside others. On a file system without locks it does so unseen, and in a folder that
/// is no server's yet.
pub fn in_use(data: &Path) -> std::io::Result<InUse> {
    let Ok(file) = lock_file(data) else { return Ok(InUse(None)) };
    match file.try_lock_shared() {
        Err(TryLockError::WouldBlock) => Err(std::io::Error::other(format!(
            "a repository in {} is being converted: try again later",
            data.display()
        ))),
        _ => Ok(InUse(Some(file))),
    }
}

/// Uses the server's folder `data` alone.
pub fn alone(data: &Path) -> std::io::Result<InUse> {
    let file = lock_file(data).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => std::io::Error::other(format!("{} is no server's folder", data.display())),
        _ => error,
    })?;
    match file.try_lock() {
        Ok(()) => Ok(InUse(Some(file))),
        Err(TryLockError::WouldBlock) => Err(std::io::Error::other(format!(
            "{} is in use: stop the server first, and wait for pushes over SSH, imports and backups to end",
            data.display()
        ))),
        Err(TryLockError::Error(error)) => Err(error),
    }
}
