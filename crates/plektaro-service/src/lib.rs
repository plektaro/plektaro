// SPDX-License-Identifier: AGPL-3.0-or-later
//! The workspace of plektaro: every command and query. The terminal interface, the API and the command line work
//! through it only – never with the store, the repositories or the domain on their own.

use std::path::PathBuf;

use plektaro_core::{DomainError, Item, NameError, Repo, title};
use plektaro_git::Repositories;
pub use plektaro_git::{GitError, Service};
use plektaro_store::{Store, StoreError};
use tokio::{io::AsyncRead, process::ChildStdout};

/// Why a command did not happen.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// What was asked is not valid.
    #[error(transparent)]
    Invalid(#[from] DomainError),
    /// A name that is not valid.
    #[error(transparent)]
    Name(#[from] NameError),
    /// The store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A repository.
    #[error(transparent)]
    Git(#[from] GitError),
    /// This workspace keeps no repositories.
    #[error("this workspace has no folder for repositories")]
    NoRepositories,
}

/// One workspace: the data and what can be done with it.
#[derive(Debug, Default)]
pub struct Workspace {
    store: Store,
    git: Option<Git>,
}

impl Workspace {
    /// A new, empty workspace without repositories.
    pub fn new() -> Self {
        Self::default()
    }

    /// A workspace whose repositories live in `folder`, which is made if it is missing.
    pub fn open(folder: impl Into<PathBuf>) -> Result<Self, AppError> {
        let repositories = Repositories::open(folder)?;
        Ok(Workspace { store: Store::new(), git: Some(Git { repositories }) })
    }

    /// Adds an item.
    pub fn add_item(&mut self, text: &str) -> Result<Item, AppError> {
        Ok(self.store.insert(title(text)?))
    }

    /// Removes an item.
    pub fn remove_item(&mut self, id: u64) -> Result<Item, AppError> {
        Ok(self.store.remove(id)?)
    }

    /// Every item.
    pub fn items(&self) -> &[Item] {
        self.store.items()
    }

    /// The repositories of this workspace – a handle that may be kept and used without the workspace, since working
    /// with Git takes time and must not hold it.
    pub fn git(&self) -> Result<Git, AppError> {
        self.git.clone().ok_or(AppError::NoRepositories)
    }
}

/// The repositories of a workspace: making and listing them, and serving Git's protocol.
#[derive(Debug, Clone)]
pub struct Git {
    repositories: Repositories,
}

impl Git {
    /// Makes an empty repository.
    pub async fn create_repo(&self, owner: &str, name: &str) -> Result<Repo, AppError> {
        let repo = Repo::new(owner, name)?;
        self.repositories.create(&repo).await?;
        Ok(repo)
    }

    /// Every repository, ordered by owner and name.
    pub fn repos(&self) -> Result<Vec<Repo>, AppError> {
        Ok(self.repositories.list().map_err(GitError::from)?)
    }

    /// The references and capabilities of a service, for a client's first request.
    pub async fn advertise(
        &self,
        owner: &str,
        name: &str,
        service: Service,
        protocol: Option<&str>,
    ) -> Result<Vec<u8>, AppError> {
        Ok(self.repositories.advertise(&Repo::new(owner, name)?, service, protocol).await?)
    }

    /// Runs a service on a client's request and gives its answer as it comes. OPEN: who may push – until there is a
    /// login, the API listens on the device itself only.
    pub async fn serve(
        &self,
        owner: &str,
        name: &str,
        service: Service,
        protocol: Option<&str>,
        request: impl AsyncRead + Send + Unpin + 'static,
        gzip: bool,
    ) -> Result<ChildStdout, AppError> {
        Ok(self.repositories.serve(&Repo::new(owner, name)?, service, protocol, request, gzip).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_added_and_removed() {
        let mut workspace = Workspace::new();
        let item = workspace.add_item(" bread ").unwrap();
        assert_eq!(item.title, "bread");
        assert!(matches!(workspace.add_item(""), Err(AppError::Invalid(DomainError::EmptyTitle))));
        assert_eq!(workspace.remove_item(item.id).unwrap(), item);
        assert!(matches!(workspace.remove_item(item.id), Err(AppError::Store(StoreError::NotFound(_)))));
        assert!(workspace.items().is_empty());
    }

    #[tokio::test]
    async fn repositories_need_a_folder_and_valid_names() {
        assert!(matches!(Workspace::new().git(), Err(AppError::NoRepositories)));
        let folder = std::env::temp_dir().join(format!("plektaro-service-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let git = Workspace::open(&folder).unwrap().git().unwrap();
        assert!(matches!(git.create_repo("Ada", "notes").await, Err(AppError::Name(_))));
        let repo = git.create_repo("ada", "notes").await.unwrap();
        assert_eq!(git.repos().unwrap(), vec![repo]);
        assert!(matches!(git.create_repo("ada", "notes").await, Err(AppError::Git(GitError::Exists(..)))));
    }
}
