// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command line of plektaro: the terminal interface, the API with Git and the web app, the API's description, the
//! verifier of a work's log, this device's key and the events it signs, the hook that checks every push, the accounts of
//! a server and Git over SSH behind OpenSSH's sshd.

use std::{
    io::{BufRead, Read},
    net::IpAddr,
    path::PathBuf,
};

use anyhow::Context;
use clap::{Parser, Subcommand};

use plektaro_http::{LoginSettings, Mode};
use plektaro_service::{
    Accounts, Answer, Device, LocalWork, Outcome, Payload, RefChange, RuleSet, ServerPush, Workspace, authorized_key,
    default_key_file, load_device, merge_remote_log, new_device, post_receive, pre_receive, server_key_file,
    ssh_command,
};

/// Where every work comes together: branches, merges and signed approvals for any kind of work.
#[derive(Debug, Parser)]
#[command(name = "plektaro", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// The terminal interface.
    Tui,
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
        #[arg(long)]
        public_url: Option<String>,
        /// The OpenID provider people log in with, e.g. a kernoid: https://id.example.org.
        #[arg(long, requires_all = ["public_url", "oidc_client_id"])]
        oidc_issuer: Option<String>,
        /// The server's application at the provider; its redirect URI is <public-url>/auth/callback.
        #[arg(long)]
        oidc_client_id: Option<String>,
        /// A file with the application's secret; without it, a public client.
        #[arg(long)]
        oidc_client_secret_file: Option<PathBuf>,
        /// Let the provider be reached over plain HTTP and at private addresses – for development only.
        #[arg(long)]
        oidc_allow_private: bool,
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
    /// Git over SSH: what OpenSSH's sshd runs (see docs/ssh.md).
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
    /// The log of a work and its other copies.
    Log {
        /// The repository.
        #[arg(long, default_value = ".", global = true)]
        repo: PathBuf,
        #[command(subcommand)]
        what: LogCommand,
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

/// Prints an answer and gives its exit code.
fn report(work: &LocalWork, answer: Answer) -> i32 {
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
    for unchecked in work.unchecked() {
        println!("  not checked yet: {unchecked}");
    }
    answer.outcome.exit_code()
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Tui => plektaro_tui::run(&mut Workspace::new())?,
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
            runtime.block_on(plektaro_http::serve(workspace, mode, Some(lfs), Some(pulls), host, port, ready))?;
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
                    let command =
                        runtime.block_on(ssh_command(&data, &accounts, &account, &request, protocol.as_deref()));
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
            let answer = match what {
                Verify::Log => work.verify_log(),
                Verify::Ref { reference } => work.verify_ref(&reference)?,
                Verify::Deploy { request } => {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
                    work.verify_deploy(&request, now)?
                }
            };
            std::process::exit(report(&work, answer));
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
            let id = LocalWork::init(repo, &mut device(key)?, &name, &handle, &device_name, rules)?;
            println!("work {name} ({id})");
        }
        Command::Sign { repo, key, event } => {
            let payload: Payload = serde_json::from_str(&event).context("the event")?;
            println!("{}", LocalWork::sign(repo, &mut device(key)?, &payload)?);
        }
        Command::SignRef { repo, key, reference, from } => {
            println!("{}", LocalWork::sign_ref(repo, &mut device(key)?, &reference, from.as_deref())?);
        }
        Command::Log { repo, what } => match what {
            LogCommand::Pull { remote } => println!("{}", merge_remote_log(&repo, &remote)?),
        },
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
            } else if let Some(server) = server.as_mut() {
                // The push has happened; what goes wrong here is told, not refused.
                match post_receive(&repo, &changes, server) {
                    Ok(done) => done.iter().for_each(|line| eprintln!("plektaro: {line}")),
                    Err(error) => eprintln!("plektaro: the push is not recorded in the log: {error}"),
                }
            }
        }
    }
    Ok(())
}
