// SPDX-License-Identifier: AGPL-3.0-or-later
//! Git LFS against a server: the real program, the real git and git-lfs – skipped where git-lfs is missing. With
//! `PLEKTARO_TEST_S3_URL` (and AWS_* in the environment) the objects are kept in S3, otherwise in the server's folder.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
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

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// git with a configuration of its own (`<root>/gitconfig`, where `git lfs install` writes), and `token` as the
/// password it is asked for.
fn git(root: &Path, dir: &Path, token: &str, args: &[&str]) -> Output {
    let helper = format!("!f() {{ echo username=x; echo password={token}; }}; f");
    Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org", "-c", "init.defaultBranch=main"])
        .args(["-c", "credential.helper=", "-c", &format!("credential.helper={helper}")])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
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

fn request(address: &str, method: &str, path: &str, token: &str, kind: &str, body: &[u8]) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("plektaro-lfs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn sha256(data: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn large_files_go_through_git_lfs() {
    let lfs = Command::new("git").args(["lfs", "version"]).output();
    if !lfs.is_ok_and(|output| output.status.success()) {
        eprintln!("skipped: git-lfs is not installed");
        return;
    }
    let root = scratch("push");
    let data = root.join("data");
    let account =
        |args: &[&str]| ok(Command::new(PLEKTARO).arg("account").arg("--data").arg(&data).args(args).output().unwrap());
    account(&["add", "ada"]);
    account(&["add", "lin"]);
    let ada = account(&["token", "ada", "--title", "test"]).trim().to_owned();
    let lin = account(&["token", "lin", "--title", "test"]).trim().to_owned();

    let s3 = std::env::var("PLEKTARO_TEST_S3_URL").ok();
    let mut child = Command::new(PLEKTARO)
        .args(["serve", "--port", "0", "--data"])
        .arg(&data)
        .args(s3.iter().flat_map(|url| ["--blobs", url.as_str()]))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let server = Server(child, line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned());
    let created =
        request(&server.1, "POST", "/api/v1/repos", &ada, "application/json", br#"{"owner":"ada","name":"model"}"#);
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    let url = format!("http://{}/ada/model.git", server.1);

    // Ada pushes a model of 3 MiB with Git LFS.
    ok(git(&root, &root, &ada, &["lfs", "install"]));
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&root, &work, &ada, &["init", "-q", "--object-format=sha256"]));
    ok(git(&root, &work, &ada, &["remote", "add", "origin", &url]));
    ok(git(&root, &work, &ada, &["lfs", "track", "*.bin"]));
    let model: Vec<u8> = (0..3u32 << 20).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(work.join("model.bin"), &model).unwrap();
    ok(git(&root, &work, &ada, &["add", ".gitattributes", "model.bin"]));
    ok(git(&root, &work, &ada, &["commit", "-q", "-m", "A model"]));
    let pushed = git(&root, &work, &ada, &["push", "-q", "origin", "main"]);
    assert!(pushed.status.success(), "{}", text(&pushed));
    assert!(!text(&pushed).contains("locking API"), "{}", text(&pushed));
    let oid = sha256(&model);
    let pointer = ok(git(&root, &work, &ada, &["cat-file", "-p", "HEAD:model.bin"]));
    assert!(pointer.contains(&format!("oid sha256:{oid}")), "{pointer}");
    if s3.is_none() {
        let kept = data.join(".plektaro/blobs/lfs/sha256").join(&oid[..2]).join(&oid);
        assert_eq!(std::fs::read(kept).unwrap(), model);
    }

    // A clone gets the model back – anyone may fetch, as with the repository.
    let clone = root.join("clone");
    let cloned = git(&root, &root, &lin, &["clone", "-q", &url, clone.to_str().unwrap()]);
    assert!(cloned.status.success(), "{}", text(&cloned));
    assert!(std::fs::read(clone.join("model.bin")).unwrap() == model, "the model differs");

    // Lin may not push to Ada's repository, nor fetch what it does not hold.
    let batch = |token: &str, operation: &str, oid: &str| {
        let body = format!(r#"{{"operation":"{operation}","objects":[{{"oid":"{oid}","size":5}}]}}"#);
        request(
            &server.1,
            "POST",
            "/ada/model.git/info/lfs/objects/batch",
            token,
            "application/vnd.git-lfs+json",
            body.as_bytes(),
        )
    };
    let other = sha256(b"hello");
    assert!(batch(&lin, "upload", &other).starts_with("HTTP/1.1 403"));
    let fetched = batch(&lin, "download", &other);
    assert!(fetched.starts_with("HTTP/1.1 200") && fetched.contains(r#""code":404"#), "{fetched}");
    let put = |token: &str, oid: &str, body: &[u8]| {
        let path = format!("/ada/model.git/info/lfs/objects/{oid}");
        request(&server.1, "PUT", &path, token, "application/octet-stream", body)
    };
    assert!(put(&lin, &other, b"hello").starts_with("HTTP/1.1 403"));
    // What is not what it claims is not kept, from Ada either.
    assert!(put(&ada, &other, b"hellO").starts_with("HTTP/1.1 422"));
    assert!(batch(&ada, "download", &other).contains(r#""code":404"#));
    assert!(put(&ada, &other, b"hello").starts_with("HTTP/1.1 200"));
    let answer = batch(&ada, "download", &other);
    assert!(answer.contains(r#""download""#), "{answer}");

    // Verified only what the store has, as large as announced – and only by who may push.
    let verify = |token: &str, oid: &str, size: u64| {
        let path = format!("/ada/model.git/info/lfs/objects/{oid}/verify");
        let body = format!(r#"{{"oid":"{oid}","size":{size}}}"#);
        request(&server.1, "POST", &path, token, "application/vnd.git-lfs+json", body.as_bytes())
    };
    let missing = sha256(b"never sent");
    assert!(verify(&ada, &missing, 10).starts_with("HTTP/1.1 404"));
    assert!(verify(&ada, &other, 6).starts_with("HTTP/1.1 422"));
    assert!(verify(&lin, &other, 5).starts_with("HTTP/1.1 403"));
    assert!(verify(&ada, &other, 5).starts_with("HTTP/1.1 200"));

    // To know what a file of another repository hashes to is not to have it: it is sent, and through the server.
    let lins =
        request(&server.1, "POST", "/api/v1/repos", &lin, "application/json", br#"{"owner":"lin","name":"mine"}"#);
    assert!(lins.starts_with("HTTP/1.1 201"), "{lins}");
    let of_lin = |method: &str, rest: &str, body: &[u8]| {
        let path = format!("/lin/mine.git/info/lfs/objects/{rest}");
        request(&server.1, method, &path, &lin, "application/vnd.git-lfs+json", body)
    };
    let body = format!(r#"{{"oid":"{other}","size":5}}"#);
    assert!(of_lin("POST", &format!("{other}/verify"), body.as_bytes()).starts_with("HTTP/1.1 422"));
    let ask = |operation: &str| {
        of_lin("POST", "batch", format!(r#"{{"operation":"{operation}","objects":[{body}]}}"#).as_bytes())
    };
    assert!(ask("download").contains(r#""code":404"#));
    let offered = ask("upload");
    assert!(offered.contains(r#""upload""#) && !offered.contains("X-Amz-Signature"), "{offered}");
    assert!(of_lin("PUT", &other, b"hello").starts_with("HTTP/1.1 200"));
    assert!(ask("download").contains(r#""download""#));

    // With S3, clients fetch and send directly, with signed links; the server records what they send once verified.
    let upload = batch(&ada, "upload", &missing);
    let download = batch(&ada, "download", &other);
    if s3.is_some() {
        assert!(upload.contains("X-Amz-Signature") && upload.contains("x-amz-checksum-sha256"), "{upload}");
        assert!(upload.contains(r#""verify""#), "{upload}");
        assert!(download.contains("X-Amz-Signature"), "{download}");
    } else {
        assert!(!upload.contains(r#""verify""#) && upload.contains(&server.1), "{upload}");
        assert!(download.contains(&server.1), "{download}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
