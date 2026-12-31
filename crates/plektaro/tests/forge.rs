// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issues and pull requests from the terminal, by two people without a browser: the real program, the real git.

use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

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

/// Runs it and expects it to fail, saying `why`.
fn refused(output: Output, why: &str) {
    let said = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success() && said.contains(why), "expected {why:?}: {said}");
}

#[test]
fn a_change_goes_from_issue_to_merge_in_the_terminal() {
    let root: PathBuf = std::env::temp_dir().join(format!("plektaro-forge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let data = root.join("data");
    let data_arg = data.to_str().unwrap();
    let [ada_token, lin_token, eve_token] = ["ada", "lin", "eve"].map(|handle| {
        ok(plektaro(&root, &["account", "--data", data_arg, "add", handle]));
        ok(plektaro(&root, &["account", "--data", data_arg, "token", handle])).trim().to_owned()
    });
    let server = serve(&data);
    let address = server.1.as_str();

    // Ada's clone has her token in its address, Lin's from a credential helper of git.
    let ada = root.join("ada");
    std::fs::create_dir(&ada).unwrap();
    ok(git(&ada, &["init", "-q", "--object-format=sha256"]));
    ok(git(&ada, &["remote", "add", "origin", &format!("http://ada:{ada_token}@{address}/ada/notes.git")]));
    let made = Command::new("curl")
        .args(["-sf", "-X", "POST", "-H", "content-type: application/json", "-H"])
        .arg(format!("authorization: Bearer {ada_token}"))
        .args(["-d", r#"{"owner":"ada","name":"notes"}"#, &format!("http://{address}/api/v1/repos")])
        .output()
        .unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    ok(git(&ada, &["commit", "-q", "--allow-empty", "-m", "First"]));
    ok(git(&ada, &["push", "-q", "origin", "main"]));

    // The work: main takes only merges that someone else reviewed.
    let key = |who: &str| root.join(format!("{who}.key")).to_str().unwrap().to_owned();
    let (ada_key, lin_key) = (key("ada"), key("lin"));
    let public = |said: String| said.lines().find_map(|l| l.strip_prefix("public ")).unwrap().to_owned();
    ok(plektaro(&root, &["key", "new", "--key", &ada_key]));
    let lin_public = public(ok(plektaro(&root, &["key", "new", "--key", &lin_key])));
    let rules = root.join("rules.json");
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"], "reviewers": ["ada", "lin"]},
            "protect": [{"refs": "refs/heads/main", "reviews": {"group": "reviewers"}}]}"#,
    )
    .unwrap();
    let init = ["init", "--key", &ada_key, "--name", "notes", "--handle", "ada", "--rules", rules.to_str().unwrap()];
    ok(plektaro(&ada, &init));
    let server_public = public(ok(plektaro(&root, &["server-key", "--data", data_arg])));
    let sign = |event: serde_json::Value| ok(plektaro(&ada, &["sign", "--key", &ada_key, &event.to_string()]));
    sign(serde_json::json!({"kind": "key_added", "handle": "work", "device": "server", "public": server_public}));
    sign(serde_json::json!({"kind": "person", "handle": "lin"}));
    // main was there before: Ada confirms where it stands.
    ok(plektaro(&ada, &["adopt", "--key", &ada_key, "--local", "--yes"]));
    ok(git(&ada, &["push", "-q", "origin", "refs/plektaro/log:refs/plektaro/log"]));

    let lin = root.join("lin");
    let kept = root.join("credentials");
    std::fs::write(&kept, format!("http://lin:{lin_token}@{address}\n")).unwrap();
    ok(git(&root, &["clone", "-q", &format!("http://{address}/ada/notes.git"), lin.to_str().unwrap()]));
    ok(git(&lin, &["config", "credential.helper", &format!("store --file={}", kept.display())]));

    // Lin opens an issue and talks about it; what she writes does not steer Ada's terminal.
    let made = ok(plektaro(&lin, &["issue", "create", "--title", "It is\u{1b}[2J wrong", "--body", "Look"]));
    assert!(made.starts_with("#1\topen\tIt is[2J wrong\n"), "{made}");
    refused(plektaro(&lin, &["issue", "create", "--title", "x", "--label", "bug"]), "this needs write");
    ok(plektaro(&ada, &["issue", "comment", "1", "--body", "I see"]));
    ok(plektaro(&ada, &["issue", "edit", "1", "--title", "It is wrong"]));
    let seen = ok(plektaro(&lin, &["issue", "view", "1"]));
    assert!(seen.contains("lin opened it") && seen.contains("ada commented") && seen.contains("  I see"), "{seen}");
    ok(plektaro(&lin, &["issue", "close", "1", "--dropped"]));
    assert_eq!(ok(plektaro(&ada, &["issue", "list"])), "");
    assert_eq!(ok(plektaro(&ada, &["issue", "list", "--state", "closed"])), "#1\tdropped\tIt is wrong\n");
    ok(plektaro(&lin, &["issue", "reopen", "1"]));

    // Ada brings a fix. It has to be pushed, and without a key nothing is opened.
    ok(git(&ada, &["checkout", "-q", "-b", "fix"]));
    std::fs::write(ada.join("fixed"), "yes").unwrap();
    ok(git(&ada, &["add", "fixed"]));
    ok(git(&ada, &["commit", "-q", "-m", "Fix it"]));
    let create = ["pr", "create", "--title", "Fix it", "--body", "fixes #1", "--key", &ada_key];
    refused(plektaro(&ada, &create), "push fix first");
    ok(git(&ada, &["push", "-q", "origin", "fix"]));
    refused(plektaro(&ada, &["pr", "create", "--title", "Fix it", "--key", &key("none")]), "--no-sign");
    refused(plektaro(&ada, &["pr", "create", "--title", "Fix it", "--key", &lin_key]), "not one of the work's");
    // Neither left a pull request behind. One opened without a signature is signed later.
    assert_eq!(ok(plektaro(&ada, &["pr", "list", "--state", "all"])), "");
    ok(plektaro(&ada, &["pr", "create", "--title", "Fix it", "--no-sign"]));
    ok(plektaro(&ada, &["pr", "propose", "2", "--key", &ada_key]));
    assert!(ok(plektaro(&ada, &["pr", "close", "2"])).contains("closed"));
    let made = ok(plektaro(&ada, &create));
    assert!(made.starts_with("#3\topen\tFix it\tfix → main\n") && made.contains("signed its proposal"), "{made}");
    refused(plektaro(&ada, &["pr", "merge", "3"]), "0 of 1 reviews");

    // Lin's key is not in the work yet; Ada adds it. She answers only for the commit she has.
    let approve = ["pr", "review", "3", "--approve", "--body", "Good", "--key", &lin_key];
    refused(plektaro(&lin, &approve), "plk pr checkout 3");
    ok(plektaro(&lin, &["pr", "checkout", "3"]));
    assert!(lin.join("fixed").exists());
    refused(plektaro(&lin, &approve), "not one of the work's");
    ok(plektaro(&ada, &["log", "pull"]));
    sign(serde_json::json!({"kind": "key_added", "handle": "lin", "device": "laptop", "public": lin_public}));
    // Ada's log is ahead now: nothing is signed on top of what the server lacks.
    refused(plektaro(&ada, &["pr", "review", "3", "--changes", "--body", "x", "--key", &ada_key]), "the server lacks");
    ok(git(&ada, &["push", "-q", "origin", "refs/plektaro/log:refs/plektaro/log"]));
    let diff = ok(plektaro(&lin, &["pr", "diff", "3"]));
    assert!(diff.contains("+++ b/fixed") && diff.contains("+yes"), "{diff}");

    // The key says who signs: Lin's token with Ada's key does not.
    let with_ada = ["pr", "review", "3", "--approve", "--key", &ada_key];
    refused(plektaro(&lin, &with_ada), "this device's key is ada's in the work, but you are lin");
    assert!(ok(plektaro(&lin, &approve)).contains(", signed"));

    // The head moves on: her approval is for the old one, and she has to look again.
    std::fs::write(ada.join("fixed"), "really").unwrap();
    ok(git(&ada, &["commit", "-q", "-a", "-m", "Really"]));
    ok(git(&ada, &["push", "-q", "origin", "fix"]));
    refused(plektaro(&ada, &["pr", "merge", "3"]), "0 of 1 reviews");
    refused(plektaro(&lin, &approve), "look at that first");
    ok(plektaro(&lin, &["pr", "checkout", "3"]));
    ok(plektaro(&lin, &approve));
    ok(plektaro(&lin, &["pr", "comment", "3", "--body", "Go"]));
    let seen = ok(plektaro(&ada, &["pr", "view", "3"]));
    assert!(seen.contains("proposal signed") && seen.contains("(an earlier commit), signed by lin"), "{seen}");
    assert!(!seen.contains("may not be merged"), "{seen}");
    // She merges the commit she has, too – not an earlier one, nor from another branch, unless she names it.
    let head = ok(git(&ada, &["rev-parse", "fix"])).trim().to_owned();
    refused(plektaro(&ada, &["pr", "merge", "3", "--commit", "fix~1"]), "look at that first");
    ok(git(&ada, &["checkout", "-q", "main"]));
    refused(plektaro(&ada, &["pr", "merge", "3"]), "plk pr checkout 3");
    let merged = ok(plektaro(&ada, &["pr", "merge", "3", "--squash", "--commit", &head]));
    assert!(merged.starts_with("#3\tmerged"), "{merged}");
    assert_eq!(ok(plektaro(&ada, &["issue", "list", "--state", "closed"])), "#1\tdone\tIt is wrong\n");

    // Lin's clone tells that main holds.
    ok(plektaro(&lin, &["log", "pull"]));
    ok(git(&lin, &["fetch", "-q", "origin", "main:main"]));
    assert!(ok(plektaro(&lin, &["verify", "ref", "refs/heads/main"])).contains("\nvalid\n"));

    // A token from the environment goes only to a server that is named there, too.
    let other = root.join("other");
    ok(git(&root, &["clone", "-q", &format!("http://{address}/ada/notes.git"), other.to_str().unwrap()]));
    let comment = |server: Option<&str>| {
        let mut command = Command::new(PLEKTARO);
        command.args(["issue", "comment", "1", "--body", "Hi"]).current_dir(&other);
        command.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null").env_remove("PLEKTARO_SERVER");
        command.env("PLEKTARO_TOKEN", &eve_token).envs(server.map(|s| ("PLEKTARO_SERVER", s))).output().unwrap()
    };
    refused(comment(None), "no token for 127.0.0.1");
    ok(comment(Some(&format!("http://{address}"))));
    refused(comment(Some("http://code.example.org")), "plain HTTP only");
}

#[test]
fn a_deployment_is_approved_in_the_terminal_by_someone_who_may_only_read() {
    let root: PathBuf = std::env::temp_dir().join(format!("plektaro-approve-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let data = root.join("data");
    let data_arg = data.to_str().unwrap();
    let [ada_token, lin_token, eve_token] = ["ada", "lin", "eve"].map(|handle| {
        ok(plektaro(&root, &["account", "--data", data_arg, "add", handle]));
        ok(plektaro(&root, &["account", "--data", data_arg, "token", handle])).trim().to_owned()
    });
    let server = serve(&data);
    let address = server.1.as_str();
    let api = |method: &str, path: &str, body: &str| {
        let sent = Command::new("curl")
            .args(["-sf", "-X", method, "-H", "content-type: application/json", "-H"])
            .arg(format!("authorization: Bearer {ada_token}"))
            .args(["-d", body, &format!("http://{address}/api/v1/repos{path}")])
            .output()
            .unwrap();
        assert!(sent.status.success(), "{method} {path}: {}", String::from_utf8_lossy(&sent.stdout));
    };
    // Lin and Eve may read the private repository, and no more.
    api("POST", "", r#"{"owner":"ada","name":"notes","private":true}"#);
    for reader in ["lin", "eve"] {
        api("PUT", &format!("/ada/notes/collaborators/{reader}"), r#"{"permission":"read"}"#);
    }

    // Production takes what is on main once ops, that is Lin, approve.
    let key = |who: &str| root.join(format!("{who}.key")).to_str().unwrap().to_owned();
    let (ada_key, lin_key, eve_key) = (key("ada"), key("lin"), key("eve"));
    let public = |said: String| said.lines().find_map(|l| l.strip_prefix("public ")).unwrap().to_owned();
    ok(plektaro(&root, &["key", "new", "--key", &ada_key]));
    let lin_public = public(ok(plektaro(&root, &["key", "new", "--key", &lin_key])));
    let eve_public = public(ok(plektaro(&root, &["key", "new", "--key", &eve_key])));
    let server_public = public(ok(plektaro(&root, &["server-key", "--data", data_arg])));
    let rules = root.join("rules.json");
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"], "ops": ["lin"]},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "maintainers"}}],
            "environment": [{"name": "production", "commits": "refs/heads/main",
                             "approvals": {"group": "ops", "threshold": 1}}]}"#,
    )
    .unwrap();
    let ada = root.join("ada");
    std::fs::create_dir(&ada).unwrap();
    ok(git(&ada, &["init", "-q", "--object-format=sha256"]));
    ok(git(&ada, &["remote", "add", "origin", &format!("http://ada:{ada_token}@{address}/ada/notes.git")]));
    ok(git(&ada, &["commit", "-q", "--allow-empty", "-m", "First"]));
    let init = ["init", "--key", &ada_key, "--name", "notes", "--handle", "ada", "--rules", rules.to_str().unwrap()];
    ok(plektaro(&ada, &init));
    let sign = |event: serde_json::Value| ok(plektaro(&ada, &["sign", "--key", &ada_key, &event.to_string()]));
    for person in ["lin", "eve"] {
        sign(serde_json::json!({"kind": "person", "handle": person}));
    }
    for (handle, public) in [("work", &server_public), ("lin", &lin_public), ("eve", &eve_public)] {
        sign(serde_json::json!({"kind": "key_added", "handle": handle, "device": "one", "public": public}));
    }
    ok(git(&ada, &["push", "-q", "origin", "main", "refs/plektaro/log:refs/plektaro/log"]));
    let ask = ["deploy", "request", "--key", &ada_key, "--environment", "production"];
    let request = ok(plektaro(&ada, &ask)).trim().to_owned();
    let main = ok(git(&ada, &["rev-parse", "main"])).trim().to_owned();

    let clone = |who: &str, token: &str| {
        let to = root.join(who);
        let url = format!("http://{who}:{token}@{address}/ada/notes.git");
        ok(git(&root, &["clone", "-q", &url, to.to_str().unwrap()]));
        to
    };
    let (lin, eve) = (clone("lin", &lin_token), clone("eve", &eve_token));
    refused(git(&lin, &["push", "-q", "origin", "main:refs/heads/hers"]), "403");
    let list = |state: &str| format!("{request}\t{state}\tproduction\t{}\tada\n", &main[..10]);
    assert_eq!(ok(plektaro(&lin, &["deploy", "list"])), list("waiting"));
    let seen = ok(plektaro(&lin, &["deploy", "view", &request]));
    assert!(seen.contains(&format!("git:{main} to production\nada asked")), "{seen}");

    // Only a whole id of this work's log will do, only the approvers' word, and each with a key of their own.
    let approve = |dir: &Path, request: &str, key: &str| plektaro(dir, &["deploy", "approve", request, "--key", key]);
    refused(approve(&lin, &request[..20], &lin_key), "not the id of a request");
    refused(approve(&lin, &format!("sha256:{}", "0".repeat(64)), &lin_key), "no such deployment");
    refused(approve(&eve, &request, &eve_key), "not in ops");
    refused(approve(&eve, &request, &lin_key), "this device's key is lin's in the work, but you are eve");
    refused(plektaro(&lin, &["deploy", "withdraw", &request, "--key", &lin_key]), "no approval of lin's");
    assert_eq!(ok(plektaro(&lin, &["deploy", "list"])), list("waiting"));

    let done = ok(approve(&lin, &request, &lin_key));
    assert!(done.contains(&main) && done.contains("you approved it") && !done.contains("still waiting"), "{done}");
    assert_eq!(ok(plektaro(&lin, &["deploy", "list"])), list("approved"));
    let may = || plektaro(&ada, &["deploy", "wait", "--request", &request, "--timeout", "0"]).status.code();
    assert_eq!(may(), Some(0));

    // Taken back, all of it: nothing she said before counts any more.
    ok(approve(&lin, &request, &lin_key));
    ok(plektaro(&lin, &["deploy", "withdraw", &request, "--key", &lin_key]));
    assert_eq!(ok(plektaro(&lin, &["deploy", "list"])), list("waiting"));
    assert_eq!(may(), Some(1));
    let seen = ok(plektaro(&lin, &["deploy", "view", &request]));
    assert_eq!(seen.matches(", withdrawn").count(), 2, "{seen}");
}
