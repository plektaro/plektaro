// SPDX-License-Identifier: AGPL-3.0-or-later
//! `plk adopt`: shows what a baseline would confirm, asks, and signs (RFC 0003).

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use kernoid_runtime::{
    bail, ensure,
    error::{Context, Result},
};
use plektaro_service::{Known, LocalWork, Standing, adopt, approve_baseline, pending_baseline, printable, to_adopt};

kernoid_runtime::commands! {
    pub struct Adopt {
        /// The repository.
        #[arg(long, default = ".")]
        repo: PathBuf,
        /// The key's file.
        #[arg(long)]
        key: Option<PathBuf>,
        /// The remote whose refs are confirmed and whose log gets the event; `origin` if there is one.
        #[arg(long, conflicts = "local")]
        remote: Option<String>,
        /// Confirm the refs of this repository itself; nothing is pushed.
        #[arg(long)]
        local: bool,
        /// The refs, e.g. refs/heads/main. Without any: those the rules protect or an environment takes commits from, as
        /// far as the log does not account for them.
        refs: Vec<String>,
        /// All branches and tags the log does not account for.
        #[arg(long, conflicts = "refs")]
        all: bool,
        /// Agree to a baseline that waits, by its id.
        #[arg(long, conflicts = "refs", conflicts = "all", conflicts = "note")]
        approve: Option<String>,
        /// A note to show with it, such as where the repository came from.
        #[arg(long)]
        note: Option<String>,
        /// Sign without asking. Refused if this copy did not know what is to be confirmed.
        #[arg(long)]
        yes: bool,
    }
}

pub fn run(what: Adopt) -> Result<()> {
    let repo = &what.repo;
    let remote = match (what.local, &what.remote) {
        (true, _) => None,
        (false, Some(remote)) => Some(remote.clone()),
        (false, None) => has_origin(repo)?.then(|| "origin".to_owned()),
    };
    let remote = remote.as_deref();
    let id = match &what.approve {
        Some(id) => {
            let (baseline, refs) = pending_baseline(repo, remote, id)?;
            let agreed: Vec<&str> = baseline.agreed.iter().map(String::as_str).collect();
            println!(
                "baseline {id}, agreed by {}",
                if agreed.is_empty() { "no one yet".into() } else { agreed.join(", ") }
            );
            if let Some(note) = &baseline.note {
                println!("  {}", printable(note));
            }
            show(&refs);
            confirm(&refs, what.yes)?;
            approve_baseline(repo, remote, &mut crate::device(what.key)?, id)?;
            id.clone()
        }
        None => {
            let found = to_adopt(repo, remote, &what.refs, what.all)?;
            for (id, refs) in &found.waiting {
                println!("{} wait for more persons: plk adopt --approve {id}", refs.join(", "));
            }
            if found.refs.is_empty() {
                if found.waiting.is_empty() {
                    println!("nothing to confirm");
                }
                return Ok(());
            }
            show(&found.refs);
            confirm(&found.refs, what.yes)?;
            adopt(repo, remote, &mut crate::device(what.key)?, &found.refs, what.note)?
        }
    };
    let work = LocalWork::open(repo)?;
    let baseline = work.verifier().baselines().find(|b| b.event.to_string() == id).context("the baseline is gone")?;
    match baseline.in_effect {
        true => println!("in effect: {id}"),
        false => println!(
            "signed; {} of {} persons agree. The others: plk adopt --approve {id}",
            baseline.agreed.len(),
            baseline.threshold
        ),
    }
    Ok(())
}

fn has_origin(repo: &Path) -> Result<bool> {
    let output = std::process::Command::new("git").arg("-C").arg(repo).args(["remote"]).output()?;
    ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr).trim());
    Ok(String::from_utf8_lossy(&output.stdout).lines().any(|name| name == "origin"))
}

fn show(refs: &[Standing]) {
    for r in refs {
        println!("{}", printable(&r.reference));
        println!("  at      {}", r.at);
        if !r.commit.is_empty() {
            println!("  commit  {}", printable(&r.commit));
        }
        match r.commits {
            Some(count) => println!("  history {count} commits"),
            None => println!("  history not known: a shallow copy"),
        }
        let known = match r.known {
            Known::Reached => "had it on a branch or tag",
            Known::Present => "had it, but on no branch or tag",
            Known::New => "did NOT have it until now",
        };
        println!("  yours   this copy {known}");
    }
}

fn confirm(refs: &[Standing], yes: bool) -> Result<()> {
    println!(
        "You confirm that these refs stand there and that the rules begin here – not that what came before was reviewed."
    );
    if yes {
        let new: Vec<&str> = refs.iter().filter(|r| r.known == Known::New).map(|r| r.reference.as_str()).collect();
        ensure!(
            new.is_empty(),
            "this copy did not know what {} stands at: look at it, and sign without --yes",
            new.join(", ")
        );
        return Ok(());
    }
    ensure!(std::io::stdin().is_terminal(), "nobody to ask: --yes signs without");
    print!("Sign? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    match answer.trim() {
        "y" | "Y" | "yes" => Ok(()),
        _ => bail!("nothing signed"),
    }
}
