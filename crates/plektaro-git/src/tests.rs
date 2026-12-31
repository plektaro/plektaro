// SPDX-License-Identifier: AGPL-3.0-or-later
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// A new, empty folder for one test, under the system's temporary folder.
pub fn scratch() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let path = std::env::temp_dir().join(format!(
        "plektaro-git-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

#[tokio::test]
async fn repositories_are_made_found_and_listed() {
    let repositories = Repositories::open(scratch()).unwrap();
    let notes = Repo::new("ada", "notes").unwrap();
    let app = Repo::new("ada", "app").unwrap();
    assert!(matches!(repositories.find(&notes), Err(GitError::NotFound(..))));
    repositories.create(&notes).await.unwrap();
    repositories.create(&app).await.unwrap();
    assert!(matches!(repositories.create(&notes).await, Err(GitError::Exists(..))));
    std::fs::create_dir_all(repositories.root.join("ada").join("Not-A-Repo.git")).unwrap();
    assert_eq!(repositories.list().unwrap(), vec![app, notes.clone()]);
    let path = repositories.find(&notes).unwrap();
    let format = std::fs::read_to_string(path.join("config")).unwrap();
    assert!(format.contains("objectformat = sha256"), "{format}");
    assert_eq!(std::fs::read_to_string(path.join("HEAD")).unwrap(), "ref: refs/heads/main\n");
}

#[tokio::test]
async fn services_are_advertised() {
    let repositories = Repositories::open(scratch()).unwrap();
    let repo = Repo::new("ada", "notes").unwrap();
    repositories.create(&repo).await.unwrap();
    let v0 = repositories.advertise(&repo, Service::UploadPack, None).await.unwrap();
    let v0 = String::from_utf8_lossy(&v0);
    assert!(v0.starts_with("001e# service=git-upload-pack\n0000"), "{v0}");
    assert!(v0.contains("object-format=sha256"), "{v0}");
    let v2 = repositories.advertise(&repo, Service::UploadPack, Some("version=2")).await.unwrap();
    let v2 = String::from_utf8_lossy(&v2);
    assert!(v2.starts_with("000eversion 2\n"), "{v2}");
    let bad = repositories.advertise(&repo, Service::UploadPack, Some("version=2\nx")).await;
    assert!(matches!(bad, Err(GitError::Invalid(_))));
    assert_eq!(Service::from_name("git-receive-pack"), Some(Service::ReceivePack));
    assert_eq!(Service::from_name("git-upload-archive"), None);
}

#[test]
fn git_versions_are_read() {
    assert_eq!(version("git version 2.55.0"), Some((2, 55)));
    assert_eq!(version("git version 2.54.0 (Apple Git-157)"), Some((2, 54)));
    assert_eq!(version("git version 3.0.0.rc1"), Some((3, 0)));
    assert_eq!(version("hg 6.0"), None);
    assert!((2, 54) < GIT_MIN && (2, 55) >= GIT_MIN && (3, 0) >= GIT_MIN);
}

#[tokio::test]
async fn a_clone_ends_with_its_reader_and_a_push_does_not() {
    let repositories = Repositories::open(scratch()).unwrap();
    let repo = Repo::new("ada", "notes").unwrap();
    repositories.create(&repo).await.unwrap();
    // A client that has sent nothing yet; its half of the pipe ends when the service lets go of the other.
    let started = async |service| {
        let (client, request) = tokio::io::duplex(64);
        (client, repositories.serve(&repo, service, None, None, request, false).await.unwrap())
    };
    let ends = async |mut client: tokio::io::DuplexStream| {
        let mut rest = Vec::new();
        let end = tokio::io::AsyncReadExt::read_to_end(&mut client, &mut rest);
        tokio::time::timeout(std::time::Duration::from_secs(2), async { end.await.is_ok() }).await.is_ok()
    };
    let (client, answer) = started(Service::UploadPack).await;
    drop(answer);
    assert!(ends(client).await);
    let (client, answer) = started(Service::ReceivePack).await;
    drop(answer);
    assert!(!ends(client).await);
}
