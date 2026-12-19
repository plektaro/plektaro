// SPDX-License-Identifier: AGPL-3.0-or-later
//! A server checks every push against the work's rules (RFC 0001, 11): the real program, the real git.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");

fn plektaro(dir: &Path, args: &[&str]) -> Output {
    Command::new(PLEKTARO).args(args).current_dir(dir).env_remove("PLEKTARO_KEY").output().unwrap()
}

fn ok(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org", "-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap()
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
        .args(["serve", "--open", "--port", "0", "--data"])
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

fn post(address: &str, path: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("plektaro-enforce-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn a_server_lets_through_only_what_the_rules_allow() {
    let root = scratch("server");
    let server = serve(&root.join("data"));
    assert!(post(&server.1, "/api/v1/repos", r#"{"owner":"ada","name":"notes"}"#).starts_with("HTTP/1.1 201"));
    let url = format!("http://{}/ada/notes.git", server.1);

    // Ada's device and her work: main is protected – only maintainers move it, without merges.
    let key = root.join("ada.key");
    let key = key.to_str().unwrap();
    assert!(ok(plektaro(&root, &["key", "new", "--key", key])).starts_with("key sha256:"));
    let rules = root.join("rules.json");
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"]},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "maintainers"}, "history": "linear"}]}"#,
    )
    .unwrap();
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &["init", "-q", "--object-format=sha256"]));
    ok(git(&work, &["remote", "add", "origin", &url]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]));
    let init = ["init", "--key", key, "--name", "notes", "--handle", "ada", "--rules", rules.to_str().unwrap()];
    assert!(ok(plektaro(&work, &init)).starts_with("work notes (sha256:"));

    let push = |extra: &[&str]| {
        let mut args = vec!["push", "--porcelain", "origin", "main", "refs/plektaro/log:refs/plektaro/log"];
        args.extend_from_slice(extra);
        git(&work, &args)
    };
    let refused = |output: &Output, why: &str| {
        let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(!output.status.success() && text.contains(why), "expected {why:?}: {text}");
    };

    // Without a signed move, main is refused – the log, pushed with it, too: a push is all or nothing.
    refused(&push(&[]), "protected – push a signed ref_update");
    // Signed, it goes through.
    ok(plektaro(&work, &["sign-ref", "--key", key, "refs/heads/main"]));
    ok(push(&[]));

    // The next commit needs its own signed move from where the server's main stands.
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "Second"]));
    refused(&push(&[]), "protected");
    ok(plektaro(&work, &["sign-ref", "--key", key, "refs/heads/main", "--from", "refs/remotes/origin/main"]));
    ok(push(&[]));

    // A rewrite of main, even signed, is not a fast-forward.
    ok(git(&work, &["reset", "-q", "--hard", "HEAD~1"]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "Other second"]));
    ok(plektaro(&work, &["sign-ref", "--key", key, "refs/heads/main", "--from", "refs/remotes/origin/main"]));
    refused(&push(&["--force"]), "not a fast-forward");

    // A log that drops the server's history is refused.
    let lonely = root.join("lonely");
    std::fs::create_dir(&lonely).unwrap();
    ok(git(&lonely, &["init", "-q", "--object-format=sha256"]));
    ok(git(&lonely, &["commit", "-q", "--allow-empty", "-m", "Elsewhere"]));
    ok(plektaro(&lonely, &init));
    let force_log = git(&lonely, &["push", "--force", &url, "refs/plektaro/log:refs/plektaro/log"]);
    refused(&force_log, "only moves forward");

    // Refs no rule protects are free.
    ok(git(&work, &["push", "-q", "origin", "HEAD:refs/heads/topic"]));

    // A mirror of the server verifies what it holds: the log, main and every move of it.
    let mirror = root.join("mirror.git");
    ok(git(&root, &["clone", "-q", "--mirror", &url, mirror.to_str().unwrap()]));
    let log = ok(plektaro(&mirror, &["verify", "log"]));
    assert!(log.contains("\nvalid\n"), "{log}");
    let main = ok(plektaro(&mirror, &["verify", "ref", "refs/heads/main"]));
    assert!(main.contains("\nvalid\n"), "{main}");
    // The topic branch moved without a signed move: free on the server, but not attested.
    let topic = plektaro(&mirror, &["verify", "ref", "refs/heads/topic"]);
    assert_eq!(topic.status.code(), Some(1), "{}", String::from_utf8_lossy(&topic.stdout));
}
