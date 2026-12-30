// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a server holds when many push at once, or when it stops in the middle of a push: every push it accepted is in
//! the log of the work, so that each branch verifies in a copy, and its jobs start. The real program, the real git.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

use plektaro_service::{Accounts, Jobs, Repo, Workspace};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env_remove("PLEKTARO_KEY")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs([("GIT_AUTHOR_NAME", "Test"), ("GIT_AUTHOR_EMAIL", "test@example.org")])
        .envs([("GIT_COMMITTER_NAME", "Test"), ("GIT_COMMITTER_EMAIL", "test@example.org")])
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn ok(output: Output) -> String {
    assert!(output.status.success(), "{}", text(&output));
    String::from_utf8(output.stdout).unwrap()
}

/// The server, ended when dropped.
struct Server(Child, String);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(data: &Path) -> Server {
    let mut child = Command::new(PLEKTARO)
        .args(["serve", "--port", "0", "--data"])
        .arg(data)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let address = line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned();
    Server(child, address)
}

fn post(address: &str, path: &str, token: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

/// A server with Ada's work `ada/notes`, which takes the server's key; `main` is pushed.
struct Setup {
    root: PathBuf,
    data: PathBuf,
    server: Server,
    url: String,
    work: PathBuf,
}

fn setup(name: &str) -> Setup {
    let root = std::env::temp_dir().join(format!("plektaro-durability-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let data = root.join("data");
    let folder = data.to_str().unwrap();
    ok(run(PLEKTARO, &root, &["account", "--data", folder, "add", "ada"]));
    let token = ok(run(PLEKTARO, &root, &["account", "--data", folder, "token", "ada"])).trim().to_owned();
    let server = serve(&data);
    let made = post(&server.1, "/api/v1/repos", &token, r#"{"owner":"ada","name":"notes"}"#);
    assert!(made.starts_with("HTTP/1.1 201"), "{made}");
    let url = format!("http://ada:{token}@{}/ada/notes.git", server.1);
    let public = ok(run(PLEKTARO, &root, &["server-key", "--data", folder]));
    let public = public.lines().find_map(|l| l.strip_prefix("public ")).unwrap().to_owned();
    let (key, rules, work) = (root.join("ada.key"), root.join("rules.json"), root.join("work"));
    let key = key.to_str().unwrap();
    ok(run(PLEKTARO, &root, &["key", "new", "--key", key]));
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"]},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "maintainers"}}]}"#,
    )
    .unwrap();
    std::fs::create_dir(&work).unwrap();
    ok(run("git", &work, &["init", "-q", "--object-format=sha256", "--initial-branch=main"]));
    ok(run("git", &work, &["remote", "add", "origin", &url]));
    ok(run("git", &work, &["commit", "-q", "--allow-empty", "-m", "First"]));
    let init = ["init", "--key", key, "--name", "notes", "--handle", "ada", "--rules", rules.to_str().unwrap()];
    ok(run(PLEKTARO, &work, &init));
    let server_key = format!(r#"{{"kind":"key_added","handle":"work","device":"server","public":"{public}"}}"#);
    ok(run(PLEKTARO, &work, &["sign", "--key", key, &server_key]));
    ok(run("git", &work, &["push", "-q", "origin", "main", "refs/plektaro/log:refs/plektaro/log"]));
    Setup { root, data, server, url, work }
}

/// What a fresh copy of the server says about its branches: those that do not verify, and why.
fn unverified(setup: &Setup, branches: &[String]) -> Vec<String> {
    let mirror = setup.root.join("mirror.git");
    let _ = std::fs::remove_dir_all(&mirror);
    ok(run("git", &setup.root, &["clone", "-q", "--mirror", &setup.url, mirror.to_str().unwrap()]));
    let mut wrong = Vec::new();
    for branch in branches {
        let said = run(PLEKTARO, &mirror, &["verify", "ref", &format!("refs/heads/{branch}")]);
        if !said.status.success() {
            wrong.push(format!("{branch}: {}", text(&said)));
        }
    }
    wrong
}

#[test]
fn pushes_at_the_same_time_are_all_recorded() {
    let setup = setup("at-once");
    let branches: Vec<String> = (0..12).map(|n| format!("topic-{n}")).collect();
    let said: Vec<Output> = std::thread::scope(|scope| {
        let pushes: Vec<_> = branches
            .iter()
            .map(|branch| {
                let (work, to) = (&setup.work, format!("main:refs/heads/{branch}"));
                scope.spawn(move || run("git", work, &["push", "origin", &to]))
            })
            .collect();
        pushes.into_iter().map(|push| push.join().unwrap()).collect()
    });
    let lost: Vec<String> = said.iter().map(text).filter(|t| t.contains("not recorded")).collect();
    assert!(said.iter().all(|push| push.status.success()));
    assert!(lost.is_empty(), "{} of {} pushes were not recorded: {}", lost.len(), said.len(), lost[0]);
    let wrong = unverified(&setup, &branches);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(setup.data.is_dir() && !setup.server.1.is_empty());
    let _ = std::fs::remove_dir_all(&setup.root);
}

/// Pushes `what` into the repository on the server's disk, as the server's own git does – and as if the machine had
/// stopped once the refs were moved: post-receive never runs.
fn push_cut_off(setup: &Setup, id: &str, what: &str) {
    let served = setup.data.join("ada/notes.git");
    let hook = served.join("hooks/post-receive");
    let whole = std::fs::read(&hook).unwrap();
    std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
    let pushed = Command::new("git")
        .args(["push", "-q", served.to_str().unwrap(), what])
        .current_dir(&setup.work)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("PLEKTARO_PUSH", id)
        .env("PLEKTARO_PUSHER", "ada")
        .env("PLEKTARO_SERVER_KEY", setup.data.join(".plektaro/server.key"))
        .env("PLEKTARO_DATA", &setup.data)
        .output()
        .unwrap();
    ok(pushed);
    std::fs::write(&hook, whole).unwrap();
}

fn commit(setup: &Setup, message: &str) {
    ok(run("git", &setup.work, &["commit", "-q", "--allow-empty", "-m", message]));
}

fn notes(setup: &Setup) -> usize {
    std::fs::read_dir(setup.data.join("ada/notes.git/plektaro-pushes")).map_or(0, |there| there.count())
}

#[test]
fn a_push_cut_off_is_recorded_before_the_next_one() {
    let setup = setup("next");
    let branches = ["main".to_owned(), "topic".to_owned()];
    assert_eq!(notes(&setup), 0, "a push that is through leaves no note");
    commit(&setup, "Second");
    push_cut_off(&setup, "01-1-0", "main");
    push_cut_off(&setup, "01-1-1", "main:refs/heads/topic");
    commit(&setup, "Third");
    push_cut_off(&setup, "02-1-0", "main");
    assert_eq!(unverified(&setup, &branches).len(), 2, "the gap this test is about");

    commit(&setup, "Fourth");
    ok(run("git", &setup.work, &["push", "-q", "origin", "main", "main:refs/heads/topic"]));
    let wrong = unverified(&setup, &branches);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let _ = std::fs::remove_dir_all(&setup.root);
}

#[test]
fn the_server_finishes_a_push_that_was_cut_off() {
    let setup = setup("server");
    std::fs::create_dir_all(setup.work.join(".plektaro")).unwrap();
    std::fs::write(setup.work.join(".plektaro/ci.toml"), "[job.test]\nrun = \"true\"\n").unwrap();
    ok(run("git", &setup.work, &["add", "."]));
    commit(&setup, "Jobs");
    push_cut_off(&setup, "01-1-0", "main");
    ok(run("git", &setup.work, &["branch", "gone"]));
    push_cut_off(&setup, "02-1-0", "gone");
    push_cut_off(&setup, "03-1-0", ":refs/heads/gone");
    assert_eq!(notes(&setup), 3);

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let runs = runtime.block_on(async {
        let accounts = Accounts::connect(&setup.data, None).await.unwrap();
        let workspace = Workspace::open_enforcing(&setup.data, PLEKTARO).unwrap();
        let jobs = Jobs::open(workspace.git().unwrap(), accounts.database().clone(), &setup.data).unwrap();
        // One that may still be on its way is left alone.
        jobs.catch_up(std::time::Duration::from_secs(600)).await.unwrap();
        assert_eq!(notes(&setup), 3);
        jobs.catch_up(std::time::Duration::ZERO).await.unwrap();
        jobs.catch_up(std::time::Duration::ZERO).await.unwrap();
        jobs.runs(&Repo::new("ada", "notes").unwrap(), None).await.unwrap()
    });
    assert_eq!(notes(&setup), 0);
    let started: Vec<_> = runs.iter().map(|run| run.reference.as_str()).collect();
    assert_eq!(started, ["refs/heads/main"]);
    let wrong = unverified(&setup, &["main".to_owned()]);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let _ = std::fs::remove_dir_all(&setup.root);
}
