// SPDX-License-Identifier: AGPL-3.0-or-later
//! A server's limits, over HTTP and SSH: the size of a push, what an owner may have, and requests of one address.
//! With `PLEKTARO_TEST_DATABASE_URL` against PostgreSQL, otherwise against SQLite.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");
const MIB: usize = 1 << 20;

struct Server(Child, String);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn database() -> Vec<String> {
    std::env::var("PLEKTARO_TEST_DATABASE_URL").map(|url| vec!["--database".into(), url]).unwrap_or_default()
}

fn serve(data: &Path, more: &[&str]) -> Server {
    let mut child = Command::new(PLEKTARO)
        .args(["serve", "--port", "0", "--data"])
        .arg(data)
        .args(database())
        .args(more)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let address = line.split_once("http://").unwrap().1.split_whitespace().next().unwrap().to_owned();
    Server(child, address)
}

fn ok(output: Output) -> String {
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    String::from_utf8(output.stdout).unwrap()
}

fn refused(output: Output, why: &str) {
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success() && text.contains(why), "expected {why:?}: {text}");
}

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org", "-c", "credential.helper="])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap()
}

/// The status and the body of an answer.
fn request(address: &str, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    let kind = if headers.contains("Content-Type") { "" } else { "Content-Type: application/json\r\n" };
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{kind}{headers}Content-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    (status, answer.split_once("\r\n\r\n").map(|(_, body)| body.to_owned()).unwrap_or_default())
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("plektaro-limits-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// Bytes nothing makes smaller, others for each `seed`.
fn noise(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let next = std::iter::repeat_with(move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()
    });
    next.flatten().take(size).collect()
}

#[test]
fn pushes_and_owners_have_their_size() {
    let root = scratch("size");
    let data = root.join("data");
    let handle = format!("ada{}", std::process::id());
    let account = |args: &[&str]| {
        let data = ["--data", data.to_str().unwrap()];
        ok(Command::new(PLEKTARO).arg("account").args(data).args(database()).args(args).output().unwrap())
    };
    let server = serve(&data, &["--max-push", "2", "--max-owner", "4"]);
    account(&["add", &handle]);
    let token = account(&["token", &handle]).split_whitespace().last().unwrap().to_owned();
    let bearer = format!("Authorization: Bearer {token}\r\n");
    let new = format!(r#"{{"owner":"{handle}","name":"notes"}}"#);
    assert_eq!(request(&server.1, "POST", "/api/v1/repos", &bearer, &new).0, 201);

    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &["init", "-q", "--object-format=sha256", "-b", "main"]));
    let http = format!("http://x:{token}@{}/{handle}/notes.git", server.1);
    let commit = |size: usize, seed: u64| {
        std::fs::write(work.join(format!("{seed}.bin")), noise(size, seed)).unwrap();
        ok(git(&work, &["add", "."]));
        ok(git(&work, &["commit", "-q", "-m", "More"]));
    };
    // What sshd runs for a key of this account.
    let ssh = root.join("ssh.sh");
    let database = database().join(" ");
    let script = format!(
        "#!/bin/sh\nfor asked; do :; done\nSSH_ORIGINAL_COMMAND=$asked exec '{PLEKTARO}' ssh --data '{}' {database} serve --account {handle}\n",
        data.display()
    );
    std::fs::write(&ssh, script).unwrap();
    let ssh = format!("core.sshCommand=sh '{}'", ssh.display());
    let over_ssh = format!("git@code.test:{handle}/notes.git");

    // Larger than a push may be: refused both ways.
    commit(3 * MIB, 1);
    refused(git(&work, &["push", "-q", &http, "main"]), "maximum allowed size");
    refused(git(&work, &["-c", &ssh, "push", "-q", &over_ssh, "main"]), "maximum allowed size");
    // Two that are not, …
    ok(git(&work, &["update-ref", "-d", "HEAD"]));
    ok(git(&work, &["rm", "-q", "--cached", "1.bin"]));
    std::fs::remove_file(work.join("1.bin")).unwrap();
    commit(3 * MIB / 2, 2);
    ok(git(&work, &["push", "-q", &http, "main"]));
    commit(3 * MIB / 2, 3);
    ok(git(&work, &["-c", &ssh, "push", "-q", &over_ssh, "main"]));
    // … and a third is more than what is left for the owner.
    commit(3 * MIB / 2, 4);
    refused(git(&work, &["push", "-q", &http, "main"]), "maximum allowed size");
    refused(git(&work, &["-c", &ssh, "push", "-q", &over_ssh, "main"]), "maximum allowed size");
    // Reading goes on.
    ok(git(&root, &["clone", "-q", &http, "copy"]));

    // Large files count, too: git-lfs asks before it sends them.
    let lfs = format!("/{handle}/notes.git/info/lfs/objects/batch");
    let basic = format!("Authorization: Bearer {token}\r\nContent-Type: application/vnd.git-lfs+json\r\n");
    let ask = |size: usize| {
        let oid = "a".repeat(64);
        let body = format!(r#"{{"operation":"upload","objects":[{{"oid":"{oid}","size":{size}}}]}}"#);
        request(&server.1, "POST", &lfs, &basic, &body)
    };
    let (status, full) = ask(2 * MIB);
    assert!(status == 200 && full.contains("507") && full.contains("no room left"), "{status} {full}");
    let (status, fits) = ask(1000);
    assert!(status == 200 && fits.contains("\"upload\"") && !fits.contains("507"), "{status} {fits}");
    drop(server);

    // With nothing left, there is no push and no new repository, and the reason is said.
    let server = serve(&data, &["--max-owner", "1"]);
    let http = format!("http://x:{token}@{}/{handle}/notes.git", server.1);
    refused(git(&work, &["push", &http, "main"]), "no room left");
    refused(git(&work, &["-c", &ssh, "push", "-q", &over_ssh, "main"]), "no room left");
    let more = format!(r#"{{"owner":"{handle}","name":"more"}}"#);
    let (status, why) = request(&server.1, "POST", "/api/v1/repos", &bearer, &more);
    assert!(status == 507 && why.contains("no room left"), "{status} {why}");
    drop(server);

    // Without limits all goes.
    let server = serve(&data, &["--max-owner", "0", "--max-push", "0"]);
    let http = format!("http://x:{token}@{}/{handle}/notes.git", server.1);
    ok(git(&work, &["push", "-q", &http, "main"]));
    commit(3 * MIB, 5);
    ok(git(&work, &["-c", &ssh, "push", "-q", &over_ssh, "main"]));
    drop(server);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_address_has_its_requests() {
    let root = scratch("requests");
    // One in a second after a thousand: however slow the machine, those here come faster.
    let server = serve(&root.join("data"), &["--max-requests", "1"]);
    let ask = |from: &str| request(&server.1, "GET", "/api/v1/health", &format!("X-Forwarded-For: {from}\r\n"), "").0;
    let refused = (0..3000).position(|_| ask("192.0.2.1") == 429);
    assert!(refused.is_some_and(|after| after >= 1000), "{refused:?}");
    // Another behind the same proxy is not held up by the first.
    assert_eq!(ask("192.0.2.2"), 204);
    drop(server);

    // Of a proxy that is not trusted nothing is believed: whatever it says, it is one address.
    let server = serve(&root.join("data"), &["--max-requests", "1", "--trusted-proxies", "192.0.2.0/24"]);
    let ask = |from: &str| request(&server.1, "GET", "/api/v1/health", &format!("X-Forwarded-For: {from}\r\n"), "").0;
    assert!((0..3000).any(|n| ask(&format!("198.51.100.{}", n % 250)) == 429));
    drop(server);
    let _ = std::fs::remove_dir_all(&root);
}
