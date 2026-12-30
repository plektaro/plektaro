// SPDX-License-Identifier: AGPL-3.0-or-later
//! Which signatures of a work's log a server has checked, so that it does not check all of them again at every push: with
//! their second, post-quantum half each takes a fraction of a millisecond, and a log only grows.
//!
//! `plektaro-checked` in the repository has a line for every record whose signature held: the SHA-256 of the whole
//! record, with its signature. Only the server writes there, and who could write to its folder has its key too. Whether
//! the rules allow what a record says is worked out anew each time. `plektaro verify` does not read the file: it checks
//! everything itself ([`crate::LocalWork::open_afresh`]). Without the file, all is checked once more.

use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use kernoid_core::Sha256Hash;
use plektaro_core::log::WorkLog;

fn file(repo: &Path) -> PathBuf {
    repo.join("plektaro-checked")
}

/// What was checked before. A line cut off is none, and its record is checked again.
pub(crate) fn read(repo: &Path) -> HashSet<Sha256Hash> {
    let text = std::fs::read_to_string(file(repo)).unwrap_or_default();
    text.lines().filter_map(|line| line.parse().ok()).collect()
}

/// Adds what was checked in `log` since. By the one who holds the log's lock; that it cannot be written costs time later, no
/// more.
pub(crate) fn add(repo: &Path, log: &WorkLog) {
    let known = read(repo);
    // Starts with an end of line, should the last one have been cut off.
    let new: String = log.checked().filter(|hash| !known.contains(hash)).map(|hash| format!("\n{hash}")).collect();
    if !new.is_empty()
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(file(repo))
    {
        let _ = file.write_all(new.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plektaro_core::{log::Device, verify::Verifier};

    #[test]
    fn what_was_checked_is_kept_and_a_line_cut_off_is_not() {
        let folder = std::env::temp_dir().join(format!("plektaro-checked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut ada = Device::from_seed([1; 32]);
        let rules =
            serde_json::json!({ "rules": { "group": "m" }, "members": { "group": "m" }, "groups": { "m": ["ada"] } });
        let founders = serde_json::json!([{ "handle": "ada", "device": "laptop", "public": ada.public() }]);
        let work = serde_json::json!({ "kind": "work", "name": "notes", "founders": founders, "rules": rules });
        let mut log = WorkLog::new();
        ada.write(&mut log, 1, &serde_json::from_value(work).unwrap()).unwrap();
        add(&folder, &log);
        assert!(read(&folder).is_empty(), "nothing was checked yet");
        Verifier::new(&log);
        add(&folder, &log);
        add(&folder, &log);
        assert_eq!(read(&folder), log.checked().collect());
        assert_eq!(std::fs::read_to_string(file(&folder)).unwrap().lines().filter(|l| !l.is_empty()).count(), 1);
        let whole = std::fs::read(file(&folder)).unwrap();
        std::fs::write(file(&folder), &whole[..whole.len() - 5]).unwrap();
        assert!(read(&folder).is_empty());
        add(&folder, &log);
        assert_eq!(read(&folder).len(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
