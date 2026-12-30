// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deployments from a CI job, with any Git server (RFC 0001, 9): the job asks for one with a key of the work, waits
//! until the log has the approvals its environment needs, and reports what came of it – all through
//! `refs/plektaro/log`, fetched from and pushed to a remote.

use std::path::Path;
use std::time::{Duration, Instant};

use plektaro_core::{
    events::{Outcome as DeployOutcome, Payload, Run},
    log::Device,
    verify::{Answer, Outcome, Verifier, WORK},
};
use plektaro_git::{
    GitError,
    log::{LOG_REF, log_head, set_log_back},
};

use crate::{
    AppError,
    work::{LocalWork, merge_remote_log, now_ms, sign_taken},
};

/// What a CI job asks to deploy.
#[derive(Debug, Clone)]
pub struct DeployRequest {
    /// The environment's name.
    pub environment: String,
    /// The commit: any revision git knows here, such as `HEAD`.
    pub commit: String,
    /// The CI run that asks.
    pub run: Option<Run>,
    /// The person behind the run – needed when the key is the work's own, as a runner's is.
    pub by: Option<String>,
}

pub(crate) fn git(repo: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(repo).env("GIT_TERMINAL_PROMPT", "0");
    command
}

/// The commit a revision names, as events write it.
pub(crate) fn commit_id(repo: &Path, revision: &str) -> Result<String, AppError> {
    let output = git(repo)
        .args(["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{revision}^{{commit}}")])
        .output()
        .map_err(GitError::from)?;
    match output.status.success() {
        true => Ok(format!("git:{}", String::from_utf8_lossy(&output.stdout).trim())),
        false => Err(AppError::Work(format!("no commit {revision}"))),
    }
}

/// Signs `payload` on top of the remote's log and pushes it. If another event got there first, this one is dropped and
/// signed again on top of it: jobs that share a key and run at once must not fork its chain (RFC 0001, 10).
pub(crate) fn sign_and_push(
    repo: &Path,
    remote: &str,
    device: &mut Device,
    payload: &Payload,
    message: &str,
    check: impl Fn(&Verifier, &str) -> Result<(), String>,
) -> Result<String, AppError> {
    let mut last: Option<(String, String)> = None;
    for _ in 0..10 {
        let merged = merge_remote_log(repo, remote)?;
        if let Some((id, why)) = last.take() {
            // The push may have arrived although git could not tell.
            if LocalWork::open(repo)?.has(&id) {
                return Ok(id);
            }
            if merged == "nothing new" {
                return Err(GitError::Git(why).into());
            }
        }
        let before = log_head(repo)?;
        let id = sign_taken(repo, device, payload, message, &check)?;
        let output = git(repo)
            .args(["push", "--quiet", remote, &format!("{LOG_REF}:{LOG_REF}")])
            .output()
            .map_err(GitError::from)?;
        if output.status.success() {
            return Ok(id);
        }
        if let (Some(before), Some(after)) = (before, log_head(repo)?) {
            set_log_back(repo, &after, &before)?;
        }
        last = Some((id, String::from_utf8_lossy(&output.stderr).trim().to_owned()));
    }
    Err(AppError::Work("the remote's log kept moving; the event is not recorded".into()))
}

/// Asks for a deployment: signs a `deployment_request` with this device's key and pushes the log. The request's id –
/// what approvals name. Refused if it could never be approved: no such environment, or a commit it does not take.
pub fn request_deployment(
    repo: &Path,
    remote: &str,
    device: &mut Device,
    request: &DeployRequest,
) -> Result<String, AppError> {
    let commit = commit_id(repo, &request.commit)?;
    let payload = Payload::DeploymentRequest {
        environment: request.environment.clone(),
        commit: commit.clone(),
        run: request.run.clone(),
        by: request.by.clone(),
        results: Vec::new(),
    };
    sign_and_push(repo, remote, device, &payload, "Ask for a deployment", |verifier, signer| {
        match (signer, &request.by) {
            (WORK, None) => return Err("a key of the work names the person behind the run".into()),
            (person, Some(by)) if person != WORK && person != by => {
                return Err(format!("the key is {person}'s: only a key of the work asks for someone else"));
            }
            _ => {}
        }
        verifier.deployable(&request.environment, &commit)
    })
}

/// Waits until the deployment `request` may go ahead, fetching the remote's log `every` so often – for `timeout` at
/// most. The verifier's last answer: valid if it may.
pub fn wait_for_approval(
    repo: &Path,
    remote: &str,
    request: &str,
    timeout: Duration,
    every: Duration,
) -> Result<Answer, AppError> {
    let start = Instant::now();
    loop {
        merge_remote_log(repo, remote)?;
        let answer = LocalWork::open(repo)?.verify_deploy(request, now_ms())?;
        let left = timeout.saturating_sub(start.elapsed());
        if answer.outcome == Outcome::Valid || left.is_zero() {
            return Ok(answer);
        }
        std::thread::sleep(every.min(left));
    }
}

/// Reports what came of a deployment: signs `deployed` with this device's key – one of the work – and pushes the log.
/// The event's id.
pub fn report_deployment(
    repo: &Path,
    remote: &str,
    device: &mut Device,
    request: &str,
    result: DeployOutcome,
) -> Result<String, AppError> {
    let payload = Payload::Deployed { request: request.to_owned(), result };
    sign_and_push(repo, remote, device, &payload, "Report a deployment", |_, _| Ok(()))
}
