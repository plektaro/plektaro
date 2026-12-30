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
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use kernoid_blob::{Blobs as _, FolderBlobs, ObjectBlobs, S3Config, put_stream_verified};
use kernoid_core::Sha256Hash;
use tokio::sync::Semaphore;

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
        use kernoid_blob::BlobError as Kept;
        match error {
            Kept::Mismatch { .. } | Kept::TooLarge(_) => BlobError::Mismatch(error.to_string()),
            Kept::NotFound => BlobError::NotFound,
            error => BlobError::Store(error.to_string()),
        }
    }
}

/// The objects of Git LFS, below this prefix of the store.
const PREFIX: &str = "lfs";
/// The results of jobs, each job's below its id.
const RESULTS: &str = "results";
/// The files of releases, each release's below its id.
const RELEASES: &str = "releases";

/// The size of the parts an object is read in from a folder.
const PART: usize = 1 << 20;

/// The content of an object, as it is read.
pub type ObjectStream = Pin<Box<dyn Stream<Item = Result<Bytes, BlobError>> + Send>>;

#[derive(Debug, Clone)]
enum Store {
    /// The store, and the folder it is in.
    Folder(FolderBlobs, PathBuf),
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
    /// Places for what is being written: each holds a thread until it is there.
    writing: Arc<Semaphore>,
}

/// How many objects are written at once; more wait for their turn.
const WRITING: usize = 64;

/// How long a sender may send nothing.
const IDLE: Duration = Duration::from_secs(60);

/// What a client sends, until it sends nothing for a minute: then it ends with an error, so that no one keeps a place
/// others wait for.
pub fn while_sent<S, E>(body: S) -> Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>
where
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    E: std::fmt::Display,
{
    sent_within(body, IDLE)
}

fn sent_within<S, E>(body: S, idle: Duration) -> Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>
where
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    E: std::fmt::Display,
{
    Box::pin(futures_util::stream::unfold(Some(body), move |body| async move {
        let mut body = body?;
        match tokio::time::timeout(idle, body.next()).await {
            Ok(None) => None,
            Ok(Some(Ok(part))) => Some((Ok(part), Some(body))),
            Ok(Some(Err(error))) => Some((Err(std::io::Error::other(error.to_string())), None)),
            Err(_) => Some((Err(std::io::Error::other("nothing came for a while")), None)),
        }
    }))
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

/// An environment variable, if it is set and not empty.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Where the S3 bucket of `url` (`s3://bucket/prefix`) is and how to reach it, from the environment.
fn s3_config(url: &str, below: &str) -> Result<(S3Config, String), BlobError> {
    let rest = url.strip_prefix("s3://").expect("an s3:// URL");
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    if bucket.is_empty() {
        return Err(BlobError::Store(format!("no bucket in {url}")));
    }
    let need = |name: &str| env(name).ok_or_else(|| BlobError::Store(format!("{name} is not set")));
    let region = env("AWS_REGION").or_else(|| env("AWS_DEFAULT_REGION")).unwrap_or_else(|| "us-east-1".into());
    let mut config = S3Config::new(bucket, region, need("AWS_ACCESS_KEY_ID")?, need("AWS_SECRET_ACCESS_KEY")?);
    config.endpoint = env("AWS_ENDPOINT_URL").or_else(|| env("AWS_ENDPOINT"));
    config.allow_http = env("AWS_ALLOW_HTTP").is_some_and(|value| value == "true" || value == "1");
    let prefix = prefix.trim_matches('/');
    let prefix = if prefix.is_empty() { below.to_owned() } else { format!("{prefix}/{below}") };
    Ok((config, prefix))
}

impl Blobs {
    /// The store of a server with the folder `data`: S3 at `url` (`s3://bucket/prefix`, with credentials, region and
    /// endpoint from the environment: `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`, `AWS_ENDPOINT_URL`
    /// or `AWS_ENDPOINT`, `AWS_ALLOW_HTTP`), otherwise the folder `.plektaro/blobs` in it. S3 must be opened within the
    /// program's runtime, whose threads it uses.
    pub fn open(data: &Path, url: Option<&str>) -> Result<Self, BlobError> {
        Self::open_below(data, url, PREFIX)
    }

    /// The store of the results of jobs, beside that of [`Self::open`]: `.plektaro/blobs/results` in the folder.
    pub fn open_results(data: &Path, url: Option<&str>) -> Result<Self, BlobError> {
        Self::open_below(data, url, RESULTS)
    }

    /// The store of the files of releases, beside that of [`Self::open`]: `.plektaro/blobs/releases` in the folder.
    pub fn open_releases(data: &Path, url: Option<&str>) -> Result<Self, BlobError> {
        Self::open_below(data, url, RELEASES)
    }

    fn open_below(data: &Path, url: Option<&str>, below: &str) -> Result<Self, BlobError> {
        let store = match url {
            Some(url) if url.starts_with("s3://") => {
                let (config, prefix) = s3_config(url, below)?;
                let objects = kernoid_blob::objects::s3::S3Objects::new(&config)
                    .map_err(|error| BlobError::Store(error.to_string()))?;
                let handle = tokio::runtime::Handle::try_current()
                    .map_err(|_| BlobError::Store("S3 needs the program's runtime".into()))?;
                Store::Objects(ObjectBlobs::with_handle(Arc::new(objects), &prefix, handle))
            }
            Some(other) => return Err(BlobError::Store(format!("only s3:// URLs – without one, a folder: {other}"))),
            None => {
                let folder = data.join(".plektaro").join("blobs").join(below);
                Store::Folder(FolderBlobs::open(&folder)?, folder)
            }
        };
        Ok(Blobs { store, max_size: None, links: true, writing: Arc::new(Semaphore::new(WRITING)) })
    }

    /// The part of the store below `name`: what is kept there is apart from the rest, and goes with [`Self::clear`].
    pub fn part(&self, name: &str) -> Result<Self, BlobError> {
        let store = match &self.store {
            Store::Folder(_, folder) => {
                let folder = folder.join(name);
                Store::Folder(FolderBlobs::open(&folder)?, folder)
            }
            Store::Objects(objects) => {
                Store::Objects(objects.with_prefix(&format!("{}/{name}", objects.prefix().trim_end_matches('/'))))
            }
        };
        Ok(Blobs { store, ..self.clone() })
    }

    /// Removes everything in this store.
    pub async fn clear(&self) -> Result<(), BlobError> {
        use kernoid_blob::Blobs as _;
        self.blocking(|store| match store {
            Store::Folder(_, folder) => match std::fs::remove_dir_all(&folder) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(BlobError::Store(format!("{}: {error}", folder.display())))
                }
                _ => Ok(()),
            },
            Store::Objects(objects) => {
                for hash in objects.list()? {
                    objects.remove(&hash)?;
                }
                Ok(())
            }
        })
        .await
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
            Store::Folder(..) => {
                self.blocking(move |store| match store {
                    Store::Folder(folder, _) => Ok(folder.size(&hash)?),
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
        S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
        E: std::fmt::Display,
    {
        let hash = hash(oid)?;
        if let Some(max) = self.max_size
            && size > max
        {
            return Err(BlobError::TooLarge(max));
        }
        let store: Arc<dyn kernoid_blob::Blobs> = match &self.store {
            Store::Folder(folder, _) => Arc::new(folder.clone()),
            Store::Objects(objects) => Arc::new(objects.clone()),
        };
        let _place = self.writing.acquire().await.expect("never closed");
        Ok(put_stream_verified(store, &hash, size, while_sent(body)).await?)
    }

    /// The object's content, as a stream checked against its hash at the end, and its size.
    pub async fn get(&self, oid: &str) -> Result<(u64, ObjectStream), BlobError> {
        let hash = hash(oid)?;
        match &self.store {
            Store::Objects(objects) => {
                let (size, stream) = objects.stream(&hash, None).await?.ok_or(BlobError::NotFound)?;
                Ok((size, Box::pin(stream.map(|part| part.map_err(BlobError::from)))))
            }
            Store::Folder(..) => {
                let (size, reader) = self
                    .blocking(move |store| {
                        let Store::Folder(folder, _) = store else { unreachable!() };
                        let size = folder.size(&hash)?.ok_or(BlobError::NotFound)?;
                        Ok((size, folder.open(&hash)?.ok_or(BlobError::NotFound)?))
                    })
                    .await?;
                // A thread for each part and none in between: who reads slowly, or not at all, holds none.
                let parts = futures_util::stream::unfold(Some(reader), |reader| async move {
                    let mut reader = reader?;
                    let read = tokio::task::spawn_blocking(move || {
                        let mut part = vec![0; PART];
                        reader.read(&mut part).map(|read| {
                            part.truncate(read);
                            (Bytes::from(part), reader)
                        })
                    });
                    match read.await.map_err(std::io::Error::other).flatten() {
                        Ok((part, _)) if part.is_empty() => None,
                        Ok((part, reader)) => Some((Ok(part), Some(reader))),
                        Err(error) => Some((Err(BlobError::Store(error.to_string())), None)),
                    }
                });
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
    use sha2::{Digest, Sha256};

    fn oid_of(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn body(data: &'static [u8]) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Unpin {
        futures_util::stream::iter(data.chunks(3).map(|c| Ok(Bytes::from_static(c))).collect::<Vec<_>>())
    }

    /// As many slow readers as the runtime has threads for blocking work take none of them.
    #[test]
    fn slow_readers_hold_no_thread() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(2).build();
        runtime.unwrap().block_on(async {
            let root = std::env::temp_dir().join(format!("plektaro-slow-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let blobs = Blobs::open(&root, None).unwrap();
            let data: &'static [u8] = vec![7; 8 * PART].leak();
            let oid = oid_of(data);
            let whole = futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(data))]);
            blobs.put_verified(&oid, data.len() as u64, whole).await.unwrap();
            let mut readers = Vec::new();
            for _ in 0..3 {
                let get = tokio::time::timeout(Duration::from_secs(20), blobs.get(&oid));
                let (_, mut stream) = get.await.expect("a thread is free").unwrap();
                stream.next().await.unwrap().unwrap();
                readers.push(stream);
            }
            let _ = std::fs::remove_dir_all(&root);
        });
    }

    #[tokio::test]
    async fn a_sender_who_stops_is_not_waited_for() {
        let silent = Box::pin(body(b"abc").chain(futures_util::stream::pending()));
        let parts: Vec<_> = sent_within(silent, Duration::from_millis(100)).collect().await;
        assert!(parts.len() == 2 && parts[0].is_ok() && parts[1].is_err(), "{parts:?}");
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
        // A part is apart: the same content there goes without the other.
        let part = blobs.part("job").unwrap();
        assert_eq!(part.size(&oid).await.unwrap(), None);
        part.put_verified(&oid, data.len() as u64, body(data)).await.unwrap();
        assert_eq!(part.size(&oid).await.unwrap(), Some(data.len() as u64));
        part.clear().await.unwrap();
        part.clear().await.unwrap();
        assert_eq!(blobs.part("job").unwrap().size(&oid).await.unwrap(), None);
        blobs.part("job").unwrap().clear().await.unwrap();
        assert_eq!(blobs.size(&oid).await.unwrap(), Some(data.len() as u64));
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
