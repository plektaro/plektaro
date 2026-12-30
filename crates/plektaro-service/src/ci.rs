// SPDX-License-Identifier: AGPL-3.0-or-later
//! `.plektaro/ci.toml`: the jobs of a repository (RFC 0002, 2). It is read from the commit that was pushed, so that what
//! runs is what the commit says – and what an approval of a deployment of that commit covers.

use std::collections::{BTreeMap, BTreeSet};

use plektaro_core::rules::glob;
use serde::{Deserialize, Serialize};

/// Where a repository keeps it.
pub const CI_FILE: &str = ".plektaro/ci.toml";
/// The most jobs of one file.
const JOBS_MAX: usize = 100;
/// The most results of one job.
const RESULTS_MAX: usize = 50;
/// What a runner offers that hands a job the results of others: the server asks for it.
pub const RESULTS: &str = "results";
/// The longest a job runs unless it says otherwise, and the longest it may say, in minutes.
const MINUTES: (u64, u64) = (60, 24 * 60);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    job: BTreeMap<String, JobSpec>,
}

fn every_branch() -> Vec<String> {
    vec!["refs/heads/**".into()]
}

fn on_push() -> Vec<On> {
    vec![On::Push]
}

/// What starts a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum On {
    /// A push of one of its refs.
    Push,
    /// A pull request into one of its refs: as it is opened, and as its branch moves.
    Pull,
}

/// What happened, for the jobs it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
    /// This ref was pushed.
    Push(&'a str),
    /// A pull request into this ref was opened, or moved.
    Pull(&'a str),
}

impl std::fmt::Display for Event<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::Push(reference) => write!(f, "{reference}"),
            Event::Pull(reference) => write!(f, "a pull request into {reference}"),
        }
    }
}

/// A job as the file has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobSpec {
    /// What starts it: a push by default.
    #[serde(default = "on_push")]
    pub on: Vec<On>,
    /// The refs whose pushes start it – or the pull requests into them –, as globs; every branch by default.
    #[serde(default = "every_branch")]
    pub refs: Vec<String>,
    /// The shell script it runs in a checkout of the commit.
    pub run: String,
    /// The jobs that must be done first.
    #[serde(default)]
    pub needs: Vec<String>,
    /// The environment of the work's rules it deploys to: it waits for the approval they ask for.
    #[serde(default)]
    pub environment: Option<String>,
    /// The secrets of the environment it gets, as variables of the same names.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Variables.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The cache it uses: a folder, `$PLEKTARO_CACHE`, that its runner may keep for the next job of this repository that
    /// names the same.
    #[serde(default)]
    pub cache: Option<String>,
    /// Files of the checkout, by relative path, that its runner sends when it ended well: for the jobs that need it, and
    /// for people.
    #[serde(default)]
    pub results: Vec<String>,
    /// The container image it runs in, which needs `sh` and `git`; without one, it runs on the runner itself.
    #[serde(default)]
    pub image: Option<String>,
    /// A container's memory (`2g`) and processors (`1.5`), as podman and docker take them.
    #[serde(default)]
    pub memory: Option<String>,
    #[serde(default)]
    pub cpus: Option<String>,
    /// What its runner must offer, such as `linux-arm64`.
    #[serde(default)]
    pub requires: Vec<String>,
    /// How long it may run.
    #[serde(default)]
    pub timeout_minutes: Option<u64>,
}

impl JobSpec {
    /// How a runner runs it: in a container or as a process of its own.
    pub fn kind(&self) -> &'static str {
        match self.image {
            Some(_) => "container",
            None => "process",
        }
    }

    /// The longest it may run, in seconds.
    pub fn timeout_seconds(&self) -> u64 {
        self.timeout_minutes.unwrap_or(MINUTES.0) * 60
    }
}

/// The name of the result at `path`: with `/` as `_` (KPR 0018, 4.2). None if there can be none there.
pub fn result_name(path: &str) -> Option<String> {
    let name = path.replace('/', "_");
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    let relative = path.split('/').all(|part| !matches!(part, "" | "." | ".."));
    (relative && name.len() <= 200 && !name.starts_with('.') && name.bytes().all(plain)).then_some(name)
}

/// Whether `name` may name a job, or an environment's secrets on the server.
fn plain(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Whether `name` may name a variable or a secret: a name of the shell, but none the server sets, nor one that would
/// change how the checkout works.
pub fn variable(name: &str) -> bool {
    let first = name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
    first
        && name.len() <= 100
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !["PLEKTARO_", "GIT_", "LD_", "DYLD_"].iter().any(|taken| name.to_ascii_uppercase().starts_with(taken))
}

fn check(title: &str, spec: &JobSpec, all: &BTreeMap<String, JobSpec>) -> Result<(), String> {
    let wrong = |why: String| Err(format!("job {title}: {why}"));
    if !plain(title) {
        return Err(format!("a job is named with 1–64 letters, digits, '-' and '_', not {title:?}"));
    }
    if spec.run.trim().is_empty() {
        return wrong("run is empty".into());
    }
    if spec.on.is_empty() {
        return wrong("on names push, pull or both".into());
    }
    // It would ask people to approve what may never be merged, and could be asked for by opening one.
    if spec.environment.is_some() && spec.on.contains(&On::Pull) {
        return wrong("a job of a pull request deploys nothing: leave out the environment, or on = [\"pull\"]".into());
    }
    if let Some(needed) = spec.needs.iter().find(|n| !all.contains_key(*n)) {
        return wrong(format!("needs {needed:?}, which there is not"));
    }
    if let Some(name) = spec.env.keys().chain(&spec.secrets).find(|name| !variable(name)) {
        return wrong(format!("{name:?} may not name a variable"));
    }
    if let Some(name) = spec.secrets.iter().find(|name| spec.env.contains_key(*name)) {
        return wrong(format!("{name} is a variable and a secret"));
    }
    if spec.environment.is_none() && !spec.secrets.is_empty() {
        return wrong("secrets belong to an environment: name the one it deploys to".into());
    }
    if let Some(cache) = spec.cache.as_ref().filter(|cache| !plain(cache)) {
        return wrong(format!("a cache is named with 1–64 letters, digits, '-' and '_', not {cache:?}"));
    }
    let mut results = BTreeSet::new();
    for path in &spec.results {
        let Some(name) = result_name(path) else {
            return wrong(format!(
                "a result is a file's relative path of letters, digits, '.', '-' and '_', not {path:?}"
            ));
        };
        if !results.insert(name) {
            return wrong(format!("two results have the name of {path:?}, as '/' becomes '_'"));
        }
    }
    if results.len() > RESULTS_MAX {
        return wrong(format!("at most {RESULTS_MAX} results"));
    }
    if spec.timeout_minutes.is_some_and(|m| m == 0 || m > MINUTES.1) {
        return wrong(format!("timeout_minutes is 1 to {}", MINUTES.1));
    }
    match &spec.image {
        Some(image) if image.is_empty() || image.starts_with('-') => wrong(format!("{image:?} is no image")),
        None if spec.memory.is_some() || spec.cpus.is_some() => wrong("memory and cpus are a container's".into()),
        _ => Ok(()),
    }
}

/// The jobs `event` starts, each after those it needs. What is wrong with the file, if something is – also in a job this
/// event does not start.
pub fn jobs(text: &str, event: Event<'_>) -> Result<Vec<(String, JobSpec)>, String> {
    let File { job: all } = toml::from_str(text).map_err(|e| format!("{CI_FILE}: {e}"))?;
    if all.len() > JOBS_MAX {
        return Err(format!("{CI_FILE}: at most {JOBS_MAX} jobs"));
    }
    for (title, spec) in &all {
        check(title, spec, &all).map_err(|why| format!("{CI_FILE}: {why}"))?;
    }
    // Every job after those it needs; a round without one is a circle.
    let (mut order, mut placed) = (Vec::new(), BTreeSet::new());
    while order.len() < all.len() {
        let next: Vec<_> = all
            .iter()
            .filter(|(title, spec)| !placed.contains(*title) && spec.needs.iter().all(|n| placed.contains(n)))
            .collect();
        if next.is_empty() {
            return Err(format!("{CI_FILE}: jobs need each other in a circle"));
        }
        for (title, spec) in next {
            placed.insert(title);
            order.push((title.clone(), spec.clone()));
        }
    }
    let (on, reference) = match event {
        Event::Push(reference) => (On::Push, reference),
        Event::Pull(reference) => (On::Pull, reference),
    };
    let starts = |spec: &JobSpec| spec.on.contains(&on) && spec.refs.iter().any(|pattern| glob(pattern, reference));
    order.retain(|(_, spec)| starts(spec));
    for (title, spec) in &order {
        if let Some(needed) = spec.needs.iter().find(|n| !order.iter().any(|(t, _)| t == *n)) {
            return Err(format!("{CI_FILE}: job {title} needs {needed}, which does not run for {event}"));
        }
    }
    // Not every runner hands a job the results of others.
    for (_, spec) in &mut order {
        if spec.image.is_none() && spec.needs.iter().any(|needed| !all[needed].results.is_empty()) {
            spec.requires.push(RESULTS.into());
        }
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
        [job.deploy]
        refs = ["refs/heads/main"]
        needs = ["test"]
        environment = "production"
        secrets = ["DEPLOY_KEY"]
        run = "./deploy.sh"

        [job.test]
        run = "make test"
    "#;

    fn titles(text: &str, reference: &str) -> Vec<String> {
        jobs(text, Event::Push(reference)).unwrap().into_iter().map(|(title, _)| title).collect()
    }

    #[test]
    fn a_push_starts_the_jobs_of_its_ref_in_order() {
        assert_eq!(titles(FILE, "refs/heads/main"), ["test", "deploy"]);
        assert_eq!(titles(FILE, "refs/heads/feature/x"), ["test"]);
        assert!(titles(FILE, "refs/tags/v1").is_empty());
        assert!(titles("", "refs/heads/main").is_empty());
    }

    #[test]
    fn a_pull_request_starts_the_jobs_that_say_so() {
        let file = "[job.a]\nrun = 'x'\n[job.b]\nrun = 'x'\non = ['pull']\nrefs = ['refs/heads/main']\n\
                    [job.c]\nrun = 'x'\non = ['push', 'pull']";
        let of = |event| jobs(file, event).unwrap().into_iter().map(|(title, _)| title).collect::<Vec<_>>();
        assert_eq!(of(Event::Push("refs/heads/main")), ["a", "c"]);
        assert_eq!(of(Event::Pull("refs/heads/main")), ["b", "c"]);
        assert_eq!(of(Event::Pull("refs/heads/next")), ["c"]);
        let file = "[job.a]\nrun = 'x'\n[job.b]\nrun = 'x'\non = ['pull']\nneeds = ['a']";
        let error = jobs(file, Event::Pull("refs/heads/main")).unwrap_err();
        assert!(error.contains("does not run for a pull request into refs/heads/main"), "{error}");
    }

    #[test]
    fn who_needs_results_needs_a_runner_that_hands_them_over() {
        let file = "[job.a]\nrun = 'x'\nresults = ['dist/app.gz']\n[job.b]\nrun = 'x'\nneeds = ['a']\n\
                    [job.c]\nrun = 'x'\nneeds = ['b']\n[job.d]\nrun = 'x'\nneeds = ['a']\nimage = 'alpine'";
        let asks = |(title, spec): (String, JobSpec)| (spec.requires == [RESULTS]).then_some(title);
        let found: Vec<_> = jobs(file, Event::Push("refs/heads/main")).unwrap().into_iter().filter_map(asks).collect();
        assert_eq!(found, ["b"]);
        assert_eq!(result_name("dist/app.gz").as_deref(), Some("dist_app.gz"));
    }

    #[test]
    fn a_file_that_makes_no_sense_says_why() {
        for (text, why) in [
            ("[job.a]", "missing field `run`"),
            ("[job.a]\nrun = ''", "run is empty"),
            ("[job.a]\nrun = 'x'\nscret = 1", "unknown field"),
            ("[job.a]\nrun = 'x'\nneeds = ['b']", "there is not"),
            ("[job.a]\nrun = 'x'\nneeds = ['b']\n[job.b]\nrun = 'x'\nneeds = ['a']", "circle"),
            ("[job.a]\nrun = 'x'\nsecrets = ['KEY']", "belong to an environment"),
            ("[job.a]\nrun = 'x'\nenv = { GIT_DIR = 'y' }", "may not name a variable"),
            ("[job.a]\nrun = 'x'\nenv = { ld_preload = 'y' }", "may not name a variable"),
            ("[job.a]\nrun = 'x'\nimage = '--privileged'", "is no image"),
            ("[job.a]\nrun = 'x'\ncache = '../b'", "a cache is named"),
            ("[job.a]\nrun = 'x'\nresults = ['/etc/passwd']", "a result is"),
            ("[job.a]\nrun = 'x'\nresults = ['a/../../b']", "a result is"),
            ("[job.a]\nrun = 'x'\nresults = ['.env']", "a result is"),
            ("[job.a]\nrun = 'x'\nresults = ['*.gz']", "a result is"),
            ("[job.a]\nrun = 'x'\nresults = ['a/b', 'a_b']", "two results"),
            ("[job.a]\nrun = 'x'\non = []", "on names"),
            ("[job.a]\nrun = 'x'\non = ['merge']", "unknown variant"),
            ("[job.a]\nrun = 'x'\non = ['pull']\nenvironment = 'p'", "deploys nothing"),
            ("[job.a]\nrun = 'x'\ntimeout_minutes = 100000", "timeout_minutes"),
            ("[job.a]\nrun = 'x'\nneeds = ['b']\n[job.b]\nrun = 'x'\nrefs = ['refs/tags/*']", "does not run for"),
        ] {
            let error = jobs(text, Event::Push("refs/heads/main")).unwrap_err();
            assert!(error.contains(why), "{text}: {error}");
        }
    }
}
