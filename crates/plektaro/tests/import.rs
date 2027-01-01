// SPDX-License-Identifier: AGPL-3.0-or-later
//! `plektaro import` from a GitHub made up here: its API and, as plain files, its Git repository – a SHA-1 one. With
//! `PLEKTARO_TEST_DATABASE_URL` against PostgreSQL, otherwise against SQLite in the folder; with `PLEKTARO_TEST_S3_URL`
//! large files are kept in S3.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");
const TOKEN: &str = "a-token-of-the-test";
/// A file in Git LFS there, and one of a release.
const MODEL: &[u8] = b"a model, larger than its pointer would be if it were one";
/// One that another repository here has, and that one there does not.
const PRIVATE: &[u8] = b"weights nobody else has";
const TOOL: &[u8] = b"\x7fELF, nearly";

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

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

/// What the server says at an address, and whether it was found.
fn fetch(address: &str, path: &str) -> (bool, Vec<u8>) {
    let output = Command::new("curl").args(["-sSL", "-w", "%{http_code}", &format!("http://{address}{path}")]).output();
    let mut body = output.unwrap().stdout;
    let code = body.split_off(body.len() - 3);
    (code == b"200", body)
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
/// The files of releases and of Git LFS are elsewhere, at another host below `/files`: they must be asked for without it.
fn github(listener: TcpListener, repo: PathBuf, answers: Vec<(String, String, Value)>) {
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut lines = reader.by_ref().lines().map_while(Result::ok);
            let Some(first) = lines.next() else { continue };
            let head: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
            let sent =
                head.iter().find_map(|l| l.to_lowercase().strip_prefix("content-length: ")?.parse::<usize>().ok());
            let mut asked = vec![0; sent.unwrap_or(0)];
            reader.read_exact(&mut asked).unwrap();
            let path = first.split(' ').nth(1).unwrap().to_owned();
            let bare = path.split('?').next().unwrap();
            let bearer = head.iter().any(|l| l.eq_ignore_ascii_case(&format!("authorization: Bearer {TOKEN}")));
            // x-access-token:<TOKEN>
            let basic = head.iter().any(|l| l.to_lowercase().starts_with("authorization: basic "));
            let elsewhere = base.replace("127.0.0.1", "localhost");
            let answer = match bare.strip_prefix("/octo/Notes.git/") {
                // One file is there, all others are not.
                Some("info/lfs/objects/batch") if basic => {
                    let asked: Value = serde_json::from_slice(&asked).unwrap();
                    let objects = asked["objects"].as_array().unwrap().iter().map(|object| {
                        match object["oid"] == sha256(MODEL) {
                            true => json!({"oid": object["oid"], "size": object["size"], "actions":
                                {"download": {"href": format!("{elsewhere}/files/model"), "header": {"X-Key": "k"}}}}),
                            false => json!({"oid": object["oid"], "error": {"code": 404, "message": "gone"}}),
                        }
                    });
                    let objects: Vec<Value> = objects.collect();
                    Some((String::new(), json!({"objects": objects}).to_string().into_bytes()))
                }
                None if bare.starts_with("/files/") => {
                    let secret = head.iter().any(|l| l.to_lowercase().starts_with("authorization:"));
                    let key = head.iter().any(|l| l.eq_ignore_ascii_case("x-key: k"));
                    match bare {
                        "/files/model" if key && !secret => Some((String::new(), MODEL.to_vec())),
                        "/files/tool" if !secret => Some((String::new(), TOOL.to_vec())),
                        _ => None,
                    }
                }
                None if bearer && bare.contains("/releases/assets/") => {
                    Some((format!("Location: {elsewhere}/files/tool\r\n"), Vec::new()))
                }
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
                Some(answer) if answer.0.starts_with("Location") => ("302 Found", answer),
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
    let pointer =
        |oid: &str, size: usize| format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n");
    std::fs::write(work.join("model.bin"), pointer(&sha256(MODEL), MODEL.len())).unwrap();
    std::fs::write(work.join("lost.bin"), pointer(&"0".repeat(64), 7)).unwrap();
    commit("a.txt");
    // Only in the history: it comes over all the same.
    std::fs::remove_file(work.join("model.bin")).unwrap();
    git(&work, &["checkout", "-q", "-b", "gone"]);
    let gone = commit("b.txt");
    git(&work, &["checkout", "-q", "trunk"]);
    git(&work, &["merge", "-q", "--no-ff", "-m", "Merge #2", "gone"]);
    let merged = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "-q", "-b", "feature"]);
    let feature = commit("c.txt");
    git(&work, &["checkout", "-q", "-b", "theirs", "trunk"]);
    // Anyone may write a pull request, with pointers to files they do not have.
    std::fs::write(work.join("larger.bin"), pointer(&sha256(MODEL), MODEL.len() + 1)).unwrap();
    std::fs::write(work.join("another.bin"), pointer(&sha256(PRIVATE), PRIVATE.len())).unwrap();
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
            "trunk:github-pull-5",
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
    let asset = |name: &str, digest: Option<&str>| {
        json!({"name": name, "url": format!("{hub}{repo}/releases/assets/1"), "size": TOOL.len(), "state": "uploaded",
            "browser_download_url": "http://127.0.0.1:1/only-without-a-token",
            "digest": digest})
    };
    let release = |tag: &str, more: Value| {
        let mut release = json!({"tag_name": tag, "name": "", "body": "New.\r\n", "draft": false, "prerelease": false,
            "author": user("Octocat"), "created_at": at, "published_at": later(5), "assets": []});
        release.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        release
    };
    let digest = format!("sha256:{}", sha256(TOOL));
    let answers = vec![
        (
            format!("{repo}/releases"),
            String::new(),
            json!([
                release("untagged-1", json!({"draft": true, "published_at": null})),
                release(
                    "v1",
                    json!({"name": "The first", "prerelease": true,
                    "assets": [asset("tool", Some(&digest)), asset("tool-old", None), asset("a b", None)]})
                ),
            ]),
        ),
        (
            repo.to_owned(),
            String::new(),
            json!({"full_name": "octo/Notes", "private": false, "default_branch": "trunk",
            "clone_url": format!("{hub}/octo/Notes.git")}),
        ),
        (format!("{repo}/labels"), String::new(), json!([bug])),
        // One whose list has no end.
        (
            "/api/repos/octo/Endless".into(),
            String::new(),
            json!({"full_name": "octo/Endless", "private": false, "default_branch": "trunk",
            "clone_url": format!("{hub}/octo/Endless.git")}),
        ),
        ("/api/repos/octo/Endless/labels".into(), "/api/repos/octo/Endless/labels".into(), json!([bug])),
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
    let s3 = std::env::var("PLEKTARO_TEST_S3_URL").ok();
    let blobs: Vec<&str> = s3.iter().flat_map(|url| ["--blobs", url]).collect();
    let plektaro = |args: &[&str]| {
        let mut command = Command::new(PLEKTARO);
        command.args(args).args(["--data", data.to_str().unwrap()]).args(&database).env("GITHUB_TOKEN", TOKEN);
        command.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null");
        command
    };
    assert!(plektaro(&["account", "add", &ada]).output().unwrap().status.success());

    // The server runs already: the import needs no restart, and its repository is checked as any other.
    let mut server = plektaro(&["serve", "--port", "0"]).args(&blobs).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(server.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let address = line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned();
    let _server = Server(server);

    // Another's private file is here before.
    let sam = format!("sam-{nanos}");
    assert!(plektaro(&["account", "add", &sam]).output().unwrap().status.success());
    let sams = String::from_utf8(plektaro(&["account", "token", &sam]).output().unwrap().stdout).unwrap();
    let send = |method: &str, path: &str, body: &[u8]| {
        let bearer = format!("Authorization: Bearer {}", sams.trim());
        let mut curl = Command::new("curl");
        curl.args(["-sSf", "-X", method, "-H", &bearer, "-H", "Content-Type: application/json", "--data-binary", "@-"]);
        let mut curl = curl.arg(format!("http://{address}{path}")).stdin(Stdio::piped()).spawn().unwrap();
        curl.stdin.take().unwrap().write_all(body).unwrap();
        assert!(curl.wait().unwrap().success(), "{method} {path}");
    };
    send("POST", "/api/v1/repos", json!({"owner": sam, "name": "model", "private": true}).to_string().as_bytes());
    send("PUT", &format!("/{sam}/model.git/info/lfs/objects/{}", sha256(PRIVATE)), PRIVATE);
    // And what an import left that was killed.
    std::fs::create_dir_all(data.join(".plektaro/import-1-2-sha256/objects")).unwrap();
    std::fs::write(data.join(".plektaro/import-1-2-sha256.lock"), "").unwrap();

    let (api, into, person) = (format!("{hub}/api"), format!("{ada}/notes"), format!("octocat={ada}"));
    let import = |args: &[&str]| plektaro(&[&["import", "--api", &api], args].concat()).args(&blobs).output().unwrap();
    for (args, why) in [
        (&["octo/Notes", "--into", "nobody-here/notes"][..], "nobody-here"),
        (&["octo/Other", "--into", &into], "not found"),
        (&["octo", "--into", &into], "not <owner>/<name>"),
        (&["octo/Endless", "--into", &into], "pages do not end"),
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
    for line in [
        "1 releases, 1 files in Git LFS",
        "commits and tags have new ids",
        "left out: the draft of the release untagged-1",
        "left out: the file \"a b\" of the release v1",
        &format!("left out: the file {} in Git LFS", "0".repeat(64)),
        &format!("left out: the file {} in Git LFS", sha256(MODEL)),
        &format!("left out: the file {} in Git LFS", sha256(PRIVATE)),
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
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

    // Every commit has a new id, and is found by the old one; the table tells.
    let table = String::from_utf8(fetch(&address, &format!("/api/v1/repos/{into}/former-ids")).1).unwrap();
    let now = |old: &str| {
        let id = table.lines().find_map(|line| line.strip_prefix(old)).unwrap().trim();
        assert_eq!(id.len(), 64);
        id.to_owned()
    };
    let shown = repo(&format!("/commits/{merged}"));
    assert_eq!((&shown["commit"]["id"], &shown["former"]), (&json!(now(&merged)), &json!(merged)));
    assert_eq!(repo(&format!("/commits?ref={gone}"))[0]["id"], json!(now(&gone)));
    // By the beginning of either id as well, and an archive by the old one: what locked to it still finds its files.
    for short in [&merged[..8], &now(&merged)[..8]] {
        assert_eq!(repo(&format!("/commits/{short}"))["commit"]["id"], json!(now(&merged)), "{short}");
    }
    for id in [&merged[..], &merged[..8]] {
        assert!(fetch(&address, &format!("/{into}/archive/{id}.tar.gz")).0, "{id}");
    }

    // The merged pull request shows what it brought, though its branch is gone.
    let two = repo("/pulls/2");
    assert_eq!((&two["pull"]["state"], &two["pull"]["head_commit"]), (&json!("merged"), &json!(now(&gone))));
    assert_eq!(two["reviews"][0]["commit"], json!(now(&gone)));
    assert_eq!((&two["compare"]["total"], &two["reviews"].as_array().unwrap().len()), (&json!(1), &1));
    assert_eq!((&two["comments"][0]["line"], &two["comments"][1]["body"]), (&json!(1), &json!("Nice")));
    assert_eq!(repo("/pulls/2/diff")["files"][0]["new_path"], "b.txt");
    // Open ones can be merged; one from another copy has a branch of its own now.
    assert_eq!(repo("/pulls/4")["compare"]["mergeable"]["clean"], true);
    let five = repo("/pulls/5");
    assert_eq!(
        (&five["pull"]["head"], &five["compare"]["head_commit"]),
        (&json!("github-pull-5-2"), &json!(now(&theirs)))
    );
    // The branch that had the name already is where it was.
    assert_eq!(repo("/commits?ref=github-pull-5")[0]["id"], json!(now(&merged)));
    let six = repo("/pulls/6");
    assert_eq!((&six["pull"]["head"], &six["compare"]), (&json!("x:trunk"), &Value::Null));

    // The release with its files, and the file in Git LFS.
    let releases = repo("/releases");
    assert_eq!(releases.as_array().unwrap().len(), 1);
    let first = &releases[0];
    assert_eq!((&first["title"], &first["commit"]), (&json!("The first"), &json!(now(&merged))));
    assert_eq!((&first["prerelease"], &first["author"], &first["notes"]), (&json!(true), &json!(ada), &json!("New.")));
    assert_eq!((&first["files"].as_array().unwrap().len(), &first["files"][1]["name"]), (&2, &json!("tool-old")));
    for file in ["tool", "tool-old"] {
        assert_eq!(fetch(&address, &format!("/{into}/releases/download/v1/{file}")), (true, TOOL.to_vec()));
    }

    // The repository: SHA-256 now, its default branch, and pushes to it go through the server's hook.
    let refs = repo("/refs");
    assert_eq!((&refs["default"], &refs["tags"][0]["commit"]), (&json!("trunk"), &json!(now(&merged))));
    let clone = root.join("clone");
    let token = String::from_utf8(plektaro(&["account", "token", &ada]).output().unwrap().stdout).unwrap();
    let url = format!("http://x:{}@{address}/{into}.git", token.trim());
    git(&root, &["clone", "-q", &url, clone.to_str().unwrap()]);
    std::fs::write(clone.join("e.txt"), "e\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "After the import"]);
    git(&clone, &["push", "-q", "origin", "HEAD"]);
    git(&there, &["fsck", "--strict"]);
    assert_eq!(git(&there, &["rev-parse", "--show-object-format"]), "sha256");
    let asked = json!({"operation": "download", "objects": [{"oid": sha256(MODEL), "size": MODEL.len()},
        {"oid": sha256(PRIVATE), "size": PRIVATE.len()}]});
    let asked = asked.to_string();
    let batch = format!("http://{address}/{into}.git/info/lfs/objects/batch");
    let json = "Content-Type: application/vnd.git-lfs+json";
    let output = Command::new("curl").args(["-sS", "-H", json, "-d", &asked, &batch]).output().unwrap();
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    let link = answer["objects"][0]["actions"]["download"]["href"].as_str().unwrap_or_else(|| panic!("{answer}"));
    assert_eq!(Command::new("curl").args(["-sS", link]).output().unwrap().stdout, MODEL);
    assert_eq!(answer["objects"][1]["error"]["code"], 404, "{answer}");

    // It can have rules now: they confirm what was imported, and a clone checks it.
    let rules = root.join("rules.json");
    let of = json!({"rules": {"group": "all"}, "members": {"group": "all"}, "groups": {"all": [ada]},
        "protect": [{"refs": "refs/heads/trunk", "push": {"group": "all"}}]});
    std::fs::write(&rules, of.to_string()).unwrap();
    let key = root.join("key");
    let (rules, key) = (rules.to_str().unwrap(), key.to_str().unwrap());
    let in_clone = |args: &[&str]| {
        let output = Command::new(PLEKTARO)
            .args(args)
            .current_dir(&clone)
            // The git it runs: without this machine's credential helper, which would keep the tests' tokens.
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {}", text(&output));
        text(&output)
    };
    in_clone(&["key", "new", "--key", key]);
    let founded = in_clone(&["init", "--key", key, "--name", "notes", "--handle", &ada, "--rules", rules]);
    assert!(founded.contains("1 refs were here before the rules"), "{founded}");
    in_clone(&["adopt", "--key", key, "--yes"]);
    git(&clone, &["push", "-q", "origin", "refs/plektaro/log:refs/plektaro/log"]);
    in_clone(&["verify", "ref", "refs/heads/trunk"]);

    // On request it keeps the ids it has.
    let kept = format!("{ada}/kept");
    let output = import(&["octo/Notes", "--into", &kept, "--keep-ids"]);
    assert!(output.status.success() && !text(&output).contains("new ids"), "{}", text(&output));
    assert_eq!(get(&address, &format!("/repos/{kept}/commits/{merged}"))["commit"]["id"], json!(merged));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_log_of_a_work_comes_over_unless_it_is_dated_ahead() {
    let root = std::env::temp_dir().join(format!("plektaro-import-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "--object-format=sha256", "--initial-branch=trunk"]);
    git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]);
    let run = |args: &[&str]| {
        let output = Command::new(PLEKTARO).args(args).current_dir(&work).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", text(&output));
    };
    let rules = r#"{"rules": {"group": "all"}, "members": {"group": "all"}, "groups": {"all": ["ada"]}}"#;
    std::fs::write(root.join("rules.json"), rules).unwrap();
    run(&["key", "new", "--key", "../key"]);
    run(&["init", "--key", "../key", "--name", "notes", "--handle", "ada", "--rules", "../rules.json"]);
    let bare = root.join("there.git");
    git(&root, &["clone", "-q", "--mirror", work.to_str().unwrap(), bare.to_str().unwrap()]);
    git(&bare, &["update-server-info"]);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let hub = format!("http://{}", listener.local_addr().unwrap());
    let repo = "/api/repos/octo/Notes";
    let mut answers = vec![(
        repo.to_owned(),
        String::new(),
        json!({"full_name": "octo/Notes", "private": false, "default_branch": "trunk",
            "clone_url": format!("{hub}/octo/Notes.git")}),
    )];
    for list in ["releases", "labels", "issues", "pulls", "issues/comments", "pulls/comments"] {
        answers.push((format!("{repo}/{list}"), String::new(), json!([])));
    }
    github(listener, bare.clone(), answers);
    let data = root.join("data");
    let plektaro = |args: &[&str]| {
        let mut command = Command::new(PLEKTARO);
        command.args(args).args(["--data", data.to_str().unwrap()]).env("GITHUB_TOKEN", TOKEN).output().unwrap()
    };
    assert!(plektaro(&["account", "add", "ada"]).status.success());
    let api = format!("{hub}/api");
    let import = |into: &str| plektaro(&["import", "--api", &api, "octo/Notes", "--into", into]);
    let output = import("ada/notes");
    assert!(output.status.success() && text(&output).contains("the log of a work comes"), "{}", text(&output));

    // The next event there is dated 400 days ahead.
    let genesis = git(&work, &["ls-tree", "-r", "--name-only", "refs/plektaro/log"]);
    let records = [git(&work, &["cat-file", "-p", &format!("refs/plektaro/log:{genesis}")])];
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let seed = std::fs::read_to_string(root.join("key")).unwrap();
    let request = json!({"seed": seed.trim(), "records": records, "now": now + 400 * 86_400_000,
        "payload": {"kind": "person", "handle": "sam"}});
    let signed: Value = serde_json::from_str(&plektaro_wasm::sign(request.to_string().as_bytes()).unwrap()).unwrap();
    let id = signed["id"].as_str().unwrap().strip_prefix("sha256:").unwrap();
    git(&work, &["checkout", "-q", "--detach", "refs/plektaro/log"]);
    let folder = work.join("events").join(&id[..2]);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(format!("{id}.json")), signed["record"].as_str().unwrap()).unwrap();
    git(&work, &["add", "events"]);
    git(&work, &["commit", "-q", "-m", "Ahead"]);
    git(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/plektaro/log"]);
    git(&bare, &["update-server-info"]);
    let output = import("ada/again");
    assert!(!output.status.success() && text(&output).contains("400 days ahead"), "{}", text(&output));
    assert!(!data.join("ada/again.git").exists());
    std::fs::remove_dir_all(&root).unwrap();
}
