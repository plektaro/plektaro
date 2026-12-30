// SPDX-License-Identifier: AGPL-3.0-or-later
//! Releases with files, from the terminal and by address: the real program, the real git and curl.
//! With `PLEKTARO_TEST_S3_URL` the files are kept in S3, otherwise in the server's folder.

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
        .args(["serve", "--port", "0", "--max-blob-size", "3000000"])
        .args(std::env::var("PLEKTARO_TEST_S3_URL").iter().flat_map(|url| ["--blobs", url.as_str()]))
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

#[test]
fn a_release_is_published_whole_and_stays_as_it_is() {
    let root: PathBuf = std::env::temp_dir().join(format!("plektaro-releases-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let data = root.join("data");
    let data_arg = data.to_str().unwrap();
    let [ada, lin, eve] = ["ada", "lin", "eve"].map(|handle| {
        ok(plektaro(&root, &["account", "--data", data_arg, "add", handle]));
        ok(plektaro(&root, &["account", "--data", data_arg, "token", handle])).trim().to_owned()
    });
    let server = serve(&data);
    let api = format!("http://{}/api/v1", server.1);
    let send = |token: &str, method: &str, path: &str, body: &str| {
        let auth = format!("authorization: Bearer {token}");
        let url = format!("{api}/{path}");
        curl(&["-X", method, "-H", "content-type: application/json", "-H", &auth, "-d", body, &url]).0
    };
    assert_eq!(send(&ada, "POST", "repos", r#"{"owner":"ada","name":"tool","private":true}"#), "201");
    assert_eq!(send(&ada, "PUT", "repos/ada/tool/collaborators/lin", r#"{"permission":"write"}"#), "200");
    assert_eq!(send(&ada, "PUT", "repos/ada/tool/collaborators/eve", r#"{"permission":"read"}"#), "200");

    let clone = |who: &str, token: &str| {
        let dir = root.join(who);
        std::fs::create_dir(&dir).unwrap();
        ok(git(&dir, &["init", "-q", "--object-format=sha256"]));
        ok(git(&dir, &["remote", "add", "origin", &format!("http://{who}:{token}@{}/ada/tool.git", server.1)]));
        dir
    };
    let (ada_dir, lin_dir, eve_dir) = (clone("ada", &ada), clone("lin", &lin), clone("eve", &eve));
    ok(git(&lin_dir, &["commit", "-q", "--allow-empty", "-m", "First"]));
    ok(git(&lin_dir, &["tag", "cli/v1"]));

    // More than one part of anything, and a little; and one the server does not take.
    let bytes: Vec<u8> = (0..2_500_001u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    std::fs::write(lin_dir.join("tool-x86_64"), &bytes).unwrap();
    std::fs::write(lin_dir.join("notes.txt"), "read me").unwrap();
    std::fs::write(lin_dir.join("large"), vec![0; 3_000_001]).unwrap();
    std::fs::write(lin_dir.join("two words"), "").unwrap();

    let create = ["release", "create", "cli/v1", "--title", "One", "--body", "The first.", "--file", "tool-x86_64"];
    refused(plektaro(&lin_dir, &create), "no tag cli/v1: push it first");
    ok(git(&lin_dir, &["push", "-q", "origin", "main", "cli/v1"]));
    refused(plektaro(&lin_dir, &[&create[..], &["--file", "two words"]].concat()), "is named with letters");
    refused(plektaro(&lin_dir, &[&create[..], &["--file", "none"]].concat()), "none is no file");
    refused(plektaro(&eve_dir, &["release", "create", "cli/v1"]), "this needs write");
    // One file does not get there: nothing is published, and nothing is left.
    let failed = plektaro(&lin_dir, &[&create[..], &["--file", "large"]].concat());
    refused(failed, "nothing is published");
    assert_eq!(ok(plektaro(&lin_dir, &["release", "list"])), "");

    // A draft is for those who may write.
    let made = ok(plektaro(&lin_dir, &[&create[..], &["--draft"]].concat()));
    assert!(made.contains("cli/v1\tdraft\tOne\n") && made.contains("/ada/tool/releases/tag/cli%2Fv1"), "{made}");
    assert_eq!(ok(plektaro(&eve_dir, &["release", "list"])), "");
    refused(plektaro(&eve_dir, &["release", "view", "cli/v1"]), "no release cli/v1");
    let short = |file: &str| format!("http://{}/ada/tool/releases/download/cli/v1/{file}", server.1);
    let (as_eve, as_lin) = (format!("eve:{eve}"), format!("lin:{lin}"));
    assert_eq!(curl(&["-u", &as_lin, &short("tool-x86_64")]).0, "404");
    ok(plektaro(&lin_dir, &["release", "add", "cli/v1", "notes.txt"]));
    assert!(ok(plektaro(&lin_dir, &["release", "publish", "cli/v1"])).starts_with("cli/v1\tpublished\tOne\n"));

    // Now who may read has it, and nobody else.
    let seen = ok(plektaro(&eve_dir, &["release", "view", "cli/v1"]));
    let head = ok(git(&lin_dir, &["rev-parse", "HEAD"]));
    assert!(seen.contains(&format!("commit {head}")) && seen.contains("tool-x86_64\t2500001 bytes"), "{seen}");
    assert!(seen.contains("lin wrote") && seen.contains("  The first."), "{seen}");
    ok(plektaro(&eve_dir, &["release", "download", "cli/v1"]));
    assert_eq!(std::fs::read(eve_dir.join("tool-x86_64")).unwrap(), bytes);
    refused(plektaro(&eve_dir, &["release", "download", "cli/v1", "notes.txt"]), "is there already");
    refused(plektaro(&eve_dir, &["release", "download", "cli/v1", "other"]), "has no file other");
    let files = std::fs::read_dir(&eve_dir).unwrap().filter(|e| e.as_ref().unwrap().file_name() != ".git").count();
    assert_eq!(files, 2);
    let (status, got) = curl(&["-u", &as_eve, &short("tool-x86_64")]);
    assert!(status == "200" && got == bytes, "{status}");
    assert_eq!(curl(&[&short("tool-x86_64")]).0, "401");
    assert_eq!(curl(&["-u", &as_eve, &short("none")]).0, "404");

    // It stays as it is; only an admin removes it, and says so.
    std::fs::write(lin_dir.join("notes.txt"), "read something else").unwrap();
    refused(plektaro(&lin_dir, &["release", "add", "cli/v1", "notes.txt"]), "do not change any more");
    refused(plektaro(&lin_dir, &create), "there is a release cli/v1 already");
    assert!(ok(plektaro(&lin_dir, &["release", "list"])).starts_with("cli/v1\tpublished"));
    assert!(ok(plektaro(&lin_dir, &["release", "edit", "cli/v1", "--title", "Uno"])).contains("Uno"));
    refused(plektaro(&eve_dir, &["release", "edit", "cli/v1", "--title", "x"]), "this needs write");
    refused(plektaro(&lin_dir, &["release", "delete", "cli/v1"]), "--published");
    refused(plektaro(&lin_dir, &["release", "delete", "cli/v1", "--published"]), "this needs admin");
    ok(plektaro(&ada_dir, &["release", "delete", "cli/v1", "--published"]));
    assert_eq!(curl(&["-u", &as_eve, &short("tool-x86_64")]).0, "404");
    drop(server);
    let _ = std::fs::remove_dir_all(&root);
}
