// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command line of plektaro: the terminal interface, the API with Git and the web app, and the API's description.

use clap::{Parser, Subcommand};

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
    }
    Ok(())
}
