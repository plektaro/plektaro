// SPDX-License-Identifier: AGPL-3.0-or-later
//! Two instances of a server on one folder – as several replicas behind a load balancer on a shared volume: they
//! start at the same time (one server key, one set of tables), share accounts and repositories, make a repository
//! once however many are asked at once, and stop cleanly on SIGTERM. With `PLEKTARO_TEST_DATABASE_URL` against
//! PostgreSQL (as in production), otherwise against SQLite in the folder.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");

fn ok(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// git with no configuration of the machine's, and `token` as the password it is asked for.
fn git(dir: &Path, token: &str, args: &[&str]) -> Output {
    let helper = format!("!f() {{ echo username=x; echo password={token}; }}; f");
    Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org", "-c", "init.defaultBranch=main"])
        .args(["-c", "credential.helper=", "-c", &format!("credential.helper={helper}")])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap()
}

/// An instance of the server, ended when dropped.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The status and the body of an answer.
fn request(address: &str, method: &str, path: &str, token: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    (status, answer.split_once("\r\n\r\n").map(|(_, body)| body.to_owned()).unwrap_or_default())
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("plektaro-instances-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn start(data: &Path, database: Option<&str>) -> Child {
    Command::new(PLEKTARO)
        .args(["serve", "--port", "0", "--data"])
        .arg(data)
        .args(database.iter().flat_map(|url| ["--database", url]))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

fn address(child: &mut Child) -> String {
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    line.split("http://")
        .nth(1)
        .unwrap_or_else(|| panic!("no address in {line:?}"))
        .split(' ')
        .next()
        .unwrap()
        .to_owned()
}

#[test]
fn two_instances_share_one_folder() {
    let database = std::env::var("PLEKTARO_TEST_DATABASE_URL").ok();
    let root = scratch("two");
    let data = root.join("data");

    // Both start at once on a folder that has nothing yet: no key, no tables.
    let (mut first, mut second) = (start(&data, database.as_deref()), start(&data, database.as_deref()));
    let (a, b) = (address(&mut first), address(&mut second));
    let (first, second) = (Server(first), Server(second));
    for address in [&a, &b] {
        assert_eq!(request(address, "GET", "/api/v1/ready", "", "").0, 204);
    }
    // One key for the server, whichever instance answers.
    let (status, server) = request(&a, "GET", "/api/v1/server", "", "");
    assert_eq!(status, 200, "{server}");
    assert!(server.contains("\"key\""), "{server}");
    assert_eq!(request(&b, "GET", "/api/v1/server", "", "").1, server);

    // An account made by the operator holds on both – its handle unique, should the database be shared.
    let handle = format!("ada-{}", std::process::id());
    let account = |args: &[&str]| {
        ok(Command::new(PLEKTARO)
            .arg("account")
            .arg("--data")
            .arg(&data)
            .args(database.iter().flat_map(|url| ["--database", url.as_str()]))
            .args(args)
            .output()
            .unwrap())
    };
    account(&["add", &handle]);
    let token = account(&["token", &handle, "--title", "test"]).trim().to_owned();

    // Asked at once, the two make one repository: one says made, the other that it exists.
    let body = format!(r#"{{"owner":"{handle}","name":"notes"}}"#);
    let made = std::thread::scope(|scope| {
        let asks: Vec<_> = [&a, &b]
            .into_iter()
            .map(|address| scope.spawn(|| request(address, "POST", "/api/v1/repos", &token, &body)))
            .collect();
        let mut made: Vec<u16> = asks.into_iter().map(|ask| ask.join().unwrap().0).collect();
        made.sort();
        made
    });
    assert_eq!(made, [201, 409]);

    // Pushed to one, cloned from the other.
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &token, &["init", "-q", "--object-format=sha256"]));
    std::fs::write(work.join("notes.txt"), "shared\n").unwrap();
    ok(git(&work, &token, &["add", "notes.txt"]));
    ok(git(&work, &token, &["commit", "-q", "-m", "Notes"]));
    let pushed = git(&work, &token, &["push", "-q", &format!("http://{a}/{handle}/notes.git"), "main"]);
    assert!(pushed.status.success(), "{}", String::from_utf8_lossy(&pushed.stderr));
    let clone = root.join("clone");
    ok(git(&root, &token, &["clone", "-q", &format!("http://{b}/{handle}/notes.git"), clone.to_str().unwrap()]));
    assert_eq!(std::fs::read_to_string(clone.join("notes.txt")).unwrap(), "shared\n");

    // SIGTERM, as an orchestrator sends it: the instance stops cleanly; the other serves on.
    #[cfg(unix)]
    {
        let mut first = first;
        ok(Command::new("kill").args(["-TERM", &first.0.id().to_string()]).output().unwrap());
        let started = Instant::now();
        let status = loop {
            if let Some(status) = first.0.try_wait().unwrap() {
                break status;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "the instance did not stop");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(status.success(), "{status}");
        assert_eq!(request(&b, "GET", "/api/v1/ready", "", "").0, 204);
    }
    drop(second);
    let _ = std::fs::remove_dir_all(&root);
}
