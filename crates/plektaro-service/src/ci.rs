// SPDX-License-Identifier: AGPL-3.0-or-later
//! `.plektaro/ci.toml`: the jobs of a repository (RFC 0002, 2). It is read from the commit that was pushed, so that what
//! runs is what the commit says – and what an approval of a deployment of that commit covers.

use std::collections::{BTreeMap, BTreeSet};

use kernoid_platform::jobs::kernoid_jobs::Cron;
use plektaro_core::rules::glob;
use serde::{Deserialize, Serialize};

/// Where a repository keeps it.
pub const CI_FILE: &str = ".plektaro/ci.toml";
/// Where a repository keeps the jobs that others use.
pub const SHARED_FILE: &str = ".plektaro/shared.toml";
/// The most jobs of one file, each variant one.
const JOBS_MAX: usize = 100;
/// The largest file with jobs, in bytes: each job of a run is kept with all that it says.
const FILE_MAX: usize = 128 << 10;
/// How many times a file's jobs may name: each is looked after by itself.
const SCHEDULES_MAX: usize = 10;
/// The most jobs of other repositories one file uses.
const SHARED_MAX: usize = 20;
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
    /// The time its `schedule` names.
    Schedule,
    /// A person who may push.
    Manual,
}

/// What happened, for the jobs it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
    /// This ref was pushed.
    Push(&'a str),
    /// A pull request into this ref was opened, or moved.
    Pull(&'a str),
    /// The time of this cron expression came.
    Schedule(&'a str),
    /// Someone started this job – all its variants, or one – at a ref.
    Manual { job: &'a str, reference: &'a str },
}

impl std::fmt::Display for Event<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::Push(reference) => write!(f, "{reference}"),
            Event::Pull(reference) => write!(f, "a pull request into {reference}"),
            Event::Schedule(cron) => write!(f, "the schedule {cron:?}"),
            Event::Manual { job, reference } => write!(f, "{job} at {reference}"),
        }
    }
}

/// A job of another repository on the same server, at a commit that never changes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shared {
    /// The repository, `<owner>/<name>`.
    pub repository: String,
    /// The full id of the commit whose [`SHARED_FILE`] has the job.
    pub commit: String,
    /// The job's name there.
    pub job: String,
}

/// What a variant of a job has of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    /// Variables, beside those of the job and before them.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// What its runner must offer, beside what the job asks for.
    #[serde(default)]
    pub requires: Vec<String>,
    /// The container image, instead of the job's.
    #[serde(default)]
    pub image: Option<String>,
    /// The cache, instead of the job's.
    #[serde(default)]
    pub cache: Option<String>,
}

/// A job as the file has it – and, with `use` and `each` resolved, as it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobSpec {
    /// What starts it: a push by default.
    #[serde(default = "on_push")]
    pub on: Vec<On>,
    /// The refs whose pushes start it – or the pull requests into them –, as globs; every branch by default.
    #[serde(default = "every_branch")]
    pub refs: Vec<String>,
    /// When it runs by itself: a cron expression of five fields, in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// The job of another repository that says what it runs.
    #[serde(default, rename = "use", skip_serializing_if = "Option::is_none")]
    pub shared: Option<Shared>,
    /// Its variants: each is a job of its own, `<job>.<variant>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub each: BTreeMap<String, Variant>,
    /// The shell script it runs in a checkout of the commit.
    #[serde(default)]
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

/// The job of the file that `title` is, or is a variant of. No name in the file has a `.`.
pub fn job_of(title: &str) -> &str {
    title.split('.').next().unwrap_or(title)
}

/// A schedule: five fields, or a name such as `@daily`. One with seconds would start more than anyone wants to run.
pub fn cron(text: &str) -> Result<Cron, String> {
    if text.split_whitespace().count() != 5 && !text.starts_with('@') {
        return Err(format!("{text:?} is no schedule: it has minute, hour, day, month and weekday"));
    }
    Cron::parse(text).map_err(|why| format!("schedule {text:?}: {why}"))
}

/// The jobs another repository offers: what it says in [`SHARED_FILE`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offered {
    #[serde(default)]
    job: BTreeMap<String, Offer>,
}

/// A job for others: what it runs, and where it can. When, for what and with which secrets is not its to say.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    run: String,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    memory: Option<String>,
    #[serde(default)]
    cpus: Option<String>,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    cache: Option<String>,
    #[serde(default)]
    timeout_minutes: Option<u64>,
}

/// The files of other repositories, by repository and commit, or why there is none.
pub type SharedFiles = BTreeMap<(String, String), Result<String, String>>;

/// `spec` with what the shared job it uses says.
fn resolved(
    title: &str,
    mut spec: JobSpec,
    files: &SharedFiles,
    offers: &mut BTreeMap<(String, String), Result<Offered, String>>,
) -> Result<JobSpec, String> {
    let Some(shared) = &spec.shared else { return Ok(spec) };
    let Shared { repository, commit, job } = shared;
    let of = format!("job {title}: {job} of {repository} at {}", commit.get(..10).unwrap_or(commit));
    if !spec.run.is_empty() || spec.image.is_some() || spec.each.values().any(|variant| variant.image.is_some()) {
        return Err(format!("job {title}: what it uses says what it runs and in which image"));
    }
    let at = (repository.clone(), commit.clone());
    // Read once, however many jobs use it.
    let offered = offers.entry(at.clone()).or_insert_with(|| match files.get(&at) {
        Some(Ok(text)) if text.len() > FILE_MAX => Err(format!("{SHARED_FILE} is larger than {} KiB", FILE_MAX >> 10)),
        // Without the line itself: not everyone who sees this may read that repository.
        Some(Ok(text)) => toml::from_str(text).map_err(|e| {
            let line = e.span().map_or(1, |span| text[..span.start.min(text.len())].matches('\n').count() + 1);
            format!("{SHARED_FILE} is wrong at line {line}")
        }),
        Some(Err(why)) => Err(why.clone()),
        None => Err("not read".into()),
    });
    let offered = offered.as_ref().map_err(|why| format!("{of}: {why}"))?;
    let offer = offered.job.get(job).cloned().ok_or_else(|| format!("{of}: {SHARED_FILE} has no such job"))?;
    spec.run = offer.run;
    spec.image = offer.image;
    spec.memory = spec.memory.or(offer.memory);
    spec.cpus = spec.cpus.or(offer.cpus);
    spec.cache = spec.cache.or(offer.cache);
    spec.timeout_minutes = spec.timeout_minutes.or(offer.timeout_minutes);
    for needed in offer.requires {
        if !spec.requires.contains(&needed) {
            spec.requires.push(needed);
        }
    }
    Ok(spec)
}

/// The jobs with each variant as one of its own; who needs a job with variants needs all of them.
fn expanded(jobs: BTreeMap<String, JobSpec>) -> Result<BTreeMap<String, JobSpec>, String> {
    let mut variants: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut all = BTreeMap::new();
    for (title, mut spec) in jobs {
        let each = std::mem::take(&mut spec.each);
        if each.is_empty() {
            all.insert(title, spec);
            continue;
        }
        if spec.environment.is_some() {
            return Err(format!("job {title}: one that deploys has no variants, as an approval is of one deployment"));
        }
        for (name, variant) in each {
            if !plain(&name) {
                return Err(format!(
                    "job {title}: a variant is named with 1–64 letters, digits, '-' and '_', not {name:?}"
                ));
            }
            let mut spec = spec.clone();
            spec.env.extend(variant.env);
            spec.requires.extend(variant.requires);
            spec.image = variant.image.or(spec.image);
            spec.cache = variant.cache.or(spec.cache);
            let full = format!("{title}.{name}");
            variants.entry(title.clone()).or_default().push(full.clone());
            all.insert(full, spec);
        }
    }
    for spec in all.values_mut() {
        let needs = std::mem::take(&mut spec.needs);
        for needed in needs {
            match variants.get(&needed) {
                Some(each) => spec.needs.extend(each.iter().cloned()),
                None => spec.needs.push(needed),
            }
        }
        // One of them and all of them may both be named.
        let mut seen = BTreeSet::new();
        spec.needs.retain(|needed| seen.insert(needed.clone()));
    }
    Ok(all)
}

fn check(title: &str, spec: &JobSpec, all: &BTreeMap<String, JobSpec>) -> Result<(), String> {
    let wrong = |why: String| Err(format!("job {title}: {why}"));
    if spec.run.trim().is_empty() {
        return wrong("run is empty".into());
    }
    if spec.on.is_empty() {
        return wrong("on names what starts it: push, pull, schedule, manual".into());
    }
    match &spec.schedule {
        Some(text) if spec.on.contains(&On::Schedule) => {
            if let Err(why) = cron(text) {
                return wrong(why);
            }
        }
        Some(_) => return wrong("it has a schedule, but on does not name \"schedule\"".into()),
        None if spec.on.contains(&On::Schedule) => return wrong("on names \"schedule\", but it has none".into()),
        None => {}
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

fn read(text: &str) -> Result<BTreeMap<String, JobSpec>, String> {
    if text.len() > FILE_MAX {
        return Err(format!("{CI_FILE} is larger than {} KiB", FILE_MAX >> 10));
    }
    let File { job: jobs } = toml::from_str(text).map_err(|e| format!("{CI_FILE}: {e}"))?;
    if let Some(title) = jobs.keys().find(|title| !plain(title)) {
        return Err(format!("{CI_FILE}: a job is named with 1–64 letters, digits, '-' and '_', not {title:?}"));
    }
    // Before anything is made of them: a small file can name many variants of a large job.
    if jobs.values().map(|spec| spec.each.len().max(1)).sum::<usize>() > JOBS_MAX {
        return Err(format!("{CI_FILE}: at most {JOBS_MAX} jobs"));
    }
    if let Some((title, _)) = jobs.iter().find(|(_, spec)| spec.needs.len() > JOBS_MAX) {
        return Err(format!("{CI_FILE}: job {title}: needs at most {JOBS_MAX} jobs"));
    }
    if jobs.values().filter_map(|spec| spec.schedule.as_ref()).collect::<BTreeSet<_>>().len() > SCHEDULES_MAX {
        return Err(format!("{CI_FILE}: at most {SCHEDULES_MAX} schedules"));
    }
    Ok(jobs)
}

/// The jobs of other repositories that the file uses: their repository and commit, each once. Nothing of a file that is
/// wrong: [`jobs`] says what is.
pub fn uses(text: &str) -> BTreeSet<(String, String)> {
    let found = read(text).unwrap_or_default().into_values().filter_map(|spec| spec.shared);
    found.map(|shared| (shared.repository, shared.commit)).take(SHARED_MAX).collect()
}

/// When the jobs of the file run by themselves: their cron expressions, each once. None of a file that is wrong.
pub fn schedules(text: &str) -> BTreeSet<String> {
    let found = read(text).unwrap_or_default().into_values().filter(|spec| spec.on.contains(&On::Schedule));
    found.filter_map(|spec| spec.schedule).filter(|text| cron(text).is_ok()).collect()
}

/// The jobs of the file that a person may start at `reference`.
pub fn startable(text: &str, reference: &str) -> Vec<String> {
    let starts = |spec: &JobSpec| spec.on.contains(&On::Manual) && spec.refs.iter().any(|r| glob(r, reference));
    read(text).unwrap_or_default().into_iter().filter(|(_, spec)| starts(spec)).map(|(title, _)| title).collect()
}

/// The jobs `event` starts, each after those it needs. What is wrong with the file, if something is – also in a job this
/// event does not start. `shared`: the files of the repositories it [`uses`] jobs of.
///
/// A push and a pull request start what names them; a job that needs one they do not start is a mistake. A schedule and a
/// person start one job, and with it what it needs, whatever starts that otherwise.
pub fn jobs(text: &str, event: Event<'_>, shared: &SharedFiles) -> Result<Vec<(String, JobSpec)>, String> {
    let said = |why| format!("{CI_FILE}: {why}");
    let mut jobs = BTreeMap::new();
    let mut used = BTreeSet::new();
    let mut offers = BTreeMap::new();
    for (title, spec) in read(text)? {
        used.extend(spec.shared.iter().map(|shared| (shared.repository.clone(), shared.commit.clone())));
        if used.len() > SHARED_MAX {
            return Err(said(format!("at most {SHARED_MAX} commits of other repositories")));
        }
        let spec = resolved(&title, spec, shared, &mut offers).map_err(said)?;
        jobs.insert(title, spec);
    }
    let all = expanded(jobs).map_err(said)?;
    if all.len() > JOBS_MAX {
        return Err(said(format!("at most {JOBS_MAX} jobs")));
    }
    for (title, spec) in &all {
        check(title, spec, &all).map_err(said)?;
    }
    // Every job after those it needs; a round without one is a circle.
    let (mut order, mut placed) = (Vec::new(), BTreeSet::new());
    while order.len() < all.len() {
        let next: Vec<_> = all
            .iter()
            .filter(|(title, spec)| !placed.contains(*title) && spec.needs.iter().all(|n| placed.contains(n)))
            .collect();
        if next.is_empty() {
            return Err(said("jobs need each other in a circle".into()));
        }
        for (title, spec) in next {
            placed.insert(title);
            order.push((title.clone(), spec.clone()));
        }
    }
    let at = |spec: &JobSpec, reference: &str| spec.refs.iter().any(|pattern| glob(pattern, reference));
    let starts = |title: &str, spec: &JobSpec| match event {
        Event::Push(reference) => spec.on.contains(&On::Push) && at(spec, reference),
        Event::Pull(reference) => spec.on.contains(&On::Pull) && at(spec, reference),
        Event::Schedule(cron) => spec.on.contains(&On::Schedule) && spec.schedule.as_deref() == Some(cron),
        Event::Manual { job, reference } => {
            spec.on.contains(&On::Manual) && at(spec, reference) && (title == job || job_of(title) == job)
        }
    };
    let mut started: BTreeSet<String> =
        order.iter().filter(|(title, spec)| starts(title, spec)).map(|(title, _)| title.clone()).collect();
    match event {
        Event::Push(_) | Event::Pull(_) => {}
        // Backwards, each job comes before those it needs.
        Event::Schedule(_) | Event::Manual { .. } => {
            for (title, spec) in order.iter().rev() {
                if started.contains(title) {
                    started.extend(spec.needs.iter().cloned());
                }
            }
        }
    }
    order.retain(|(title, _)| started.contains(title));
    for (title, spec) in &order {
        if let Some(needed) = spec.needs.iter().find(|needed| !started.contains(*needed)) {
            return Err(said(format!("job {title} needs {needed}, which does not run for {event}")));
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
        jobs(text, Event::Push(reference), &SharedFiles::new()).unwrap().into_iter().map(|(title, _)| title).collect()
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
        let of = |event| {
            jobs(file, event, &SharedFiles::new()).unwrap().into_iter().map(|(title, _)| title).collect::<Vec<_>>()
        };
        assert_eq!(of(Event::Push("refs/heads/main")), ["a", "c"]);
        assert_eq!(of(Event::Pull("refs/heads/main")), ["b", "c"]);
        assert_eq!(of(Event::Pull("refs/heads/next")), ["c"]);
        let file = "[job.a]\nrun = 'x'\n[job.b]\nrun = 'x'\non = ['pull']\nneeds = ['a']";
        let error = jobs(file, Event::Pull("refs/heads/main"), &SharedFiles::new()).unwrap_err();
        assert!(error.contains("does not run for a pull request into refs/heads/main"), "{error}");
    }

    #[test]
    fn who_needs_results_needs_a_runner_that_hands_them_over() {
        let file = "[job.a]\nrun = 'x'\nresults = ['dist/app.gz']\n[job.b]\nrun = 'x'\nneeds = ['a']\n\
                    [job.c]\nrun = 'x'\nneeds = ['b']\n[job.d]\nrun = 'x'\nneeds = ['a']\nimage = 'alpine'";
        let asks = |(title, spec): (String, JobSpec)| (spec.requires == [RESULTS]).then_some(title);
        let found: Vec<_> = jobs(file, Event::Push("refs/heads/main"), &SharedFiles::new())
            .unwrap()
            .into_iter()
            .filter_map(asks)
            .collect();
        assert_eq!(found, ["b"]);
        assert_eq!(result_name("dist/app.gz").as_deref(), Some("dist_app.gz"));
    }

    #[test]
    fn a_variant_is_a_job_of_its_own() {
        let file = "[job.build]\nrun = 'x'\nresults = ['app']\nrequires = ['big']\nenv = { A = '1', B = '1' }\n\
                    [job.build.each.arm]\nrequires = ['arm']\nenv = { A = '2' }\n[job.build.each.x86]\ncache = 'c'\n\
                    [job.all]\nrun = 'x'\nneeds = ['build.arm', 'build']\n[job.one]\nrun = 'x'\nneeds = ['build.x86']";
        let found: BTreeMap<_, _> =
            jobs(file, Event::Push("refs/heads/main"), &SharedFiles::new()).unwrap().into_iter().collect();
        assert_eq!(found.keys().collect::<Vec<_>>(), ["all", "build.arm", "build.x86", "one"]);
        assert_eq!(found["all"].needs, ["build.arm", "build.x86"]);
        assert_eq!(found["one"].needs, ["build.x86"]);
        assert_eq!(found["all"].requires, [RESULTS]);
        let arm = &found["build.arm"];
        assert_eq!(
            (&arm.requires[..], &arm.env["A"][..], &arm.env["B"][..]),
            (&["big", "arm"].map(String::from)[..], "2", "1")
        );
        assert_eq!((arm.cache.as_deref(), found["build.x86"].cache.as_deref()), (None, Some("c")));
        assert_eq!((job_of("build.arm"), job_of("all")), ("build", "all"));
        // What is stored is what an older plektaro reads, too.
        assert!(!serde_json::to_string(arm).unwrap().contains("each"));
    }

    #[test]
    fn a_schedule_and_a_person_start_what_a_job_needs_too() {
        let file = "[job.build]\nrun = 'x'\non = ['pull']\n[job.night]\nrun = 'x'\nneeds = ['build']\n\
                    on = ['schedule', 'manual']\nschedule = '41 4 * * 1'\nrefs = ['refs/heads/main']\n\
                    [job.other]\nrun = 'x'\non = ['manual']\n[job.other.each.a]\n[job.other.each.b]";
        let of = |event| -> Vec<String> {
            jobs(file, event, &SharedFiles::new()).unwrap().into_iter().map(|(title, _)| title).collect()
        };
        assert!(of(Event::Push("refs/heads/main")).is_empty());
        assert_eq!(of(Event::Schedule("41 4 * * 1")), ["build", "night"]);
        assert!(of(Event::Schedule("0 0 * * *")).is_empty());
        let manual = |job, reference| of(Event::Manual { job, reference });
        assert_eq!(manual("night", "refs/heads/main"), ["build", "night"]);
        assert!(manual("night", "refs/heads/topic").is_empty() && manual("build", "refs/heads/main").is_empty());
        assert_eq!(manual("other", "refs/heads/topic"), ["other.a", "other.b"]);
        assert_eq!(manual("other.b", "refs/heads/topic"), ["other.b"]);
        assert_eq!(schedules(file).into_iter().collect::<Vec<_>>(), ["41 4 * * 1"]);
        assert_eq!(startable(file, "refs/heads/main"), ["night", "other"]);
        assert_eq!(startable(file, "refs/heads/topic"), ["other"]);
    }

    #[test]
    fn a_shared_job_says_what_runs_and_nothing_else() {
        let commit = "ab".repeat(32);
        let uses_it = |more: &str| {
            format!("[job.a]\n{more}\nuse = {{ repository = 'o/blocks', commit = '{commit}', job = 'dco' }}")
        };
        let event = Event::Push("refs/heads/main");
        let with = |file: &str, offered: Result<&str, &str>| {
            assert_eq!(uses(file).into_iter().collect::<Vec<_>>(), [("o/blocks".to_owned(), commit.clone())]);
            let offered = offered.map(str::to_owned).map_err(str::to_owned);
            jobs(file, event, &[(("o/blocks".into(), commit.clone()), offered)].into())
        };
        let offered = "[job.dco]\nrun = 'look'\nrequires = ['git']\ncache = 'theirs'\ntimeout_minutes = 5";
        let found = with(&uses_it("requires = ['fast', 'git']\ncache = 'ours'"), Ok(offered)).unwrap();
        let spec = &found[0].1;
        assert_eq!((&spec.run[..], &spec.requires[..]), ("look", &["fast", "git"].map(String::from)[..]));
        assert_eq!((spec.cache.as_deref(), spec.timeout_minutes), (Some("ours"), Some(5)));
        assert_eq!(spec.shared.as_ref().unwrap().job, "dco");
        for (file, offered, why) in [
            (uses_it("run = 'x'"), Ok(offered), "says what it runs"),
            (uses_it("image = 'x'"), Ok(offered), "says what it runs"),
            (uses_it(""), Ok(""), "has no such job"),
            (uses_it(""), Err("no such repository"), "no such repository"),
            // It cannot ask for more than to be run.
            (uses_it(""), Ok("[job.dco]\nrun = 'x'\nsecrets = ['KEY']"), "wrong at line 3"),
            (uses_it(""), Ok("[job.dco]\nrun = 'x'\nenvironment = 'production'"), "wrong at line 3"),
            (uses_it(""), Ok("[job.dco]\nrun = 'x'\nuse = {}"), "wrong at line 3"),
            // What it says is another repository's, which may be private.
            (uses_it(""), Ok("a = 1\npassword = hunter22"), "wrong at line 2"),
        ] {
            let error = with(&file, offered).unwrap_err();
            assert!(error.contains(why) && !error.contains("hunter22"), "{error}");
        }
    }

    #[test]
    fn a_file_asks_for_no_more_than_a_server_bears() {
        let of = |text: &str| jobs(text, Event::Push("refs/heads/main"), &SharedFiles::new());
        let variants = |jobs: usize, each: usize| {
            let mut text = String::new();
            for job in 0..jobs {
                text += &format!("[job.j{job}]\nrun = 'x'\n");
                (0..each).for_each(|variant| text += &format!("[job.j{job}.each.v{variant}]\n"));
            }
            text
        };
        assert_eq!(of(&variants(10, 10)).unwrap().len(), 100);
        assert!(of(&variants(10, 11)).unwrap_err().contains("100"));
        let clocks = |count: usize| -> String {
            (0..count)
                .map(|n| format!("[job.c{n}]\nrun = 'x'\non = ['schedule']\nschedule = '{n} 4 * * *'\n"))
                .collect()
        };
        assert_eq!(schedules(&clocks(SCHEDULES_MAX)).len(), SCHEDULES_MAX);
        assert!(of(&clocks(SCHEDULES_MAX + 1)).unwrap_err().contains("schedule"));
        assert!(of(&"#".repeat(FILE_MAX + 1)).is_err());
    }

    #[test]
    fn a_file_that_makes_no_sense_says_why() {
        for (text, why) in [
            ("[job.a]", "run is empty"),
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
            ("[job.'a.b']\nrun = 'x'", "a job is named"),
            ("[job.a]\nrun = 'x'\n[job.a.each.'x y']", "a variant is named"),
            ("[job.a]\nrun = 'x'\n[job.a.each.x]\nrun = 'y'", "unknown field"),
            ("[job.a]\nrun = 'x'\nenvironment = 'p'\n[job.a.each.x]", "has no variants"),
            ("[job.a]\nrun = 'x'\nschedule = '0 4 * * *'", "does not name"),
            ("[job.a]\nrun = 'x'\non = ['schedule']", "it has none"),
            ("[job.a]\nrun = 'x'\non = ['schedule']\nschedule = '* * * * * *'", "is no schedule"),
            ("[job.a]\nrun = 'x'\non = ['schedule']\nschedule = '0 0 30 2 *'", "schedule"),
        ] {
            let error = jobs(text, Event::Push("refs/heads/main"), &SharedFiles::new()).unwrap_err();
            assert!(error.contains(why), "{text}: {error}");
        }
    }
}
