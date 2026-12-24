// SPDX-License-Identifier: AGPL-3.0-or-later
//! `plektaro import` from a GitHub made up here: its API and, as plain files, its Git repository – a SHA-1 one. With
//! `PLEKTARO_TEST_DATABASE_URL` against PostgreSQL, otherwise against SQLite in the folder.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

use serde_json::{Value, json};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");
const TOKEN: &str = "a-token-of-the-test";

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {}", text(&output));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn get(address: &str, path: &str) -> Value {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(stream, "GET /api/v1{path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{path}: {answer}");
    serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
}

/// Answers as GitHub's API below `/api` and gives the files of `repo` below `/octo/Notes.git`; without the token, 404.
fn github(listener: TcpListener, repo: PathBuf, answers: Vec<(String, String, Value)>) {
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
            let Some(first) = lines.next() else { continue };
            let head: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
            let path = first.split(' ').nth(1).unwrap().to_owned();
            let bare = path.split('?').next().unwrap();
            let bearer = head.iter().any(|l| l.eq_ignore_ascii_case(&format!("authorization: Bearer {TOKEN}")));
            // x-access-token:<TOKEN>
            let basic = head.iter().any(|l| l.to_lowercase().starts_with("authorization: basic "));
            let answer = match bare.strip_prefix("/octo/Notes.git/") {
                Some(file) if basic => std::fs::read(repo.join(file)).ok().map(|body| (String::new(), body)),
                None if bearer => answers
                    .iter()
                    .find(|(p, ..)| *p == path || (*p == bare && !path.contains("page=2")))
                    .map(|(_, next, body)| {
                        let link = match next.is_empty() {
                            true => String::new(),
                            false => format!("Link: <{base}{next}>; rel=\"next\"\r\n"),
                        };
                        (link, body.to_string().into_bytes())
                    }),
                _ => None,
            };
            let (status, (link, body)) = match answer {
                Some(answer) => ("200 OK", answer),
                None => ("404 Not Found", (String::new(), b"{}".to_vec())),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\n{link}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
}

#[test]
fn a_repository_comes_over_with_its_issues_and_pull_requests() {
    let root = std::env::temp_dir().join(format!("plektaro-import-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // The repository there: main with one pull request merged, a branch of an open one, and one from another copy.
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    git(&work, &["init", "-q", "--object-format=sha1", "--initial-branch=trunk"]);
    let commit = |file: &str| {
        std::fs::write(work.join(file), format!("{file}\n")).unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", file]);
        git(&work, &["rev-parse", "HEAD"])
    };
    commit("a.txt");
    git(&work, &["checkout", "-q", "-b", "gone"]);
    let gone = commit("b.txt");
    git(&work, &["checkout", "-q", "trunk"]);
    git(&work, &["merge", "-q", "--no-ff", "-m", "Merge #2", "gone"]);
    let merged = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "-q", "-b", "feature"]);
    let feature = commit("c.txt");
    git(&work, &["checkout", "-q", "-b", "theirs", "trunk"]);
    let theirs = commit("d.txt");
    git(&work, &["tag", "v1", "trunk"]);
    let bare = root.join("there.git");
    let bare_arg = bare.to_str().unwrap();
    git(&root, &["init", "-q", "--bare", "--object-format=sha1", bare_arg]);
    git(
        &work,
        &[
            "push",
            "-q",
            bare_arg,
            "trunk",
            "feature",
            "v1",
            "gone:refs/pull/2/head",
            "feature:refs/pull/4/head",
            "theirs:refs/pull/5/head",
        ],
    );
    git(&bare, &["update-server-info"]);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let hub = format!("http://{}", listener.local_addr().unwrap());
    let (at, user) = ("2024-05-01T10:00:00Z", |login: &str| json!({"login": login}));
    let later = |hour: u8| format!("2024-05-02T{hour:02}:00:00Z");
    let pull = |number: i64, title: &str, state: &str, head: (&str, &str, &str), merge: Option<&str>| {
        let (name, sha, repo) = head;
        json!({"number": number, "title": title, "body": null, "user": user("Hubot"), "state": state,
            "merged_at": merge.map(|_| at), "merge_commit_sha": merge.unwrap_or("f00d"),
            "head": {"ref": name, "sha": sha, "repo": {"full_name": repo}, "label": format!("x:{name}")},
            "base": {"ref": "trunk", "sha": merged, "repo": {"full_name": "octo/Notes"}, "label": "octo:trunk"},
            "created_at": at, "updated_at": at})
    };
    let repo = "/api/repos/octo/Notes";
    let issue = |number: i64, more: Value| {
        let mut issue = json!({"number": number, "title": format!("Issue {number}"), "body": "It\r\nbreaks",
            "user": user("Octocat"), "state": "open", "labels": [], "created_at": at, "updated_at": at});
        issue.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        issue
    };
    let bug = json!({"name": "bug", "color": "D73A4A", "description": "Broken"});
    let answers = vec![
        (
            repo.to_owned(),
            String::new(),
            json!({"full_name": "octo/Notes", "private": false, "default_branch": "trunk",
            "clone_url": format!("{hub}/octo/Notes.git")}),
        ),
        (format!("{repo}/labels"), String::new(), json!([bug])),
        // Two pages; the pull requests are among the issues.
        (
            format!("{repo}/issues"),
            format!("{repo}/issues?page=2"),
            json!([issue(1, json!({"labels": [bug]})), issue(2, json!({"pull_request": {}}))]),
        ),
        (
            format!("{repo}/issues?page=2"),
            String::new(),
            json!([
                issue(
                    3,
                    json!({"state": "closed", "state_reason": "not_planned", "closed_by": user("hubot"), "user": null})
                ),
                issue(7, json!({"state": "closed", "state_reason": "completed"})),
            ]),
        ),
        (
            format!("{repo}/pulls"),
            String::new(),
            json!([
                pull(2, "Add b", "closed", ("gone", &gone, "octo/Notes"), Some(&merged)),
                pull(4, "Add c", "open", ("feature", &feature, "octo/Notes"), None),
                pull(5, "Add d", "open", ("trunk", &theirs, "other/Notes"), None),
                pull(6, "Lost", "closed", ("trunk", &"0".repeat(40), "other/Notes"), None),
            ]),
        ),
        (
            format!("{repo}/issues/comments"),
            String::new(),
            json!([
                {"body": "Me too", "user": user("octocat"), "created_at": at, "issue_url": format!("{hub}{repo}/issues/1")},
                {"body": "Nice", "user": user("octocat"), "created_at": later(3), "issue_url": format!("{hub}{repo}/issues/2")},
            ]),
        ),
        (
            format!("{repo}/pulls/comments"),
            String::new(),
            json!([
                {"body": "Why?", "user": user("octocat"), "created_at": later(2), "path": "b.txt", "line": null,
                 "original_line": 1, "side": "RIGHT", "commit_id": merged, "original_commit_id": gone,
                 "pull_request_url": format!("{hub}{repo}/pulls/2")},
            ]),
        ),
        (
            format!("{repo}/pulls/2/reviews"),
            String::new(),
            json!([
                {"body": "", "user": user("octocat"), "state": "COMMENTED", "commit_id": gone, "submitted_at": at},
                {"body": "", "user": user("octocat"), "state": "APPROVED", "commit_id": gone, "submitted_at": at},
            ]),
        ),
        (format!("{repo}/pulls/4/reviews"), String::new(), json!([])),
        (format!("{repo}/pulls/5/reviews"), String::new(), json!([])),
        (format!("{repo}/pulls/6/reviews"), String::new(), json!([])),
    ];
    github(listener, bare, answers);

    // A PostgreSQL database outlives the test, so the handle is a new one.
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let ada = format!("ada-{nanos}");
    let data = root.join("data");
    let database = std::env::var("PLEKTARO_TEST_DATABASE_URL").ok();
    let database: Vec<&str> = database.iter().flat_map(|url| ["--database", url]).collect();
    let plektaro = |args: &[&str]| {
        let mut command = Command::new(PLEKTARO);
        command.args(args).args(["--data", data.to_str().unwrap()]).args(&database).env("GITHUB_TOKEN", TOKEN);
        command
    };
    assert!(plektaro(&["account", "add", &ada]).output().unwrap().status.success());

    // The server runs already: the import needs no restart, and its repository is checked as any other.
    let mut server = plektaro(&["serve", "--port", "0"]).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(server.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let address = line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned();
    let _server = Server(server);

    let (api, into, person) = (format!("{hub}/api"), format!("{ada}/notes"), format!("octocat={ada}"));
    let import = |args: &[&str]| plektaro(&[&["import", "--api", &api], args].concat()).output().unwrap();
    for (args, why) in [
        (&["octo/Notes", "--into", "nobody-here/notes"][..], "nobody-here"),
        (&["octo/Other", "--into", &into], "not found"),
        (&["octo", "--into", &into], "not <owner>/<name>"),
        (&["octo/Notes", "--into", &into, "--person", "octocat=nobody-here"], "nobody-here"),
    ] {
        let output = import(args);
        assert!(!output.status.success() && text(&output).contains(why), "{args:?}: {}", text(&output));
    }
    let output = import(&["octo/Notes", "--into", &into, "--person", &person]);
    assert!(output.status.success(), "{}", text(&output));
    let said = text(&output);
    assert!(said.contains("3 issues, 4 pull requests, 4 comments and reviews – public"), "{said}");
    assert!(!said.contains(TOKEN));
    let output = import(&["octo/Notes", "--into", &into]);
    assert!(!output.status.success() && text(&output).contains("exists"), "{}", text(&output));
    let left = std::fs::read_dir(data.join(".plektaro")).unwrap().flatten();
    assert!(!left.map(|e| e.file_name()).any(|name| name.to_string_lossy().starts_with("import-")));

    // Checked from the first push on, over SSH too, which does not go through the server.
    let there = data.join(&ada).join("notes.git");
    assert!(there.join("hooks/pre-receive").is_file());

    // Issues, with their numbers, people, states and labels.
    let repo = |rest: &str| get(&address, &format!("/repos/{into}{rest}"));
    let issues = repo("/issues?state=all");
    let numbers: Vec<i64> = issues.as_array().unwrap().iter().map(|i| i["number"].as_i64().unwrap()).collect();
    assert_eq!(numbers, [7, 3, 1]);
    assert_eq!((&issues[1]["state"], &issues[1]["closed_by"]), (&json!("dropped"), &json!("hubot@127.0.0.1")));
    assert_eq!((&issues[1]["author"], &issues[0]["state"]), (&json!("ghost@127.0.0.1"), &json!("done")));
    let one = repo("/issues/1");
    assert_eq!((&one["issue"]["author"], &one["issue"]["body"]), (&json!(ada), &json!("It\nbreaks")));
    assert_eq!((&one["issue"]["labels"], &one["comments"][0]["body"]), (&json!(["bug"]), &json!("Me too")));
    assert_eq!(one["issue"]["created"], 1714557600);

    // The merged pull request shows what it brought, though its branch is gone.
    let two = repo("/pulls/2");
    assert_eq!((&two["pull"]["state"], &two["pull"]["head_commit"]), (&json!("merged"), &json!(gone)));
    assert_eq!((&two["compare"]["total"], &two["reviews"].as_array().unwrap().len()), (&json!(1), &1));
    assert_eq!((&two["comments"][0]["line"], &two["comments"][1]["body"]), (&json!(1), &json!("Nice")));
    assert_eq!(repo("/pulls/2/diff")["files"][0]["new_path"], "b.txt");
    // Open ones can be merged; one from another copy has a branch of its own now.
    assert_eq!(repo("/pulls/4")["compare"]["mergeable"]["clean"], true);
    let five = repo("/pulls/5");
    assert_eq!((&five["pull"]["head"], &five["compare"]["head_commit"]), (&json!("github-pull-5"), &json!(theirs)));
    let six = repo("/pulls/6");
    assert_eq!((&six["pull"]["head"], &six["compare"]), (&json!("x:trunk"), &Value::Null));

    // The repository: SHA-1 as it was, its default branch, and pushes to it go through the server's hook.
    let refs = repo("/refs");
    assert_eq!((&refs["default"], &refs["tags"][0]["commit"]), (&json!("trunk"), &json!(merged)));
    let clone = root.join("clone");
    let token = String::from_utf8(plektaro(&["account", "token", &ada]).output().unwrap().stdout).unwrap();
    let url = format!("http://x:{}@{address}/{into}.git", token.trim());
    git(&root, &["clone", "-q", &url, clone.to_str().unwrap()]);
    std::fs::write(clone.join("e.txt"), "e\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "After the import"]);
    git(&clone, &["push", "-q", "origin", "HEAD"]);
    git(&there, &["fsck", "--strict"]);
    let _ = std::fs::remove_dir_all(&root);
}
