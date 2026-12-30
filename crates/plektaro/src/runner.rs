// SPDX-License-Identifier: AGPL-3.0-or-later
//! The runner (RFC 0002, 5 and 6): claims jobs and runs them through `kernoid-runner`, and gives those that run on the
//! machine itself what is this machine's: its variables, and a folder that outlives the job – its cache. It also fetches the
//! results of other jobs a job is handed (section 7), and checks them, before the job starts.

use std::{
    collections::{BTreeMap, HashSet},
    fs::{File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use kernoid_runner::{
    Client, Config, RunnerJob,
    client::{Beat, Finish},
    exec,
};
use kernoid_runtime::{
    ensure,
    error::{Context, Result},
    format_err,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

/// What only the server or the runner says, and what no job may have.
const TAKEN: [&str; 4] = ["PLEKTARO_CACHE", "PLEKTARO_CACHE_NAME", "PLEKTARO_RESULTS", "PLEKTARO_RUNNER_TOKEN"];
/// More caches of one name than jobs run at the same time.
const SLOTS: usize = 256;

/// The runner's variables: `NAME=VALUE`, or `NAME` with the value it has here.
pub fn variables(given: &[String]) -> Result<BTreeMap<String, String>> {
    let mut variables = BTreeMap::new();
    for given in given {
        let (name, value) = match given.split_once('=') {
            Some((name, value)) => (name, value.to_owned()),
            None => (given.as_str(), std::env::var(given).with_context(|| format!("--env {given}"))?),
        };
        let start = name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
        let named = start && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        ensure!(named && !TAKEN.contains(&name), "--env: {name:?} may not name a job's variable");
        variables.insert(name.to_owned(), value);
    }
    Ok(variables)
}

/// What jobs that run on the machine itself get from it.
#[derive(Debug)]
pub struct Machine {
    pub variables: BTreeMap<String, String>,
    /// None if this runner keeps none.
    pub caches: Option<Caches>,
    pub fetcher: Fetcher,
}

impl Machine {
    /// Adds the machine's variables to a job – the job's own and the server's win – and its cache, held until the value
    /// is dropped. A container has its own: it sees neither.
    fn equip(&self, job: &mut RunnerJob) -> Option<Cache> {
        let env = job.payload.get_mut("env").and_then(|env| env.as_object_mut()).filter(|_| job.kind == "process")?;
        for (name, value) in &self.variables {
            env.entry(name).or_insert_with(|| value.as_str().into());
        }
        let of = |name: &str| env.get(name).and_then(|value| value.as_str()).unwrap_or_default();
        let (repository, environment, name) =
            (of("PLEKTARO_REPOSITORY"), of("PLEKTARO_ENVIRONMENT"), of("PLEKTARO_CACHE_NAME"));
        if name.is_empty() {
            return None;
        }
        // Without one the job runs all the same, from nothing.
        let cache = match self.caches.as_ref()?.take(repository, environment, name) {
            Ok(cache) => cache,
            Err(error) => {
                eprintln!("no cache {name} for a job of {repository}: {error}");
                return None;
            }
        };
        let path = cache.path.to_str()?.to_owned();
        env.insert("PLEKTARO_CACHE".into(), path.into());
        Some(cache)
    }
}

/// What the server hands a job of other jobs' results, beside what kernoid's protocol has.
#[derive(Deserialize)]
struct Inputs {
    /// Opens these files, while the job runs.
    token: String,
    files: Vec<InputFile>,
}

#[derive(Debug, Deserialize)]
struct InputFile {
    job: String,
    name: String,
    sha256: String,
    size: u64,
}

/// Why a job did not get its files.
#[derive(Debug)]
enum NoInputs {
    /// Another attempt may.
    Again(String),
    /// They are not what the server says.
    Wrong(String),
}

/// A folder that goes with the value.
#[derive(Debug)]
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        if let Err(error) = remove(&self.0)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("removing {}: {error}", self.0.display());
        }
    }
}

/// Fetches results from the server.
#[derive(Debug)]
pub struct Fetcher {
    client: kernoid_http::Client,
    /// Where the server's routes for runners are.
    base: String,
}

impl Fetcher {
    pub fn new(base: &str) -> Result<Self> {
        let client = kernoid_http::Client::builder()
            .user_agent("plektaro")
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(90))
            .build()
            .map_err(|error| format_err!("{error}"))?;
        Ok(Fetcher { client, base: base.to_owned() })
    }

    /// Fetches the files into `folder`, each as `<job>/<name>`.
    async fn fetch(&self, inputs: &Inputs, folder: &Path) -> std::result::Result<(), NoInputs> {
        // Names of the server's, but a path is made of them.
        let plain = |name: &str| {
            !name.is_empty()
                && !name.starts_with('.')
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        };
        let here = |error: io::Error| NoInputs::Again(format!("{}: {error}", folder.display()));
        let _ = remove(folder);
        let mut private = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
        private.create(folder).map_err(here)?;
        for file in &inputs.files {
            let InputFile { job, name, sha256, size } = file;
            if !plain(job) || !plain(name) {
                return Err(NoInputs::Wrong(format!("no name of a result: {job:?}, {name:?}")));
            }
            let lost = |error: kernoid_http::Error| NoInputs::Again(format!("fetching {name} of {job}: {error}"));
            let url = format!("{}/inputs/{job}/{name}", self.base);
            let answer = self.client.get(url).bearer_auth(&inputs.token).send().await.map_err(lost)?;
            let mut answer = answer.error_for_status().map_err(lost)?;
            std::fs::create_dir_all(folder.join(job)).map_err(here)?;
            let mut to = tokio::fs::File::create_new(folder.join(job).join(name)).await.map_err(here)?;
            let (mut hash, mut got) = (Sha256::new(), 0);
            while let Some(part) = answer.chunk().await.map_err(lost)? {
                got += part.len() as u64;
                if got > *size {
                    break;
                }
                hash.update(&part);
                to.write_all(&part).await.map_err(here)?;
            }
            to.flush().await.map_err(here)?;
            let hash: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
            if got != *size || hash != *sha256 {
                return Err(NoInputs::Wrong(format!("{name} of {job} is not the file the server names")));
            }
        }
        Ok(())
    }
}

impl Machine {
    /// Fetches what a job is handed into a folder of its own, which goes with the value, and tells the job where it is –
    /// saying meanwhile that the job is still being looked after. An error is how the job ends instead; none if it is
    /// not this runner's to end any more.
    async fn hand(
        &self,
        client: &Client,
        work_dir: &Path,
        job: &mut RunnerJob,
        stop: &CancellationToken,
    ) -> std::result::Result<Option<Folder>, Option<Finish>> {
        let Some(inputs) = job.payload.as_object_mut().and_then(|payload| payload.remove("inputs")) else {
            return Ok(None);
        };
        let wrong = |why: &str| Some(Finish::Failed(why.to_owned()));
        let inputs: Inputs =
            serde_json::from_value(inputs).map_err(|_| wrong("the results it is handed: unreadable"))?;
        // Named as a job's own folder, so that one a killed runner left is removed with those; no job has that many
        // attempts.
        let folder = Folder(work_dir.join(format!("{}-{}", job.id, job.attempt.saturating_add(1_000_000))));
        let every = (Duration::from_secs(job.lease_seconds) / 3).max(Duration::from_secs(1));
        let kept = async {
            loop {
                tokio::time::sleep(every).await;
                match tokio::time::timeout(every, client.heartbeat(job)).await {
                    Ok(Ok(Beat::Cancel)) => return wrong("cancelled"),
                    Ok(Ok(Beat::Lost)) => return None,
                    _ => {}
                }
            }
        };
        tokio::select! {
            fetched = self.fetcher.fetch(&inputs, &folder.0) => fetched.map_err(|why| Some(match why {
                NoInputs::Again(why) => Finish::Retry(why),
                NoInputs::Wrong(why) => Finish::Failed(why),
            }))?,
            end = kept => return Err(end),
            _ = stop.cancelled() => return Err(Some(Finish::Retry("the runner stopped".into()))),
        }
        let path = folder.0.to_str().ok_or_else(|| wrong("the runner's folder has no name for a variable"))?;
        let path = serde_json::Value::from(path);
        match job.payload.get_mut("env").and_then(|env| env.as_object_mut()) {
            Some(env) => _ = env.insert("PLEKTARO_RESULTS".into(), path),
            None => return Err(wrong("the job has no variables")),
        }
        Ok(Some(folder))
    }
}

/// The caches of a runner, or of several that share the folder: `<key>-<slot>`, each with a file `<key>-<slot>.lock` that
/// is locked while a job uses the cache, and whose time says when one last did. The key is the hash of what the cache is
/// of. Jobs at the same time get different slots, so no two ever write in one; the first slot is the one most used.
#[derive(Debug)]
pub struct Caches {
    dir: PathBuf,
    server: String,
    /// The most all of them may take, in bytes.
    limit: u64,
}

/// A cache in use.
#[derive(Debug)]
struct Cache {
    path: PathBuf,
    lock: File,
}

impl Drop for Cache {
    fn drop(&mut self) {
        let _ = self.lock.set_modified(SystemTime::now());
    }
}

impl Caches {
    pub fn open(dir: PathBuf, server: &str, limit: u64) -> Result<Caches> {
        exec::prepare_work_dir(&dir).map_err(|error| format_err!("{error}"))?;
        // A job runs elsewhere.
        let dir = std::path::absolute(dir)?;
        ensure!(dir.to_str().is_some(), "the caches' folder is not UTF-8");
        let caches = Caches { dir, server: server.trim_end_matches('/').to_owned(), limit };
        caches.sweep()?;
        Ok(caches)
    }

    fn take(&self, repository: &str, environment: &str, name: &str) -> io::Result<Cache> {
        let key = Sha256::digest([&self.server, repository, environment, name].join("\n"));
        let key: String = key.iter().take(16).map(|byte| format!("{byte:02x}")).collect();
        for slot in 0..SLOTS {
            let path = self.dir.join(format!("{key}-{slot}"));
            let Some(lock) = lock(&path)? else { continue };
            match private_dir(&path) {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
                _ => return Ok(Cache { path, lock }),
            }
        }
        Err(io::Error::other("all are in use"))
    }

    /// Removes what was longest not used, until all fit.
    fn trim(&self) -> io::Result<()> {
        let mut all = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_none() && path.is_dir() {
                let used = path.with_extension("lock").metadata().and_then(|found| found.modified());
                all.push((used.unwrap_or(SystemTime::UNIX_EPOCH), size(&path), path));
            }
        }
        all.sort();
        let mut total: u64 = all.iter().map(|(_, size, _)| size).sum();
        for (_, size, path) in all {
            if total <= self.limit {
                break;
            }
            let Some(_lock) = lock(&path)? else { continue };
            // Away under this name at once: what is removed by halves is no cache.
            std::fs::rename(&path, self.dir.join(format!("{}.old", self.fresh())))?;
            total -= size;
            eprintln!("removed a cache of {} MiB: all may take {} MiB", size >> 20, self.limit >> 20);
        }
        self.sweep()
    }

    fn fresh(&self) -> String {
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
        format!("{nanos}-{}", std::process::id())
    }

    /// Removes the caches put away, also by a runner that was killed meanwhile.
    fn sweep(&self) -> io::Result<()> {
        for entry in std::fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|extension| extension == "old") {
                match remove(&path) {
                    // Another runner was faster.
                    Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

/// The lock of a cache, if no one has it.
fn lock(path: &Path) -> io::Result<Option<File>> {
    let file = File::options().create(true).append(true).open(path.with_extension("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// The files and folders below `dir`, itself included; links are not followed. What cannot be read is left out.
fn walk(dir: &Path, mut each: impl FnMut(&Path, &std::fs::Metadata)) {
    let mut paths = vec![dir.to_owned()];
    while let Some(path) = paths.pop() {
        let Ok(found) = path.symlink_metadata() else { continue };
        each(&path, &found);
        if found.is_dir() {
            paths.extend(std::fs::read_dir(&path).into_iter().flatten().flatten().map(|entry| entry.path()));
        }
    }
}

/// How much a folder takes, in bytes; a file of several names counts once, as cargo makes many.
fn size(dir: &Path) -> u64 {
    let (mut total, mut seen) = (0, HashSet::new());
    walk(dir, |_, found| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if !found.is_dir() && found.nlink() > 1 && !seen.insert((found.dev(), found.ino())) {
                return;
            }
        }
        #[cfg(not(unix))]
        let _: &mut HashSet<()> = &mut seen;
        total += found.len();
    });
    total
}

fn remove(dir: &Path) -> io::Result<()> {
    std::fs::remove_dir_all(dir).or_else(|_| {
        // Some tools keep their packages in folders no one may write in.
        #[cfg(unix)]
        walk(dir, |path, found| {
            use std::os::unix::fs::PermissionsExt;
            if found.is_dir() {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
            }
        });
        std::fs::remove_dir_all(dir)
    })
}

/// Registers, then claims and runs jobs until `stop`, as `kernoid_runner::run` does; a job that runs then goes back to
/// the server.
pub async fn run(client: Client, config: Config, machine: Machine, stop: CancellationToken) -> Result<()> {
    exec::prepare_work_dir(&config.work_dir).map_err(|error| format_err!("{error}"))?;
    // Held until the last job ended.
    let _held = exec::hold_work_dir(&config.work_dir, config.container_tool.as_deref())
        .await
        .inspect_err(|error| eprintln!("what killed runners left in the working directory stays: {error}"));
    let id = client.register(&config).await.map_err(|error| format_err!("{error}"))?;
    let slots = config.concurrency.max(1);
    let all = Arc::new((client, config, machine));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..slots {
        let (all, stop) = (all.clone(), stop.clone());
        tasks.spawn(async move {
            let (client, config, machine) = &*all;
            let mut pause = Duration::from_secs(1);
            loop {
                let claimed = tokio::select! {
                    _ = stop.cancelled() => return,
                    claimed = client.claim(id) => claimed,
                };
                match claimed {
                    Ok(Some(mut job)) => {
                        pause = Duration::from_secs(1);
                        // Until the job is over.
                        let _handed = match machine.hand(client, &config.work_dir, &mut job, &stop).await {
                            Ok(folder) => folder,
                            Err(end) => {
                                if let Some(end) = end
                                    && let Err(error) = client.finish(&job, &end).await
                                {
                                    eprintln!("ending a job that did not get its files: {error}");
                                }
                                continue;
                            }
                        };
                        let cache = machine.equip(&mut job);
                        exec::run_job(client, config, job, &stop).await;
                        if cache.is_some() {
                            drop(cache);
                            let all = all.clone();
                            let trim = move || all.2.caches.as_ref().map_or(Ok(()), Caches::trim);
                            if let Ok(Err(error)) = tokio::task::spawn_blocking(trim).await {
                                eprintln!("looking after the caches: {error}");
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        eprintln!("asking for a job: {error}");
                        tokio::select! {
                            _ = stop.cancelled() => return,
                            _ = tokio::time::sleep(pause) => {}
                        }
                        pause = (pause * 2).min(Duration::from_secs(60));
                    }
                }
            }
        });
    }
    while let Some(ended) = tasks.join_next().await {
        ended?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("plektaro-runner-{name}-{}", std::process::id()));
        let _ = remove(&dir);
        dir
    }

    fn job(kind: &str, env: serde_json::Value) -> RunnerJob {
        let job = serde_json::json!({"id": "00000000-0000-7000-8000-000000000000", "kind": kind, "attempt": 1,
            "max_attempts": 3, "lease_seconds": 60, "payload": {"env": env}});
        serde_json::from_value(job).unwrap()
    }

    #[test]
    fn variables_are_given_or_the_runners_own() {
        let given = |list: &[&str]| variables(&list.iter().map(|v| v.to_string()).collect::<Vec<_>>());
        let ok = given(&["A=1=2", "EMPTY=", "PATH"]).unwrap();
        assert_eq!((ok["A"].as_str(), ok["EMPTY"].as_str()), ("1=2", ""));
        assert_eq!(ok["PATH"], std::env::var("PATH").unwrap());
        for wrong in ["=x", "1A=x", "A B=x", "PLEKTARO_CACHE=/", "PLEKTARO_RUNNER_TOKEN", "NOT_SET_ANYWHERE_HERE"] {
            assert!(given(&[wrong]).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_job_gets_the_machines_variables_and_its_cache() {
        let dir = folder("equip");
        let caches = Some(Caches::open(dir.clone(), "https://code.example.org/", u64::MAX).unwrap());
        let variables = [("A", "machine"), ("B", "machine")].map(|(name, value)| (name.into(), value.into()));
        let fetcher = Fetcher::new("http://localhost").unwrap();
        let machine = Machine { variables: variables.into(), caches, fetcher };
        let env = |environment: &str| {
            serde_json::json!({"A": "job", "PLEKTARO_REPOSITORY": "ada/notes",
                "PLEKTARO_ENVIRONMENT": environment, "PLEKTARO_CACHE_NAME": "cargo"})
        };
        let (mut first, mut second) = (job("process", env("")), job("process", env("")));
        let one = machine.equip(&mut first).unwrap();
        assert_eq!((&first.payload["env"]["A"], &first.payload["env"]["B"]), (&"job".into(), &"machine".into()));
        assert_eq!(first.payload["env"]["PLEKTARO_CACHE"], one.path.to_str().unwrap());
        // Another job at the same time has another one, and one that deploys never shares with those that do not.
        let two = machine.equip(&mut second).unwrap();
        assert_ne!(one.path, two.path);
        let path = one.path.clone();
        drop((one, two));
        assert_ne!(machine.equip(&mut job("process", env("production"))).unwrap().path, path);
        assert_eq!(machine.equip(&mut job("process", env(""))).unwrap().path, path);
        // A container has neither; nor has a job that asks for no cache one.
        let mut container = job("container", env(""));
        assert!(machine.equip(&mut container).is_none() && container.payload["env"]["B"].is_null());
        assert!(machine.equip(&mut job("process", serde_json::json!({}))).is_none());
        remove(&dir).unwrap();
    }

    #[test]
    fn caches_that_take_too_much_go_the_oldest_first() {
        let dir = folder("trim");
        let mut caches = Caches::open(dir.clone(), "https://code.example.org", 0).unwrap();
        let fill = |caches: &Caches, name: &str| {
            let cache = caches.take("ada/notes", "", name).unwrap();
            let deep = cache.path.join("deep");
            std::fs::create_dir_all(&deep).unwrap();
            std::fs::write(deep.join("file"), [0; 100_000]).unwrap();
            std::fs::hard_link(deep.join("file"), deep.join("again")).unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&deep, std::os::unix::fs::PermissionsExt::from_mode(0o555)).unwrap();
            cache
        };
        let age = |cache: Cache, seconds: u64| {
            let (path, lock) = (cache.path.clone(), cache.lock.try_clone().unwrap());
            drop(cache);
            lock.set_modified(SystemTime::now() - Duration::from_secs(seconds)).unwrap();
            path
        };
        let one = size(&fill(&caches, "measure").path);
        // The file once, for all its two names, and what the folders themselves take: next to nothing, or 4 KiB each.
        assert!((100_000..150_000).contains(&one), "{one}");
        caches.limit = 2 * one + one / 2;
        let (old, busy, new) = (fill(&caches, "old"), fill(&caches, "busy"), fill(&caches, "new"));
        let measured = age(caches.take("ada/notes", "", "measure").unwrap(), 400);
        let old = age(old, 300);
        let new = age(new, 100);
        caches.trim().unwrap();
        // The two longest not used are gone; the one in use stays, as the new one.
        let there = [&measured, &old, &busy.path, &new].map(|path| path.exists());
        assert_eq!(there, [false, false, true, true]);
        assert!(!std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().path().extension().is_some_and(|e| e == "old")));
        drop(busy);
        remove(&dir).unwrap();
    }
}
