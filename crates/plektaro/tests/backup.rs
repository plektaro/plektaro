// SPDX-License-Identifier: AGPL-3.0-or-later
//! Backing up a running server and restoring it elsewhere: the real program, the real git. What comes back is the same
//! server – accounts, private repositories, the log of a work, large files, its key –, anything damaged is refused, and
//! a work whose log went on after the backup is brought up to date by who has it.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

use sha2::{Digest, Sha256};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");

fn plektaro(dir: &Path, args: &[&str]) -> Output {
    Command::new(PLEKTARO)
        .args(args)
        .current_dir(dir)
        .env_remove("PLEKTARO_KEY")
        .env_remove("PLEKTARO_BLOBS")
        .env_remove("PLEKTARO_DATABASE_URL")
        // The git it runs: without this machine's credential helper, which would keep the tests' tokens.
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn ok(output: Output) -> String {
    assert!(output.status.success(), "{}", text(&output));
    String::from_utf8(output.stdout).unwrap()
}

fn refused(output: Output, why: &str) {
    assert!(!output.status.success() && text(&output).contains(why), "expected {why:?}: {}", text(&output));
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
    serve_with(data, &[])
}

fn serve_with(data: &Path, more: &[&str]) -> Server {
    let mut child = Command::new(PLEKTARO)
        .args(["serve", "--port", "0", "--data"])
        .arg(data)
        .args(more)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let address = line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned();
    Server(child, address)
}

/// The status and the body of an answer.
fn request(address: &str, method: &str, path: &str, token: Option<&str>, kind: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    (status, answer.split_once("\r\n\r\n").map(|(_, body)| body.to_owned()).unwrap_or_default())
}

const JSON: &str = "application/json";
const OWN: &str = "a file of a release only\n";
const LARGE: &str = "a large file, as far as Git LFS is concerned\n";

fn oid() -> String {
    Sha256::digest(LARGE).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("plektaro-backup-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

/// The backups in a folder, the oldest first.
fn backups(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path());
    let mut found: Vec<_> = entries.filter(|p| p.is_dir()).collect();
    found.sort();
    found
}

/// A server with Ada, her public repository `notes` with a work in it (cloned in `work`), her private one `diary`
/// with a large file and a release, and an empty one. Her token.
fn furnish(root: &Path, data: &Path) -> (Server, String) {
    let data_arg = data.to_str().unwrap();
    ok(plektaro(root, &["account", "--data", data_arg, "add", "ada"]));
    let token = ok(plektaro(root, &["account", "--data", data_arg, "token", "ada"])).trim().to_owned();
    let server = serve(data);
    for body in [
        r#"{"owner":"ada","name":"notes"}"#,
        r#"{"owner":"ada","name":"diary","private":true}"#,
        r#"{"owner":"ada","name":"empty"}"#,
    ] {
        let made = request(&server.1, "POST", "/api/v1/repos", Some(&token), JSON, body);
        assert_eq!(made.0, 201, "{}", made.1);
    }
    let issue = r#"{"title":"Remember this","text":"in the database"}"#;
    let made = request(&server.1, "POST", "/api/v1/repos/ada/notes/issues", Some(&token), JSON, issue);
    assert_eq!(made.0, 201, "{}", made.1);
    let object = format!("/ada/diary.git/info/lfs/objects/{}", oid());
    let put = request(&server.1, "PUT", &object, Some(&token), "application/octet-stream", LARGE);
    assert_eq!(put.0, 200, "{}", put.1);

    let key = root.join("ada.key");
    let key = key.to_str().unwrap();
    ok(plektaro(root, &["key", "new", "--key", key]));
    let rules = root.join("rules.json");
    std::fs::write(
        &rules,
        r#"{"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"]},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "maintainers"}}]}"#,
    )
    .unwrap();
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &["init", "-q", "--object-format=sha256"]));
    ok(git(&work, &["remote", "add", "origin", &url(&server, &token, "notes")]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]));
    let rules = rules.to_str().unwrap();
    ok(plektaro(&work, &["init", "--key", key, "--name", "notes", "--handle", "ada", "--rules", rules]));
    let public = ok(plektaro(root, &["server-key", "--data", data_arg]));
    let public = public.lines().find_map(|l| l.strip_prefix("public ")).unwrap();
    let server_key = format!(r#"{{"kind":"key_added","handle":"work","device":"server","public":"{public}"}}"#);
    ok(plektaro(&work, &["sign", "--key", key, &server_key]));
    ok(git(&work, &["push", "-q", "origin", "main", "refs/plektaro/log:refs/plektaro/log"]));
    ok(git(&work, &["push", "-q", &url(&server, &token, "diary"), "main", "main:refs/tags/v1"]));
    // A release with two files, one of them the same as the large file.
    let files = root.join("files");
    std::fs::create_dir(&files).unwrap();
    std::fs::write(files.join("same"), LARGE).unwrap();
    std::fs::write(files.join("own"), OWN).unwrap();
    ok(git(&files, &["init", "-q", "--object-format=sha256"]));
    ok(git(&files, &["remote", "add", "origin", &url(&server, &token, "diary")]));
    ok(plektaro(&files, &["release", "create", "v1", "--file", "same", "--file", "own"]));
    (server, token)
}

fn url(server: &Server, token: &str, name: &str) -> String {
    format!("http://ada:{token}@{}/ada/{name}.git", server.1)
}

/// Every reference of a repository of a server's folder, and its HEAD.
fn references(data: &Path, name: &str) -> String {
    let repo = data.join("ada").join(format!("{name}.git"));
    ok(git(&repo, &["for-each-ref", "--format=%(objectname) %(refname)"])) + &ok(git(&repo, &["symbolic-ref", "HEAD"]))
}

#[test]
fn a_running_server_comes_back_elsewhere() {
    let root = scratch("whole");
    let (data, to, again) = (root.join("data"), root.join("backups"), root.join("again"));
    let (data_arg, to_arg, again_arg) = (data.to_str().unwrap(), to.to_str().unwrap(), again.to_str().unwrap());
    let (server, token) = furnish(&root, &data);
    let work = root.join("work");
    let before = ["notes", "diary", "empty"].map(|name| references(&data, name));

    // While it runs, and while Ada pushes on: whatever moment a repository is taken at, it is whole.
    let said = std::thread::scope(|scope| {
        let pushing = scope.spawn(|| {
            for number in 0..5 {
                ok(git(&work, &["push", "-q", "origin", &format!("HEAD:refs/heads/topic-{number}")]));
            }
        });
        let said = ok(plektaro(&root, &["backup", "--data", data_arg, "--to", to_arg]));
        pushing.join().unwrap();
        said
    });
    assert!(said.contains("3 repositories, 2 large files"), "{said}");
    let backup = backups(&to).pop().unwrap();
    let backup_arg = backup.to_str().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&backup), 0o700);
        for file in ["server.key", "secrets.key", "plektaro.sqlite", "backup.json"] {
            assert_eq!(mode(&backup.join(file)), 0o600, "{file}");
        }
    }
    let address = server.1.clone();
    drop(server);
    assert!(TcpStream::connect(&address).is_err());

    let said = ok(plektaro(&root, &["restore", backup_arg, "--data", again_arg]));
    assert!(said.contains("3 repositories, 2 large files"), "{said}");
    // The hooks are there before the server ever starts: sshd may let someone push first.
    assert!(again.join("ada/notes.git/hooks/pre-receive").is_file());
    for (name, before) in ["notes", "diary", "empty"].into_iter().zip(&before) {
        let after = references(&again, name);
        // The log moved with the pushes; everything else that was there is as it was.
        for line in before.lines().filter(|line| !line.ends_with("refs/plektaro/log")) {
            assert!(after.lines().any(|l| l == line), "{name} lacks {line}: {after}");
        }
        ok(git(&again.join("ada").join(format!("{name}.git")), &["fsck", "--full", "--strict"]));
    }
    let key = |data: &str| ok(plektaro(&root, &["server-key", "--data", data]));
    assert_eq!(key(data_arg), key(again_arg));

    let server = serve(&again);
    let get = |path: &str, token: Option<&str>| request(&server.1, "GET", path, token, JSON, "");
    assert_eq!(get("/api/v1/repos/ada/notes", None).0, 200);
    // What was private is private.
    assert_eq!(get("/api/v1/repos/ada/diary/refs", None).0, 404);
    assert_eq!(get("/api/v1/repos/ada/diary/refs", Some(&token)).0, 200);
    assert!(get("/api/v1/repos/ada/notes/issues", None).1.contains("Remember this"));
    let object = format!("/ada/diary.git/info/lfs/objects/{}", oid());
    assert_eq!(get(&object, Some(&token)), (200, LARGE.to_owned()));
    for (file, content) in [("same", LARGE), ("own", OWN)] {
        let path = format!("/ada/diary/releases/download/v1/{file}");
        assert_eq!(get(&path, Some(&token)), (200, content.to_owned()));
        assert_eq!(get(&path, None).0, 401);
    }
    let mirror = root.join("mirror.git");
    ok(git(&root, &["clone", "-q", "--mirror", &url(&server, &token, "notes"), mirror.to_str().unwrap()]));
    assert!(ok(plektaro(&mirror, &["verify", "log"])).contains("\nvalid\n"));
    // And it goes on: the next push is checked and signed as before.
    ok(git(&work, &["remote", "set-url", "origin", &url(&server, &token, "notes")]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "Second"]));
    let pushed = git(&work, &["push", "origin", "main"]);
    assert!(
        pushed.status.success() && text(&pushed).contains("signed the move of refs/heads/main"),
        "{}",
        text(&pushed)
    );
    drop(server);
    let _ = std::fs::remove_dir_all(&root);
}

/// The log went on after the backup, signed by the same server key. Pushing the newer log first makes the work whole
/// again; that is what docs/server.md tells the operator to do.
#[test]
fn a_log_newer_than_the_backup_is_pushed_back() {
    let root = scratch("older");
    let (data, to, again) = (root.join("data"), root.join("backups"), root.join("again"));
    let (server, token) = furnish(&root, &data);
    let work = root.join("work");
    ok(plektaro(&root, &["backup", "--data", data.to_str().unwrap(), "--to", to.to_str().unwrap()]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "After the backup"]));
    ok(git(&work, &["push", "-q", "origin", "main"]));
    ok(plektaro(&work, &["log", "pull"]));
    drop(server);

    let backup = backups(&to).pop().unwrap();
    ok(plektaro(&root, &["restore", backup.to_str().unwrap(), "--data", again.to_str().unwrap()]));
    let server = serve(&again);
    ok(git(&work, &["remote", "set-url", "origin", &url(&server, &token, "notes")]));
    // Ada's device sees that the server lost something.
    refused(plektaro(&work, &["log", "pull"]), "withheld or rolled back");
    ok(git(&work, &["push", "-q", "origin", "main", "refs/plektaro/log:refs/plektaro/log"]));
    ok(plektaro(&work, &["log", "pull"]));
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "And on"]));
    ok(git(&work, &["push", "-q", "origin", "main"]));
    let mirror = root.join("mirror.git");
    ok(git(&root, &["clone", "-q", "--mirror", &url(&server, &token, "notes"), mirror.to_str().unwrap()]));
    for what in [&["verify", "log"][..], &["verify", "ref", "refs/heads/main"]] {
        let said = ok(plektaro(&mirror, what));
        assert!(said.contains("\nvalid\n"), "{said}");
    }
    drop(server);
    let _ = std::fs::remove_dir_all(&root);
}

/// A backup that fails or never runs is told by the server that misses it.
#[test]
fn a_server_says_that_its_backup_is_missing() {
    let root = scratch("watched");
    let (data, to) = (root.join("data"), root.join("backups"));
    let (data_arg, to_arg) = (data.to_str().unwrap(), to.to_str().unwrap());
    let unwatched = serve(&data);
    let ask = |server: &Server, path: &str| request(&server.1, "GET", path, None, JSON, "");
    assert_eq!(ask(&unwatched, "/api/v1/backup").0, 404);
    assert!(!ask(&unwatched, "/api/v1/server").1.contains("backup_problem"));
    drop(unwatched);

    let server = serve_with(&data, &["--backup-within", "36", "--backup-copies"]);
    let says = |status: u16, what: &str| {
        let (found, body) = ask(&server, "/api/v1/backup");
        assert!(found == status && body.contains(what), "{what:?}: {found} {body}");
        let view = ask(&server, "/api/v1/server").1;
        assert!(view.contains("backup_problem") == !what.is_empty() && view.contains(what), "{what:?}: {view}");
        // It serves all the same.
        assert_eq!(ask(&server, "/api/v1/ready").0, 204);
    };
    says(503, "this server has no backup yet");
    refused(plektaro(&root, &["backup-copied", "--data", data_arg]), "no backup that could be copied");
    // One that fails changes nothing.
    std::fs::write(&to, "a file where the folder should be").unwrap();
    assert!(!plektaro(&root, &["backup", "--data", data_arg, "--to", to_arg]).status.success());
    says(503, "this server has no backup yet");
    std::fs::remove_file(&to).unwrap();
    ok(plektaro(&root, &["backup", "--data", data_arg, "--to", to_arg]));
    says(503, "no backup of this server is on another machine yet");
    ok(plektaro(&root, &["backup-copied", "--data", data_arg]));
    says(204, "");
    let old = "2026-01-01T00:00:00Z";
    std::fs::write(data.join(".plektaro/backup-made"), old).unwrap();
    says(503, "no backup for more than 36 hours");
    drop(server);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn nothing_damaged_or_half_done_passes() {
    let root = scratch("damaged");
    let (data, to, again) = (root.join("data"), root.join("backups"), root.join("again"));
    let (data_arg, to_arg, again_arg) = (data.to_str().unwrap(), to.to_str().unwrap(), again.to_str().unwrap());
    let (server, _) = furnish(&root, &data);
    drop(server);
    let back_up = |more: &[&str]| plektaro(&root, &[&["backup", "--data", data_arg, "--to", to_arg], more].concat());

    // Not into the server's own folder, not of a folder that is no server's, not with PostgreSQL.
    let inside = data.join("backups");
    refused(plektaro(&root, &["backup", "--data", data_arg, "--to", inside.to_str().unwrap()]), "is lost with it");
    let _ = std::fs::remove_dir_all(&inside);
    refused(plektaro(&root, &["backup", "--data", to_arg, "--to", again_arg]), "no server's folder");
    refused(back_up(&["--database", "postgres://localhost/x"]), "only servers with SQLite");

    // A repository the database does not know would come back public: it is left out, and said so.
    ok(git(&root, &["clone", "-q", "--bare", "work", data.join("ada/stray.git").to_str().unwrap()]));
    let done = back_up(&[]);
    assert!(done.status.success() && text(&done).contains("ada/stray is not in the backup"), "{}", text(&done));
    let backup = backups(&to).pop().unwrap();
    let backup_arg = backup.to_str().unwrap();
    let restore = || plektaro(&root, &["restore", backup_arg, "--data", again_arg]);

    // One byte changed in any file: refused, and nothing is left behind.
    let object = format!("objects/{}/{}", &oid()[..2], oid());
    let bundle = "repositories/ada/diary.bundle";
    for file in ["plektaro.sqlite", "server.key", "secrets.key", bundle, &object] {
        let file = backup.join(file);
        let whole = std::fs::read(&file).unwrap();
        let mut damaged = whole.clone();
        let middle = damaged.len() / 2;
        damaged[middle] ^= 1;
        std::fs::write(&file, damaged).unwrap();
        refused(restore(), "is damaged");
        assert_eq!(std::fs::read_dir(&again).unwrap().count(), 0, "{}", file.display());
        std::fs::write(&file, whole).unwrap();
    }
    // A file missing; no manifest, as in a backup that was not finished.
    for (file, why) in [(bundle, "diary.bundle"), ("backup.json", "is no backup, or not a whole one")] {
        std::fs::rename(backup.join(file), root.join("aside")).unwrap();
        refused(restore(), why);
        std::fs::rename(root.join("aside"), backup.join(file)).unwrap();
    }

    ok(restore());
    assert!(!again.join("ada/stray.git").exists());
    refused(restore(), "is not empty");
    // Killed in the middle of a restore, the folder is no server's.
    std::fs::write(again.join(".plektaro/restoring"), "").unwrap();
    refused(plektaro(&root, &["serve", "--port", "0", "--data", again_arg]), "only half restored");
    refused(plektaro(&root, &["account", "--data", again_arg, "list"]), "only half restored");

    // A large file the server lost makes no backup, unless they are in S3; nothing unfinished stays.
    let mut releases = std::fs::read_dir(data.join(".plektaro/blobs/releases")).unwrap().map(|e| e.unwrap().path());
    // Beside each release's folder, named by its id, the store has some of its own.
    let release = releases.find(|p| p.join("sha256").is_dir()).unwrap();
    let in_store = |store: PathBuf| store.join("sha256").join(&oid()[..2]).join(oid());
    let of_release = in_store(release);
    std::fs::rename(&of_release, root.join("aside")).unwrap();
    // A backup is named by its second.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    refused(back_up(&[]), "is not in the server's folder");
    std::fs::rename(root.join("aside"), &of_release).unwrap();
    let kept = in_store(data.join(".plektaro/blobs/lfs"));
    std::fs::rename(&kept, root.join("aside")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    refused(back_up(&[]), "is not in the server's folder");
    assert_eq!(backups(&to).len(), 1);
    let said = ok(back_up(&["--blobs", "s3://plektaro"]));
    assert!(said.contains("the large files stay in S3"), "{said}");
    std::fs::rename(root.join("aside"), &kept).unwrap();

    // Only the newest stay, and only backups go.
    std::fs::create_dir(to.join("plektaro-notes")).unwrap();
    std::fs::create_dir(to.join("plektaro-20200101T000000Z.partial")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    ok(back_up(&["--keep", "2"]));
    let left = backups(&to);
    assert_eq!(left.len(), 3, "{left:?}");
    assert!(!left.contains(&backup) && left.contains(&to.join("plektaro-notes")), "{left:?}");
    let _ = std::fs::remove_dir_all(&root);
}
