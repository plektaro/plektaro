// SPDX-License-Identifier: AGPL-3.0-or-later
//! When the last backup was made and when backups were last copied to another machine, so that a server can say that they
//! are missing: a backup that fails, or never starts, is silent otherwise. Two files in the server's `.plektaro` hold the
//! times. A restored server has none of them: it has no backup of its own yet.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use jiff::{SignedDuration, Timestamp};

use crate::BackupError;

/// What was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Made,
    Copied,
}

fn file(data: &Path, step: Step) -> PathBuf {
    data.join(".plektaro").join(match step {
        Step::Made => "backup-made",
        Step::Copied => "backup-copied",
    })
}

/// Notes that a step succeeded, for what was there at `time`.
pub(crate) fn note(data: &Path, step: Step, time: Timestamp) -> Result<(), BackupError> {
    let file = file(data, step);
    let new = file.with_extension("new");
    std::fs::write(&new, time.to_string())
        .and_then(|()| std::fs::rename(&new, &file))
        .map_err(|error| BackupError::File(file, error))
}

/// Notes that the backups were copied to another machine just now, for a server that watches for it ([`BackupWatch`]).
pub fn backup_copied(data: &Path) -> Result<(), BackupError> {
    match file(data, Step::Made).is_file() {
        true => note(data, Step::Copied, Timestamp::now()),
        false => Err(BackupError::Refused(format!("{} has no backup that could be copied", data.display()))),
    }
}

/// How old backups may get before the server says so.
#[derive(Debug, Clone, Copy)]
pub struct BackupWatch {
    /// The age from which on a backup is late.
    pub within: Duration,
    /// Whether copies on another machine are expected too.
    pub copies: bool,
}

impl BackupWatch {
    /// What is wrong with the backups of the server with the folder `data`, in words for everyone; nothing if all is well.
    pub fn problem(&self, data: &Path) -> Option<String> {
        self.problem_at(data, Timestamp::now())
    }

    fn problem_at(&self, data: &Path, now: Timestamp) -> Option<String> {
        let hours = self.within.as_secs() / 3600;
        // A file that cannot be read says no more than one that is missing.
        let late = |step| {
            let time = std::fs::read_to_string(file(data, step)).ok()?.trim().parse::<Timestamp>().ok()?;
            Some(now.duration_since(time) > SignedDuration::try_from(self.within).unwrap_or(SignedDuration::MAX))
        };
        match late(Step::Made) {
            None => return Some("this server has no backup yet".into()),
            Some(true) => return Some(format!("this server had no backup for more than {hours} hours")),
            Some(false) => {}
        }
        match self.copies.then(|| late(Step::Copied)) {
            Some(None) => Some("no backup of this server is on another machine yet".into()),
            Some(Some(true)) => {
                Some(format!("no backup of this server was brought to another machine for more than {hours} hours"))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_and_missing_backups_are_named() {
        let data = std::env::temp_dir().join(format!("plektaro-backup-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(data.join(".plektaro")).unwrap();
        let watch = BackupWatch { within: Duration::from_secs(36 * 3600), copies: false };
        let copies = BackupWatch { copies: true, ..watch };
        let now = Timestamp::now();
        let ago = |hours| now - SignedDuration::from_hours(hours);
        let says = |watch: BackupWatch, what: &str| {
            let problem = watch.problem_at(&data, now).unwrap_or_default();
            assert!(problem.contains(what) && problem.is_empty() == what.is_empty(), "{what:?}: {problem:?}");
        };

        says(watch, "no backup yet");
        assert!(backup_copied(&data).is_err());
        note(&data, Step::Made, ago(35)).unwrap();
        says(watch, "");
        says(copies, "on another machine yet");
        note(&data, Step::Copied, ago(37)).unwrap();
        says(copies, "brought to another machine for more than 36 hours");
        says(watch, "");
        backup_copied(&data).unwrap();
        says(copies, "");
        note(&data, Step::Made, ago(37)).unwrap();
        says(copies, "no backup for more than 36 hours");
        // Cut off while it was written, or a disk that is full.
        std::fs::write(file(&data, Step::Made), "").unwrap();
        says(watch, "no backup yet");
        std::fs::remove_dir_all(&data).unwrap();
    }
}
