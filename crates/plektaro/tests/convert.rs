// SPDX-License-Identifier: AGPL-3.0-or-later
//! A repository with SHA-1 that is on the server becomes one with SHA-256: the real program and the real git. With
//! `PLEKTARO_TEST_DATABASE_URL` against PostgreSQL, otherwise against SQLite in the folder.

use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

use serde_json::{Value, json};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");

fn plektaro(dir: &Path, args: &[&str]) -> Output {
    Command::new(PLEKTARO)
        .args(args)
        .current_dir(dir)
        .env_remove("PLEKTARO_KEY")
        .env_remove("PLEKTARO_SERVER")
        .env_remove("PLEKTARO_TOKEN")
        .env("GIT_TERMINAL_PROMPT", "0")
        // The git it runs: without this machine's credential helper, which would keep the tests' tokens.
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap()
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
        .args(["serve", "--port", "0"])
        .args(database().iter().flat_map(|url| ["--database", url.as_str()]))
        .arg("--data")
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

/// Runs it and expects it to fail, saying `why`.
fn refused(output: Output, why: &str) {
    let said = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success() && said.contains(why), "expected {why:?}: {said}");
}

/// The status of an answer, and its body.
fn curl(args: &[&str]) -> (String, Vec<u8>) {
    let output = Command::new("curl").args(["-s", "-w", "%{stderr}%{http_code}"]).args(args).output().unwrap();
    (String::from_utf8(output.stderr).unwrap(), output.stdout)
}

fn database() -> Option<String> {
    std::env::var("PLEKTARO_TEST_DATABASE_URL").ok()
}

#[test]
fn what_the_server_knows_follows_the_new_ids() {
    let root: PathBuf = std::env::temp_dir().join(format!("plektaro-convert-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let data = root.join("data");
    let given: Vec<String> = ["--data", data.to_str().unwrap()]
        .map(str::to_owned)
        .into_iter()
        .chain(database().into_iter().flat_map(|url| ["--database".to_owned(), url]))
        .collect();
    let given: Vec<&str> = given.iter().map(String::as_str).collect();
    // Of this test alone, as all tests share one PostgreSQL.
    let ada = format!("convert-{}", std::process::id());
    ok(plektaro(&root, &[&["account"], &given[..], &["add", &ada]].concat()));
    let token = ok(plektaro(&root, &[&["account"], &given[..], &["token", &ada]].concat())).trim().to_owned();

    // The repository, put there as servers had them before: with SHA-1.
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    let commit = |file: &str, text: &str| {
        std::fs::write(work.join(file), text).unwrap();
        ok(git(&work, &["add", "."]));
        ok(git(&work, &["commit", "-q", "-m", file]));
        ok(git(&work, &["rev-parse", "HEAD"])).trim().to_owned()
    };
    ok(git(&work, &["init", "-q", "--object-format=sha1"]));
    commit("one.txt", "one\n");
    ok(git(&work, &["tag", "-a", "v1", "-m", "The first"]));
    let head_of = |branch: &str, file: &str| {
        ok(git(&work, &["switch", "-q", "-c", branch, "main"]));
        commit(file, "new\n")
    };
    let (merged, dropped, open) = (head_of("merged", "a.txt"), head_of("dropped", "b.txt"), head_of("open", "c.txt"));
    ok(git(&work, &["switch", "-q", "main"]));
    let bare = data.join(&ada).join("notes.git");
    ok(git(&root, &["clone", "-q", "--bare", "work", bare.to_str().unwrap()]));

    let started = serve(&data);
    let send = |server: &Server, method: &str, path: &str, body: Value| {
        let auth = format!("authorization: Bearer {token}");
        let url = format!("http://{}/api/v1/repos/{ada}/notes{path}", server.1);
        let (status, answer) =
            curl(&["-X", method, "-H", "content-type: application/json", "-H", &auth, "-d", &body.to_string(), &url]);
        assert!(status.starts_with('2'), "{method} {path}: {status} {}", String::from_utf8_lossy(&answer));
        serde_json::from_slice::<Value>(&answer).unwrap_or_default()
    };
    let get = |server: &Server, path: &str| {
        let (status, answer) = curl(&[
            "-H",
            &format!("authorization: Bearer {token}"),
            &format!("http://{}/api/v1/repos/{ada}/notes{path}", server.1),
        ]);
        assert_eq!(status, "200", "{path}: {}", String::from_utf8_lossy(&answer));
        String::from_utf8(answer).unwrap()
    };
    for branch in ["merged", "dropped", "open"] {
        send(&started, "POST", "/pulls", json!({"title": branch, "base": "main", "head": branch}));
    }
    send(
        &started,
        "POST",
        "/pulls/3/comments",
        json!({"body": "Here", "path": "c.txt", "line": 1, "side": "new", "commit": open}),
    );
    send(
        &started,
        "POST",
        "/pulls/3/reviews",
        json!({"head": open, "verdict": "comment", "body": format!("At {open}")}),
    );
    let answer = send(&started, "POST", "/pulls/1/merge", json!({"head": merged}));
    let merge = answer["merge_commit"].as_str().unwrap_or_else(|| panic!("{answer}")).to_owned();
    assert_eq!(merge.len(), 40);
    send(&started, "PATCH", "/pulls/2", json!({"state": "closed"}));
    send(&started, "POST", "/releases", json!({"tag": "v1", "title": "One", "notes": ""}));
    // No branch has the commit of the second any more.
    ok(git(&bare, &["branch", "-D", "dropped"]));

    let notes = format!("{ada}/notes");
    let convert = [&["convert", notes.as_str()], &given[..]].concat();
    refused(plektaro(&root, &convert), "stop the server first");
    drop(started);
    refused(plektaro(&root, &[&["convert", &format!("{ada}/none")], &given[..]].concat()), "no repository");

    refused(plektaro(&root, &["convert", &notes, "--data", "work"]), "no server's folder");
    assert!(!work.join(".plektaro").exists());

    // One with a work only if its log may go.
    let log = ok(git(&bare, &["rev-parse", "main"]));
    ok(git(&bare, &["update-ref", "refs/plektaro/log", log.trim()]));
    refused(plektaro(&root, &convert), "--leave-log");
    let said = ok(plektaro(&root, &[&convert[..], &["--leave-log"]].concat()));
    // Five commits and a tag.
    assert!(said.contains("6 commits and tags have new ids"), "{said}");
    refused(plektaro(&root, &convert), "SHA-256 already");

    let old = data.join(".plektaro/converted").join(&ada).join("notes.git");
    assert_eq!(ok(git(&old, &["rev-parse", "main"])).trim(), merge);
    ok(git(&bare, &["fsck", "--strict"]));
    assert!(!git(&bare, &["rev-parse", "--verify", "refs/plektaro/log"]).status.success());
    assert!(bare.join("hooks/pre-receive").exists() && !bare.join("plektaro-former-ids").exists());

    // Everything finds its commits, and nothing but texts has an old id.
    let server = serve(&data);
    let new_of = |old: &str| {
        let ids = get(&server, "/former-ids");
        let line = ids.lines().find(|line| line.starts_with(old)).unwrap_or_else(|| panic!("{old} in {ids}"));
        let new = line.rsplit(' ').next().unwrap().to_owned();
        assert_eq!(new.len(), 64);
        new
    };
    assert_eq!(ok(git(&bare, &["rev-parse", "main"])).trim(), new_of(&merge));
    let first = get(&server, "/pulls/1");
    assert!(first.contains(&new_of(&merge)) && first.contains(&new_of(&merged)), "{first}");
    let second = get(&server, "/pulls/2");
    assert!(second.contains(&new_of(&dropped)), "{second}");
    assert!(get(&server, "/pulls/2/diff").contains("b.txt"));
    let third = get(&server, "/pulls/3");
    assert_eq!(third.matches(&open).count(), 1, "in the review's text alone: {third}");
    assert!(third.matches(&new_of(&open)).count() >= 3, "{third}");
    let release = get(&server, "/releases/v1");
    let commit = ok(git(&bare, &["rev-parse", "v1^{commit}"]));
    assert!(release.contains(commit.trim()), "{release}");

    // It takes pushes, from new clones.
    ok(git(&root, &["clone", "-q", &format!("http://{ada}:{token}@{}/{ada}/notes.git", server.1), "again"]));
    let again = root.join("again");
    ok(git(&again, &["commit", "-q", "--allow-empty", "-m", "More"]));
    ok(git(&again, &["push", "-q", "origin", "main"]));
    drop(server);
    std::fs::remove_dir_all(&root).unwrap();
}
