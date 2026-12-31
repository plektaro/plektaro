// SPDX-License-Identifier: AGPL-3.0-or-later
//! A clone and the plektaro server it came from, for the command line: which server and repository a Git remote names,
//! the token to talk to its API with, and signing on top of the work's log.
//!
//! A remote is easily made to name any server. So the token comes from what git keeps for that very host, and one from
//! the environment is sent only to a server that is named there, too.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use kernoid_http::{Body, Client, Method, RequestBuilder, Response, Url};
use plektaro_core::Repo;
use plektaro_core::{events::Payload, log::Device, verify::Verifier};
use plektaro_git::GitError;
use serde::{Deserialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    AppError,
    deploy::{commit_id, git},
    work::{LocalWork, merge_remote_log, sign_record},
};

/// The most bytes taken of one answer.
const LARGEST_ANSWER: usize = 256 << 20;

fn wrong(text: impl Into<String>) -> AppError {
    AppError::Work(text.into())
}

/// Text from a server, to show in a terminal: without the control characters that would move its cursor, set its title
/// or turn the direction of writing.
pub fn printable(text: &str) -> String {
    let harmful = |c: char| {
        (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.chars().filter(|c| !harmful(*c)).collect()
}

/// The day of a time in seconds since 1970, in UTC.
pub fn day(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds).map(|at| at.strftime("%Y-%m-%d").to_string()).unwrap_or_default()
}

/// What a remote's address says: the server, the repository, and a password in it.
#[derive(Debug, PartialEq, Eq)]
struct Address {
    server: Url,
    repo: Repo,
    user: Option<String>,
    password: Option<String>,
}

impl Address {
    /// Of `https://host/owner/name.git`, `ssh://git@host/owner/name.git` or `git@host:owner/name.git` – over SSH, the
    /// server is taken to be at https://host.
    fn parse(text: &str) -> Result<Self, AppError> {
        let unknown = || wrong("the remote is not a repository on a plektaro server");
        let url = match (text.contains("://"), text.split_once(':')) {
            (true, _) => Url::parse(text),
            (false, Some((host, path))) if !host.contains('/') => Url::parse(&format!("ssh://{host}/{path}")),
            _ => return Err(unknown()),
        };
        let url = url.map_err(|_| unknown())?;
        let segments: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
        let [before @ .., owner, name] = segments.as_slice() else { return Err(unknown()) };
        let repo = Repo::new(owner, name.strip_suffix(".git").unwrap_or(name)).map_err(|_| unknown())?;
        let host = url.host_str().ok_or_else(unknown)?;
        let (server, user, password) = match url.scheme() {
            "http" | "https" => {
                let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
                let path: String = before.iter().map(|s| format!("{s}/")).collect();
                let user = Some(url.username()).filter(|u| !u.is_empty()).map(percent);
                (format!("{}://{host}{port}/{path}", url.scheme()), user, url.password().map(percent))
            }
            "ssh" => (format!("https://{host}/"), None, None),
            _ => return Err(unknown()),
        };
        Ok(Address { server: Url::parse(&server).map_err(|_| unknown())?, repo, user, password })
    }
}

/// Undoes percent-encoding.
fn percent(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes.get(at + 1..at + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[at], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                at += 3;
            }
            (byte, _) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encodes a text as one part of a path.
pub fn segment(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~');
    text.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What git keeps as the password for a server – from its credential helpers, without asking anyone.
fn kept_password(repo: &Path, server: &Url, user: Option<&str>) -> Option<String> {
    let port = server.port().map(|p| format!(":{p}")).unwrap_or_default();
    let mut asked = format!("protocol={}\nhost={}{port}\n", server.scheme(), server.host_str()?);
    if let Some(user) = user.filter(|u| !u.contains(['\n', '\r', '\0'])) {
        asked += &format!("username={user}\n");
    }
    let mut child = git(repo)
        .args(["-c", "credential.interactive=false", "credential", "fill"])
        // Set and empty: no program is asked instead of the terminal.
        .env("GIT_ASKPASS", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(format!("{asked}\n").as_bytes()).ok()?;
    let output = child.wait_with_output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    text.lines().find_map(|line| line.strip_prefix("password=")).filter(|p| !p.is_empty()).map(str::to_owned)
}

/// Where the server is and what to say to it, if not what the remote and git say.
#[derive(Clone, Default)]
pub struct Access {
    /// The server's address.
    pub server: Option<String>,
    /// A token for it; taken only together with `server`.
    pub token: Option<String>,
}

impl std::fmt::Debug for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Access").field("server", &self.server).finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Problem {
    error: String,
}

#[derive(Deserialize)]
struct ServerSays {
    accounts: bool,
}

#[derive(Deserialize)]
struct UserSays {
    handle: String,
}

#[derive(Deserialize)]
struct WorkSays {
    id: Option<String>,
    records: Vec<String>,
}

/// A clone and the repository on a plektaro server it belongs to.
pub struct Remote {
    clone: PathBuf,
    remote: String,
    server: Url,
    repo: Repo,
    token: Option<String>,
    client: Client,
    /// For files, which take as long as they take while bytes move.
    files: Client,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote").field("repo", &self.repo).finish_non_exhaustive()
    }
}

impl Remote {
    /// The server and repository of the remote `remote` of `clone`.
    pub fn open(clone: impl Into<PathBuf>, remote: &str, access: Access) -> Result<Self, AppError> {
        let clone = clone.into();
        let output = git(&clone).args(["remote", "get-url", "--", remote]).output().map_err(GitError::from)?;
        if !output.status.success() {
            return Err(GitError::Git(String::from_utf8_lossy(&output.stderr).trim().to_owned()).into());
        }
        let mut address = Address::parse(String::from_utf8_lossy(&output.stdout).trim())?;
        let mut token = None;
        if let Some(server) = &access.server {
            let bad = || wrong("the server's address is https://<host>");
            let server = Url::parse(&format!("{}/", server.trim_end_matches('/'))).map_err(|_| bad())?;
            if !matches!(server.scheme(), "http" | "https") || server.host_str().is_none() {
                return Err(bad());
            }
            // The password in the remote's address is for the remote's server.
            if server.origin() != address.server.origin() {
                (address.user, address.password) = (None, None);
            }
            address.server = server;
            token = access.token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        }
        let server = address.server;
        let near = match server.host() {
            Some(kernoid_http::url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(kernoid_http::url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(kernoid_http::url::Host::Domain(name)) => name == "localhost",
            None => false,
        };
        if server.scheme() == "http" && !near {
            return Err(wrong("plain HTTP only to a server on this machine: others could read the token"));
        }
        let token = token.or(address.password).or_else(|| kept_password(&clone, &server, address.user.as_deref()));
        let client = || Client::builder().user_agent("plektaro").connect_timeout(Duration::from_secs(20));
        let files = client().read_timeout(Duration::from_secs(600)).build().map_err(|e| wrong(e.to_string()))?;
        let client = client().timeout(Duration::from_secs(120)).build().map_err(|e| wrong(e.to_string()))?;
        Ok(Remote { clone, remote: remote.to_owned(), server, repo: address.repo, token, client, files })
    }

    /// The repository, `<owner>/<name>`.
    pub fn name(&self) -> String {
        format!("{}/{}", self.repo.owner, self.repo.name)
    }

    /// The page of the web app at `path` of the repository.
    pub fn page(&self, path: &str) -> String {
        format!("{}{}/{path}", self.server, self.name())
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<&serde_json::Value>,
    ) -> Result<T, AppError> {
        let mut url = self.server.join(&format!("api/v1/{path}")).map_err(|e| wrong(e.to_string()))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let method = Method::new(method).ok_or_else(|| wrong("not a method"))?;
        let mut request = self.client.request(method, url);
        if let Some(body) = body {
            request = request.header("content-type", "application/json").body(body.to_string());
        }
        self.read(self.answer(request).await?).await
    }

    fn host(&self) -> &str {
        self.server.host_str().unwrap_or_default()
    }

    fn failed(&self, error: kernoid_http::Error) -> AppError {
        wrong(format!("{}: {error}", self.host()))
    }

    /// Sends a request with the token: the answer, if it is what was asked for, or what the server says is wrong.
    async fn answer(&self, mut request: RequestBuilder) -> Result<Response, AppError> {
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let host = self.host();
        let answer = request.send().await.map_err(|e| self.failed(e))?;
        let status = answer.status();
        if status.is_success() {
            return Ok(answer);
        }
        let bytes = answer.bytes(LARGEST_ANSWER).await.map_err(|e| self.failed(e))?;
        let said = serde_json::from_slice::<Problem>(&bytes).map(|p| printable(&p.error));
        let said = said.unwrap_or_else(|_| status.to_string());
        Err(wrong(match (status.as_u16(), &self.token) {
            (401, None) => format!(
                "{said} – no token for {host}: git has none (git credential approve), nor do PLEKTARO_SERVER and \
                 PLEKTARO_TOKEN"
            ),
            (401, Some(_)) => format!("{said} – {host} does not take the token"),
            (404, None) => format!("{said} – or it is private: there is no token for {host}"),
            _ => said,
        }))
    }

    /// Reads an answer in JSON; an empty one is `null`.
    async fn read<T: DeserializeOwned>(&self, answer: Response) -> Result<T, AppError> {
        let bytes = answer.bytes(LARGEST_ANSWER).await.map_err(|e| self.failed(e))?;
        let bytes: &[u8] = if bytes.is_empty() { b"null" } else { &bytes };
        serde_json::from_slice(bytes).map_err(|_| wrong(format!("{} does not answer as plektaro does", self.host())))
    }

    /// The API at `path` below the repository.
    fn below(&self, path: &str) -> Result<Url, AppError> {
        self.server.join(&format!("api/v1/repos/{}/{path}", self.name())).map_err(|e| wrong(e.to_string()))
    }

    /// Sends a file to `path` below the repository (`PUT`, with its SHA-256 as `sha256`), however large it is.
    pub async fn send_file<T: DeserializeOwned>(&self, path: &str, file: &Path) -> Result<T, AppError> {
        let failed = |e: std::io::Error| wrong(format!("{}: {e}", file.display()));
        let mut content = tokio::fs::File::open(file).await.map_err(failed)?;
        let (mut hash, mut size, mut part) = (Sha256::new(), 0u64, vec![0; 1 << 20]);
        loop {
            match content.read(&mut part).await.map_err(failed)? {
                0 => break,
                read => {
                    hash.update(&part[..read]);
                    size += read as u64;
                }
            }
        }
        let content = tokio::fs::File::open(file).await.map_err(failed)?;
        let mut url = self.below(path)?;
        url.query_pairs_mut().append_pair("sha256", &hex(hash));
        // If the file grew meanwhile, what is sent is not what was announced, and the server keeps nothing.
        let request = self.files.put(url).header("content-type", "application/octet-stream");
        self.read(self.answer(request.body(Body::reader(content.take(size), Some(size)))).await?).await
    }

    /// Fetches the file at `path` below the repository into the new file `to`. It is there only if it is whole, with
    /// the SHA-256 `sha256`.
    pub async fn fetch_file(&self, path: &str, sha256: &str, to: &Path) -> Result<(), AppError> {
        let failed = |e: std::io::Error| wrong(format!("{}: {e}", to.display()));
        if to.exists() {
            return Err(wrong(format!("{} is there already", to.display())));
        }
        let mut answer = self.answer(self.files.get(self.below(path)?)).await?;
        let mut name = to.as_os_str().to_owned();
        name.push(format!(".{}.partial", std::process::id()));
        let partial = PathBuf::from(name);
        let fetched = async {
            let mut file = tokio::fs::File::create_new(&partial).await.map_err(failed)?;
            let mut hash = Sha256::new();
            while let Some(part) = answer.chunk().await.map_err(|e| self.failed(e))? {
                hash.update(&part);
                file.write_all(&part).await.map_err(failed)?;
            }
            file.sync_all().await.map_err(failed)?;
            match hex(hash) == sha256 {
                true => std::fs::rename(&partial, to).map_err(failed),
                false => Err(wrong(format!("{} is not the file the release names", to.display()))),
            }
        };
        let fetched = fetched.await;
        if fetched.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        fetched
    }

    /// Asks the API at `path` below the repository.
    pub async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T, AppError> {
        self.ask("GET", &format!("repos/{}/{path}", self.name()), query, None).await
    }

    /// Sends `body` to the API at `path` below the repository.
    pub async fn send<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<T, AppError> {
        self.ask(method, &format!("repos/{}/{path}", self.name()), &[], Some(body)).await
    }

    /// Whether the repository has a work.
    pub async fn has_work(&self) -> Result<bool, AppError> {
        Ok(self.get::<WorkSays>("work", &[]).await?.id.is_some())
    }

    /// The work's log, the server's merged into this clone's: what is in it is signed, whatever the server says.
    pub fn work(&self) -> Result<LocalWork, AppError> {
        merge_remote_log(&self.clone, &self.remote)?;
        LocalWork::open(&self.clone)
    }

    /// Signs `payload` with this device's key on top of the work's log, for the server to add: nothing is written here.
    /// The log is the server's, merged into this clone's – which finds one that was set back. Refused if the key is not
    /// the caller's, or if `check` does not agree with what the signed log says.
    pub async fn sign(
        &self,
        device: &mut Device,
        payload: &Payload,
        check: impl Fn(&Verifier) -> Result<(), String>,
    ) -> Result<String, AppError> {
        let ours = self.work()?;
        let theirs = self.get::<WorkSays>("work", &[]).await?.records;
        let theirs: std::collections::HashSet<&str> = theirs.iter().map(String::as_str).collect();
        // Signed on top of events the server lacks, it would not be taken; next to them, it would split the key's chain.
        if ours.records().iter().any(|record| !theirs.contains(record.as_str())) {
            return Err(wrong(format!(
                "this clone's log has events the server lacks – first: git push {} refs/plektaro/log:refs/plektaro/log",
                self.remote
            )));
        }
        let (record, signer) = sign_record(&ours, device, payload, check)?;
        if self.ask::<ServerSays>("GET", "server", &[], None).await?.accounts {
            let caller = self.ask::<UserSays>("GET", "user", &[], None).await?.handle;
            if caller != signer {
                return Err(wrong(format!("this device's key is {signer}'s in the work, but you are {caller} there")));
            }
        }
        Ok(record)
    }

    /// The commit `revision` names in this clone, as a full id.
    pub fn commit(&self, revision: &str) -> Result<String, AppError> {
        commit_id(&self.clone, revision).map(|id| id.trim_start_matches("git:").to_owned())
    }

    /// The branch that is checked out.
    pub fn branch(&self) -> Result<String, AppError> {
        let output =
            git(&self.clone).args(["symbolic-ref", "--quiet", "--short", "HEAD"]).output().map_err(GitError::from)?;
        match output.status.success() {
            true => Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
            false => Err(wrong("no branch is checked out: name one")),
        }
    }

    fn run(&self, mut command: Command) -> Result<(), AppError> {
        match command.status().map_err(GitError::from)?.success() {
            true => Ok(()),
            false => Err(wrong("git did not do it")),
        }
    }

    /// Fetches what `branches` have, unless this clone has all of `commits` already.
    pub fn fetch(&self, branches: &[&str], commits: &[&str]) -> Result<(), AppError> {
        let lacking = || commits.iter().find(|c| !full_id(c) || self.commit(c).is_err());
        if lacking().is_none() {
            return Ok(());
        }
        let mut command = git(&self.clone);
        command.args(["fetch", "--quiet", "--no-tags", &self.remote]);
        command.args(branches.iter().map(|b| format!("refs/heads/{b}")));
        self.run(command)?;
        match lacking() {
            None => Ok(()),
            Some(commit) => Err(wrong(format!("the branches do not have the commit {}", printable(commit)))),
        }
    }

    /// Checks out `commit` itself, no branch: nothing of this clone's branches changes.
    pub fn check_out(&self, commit: &str) -> Result<(), AppError> {
        let mut command = git(&self.clone);
        command.args(["switch", "--quiet", "--detach", &self.commit(commit)?]);
        self.run(command)
    }

    /// Shows what `head` changed since it left `base`, as `git diff` does.
    pub fn show_diff(&self, base: &str, head: &str) -> Result<(), AppError> {
        let mut command = git(&self.clone);
        command.args(["diff", &format!("{}...{}", self.commit(base)?, self.commit(head)?)]);
        self.run(command)
    }
}

/// Whether `text` is a commit's full id.
fn full_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_names_its_server_and_repository() {
        let of = |text: &str| {
            Address::parse(text)
                .map(|a| (a.server.to_string(), format!("{}/{}", a.repo.owner, a.repo.name), a.password))
        };
        let is = |server: &str, password: Option<&str>| {
            Some((server.to_owned(), "ada/notes".to_owned(), password.map(str::to_owned)))
        };
        assert_eq!(of("https://code.example.org/ada/notes.git").ok(), is("https://code.example.org/", None));
        assert_eq!(of("https://example.org:8443/code/ada/notes").ok(), is("https://example.org:8443/code/", None));
        assert_eq!(of("http://ada:p%40ss@127.0.0.1:1/ada/notes.git").ok(), is("http://127.0.0.1:1/", Some("p@ss")));
        assert_eq!(of("git@code.example.org:ada/notes.git").ok(), is("https://code.example.org/", None));
        assert_eq!(of("ssh://git@code.example.org:2222/ada/notes.git").ok(), is("https://code.example.org/", None));
        for wrong in ["/srv/ada/notes.git", "../notes", "file:///srv/ada/notes.git", "https://example.org/notes", ""] {
            assert!(of(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_tag_is_one_part_of_a_path() {
        assert_eq!(segment("web/v1.0+a"), "web%2Fv1.0%2Ba");
    }

    #[test]
    fn what_a_server_says_does_not_steer_the_terminal() {
        assert_eq!(printable("a\u{1b}[2J\u{7}b\r\n\tc\u{202e}d\u{9b}"), "a[2Jb\n\tcd");
    }
}
