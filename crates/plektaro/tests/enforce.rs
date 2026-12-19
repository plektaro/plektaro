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
    let mut stream = TcpStream::connect(address).unwrap();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
        post(&server.1, &path, Some(&token), r#"{"method":"squash"}"#)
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
