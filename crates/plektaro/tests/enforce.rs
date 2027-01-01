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
    Command::new(PLEKTARO)
        .args(args)
        .current_dir(dir)
        .env_remove("PLEKTARO_KEY")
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

fn serve(data: &Path, open: bool) -> Server {
    let mut child = Command::new(PLEKTARO)
        .args(["serve", "--port", "0", "--data"])
        .arg(data)
        .args(open.then_some("--open"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let address = line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned();
    Server(child, address)
}

fn post(address: &str, path: &str, token: Option<&str>, body: &str) -> String {
    request(address, "POST", path, token, body)
}

fn request(address: &str, method: &str, path: &str, token: Option<&str>, body: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
    let server = serve(&root.join("data"), true);
    assert!(post(&server.1, "/api/v1/repos", None, r#"{"owner":"ada","name":"notes"}"#).starts_with("HTTP/1.1 201"));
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
    refused(&push(&[]), "protected, and you may not move it");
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

#[test]
fn a_server_signs_the_moves_it_lets_through() {
    let root = scratch("signs");
    let data = root.join("data");
    let data_arg = data.to_str().unwrap();
    ok(plektaro(&root, &["account", "--data", data_arg, "add", "ada"]));
    let token = ok(plektaro(&root, &["account", "--data", data_arg, "token", "ada"])).trim().to_owned();
    let server = serve(&data, false);
    let made = post(&server.1, "/api/v1/repos", Some(&token), r#"{"owner":"ada","name":"notes"}"#);
    assert!(made.starts_with("HTTP/1.1 201"), "{made}");
    let url = format!("http://ada:{token}@{}/ada/notes.git", server.1);
    let public = ok(plektaro(&root, &["server-key", "--data", data_arg]));
    let public = public.lines().find_map(|l| l.strip_prefix("public ")).unwrap().to_owned();

    // Ada's work: main is hers to move; release is no one's. The server's key becomes a key of the work.
    let key = root.join("ada.key");
    let key = key.to_str().unwrap();
    ok(plektaro(&root, &["key", "new", "--key", key]));
    let rules = root.join("rules.json");
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"], "release": []},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "maintainers"}},
                        {"refs": "refs/heads/release", "push": {"group": "release"}},
                        {"refs": "refs/heads/frozen", "push": {"group": "release"}}]}"#,
    )
    .unwrap();
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &["init", "-q", "--object-format=sha256"]));
    ok(git(&work, &["remote", "add", "origin", &url]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]));
    ok(plektaro(
        &work,
        &["init", "--key", key, "--name", "notes", "--handle", "ada", "--rules", rules.to_str().unwrap()],
    ));
    let server_key = format!(r#"{{"kind":"key_added","handle":"work","device":"server","public":"{public}"}}"#);
    // A key that is none would stay in the log for good.
    let no_key = server_key.replace(&public, "");
    assert!(!plektaro(&work, &["sign", "--key", key, &no_key]).status.success());
    ok(plektaro(&work, &["sign", "--key", key, &server_key]));
    let text = |output: &Output| {
        format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
    };

    // Frozen is there before the rules are: then no one may move it.
    ok(git(&work, &["push", "-q", "origin", "HEAD:refs/heads/frozen"]));
    // Without signing anything herself, Ada's push is let through and recorded by the server.
    let pushed = git(&work, &["push", "origin", "main", "refs/plektaro/log:refs/plektaro/log"]);
    assert!(
        pushed.status.success() && text(&pushed).contains("signed the move of refs/heads/main"),
        "{}",
        text(&pushed)
    );
    let topic = git(&work, &["push", "origin", "HEAD:refs/heads/topic"]);
    assert!(topic.status.success() && text(&topic).contains("signed the move of refs/heads/topic"), "{}", text(&topic));
    // What the rules do not allow her, the server does not sign, and refuses.
    let release = git(&work, &["push", "origin", "HEAD:refs/heads/release"]);
    assert!(
        !release.status.success() && text(&release).contains("protected, and you may not move it"),
        "{}",
        text(&release)
    );

    // Pull requests merge through the same rules: into frozen, which no one may move, the merge is refused; into
    // main, Ada's, it goes through and the server signs the move.
    ok(git(&work, &["checkout", "-q", "-b", "feature"]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "A feature"]));
    ok(git(&work, &["push", "-q", "origin", "feature"]));
    ok(git(&work, &["checkout", "-q", "main"]));
    let pull = |body: &str| post(&server.1, "/api/v1/repos/ada/notes/pulls", Some(&token), body);
    for body in [
        r#"{"title":"Feature","base":"main","head":"feature"}"#,
        r#"{"title":"Thaw","base":"frozen","head":"feature"}"#,
    ] {
        let made = pull(body);
        assert!(made.starts_with("HTTP/1.1 201"), "{made}");
    }
    let merge = |number: u32| {
        let path = format!("/api/v1/repos/ada/notes/pulls/{number}/merge");
        let head = ok(git(&work, &["rev-parse", "feature"]));
        let body = serde_json::json!({"head": head.trim(), "method": "squash"});
        post(&server.1, &path, Some(&token), &body.to_string())
    };
    let frozen = merge(2);
    assert!(frozen.starts_with("HTTP/1.1 409") && frozen.contains("protected"), "{frozen}");
    let merged = merge(1);
    assert!(merged.starts_with("HTTP/1.1 200") && merged.contains(r#""state":"merged""#), "{merged}");
    ok(git(&work, &["pull", "-q", "--ff-only", "origin", "main"]));
    assert_eq!(ok(git(&work, &["log", "-1", "--format=%s"])).trim(), "Feature (#1)");

    // Her own log is behind the server's now: a new event of hers goes up only after merging it.
    ok(plektaro(&work, &["sign", "--key", key, r#"{"kind":"person","handle":"lin"}"#]));
    let behind = git(&work, &["push", "origin", "refs/plektaro/log:refs/plektaro/log"]);
    // git refuses that itself ("fetch first"); forced, the server would ("only moves forward").
    assert!(!behind.status.success() && text(&behind).contains("fetch first"), "{}", text(&behind));
    let forced = git(&work, &["push", "--force", "origin", "refs/plektaro/log:refs/plektaro/log"]);
    assert!(!forced.status.success() && text(&forced).contains("only moves forward"), "{}", text(&forced));
    assert!(ok(plektaro(&work, &["log", "pull"])).starts_with("merged as "));
    ok(git(&work, &["push", "origin", "refs/plektaro/log:refs/plektaro/log"]));

    // A copy of the server verifies all of it: the log, and main as the result of a move the server signed for Ada.
    let mirror = root.join("mirror.git");
    ok(git(&root, &["clone", "-q", "--mirror", &url, mirror.to_str().unwrap()]));
    let log = ok(plektaro(&mirror, &["verify", "log"]));
    assert!(log.contains("\nvalid\n"), "{log}");
    // main moved twice: Ada's push and the merge of the pull request, both signed by the server for her.
    for reference in ["refs/heads/main", "refs/heads/topic"] {
        let verified = ok(plektaro(&mirror, &["verify", "ref", reference]));
        assert!(verified.contains("\nvalid\n"), "{reference}: {verified}");
    }
    // Every push brought a head of the server's log; the last one is fetched like the rest.
    assert!(ok(plektaro(&work, &["log", "pull"])).starts_with("moved forward"));
    assert_eq!(ok(plektaro(&work, &["log", "pull"])).trim(), "nothing new");

    // Someone on the server sets the log back: what Ada holds shows it, and nothing is merged.
    let served = data.join("ada").join("notes.git");
    ok(git(&served, &["update-ref", "refs/plektaro/log", "refs/plektaro/log~2"]));
    let rolled = plektaro(&work, &["log", "pull"]);
    assert!(!rolled.status.success() && text(&rolled).contains("withheld or rolled back"), "{}", text(&rolled));
}

/// The server's folder given as a relative path, as `--data`'s default is: the hooks, which run in the repository's
/// folder, find the server's key all the same.
#[test]
fn a_server_may_be_given_a_relative_folder() {
    let root = scratch("relative");
    let mut child = Command::new(PLEKTARO)
        .args(["serve", "--port", "0", "--open", "--data", "data"])
        .current_dir(&root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let server = Server(child, line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned());
    let made = post(&server.1, "/api/v1/repos", None, r#"{"owner":"ada","name":"notes"}"#);
    assert!(made.starts_with("HTTP/1.1 201"), "{made}");
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &["init", "-q", "--object-format=sha256"]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]));
    ok(git(&work, &["push", "-q", &format!("http://{}/ada/notes.git", server.1), "main"]));
}

/// Signs `payload` as the web app does in a browser: with the device of `seed` (64 hexadecimal digits), on top of the
/// work's log as the server gives it.
fn sign_as_browser(address: &str, token: &str, seed: &str, payload: serde_json::Value) -> String {
    sign_ahead(address, token, seed, payload, 0)
}

/// As [`sign_as_browser`], on a device whose clock is `ahead` milliseconds ahead.
fn sign_ahead(address: &str, token: &str, seed: &str, payload: serde_json::Value, ahead: u64) -> String {
    let answer = request(address, "GET", "/api/v1/repos/ada/notes/work", Some(token), "");
    let work: serde_json::Value = serde_json::from_str(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let request = serde_json::json!({"seed": seed, "records": work["records"], "now": now + ahead, "payload": payload});
    let signed: serde_json::Value =
        serde_json::from_str(&plektaro_wasm::sign(request.to_string().as_bytes()).unwrap()).unwrap();
    signed["record"].as_str().unwrap().to_owned()
}

#[test]
fn signed_reviews_let_a_merge_through() {
    let root = scratch("reviews");
    let data = root.join("data");
    let data_arg = data.to_str().unwrap();
    let mut tokens = Vec::new();
    for handle in ["ada", "lin"] {
        ok(plektaro(&root, &["account", "--data", data_arg, "add", handle]));
        tokens.push(ok(plektaro(&root, &["account", "--data", data_arg, "token", handle])).trim().to_owned());
    }
    let (ada, lin) = (tokens[0].as_str(), tokens[1].as_str());
    let server = serve(&data, false);
    let address = server.1.as_str();
    assert!(post(address, "/api/v1/repos", Some(ada), r#"{"owner":"ada","name":"notes"}"#).starts_with("HTTP/1.1 201"));
    let url = format!("http://ada:{ada}@{address}/ada/notes.git");
    let public = ok(plektaro(&root, &["server-key", "--data", data_arg]));
    let public = public.lines().find_map(|l| l.strip_prefix("public ")).unwrap().to_owned();

    // main moves only by merges of proposals that a reviewer approved. Lin reviews, with a key in her browser.
    let key = root.join("ada.key");
    let key = key.to_str().unwrap();
    ok(plektaro(&root, &["key", "new", "--key", key]));
    let ada_seed = std::fs::read_to_string(key).unwrap().trim().to_owned();
    let lin_seed = "22".repeat(32);
    let lin_device: serde_json::Value =
        serde_json::from_str(&plektaro_wasm::device(format!(r#"{{"seed":"{lin_seed}"}}"#).as_bytes()).unwrap())
            .unwrap();
    let rules = root.join("rules.json");
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"], "reviewers": ["ada", "lin"]},
            "protect": [{"refs": "refs/heads/main", "reviews": {"group": "reviewers"}}],
            "environment": [{"name": "production", "commits": "refs/heads/main",
                             "approvals": {"group": "reviewers", "requester_counts": true}}]}"#,
    )
    .unwrap();
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &["init", "-q", "--object-format=sha256"]));
    ok(git(&work, &["remote", "add", "origin", &url]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]));
    // main is there before the rules are.
    ok(git(&work, &["push", "-q", "origin", "main"]));
    let rules = rules.to_str().unwrap();
    ok(plektaro(&work, &["init", "--key", key, "--name", "notes", "--handle", "ada", "--rules", rules]));
    let server_key = format!(r#"{{"kind":"key_added","handle":"work","device":"server","public":"{public}"}}"#);
    ok(plektaro(&work, &["sign", "--key", key, &server_key]));
    ok(plektaro(&work, &["sign", "--key", key, r#"{"kind":"person","handle":"lin"}"#]));
    let lin_key = format!(
        r#"{{"kind":"key_added","handle":"lin","device":"browser","public":"{}"}}"#,
        lin_device["public"].as_str().unwrap()
    );
    ok(plektaro(&work, &["sign", "--key", key, &lin_key]));
    ok(plektaro(&work, &["adopt", "--key", key, "--local", "--yes"]));
    ok(git(&work, &["push", "-q", "origin", "refs/plektaro/log:refs/plektaro/log"]));

    // Ada asks to bring feature into main.
    ok(git(&work, &["checkout", "-q", "-b", "feature"]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "A feature"]));
    ok(git(&work, &["push", "-q", "origin", "feature"]));
    let made = post(
        address,
        "/api/v1/repos/ada/notes/pulls",
        Some(ada),
        r#"{"title":"Feature","base":"main","head":"feature"}"#,
    );
    assert!(made.starts_with("HTTP/1.1 201"), "{made}");
    let pulls = "/api/v1/repos/ada/notes/pulls/1";
    let merge = || {
        let head = ok(git(&work, &["rev-parse", "feature"]));
        let body = serde_json::json!({"head": head.trim()});
        post(address, &format!("{pulls}/merge"), Some(ada), &body.to_string())
    };
    let refused = merge();
    assert!(refused.starts_with("HTTP/1.1 409") && refused.contains("only merges of proposals"), "{refused}");
    let head = |work: &Path| format!("git:{}", ok(git(work, &["rev-parse", "feature"])).trim());

    // She signs its proposal; only hers is taken.
    let proposal = serde_json::json!({"kind": "proposal", "title": "Feature", "from": "refs/heads/feature",
        "into": "refs/heads/main", "head": head(&work)});
    let by_lin = sign_as_browser(address, lin, &lin_seed, proposal.clone());
    let body = |record: &str| serde_json::json!({"record": record}).to_string();
    let wrong = post(address, &format!("{pulls}/proposal"), Some(ada), &body(&by_lin));
    assert!(wrong.starts_with("HTTP/1.1 422") && wrong.contains("signed by lin, not by ada"), "{wrong}");
    let signed = post(
        address,
        &format!("{pulls}/proposal"),
        Some(ada),
        &body(&sign_as_browser(address, ada, &ada_seed, proposal)),
    );
    assert!(signed.starts_with("HTTP/1.1 200") && signed.contains(r#""proposal":"sha256:"#), "{signed}");
    let id = signed.split(r#""proposal":""#).nth(1).unwrap().split('"').next().unwrap().to_owned();

    // With a clock far ahead, nothing is taken: all that is signed later would get its time.
    let payload = serde_json::json!({"kind": "review", "proposal": id, "head": head(&work), "verdict": "comment"});
    let record = sign_ahead(address, lin, &lin_seed, payload, 400 * 86_400_000);
    let comment = serde_json::json!({"head": head(&work)[4..], "verdict": "comment", "body": "Hm", "record": record});
    let early = post(address, &format!("{pulls}/reviews"), Some(lin), &comment.to_string());
    assert!(early.starts_with("HTTP/1.1 422") && early.contains("400 days ahead of this server's clock"), "{early}");

    // Lin approves its head, signed in her browser.
    let review = |signed: String| {
        let payload = serde_json::json!({"kind": "review", "proposal": id, "head": signed, "verdict": "approve"});
        let record = sign_as_browser(address, lin, &lin_seed, payload);
        post(
            address,
            &format!("{pulls}/reviews"),
            Some(lin),
            &serde_json::json!({"head": head(&work)[4..], "verdict": "approve", "record": record}).to_string(),
        )
    };
    let approved = review(head(&work));
    assert!(approved.starts_with("HTTP/1.1 201") && approved.contains(r#""signer":"lin""#), "{approved}");
    let stale = review(format!("git:{}", "0".repeat(64)));
    assert!(stale.starts_with("HTTP/1.1 422") && stale.contains("not of the head"), "{stale}");

    // The head moves: her approval holds for the old one, so the merge is refused – until she approves again.
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "More"]));
    ok(git(&work, &["push", "-q", "origin", "feature"]));
    let moved = merge();
    assert!(moved.starts_with("HTTP/1.1 409") && moved.contains("0 of 1 reviews"), "{moved}");
    assert!(review(head(&work)).starts_with("HTTP/1.1 201"));
    let merged = merge();
    assert!(merged.starts_with("HTTP/1.1 200") && merged.contains(r#""state":"merged""#), "{merged}");

    // A copy verifies it: main moved as the merge of the proposal that Lin approved.
    let mirror = root.join("mirror.git");
    ok(git(&root, &["clone", "-q", "--mirror", &url, mirror.to_str().unwrap()]));
    let log = ok(plektaro(&mirror, &["verify", "log"]));
    assert!(log.contains("\nvalid\n"), "{log}");
    let main = ok(plektaro(&mirror, &["verify", "ref", "refs/heads/main"]));
    assert!(main.contains("\nvalid\n"), "{main}");
    assert!(log.contains("not checked yet: whether a merge brings") && !main.contains("whether a merge brings"));

    // A shallow copy cannot tell what the merge brought, and does not say that it holds.
    let shallow = root.join("shallow");
    let near = format!("file://{}", mirror.display());
    ok(git(&root, &["clone", "-q", "--depth", "1", &near, shallow.to_str().unwrap()]));
    ok(git(&shallow, &["fetch", "-q", "--depth", "1", "origin", "refs/plektaro/log:refs/plektaro/log"]));
    let verify = |dir: &Path| {
        let said = plektaro(dir, &["verify", "ref", "refs/heads/main"]);
        (said.status.code(), String::from_utf8(said.stdout).unwrap())
    };
    let (code, said) = verify(&shallow);
    assert!(code == Some(2) && said.contains("git fetch --unshallow"), "{said}");
    ok(git(&shallow, &["fetch", "-q", "--unshallow", "origin"]));
    let (code, said) = verify(&shallow);
    assert!(code == Some(0), "{said}");

    // Where no server refuses it, a commit put on main as the merge of that proposal is found by every copy.
    ok(git(&work, &["fetch", "-q", "origin", "main"]));
    ok(git(&work, &["checkout", "-q", "-b", "other", "FETCH_HEAD"]));
    std::fs::write(work.join("other"), "not reviewed").unwrap();
    ok(git(&work, &["add", "other"]));
    ok(git(&work, &["commit", "-q", "-m", "Not reviewed"]));
    ok(git(&work, &["push", "-q", mirror.to_str().unwrap(), "other:refs/heads/main"]));
    let at = |of: &str| format!("git:{}", ok(git(&work, &["rev-parse", of])).trim());
    // Whether an approved deployment of a commit may go ahead.
    let deploy = |commit: String| {
        let sign = |event: serde_json::Value| {
            let said = ok(plektaro(&mirror, &["sign", "--key", key, &event.to_string()]));
            said.split_whitespace().find(|word| word.starts_with("sha256:")).unwrap().to_owned()
        };
        let request =
            sign(serde_json::json!({"kind": "deployment_request", "environment": "production", "commit": commit}));
        sign(serde_json::json!({"kind": "approval", "request": request}));
        let said = plektaro(&mirror, &["verify", "deploy", "--request", &request]);
        (said.status.code(), String::from_utf8(said.stdout).unwrap())
    };
    let (code, said) = deploy(at("other~1"));
    assert!(code == Some(0), "{said}");
    let moved = serde_json::json!({"kind": "ref_update", "ref": "refs/heads/main", "from": at("other~1"),
        "to": at("other"), "proposal": id});
    ok(plektaro(&mirror, &["sign", "--key", key, &moved.to_string()]));
    let (code, said) = verify(&mirror);
    assert!(code == Some(1) && said.contains("not the merge of its proposal"), "{said}");
    let (code, said) = deploy(at("other"));
    assert!(code == Some(1) && said.contains("not the merge of its proposal"), "{said}");

    // Another proposal is squashed, its branch deleted, and the server's repository cleaned up. The server keeps its
    // commits, so that a new copy can still tell.
    ok(git(&work, &["checkout", "-q", "-b", "small", "other~1"]));
    for step in ["one", "two"] {
        std::fs::write(work.join("small"), step).unwrap();
        ok(git(&work, &["add", "small"]));
        ok(git(&work, &["commit", "-q", "-m", step]));
    }
    ok(git(&work, &["push", "-q", "origin", "small"]));
    let new = r#"{"title":"Small","base":"main","head":"small"}"#;
    assert!(post(address, "/api/v1/repos/ada/notes/pulls", Some(ada), new).starts_with("HTTP/1.1 201"));
    let pulls = "/api/v1/repos/ada/notes/pulls/2";
    let proposal = serde_json::json!({"kind": "proposal", "title": "Small", "from": "refs/heads/small",
        "into": "refs/heads/main", "head": at("small")});
    let record = sign_as_browser(address, ada, &ada_seed, proposal);
    let signed = post(address, &format!("{pulls}/proposal"), Some(ada), &body(&record));
    let id = signed.split(r#""proposal":""#).nth(1).unwrap().split('"').next().unwrap().to_owned();
    let review = serde_json::json!({"kind": "review", "proposal": id, "head": at("small"), "verdict": "approve"});
    let record = sign_as_browser(address, lin, &lin_seed, review);
    let small = ok(git(&work, &["rev-parse", "small"])).trim().to_owned();
    let review = serde_json::json!({"head": small, "verdict": "approve", "record": record});
    let approved = post(address, &format!("{pulls}/reviews"), Some(lin), &review.to_string());
    assert!(approved.starts_with("HTTP/1.1 201"), "{approved}");
    let squash = serde_json::json!({"head": small, "method": "squash"});
    let squashed = post(address, &format!("{pulls}/merge"), Some(ada), &squash.to_string());
    assert!(squashed.starts_with("HTTP/1.1 200"), "{squashed}");
    ok(git(&work, &["push", "-q", "origin", ":small"]));
    let served = data.join("ada").join("notes.git");
    ok(git(&served, &["reflog", "expire", "--expire=now", "--all"]));
    ok(git(&served, &["gc", "-q", "--prune=now"]));

    let copy = root.join("copy");
    ok(git(&root, &["clone", "-q", &url, copy.to_str().unwrap()]));
    ok(git(&copy, &["fetch", "-q", "origin", "refs/plektaro/log:refs/plektaro/log"]));
    let (code, said) = verify(&copy);
    assert!(code == Some(2) && said.contains("plk log pull"), "{said}");
    ok(plektaro(&copy, &["log", "pull"]));
    let (code, said) = verify(&copy);
    assert!(code == Some(0), "{said}");

    // Only squashed heads are kept, and no one changes, deletes or adds to them.
    let kept = ok(git(&served, &["for-each-ref", "--format=%(refname)", "refs/plektaro/merged"]));
    assert_eq!(kept.trim(), format!("refs/plektaro/merged/{small}"));
    let other = ok(git(&work, &["rev-parse", "other"])).trim().to_owned();
    for spec in [
        format!(":refs/plektaro/merged/{small}"),
        format!("+other:refs/plektaro/merged/{small}"),
        format!("other:refs/plektaro/merged/{other}"),
    ] {
        let pushed = git(&work, &["push", "origin", &spec]);
        let said = String::from_utf8_lossy(&pushed.stderr).into_owned();
        assert!(!pushed.status.success() && said.contains("keeps a commit that was merged"), "{spec}: {said}");
    }
}

#[test]
fn a_deployment_waits_for_an_approval_signed_in_the_browser() {
    let root = scratch("deploys");
    let data = root.join("data");
    let data_arg = data.to_str().unwrap();
    let mut tokens = Vec::new();
    for handle in ["ada", "lin"] {
        ok(plektaro(&root, &["account", "--data", data_arg, "add", handle]));
        tokens.push(ok(plektaro(&root, &["account", "--data", data_arg, "token", handle])).trim().to_owned());
    }
    let (ada, lin) = (tokens[0].as_str(), tokens[1].as_str());
    let server = serve(&data, false);
    let address = server.1.as_str();
    assert!(post(address, "/api/v1/repos", Some(ada), r#"{"owner":"ada","name":"notes"}"#).starts_with("HTTP/1.1 201"));
    let url = format!("http://ada:{ada}@{address}/ada/notes.git");
    let public_of = |text: String| text.lines().find_map(|l| l.strip_prefix("public ")).unwrap().to_owned();
    let server_key = public_of(ok(plektaro(&root, &["server-key", "--data", data_arg])));

    // What is on main goes to production once ops, that is Lin, approve. The CI's runner has a key of the work.
    let (key, runner) = (root.join("ada.key"), root.join("runner.key"));
    let (key, runner) = (key.to_str().unwrap(), runner.to_str().unwrap());
    ok(plektaro(&root, &["key", "new", "--key", key]));
    let runner_key = public_of(ok(plektaro(&root, &["key", "new", "--key", runner])));
    let ada_seed = std::fs::read_to_string(key).unwrap().trim().to_owned();
    let lin_seed = "33".repeat(32);
    let lin_device: serde_json::Value =
        serde_json::from_str(&plektaro_wasm::device(format!(r#"{{"seed":"{lin_seed}"}}"#).as_bytes()).unwrap())
            .unwrap();
    let rules = root.join("rules.json");
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"], "ops": ["lin"]},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "maintainers"}}],
            "environment": [{"name": "production", "commits": "refs/heads/main",
                             "approvals": {"group": "ops", "threshold": 1}, "valid_for": "PT1H"}]}"#,
    )
    .unwrap();
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &["init", "-q", "--object-format=sha256"]));
    ok(git(&work, &["remote", "add", "origin", &url]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]));
    let rules = rules.to_str().unwrap();
    ok(plektaro(&work, &["init", "--key", key, "--name", "notes", "--handle", "ada", "--rules", rules]));
    ok(plektaro(&work, &["sign", "--key", key, r#"{"kind":"person","handle":"lin"}"#]));
    for (handle, device, public) in [
        ("work", "server", server_key.as_str()),
        ("work", "runner", runner_key.as_str()),
        ("lin", "browser", lin_device["public"].as_str().unwrap()),
    ] {
        let added =
            serde_json::json!({"kind": "key_added", "handle": handle, "device": device, "public": public}).to_string();
        ok(plektaro(&work, &["sign", "--key", key, &added]));
    }
    ok(git(&work, &["push", "-q", "origin", "main", "refs/plektaro/log:refs/plektaro/log"]));

    // A CI job in a fresh checkout asks.
    let checkout = |name: &str| {
        let path = root.join(name);
        ok(git(&root, &["clone", "-q", &url, path.to_str().unwrap()]));
        path
    };
    let job = checkout("job");
    let ask = |job: &Path, more: &[&str]| {
        plektaro(job, &[&["deploy", "request", "--key", runner, "--environment"], more].concat())
    };
    let refused = |output: Output, why: &str| {
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(!output.status.success() && text.contains(why), "{text}");
    };
    refused(ask(&job, &["staging", "--by", "ada"]), "no environment");
    refused(ask(&job, &["production"]), "names the person");
    ok(git(&job, &["checkout", "-q", "-b", "topic"]));
    ok(git(&job, &["commit", "-q", "--allow-empty", "-m", "Not on main"]));
    refused(ask(&job, &["production", "--by", "ada"]), "was not put on a ref matching refs/heads/main");
    let run =
        ["production", "--by", "ada", "--commit", "origin/main", "--run-id", "7", "--run-url", "https://ci.test/7"];
    let id = ok(ask(&job, &run)).trim().to_owned();
    assert!(id.starts_with("sha256:"), "{id}");
    let wait =
        |timeout: &str| plektaro(&job, &["deploy", "wait", "--request", &id, "--timeout", timeout, "--every", "1"]);
    assert_eq!(wait("0").status.code(), Some(1), "no approval yet");

    // It waits on the server for everyone who reads the repository to see.
    let list = "/api/v1/repos/ada/notes/deployments";
    let shown = || {
        let answer = request(address, "GET", list, None, "");
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        serde_json::from_str::<serde_json::Value>(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap()
    };
    let view = shown();
    assert_eq!(view["environments"][0]["approvers"], serde_json::json!(["lin"]));
    let (deployment, main) = (&view["deployments"][0], ok(git(&work, &["rev-parse", "main"])));
    assert_eq!((deployment["id"].as_str(), deployment["state"].as_str()), (Some(id.as_str()), Some("waiting")));
    assert_eq!((deployment["requester"].as_str(), deployment["commit"].as_str()), (Some("ada"), Some(main.trim())));
    assert_eq!(deployment["run"]["url"], "https://ci.test/7");

    // The browser reads the signed request itself before it approves.
    let answer = request(address, "GET", "/api/v1/repos/ada/notes/work", Some(lin), "");
    let log: serde_json::Value = serde_json::from_str(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let read = |id: &str| {
        plektaro_wasm::deployment(serde_json::json!({"records": log["records"], "request": id}).to_string().as_bytes())
    };
    let signed: serde_json::Value = serde_json::from_str(&read(&id).unwrap()).unwrap();
    let wanted = serde_json::json!({"environment": "production", "commit": format!("git:{}", main.trim()),
        "requester": "ada", "results": []});
    assert_eq!(signed, wanted);
    assert!(read(&format!("sha256:{}", "0".repeat(64))).is_err());

    // Ada may not approve, nobody without an account may, and Lin only with a key of her own.
    let body = |record: &str| serde_json::json!({"record": record}).to_string();
    let approvals = format!("{list}/{id}/approvals");
    let approval = serde_json::json!({"kind": "approval", "request": id});
    let by_ada = sign_as_browser(address, ada, &ada_seed, approval.clone());
    let answer = post(address, &approvals, Some(ada), &body(&by_ada));
    assert!(answer.starts_with("HTTP/1.1 422") && answer.contains("not in ops"), "{answer}");
    let answer = post(address, &approvals, Some(lin), &body(&by_ada));
    assert!(answer.starts_with("HTTP/1.1 422") && answer.contains("signed by ada, not by lin"), "{answer}");
    let by_lin = sign_as_browser(address, lin, &lin_seed, approval.clone());
    assert!(post(address, &approvals, None, &body(&by_lin)).starts_with("HTTP/1.1 401"));

    // The job goes ahead as soon as Lin approves. A second click, signed on top of the same log, would fork the chain
    // of her key: it is refused.
    let twice = sign_as_browser(
        address,
        lin,
        &lin_seed,
        serde_json::json!({"kind": "approval", "request": id, "expires": "2099-01-01T00:00:00Z"}),
    );
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| wait("60"));
        let answer = post(address, &approvals, Some(lin), &body(&by_lin));
        assert!(answer.starts_with("HTTP/1.1 201") && answer.contains(r#""state":"approved""#), "{answer}");
        assert!(ok(waiting.join().unwrap()).contains("approved by lin"));
    });
    let answer = post(address, &approvals, Some(lin), &body(&twice));
    assert!(answer.starts_with("HTTP/1.1 422") && answer.contains("forked"), "{answer}");

    // She takes it back, and approves again.
    let first = shown()["deployments"][0]["approvals"][0]["id"].as_str().unwrap().to_owned();
    let withdrawn = serde_json::json!({"kind": "approval_withdrawn", "approval": first});
    let record = sign_as_browser(address, lin, &lin_seed, withdrawn);
    let answer = post(address, &format!("{list}/{id}/withdrawals"), Some(lin), &body(&record));
    assert!(answer.starts_with("HTTP/1.1 201") && answer.contains(r#""state":"waiting""#), "{answer}");
    assert_eq!(wait("0").status.code(), Some(1), "withdrawn");
    let again = sign_as_browser(address, lin, &lin_seed, approval.clone());
    assert!(post(address, &approvals, Some(lin), &body(&again)).starts_with("HTTP/1.1 201"));
    ok(wait("0"));

    // Only a key of the work reports the result; then it is over.
    let report = |key: &str| plektaro(&job, &["deploy", "report", "--key", key, "--request", &id, "--result", "done"]);
    refused(report(key), "by a device of the work only");
    ok(report(runner));
    assert_eq!(shown()["deployments"][0]["state"], "done");
    let late = sign_as_browser(address, lin, &lin_seed, approval);
    assert!(post(address, &approvals, Some(lin), &body(&late)).starts_with("HTTP/1.1 409"));

    // Jobs that ask at once with the same key do not fork its chain. Each names its run, as CI jobs do: without it, two
    // that sign in the same millisecond make the same event.
    let jobs: Vec<_> = (0..4).map(|n| checkout(&format!("job{n}"))).collect();
    std::thread::scope(|scope| {
        let asked: Vec<_> = jobs
            .iter()
            .enumerate()
            .map(|(run, job)| {
                let url = format!("https://ci.example.org/{run}");
                scope.spawn(move || {
                    ask(job, &["production", "--by", "ada", "--run-id", &run.to_string(), "--run-url", &url])
                })
            })
            .collect();
        asked.into_iter().for_each(|job| drop(ok(job.join().unwrap())));
    });
    assert_eq!(shown()["deployments"].as_array().unwrap().len(), 5);
    let mirror = root.join("mirror.git");
    ok(git(&root, &["clone", "-q", "--mirror", &url, mirror.to_str().unwrap()]));
    let log = ok(plektaro(&mirror, &["verify", "log"]));
    assert!(log.contains("\nvalid\n"), "{log}");
}

/// RFC 0003: a repository that was there before its work, two persons who confirm it, and a commit put there past the log.
#[test]
fn an_adopted_repository_is_confirmed_and_a_smuggled_commit_shows() {
    let root = scratch("adopt");
    let data = root.join("data");
    let data_arg = data.to_str().unwrap();
    ok(plektaro(&root, &["account", "--data", data_arg, "add", "ada"]));
    let token = ok(plektaro(&root, &["account", "--data", data_arg, "token", "ada"])).trim().to_owned();
    let server = serve(&data, false);
    let made = post(&server.1, "/api/v1/repos", Some(&token), r#"{"owner":"ada","name":"old"}"#);
    assert!(made.starts_with("HTTP/1.1 201"), "{made}");
    let url = format!("http://ada:{token}@{}/ada/old.git", server.1);
    let public = |output: String| output.lines().find_map(|l| l.strip_prefix("public ")).unwrap().to_owned();
    let server_key = public(ok(plektaro(&root, &["server-key", "--data", data_arg])));
    let key_of = |who: &str| root.join(format!("{who}.key")).to_str().unwrap().to_owned();
    let (ada, lin) = (key_of("ada"), key_of("lin"));
    ok(plektaro(&root, &["key", "new", "--key", &ada]));
    let lin_public = public(ok(plektaro(&root, &["key", "new", "--key", &lin])));
    let text = |output: &Output| {
        format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
    };
    let rules = root.join("rules.json");
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers", "threshold": 2}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada", "lin"]},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "maintainers"}}],
            "environment": [{"name": "production", "commits": "refs/tags/v*", "approvals": {"group": "maintainers"}}]}"#,
    )
    .unwrap();

    // Years of work, a release, and a branch no rule cares for – then the rules.
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &["init", "-q", "--object-format=sha256"]));
    ok(git(&work, &["remote", "add", "origin", &url]));
    let commit = |message: &str| ok(git(&work, &["commit", "-q", "--allow-empty", "-m", message]));
    commit("First");
    ok(git(&work, &["tag", "-a", "-m", "One", "v1"]));
    commit("Second");
    ok(git(&work, &["push", "-q", "origin", "main", "v1", "main:refs/heads/topic"]));
    let founded = ok(plektaro(
        &work,
        &["init", "--key", &ada, "--name", "old", "--handle", "ada", "--rules", rules.to_str().unwrap()],
    ));
    assert!(founded.contains("2 refs were here before the rules"), "{founded}");
    for event in [
        format!(r#"{{"kind":"key_added","handle":"work","device":"server","public":"{server_key}"}}"#),
        r#"{"kind":"person","handle":"lin"}"#.to_owned(),
        format!(r#"{{"kind":"key_added","handle":"lin","device":"laptop","public":"{lin_public}"}}"#),
    ] {
        ok(plektaro(&work, &["sign", "--key", &ada, &event]));
    }

    // What the server says is not accounted for: ref, whether the log has moves of it, how many agree of how many.
    let standing = || {
        let answer = request(&server.1, "GET", "/api/v1/repos/ada/old/work/standing", Some(&token), "");
        let answer: serde_json::Value = serde_json::from_str(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(answer["sha1"], false);
        let view = |u: &serde_json::Value| {
            format!("{} {} {}/{}", u["ref"].as_str().unwrap(), u["recorded"], u["agreed"], u["threshold"])
        };
        answer["unconfirmed"].as_array().unwrap().iter().map(view).collect::<Vec<_>>()
    };
    assert!(standing().is_empty(), "the server has no work yet");

    // Nobody is asked here, so nothing is signed without --yes.
    let unasked = plektaro(&work, &["adopt", "--key", &ada]);
    assert!(!unasked.status.success() && text(&unasked).contains("--yes"), "{}", text(&unasked));
    let stated = ok(plektaro(&work, &["adopt", "--key", &ada, "--yes", "--note", "from the old server"]));
    assert!(stated.contains("refs/heads/main\n") && stated.contains("refs/tags/v1\n"), "{stated}");
    assert!(!stated.contains("topic") && stated.contains("Test: Second"), "{stated}");
    assert!(stated.contains("1 of 2 persons agree"), "{stated}");
    let id = stated.trim().rsplit(' ').next().unwrap().to_owned();
    assert_eq!(standing(), ["refs/heads/main false 1/2", "refs/tags/v1 false 1/2"]);
    // Asked again, it names the one that waits instead of another.
    assert!(ok(plektaro(&work, &["adopt", "--key", &ada, "--yes"])).contains(&format!("--approve {id}")));

    let hers = root.join("hers");
    ok(git(&root, &["clone", "-q", &url, hers.to_str().unwrap()]));
    let verify = |place: &Path| plektaro(place, &["verify", "ref", "refs/heads/main"]);
    ok(plektaro(&hers, &["log", "pull"]));
    let waits = verify(&hers);
    assert!(waits.status.code() == Some(1) && text(&waits).contains("waits: 1 of 2"), "{}", text(&waits));
    let agreed = ok(plektaro(&hers, &["adopt", "--key", &lin, "--yes", "--approve", &id]));
    assert!(agreed.contains("from the old server") && agreed.contains("in effect"), "{agreed}");
    let valid = ok(verify(&hers));
    assert!(valid.contains("\nvalid\n") && valid.contains("agreed by ada and lin"), "{valid}");
    assert!(ok(plektaro(&hers, &["verify", "log"])).contains("\nvalid\n"));

    assert!(standing().is_empty());

    // From there on, the server's moves continue the chain.
    commit("Third");
    ok(git(&work, &["push", "-q", "origin", "main"]));
    ok(plektaro(&work, &["log", "pull"]));
    assert!(ok(verify(&work)).contains("\nvalid\n"));

    // Someone with access to the server's disk puts a commit on main; Ada's next push builds on it.
    let served = data.join("ada").join("old.git");
    commit("Smuggled");
    let smuggled = ok(git(&work, &["rev-parse", "HEAD"])).trim().to_owned();
    ok(git(&work, &["push", "-q", "origin", "HEAD:refs/heads/elsewhere"]));
    ok(git(&served, &["update-ref", "refs/heads/main", &smuggled]));
    commit("Fourth");
    ok(git(&work, &["push", "-q", "origin", "main"]));
    ok(plektaro(&work, &["log", "pull"]));
    let gap = verify(&work);
    assert!(gap.status.code() == Some(1) && text(&gap).contains("a gap"), "{}", text(&gap));

    assert_eq!(standing(), ["refs/heads/main true 0/0"]);

    // The server takes no baseline that says something else than what is there.
    let line = text(&gap).lines().find(|l| l.contains(": a gap")).unwrap().trim().to_owned();
    let after = line.split(": a gap").next().unwrap();
    let wrong =
        format!(r#"{{"kind":"baseline","refs":{{"refs/heads/main":{{"at":"git:{smuggled}","after":"{after}"}}}}}}"#);
    let apart = root.join("apart");
    ok(git(&root, &["clone", "-q", &url, apart.to_str().unwrap()]));
    ok(plektaro(&apart, &["log", "pull"]));
    ok(plektaro(&apart, &["sign", "--key", &ada, &wrong]));
    let refused = git(&apart, &["push", "origin", "refs/plektaro/log:refs/plektaro/log"]);
    assert!(!refused.status.success() && text(&refused).contains("but it stands at"), "{}", text(&refused));

    // Lin's copy never had the commit: she is not made to sign blindly. Ada's has it.
    let blind = plektaro(&hers, &["adopt", "--key", &lin, "--yes"]);
    assert!(!blind.status.success() && text(&blind).contains("did not know"), "{}", text(&blind));
    let again = ok(plektaro(&work, &["adopt", "--key", &ada, "--yes"]));
    assert!(again.contains("refs/heads/main\n") && !again.contains("refs/tags/v1\n"), "{again}");
    let id = again.trim().rsplit(' ').next().unwrap().to_owned();
    ok(git(&hers, &["pull", "-q", "origin", "main"]));
    ok(plektaro(&hers, &["adopt", "--key", &lin, "--yes", "--approve", &id]));
    let healed = ok(verify(&hers));
    assert!(healed.contains("\nvalid\n") && healed.contains("1 gaps"), "{healed}");
    assert!(ok(plektaro(&hers, &["adopt", "--key", &lin, "--yes"])).contains("nothing to confirm"));

    // Two moves signed one by one and pushed at once are one push, and leave no gap.
    ok(plektaro(&work, &["log", "pull"]));
    for (message, from) in [("Fifth", "refs/remotes/origin/main"), ("Sixth", "refs/before")] {
        ok(git(&work, &["update-ref", "refs/before", "HEAD"]));
        commit(message);
        ok(plektaro(&work, &["sign-ref", "--key", &ada, "refs/heads/main", "--from", from]));
    }
    ok(git(&work, &["push", "-q", "origin", "main", "refs/plektaro/log:refs/plektaro/log"]));
    ok(plektaro(&hers, &["log", "pull"]));
    ok(git(&hers, &["pull", "-q", "origin", "main"]));
    assert!(ok(verify(&hers)).contains("\nvalid\n"));
}

/// Object ids of a work are SHA-256: in a repository with SHA-1, nothing could be verified.
#[test]
fn no_work_is_founded_in_a_repository_with_sha1() {
    let root = scratch("sha1");
    ok(plektaro(&root, &["key", "new", "--key", "ada.key"]));
    std::fs::write(root.join("rules.json"), r#"{"rules": {"group": "m"}, "members": {"group": "m"}}"#).unwrap();
    ok(git(&root, &["init", "-q", "--object-format=sha1"]));
    let init = ["init", "--key", "ada.key", "--name", "old", "--handle", "ada", "--rules", "rules.json"];
    let refused = plektaro(&root, &init);
    assert!(!refused.status.success());
    let why = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(why.contains("a work needs SHA-256"), "{why}");
    assert!(!git(&root, &["rev-parse", "--verify", "refs/plektaro/log"]).status.success(), "nothing was written");
}

#[test]
fn a_copy_with_late_events_of_a_revoked_key_goes_on_with_the_log_of_the_server() {
    let root = scratch("late");
    let server = serve(&root.join("data"), true);
    assert!(post(&server.1, "/api/v1/repos", None, r#"{"owner":"ada","name":"notes"}"#).starts_with("HTTP/1.1 201"));
    let url = format!("http://{}/ada/notes.git", server.1);
    let rules = root.join("rules.json");
    let maintainers = r#"{"rules": {"group": "m"}, "members": {"group": "m"}, "groups": {"m": ["ada"]}}"#;
    std::fs::write(&rules, maintainers).unwrap();
    let (ada, sam) = (root.join("ada.key"), root.join("sam.key"));
    let (ada, sam) = (ada.to_str().unwrap(), sam.to_str().unwrap());
    ok(plektaro(&root, &["key", "new", "--key", ada]));
    let of_sam = ok(plektaro(&root, &["key", "new", "--key", sam]));
    let line = |name: &str| of_sam.lines().find_map(|l| l.strip_prefix(name)).unwrap().to_owned();
    let log = "refs/plektaro/log:refs/plektaro/log";
    let (one, two) = (root.join("one"), root.join("two"));
    std::fs::create_dir(&one).unwrap();
    ok(git(&one, &["init", "-q", "--object-format=sha256"]));
    ok(git(&one, &["remote", "add", "origin", &url]));
    ok(git(&one, &["commit", "-q", "--allow-empty", "-m", "First"]));
    ok(plektaro(&one, &["init", "--key", ada, "--name", "n", "--handle", "ada", "--rules", rules.to_str().unwrap()]));
    let sign = |dir: &Path, key: &str, event: serde_json::Value| {
        ok(plektaro(dir, &["sign", "--key", key, &event.to_string()]));
    };
    sign(&one, ada, serde_json::json!({"kind": "person", "handle": "sam"}));
    let added = serde_json::json!({"kind": "key_added", "handle": "sam", "device": "d", "public": line("public ")});
    sign(&one, ada, added);
    ok(git(&one, &["push", "-q", "origin", "main", log]));

    // Sam signs in a copy and does not push; meanwhile the key is revoked.
    ok(git(&root, &["clone", "-q", &url, two.to_str().unwrap()]));
    ok(git(&two, &["fetch", "-q", "origin", log]));
    let review = serde_json::json!({"kind": "review", "verdict": "comment", "head": format!("git:{}", "1".repeat(64))});
    sign(&two, sam, review.clone());
    sign(&one, ada, serde_json::json!({"kind": "key_revoked", "key": line("key "), "reason": "lost"}));
    ok(git(&one, &["push", "-q", "origin", log]));

    ok(plektaro(&two, &["log", "pull"]));
    let refused = git(&two, &["push", "origin", log]);
    let said = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(!refused.status.success() && said.contains("1 event signed by a key of sam that was revoked"), "{said}");
    // What the message says.
    assert!(
        said.contains("git fetch origin refs/plektaro/log && git update-ref refs/plektaro/log FETCH_HEAD"),
        "{said}"
    );
    ok(git(&two, &["fetch", "-q", "origin", "refs/plektaro/log"]));
    ok(git(&two, &["update-ref", "refs/plektaro/log", "FETCH_HEAD"]));
    sign(&two, ada, review);
    ok(git(&two, &["push", "-q", "origin", log]));
    assert!(ok(plektaro(&two, &["verify", "log"])).contains("\nvalid\n"));
}
