// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command line of plektaro: the terminal interface, the API with Git and the web app, the API's description, the
//! verifier of a work's log, this device's key and the events it signs, the hook that checks every push, the accounts of
//! a server and Git over SSH behind OpenSSH's sshd.

use std::{
    io::{BufRead, Read},
    net::IpAddr,
    path::PathBuf,
    time::Duration,
};

use anyhow::Context;
use clap::{Parser, Subcommand};

use kernoid_runner::{Client, Config, Credentials};
use plektaro_http::{LoginSettings, Mode};
use plektaro_service::{
    Accounts, Answer, DeployOutcome, DeployRequest, Device, Import, Jobs, LocalWork, Outcome, Payload, RefChange,
    RuleSet, Run, ServerPush, Workspace, authorized_key, default_key_file, import, keep_merged, load_device,
    merge_remote_log, new_device, post_receive, pre_receive, report_deployment, request_deployment, server_key_file,
    ssh_command, start_jobs, wait_for_approval,
};

use tokio_util::sync::CancellationToken;

mod adopt;
mod forge;
mod runner;

/// Where every work comes together: branches, merges and signed approvals for any kind of work.
#[derive(Debug, Parser)]
#[command(name = "plektaro", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// The terminal interface: the repositories in a server's folder.
    Tui {
        /// The folder of the repositories.
        #[arg(long, default_value = "plektaro-data")]
        data: PathBuf,
    },
    /// The API, Git's smart HTTP protocol and the web app. With accounts unless --open; plain HTTP – put a proxy with
    /// TLS in front of a server others reach (OPEN: TLS of its own).
    Serve {
        /// The address to listen at.
        #[arg(long, default_value = "127.0.0.1")]
        host: IpAddr,
        /// The port.
        #[arg(long, default_value_t = 18100)]
        port: u16,
        /// The folder of the repositories and accounts, made if it is missing. OPEN: a default per platform.
        #[arg(long, default_value = "plektaro-data")]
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
        #[arg(long, env = "PLEKTARO_OIDC_ISSUER", requires_all = ["public_url", "oidc_client_id"])]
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
        #[command(flatten)]
        database: DatabaseArg,
        /// Where large files (Git LFS) are kept: s3://bucket/prefix, with AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY,
        /// AWS_REGION and AWS_ENDPOINT_URL (for stores other than Amazon's; AWS_ALLOW_HTTP=true for plain HTTP on the
        /// same machine) in the environment; without it, the folder's .plektaro/blobs.
        #[arg(long, env = "PLEKTARO_BLOBS")]
        blobs: Option<String>,
        /// The largest object of Git LFS the server takes, in bytes; without it, any.
        #[arg(long)]
        max_blob_size: Option<u64>,
        /// Send every large file through the server – for S3 that clients cannot reach. Without it, clients fetch
        /// and send them from and to S3 directly, with links the server signs.
        #[arg(long)]
        no_blob_links: bool,
    },
    /// The accounts of a server, for its operator – who works on the server's folder directly.
    Account {
        /// The server's folder.
        #[arg(long, default_value = "plektaro-data", global = true)]
        data: PathBuf,
        #[command(flatten)]
        database: DatabaseArg,
        #[command(subcommand)]
        what: AccountCommand,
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
        #[arg(long, default_value = "plektaro-data")]
        data: PathBuf,
        #[command(flatten)]
        database: DatabaseArg,
        /// Whose account here a login there is, <login>=<handle> (repeat). Others stay <login>@github.com.
        #[arg(long = "person", value_name = "LOGIN=HANDLE")]
        people: Vec<String>,
        /// Only those with a permission see it; without --private or --public, as on GitHub.
        #[arg(long, conflicts_with = "public")]
        private: bool,
        /// Everyone sees it.
        #[arg(long)]
        public: bool,
        /// A file with the token.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// The API of a GitHub Enterprise server: https://<host>/api/v3.
        #[arg(long, default_value = plektaro_service::GITHUB_API)]
        api: String,
    },
    /// Backs up a server that keeps its database in its folder: the database, the keys, every repository and the large
    /// files, into a new folder plektaro-<time>. The server may run meanwhile. Run it as the server's user. A backup
    /// holds the server's keys: keep it as safe as the server.
    Backup {
        /// The server's folder.
        #[arg(long, default_value = "plektaro-data")]
        data: PathBuf,
        /// The folder the backups go to, made if it is missing.
        #[arg(long)]
        to: PathBuf,
        /// Keep this many of the newest backups there and delete the older ones; without it, all stay.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        keep: Option<u32>,
        #[command(flatten)]
        database: DatabaseArg,
        /// Where the server keeps large files, as for serve: with S3 they stay there, and are not in the backup.
        #[arg(long, env = "PLEKTARO_BLOBS")]
        blobs: Option<String>,
    },
    /// Restores a backup into an empty folder, and checks every file of it. See docs/server.md for what to do before
    /// people reach the server again.
    Restore {
        /// The backup: a folder plektaro-<time>.
        backup: PathBuf,
        /// The server's folder, missing or empty.
        #[arg(long, default_value = "plektaro-data")]
        data: PathBuf,
    },
    /// Git over SSH: what OpenSSH's sshd runs (see docs/server.md).
    Ssh {
        /// The server's folder.
        #[arg(long, default_value = "plektaro-data", global = true)]
        data: PathBuf,
        #[command(flatten)]
        database: DatabaseArg,
        #[command(subcommand)]
        what: SshCommand,
    },
    /// Prints the API's description in OpenAPI – what api/openapi.json holds.
    Openapi,
    /// Checks the log of a work (refs/plektaro/log) against its rules. Exit code 0 valid, 1 invalid, 2 not decidable.
    Verify {
        /// The repository: a work tree or a bare repository.
        #[arg(long, default_value = ".", global = true)]
        repo: PathBuf,
        #[command(subcommand)]
        what: Verify,
    },
    /// This device's key, which signs its events.
    Key {
        /// The file of the key; default $PLEKTARO_KEY or ~/.config/plektaro/device.key.
        #[arg(long, global = true)]
        key: Option<PathBuf>,
        #[command(subcommand)]
        what: Key,
    },
    /// Founds a work in a repository: the first event of refs/plektaro/log, with this device's person as its founder.
    Init {
        /// The repository.
        #[arg(long, default_value = ".")]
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
        #[arg(long, default_value = "device")]
        device: String,
        /// The first rule set, as JSON (RFC 0001, 8). OPEN: .plektaro/rules.toml.
        #[arg(long)]
        rules: PathBuf,
    },
    /// Signs an event (JSON with its kind and members, RFC 0001, 7) into refs/plektaro/log.
    Sign {
        /// The repository.
        #[arg(long, default_value = ".")]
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
        #[arg(long, default_value = ".")]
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
    Adopt(adopt::Adopt),
    /// Issues on the server this clone came from.
    Issue {
        #[command(flatten)]
        place: forge::Place,
        #[command(subcommand)]
        what: forge::IssueCommand,
    },
    /// Pull requests on the server this clone came from: open, look at, review and merge them.
    #[command(alias = "pull")]
    Pr {
        #[command(flatten)]
        place: forge::Place,
        #[command(subcommand)]
        what: forge::PullCommand,
    },
    /// The log of a work and its other copies.
    Log {
        /// The repository.
        #[arg(long, default_value = ".", global = true)]
        repo: PathBuf,
        #[command(subcommand)]
        what: LogCommand,
    },
    /// Deployments from a CI job, with any Git server: asks for one, waits until it is approved, reports the result.
    Deploy {
        /// The repository.
        #[arg(long, default_value = ".", global = true)]
        repo: PathBuf,
        /// The remote whose log has the approvals.
        #[arg(long, default_value = "origin", global = true)]
        remote: String,
        #[command(subcommand)]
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
        #[arg(long, default_value = "runner")]
        name: String,
        /// What this machine offers, for jobs that require it (repeat, or separate by commas).
        #[arg(long = "capability", value_delimiter = ',')]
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
        #[arg(long, default_value_t = 1)]
        concurrency: usize,
        /// A variable for the jobs that run on this machine itself: NAME=VALUE, or NAME for the value it has here, which
        /// keeps it out of the process list (repeat). A job's own of that name wins. Every job can read them.
        #[arg(long = "env", value_name = "NAME[=VALUE]")]
        env: Vec<String>,
        /// Where the caches of jobs are kept; `cache` in the working directory by default. Runners may share it.
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// The most all caches may take, in GiB: beyond that, those longest not used go. 0 keeps none.
        #[arg(long, default_value_t = 20)]
        cache_size: u64,
    },
    /// The server's key: what a work adds as a key of its own, so that the server signs a ref_update for every push
    /// (`plektaro sign '{"kind":"key_added","handle":"work","device":"<server>","public":"<public>"}'`).
    ServerKey {
        /// The server's folder; the key is made when `serve` first starts.
        #[arg(long, default_value = "plektaro-data")]
        data: PathBuf,
    },
    /// What git runs on a server: checks a push against the work's rules (pre-receive) and records it (post-receive).
    #[command(hide = true)]
    Hook {
        /// The hook: pre-receive or post-receive.
        name: String,
    },
}

/// The database of a server's accounts.
#[derive(Debug, clap::Args)]
struct DatabaseArg {
    /// A PostgreSQL database for the accounts and the sessions after a login (postgres://…); without it, what the
    /// folder's .plektaro/database-url names, or SQLite in the folder. Better given in the environment, which keeps
    /// its password out of the process list.
    #[arg(long = "database", env = "PLEKTARO_DATABASE_URL", hide_env_values = true, global = true)]
    url: Option<String>,
}

impl DatabaseArg {
    async fn accounts(&self, data: &std::path::Path) -> anyhow::Result<Accounts> {
        let url = plektaro_service::database_url(data, self.url.clone())?;
        Ok(Accounts::connect(data, url.as_deref()).await?)
    }
}

#[derive(Debug, Subcommand)]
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
        #[arg(long, default_value = "key")]
        title: String,
    },
    /// Makes an access token for an account and prints it – the one time it is shown.
    Token {
        handle: String,
        #[arg(long, default_value = "token")]
        title: String,
    },
}

#[derive(Debug, Subcommand)]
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

#[derive(Debug, Subcommand)]
enum Deploy {
    /// Asks for a deployment with this device's key and prints the request's id, sha256:….
    Request {
        /// The key's file.
        #[arg(long)]
        key: Option<PathBuf>,
        /// The environment's name in the rules, e.g. production.
        #[arg(long)]
        environment: String,
        /// The commit: a branch, a tag or an id.
        #[arg(long, default_value = "HEAD")]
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
        #[arg(long, default_value_t = 3600)]
        timeout: u64,
        /// How often to look, in seconds.
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
        every: u64,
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
        #[arg(long)]
        result: DeployResult,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum DeployResult {
    /// It is deployed.
    Done,
    /// It is not.
    Failed,
}

#[derive(Debug, Subcommand)]
enum LogCommand {
    /// Fetches the log of a remote and merges it into this one – before pushing, as a server adds its ref_updates.
    Pull {
        /// The remote.
        #[arg(default_value = "origin")]
        remote: String,
    },
}

#[derive(Debug, Subcommand)]
enum Key {
    /// Makes this device's key.
    New,
    /// Shows the key's id and public part, for key_added and founders.
    Show,
}

fn key_file(key: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    key.or_else(default_key_file).context("no key file: give --key or set PLEKTARO_KEY")
}

fn device(key: Option<PathBuf>) -> anyhow::Result<Device> {
    Ok(load_device(&key_file(key)?)?)
}

#[derive(Debug, Subcommand)]
enum Verify {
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
    for unchecked in work.unchecked(log_only) {
        println!("  not checked yet: {unchecked}");
    }
    answer.outcome.exit_code()
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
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
            database,
            blobs,
            max_blob_size,
            no_blob_links,
        } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let _inside = runtime.enter();
            let workspace = match no_rules {
                true => Workspace::open(&data)?,
                false => Workspace::open_enforcing(&data, std::env::current_exe()?)?,
            };
            let database_url = plektaro_service::database_url(&data, database.url.clone())?;
            let workspace = workspace.with_jobs(database_url.as_deref())?;
            let accounts = runtime.block_on(database.accounts(&data))?;
            // Repositories from before the server kept them in its database are public ones.
            let adopted = runtime.block_on(accounts.adopt(&workspace.git()?.repos()?))?;
            if adopted > 0 {
                eprintln!("plektaro: {adopted} repositories on disk are now in the database, as public ones");
            }
            let blobs = plektaro_service::Blobs::open(&data, blobs.as_deref())?
                .with_max_size(max_blob_size)
                .with_links(!no_blob_links);
            let lfs = plektaro_service::Lfs::new(blobs, accounts.database().clone());
            let pulls = plektaro_service::Pulls::new(accounts.database().clone());
            // Pushes start jobs through the hooks; without them there are none.
            let jobs = match no_rules {
                true => None,
                false => Some(Jobs::open(workspace.git()?, accounts.database().clone(), &data)?),
            };
            if let (Some(jobs), Some(url)) = (&jobs, &public_url) {
                jobs.set_url(url);
            }
            let mode = match (open, oidc_issuer) {
                (true, Some(_)) => anyhow::bail!("an open server has no login"),
                (true, None) => Mode::Open,
                (false, None) => Mode::Accounts { accounts, login: None },
                (false, Some(issuer)) => {
                    let public = public_url.context("--public-url")?;
                    let client_secret = match oidc_client_secret_file {
                        Some(file) => Some(std::fs::read_to_string(&file)?.trim().to_owned()),
                        None => None,
                    };
                    let sessions = runtime
                        .block_on(plektaro_http::sessions::open(accounts.database()))
                        .map_err(anyhow::Error::msg)?;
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
                    .map_err(anyhow::Error::msg)?
                }
            };
            if !host.is_loopback() {
                eprintln!("plektaro: plain HTTP – put a proxy with TLS in front of it");
            }
            let ready = |address: std::net::SocketAddr| println!("plektaro at http://{address} – Ctrl-C ends");
            runtime.block_on(plektaro_http::serve(workspace, mode, Some(lfs), Some(pulls), jobs, host, port, ready))?;
        }
        Command::Account { data, database, what } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let accounts = runtime.block_on(database.accounts(&data))?;
            match what {
                AccountCommand::List => {
                    for account in runtime.block_on(accounts.list())? {
                        let login = if account.login.is_some() { "login" } else { "-" };
                        println!(
                            "{}\t{login}\t{} keys\t{} tokens",
                            account.handle,
                            account.keys.len(),
                            account.tokens.len()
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
                AccountCommand::Token { handle, title } => {
                    println!("{}", runtime.block_on(accounts.add_token(&handle, &title))?.1)
                }
            }
        }
        Command::Import { source, into, data, database, people, private, public, token_file, api } => {
            let token = match token_file {
                Some(file) => Some(std::fs::read_to_string(&file).with_context(|| file.display().to_string())?),
                None => std::env::var("GITHUB_TOKEN").ok(),
            };
            let token = token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
            let (owner, name) = into.split_once('/').context("--into is <owner>/<name>")?;
            let into = plektaro_service::Repo::new(owner, name)?;
            let runtime = tokio::runtime::Runtime::new()?;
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
            let git = Workspace::open_beside(&data, std::env::current_exe()?)?.git()?;
            let what = Import { api, source, token, into, private, people: mapped };
            let done = runtime.block_on(import(&git, accounts.database(), &what, &|line| eprintln!("{line}")))?;
            println!(
                "{owner}/{name}: {} issues, {} pull requests, {} comments and reviews – {}",
                done.issues,
                done.pulls,
                done.comments,
                if done.private { "private" } else { "public" }
            );
            if done.lfs {
                println!(
                    "It has files in Git LFS, which are not imported: `git lfs fetch --all` there, `git lfs push --all` here."
                );
            }
        }
        Command::Backup { data, to, keep, database, blobs } => {
            let url = plektaro_service::database_url(&data, database.url)?;
            let runtime = tokio::runtime::Runtime::new()?;
            let keep = keep.map(|keep| keep as usize);
            let done =
                runtime.block_on(plektaro_service::backup(&data, &to, url.as_deref(), blobs.as_deref(), keep))?;
            for repo in &done.left_out {
                eprintln!("plektaro: {repo} is not in the backup: the database did not know it yet");
            }
            println!("{}: {}", done.folder.display(), contents(&done));
        }
        Command::Restore { backup, data } => {
            let runtime = tokio::runtime::Runtime::new()?;
            let done = runtime.block_on(plektaro_service::restore(&backup, &data, &std::env::current_exe()?))?;
            println!("{}: {}, as of {}", data.display(), contents(&done), done.made);
            println!("Before people reach it again: push the logs of works that are newer elsewhere (docs/server.md).");
        }
        Command::Ssh { data, database, what } => {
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
        Command::Openapi => println!("{}", plektaro_http::openapi()),
        Command::Verify { repo, what } => {
            let work = LocalWork::open(repo)?;
            let log_only = matches!(what, Verify::Log);
            let answer = match what {
                Verify::Log => work.verify_log(),
                Verify::Ref { reference } => work.verify_ref(&reference)?,
                Verify::Deploy { request } => {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
                    work.verify_deploy(&request, now)?
                }
            };
            std::process::exit(report(&work, answer, log_only));
        }
        Command::Key { key, what } => {
            let file = key_file(key)?;
            let device = match what {
                Key::New => new_device(&file)?,
                Key::Show => load_device(&file)?,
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
        Command::Adopt(what) => adopt::run(what)?,
        Command::Issue { place, what } => tokio::runtime::Runtime::new()?.block_on(forge::issue(&place, what))?,
        Command::Pr { place, what } => tokio::runtime::Runtime::new()?.block_on(forge::pull(&place, what))?,
        Command::Log { repo, what } => match what {
            LogCommand::Pull { remote } => println!("{}", merge_remote_log(&repo, &remote)?),
        },
        Command::Deploy { repo, remote, what } => match what {
            Deploy::Request { key, environment, commit, by, run_id, run_url } => {
                let run = run_id.zip(run_url).map(|(id, url)| Run { id, url });
                let request = DeployRequest { environment, commit, run, by };
                println!("{}", request_deployment(&repo, &remote, &mut device(key)?, &request)?);
            }
            Deploy::Wait { request, timeout, every } => {
                let (timeout, every) = (Duration::from_secs(timeout), Duration::from_secs(every));
                let answer = wait_for_approval(&repo, &remote, &request, timeout, every)?;
                std::process::exit(report(&LocalWork::open(&repo)?, answer, false));
            }
            Deploy::Report { key, request, result } => {
                let result = match result {
                    DeployResult::Done => DeployOutcome::Done,
                    DeployResult::Failed => DeployOutcome::Failed,
                };
                println!("{}", report_deployment(&repo, &remote, &mut device(key)?, &request, result)?);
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
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            capabilities.push(format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH));
            let mut kinds: Vec<String> = Vec::new();
            kinds.extend((!containers_only).then(|| "process".into()));
            kinds.extend(container_tool.as_ref().map(|_| "container".into()));
            let work_dir = work_dir.unwrap_or_else(kernoid_runner::exec::default_work_dir);
            let cache_dir = cache_dir.unwrap_or_else(|| work_dir.join("cache"));
            let caches = (cache_size > 0)
                .then(|| runner::Caches::open(cache_dir, &server, cache_size.saturating_mul(1 << 30)))
                .transpose()?;
            let machine = runner::Machine { variables: runner::variables(&env)?, caches };
            let config = Config { name, capabilities, kinds, work_dir, container_tool, concurrency, max_log: 16 << 20 };
            let stop = CancellationToken::new();
            tokio::runtime::Runtime::new()?.block_on(async {
                let stopping = stop.clone();
                tokio::spawn(async move {
                    plektaro_http::stopped().await;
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
            anyhow::ensure!(name == "pre-receive" || name == "post-receive", "no hook {name}");
            let mut changes = Vec::new();
            for line in std::io::stdin().lock().lines() {
                changes.push(RefChange::parse(&line?).context("a line of the hook's input")?);
            }
            let mut server = ServerPush::from_env()?;
            let repo = std::env::current_dir()?;
            if name == "pre-receive" {
                if let Err(reasons) = pre_receive(&repo, &changes, server.as_mut()) {
                    for reason in reasons {
                        eprintln!("plektaro: {reason}");
                    }
                    std::process::exit(1);
                }
            } else {
                // The push has happened; what goes wrong here is told, not refused.
                if let Some(server) = server.as_mut() {
                    match post_receive(&repo, &changes, server) {
                        Ok(done) => done.iter().for_each(|line| eprintln!("plektaro: {line}")),
                        Err(error) => eprintln!("plektaro: the push is not recorded in the log: {error}"),
                    }
                }
                if let Err(error) = keep_merged(&repo, &changes) {
                    eprintln!("plektaro: what was squashed is not kept: {error}");
                }
                // After that: a deployment takes only a commit that the log says was pushed.
                let pusher = std::env::var("PLEKTARO_PUSHER").ok().filter(|p| !p.is_empty());
                match tokio::runtime::Runtime::new()?.block_on(start_jobs(&repo, &changes, pusher.as_deref())) {
                    Ok(done) => done.iter().for_each(|line| eprintln!("plektaro: {line}")),
                    Err(error) => eprintln!("plektaro: no jobs started: {error}"),
                }
            }
        }
    }
    Ok(())
}
