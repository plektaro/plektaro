// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issues, pull requests, jobs, releases and the approval of deployments in the terminal: `plk issue`, `plk pr`,
//! `plk run`, `plk release` and `plk deploy`, in a clone, through the API of the server it came from.

use std::{io::Read, path::PathBuf};

use kernoid_runtime::{
    ensure,
    error::{Context, Result},
    format_err,
};
use plektaro_api::{
    CheckStateView, CompareView, DeploymentState, DeploymentView, DeploymentsView, IssueDetailView, IssueStateView,
    IssueView, JobRunView, PullDetailView, PullView, RefsView, ReleaseFileView, ReleaseView, StateView, VerdictView,
};
use plektaro_service::{
    Access, Deployment, Device, Payload, Remote, day, is_file_name, load_device, printable, segment,
};
use serde_json::json;

kernoid_runtime::commands! {
    /// Which clone, and how to reach its server.
    pub struct Place {
        /// The clone.
        #[arg(long, default = ".", global)]
        pub repo: PathBuf,
        /// The remote that is on the server.
        #[arg(long, default = "origin", global)]
        pub remote: String,
        /// The server, https://<host>, if it is not where the remote says – with SSH, https:// and the remote's host.
        /// The token is the password git keeps for the server, or $PLEKTARO_TOKEN, which is taken only together with this.
        #[arg(long, env = "PLEKTARO_SERVER", global)]
        server: Option<String>,
    }
}

impl Place {
    fn open(&self) -> Result<Remote> {
        let access = Access { server: self.server.clone(), token: std::env::var("PLEKTARO_TOKEN").ok() };
        Ok(Remote::open(&self.repo, &self.remote, access)?)
    }
}

kernoid_runtime::commands! {
    /// A text: given, or from a file.
    pub struct Text {
        /// What it says.
        #[arg(long, short = 'b')]
        body: Option<String>,
        /// A file with what it says; - for standard input.
        #[arg(long, conflicts = "body")]
        body_file: Option<PathBuf>,
    }
}

impl Text {
    fn read(self) -> Result<Option<String>> {
        Ok(match (self.body, self.body_file) {
            (Some(text), _) => Some(text),
            (None, Some(file)) if file.as_os_str() == "-" => {
                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text)?;
                Some(text)
            }
            (None, Some(file)) => Some(std::fs::read_to_string(&file).with_context(|| file.display().to_string())?),
            (None, None) => None,
        })
    }
}

kernoid_runtime::commands! {
    /// How to sign.
    pub struct Signing {
        /// The key's file.
        #[arg(long)]
        key: Option<PathBuf>,
        /// Do not sign it: it does not count for the rules of the work then.
        #[arg(long, conflicts = "key")]
        no_sign: bool,
    }
}

kernoid_runtime::commands! {
    /// What a review says.
    #[one_of(approve, changes)]
    pub struct Verdict {
        /// It may be merged.
        #[arg(long)]
        approve: bool,
        /// It needs changes first; say which.
        #[arg(long)]
        changes: bool,
    }
}

kernoid_runtime::commands! {
    pub enum IssueCommand {
        /// The issues, newest first, 50 at once.
        List {
            #[arg(long, default = "open", values = &["open", "closed", "all"])]
            state: String,
            /// Only those with this label.
            #[arg(long)]
            label: Option<String>,
            /// Only those with this in their title or text.
            #[arg(long)]
            search: Option<String>,
            /// Only those with a lower number: the last of the page before.
            #[arg(long)]
            before: Option<i64>,
        },
        /// An issue and what was said on it.
        View { number: i64 },
        /// Opens an issue.
        Create {
            /// What it is about: one line.
            #[arg(long, short = 't')]
            title: String,
            #[arg(flatten)]
            text: Text,
            /// A label (repeat) – only from those who may write.
            #[arg(long = "label")]
            labels: Vec<String>,
        },
        /// Changes an issue's title, text or labels.
        Edit {
            number: i64,
            #[arg(long, short = 't')]
            title: Option<String>,
            #[arg(flatten)]
            text: Text,
            /// All its labels from now on (repeat).
            #[arg(long = "label")]
            labels: Vec<String>,
            /// Takes all its labels away.
            #[arg(long, conflicts = "labels")]
            no_labels: bool,
        },
        /// Comments on an issue.
        Comment {
            number: i64,
            #[arg(flatten)]
            text: Text,
        },
        /// Closes an issue: it is done.
        Close {
            number: i64,
            /// It will not be done.
            #[arg(long)]
            dropped: bool,
        },
        /// Opens an issue again.
        Reopen { number: i64 },
    }
}

kernoid_runtime::commands! {
    pub enum PullCommand {
        /// The pull requests, newest first, 50 at once.
        List {
            #[arg(long, default = "open", values = &["open", "closed", "merged", "all"])]
            state: String,
            /// Only those with a lower number: the last of the page before.
            #[arg(long)]
            before: Option<i64>,
        },
        /// A pull request: its commits, reviews and comments, and what the rules still ask for.
        View { number: i64 },
        /// What a pull request changes, as git diff shows it.
        Diff { number: i64 },
        /// Fetches a pull request and checks out its head – the commit, no branch.
        Checkout { number: i64 },
        /// Opens a pull request for a branch that is pushed, and signs its proposal if the repository has a work.
        Create {
            /// What it is about: one line.
            #[arg(long, short = 't')]
            title: String,
            #[arg(flatten)]
            text: Text,
            /// The branch to bring it into; the default branch if not given.
            #[arg(long)]
            base: Option<String>,
            /// The branch to bring; the one checked out if not given.
            #[arg(long)]
            head: Option<String>,
            #[arg(flatten)]
            signing: Signing,
        },
        /// Signs the proposal of your own pull request, if it was opened without: reviews that count need it.
        Propose {
            number: i64,
            /// The key's file.
            #[arg(long)]
            key: Option<PathBuf>,
        },
        /// Reviews the commit you have checked out, signed if the repository has a work. It must be the head of the pull
        /// request.
        Review {
            number: i64,
            #[arg(flatten)]
            verdict: Verdict,
            /// The commit you looked at, if it is not checked out.
            #[arg(long, default = "HEAD")]
            commit: String,
            #[arg(flatten)]
            text: Text,
            #[arg(flatten)]
            signing: Signing,
        },
        /// Comments on a pull request.
        Comment {
            number: i64,
            #[arg(flatten)]
            text: Text,
        },
        /// Merges the commit you have checked out, if the rules allow it. It must be the head of the pull request.
        Merge {
            number: i64,
            /// The commit you looked at, if it is not checked out.
            #[arg(long, default = "HEAD")]
            commit: String,
            /// As one commit with every change, instead of a merge commit.
            #[arg(long)]
            squash: bool,
            /// The commit's message; one is written if not given.
            #[arg(long, short = 'm')]
            message: Option<String>,
        },
        /// Changes a pull request's title or text.
        Edit {
            number: i64,
            #[arg(long, short = 't')]
            title: Option<String>,
            #[arg(flatten)]
            text: Text,
        },
        /// Closes a pull request without merging it.
        Close { number: i64 },
        /// Opens a closed pull request again.
        Reopen { number: i64 },
    }
}

kernoid_runtime::commands! {
    /// Issues on the server this clone came from.
    pub struct Issue {
        #[arg(flatten)]
        pub place: Place,
        #[arg(command)]
        pub what: IssueCommand,
    }
}

kernoid_runtime::commands! {
    /// Pull requests on the server this clone came from: open, look at, review and merge them.
    pub struct Pull {
        #[arg(flatten)]
        pub place: Place,
        #[arg(command)]
        pub what: PullCommand,
    }
}

kernoid_runtime::commands! {
    pub enum RunCommand {
        /// Starts a job, with those it needs: one that has "manual" in `on`.
        Start {
            /// Its name; of one with variants all of them, or one as <job>.<variant>.
            job: String,
            /// The branch or tag, as it stands on the server; its default branch if missing.
            #[arg(long = "ref")]
            reference: Option<String>,
        },
    }
}

kernoid_runtime::commands! {
    /// Jobs on the server this clone came from.
    pub struct Run {
        #[arg(flatten)]
        pub place: Place,
        #[arg(command)]
        pub what: RunCommand,
    }
}

/// `plk run …`
pub async fn run(Run { place, what }: Run) -> Result<()> {
    let remote = place.open()?;
    let RunCommand::Start { job, reference } = what;
    let run: JobRunView = remote.send("POST", "runs", &json!({"job": job, "reference": reference})).await?;
    let jobs: Vec<String> = run.jobs.iter().map(|job| line(&job.title)).collect();
    println!("run {} at {} ({}): {}", run.number, line(&run.reference), short(&line(&run.commit)), jobs.join(", "));
    println!("{}", remote.page(&format!("runs/{}", run.number)));
    Ok(())
}

kernoid_runtime::commands! {
    pub enum ReleaseCommand {
        /// The releases, newest first, 30 at once.
        List {
            /// Leaves out so many of the newest: how many the pages before had.
            #[arg(long, default = "0")]
            skip: u32,
        },
        /// A release: its commit, its notes and its files with their SHA-256.
        View { tag: String },
        /// Publishes a release of a tag that is pushed, with files. If a file does not get there, nothing is published.
        Create {
            tag: String,
            /// Its title; the tag if not given.
            #[arg(long, short = 't')]
            title: Option<String>,
            #[arg(flatten)]
            text: Text,
            /// A file (repeat).
            #[arg(long = "file", short = 'f')]
            files: Vec<PathBuf>,
            /// It is not meant for everyone yet.
            #[arg(long)]
            prerelease: bool,
            /// Keeps it as a draft, which only those who may write see.
            #[arg(long)]
            draft: bool,
        },
        /// Sends files to a draft, in place of those of the same name.
        Add { tag: String, files: Vec<PathBuf> },
        /// Publishes a draft: its files never change from then on.
        Publish { tag: String },
        /// Changes what a release says.
        Edit {
            tag: String,
            #[arg(long, short = 't')]
            title: Option<String>,
            #[arg(flatten)]
            text: Text,
        },
        /// Fetches a release's files, and checks them.
        Download {
            tag: String,
            /// Only these of its files.
            files: Vec<String>,
            /// Where to.
            #[arg(long, default = ".")]
            to: PathBuf,
        },
        /// Removes a release with its files; the tag stays.
        Delete {
            tag: String,
            /// Even one that is published, which only the repository's admins may.
            #[arg(long)]
            published: bool,
        },
    }
}

kernoid_runtime::commands! {
    /// Releases on the server this clone came from.
    pub struct Release {
        #[arg(flatten)]
        pub place: Place,
        #[arg(command)]
        pub what: ReleaseCommand,
    }
}

fn release_line(release: &ReleaseView) -> String {
    let state = match (release.published, release.prerelease) {
        (None, _) => "draft",
        (Some(_), true) => "prerelease",
        (Some(_), false) => "published",
    };
    format!("{}\t{state}\t{}", line(&release.tag), line(&release.title))
}

/// What to send: each file with its name in the release.
fn named(files: &[PathBuf]) -> Result<Vec<(String, &PathBuf)>> {
    let mut found: Vec<(String, &PathBuf)> = Vec::new();
    for file in files {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        ensure!(
            is_file_name(name),
            "{}: a file of a release is named with letters, digits, '.', '-', '_', '+' and '~'",
            file.display()
        );
        ensure!(file.is_file(), "{} is no file", file.display());
        ensure!(!found.iter().any(|(n, _)| n == name), "two files are named {name}");
        found.push((name.to_owned(), file));
    }
    Ok(found)
}

async fn send_files(remote: &Remote, at: &str, files: &[(String, &PathBuf)]) -> Result<()> {
    for (name, file) in files {
        let sent: ReleaseFileView = remote.send_file(&format!("{at}/files/{}", segment(name)), file).await?;
        println!("sent {name}\t{}", line(&sent.sha256));
    }
    Ok(())
}

/// `plk release …`
pub async fn release(Release { place, what }: Release) -> Result<()> {
    let remote = place.open()?;
    let at = |tag: &str| format!("releases/{}", segment(tag));
    let page = |tag: &str| remote.page(&format!("releases/tag/{}", segment(tag)));
    let publish = json!({"publish": true});
    match what {
        ReleaseCommand::List { skip } => {
            let found: Vec<ReleaseView> = remote.get("releases", &[("skip", skip.to_string())]).await?;
            found.iter().for_each(|release| println!("{}", release_line(release)));
        }
        ReleaseCommand::View { tag } => {
            let release: ReleaseView = remote.get(&at(&tag), &[]).await?;
            println!("{}", release_line(&release));
            println!("{}", page(&tag));
            println!("commit {}", line(&release.commit));
            match &release.tag_commit {
                Some(commit) if *commit == release.commit => {}
                Some(commit) => println!("the tag names another commit by now: {}", line(commit)),
                None => println!("the tag is gone"),
            }
            for file in &release.files {
                println!("{}  {}\t{} bytes", line(&file.sha256), line(&file.name), file.size);
            }
            said(&release.author, "wrote", release.published.unwrap_or(release.created), &release.notes);
        }
        ReleaseCommand::Create { tag, title, text, files, prerelease, draft } => {
            let files = named(&files)?;
            let notes = text.read()?.unwrap_or_default();
            let body =
                json!({"tag": tag, "title": title.unwrap_or_default(), "notes": notes, "prerelease": prerelease});
            let _: ReleaseView = remote.send("POST", "releases", &body).await?;
            let done = async {
                send_files(&remote, &at(&tag), &files).await?;
                Ok(if draft {
                    remote.get::<ReleaseView>(&at(&tag), &[]).await?
                } else {
                    remote.send("PATCH", &at(&tag), &publish).await?
                })
            };
            match done.await {
                Ok(release) => println!("{}\n{}", release_line(&release), page(&tag)),
                Err::<ReleaseView, kernoid_runtime::error::Error>(error) => {
                    // The server refuses if it was published after all, and only the answer was lost.
                    let draft: Result<ReleaseView, _> = remote.get(&at(&tag), &[]).await;
                    let gone = match draft {
                        Ok(release) if release.published.is_none() => {
                            remote.send::<()>("DELETE", &at(&tag), &json!({})).await.is_ok()
                        }
                        _ => false,
                    };
                    let left = if gone { "nothing is published" } else { "look at what is there: plk release view" };
                    return Err(error.context(left));
                }
            }
        }
        ReleaseCommand::Add { tag, files } => {
            ensure!(!files.is_empty(), "which files?");
            send_files(&remote, &at(&tag), &named(&files)?).await?;
        }
        ReleaseCommand::Publish { tag } => {
            let release: ReleaseView = remote.send("PATCH", &at(&tag), &publish).await?;
            println!("{}\n{}", release_line(&release), page(&tag));
        }
        ReleaseCommand::Edit { tag, title, text } => {
            let text = text.read()?;
            ensure!(title.is_some() || text.is_some(), "nothing to change");
            let body = json!({"title": title, "notes": text});
            println!("{}", release_line(&remote.send::<ReleaseView>("PATCH", &at(&tag), &body).await?));
        }
        ReleaseCommand::Download { tag, files, to } => {
            let release: ReleaseView = remote.get(&at(&tag), &[]).await?;
            if let Some(missing) = files.iter().find(|name| !release.files.iter().any(|f| f.name == **name)) {
                return Err(format_err!("{} has no file {missing}", line(&tag)));
            }
            for file in release.files.iter().filter(|f| files.is_empty() || files.contains(&f.name)) {
                // It becomes a path here, whatever the server says.
                ensure!(is_file_name(&file.name), "not the name of a file: {}", line(&file.name));
                let from = format!("{}/files/{}", at(&tag), segment(&file.name));
                remote.fetch_file(&from, &file.sha256, &to.join(&file.name)).await?;
                println!("{}  {}", line(&file.sha256), file.name);
            }
        }
        ReleaseCommand::Delete { tag, published } => {
            let release: ReleaseView = remote.get(&at(&tag), &[]).await?;
            ensure!(
                published || release.published.is_none(),
                "{} is published: whoever uses its files loses them – with --published it goes all the same",
                line(&tag)
            );
            remote.send::<()>("DELETE", &at(&tag), &json!({})).await?;
            println!("removed the release {}; the tag is still there", line(&tag));
        }
    }
    Ok(())
}

/// One line of text from the server.
fn line(text: &str) -> String {
    printable(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn who(handle: &Option<String>) -> String {
    handle.as_deref().map(line).unwrap_or_else(|| "someone".into())
}

fn short(commit: &str) -> &str {
    commit.get(..10).unwrap_or(commit)
}

/// What someone said, indented below who did.
fn said(author: &Option<String>, what: &str, at: i64, text: &str) {
    println!("\n{} {what} · {}", who(author), day(at));
    for row in printable(text.trim()).lines() {
        println!("  {row}");
    }
}

fn issue_state(state: IssueStateView) -> &'static str {
    match state {
        IssueStateView::Open => "open",
        IssueStateView::Done => "done",
        IssueStateView::Dropped => "dropped",
    }
}

fn pull_state(state: StateView) -> &'static str {
    match state {
        StateView::Open => "open",
        StateView::Closed => "closed",
        StateView::Merged => "merged",
    }
}

fn issue_line(issue: &IssueView) -> String {
    let labels: String = issue.labels.iter().map(|l| format!(" [{}]", line(l))).collect();
    format!("#{}\t{}\t{}{labels}", issue.number, issue_state(issue.state), line(&issue.title))
}

fn pull_line(pull: &PullView) -> String {
    let (head, base) = (line(&pull.head), line(&pull.base));
    format!("#{}\t{}\t{}\t{head} → {base}", pull.number, pull_state(pull.state), line(&pull.title))
}

/// `plk issue …`
pub async fn issue(Issue { place, what }: Issue) -> Result<()> {
    let remote = place.open()?;
    let change = async |number: i64, body: serde_json::Value| -> Result<()> {
        let issue: IssueView = remote.send("PATCH", &format!("issues/{number}"), &body).await?;
        println!("{}", issue_line(&issue));
        Ok(())
    };
    match what {
        IssueCommand::List { state, label, search, before } => {
            let mut query = vec![("state", state)];
            query.extend(label.map(|l| ("label", l)));
            query.extend(search.map(|q| ("q", q)));
            query.extend(before.map(|b| ("before", b.to_string())));
            let issues: Vec<IssueView> = remote.get("issues", &query).await?;
            issues.iter().for_each(|issue| println!("{}", issue_line(issue)));
        }
        IssueCommand::View { number } => {
            let IssueDetailView { issue, comments, .. } = remote.get(&format!("issues/{number}"), &[]).await?;
            println!("{}", issue_line(&issue));
            println!("{}", remote.page(&format!("issues/{number}")));
            said(&issue.author, "opened it", issue.created, &issue.body);
            comments.iter().for_each(|c| said(&c.author, "commented", c.created, &c.body));
        }
        IssueCommand::Create { title, text, labels } => {
            let body = json!({"title": title, "body": text.read()?.unwrap_or_default(), "labels": labels});
            let issue: IssueView = remote.send("POST", "issues", &body).await?;
            println!("{}", issue_line(&issue));
            println!("{}", remote.page(&format!("issues/{}", issue.number)));
        }
        IssueCommand::Edit { number, title, text, labels, no_labels } => {
            let labels = (no_labels || !labels.is_empty()).then_some(labels);
            let text = text.read()?;
            ensure!(title.is_some() || text.is_some() || labels.is_some(), "nothing to change");
            change(number, json!({"title": title, "body": text, "labels": labels})).await?;
        }
        IssueCommand::Comment { number, text } => {
            let text = text.read()?.context("--body or --body-file")?;
            let _: serde_json::Value =
                remote.send("POST", &format!("issues/{number}/comments"), &json!({"body": text})).await?;
            println!("commented on #{number}");
        }
        IssueCommand::Close { number, dropped } => {
            change(number, json!({"state": if dropped { "dropped" } else { "done" }})).await?;
        }
        IssueCommand::Reopen { number } => change(number, json!({"state": "open"})).await?,
    }
    Ok(())
}

/// The commits a pull request spans.
fn span(detail: &PullDetailView) -> Result<&CompareView> {
    detail.compare.as_ref().context("its branches are gone")
}

/// This device's key for a signature – none if the repository has no work, or `--no-sign` says so.
async fn signs(remote: &Remote, signing: Signing) -> Result<Option<Device>> {
    if signing.no_sign || !remote.has_work().await? {
        return Ok(None);
    }
    let key = crate::key_file(signing.key)?;
    let device = load_device(&key);
    Ok(Some(device.context("this repository's work wants it signed: make a key with plk key new, or give --no-sign")?))
}

/// Signs the proposal to bring `head`, at `commit`, into `base`: the record.
async fn proposal(
    remote: &Remote,
    device: &mut Device,
    title: &str,
    (base, head): (&str, &str),
    commit: &str,
) -> Result<String> {
    let payload = serde_json::from_value::<Payload>(json!({
        "kind": "proposal", "title": title, "from": format!("refs/heads/{head}"),
        "into": format!("refs/heads/{base}"), "head": format!("git:{commit}"),
    }))?;
    Ok(remote.sign(device, &payload, |_| Ok(())).await?)
}

/// Makes a signed proposal that of a pull request.
async fn link(remote: &Remote, number: i64, record: &str) -> Result<()> {
    let pull: PullView = remote.send("POST", &format!("pulls/{number}/proposal"), &json!({"record": record})).await?;
    println!("signed its proposal {}", line(pull.proposal.as_deref().unwrap_or_default()));
    Ok(())
}

/// Checks that this clone's `branch` is what the server has, so that one signs what one has.
fn pushed(remote: &Remote, branch: &str, there: &str) -> Result<()> {
    let here = remote.commit(&format!("refs/heads/{branch}"))?;
    ensure!(
        here == there,
        "{branch} is at {} here and at {} on the server: push or pull it first",
        short(&here),
        short(&line(there))
    );
    Ok(())
}

/// The commit one looked at, which must be the pull request's head: one answers for what one saw, not for what the
/// server says the head is by now.
fn seen(remote: &Remote, detail: &PullDetailView, commit: String) -> Result<String> {
    let (number, head) = (detail.pull.number, &span(detail)?.head_commit);
    // Its full id, as plk pr view shows it, needs no commit in this clone.
    if commit == *head {
        return Ok(commit);
    }
    let seen = remote.commit(&commit)?;
    ensure!(
        seen == *head,
        "{commit} is {}, but #{number} is at {}: look at that first, with plk pr checkout {number}",
        short(&seen),
        short(&line(head))
    );
    Ok(seen)
}

fn show(remote: &Remote, detail: &PullDetailView) {
    let pull = &detail.pull;
    println!("{}", pull_line(pull));
    println!("{}", remote.page(&format!("pull/{}", pull.number)));
    let head = detail.compare.as_ref().map(|c| c.head_commit.as_str());
    match &detail.compare {
        Some(compare) => {
            println!("head {}", line(&compare.head_commit));
            for commit in &compare.commits {
                println!("  {} {}", short(&line(&commit.id)), line(&commit.summary));
            }
            if compare.total > compare.commits.len() {
                println!("  … {} in all", compare.total);
            }
            if let Some(mergeable) = compare.mergeable.as_ref().filter(|m| !m.clean) {
                let files: Vec<String> = mergeable.conflicts.iter().map(|f| line(f)).collect();
                println!("conflicts: {}", files.join(", "));
            }
        }
        None => println!("its branches are gone"),
    }
    if let Some(rules) = &detail.rules {
        println!("{}", if pull.proposal.is_some() { "proposal signed" } else { "proposal not signed yet" });
        for check in &rules.checks {
            let state = match check.state {
                CheckStateView::Done => "done",
                CheckStateView::Failed => "failed",
                CheckStateView::Missing => "no result yet",
            };
            println!("check {}: {state}", line(&check.name));
        }
        if let Some(why) = &rules.refused {
            println!("may not be merged yet: {}", line(why));
        }
    }
    if detail.jobs_wait {
        println!("its jobs have not started yet: those of other pull requests of {} go first", line(&pull.head));
    }
    said(&pull.author, "opened it", pull.created, &pull.body);
    let mut talk: Vec<(i64, &Option<String>, String, &str)> = Vec::new();
    for review in &detail.reviews {
        let verdict = match review.verdict {
            VerdictView::Approve => "approved",
            VerdictView::Changes => "asked for changes to",
            VerdictView::Comment => "reviewed",
        };
        let signed = match &review.signer {
            Some(signer) => format!(", signed by {}", line(signer)),
            None => ", not signed".into(),
        };
        let earlier = if head == Some(review.commit.as_str()) { "" } else { " (an earlier commit)" };
        let commit = line(&review.commit);
        let what = format!("{verdict} {}{earlier}{signed}", short(&commit));
        talk.push((review.created, &review.author, what, &review.body));
    }
    for comment in &detail.comments {
        let what = match (&comment.path, comment.line) {
            (Some(path), Some(at)) => format!("on {}:{at}", line(path)),
            _ => "commented".into(),
        };
        talk.push((comment.created, &comment.author, what, &comment.body));
    }
    talk.sort_by_key(|(at, ..)| *at);
    talk.iter().for_each(|(at, author, what, text)| said(author, what, *at, text));
}

/// `plk pr …`
pub async fn pull(Pull { place, what }: Pull) -> Result<()> {
    let remote = place.open()?;
    let detail = async |number: i64| remote.get::<PullDetailView>(&format!("pulls/{number}"), &[]).await;
    let change = async |number: i64, body: serde_json::Value| -> Result<()> {
        let pull: PullView = remote.send("PATCH", &format!("pulls/{number}"), &body).await?;
        println!("{}", pull_line(&pull));
        Ok(())
    };
    match what {
        PullCommand::List { state, before } => {
            let mut query = vec![("state", state)];
            query.extend(before.map(|b| ("before", b.to_string())));
            let pulls: Vec<PullView> = remote.get("pulls", &query).await?;
            pulls.iter().for_each(|pull| println!("{}", pull_line(pull)));
        }
        PullCommand::View { number } => show(&remote, &detail(number).await?),
        PullCommand::Diff { number } => {
            let detail = detail(number).await?;
            let CompareView { base_commit, head_commit, .. } = span(&detail)?;
            remote.fetch(&[&detail.pull.base, &detail.pull.head], &[base_commit, head_commit])?;
            remote.show_diff(base_commit, head_commit)?;
        }
        PullCommand::Checkout { number } => {
            let detail = detail(number).await?;
            let head = &span(&detail)?.head_commit;
            remote.fetch(&[&detail.pull.head], &[head])?;
            remote.check_out(head)?;
            println!("#{number} at {}, on no branch – git switch - goes back", short(head));
        }
        PullCommand::Create { title, text, base, head, signing } => {
            let head = head.map_or_else(|| remote.branch(), Ok)?;
            let refs: RefsView = remote.get("refs", &[]).await?;
            let there = refs.branches.iter().find(|b| b.name == head);
            let commit = &there.with_context(|| format!("push {head} first: the server has no such branch"))?.commit;
            pushed(&remote, &head, commit)?;
            let base = base.or(refs.default).context("the repository has no default branch: give --base")?;
            // Signed before anything is opened: what is wrong with the key shows now.
            let record = match signs(&remote, signing).await? {
                Some(mut device) => Some(proposal(&remote, &mut device, &title, (&base, &head), commit).await?),
                None => None,
            };
            let body = json!({"title": title, "body": text.read()?.unwrap_or_default(), "base": base, "head": head});
            let pull: PullView = remote.send("POST", "pulls", &body).await?;
            println!("{}", pull_line(&pull));
            println!("{}", remote.page(&format!("pull/{}", pull.number)));
            if let Some(record) = record {
                link(&remote, pull.number, &record).await.with_context(|| {
                    format!("it is open, but without its proposal; again with: plk pr propose {}", pull.number)
                })?;
            }
        }
        PullCommand::Propose { number, key } => {
            let PullDetailView { pull, compare, .. } = detail(number).await?;
            let head = compare.context("its branches are gone")?.head_commit;
            pushed(&remote, &pull.head, &head)?;
            let mut device = crate::device(key)?;
            let record = proposal(&remote, &mut device, &pull.title, (&pull.base, &pull.head), &head).await?;
            link(&remote, number, &record).await?;
        }
        PullCommand::Review { number, verdict: Verdict { approve, .. }, commit, text, signing } => {
            let detail = detail(number).await?;
            let seen = seen(&remote, &detail, commit)?;
            let text = text.read()?.unwrap_or_default().trim().to_owned();
            let verdict = if approve { "approve" } else { "changes" };
            let record = match signs(&remote, signing).await? {
                None => None,
                Some(mut device) => {
                    let pull = &detail.pull;
                    let proposal = pull.proposal.clone().with_context(|| {
                        format!(
                            "its author has not signed its proposal yet (plk pr propose {number}); or give --no-sign"
                        )
                    })?;
                    let mut event = json!({"kind": "review", "proposal": proposal, "head": format!("git:{seen}"), "verdict": verdict});
                    if !text.is_empty() {
                        event["text"] = json!(text);
                    }
                    let into = format!("refs/heads/{}", pull.base);
                    let id = proposal.parse().map_err(|_| format_err!("not a proposal's id"))?;
                    // What the server shows as the pull request is what the signed log has as its proposal.
                    let check = |verifier: &plektaro_service::Verifier| match verifier.proposal(&id) {
                        None => Err("the log has no such proposal".to_owned()),
                        Some(p) if p.into != into => Err(format!("its proposal is into {}, not {into}", p.into)),
                        Some(p) if pull.author.as_ref().is_some_and(|author| *author != p.author) => {
                            Err(format!("its proposal is {}'s", p.author))
                        }
                        Some(_) => Ok(()),
                    };
                    Some(remote.sign(&mut device, &serde_json::from_value(event)?, check).await?)
                }
            };
            let signed = if record.is_some() { "signed" } else { "not signed" };
            let body = json!({"head": seen, "verdict": verdict, "body": text, "record": record});
            let _: serde_json::Value = remote.send("POST", &format!("pulls/{number}/reviews"), &body).await?;
            let done = if approve { "approved" } else { "asked for changes to" };
            println!("{done} #{number} at {}, {signed}", short(&seen));
        }
        PullCommand::Comment { number, text } => {
            let text = text.read()?.context("--body or --body-file")?;
            let _: serde_json::Value =
                remote.send("POST", &format!("pulls/{number}/comments"), &json!({"body": text})).await?;
            println!("commented on #{number}");
        }
        PullCommand::Merge { number, commit, squash, message } => {
            let head = seen(&remote, &detail(number).await?, commit)?;
            let method = if squash { "squash" } else { "merge" };
            let body = json!({"head": head, "method": method, "message": message});
            let pull: PullView = remote.send("POST", &format!("pulls/{number}/merge"), &body).await?;
            println!("{}", pull_line(&pull));
            println!("as {}", line(pull.merge_commit.as_deref().unwrap_or_default()));
        }
        PullCommand::Edit { number, title, text } => {
            let text = text.read()?;
            ensure!(title.is_some() || text.is_some(), "nothing to change");
            change(number, json!({"title": title, "body": text})).await?;
        }
        PullCommand::Close { number } => change(number, json!({"state": "closed"})).await?,
        PullCommand::Reopen { number } => change(number, json!({"state": "open"})).await?,
    }
    Ok(())
}

fn deployment_line(deployment: &DeploymentView) -> String {
    let state = match deployment.state {
        DeploymentState::Waiting => "waiting",
        DeploymentState::Approved => "approved",
        DeploymentState::Done => "done",
        DeploymentState::Failed => "failed",
        DeploymentState::Unknown => "unknown",
    };
    let (environment, commit) = (line(&deployment.environment), line(&deployment.commit));
    format!("{}\t{state}\t{environment}\t{}\t{}", line(&deployment.id), short(&commit), line(&deployment.requester))
}

/// The deployment `request` as the signed log has it. What the server says of it is not asked.
fn signed(remote: &Remote, request: &str) -> Result<Deployment> {
    let id = request.parse().map_err(|_| format_err!("not the id of a request, sha256:… whole: plk deploy list"))?;
    remote.work()?.verifier().deployment(&id).context("the work's log has no such deployment")
}

/// What an approval of it is of.
fn show_deployment(deployment: &Deployment) {
    println!("{} to {}", line(&deployment.commit), line(&deployment.environment));
    let asked = day((deployment.wall_ms / 1000) as i64);
    println!("{} asked · {asked}", line(&deployment.requester));
    if let Some(run) = &deployment.run {
        println!("run {} {}", line(&run.id), line(&run.url));
    }
    for built in &deployment.results {
        println!("{}  {}/{}", line(&built.sha256), line(&built.job), line(&built.name));
    }
}

/// `plk deploy list`
pub async fn deployments(place: Place) -> Result<()> {
    let found: DeploymentsView = place.open()?.get("deployments", &[]).await?;
    found.deployments.iter().for_each(|deployment| println!("{}", deployment_line(deployment)));
    Ok(())
}

/// `plk deploy view`
pub async fn deployment(place: Place, request: &str) -> Result<()> {
    let remote = place.open()?;
    let deployment = signed(&remote, request)?;
    let all: DeploymentsView = remote.get("deployments", &[]).await?;
    let there = all.deployments.iter().find(|d| d.id == deployment.request.to_string());
    if let Some(there) = there {
        println!("{}", deployment_line(there));
    }
    println!("{}", remote.page("deployments"));
    show_deployment(&deployment);
    for approval in &deployment.approvals {
        let withdrawn = if approval.withdrawn { ", withdrawn" } else { "" };
        println!("{} approved · {}{withdrawn}", line(&approval.handle), day((approval.wall_ms / 1000) as i64));
    }
    if let Some(there) = there {
        for shared in &there.shared {
            let (repository, commit) = (line(&shared.repository), line(&shared.commit));
            println!("the server says it runs {} of {repository} at {commit}", line(&shared.job));
        }
        if !matches!(there.state, DeploymentState::Done | DeploymentState::Failed) {
            there.reasons.iter().for_each(|why| println!("{}", line(why)));
        }
    }
    Ok(())
}

/// `plk deploy approve`
pub async fn approve(place: Place, request: &str, device: &mut Device) -> Result<()> {
    let remote = place.open()?;
    let deployment = signed(&remote, request)?;
    let request = deployment.request.to_string();
    let payload = Payload::Approval { request: request.clone(), expires: None };
    let record = remote.sign(device, &payload, |_| Ok(())).await?;
    let path = format!("deployments/{}/approvals", segment(&request));
    let now: DeploymentView = remote.send("POST", &path, &json!({"record": record})).await?;
    show_deployment(&deployment);
    println!("you approved it");
    if now.state == DeploymentState::Waiting {
        now.reasons.iter().for_each(|why| println!("still waiting: {}", line(why)));
    }
    Ok(())
}

/// `plk deploy withdraw`
pub async fn withdraw(place: Place, request: &str, device: &mut Device) -> Result<()> {
    let remote = place.open()?;
    let deployment = signed(&remote, request)?;
    let work = remote.work()?;
    let own = work.verifier().holder(&device.key_id()).context("this device's key is not one of the work's")?;
    // All that stand: one left behind would still count.
    let standing: Vec<_> = deployment.approvals.iter().filter(|a| a.handle == own && !a.withdrawn).collect();
    ensure!(!standing.is_empty(), "there is no approval of {own}'s to withdraw");
    let path = format!("deployments/{}/withdrawals", segment(&deployment.request.to_string()));
    for approval in standing {
        let payload = Payload::ApprovalWithdrawn { approval: approval.event.to_string() };
        let record = remote.sign(device, &payload, |_| Ok(())).await?;
        let _: DeploymentView = remote.send("POST", &path, &json!({"record": record})).await?;
    }
    println!("withdrew your approval");
    Ok(())
}
