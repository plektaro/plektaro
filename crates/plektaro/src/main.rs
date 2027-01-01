// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command line of plektaro: the terminal interface, the API with Git and the web app, the API's description, the
//! verifier of a work's log, this device's key and the events it signs, the hook that checks every push, the accounts of
//! a server and Git over SSH behind OpenSSH's sshd.

use std::{
    ffi::OsString,
    io::{BufRead, Read},
    net::IpAddr,
    num::{NonZeroU32, NonZeroU64},
    path::PathBuf,
    str::FromStr,
    time::Duration,
};

use kernoid_runner::{Client, Config, Credentials};
use kernoid_runtime::{
    bail,
    cli::{self, Stop},
    ensure,
    error::{Context, Error, Result},
    format_err,
};
use plektaro_api::{LoginSettings, Mode};
use plektaro_service::{
    Accounts, Answer, DeployOutcome, DeployRequest, Device, Import, Jobs, LocalWork, Outcome, Payload, RefChange,
    RuleSet, Run, ServerPush, Storage, StorageLimits, Workspace, authorized_key, default_key_file, import, keep_merged,
    load_device, merge_remote_log, new_device, note_push, post_receive, pre_receive, push_done, report_deployment,
    request_deployment, server_key_file, ssh_command, start_jobs, wait_for_approval,
};

use tokio_util::sync::CancellationToken;

mod adopt;
mod forge;
mod runner;

/// The licences of what others made and is in the program (`scripts/licenses.py`); the web app brings its own.
const LICENSES: &str = include_str!("../licenses.txt");

/// The licences of the program and of the web app in it.
fn licenses() -> String {
    // Without a build of web/ there is nothing of it in the program either.
    let web = plektaro_api::WEB_APP.get("licenses.txt").and_then(|file| std::str::from_utf8(file.data()).ok());
    web.map_or(LICENSES.to_owned(), |web| format!("{LICENSES}{}\n{web}", "-".repeat(80)))
}

kernoid_runtime::commands! {
    /// Where every work comes together: branches, merges and signed approvals for any kind of work.
    struct Cli {
        #[arg(command)]
        command: Command,
    }
}

kernoid_runtime::commands! {
    enum Command {
        /// The terminal interface: the repositories in a server's folder.
        Tui {
            /// The folder of the repositories.
            #[arg(long, default = "plektaro-data")]
            data: PathBuf,
        },
        /// The API, Git's smart HTTP protocol and the web app. With accounts unless --open; plain HTTP – put a proxy with
        /// TLS in front of a server others reach (OPEN: TLS of its own).
        Serve {
            /// The address to listen at.
            #[arg(long, default = "127.0.0.1")]
            host: IpAddr,
            /// The port.
            #[arg(long, default = "18100")]
            port: u16,
            /// The folder of the repositories and accounts, made if it is missing. OPEN: a default per platform.
            #[arg(long, default = "plektaro-data")]
            data: PathBuf,
            /// Do not check pushes against the works' rules.
            #[arg(long)]
            no_rules: bool,
            /// No accounts: everyone may do everything. Only on 127.0.0.1 or ::1.
            #[arg(long)]
            open: bool,
            /// Where people reach this server, e.g. https://code.example.org – needed for the login.
            #[arg(long, env = "PLEKTARO_PUBLIC_URL")]
            public_url: Option<String>,
            /// The OpenID provider people log in with, e.g. a kernoid: https://id.example.org.
            #[arg(long, env = "PLEKTARO_OIDC_ISSUER", requires = "public_url", requires = "oidc_client_id")]
            oidc_issuer: Option<String>,
            /// The server's application at the provider; its redirect URI is <public-url>/auth/callback.
            #[arg(long, env = "PLEKTARO_OIDC_CLIENT_ID")]
            oidc_client_id: Option<String>,
            /// A file with the application's secret; without it, a public client.
            #[arg(long, env = "PLEKTARO_OIDC_CLIENT_SECRET_FILE")]
            oidc_client_secret_file: Option<PathBuf>,
            /// Let the provider be reached over plain HTTP and at private addresses – for development only.
            #[arg(long)]
            oidc_allow_private: bool,
            /// Reach the provider through the proxy the environment names (HTTPS_PROXY), for servers that reach the internet
            /// only so. The proxy then has to refuse names that lead to private addresses.
            #[arg(long)]
            oidc_trust_proxy: bool,
            /// A file with the token the provider's directory sends (SCIM, at <public-url>/scim/v2): who is not active there
            /// is then kept out here, with their tokens and SSH keys. At least 32 characters: openssl rand -hex 32.
            #[arg(long, env = "PLEKTARO_SCIM_TOKEN_FILE", requires = "oidc_issuer")]
            scim_token_file: Option<PathBuf>,
            #[arg(flatten)]
            database: DatabaseArg,
            /// Where large files (Git LFS) are kept: s3://bucket/prefix, with AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY,
            /// AWS_REGION and AWS_ENDPOINT_URL (for stores other than Amazon's; AWS_ALLOW_HTTP=true for plain HTTP on the
            /// same machine) in the environment; without it, the folder's .plektaro/blobs.
            #[arg(long, env = "PLEKTARO_BLOBS")]
            blobs: Option<String>,
            /// The largest object of Git LFS, and the largest file of a release, the server takes, in bytes; without it, any.
            #[arg(long)]
            max_blob_size: Option<u64>,
            /// Send every large file through the server – for S3 that clients cannot reach. Without it, clients fetch
            /// and send them from and to S3 directly, with links the server signs.
            #[arg(long)]
            no_blob_links: bool,
            /// The largest push over HTTP or SSH, in MiB as it is sent; 0 is no limit.
            #[arg(long, env = "PLEKTARO_MAX_PUSH", default = "2048", value_name = "MIB")]
            max_push: u32,
            /// How much the server keeps for one owner, a person or an organisation, in MiB: repositories, and the files of
            /// Git LFS, releases and jobs; 0 is no limit.
            #[arg(long, env = "PLEKTARO_MAX_OWNER", default = "51200", value_name = "MIB")]
            max_owner: u32,
            /// How many runs of one owner's jobs may wait or go on at the same time; 0 is no limit.
            #[arg(long, env = "PLEKTARO_MAX_RUNS", default = "500")]
            max_runs: u32,
            /// How much is kept of the logs of one owner's jobs, in MiB; then the oldest go. 0 is no limit.
            #[arg(long, env = "PLEKTARO_MAX_LOGS", default = "2048", value_name = "MIB")]
            max_logs: u32,
            /// How many requests one address may send in a second, after 1000 at once; 0 is no limit.
            #[arg(long, env = "PLEKTARO_MAX_REQUESTS", default = "50")]
            max_requests: u32,
            /// How many requests over HTTP have git at work at the same time – one address a quarter of them –; the others
            /// wait up to half a minute. 0 is no limit.
            #[arg(long, env = "PLEKTARO_MAX_GIT", default = "32")]
            max_git: u32,
            /// The proxies in front of the server, as networks with commas between them: only what these say in
            /// X-Forwarded-For is believed.
            #[arg(long, env = "PLEKTARO_TRUSTED_PROXIES", default = "127.0.0.0/8,::1/128", value_name = "NETWORKS")]
            trusted_proxies: String,
            /// How many days the server keeps what jobs built (RFC 0002, 7), in the same place as large files.
            #[arg(long, env = "PLEKTARO_KEEP_RESULTS", default = "30", value_name = "DAYS")]
            keep_results: NonZeroU32,
            /// Say so when the last `plektaro backup` is older than this many hours, or there is none: at /api/v1/backup, for
            /// whatever tells you, and in the web app.
            #[arg(long, env = "PLEKTARO_BACKUP_WITHIN", value_name = "HOURS")]
            backup_within: Option<NonZeroU32>,
            /// The same for the copies on another machine, which `plektaro backup-copied` notes.
            #[arg(long, env = "PLEKTARO_BACKUP_COPIES", requires = "backup_within")]
            backup_copies: bool,
        },
        /// The accounts of a server, for its operator – who works on the server's folder directly.
        Account {
            #[arg(flatten)]
            what: Account,
        },
        /// Brings a repository over from GitHub: its branches and tags, issues, labels, pull requests, reviews and comments,
        /// with their numbers. For a server's operator, who works on its folder directly; the server may run meanwhile.
        /// A token that may read the repository comes from $GITHUB_TOKEN or a file: private ones need it, and without it
        /// GitHub answers 60 requests an hour.
        Import {
            /// The repository there: <owner>/<name>.
            source: String,
            /// The repository here, which must not exist: <owner>/<name>.
            #[arg(long)]
            into: String,
            /// The server's folder.
            #[arg(long, default = "plektaro-data")]
            data: PathBuf,
            #[arg(flatten)]
            database: DatabaseArg,
            /// Whose account here a login there is, <login>=<handle> (repeat). Others stay <login>@github.com.
            #[arg(long = "person")]
            people: Vec<String>,
            /// Only those with a permission see it; without --private or --public, as on GitHub.
            #[arg(long, conflicts = "public")]
            private: bool,
            /// Everyone sees it.
            #[arg(long)]
            public: bool,
            /// A file with the token.
            #[arg(long)]
            token_file: Option<PathBuf>,
            /// A SHA-1 repository stays one, with the ids it has. Without this it becomes a SHA-256 one, with new ids.
            #[arg(long)]
            keep_ids: bool,
            /// Where the server keeps large files, as for serve.
            #[arg(long, env = "PLEKTARO_BLOBS")]
            blobs: Option<String>,
            /// The largest file in Git LFS or of a release that comes along, in bytes; without it, any.
            #[arg(long)]
            max_blob_size: Option<u64>,
            /// The API of a GitHub Enterprise server: https://<host>/api/v3.
            #[arg(long, default = plektaro_service::GITHUB_API)]
            api: String,
        },
        /// Converts a repository of the server from SHA-1 to SHA-256, which a work with rules needs. Its commits get new ids;
        /// pull requests, runs and releases follow them, and the old ids are still found. Stop the server first. The
        /// repository stays as it was in .plektaro/converted.
        Convert {
            /// The repository: <owner>/<name>.
            repo: String,
            /// The server's folder.
            #[arg(long, default = "plektaro-data")]
            data: PathBuf,
            #[arg(flatten)]
            database: DatabaseArg,
            /// If it has a work: convert it without its log, whose signed records name the old ids.
            #[arg(long)]
            leave_log: bool,
        },
        /// Backs up a server that keeps its database in its folder: the database, the keys, every repository and the large
        /// files, into a new folder plektaro-<time>. The server may run meanwhile. Run it as the server's user. A backup
        /// holds the server's keys: keep it as safe as the server.
        Backup {
            /// The server's folder.
            #[arg(long, default = "plektaro-data")]
            data: PathBuf,
            /// The folder the backups go to, made if it is missing.
            #[arg(long)]
            to: PathBuf,
            /// Keep this many of the newest backups there and delete the older ones; without it, all stay.
            #[arg(long)]
            keep: Option<NonZeroU32>,
            #[arg(flatten)]
            database: DatabaseArg,
            /// Where the server keeps large files, as for serve: with S3 they stay there, and are not in the backup.
            #[arg(long, env = "PLEKTARO_BLOBS")]
            blobs: Option<String>,
        },
        /// Notes that the backups were just copied to another machine: run it after whatever copies them, if that succeeded.
        /// `serve --backup-copies` tells when it is too long ago.
        BackupCopied {
            /// The server's folder.
            #[arg(long, default = "plektaro-data")]
            data: PathBuf,
        },
        /// Restores a backup into an empty folder, and checks every file of it. See docs/server.md for what to do before
        /// people reach the server again.
        Restore {
            /// The backup: a folder plektaro-<time>.
            backup: PathBuf,
            /// The server's folder, missing or empty.
            #[arg(long, default = "plektaro-data")]
            data: PathBuf,
        },
        /// Git over SSH.
        Ssh {
            #[arg(flatten)]
            what: Ssh,
        },
        /// Prints the API's description in OpenAPI – what api/openapi.json holds.
        Openapi,
        /// The licences of what others made and is in the program and its web app.
        Licenses,
        /// Checks the log of a work (refs/plektaro/log) against its rules.
        Verify {
            #[arg(flatten)]
            what: Verify,
        },
        /// This device's key, which signs its events.
        Key {
            #[arg(flatten)]
            what: Key,
        },
        /// Founds a work in a repository: the first event of refs/plektaro/log, with this device's person as its founder.
        Init {
            /// The repository.
            #[arg(long, default = ".")]
            repo: PathBuf,
            /// The key's file.
            #[arg(long)]
            key: Option<PathBuf>,
            /// The work's name.
            #[arg(long)]
            name: String,
            /// Your handle in the work: 1–64 of a-z, 0-9, '-'.
            #[arg(long)]
            handle: String,
            /// This device's name, to show.
            #[arg(long, default = "device")]
            device: String,
            /// The first rule set, as JSON (RFC 0001, 8). OPEN: .plektaro/rules.toml.
            #[arg(long)]
            rules: PathBuf,
        },
        /// Signs an event (JSON with its kind and members, RFC 0001, 7) into refs/plektaro/log.
        Sign {
            /// The repository.
            #[arg(long, default = ".")]
            repo: PathBuf,
            /// The key's file.
            #[arg(long)]
            key: Option<PathBuf>,
            /// The event, e.g. '{"kind":"review","proposal":null,"head":"git:…","verdict":"approve"}'.
            event: String,
        },
        /// Signs the move of a ref to where it stands now – what a push of a protected ref needs in refs/plektaro/log.
        SignRef {
            /// The repository.
            #[arg(long, default = ".")]
            repo: PathBuf,
            /// The key's file.
            #[arg(long)]
            key: Option<PathBuf>,
            /// The ref, e.g. refs/heads/main.
            reference: String,
            /// Where it stood: a ref such as refs/remotes/origin/main; none for a new ref.
            #[arg(long)]
            from: Option<String>,
        },
        /// Confirms where refs stand that the log does not account for: what a repository had before its work was founded, or
        /// after a gap (RFC 0003). It says that the rules begin here, not that anyone reviewed what came before.
        Adopt {
            #[arg(flatten)]
            what: adopt::Adopt,
        },
        /// Jobs on the server this clone came from.
        Run {
            #[arg(flatten)]
            what: forge::Run,
        },
        /// Issues on the server this clone came from.
        Issue {
            #[arg(flatten)]
            what: forge::Issue,
        },
        /// Pull requests on the server this clone came from.
        Pr {
            #[arg(flatten)]
            what: forge::Pull,
        },
        /// Releases on the server this clone came from: tags with notes and files.
        Release {
            #[arg(flatten)]
            what: forge::Release,
        },
        /// The log of a work and its other copies.
        Log {
            #[arg(flatten)]
            what: Log,
        },
        /// Deployments: look at them and approve them; ask, wait and report from a CI job.
        Deploy {
            #[arg(flatten)]
            what: Deploy,
        },
        /// Runs the jobs of a server's repositories on this machine (RFC 0002). They run whatever the repositories' writers
        /// push: as this user, unless in a container. The token comes from $PLEKTARO_RUNNER_TOKEN or a file, never from an
        /// argument.
        Runner {
            /// The server, e.g. https://code.example.org – plain HTTP only on this machine.
            #[arg(long)]
            server: String,
            /// A file with the runner's token (made on the owner's page, or with POST /api/v1/owners/<owner>/runners).
            #[arg(long)]
            token_file: Option<PathBuf>,
            /// The runner's name, to show.
            #[arg(long, default = "runner")]
            name: String,
            /// What this machine offers, for jobs that require it (repeat, or separate by commas).
            #[arg(long = "capability", delimiter = ',')]
            capabilities: Vec<String>,
            /// Run jobs with an image, with this tool: podman or docker.
            #[arg(long)]
            container_tool: Option<String>,
            /// Run only jobs with an image.
            #[arg(long, requires = "container_tool")]
            containers_only: bool,
            /// Where each job gets a folder of its own while it runs.
            #[arg(long)]
            work_dir: Option<PathBuf>,
            /// Jobs at the same time.
            #[arg(long, default = "1")]
            concurrency: usize,
            /// A variable for the jobs that run on this machine itself: NAME=VALUE, or NAME for the value it has here, which
            /// keeps it out of the process list (repeat). A job's own of that name wins. Every job can read them.
            #[arg(long)]
            env: Vec<String>,
            /// Where the caches of jobs are kept; `cache` in the working directory by default. Runners may share it.
            #[arg(long)]
            cache_dir: Option<PathBuf>,
            /// The most all caches may take, in GiB: beyond that, those longest not used go. 0 keeps none.
            #[arg(long, default = "20")]
            cache_size: u64,
        },
        /// The server's key: what a work adds as a key of its own, so that the server signs a ref_update for every push
        /// (`plektaro sign '{"kind":"key_added","handle":"work","device":"<server>","public":"<public>"}'`).
        ServerKey {
            /// The server's folder; the key is made when `serve` first starts.
            #[arg(long, default = "plektaro-data")]
            data: PathBuf,
        },
        /// What git runs on a server: checks a push against the work's rules (pre-receive) and records it (post-receive).
        Hook {
            /// The hook: pre-receive or post-receive.
            name: String,
        },
    }
}

kernoid_runtime::commands! {
    /// The database of a server's accounts.
    struct DatabaseArg {
        /// A PostgreSQL database for the accounts and the sessions after a login (postgres://…); without it, what the
        /// folder's .plektaro/database-url names, or SQLite in the folder. Better given in the environment, which keeps
        /// its password out of the process list.
        #[arg(long = "database", env = "PLEKTARO_DATABASE_URL", global)]
        url: Option<String>,
    }
}

impl DatabaseArg {
    async fn accounts(&self, data: &std::path::Path) -> Result<Accounts> {
        let url = plektaro_service::database_url(data, self.url.clone())?;
        Ok(Accounts::connect(data, url.as_deref()).await?)
    }
}

kernoid_runtime::commands! {
    /// The accounts of a server, for its operator – who works on the server's folder directly.
    struct Account {
        /// The server's folder.
        #[arg(long, default = "plektaro-data", global)]
        data: PathBuf,
        #[arg(flatten)]
        database: DatabaseArg,
        #[arg(command)]
        what: AccountCommand,
    }
}

kernoid_runtime::commands! {
    enum AccountCommand {
        /// Every account.
        List,
        /// Makes an account that logs in with tokens and SSH keys alone.
        Add {
            handle: String,
            /// The name to show.
            #[arg(long)]
            name: Option<String>,
        },
        /// Adds an SSH public key to an account: a .pub file, or - for standard input.
        Key {
            handle: String,
            file: PathBuf,
            #[arg(long, default = "key")]
            title: String,
        },
        /// Keeps an account out: no login, token or SSH key of it works, and its runners get no jobs. What belongs to it
        /// stays. Tokens it made for the runners of organisations stay valid.
        Block { handle: String },
        /// Lets a blocked account in again – unless the provider's directory says that they are not active.
        Unblock { handle: String },
        /// Makes an access token for an account and prints it – the one time it is shown.
        Token {
            handle: String,
            #[arg(long, default = "token")]
            title: String,
        },
    }
}

kernoid_runtime::commands! {
    /// Git over SSH: what OpenSSH's sshd runs (see docs/server.md).
    struct Ssh {
        /// The server's folder.
        #[arg(long, default = "plektaro-data", global)]
        data: PathBuf,
        #[arg(flatten)]
        database: DatabaseArg,
        #[arg(command)]
        what: SshCommand,
    }
}

kernoid_runtime::commands! {
    enum SshCommand {
        /// sshd's AuthorizedKeysCommand: prints the line that lets a key of an account run `ssh serve` only.
        Keys {
            /// The key's type, %t.
            kind: String,
            /// The key, %k.
            key: String,
        },
        /// The command a key may run: serves SSH_ORIGINAL_COMMAND (git upload-pack or receive-pack) for the account.
        Serve {
            #[arg(long)]
            account: String,
        },
    }
}

kernoid_runtime::commands! {
    /// Deployments: look at them, approve them on the server this clone came from; from a CI job, with any Git server,
    /// ask for one, wait until it is approved, report the result.
    struct Deploy {
        #[arg(flatten)]
        place: forge::Place,
        #[arg(command)]
        what: DeployCommand,
    }
}

kernoid_runtime::commands! {
    enum DeployCommand {
        /// The deployments asked for on the server, newest first, at most 100, and where they stand.
        List,
        /// A deployment: what is to go where, who asked, the files it is handed and its approvals – as the signed log says.
        View {
            /// The request's id, sha256:…, whole.
            request: String,
        },
        /// Approves a deployment with this device's key. It needs no write on the repository, but the rules must name you.
        Approve {
            /// The request's id, sha256:…, whole: it stands for the environment, the commit and the files.
            request: String,
            /// The key's file.
            #[arg(long)]
            key: Option<PathBuf>,
        },
        /// Takes your approvals of a deployment back.
        Withdraw {
            /// The request's id, sha256:…, whole.
            request: String,
            /// The key's file.
            #[arg(long)]
            key: Option<PathBuf>,
        },
        /// Asks for a deployment with this device's key and prints the request's id, sha256:….
        Request {
            /// The key's file.
            #[arg(long)]
            key: Option<PathBuf>,
            /// The environment's name in the rules, e.g. production.
            #[arg(long)]
            environment: String,
            /// The commit: a branch, a tag or an id.
            #[arg(long, default = "HEAD")]
            commit: String,
            /// The person behind the run: needed with a key of the work, as a runner's is.
            #[arg(long)]
            by: Option<String>,
            /// The CI run's id.
            #[arg(long, requires = "run_url")]
            run_id: Option<String>,
            /// Where to see the CI run.
            #[arg(long, requires = "run_id")]
            run_url: Option<String>,
        },
        /// Waits until the deployment may go ahead. Exit code 0 if it may; otherwise, once the time is over, as verify.
        Wait {
            /// The request's id.
            #[arg(long)]
            request: String,
            /// How long to wait at most, in seconds; 0 looks once.
            #[arg(long, default = "3600")]
            timeout: u64,
            /// How often to look, in seconds.
            #[arg(long, default = "10")]
            every: NonZeroU64,
        },
        /// Reports what came of the deployment, with a key of the work.
        Report {
            /// The key's file.
            #[arg(long)]
            key: Option<PathBuf>,
            /// The request's id.
            #[arg(long)]
            request: String,
            /// What came of it.
            #[arg(long, values = &["done", "failed"])]
            result: DeployResult,
        },
    }
}

#[derive(Debug, Clone, Copy)]
enum DeployResult {
    /// It is deployed.
    Done,
    /// It is not.
    Failed,
}

impl FromStr for DeployResult {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "done" => Ok(DeployResult::Done),
            "failed" => Ok(DeployResult::Failed),
            _ => Err("neither done nor failed"),
        }
    }
}

kernoid_runtime::commands! {
    /// The log of a work and its other copies.
    struct Log {
        /// The repository.
        #[arg(long, default = ".", global)]
        repo: PathBuf,
        #[arg(command)]
        what: LogCommand,
    }
}

kernoid_runtime::commands! {
    enum LogCommand {
        /// Fetches the log of a remote and merges it into this one – before pushing, as a server adds its ref_updates.
        Pull {
            /// The remote.
            #[arg(default = "origin")]
            remote: String,
        },
    }
}

kernoid_runtime::commands! {
    /// This device's key, which signs its events.
    struct Key {
        /// The file of the key; default $PLEKTARO_KEY or ~/.config/plektaro/device.key.
        #[arg(long, global)]
        key: Option<PathBuf>,
        #[arg(command)]
        what: KeyCommand,
    }
}

kernoid_runtime::commands! {
    enum KeyCommand {
        /// Makes this device's key.
        New,
        /// Shows the key's id and public part, for key_added and founders.
        Show,
    }
}

fn key_file(key: Option<PathBuf>) -> Result<PathBuf> {
    key.or_else(default_key_file).context("no key file: give --key or set PLEKTARO_KEY")
}

fn device(key: Option<PathBuf>) -> Result<Device> {
    Ok(load_device(&key_file(key)?)?)
}

kernoid_runtime::commands! {
    /// Checks the log of a work (refs/plektaro/log) against its rules. Exit code 0 valid, 1 invalid, 2 not decidable.
    struct Verify {
        /// The repository: a work tree or a bare repository.
        #[arg(long, default = ".", global)]
        repo: PathBuf,
        #[arg(command)]
        what: VerifyCommand,
    }
}

kernoid_runtime::commands! {
    enum VerifyCommand {
        /// Every record well formed, signed by a key valid at that point and allowed by the rules; no file of the log
        /// changed or removed.
        Log,
        /// Every move of a ref allowed by the rules in force at the time, and its value the result of one.
        Ref {
            /// The full name, e.g. refs/heads/main.
            reference: String,
        },
        /// Whether a deployment may go ahead: approved as its environment requires, now.
        Deploy {
            /// The deployment request's id, sha256:….
            #[arg(long)]
            request: String,
        },
    }
}

/// What is in a backup, to show.
fn contents(backup: &plektaro_service::Backup) -> String {
    let objects = match backup.objects {
        Some(count) => format!("{count} large files"),
        None => "the large files stay in S3".into(),
    };
    format!("{} repositories, {objects}", backup.repositories)
}

/// Prints an answer and gives its exit code.
fn report(work: &LocalWork, answer: Answer, log_only: bool) -> i32 {
    match work.work() {
        Some((id, name)) => println!("work {name} ({id})"),
        None => println!("no work: refs/plektaro/log has no genesis"),
    }
    let verdict = match answer.outcome {
        Outcome::Valid => "valid",
        Outcome::Invalid => "invalid",
        Outcome::Undecidable => "not decidable",
    };
    println!("{verdict}");
    for reason in &answer.reasons {
        println!("  {reason}");
    }
    if let Some(ahead) = work.dated_ahead() {
        println!("  note: {ahead}");
    }
    for unchecked in work.unchecked(log_only) {
        println!("  not checked yet: {unchecked}");
    }
    answer.outcome.exit_code()
}

/// Reads the command line. Some commands have options that are understood after their subcommands, too (`account list
/// --data …`). kernoid's `cli` knows such options of a program only, so each of these commands is read as one of its own:
/// `plektaro account`.
fn command(mut arguments: Vec<OsString>, environment: impl Fn(&str) -> Option<OsString>) -> Result<Command, Stop> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let at = usize::from(arguments.first().is_some_and(|first| first == "help"));
    let mut name = arguments.get(at).and_then(|name| name.to_str()).unwrap_or_default().to_owned();
    // The other name of `pr`.
    if name == "pull" {
        name = "pr".into();
        arguments[at] = "pr".into();
    }
    macro_rules! read {
        ($($group:literal => $variant:ident),*) => {
            match name.as_str() {
                $($group => {
                    arguments.remove(at);
                    let what = cli::read(concat!("plektaro ", $group), VERSION, arguments, environment)?;
                    Ok(Command::$variant { what })
                })*
                _ => cli::read::<Cli>("plektaro", VERSION, arguments, environment).map(|cli| cli.command),
            }
        };
    }
    read!("account" => Account, "ssh" => Ssh, "verify" => Verify, "key" => Key, "issue" => Issue, "pr" => Pr, "release" => Release,
        "run" => Run, "log" => Log, "deploy" => Deploy)
}

fn main() -> Result<()> {
    let command = command(std::env::args_os().skip(1).collect(), |name| std::env::var_os(name));
    let command = command.unwrap_or_else(|stop| {
        stop.print();
        std::process::exit(stop.code.into())
    });
    match command {
        Command::Tui { data } => {
            // Only looks: a folder that is missing is not made.
            let workspace = if data.is_dir() { Workspace::open(&data)? } else { Workspace::new() };
            plektaro_tui::run(&workspace)?;
        }
        Command::Serve {
            host,
            port,
            data,
            no_rules,
            open,
            public_url,
            oidc_issuer,
            oidc_client_id,
            oidc_client_secret_file,
            oidc_allow_private,
            oidc_trust_proxy,
            scim_token_file,
            database,
            blobs,
            max_blob_size,
            no_blob_links,
            max_push,
            max_owner,
            max_runs,
            max_logs,
            max_requests,
            max_git,
            trusted_proxies,
            keep_results,
            backup_within,
            backup_copies,
        } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let _inside = runtime.enter();
            std::fs::create_dir_all(data.join(".plektaro")).with_context(|| data.display().to_string())?;
            let _used = plektaro_service::in_use(&data)?;
            let workspace = match no_rules {
                true => Workspace::open(&data)?,
                false => Workspace::open_enforcing(&data, std::env::current_exe()?)?,
            };
            let database_url = plektaro_service::database_url(&data, database.url.clone())?;
            let backups = backup_within.map(|hours| plektaro_service::BackupWatch {
                within: Duration::from_secs(u64::from(hours.get()) * 3600),
                copies: backup_copies,
            });
            let workspace = workspace.with_jobs(database_url.as_deref())?.with_backup_watch(backups);
            let accounts = runtime.block_on(database.accounts(&data))?;
            // Repositories from before the server kept them in its database are public ones.
            let adopted = runtime.block_on(accounts.adopt(&workspace.git()?))?;
            if adopted > 0 {
                eprintln!("plektaro: {adopted} repositories on disk are now in the database, as public ones");
            }
            let storage = StorageLimits {
                push: u64::from(max_push) << 20,
                owner: u64::from(max_owner) << 20,
                runs: u64::from(max_runs),
                logs: u64::from(max_logs) << 20,
            };
            storage.tell(&data)?;
            let workspace = workspace.with_storage(Storage::new(storage, &data, accounts.database().clone()));
            let limits = plektaro_api::Limits {
                requests_per_second: max_requests,
                burst: 1000,
                git: max_git as usize,
                proxies: plektaro_api::networks(&trusted_proxies)
                    .map_err(|error| format_err!("--trusted-proxies: {error}"))?,
            };
            let results = plektaro_service::Blobs::open_results(&data, blobs.as_deref())?;
            let release_files =
                plektaro_service::Blobs::open_releases(&data, blobs.as_deref())?.with_max_size(max_blob_size);
            let releases =
                plektaro_service::Releases::new(workspace.git()?.clone(), accounts.database().clone(), release_files);
            let blobs = plektaro_service::Blobs::open(&data, blobs.as_deref())?
                .with_max_size(max_blob_size)
                .with_links(!no_blob_links);
            let lfs = plektaro_service::Lfs::new(blobs, accounts.database().clone());
            let pulls = plektaro_service::Pulls::new(accounts.database().clone());
            // Pushes start jobs through the hooks; without them there are none.
            let jobs = match no_rules {
                true => None,
                false => Some(
                    Jobs::open(workspace.git()?, accounts.database().clone(), &data)?
                        .with_limits(storage)
                        .keep_results(results, Duration::from_secs(u64::from(keep_results.get()) * 24 * 3600)),
                ),
            };
            if let (Some(jobs), Some(url)) = (&jobs, &public_url) {
                jobs.set_url(url);
            }
            let directory = match (&scim_token_file, &oidc_issuer) {
                (Some(file), Some(issuer)) => {
                    let token = std::fs::read_to_string(file).with_context(|| file.display().to_string())?;
                    Some(plektaro_api::Directory::new(&accounts, issuer, token.trim()).map_err(Error::msg)?)
                }
                _ => None,
            };
            let mode = match (open, oidc_issuer) {
                (true, Some(_)) => bail!("an open server has no login"),
                (true, None) => Mode::Open,
                (false, None) => Mode::Accounts { accounts, login: None },
                (false, Some(issuer)) => {
                    let public = public_url.context("--public-url")?;
                    let client_secret = match oidc_client_secret_file {
                        Some(file) => Some(std::fs::read_to_string(&file)?.trim().to_owned()),
                        None => None,
                    };
                    let sessions =
                        runtime.block_on(plektaro_api::sessions::open(accounts.database())).map_err(Error::msg)?;
                    Mode::with_login(
                        accounts,
                        LoginSettings {
                            issuer,
                            client_id: oidc_client_id.context("--oidc-client-id")?,
                            client_secret,
                            redirect_uri: format!("{}/auth/callback", public.trim_end_matches('/')),
                            scopes: vec!["profile".into(), "email".into()],
                            roles_claim: None,
                            allow_private: oidc_allow_private,
                            trust_proxy: oidc_trust_proxy,
                        },
                        sessions,
                    )
                    .map_err(Error::msg)?
                }
            };
            if !host.is_loopback() {
                eprintln!("plektaro: plain HTTP – put a proxy with TLS in front of it");
            }
            // Reads every log there is, so beside everything else.
            let logs = workspace.git()?.clone();
            std::thread::spawn(move || match logs.dated_ahead() {
                Ok(said) => said.iter().for_each(|line| eprintln!("plektaro: {line}")),
                Err(error) => eprintln!("plektaro: the logs of the works: {error}"),
            });
            let ready = |address: std::net::SocketAddr| println!("plektaro at http://{address} – Ctrl-C ends");
            let (lfs, pulls, releases) = (Some(lfs), Some(pulls), Some(releases));
            runtime.block_on(plektaro_api::serve(
                workspace,
                mode,
                lfs,
                pulls,
                jobs,
                releases,
                directory,
                Some(limits),
                host,
                port,
                ready,
            ))?;
        }
        Command::Account { what: Account { data, database, what } } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let accounts = runtime.block_on(database.accounts(&data))?;
            match what {
                AccountCommand::List => {
                    for account in runtime.block_on(accounts.list())? {
                        let login = if account.login.is_some() { "login" } else { "-" };
                        println!(
                            "{}\t{login}\t{} keys\t{} tokens{}",
                            account.handle,
                            account.keys.len(),
                            account.tokens.len(),
                            if account.blocked.is_some() { "\tblocked" } else { "" }
                        );
                    }
                }
                AccountCommand::Add { handle, name } => {
                    println!("account {}", runtime.block_on(accounts.create(&handle, name.as_deref(), None))?.handle);
                }
                AccountCommand::Key { handle, file, title } => {
                    let mut line = String::new();
                    match file.as_os_str() == "-" {
                        true => _ = std::io::stdin().read_to_string(&mut line)?,
                        false => line = std::fs::read_to_string(&file)?,
                    }
                    println!("key {}", runtime.block_on(accounts.add_key(&handle, &title, &line))?.fingerprint);
                }
                AccountCommand::Block { handle } => {
                    runtime.block_on(accounts.set_blocked(&handle, true))?;
                    println!("{handle} is blocked");
                }
                AccountCommand::Unblock { handle } => {
                    runtime.block_on(accounts.set_blocked(&handle, false))?;
                    match runtime.block_on(accounts.get(&handle))?.blocked {
                        None => println!("{handle} is let in again"),
                        Some(_) => println!(
                            "{handle} is not blocked here any more, but not active at the provider: still kept out"
                        ),
                    }
                }
                AccountCommand::Token { handle, title } => {
                    println!("{}", runtime.block_on(accounts.add_token(&handle, &title))?.1)
                }
            }
        }
        Command::Import {
            source,
            into,
            data,
            database,
            people,
            private,
            public,
            token_file,
            keep_ids,
            blobs,
            max_blob_size,
            api,
        } => {
            let token = match token_file {
                Some(file) => Some(std::fs::read_to_string(&file).with_context(|| file.display().to_string())?),
                None => std::env::var("GITHUB_TOKEN").ok(),
            };
            let token = token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
            let (owner, name) = into.split_once('/').context("--into is <owner>/<name>")?;
            let into = plektaro_service::Repo::new(owner, name)?;
            let runtime = tokio::runtime::Runtime::new()?;
            let _inside = runtime.enter();
            let accounts = runtime.block_on(database.accounts(&data))?;
            let mut mapped = std::collections::BTreeMap::new();
            for pair in &people {
                let (login, handle) = pair.split_once('=').context("--person is <login>=<handle>")?;
                runtime.block_on(accounts.get(handle)).with_context(|| format!("--person {pair}"))?;
                mapped.insert(login.to_owned(), handle.to_owned());
            }
            // On a server with accounts a repository belongs to one of them; an open server has none.
            if runtime.block_on(accounts.list())?.is_empty() {
                eprintln!("this server has no accounts: on an open one everyone sees every repository");
            } else {
                runtime.block_on(accounts.holds(owner)).with_context(|| format!("--into {owner}/{name}"))?;
            }
            let private = (private || public).then_some(private);
            let _used = plektaro_service::in_use(&data)?;
            let git = Workspace::open_beside(&data, std::env::current_exe()?)?.git()?;
            let lfs = plektaro_service::Blobs::open(&data, blobs.as_deref())?.with_max_size(max_blob_size);
            let release_files =
                plektaro_service::Blobs::open_releases(&data, blobs.as_deref())?.with_max_size(max_blob_size);
            let people = mapped;
            let what = Import { api, source, token, into, private, people, keep_ids, lfs, release_files };
            let tell = |line| eprintln!("{line}");
            // Stopped, it takes along what it brought.
            let done = runtime
                .block_on(async { import(&git, accounts.database(), &what, &tell, plektaro_api::stopped()).await })?;
            println!(
                "{owner}/{name}: {} issues, {} pull requests, {} comments and reviews – {}",
                done.issues,
                done.pulls,
                done.comments,
                if done.private { "private" } else { "public" }
            );
            if done.releases > 0 || done.lfs > 0 {
                println!("{} releases, {} files in Git LFS", done.releases, done.lfs);
            }
            if done.renamed > 0 {
                println!(
                    "converted to SHA-256: {} commits and tags have new ids, and are still found by the old ones",
                    done.renamed
                );
            }
            for what in &done.left_out {
                eprintln!("left out: {what}");
            }
        }
        Command::Convert { repo, data, database, leave_log } => {
            let (owner, name) = repo.split_once('/').context("the repository is <owner>/<name>")?;
            let repo = plektaro_service::Repo::new(owner, name)?;
            let _alone = plektaro_service::alone(&data)?;
            let runtime = tokio::runtime::Runtime::new()?;
            let _inside = runtime.enter();
            let accounts = runtime.block_on(database.accounts(&data))?;
            let git = Workspace::open_beside(&data, std::env::current_exe()?)?.git()?;
            runtime.block_on(accounts.adopt(&git))?;
            let done = runtime.block_on(plektaro_service::convert(&git, accounts.database(), &repo, leave_log))?;
            println!(
                "{owner}/{name}: {} commits and tags have new ids, and are still found by the old ones",
                done.renamed
            );
            for what in &done.left_out {
                eprintln!("left out: {what}");
            }
            println!("As it was: {} – remove it when nothing is missing", done.old.display());
        }
        Command::Backup { data, to, keep, database, blobs } => {
            let _used = plektaro_service::in_use(&data)?;
            let url = plektaro_service::database_url(&data, database.url)?;
            let runtime = tokio::runtime::Runtime::new()?;
            let keep = keep.map(|keep| keep.get() as usize);
            let done =
                runtime.block_on(plektaro_service::backup(&data, &to, url.as_deref(), blobs.as_deref(), keep))?;
            for repo in &done.left_out {
                eprintln!("plektaro: {repo} is not in the backup: the database did not know it yet");
            }
            println!("{}: {}", done.folder.display(), contents(&done));
        }
        Command::BackupCopied { data } => plektaro_service::backup_copied(&data)?,
        Command::Restore { backup, data } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let done = runtime.block_on(plektaro_service::restore(&backup, &data, &std::env::current_exe()?))?;
            println!("{}: {}, as of {}", data.display(), contents(&done), done.made);
            println!("Before people reach it again: push the logs of works that are newer elsewhere (docs/server.md).");
        }
        Command::Ssh { what: Ssh { data, database, what } } => {
            let runtime = tokio::runtime::Runtime::new()?;
            // sshd wants absolute paths in the command it is given.
            let data = std::path::absolute(&data)?;
            let accounts = runtime.block_on(database.accounts(&data))?;
            match what {
                SshCommand::Keys { kind, key } => {
                    let program = std::env::current_exe()?;
                    if let Some(line) = runtime.block_on(authorized_key(&program, &data, &accounts, &kind, &key))? {
                        println!("{line}");
                    }
                }
                SshCommand::Serve { account } => {
                    let _used = plektaro_service::in_use(&data)?;
                    let request = std::env::var("SSH_ORIGINAL_COMMAND").unwrap_or_default();
                    let protocol = std::env::var("GIT_PROTOCOL").ok();
                    let command = runtime.block_on(ssh_command(
                        &data,
                        &accounts,
                        &account,
                        &request,
                        protocol.as_deref(),
                        database.url.as_deref(),
                    ));
                    match command {
                        Ok(mut command) => std::process::exit(command.status()?.code().unwrap_or(1)),
                        Err(error) => {
                            eprintln!("plektaro: {error}");
                            std::process::exit(1);
                        }
                    }
                }
            }
        }
        Command::Openapi => println!("{}", plektaro_api::openapi()),
        Command::Licenses => cli::print_text(&licenses()),
        Command::Verify { what: Verify { repo, what } } => {
            let work = LocalWork::open_afresh(repo)?;
            let log_only = matches!(what, VerifyCommand::Log);
            let answer = match what {
                VerifyCommand::Log => work.verify_log(),
                VerifyCommand::Ref { reference } => work.verify_ref(&reference)?,
                VerifyCommand::Deploy { request } => {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
                    work.verify_deploy(&request, now)?
                }
            };
            std::process::exit(report(&work, answer, log_only));
        }
        Command::Key { what: Key { key, what } } => {
            let file = key_file(key)?;
            let device = match what {
                KeyCommand::New => new_device(&file)?,
                KeyCommand::Show => load_device(&file)?,
            };
            println!("key {}", device.key_id());
            println!("public {}", device.public());
            println!("file {}", file.display());
        }
        Command::Init { repo, key, name, handle, device: device_name, rules } => {
            let rules: RuleSet = serde_json::from_slice(&std::fs::read(&rules)?).context("the rule set")?;
            let id = LocalWork::init(&repo, &mut device(key)?, &name, &handle, &device_name, rules)?;
            println!("work {name} ({id})");
            let open = plektaro_service::unconfirmed(&LocalWork::open(&repo)?)?.len();
            if open > 0 {
                println!("{open} refs were here before the rules, and count as invalid until confirmed: plk adopt");
            }
        }
        Command::Sign { repo, key, event } => {
            let payload: Payload = serde_json::from_str(&event).context("the event")?;
            println!("{}", LocalWork::sign(repo, &mut device(key)?, &payload)?);
        }
        Command::SignRef { repo, key, reference, from } => {
            println!("{}", LocalWork::sign_ref(repo, &mut device(key)?, &reference, from.as_deref())?);
        }
        Command::Adopt { what } => adopt::run(what)?,
        Command::Run { what } => tokio::runtime::Runtime::new()?.block_on(forge::run(what))?,
        Command::Issue { what } => tokio::runtime::Runtime::new()?.block_on(forge::issue(what))?,
        Command::Release { what } => tokio::runtime::Runtime::new()?.block_on(forge::release(what))?,
        Command::Pr { what } => tokio::runtime::Runtime::new()?.block_on(forge::pull(what))?,
        Command::Log { what: Log { repo, what } } => match what {
            LogCommand::Pull { remote } => println!("{}", merge_remote_log(&repo, &remote)?),
        },
        Command::Deploy { what: Deploy { place, what } } => match what {
            DeployCommand::List => tokio::runtime::Runtime::new()?.block_on(forge::deployments(place))?,
            DeployCommand::View { request } => {
                tokio::runtime::Runtime::new()?.block_on(forge::deployment(place, &request))?
            }
            DeployCommand::Approve { request, key } => {
                tokio::runtime::Runtime::new()?.block_on(forge::approve(place, &request, &mut device(key)?))?
            }
            DeployCommand::Withdraw { request, key } => {
                tokio::runtime::Runtime::new()?.block_on(forge::withdraw(place, &request, &mut device(key)?))?
            }
            DeployCommand::Request { key, environment, commit, by, run_id, run_url } => {
                let run = run_id.zip(run_url).map(|(id, url)| Run { id, url });
                let request = DeployRequest { environment, commit, run, by };
                println!("{}", request_deployment(&place.repo, &place.remote, &mut device(key)?, &request)?);
            }
            DeployCommand::Wait { request, timeout, every } => {
                let (timeout, every) = (Duration::from_secs(timeout), Duration::from_secs(every.get()));
                let answer = wait_for_approval(&place.repo, &place.remote, &request, timeout, every)?;
                std::process::exit(report(&LocalWork::open(&place.repo)?, answer, false));
            }
            DeployCommand::Report { key, request, result } => {
                let result = match result {
                    DeployResult::Done => DeployOutcome::Done,
                    DeployResult::Failed => DeployOutcome::Failed,
                };
                println!("{}", report_deployment(&place.repo, &place.remote, &mut device(key)?, &request, result)?);
            }
        },
        Command::Runner {
            server,
            token_file,
            name,
            mut capabilities,
            container_tool,
            containers_only,
            work_dir,
            concurrency,
            env,
            cache_dir,
            cache_size,
        } => {
            let token = match token_file {
                Some(file) => std::fs::read_to_string(&file).with_context(|| file.display().to_string())?,
                None => std::env::var("PLEKTARO_RUNNER_TOKEN")
                    .context("no token: give --token-file or set PLEKTARO_RUNNER_TOKEN")?,
            };
            let url = format!("{}/api/v1/queue", server.trim_end_matches('/'));
            let client = Client::new(&url, Credentials::Token(token.trim().to_owned()))
                .map_err(|error| format_err!("{error}"))?;
            capabilities.push(format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH));
            capabilities.push(plektaro_service::RESULTS.into());
            let mut kinds: Vec<String> = Vec::new();
            kinds.extend((!containers_only).then(|| "process".into()));
            kinds.extend(container_tool.as_ref().map(|_| "container".into()));
            // The jobs run elsewhere: their HOME and their results are below it.
            let work_dir = std::path::absolute(work_dir.unwrap_or_else(kernoid_runner::exec::default_work_dir))?;
            let cache_dir = cache_dir.unwrap_or_else(|| work_dir.join("cache"));
            let caches = (cache_size > 0)
                .then(|| runner::Caches::open(cache_dir, &server, cache_size.saturating_mul(1 << 30)))
                .transpose()?;
            let machine =
                runner::Machine { variables: runner::variables(&env)?, caches, fetcher: runner::Fetcher::new(&url)? };
            let config = Config { name, capabilities, kinds, work_dir, container_tool, concurrency, max_log: 16 << 20 };
            let stop = CancellationToken::new();
            tokio::runtime::Runtime::new()?.block_on(async {
                let stopping = stop.clone();
                tokio::spawn(async move {
                    plektaro_api::stopped().await;
                    stopping.cancel();
                });
                println!("plektaro runner for {server} – Ctrl-C ends");
                runner::run(client, config, machine, stop).await
            })?;
        }
        Command::ServerKey { data } => {
            let device = load_device(&server_key_file(&data))?;
            println!("key {}", device.key_id());
            println!("public {}", device.public());
        }
        Command::Hook { name } => {
            ensure!(name == "pre-receive" || name == "post-receive", "no hook {name}");
            let mut changes = Vec::new();
            for line in std::io::stdin().lock().lines() {
                changes.push(RefChange::parse(&line?).context("a line of the hook's input")?);
            }
            let mut server = ServerPush::from_env()?;
            let repo = std::env::current_dir()?;
            if name == "pre-receive" {
                if let Err(reasons) = pre_receive(&repo, &changes, server.as_mut()) {
                    reasons.iter().for_each(|reason| tell(reason));
                    std::process::exit(1);
                }
                // The refs move after this: what the server has to finish then is on the disk before.
                if let Err(error) = note_push(&repo, &changes, server.as_ref()) {
                    tell(&error.to_string());
                    std::process::exit(1);
                }
            } else {
                // The push has happened; what goes wrong here is told, not refused – and made up for by the server later.
                let mut finished = true;
                let mut undone = |what: &str, error: &dyn std::fmt::Display| {
                    finished = false;
                    tell(&format!("{what}: {error}"));
                };
                if let Some(server) = server.as_mut() {
                    match post_receive(&repo, &changes, server) {
                        Ok(done) => done.iter().for_each(|line| tell(line)),
                        Err(error) => undone("the push is not recorded in the log yet", &error),
                    }
                }
                if let Err(error) = keep_merged(&repo, &changes) {
                    undone("what was squashed is not kept yet", &error);
                }
                // After that: a deployment takes only a commit that the log says was pushed.
                let pusher = std::env::var("PLEKTARO_PUSHER").ok().filter(|p| !p.is_empty());
                match tokio::runtime::Runtime::new()?.block_on(start_jobs(&repo, &changes, pusher.as_deref())) {
                    Ok(done) => done.iter().for_each(|line| tell(line)),
                    Err(error) => undone("no jobs started yet", &error),
                }
                if finished {
                    push_done(&repo);
                }
            }
        }
    }
    Ok(())
}

/// Tells who pushes, through git. They may be gone: that must not end a hook halfway, as `eprintln!` would.
fn tell(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "plektaro: {line}");
}

#[cfg(test)]
mod tests;
