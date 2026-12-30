// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a server accepted and has not finished. Git moves the refs of a push between two hooks: pre-receive checks it,
//! post-receive records it in the work's log and starts its jobs. If the machine stops in between, the refs have moved
//! and nothing says who moved them – the work's log has a gap, and the ref no longer verifies.
//!
//! So pre-receive leaves a note of every push it lets through, on the disk, before a ref moves:
//! `plektaro-pushes/<push>.json` in the repository. Post-receive removes it when all is done. A note that stays is made
//! up for by the next push of the ref, which signs the earlier move first, or by the server ([`crate::Jobs::catch_up`]).

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::work::RefChange;

/// Who pushed, and which proposal the push merges, if it merges one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct By {
    pub pusher: Option<String>,
    pub proposal: Option<String>,
}

/// A push that was let through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Push {
    #[serde(flatten)]
    pub by: By,
    pub changes: Vec<RefChange>,
}

/// A push with its note.
#[derive(Debug, Clone)]
pub(crate) struct Noted {
    pub file: PathBuf,
    /// How long ago it was let through.
    pub age: Duration,
    /// When, in milliseconds since 1970.
    pub at: i64,
    pub push: Push,
}

fn folder(repo: &Path) -> PathBuf {
    repo.join("plektaro-pushes")
}

/// Where the note of the push `id` is; none if that is no name of a push.
fn file(repo: &Path, id: &str) -> Option<PathBuf> {
    let plain = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    plain.then(|| folder(repo).join(format!("{id}.json")))
}

/// Notes a push, on the disk when this returns.
pub(crate) fn note(repo: &Path, id: &str, push: &Push) -> io::Result<()> {
    let Some(file) = file(repo, id) else { return Err(io::Error::other("not the name of a push")) };
    let folder = folder(repo);
    std::fs::create_dir_all(&folder)?;
    let partial = file.with_extension("partial");
    let written = (|| {
        let mut handle = OpenOptions::new().write(true).create_new(true).open(&partial)?;
        handle.write_all(&serde_json::to_vec(push)?)?;
        handle.sync_all()?;
        std::fs::rename(&partial, &file)?;
        // The names, too: of the note in its folder, and of the folder, should it be new.
        #[cfg(unix)]
        for of in [folder.as_path(), repo] {
            File::open(of)?.sync_all()?;
        }
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

/// Removes the note of a push that is finished.
pub(crate) fn done(repo: &Path, id: &str) {
    if let Some(file) = file(repo, id) {
        let _ = std::fs::remove_file(file);
    }
}

/// The notes there are, the oldest first. One that cannot be read is left out: written whole or not at all, it is
/// nothing of the server's.
pub(crate) fn noted(repo: &Path) -> io::Result<Vec<Noted>> {
    let entries = match std::fs::read_dir(folder(repo)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in entries {
        let file = entry?.path();
        if file.extension().is_none_or(|e| e != "json") {
            continue;
        }
        // Another program may be done with it meanwhile.
        let Ok(made) = std::fs::metadata(&file).and_then(|m| m.modified()) else { continue };
        let Some(push) = std::fs::read(&file).ok().and_then(|text| serde_json::from_slice(&text).ok()) else {
            continue;
        };
        let at = made.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        found.push(Noted { file, age: made.elapsed().unwrap_or_default(), at, push });
    }
    found.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(found)
}

/// The moves that brought `reference` to `at`, by the notes, the first one first – back to where `known` says the log
/// has it, or as far as the notes go. A move two pushes of different people were let through for is no one's to say:
/// there it ends.
pub(crate) fn way_to<'a>(
    noted: &'a [Noted],
    reference: &str,
    at: &str,
    known: impl Fn(&str) -> bool,
) -> Vec<(&'a By, &'a RefChange)> {
    let mut left: Vec<(&By, &RefChange)> = noted
        .iter()
        .flat_map(|n| n.push.changes.iter().map(|c| (&n.push.by, c)))
        .filter(|(_, c)| c.reference == reference && c.old != c.new)
        .collect();
    // No commit – before a ref was made, after it was deleted – is written in zeros.
    let same = |a: &str, b: &str| a == b || (a.bytes().all(|x| x == b'0') && b.bytes().all(|x| x == b'0'));
    let (mut way, mut at) = (Vec::new(), at);
    while !known(at) {
        let here: Vec<_> = left.iter().copied().filter(|(_, c)| same(&c.new, at)).collect();
        let Some(&(by, change)) = here.first() else { break };
        if here.iter().any(|(other, c)| *other != by || c.old != change.old) {
            break;
        }
        way.push((by, change));
        left.retain(|(_, c)| !same(&c.new, at));
        at = &change.old;
    }
    way.reverse();
    way
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(pusher: &str, old: &str, new: &str) -> Noted {
        let change = RefChange { old: old.into(), new: new.into(), reference: "refs/heads/main".into() };
        let by = By { pusher: Some(pusher.into()), proposal: None };
        Noted { file: PathBuf::new(), age: Duration::ZERO, at: 0, push: Push { by, changes: vec![change] } }
    }

    #[test]
    fn a_way_leads_back_to_what_is_known() {
        let noted = [push("ada", "a", "b"), push("lin", "b", "c"), push("kim", "x", "y")];
        let way = |at: &str, known: &str| -> Vec<String> {
            let way = way_to(&noted, "refs/heads/main", at, |here| here == known);
            way.iter().map(|(by, c)| format!("{} {}", by.pusher.as_deref().unwrap(), c.new)).collect()
        };
        assert_eq!(way("c", "a"), ["ada b", "lin c"]);
        assert_eq!(way("c", "b"), ["lin c"]);
        assert!(way("c", "c").is_empty() && way("z", "a").is_empty());
        assert!(way_to(&noted, "refs/heads/other", "c", |_| false).is_empty());
        // Two people were let through with the same move, and no one knows whose it was.
        let either = [push("ada", "a", "b"), push("lin", "a", "b")];
        assert!(way_to(&either, "refs/heads/main", "b", |_| false).is_empty());
        // Deleted: git writes as many zeros as an id has digits.
        assert_eq!(way_to(&[push("ada", "a", "0000")], "refs/heads/main", "0", |here| here == "a").len(), 1);
        // There and back again: no move is taken twice.
        let around = [push("ada", "a", "b"), push("ada", "b", "a")];
        assert_eq!(way_to(&around, "refs/heads/main", "a", |_| false).len(), 2);
    }

    #[test]
    fn notes_are_kept_until_the_push_is_done() {
        let repo = std::env::temp_dir().join(format!("plektaro-pushes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        assert!(noted(&repo).unwrap().is_empty());
        let (one, two) = (push("ada", "a", "b").push, push("lin", "b", "c").push);
        note(&repo, "02-1-0", &two).unwrap();
        note(&repo, "01-1-0", &one).unwrap();
        assert!(note(&repo, "../out", &one).is_err() && note(&repo, "", &one).is_err());
        let there: Vec<Push> = noted(&repo).unwrap().into_iter().map(|n| n.push).collect();
        assert_eq!(there, [one, two.clone()]);
        done(&repo, "01-1-0");
        assert_eq!(noted(&repo).unwrap().into_iter().map(|n| n.push).collect::<Vec<_>>(), [two]);
        let _ = std::fs::remove_dir_all(&repo);
    }
}
