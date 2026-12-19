// SPDX-License-Identifier: AGPL-3.0-or-later
//! The domain of plektaro: its types and rules, without I/O. Repositories are real; an item with a title is provisional
//! and stands in for the rest of the domain until there is one.

use serde::{Deserialize, Serialize};

/// The longest title, in characters.
pub const TITLE_MAX: usize = 200;

/// An item: what plektaro keeps, for now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// Unique within a store, given by it.
    pub id: u64,
    /// What the item is called: not empty, at most [`TITLE_MAX`] characters, without surrounding spaces.
    pub title: String,
}

/// Why something is not valid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    /// A title with nothing in it.
    #[error("the title is empty")]
    EmptyTitle,
    /// A title longer than [`TITLE_MAX`].
    #[error("the title is longer than {TITLE_MAX} characters")]
    LongTitle,
}

/// A title as it is kept: trimmed and checked.
pub fn title(text: &str) -> Result<String, DomainError> {
    let text = text.trim();
    match text.chars().count() {
        0 => Err(DomainError::EmptyTitle),
        n if n > TITLE_MAX => Err(DomainError::LongTitle),
        _ => Ok(text.to_owned()),
    }
}

/// The longest name of an owner or a repository, in characters.
pub const NAME_MAX: usize = 64;

/// A repository: a Git repository of an owner (a person or an organisation), in the SHA-256 object format.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Repo {
    /// Who it belongs to – a [`name`].
    pub owner: String,
    /// What it is called – a [`name`], unique for its owner.
    pub name: String,
}

/// Why a name of an owner or a repository is not valid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// Empty or longer than [`NAME_MAX`].
    #[error("a name has 1 to {NAME_MAX} characters")]
    Length,
    /// A character other than a–z, 0–9, `-`, `_` and `.`, or one of these in the wrong place.
    #[error("a name has only a–z, 0–9, '-', '_' and '.', starts with a letter or digit, and does not end in '.git'")]
    Characters,
}

/// A name of an owner or a repository as it is kept: lowercase ASCII letters and digits, `-`, `_` and `.`; it starts
/// with a letter or a digit, has no `..` and does not end in `.` or `.git`. Names are part of paths on disk and of
/// URLs, so nothing else is allowed – no case folding, no Unicode.
pub fn name(text: &str) -> Result<String, NameError> {
    if text.is_empty() || text.chars().count() > NAME_MAX {
        return Err(NameError::Length);
    }
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.');
    let first = text.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    if !first || !text.chars().all(allowed) || text.contains("..") || text.ends_with('.') || text.ends_with(".git") {
        return Err(NameError::Characters);
    }
    Ok(text.to_owned())
}

impl Repo {
    /// A repository with checked names.
    pub fn new(owner: &str, name: &str) -> Result<Self, NameError> {
        Ok(Repo { owner: self::name(owner)?, name: self::name(name)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked() {
        for good in ["a", "plektaro", "web-app", "v1.2", "x_y", "0day"] {
            assert_eq!(name(good), Ok(good.to_owned()), "{good}");
        }
        assert_eq!(name(""), Err(NameError::Length));
        assert_eq!(name(&"a".repeat(NAME_MAX + 1)), Err(NameError::Length));
        for bad in ["A", "-a", ".a", "a..b", "a.", "a.git", "a/b", "a b", "ä", "_a"] {
            assert_eq!(name(bad), Err(NameError::Characters), "{bad}");
        }
        assert_eq!(Repo::new("ada", "notes").unwrap(), Repo { owner: "ada".into(), name: "notes".into() });
        assert!(Repo::new("ada", "x.git").is_err());
    }

    #[test]
    fn titles_are_trimmed_and_checked() {
        assert_eq!(title("  milk "), Ok("milk".to_owned()));
        assert_eq!(title(" \t"), Err(DomainError::EmptyTitle));
        assert_eq!(title(&"x".repeat(TITLE_MAX + 1)), Err(DomainError::LongTitle));
    }
}
