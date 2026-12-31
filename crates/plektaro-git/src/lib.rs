// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Git repositories of plektaro: bare repositories under one folder, in the SHA-256 object format (imported
//! ones in the one they had), `<owner>/<name>.git`,
//! and the two services of Git's protocol – `upload-pack` (clone, fetch) and `receive-pack` (push).
//!
//! The protocol is spoken by the `git` program itself (`--stateless-rpc`), as Gitea and Forgejo do: it is the reference,
//! with protocol v2 and SHA-256. A native implementation – Tangled's knot-pack (MIT) is a candidate – can take its place
//! behind this crate later and be tested against it. It needs `git` [`GIT_MIN`] or newer – the newest release when this
//! was written, and checked when the repositories are opened.
//!
//! Nothing here checks who asks: that is the job of the caller.

pub mod backup;
pub mod browse;
pub mod convert;
pub mod import;
pub mod log;
pub mod merge;
mod output;

pub use output::Output;

use std::{
    io,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use kernoid_codec::deflate::{InflateError, gzip};
use plektaro_core::{Repo, name};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf},
    process::{ChildStdout, Command},
    sync::{Semaphore, oneshot},
};

/// The oldest `git` that plektaro works with (major, minor): 2.55, the newest release on 2026-12-19. plektaro is not
/// used yet, so it asks for the newest rather than test old ones; raise it with the releases.
pub const GIT_MIN: (u32, u32) = (2, 55);

/// The largest request of `upload-pack` that is read into memory to be unpacked from gzip – what a client wants and
/// has. A push is never compressed this way and is streamed.
pub const GZIP_MAX: usize = 64 << 20;

/// Why a repository could not be made or served.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// There is a repository with this name.
    #[error("the repository {0}/{1} exists")]
    Exists(String, String),
    /// There is no repository with this name.
    #[error("no repository {0}/{1}")]
    NotFound(String, String),
    /// A request that Git's protocol does not allow.
    #[error("not a valid request: {0}")]
    Invalid(&'static str),
    /// No `git`, or one older than [`GIT_MIN`].
    #[error("plektaro needs git {major}.{minor} or newer: {0}", major = GIT_MIN.0, minor = GIT_MIN.1)]
    OldGit(String),
    /// The repository refused a change – a work's rules, a conflict, a branch that moved; why.
    #[error("refused: {0}")]
    Refused(String),
    /// Too many ask for the same at once.
    #[error("the server is busy; try again in a moment")]
    Busy,
    /// More files than the server looks through for someone.
    #[error("more than {0} files and folders: clone the repository instead")]
    TooMany(usize),
    /// The `git` program failed.
    #[error("git failed: {0}")]
    Git(String),
    /// The disk or a pipe.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// One of the two services of Git's protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// Sends what a client asks for: clone and fetch.
    UploadPack,
    /// Takes what a client sends: push.
    ReceivePack,
}

impl Service {
    /// The service by its name in the protocol, `git-upload-pack` or `git-receive-pack`.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "git-upload-pack" => Some(Service::UploadPack),
            "git-receive-pack" => Some(Service::ReceivePack),
            _ => None,
        }
    }

    /// Its name in the protocol.
    pub fn name(self) -> &'static str {
        match self {
            Service::UploadPack => "git-upload-pack",
            Service::ReceivePack => "git-receive-pack",
        }
    }

    fn command(self) -> &'static str {
        &self.name()[4..]
    }
}

/// How many archives are made at once: each reads all the folders of its commit into memory first.
const ARCHIVES: usize = 8;

/// How long a clone, fetch or push over HTTP may take; then it is ended.
pub const TRANSFER: Duration = Duration::from_secs(6 * 3600);

/// What a service answers over HTTP, as it comes. Dropped, it ends a clone.
#[derive(Debug)]
pub struct Answer {
    stdout: ChildStdout,
    _read: oneshot::Sender<()>,
}

impl AsyncRead for Answer {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(context, buf)
    }
}

/// The repositories under one folder.
#[derive(Debug, Clone)]
pub struct Repositories {
    root: PathBuf,
    /// The program every push is checked by: `<program> hook pre-receive` (RFC 0001, 11), and whose `hook
    /// post-receive` writes what the server signs.
    hook: Option<PathBuf>,
    /// The server's key – a key of the works it hosts, if they added it – given to the hooks as
    /// `PLEKTARO_SERVER_KEY`.
    server_key: Option<PathBuf>,
    /// What else the hooks are told.
    hook_env: Vec<(&'static str, String)>,
    /// Places for the archives being made.
    archives: Arc<Semaphore>,
    /// The largest push that is taken, in bytes.
    push_max: Option<u64>,
}

impl Repositories {
    /// The repositories in `root`, which is made if it is missing, once `git` is found new enough.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, GitError> {
        let output = std::process::Command::new("git")
            .arg("--version")
            .output()
            .map_err(|error| GitError::OldGit(format!("git not found ({error})")))?;
        let found = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !version(&found).is_some_and(|v| v >= GIT_MIN) {
            return Err(GitError::OldGit(format!("found {found:?}")));
        }
        let root = root.into();
        std::fs::create_dir_all(&root)?;
        Ok(Repositories {
            root,
            hook: None,
            server_key: None,
            hook_env: Vec::new(),
            archives: Arc::new(Semaphore::new(ARCHIVES)),
            push_max: None,
        })
    }

    /// Lets `program` check every push – `<program> hook pre-receive`, run by git in the repository with the pushed
    /// objects in quarantine – and record it afterwards (`hook post-receive`); writes the hooks into every
    /// repository there is.
    pub fn with_hook(mut self, program: impl Into<PathBuf>) -> Result<Self, GitError> {
        self.hook = Some(program.into());
        for repo in self.list()? {
            self.install_hook(&self.path(&repo))?;
        }
        Ok(self)
    }

    /// As [`Repositories::with_hook`], for repositories made from now on only.
    pub fn with_hook_for_new(mut self, program: impl Into<PathBuf>) -> Self {
        self.hook = Some(program.into());
        self
    }

    /// Gives the hooks the server's key (a file with its seed).
    pub fn with_server_key(mut self, file: impl Into<PathBuf>) -> Self {
        // Absolute, as git runs the hooks in the repository's folder.
        let file = file.into();
        self.server_key = Some(std::path::absolute(&file).unwrap_or(file));
        self
    }

    /// Gives the hooks further variables.
    pub fn with_hook_env(mut self, env: Vec<(&'static str, String)>) -> Self {
        self.hook_env = env;
        self
    }

    /// Takes no push of more than `max` bytes, as they are sent; git refuses it and says why. Without one, any.
    pub fn with_push_max(mut self, max: Option<u64>) -> Self {
        self.push_max = max;
        self
    }

    /// The file of the server's key, if it has one.
    pub fn server_key(&self) -> Option<&Path> {
        self.server_key.as_deref()
    }

    fn install_hook(&self, path: &Path) -> Result<(), GitError> {
        let Some(program) = &self.hook else { return Ok(()) };
        let program = program.to_str().ok_or(GitError::Invalid("the program's path is not UTF-8"))?;
        let quoted = format!("'{}'", program.replace('\'', "'\\''"));
        let hooks = path.join("hooks");
        std::fs::create_dir_all(&hooks)?;
        for name in ["pre-receive", "post-receive"] {
            let script = format!(
                "#!/bin/sh\n# Written by plektaro: every push is checked against the work's rules (RFC 0001).\nexec {quoted} hook {name}\n"
            );
            let file = hooks.join(name);
            if std::fs::read_to_string(&file).is_ok_and(|there| there == script) {
                continue;
            }
            // Written beside it and renamed into place: a push never runs a hook half written – an empty one would
            // let it through unchecked – while another instance of the server on the same folder writes it too.
            let partial = hooks.join(format!(".{name}.{}", std::process::id()));
            let written = std::fs::write(&partial, script).and_then(|()| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755))?;
                }
                std::fs::rename(&partial, &file)
            });
            if let Err(error) = written {
                let _ = std::fs::remove_file(&partial);
                return Err(error.into());
            }
        }
        Ok(())
    }

    /// Where a repository is on disk.
    pub fn path(&self, repo: &Repo) -> PathBuf {
        self.root.join(&repo.owner).join(format!("{}.git", repo.name))
    }

    /// Makes an empty repository: bare, SHA-256, its first branch `main`.
    pub async fn create(&self, repo: &Repo) -> Result<(), GitError> {
        let path = self.path(repo);
        std::fs::create_dir_all(path.parent().expect("an owner's folder"))?;
        // Making the folder is the lock: of two at the same time, one fails here.
        std::fs::create_dir(&path).map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => GitError::Exists(repo.owner.clone(), repo.name.clone()),
            _ => error.into(),
        })?;
        let output = git()
            .args(["init", "--bare", "--quiet", "--object-format=sha256", "--initial-branch=main"])
            .arg(&path)
            .output()
            .await?;
        if !output.status.success() {
            let _ = std::fs::remove_dir(&path);
            return Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned()));
        }
        self.install_hook(&path)
    }

    /// Every repository, ordered by owner and name. Folders that are not repositories of plektaro are left out.
    pub fn list(&self) -> io::Result<Vec<Repo>> {
        let mut repos = Vec::new();
        for owner in std::fs::read_dir(&self.root)? {
            let owner = owner?;
            let Some(owner_name) = owner.file_name().to_str().and_then(|text| name(text).ok()) else { continue };
            if !owner.file_type()?.is_dir() {
                continue;
            }
            for entry in std::fs::read_dir(owner.path())? {
                let entry = entry?;
                let file = entry.file_name();
                let Some(repo) = file.to_str().and_then(|text| text.strip_suffix(".git")) else { continue };
                if let (true, Ok(repo)) = (entry.file_type()?.is_dir(), Repo::new(&owner_name, repo)) {
                    repos.push(repo);
                }
            }
        }
        repos.sort();
        Ok(repos)
    }

    /// The repository, if there is one.
    pub fn find(&self, repo: &Repo) -> Result<PathBuf, GitError> {
        let path = self.path(repo);
        match path.join("HEAD").is_file() {
            true => Ok(path),
            false => Err(GitError::NotFound(repo.owner.clone(), repo.name.clone())),
        }
    }

    /// What a service tells a client first over HTTP (`GET info/refs?service=…`): the references and capabilities.
    /// `protocol` is the client's `Git-Protocol` header, if any.
    pub async fn advertise(&self, repo: &Repo, service: Service, protocol: Option<&str>) -> Result<Vec<u8>, GitError> {
        let path = self.find(repo)?;
        let version2 = protocol.is_some_and(|p| p.split(':').any(|pair| pair == "version=2"));
        let output = service_command(service, &path, protocol, None, None)?.arg("--advertise-refs").output().await?;
        if !output.status.success() {
            return Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned()));
        }
        // Version 0 and 1 over HTTP begin with the service's name and a flush; version 2 does not (as http-backend).
        let mut body = Vec::new();
        if !version2 {
            body.extend(pkt_line(&format!("# service={}\n", service.name())));
            body.extend(b"0000");
        }
        body.extend(output.stdout);
        Ok(body)
    }

    /// Runs a service on a client's request (`POST git-upload-pack` or `git-receive-pack`) and gives its answer as it
    /// comes. `gzip` says the request is compressed (`Content-Encoding: gzip`); `pusher` is the account that pushes,
    /// for the hooks (`PLEKTARO_PUSHER`).
    #[allow(clippy::too_many_arguments, reason = "each is one part of the request")]
    pub async fn serve(
        &self,
        repo: &Repo,
        service: Service,
        protocol: Option<&str>,
        pusher: Option<&str>,
        mut request: impl AsyncRead + Send + Unpin + 'static,
        gzip: bool,
    ) -> Result<Answer, GitError> {
        let path = self.find(repo)?;
        // The operator may have brought the repository in while the server runs (`plektaro import`), without hooks.
        if service == Service::ReceivePack {
            self.install_hook(&path)?;
        }
        let request: Box<dyn AsyncRead + Send + Unpin> = match gzip {
            false => Box::new(request),
            true => {
                let mut compressed = Vec::new();
                (&mut request).take(GZIP_MAX as u64 + 1).read_to_end(&mut compressed).await?;
                if compressed.len() > GZIP_MAX {
                    return Err(GitError::Invalid("the compressed request is too large"));
                }
                let plain = gzip::inflate_at_most(&compressed, GZIP_MAX).map_err(|error| match error {
                    InflateError::TooLarge => GitError::Invalid("the request is too large"),
                    _ => GitError::Invalid("the request is not valid gzip"),
                })?;
                Box::new(io::Cursor::new(plain))
            }
        };
        let mut child = service_command(service, &path, protocol, Some(&self.hook_env(pusher)?), self.push_max)?
            .arg("--stateless-rpc")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().expect("a pipe");
        let stdout = child.stdout.take().expect("a pipe");
        // The request goes in while the answer comes out; git ends when its input ends. A clone also ends with whoever
        // reads it: counting its objects can take long, and git writes nothing meanwhile. A push goes to its end.
        let (read, mut gone) = oneshot::channel();
        tokio::spawn(async move {
            let mut request = request;
            let work = async {
                let _ = tokio::io::copy(&mut request, &mut stdin).await;
                let _ = stdin.shutdown().await;
                drop(stdin);
                let _ = child.wait().await;
            };
            tokio::select! {
                () = work => {}
                _ = &mut gone, if service == Service::UploadPack => {}
                () = tokio::time::sleep(TRANSFER) => {}
            }
            // `git` ends with `child`, which is dropped here (`kill_on_drop`).
        });
        Ok(Answer { stdout, _read: read })
    }

    /// A service for a client that speaks to it directly – over SSH, where `sshd` connects the client to the command's
    /// standard input and output. `protocol` is the client's `GIT_PROTOCOL`, if any.
    pub fn direct(
        &self,
        repo: &Repo,
        service: Service,
        protocol: Option<&str>,
        pusher: Option<&str>,
    ) -> Result<std::process::Command, GitError> {
        std_service_command(service, &self.find(repo)?, protocol, Some(&self.hook_env(pusher)?), self.push_max)
    }

    /// What the hooks of a push are told: the server's key and who pushes (an account's handle, checked) – or
    /// nothing, so that nothing from outside comes through.
    fn hook_env(&self, pusher: Option<&str>) -> Result<HookEnv, GitError> {
        let pusher = match pusher {
            Some(pusher) => Some(name(pusher).map_err(|_| GitError::Invalid("not a handle"))?),
            None => None,
        };
        Ok(HookEnv { push: push_id(), server_key: self.server_key.clone(), pusher, more: self.hook_env.clone() })
    }
}

/// What git wrote is on the disk before a ref names it, and so is the ref: by itself, git leaves single objects – a
/// small push – to the system, and a power cut soon after may leave a branch at a commit that is an empty file.
pub(crate) const DURABLE: [&str; 2] = ["-c", "core.fsync=objects,derived-metadata,reference"];

/// `git` without the configuration of the system or the user, which must not change how a server behaves.
fn git() -> Command {
    Command::from(std_git())
}

/// The `git` program, as everything here must start it: without the refs that replace one object by another
/// (`refs/replace/`). A commit is what its id says – to someone who may push some branch, such a ref would else be a way
/// to change what the server reads at a protected one, or in the log of a work.
pub fn program() -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    command
}

fn std_git() -> std::process::Command {
    let mut command = program();
    command
        .args(DURABLE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env_remove("GIT_DIR")
        .env_remove("GIT_PROTOCOL");
    command
}

/// What the hooks of a push are told.
#[derive(Debug, Clone)]
struct HookEnv {
    /// The push's own name, the same for both hooks (`PLEKTARO_PUSH`).
    push: String,
    server_key: Option<PathBuf>,
    pusher: Option<String>,
    more: Vec<(&'static str, String)>,
}

impl HookEnv {
    /// Tells `command`, and through it the hooks, this and nothing else.
    fn tell(&self, command: &mut std::process::Command) {
        command.env("PLEKTARO_PUSH", &self.push);
        if let Some(key) = &self.server_key {
            command.env("PLEKTARO_SERVER_KEY", key);
        }
        if let Some(pusher) = &self.pusher {
            command.env("PLEKTARO_PUSHER", pusher);
        }
        command.envs(self.more.iter().map(|(name, value)| (*name, value)));
    }
}

/// What the hooks are told; removed first, so that nothing of this program's own environment comes through.
const HOOK_VARIABLES: [&str; 4] = ["PLEKTARO_PUSH", "PLEKTARO_SERVER_KEY", "PLEKTARO_PUSHER", "PLEKTARO_PROPOSAL"];

/// A name no other push has: when it began – names sort by it –, the process and a count.
fn push_id() -> String {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{nanos:016x}-{:x}-{count:x}", std::process::id())
}

/// A service on a repository; pushes are checked (`receive.fsckObjects`) and no larger than `push_max`. `hooks`: what the
/// hooks are told.
fn service_command(
    service: Service,
    path: &Path,
    protocol: Option<&str>,
    hooks: Option<&HookEnv>,
    push_max: Option<u64>,
) -> Result<Command, GitError> {
    Ok(Command::from(std_service_command(service, path, protocol, hooks, push_max)?))
}

fn std_service_command(
    service: Service,
    path: &Path,
    protocol: Option<&str>,
    hooks: Option<&HookEnv>,
    push_max: Option<u64>,
) -> Result<std::process::Command, GitError> {
    let mut command = std_git();
    for name in HOOK_VARIABLES {
        command.env_remove(name);
    }
    if let Some(hooks) = hooks {
        hooks.tell(&mut command);
    }
    command.args(["-c", "receive.fsckObjects=true"]);
    if let Some(max) = push_max {
        // To git, 0 is no limit.
        command.arg("-c").arg(format!("receive.maxInputSize={}", max.max(1)));
    }
    command.arg(service.command()).arg(path);
    if let Some(protocol) = protocol {
        // Passed on to git as GIT_PROTOCOL, so only what the protocol knows: `key=value` pairs separated by colons.
        let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '=' | ':' | '-' | '_' | '.');
        if protocol.len() > 256 || !protocol.chars().all(allowed) {
            return Err(GitError::Invalid("the Git-Protocol header"));
        }
        command.env("GIT_PROTOCOL", protocol);
    }
    Ok(command)
}

/// Major and minor version from `git --version`, such as `git version 2.55.0` or `git version 2.54.0 (Apple Git-157)`.
fn version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.strip_prefix("git version ")?.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// One line of Git's packet format.
fn pkt_line(text: &str) -> Vec<u8> {
    let mut line = format!("{:04x}", text.len() + 4).into_bytes();
    line.extend(text.as_bytes());
    line
}

#[cfg(test)]
mod tests;
