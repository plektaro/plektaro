// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command line of plektaro: the terminal interface, the API with Git and the web app, the API's description, and
//! the verifier of a work's log.

use clap::{Parser, Subcommand};

use plektaro_service::{Answer, LocalWork, Outcome};

use plektaro_service::Workspace;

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
        data: std::path::PathBuf,
    },
    /// Prints the API's description in OpenAPI – what api/openapi.json holds.
    Openapi,
    /// Checks the log of a work (refs/plektaro/log) against its rules. Exit code 0 valid, 1 invalid, 2 not decidable.
    Verify {
        /// The repository: a work tree or a bare repository.
        #[arg(long, default_value = ".", global = true)]
        repo: std::path::PathBuf,
        #[command(subcommand)]
        what: Verify,
    },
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
        Command::Serve { port, data } => {
            let workspace = Workspace::open(&data)?;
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
    }
    Ok(())
}
