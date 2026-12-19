// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command line of plektaro: the terminal interface, the API with Git and the web app, the API's description, the
//! verifier of a work's log, this device's key and the events it signs, and the hook that checks every push.

use std::{io::BufRead, path::PathBuf};

use anyhow::Context;
use clap::{Parser, Subcommand};

use plektaro_service::{
    Answer, Device, LocalWork, Outcome, Payload, RefChange, RuleSet, Workspace, default_key_file, load_device,
    new_device, pre_receive,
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
    /// The API, Git's smart HTTP protocol and the web app on this device.
    Serve {
        /// The port on 127.0.0.1.
        #[arg(long, default_value_t = 18100)]
        port: u16,
        /// The folder of the repositories, made if it is missing. OPEN: a default per platform.
        #[arg(long, default_value = "plektaro-data")]
        data: PathBuf,
        /// Do not check pushes against the works' rules.
        #[arg(long)]
        no_rules: bool,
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
    /// What git runs on a server: checks a push against the work's rules (pre-receive).
    #[command(hide = true)]
    Hook {
        /// The hook: pre-receive.
        name: String,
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
        Command::Serve { port, data, no_rules } => {
            let workspace = match no_rules {
                true => Workspace::open(&data)?,
                false => Workspace::open_enforcing(&data, std::env::current_exe()?)?,
            };
            let ready = |address: std::net::SocketAddr| println!("plektaro at http://{address} – Ctrl-C ends");
            tokio::runtime::Runtime::new()?.block_on(plektaro_http::serve(workspace, port, ready))?;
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
        Command::Hook { name } => {
            anyhow::ensure!(name == "pre-receive", "no hook {name}");
            let mut changes = Vec::new();
            for line in std::io::stdin().lock().lines() {
                changes.push(RefChange::parse(&line?).context("a line of the hook's input")?);
            }
            if let Err(reasons) = pre_receive(&std::env::current_dir()?, &changes) {
                for reason in reasons {
                    eprintln!("plektaro: {reason}");
                }
                std::process::exit(1);
            }
        }
    }
    Ok(())
}
