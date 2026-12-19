// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a server keeps large files – the objects of Git LFS, later models and data sets: in a folder
//! (`.plektaro/blobs` in its own, the default for one program on one machine) or in S3 and stores that speak its
//! protocol – both through `kernoid-blob`, kernoid's store of originals by their hash (`<prefix>/sha256/ab/<hash>`),
//! so the same content is kept once.
//!
//! Every object is written through [`Blobs::put_verified`], which hashes and counts what it writes and keeps nothing
//! that differs from what was announced; every read of a whole object is checked against its hash. From S3, clients
//! may also fetch and send objects directly, with links the server signs ([`Blobs::download_url`],
//! [`Blobs::upload_url`]) – S3 then checks what is sent against its SHA-256.

use std::{
    io::{self, Read},
    path::Path,
    pin::Pin,
    time::Duration,
};

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use kernoid_base::Sha256Hash;
use kernoid_blob::{Blobs as _, FolderBlobs, ObjectBlobs, S3Config};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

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

impl From<kernoid_blob::BlobError> for BlobError {
    fn from(error: kernoid_blob::BlobError) -> Self {
        BlobError::Store(error.to_string())
    }
}

/// The objects of Git LFS, below this prefix of the store.
const PREFIX: &str = "lfs";

/// The size of the parts an object is read in from a folder.
const PART: usize = 1 << 20;

/// The content of an object, as it is read.
pub type ObjectStream = Pin<Box<dyn Stream<Item = Result<Bytes, BlobError>> + Send>>;

#[derive(Debug, Clone)]
enum Store {
    Folder(FolderBlobs),
    Objects(ObjectBlobs),
}

/// A server's store of large files, cheap to clone.
#[derive(Debug, Clone)]
pub struct Blobs {
    store: Store,
    /// The largest object taken, if there is a limit.
    max_size: Option<u64>,
    /// Whether clients are sent to S3 directly, with signed links.
    links: bool,
}

/// The largest object S3 takes in one `PUT`: larger ones go through the server, which sends them in parts.
pub const MAX_DIRECT_UPLOAD: u64 = 5 << 30;

/// A signed link to send an object to the store directly, and the headers to send with it as they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadLink {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Whether text is an object id: a SHA-256 in lower-case hexadecimal.
pub fn valid_oid(oid: &str) -> bool {
    oid.len() == 64 && oid.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hash(oid: &str) -> Result<Sha256Hash, BlobError> {
    if !valid_oid(oid) {
        return Err(BlobError::Id(oid.chars().take(80).collect()));
    }
    let mut bytes = [0u8; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&oid[2 * i..2 * i + 2], 16).expect("checked hexadecimal");
    }
    Ok(Sha256Hash(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An environment variable, if it is set and not empty.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Where the S3 bucket of `url` (`s3://bucket/prefix`) is and how to reach it, from the environment.
fn s3_config(url: &str) -> Result<(S3Config, String), BlobError> {
    let rest = url.strip_prefix("s3://").expect("an s3:// URL");
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    if bucket.is_empty() {
        return Err(BlobError::Store(format!("no bucket in {url}")));
    }
    let need = |name: &str| env(name).ok_or_else(|| BlobError::Store(format!("{name} is not set")));
    let config = S3Config {
        bucket: bucket.to_owned(),
        region: env("AWS_REGION").or_else(|| env("AWS_DEFAULT_REGION")).unwrap_or_else(|| "us-east-1".into()),
        endpoint: env("AWS_ENDPOINT_URL").or_else(|| env("AWS_ENDPOINT")),
        access_key_id: need("AWS_ACCESS_KEY_ID")?,
        secret_access_key: need("AWS_SECRET_ACCESS_KEY")?,
        allow_http: env("AWS_ALLOW_HTTP").is_some_and(|value| value == "true" || value == "1"),
    };
    let prefix = prefix.trim_matches('/');
    let prefix = if prefix.is_empty() { PREFIX.to_owned() } else { format!("{prefix}/{PREFIX}") };
    Ok((config, prefix))
}

/// What a client sends, read on a blocking thread: counted and hashed as it is read, it fails instead of ending if
/// it is not the object announced – so the store keeps nothing of it.
struct Announced {
    parts: mpsc::Receiver<Result<Bytes, String>>,
    current: Bytes,
    hasher: Sha256,
    read: u64,
    size: u64,
    oid: String,
}

fn mismatch(reason: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, BlobError::Mismatch(reason))
}

impl Read for Announced {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            match self.parts.blocking_recv() {
                Some(Ok(part)) => self.current = part,
                Some(Err(error)) => return Err(io::Error::other(format!("receiving the object: {error}"))),
                None => {
                    let hex = hex(&std::mem::take(&mut self.hasher).finalize());
                    return match (self.read == self.size, hex == self.oid) {
                        (false, _) => Err(mismatch(format!("{} bytes, not the {} announced", self.read, self.size))),
                        (_, false) => Err(mismatch(format!("its SHA-256 is {hex}"))),
                        _ => Ok(0),
                    };
                }
            }
        }
        let n = buffer.len().min(self.current.len());
        self.read += n as u64;
        if self.read > self.size {
            return Err(mismatch(format!("more than the {} bytes announced", self.size)));
        }
        let part = self.current.split_to(n);
        self.hasher.update(&part);
        buffer[..n].copy_from_slice(&part);
        Ok(n)
    }
}

impl Blobs {
    /// The store of a server with the folder `data`: S3 at `url` (`s3://bucket/prefix`, with credentials, region and
    /// endpoint from the environment: `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`, `AWS_ENDPOINT_URL`
    /// or `AWS_ENDPOINT`, `AWS_ALLOW_HTTP`), otherwise the folder `.plektaro/blobs` in it. S3 must be opened within the
    /// program's runtime, whose threads it uses.
    pub fn open(data: &Path, url: Option<&str>) -> Result<Self, BlobError> {
        let store = match url {
            Some(url) if url.starts_with("s3://") => {
                let (config, prefix) = s3_config(url)?;
                let objects = kernoid_blob::objects::s3::S3Objects::new(&config)
                    .map_err(|error| BlobError::Store(error.to_string()))?;
                let handle = tokio::runtime::Handle::try_current()
                    .map_err(|_| BlobError::Store("S3 needs the program's runtime".into()))?;
                Store::Objects(ObjectBlobs::with_handle(std::sync::Arc::new(objects), &prefix, handle))
            }
            Some(other) => return Err(BlobError::Store(format!("only s3:// URLs – without one, a folder: {other}"))),
            None => Store::Folder(FolderBlobs::open(&data.join(".plektaro").join("blobs").join(PREFIX))?),
        };
        Ok(Blobs { store, max_size: None, links: true })
    }

    /// Takes no object larger than `max` bytes.
    pub fn with_max_size(mut self, max: Option<u64>) -> Self {
        self.max_size = max;
        self
    }

    /// The largest object taken, if there is a limit.
    pub fn max_size(&self) -> Option<u64> {
        self.max_size
    }

    /// Whether clients are sent to S3 directly, with signed links (the default) – not where S3 is reachable only by
    /// the server: then everything goes through it.
    pub fn with_links(mut self, links: bool) -> Self {
        self.links = links;
        self
    }

    /// Runs a call of the synchronous store on a blocking thread.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(Store) -> Result<T, BlobError> + Send + 'static,
    ) -> Result<T, BlobError> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || work(store))
            .await
            .map_err(|error| BlobError::Store(format!("a blocking task failed: {error}")))?
    }

    /// The size of an object, if the store has it.
    pub async fn size(&self, oid: &str) -> Result<Option<u64>, BlobError> {
        let hash = hash(oid)?;
        match &self.store {
            Store::Objects(objects) => Ok(objects.size_async(&hash).await?),
            Store::Folder(_) => {
                self.blocking(move |store| match store {
                    Store::Folder(folder) => Ok(folder.size(&hash)?),
                    Store::Objects(_) => unreachable!(),
                })
                .await
            }
        }
    }

    /// Keeps the object `oid` of `size` bytes from `body`, in parts – checking, as it writes, that it is as large and
    /// hashes to `oid`; otherwise nothing is kept.
    pub async fn put_verified<S, E>(&self, oid: &str, size: u64, body: S) -> Result<(), BlobError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        hash(oid)?;
        if let Some(max) = self.max_size
            && size > max
        {
            return Err(BlobError::TooLarge(max));
        }
        let (sender, parts) = mpsc::channel(4);
        let reader = Announced { parts, current: Bytes::new(), hasher: Sha256::new(), read: 0, size, oid: oid.into() };
        let stored = self.blocking(move |store| {
            let mut reader = reader;
            let kept = match store {
                Store::Folder(folder) => folder.put_reader(&mut reader),
                Store::Objects(objects) => objects.put_reader(&mut reader),
            };
            kept.map_err(|error| match error {
                kernoid_blob::BlobError::Io(io) if io.get_ref().is_some_and(|e| e.is::<BlobError>()) => {
                    *io.into_inner().expect("checked").downcast::<BlobError>().expect("checked")
                }
                kernoid_blob::BlobError::Object(text) if text.contains("the object is not what it claims") => {
                    BlobError::Mismatch(text)
                }
                error => error.into(),
            })
        });
        let send = async move {
            let mut body = body;
            while let Some(part) = body.next().await {
                let part = part.map_err(|error| error.to_string());
                let failed = part.is_err();
                // The store stopped reading: it failed, and says why.
                if sender.send(part).await.is_err() || failed {
                    break;
                }
            }
        };
        let (stored, ()) = tokio::join!(stored, send);
        let kept = stored?;
        // Defensive: the reader fails on anything else, so the store returns the hash announced.
        debug_assert_eq!(kept.hex(), oid);
        Ok(())
    }

    /// The object's content, as a stream checked against its hash at the end, and its size.
    pub async fn get(&self, oid: &str) -> Result<(u64, ObjectStream), BlobError> {
        let hash = hash(oid)?;
        match &self.store {
            Store::Objects(objects) => {
                let (size, stream) = objects.stream(&hash, None).await?.ok_or(BlobError::NotFound)?;
                Ok((size, Box::pin(stream.map(|part| part.map_err(BlobError::from)))))
            }
            Store::Folder(_) => {
                let (size, reader) = self
                    .blocking(move |store| {
                        let Store::Folder(folder) = store else { unreachable!() };
                        let size = folder.size(&hash)?.ok_or(BlobError::NotFound)?;
                        Ok((size, folder.open(&hash)?.ok_or(BlobError::NotFound)?))
                    })
                    .await?;
                let (sender, mut receiver) = mpsc::channel::<Result<Bytes, BlobError>>(4);
                tokio::task::spawn_blocking(move || {
                    let mut reader = reader;
                    loop {
                        let mut part = vec![0; PART];
                        let read = match reader.read(&mut part) {
                            Ok(0) => return,
                            Ok(n) => n,
                            Err(error) => {
                                let _ = sender.blocking_send(Err(BlobError::Store(error.to_string())));
                                return;
                            }
                        };
                        part.truncate(read);
                        if sender.blocking_send(Ok(Bytes::from(part))).is_err() {
                            return;
                        }
                    }
                });
                let parts = futures_util::stream::poll_fn(move |context| receiver.poll_recv(context));
                Ok((size, Box::pin(parts)))
            }
        }
    }

    /// A URL that fetches the object for `valid`, without the server – if the store can sign one (S3) and links are
    /// on. It does not ask whether the object is there.
    pub fn download_url(&self, oid: &str, valid: Duration) -> Result<Option<String>, BlobError> {
        let hash = hash(oid)?;
        match &self.store {
            Store::Objects(objects) if self.links => Ok(objects.presign_get(&hash, valid)?),
            _ => Ok(None),
        }
    }

    /// A URL that sends the object `oid` of `size` bytes to the store for `valid`, without the server – if the store
    /// can sign one (S3), links are on and S3 takes it in one request (up to [`MAX_DIRECT_UPLOAD`]). The signature
    /// holds S3 to the SHA-256 `oid`: it keeps nothing else. Once sent, the object is in place; whether it is, and as
    /// large, a client tells the server through Git LFS's `verify`.
    pub fn upload_url(&self, oid: &str, size: u64, valid: Duration) -> Result<Option<UploadLink>, BlobError> {
        let hash = hash(oid)?;
        match &self.store {
            Store::Objects(objects) if self.links && size <= MAX_DIRECT_UPLOAD => {
                Ok(objects.presign_put(&hash, valid)?.map(|put| UploadLink { url: put.url, headers: put.headers }))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid_of(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn body(data: &'static [u8]) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Unpin {
        futures_util::stream::iter(data.chunks(3).map(|c| Ok(Bytes::from_static(c))).collect::<Vec<_>>())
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
        assert_eq!(blobs.download_url(&oid_of(b"x"), Duration::from_secs(60)).unwrap(), None);
        assert_eq!(blobs.upload_url(&oid_of(b"x"), 1, Duration::from_secs(60)).unwrap(), None);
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
        if let Store::Objects(objects) = &blobs.store {
            objects.remove_async(&hash(&oid).unwrap()).await.unwrap();
        }
        exercise(&blobs).await;
        // Signed links fetch the object, and send only what hashes to it.
        let url = blobs.download_url(&oid, Duration::from_secs(60)).unwrap().unwrap();
        assert!(url.contains("X-Amz-Signature"), "{url}");
        let link = blobs.upload_url(&oid, data.len() as u64, Duration::from_secs(60)).unwrap().unwrap();
        assert!(link.headers.iter().any(|(name, _)| name == "x-amz-checksum-sha256"), "{link:?}");
        assert_eq!(blobs.upload_url(&oid, MAX_DIRECT_UPLOAD + 1, Duration::from_secs(60)).unwrap(), None);
        let off = blobs.clone().with_links(false);
        assert_eq!(off.download_url(&oid, Duration::from_secs(60)).unwrap(), None);
    }
}
