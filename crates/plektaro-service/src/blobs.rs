// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a server keeps large files – the objects of Git LFS, later models and data sets: in a folder
//! (`.plektaro/blobs` in its own, the default for one program on one machine) or in S3 and stores that speak its
//! protocol, through `object_store`. Objects are named by their SHA-256, so the same content is kept once.
//!
//! Every object is written through [`Blobs::put_verified`], which hashes and counts what it writes and keeps nothing
//! that differs from what was announced. From S3, clients fetch objects directly through signed URLs.

use std::{path::Path, sync::Arc, time::Duration};

use futures_util::{Stream, StreamExt};
use object_store::{
    ObjectStore, ObjectStoreExt, WriteMultipart, aws::AmazonS3Builder, local::LocalFileSystem, path::Path as Key,
    signer::Signer,
};
use sha2::{Digest, Sha256};

/// Why an object could not be kept or read.
#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    /// Not a SHA-256 in lower-case hexadecimal.
    #[error("not an object id: {0}")]
    Id(String),
    /// What was sent is not what was announced.
    #[error("the object is not what it claims: {0}")]
    Mismatch(String),
    /// The store has no such object.
    #[error("no such object")]
    NotFound,
    /// Larger than the server takes.
    #[error("larger than {0} bytes")]
    TooLarge(u64),
    /// The store.
    #[error("the store of large files: {0}")]
    Store(String),
}

impl From<object_store::Error> for BlobError {
    fn from(error: object_store::Error) -> Self {
        match error {
            object_store::Error::NotFound { .. } => BlobError::NotFound,
            error => BlobError::Store(error.to_string()),
        }
    }
}

/// A server's store of large files, cheap to clone.
#[derive(Debug, Clone)]
pub struct Blobs {
    store: Arc<dyn ObjectStore>,
    /// For S3: signs URLs, so that clients fetch objects without passing through the server.
    signer: Option<Arc<dyn Signer>>,
    /// The largest object taken, if there is a limit.
    max_size: Option<u64>,
}

/// Whether text is an object id: a SHA-256 in lower-case hexadecimal.
pub fn valid_oid(oid: &str) -> bool {
    oid.len() == 64 && oid.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn key(oid: &str) -> Result<Key, BlobError> {
    if !valid_oid(oid) {
        return Err(BlobError::Id(oid.chars().take(80).collect()));
    }
    Ok(Key::from(format!("lfs/{}/{}/{oid}", &oid[..2], &oid[2..4])))
}

impl Blobs {
    /// The store of a server with the folder `data`: S3 at `url` (`s3://bucket/prefix`, with credentials, region and
    /// endpoint from the environment: `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`, `AWS_ENDPOINT`,
    /// `AWS_ALLOW_HTTP`), otherwise the folder `.plektaro/blobs` in it.
    pub fn open(data: &Path, url: Option<&str>) -> Result<Self, BlobError> {
        match url {
            Some(url) if url.starts_with("s3://") => {
                let s3 = Arc::new(AmazonS3Builder::from_env().with_url(url).build()?);
                Ok(Blobs { store: s3.clone(), signer: Some(s3), max_size: None })
            }
            Some(other) => Err(BlobError::Store(format!("only s3:// URLs – without one, a folder: {other}"))),
            None => {
                let folder = data.join(".plektaro").join("blobs");
                std::fs::create_dir_all(&folder).map_err(|e| BlobError::Store(format!("{}: {e}", folder.display())))?;
                let local = LocalFileSystem::new_with_prefix(&folder)?.with_automatic_cleanup(true);
                Ok(Blobs { store: Arc::new(local), signer: None, max_size: None })
            }
        }
    }

    /// Takes no object larger than `max` bytes.
    pub fn with_max_size(mut self, max: Option<u64>) -> Self {
        self.max_size = max;
        self
    }

    /// The size of an object, if the store has it.
    pub async fn size(&self, oid: &str) -> Result<Option<u64>, BlobError> {
        match self.store.head(&key(oid)?).await {
            Ok(meta) => Ok(Some(meta.size)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Keeps the object `oid` of `size` bytes from `body`, in parts – checking, as it writes, that it is as large and
    /// hashes to `oid`; otherwise nothing is kept.
    pub async fn put_verified<S, E>(&self, oid: &str, size: u64, body: S) -> Result<(), BlobError>
    where
        S: Stream<Item = Result<bytes::Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let key = key(oid)?;
        if let Some(max) = self.max_size
            && size > max
        {
            return Err(BlobError::TooLarge(max));
        }
        let mut upload = WriteMultipart::new(self.store.put_multipart(&key).await?);
        let mut hasher = Sha256::new();
        let mut written: u64 = 0;
        let mut body = body;
        let failed = loop {
            match body.next().await {
                Some(Ok(chunk)) => {
                    written += chunk.len() as u64;
                    if written > size {
                        break Some(BlobError::Mismatch(format!("more than the {size} bytes announced")));
                    }
                    hasher.update(&chunk);
                    if let Err(error) = upload.wait_for_capacity(4).await {
                        break Some(error.into());
                    }
                    upload.put(chunk);
                }
                Some(Err(error)) => break Some(BlobError::Store(format!("receiving the object: {error}"))),
                None => break None,
            }
        };
        let hex: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let failed = failed.or_else(|| match (written == size, hex == oid) {
            (false, _) => Some(BlobError::Mismatch(format!("{written} bytes, not the {size} announced"))),
            (_, false) => Some(BlobError::Mismatch(format!("its SHA-256 is {hex}"))),
            _ => None,
        });
        match failed {
            Some(error) => {
                let _ = upload.abort().await;
                Err(error)
            }
            None => {
                upload.finish().await?;
                Ok(())
            }
        }
    }

    /// The object's content, as a stream, and its size.
    pub async fn get(
        &self,
        oid: &str,
    ) -> Result<(u64, impl Stream<Item = Result<bytes::Bytes, BlobError>> + use<>), BlobError> {
        let found = self.store.get(&key(oid)?).await?;
        let size = found.meta.size;
        Ok((size, found.into_stream().map(|chunk| chunk.map_err(BlobError::from))))
    }

    /// A URL that fetches the object for `valid`, without the server – if the store can sign one (S3).
    pub async fn download_url(&self, oid: &str, valid: Duration) -> Result<Option<String>, BlobError> {
        let Some(signer) = &self.signer else { return Ok(None) };
        let url = signer.signed_url(http::Method::GET, &key(oid)?, valid).await?;
        Ok(Some(url.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid_of(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn body(data: &'static [u8]) -> impl Stream<Item = Result<bytes::Bytes, std::io::Error>> + Unpin {
        futures_util::stream::iter(data.chunks(3).map(|c| Ok(bytes::Bytes::from_static(c))).collect::<Vec<_>>())
    }

    async fn exercise(blobs: &Blobs) {
        let data: &'static [u8] = b"a model, say";
        let oid = oid_of(data);
        assert_eq!(blobs.size(&oid).await.unwrap(), None);
        // Nothing is kept that is not what it claims.
        let wrong = oid_of(b"something else");
        assert!(matches!(blobs.put_verified(&wrong, data.len() as u64, body(data)).await, Err(BlobError::Mismatch(_))));
        assert!(matches!(blobs.put_verified(&oid, 5, body(data)).await, Err(BlobError::Mismatch(_))));
        assert!(matches!(blobs.put_verified(&oid, 100, body(data)).await, Err(BlobError::Mismatch(_))));
        assert_eq!(blobs.size(&wrong).await.unwrap(), None);
        assert_eq!(blobs.size(&oid).await.unwrap(), None);
        assert!(matches!(blobs.put_verified("../x", 1, body(data)).await, Err(BlobError::Id(_))));

        blobs.put_verified(&oid, data.len() as u64, body(data)).await.unwrap();
        assert_eq!(blobs.size(&oid).await.unwrap(), Some(data.len() as u64));
        let (size, stream) = blobs.get(&oid).await.unwrap();
        let read: Vec<u8> = stream.map(|c| c.unwrap().to_vec()).concat().await;
        assert_eq!((size, read.as_slice()), (data.len() as u64, data));
        // Kept again, it is the same object.
        blobs.put_verified(&oid, data.len() as u64, body(data)).await.unwrap();
        let limited = blobs.clone().with_max_size(Some(4));
        assert!(matches!(limited.put_verified(&oid, data.len() as u64, body(data)).await, Err(BlobError::TooLarge(4))));
    }

    #[tokio::test]
    async fn objects_in_a_folder() {
        let root = std::env::temp_dir().join(format!("plektaro-blobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let blobs = Blobs::open(&root, None).unwrap();
        exercise(&blobs).await;
        assert_eq!(blobs.download_url(&oid_of(b"x"), Duration::from_secs(60)).await.unwrap(), None);
        // Nothing half-written is left behind.
        let files: Vec<_> = walk(&root.join(".plektaro/blobs"));
        assert_eq!(files.len(), 1, "{files:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => found.extend(walk(&path)),
                false => found.push(path),
            }
        }
        found
    }

    /// Against an S3 store, if `PLEKTARO_TEST_S3_URL` names a bucket (s3://…, with AWS_* in the environment);
    /// otherwise skipped.
    #[tokio::test]
    async fn objects_in_s3() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_S3_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_S3_URL is not set");
            return;
        };
        let blobs = Blobs::open(Path::new("."), Some(&url)).unwrap();
        let data: &'static [u8] = b"a model, say";
        let oid = oid_of(data);
        let _ = blobs.store.delete(&key(&oid).unwrap()).await;
        exercise(&blobs).await;
        let url = blobs.download_url(&oid, Duration::from_secs(60)).await.unwrap().unwrap();
        assert!(url.contains("X-Amz-Signature"), "{url}");
    }
}
