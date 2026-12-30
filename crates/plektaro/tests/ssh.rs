// SPDX-License-Identifier: AGPL-3.0-or-later
//! Git over SSH, as sshd runs plektaro: `ssh keys` answers AuthorizedKeysCommand, the key may only run `ssh serve`.
//! Once with a script that does what sshd does with that answer, and once with a real sshd, which runs without root
//! as long as people log in as the user it runs as; without an sshd on the machine, that part is left out.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");

/// What sshd does: asks `ssh keys` about the client's key, and runs the command it may run with what it asked for.
const SSHD: &str = r#"#!/bin/sh
for asked; do :; done
line=$("$PLEKTARO" ssh --data "$DATA" keys $(cut -d' ' -f1-2 "$KEY")) || exit 255
[ -n "$line" ] || { echo "Permission denied (publickey)." >&2; exit 255; }
command=${line#command=\"}
command=${command%%\",restrict *}
SSH_ORIGINAL_COMMAND=$asked exec sh -c "$command"
"#;

fn run(dir: &Path, program: &str, args: &[&str], env: &[(&str, &Path)]) -> Output {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn ok(output: Output) -> String {
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    String::from_utf8(output.stdout).unwrap()
}

fn refused(output: Output, why: &str) {
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success() && text.contains(why), "expected {why:?}: {text}");
}

struct Server(Child, String);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn post(address: &str, path: &str, token: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

/// Where systems keep sshd. It wants to be started by its absolute path.
const SSHDS: [&str; 2] = ["/usr/sbin/sshd", "/run/current-system/sw/bin/sshd"];

/// A real sshd on a free port of this machine, set up as docs/server.md says, and the client's configuration that finds
/// it as `code.test`.
fn real_sshd(root: &Path, data: &Path, sshd: &str, user: &str) -> (Server, PathBuf) {
    let host_key = root.join("host");
    ok(run(root, "ssh-keygen", &["-q", "-t", "ed25519", "-N", "", "-f", host_key.to_str().unwrap()], &[]));
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    // `env` stands for the program installed as root's, which sshd insists on; PATH is where the server finds git.
    let config = format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {host}\nPidFile none\nPasswordAuthentication no\n\
         KbdInteractiveAuthentication no\nAuthorizedKeysFile none\n\
         AuthorizedKeysCommand /usr/bin/env {PLEKTARO} ssh --data {data} keys %t %k\n\
         AuthorizedKeysCommandUser {user}\nAcceptEnv GIT_PROTOCOL\nSetEnv PATH={path}\nDisableForwarding yes\n\
         PermitTTY no\n",
        host = host_key.display(),
        data = data.display(),
        path = std::env::var("PATH").unwrap(),
    );
    let file = root.join("sshd_config");
    std::fs::write(&file, config).unwrap();
    let log = std::fs::File::create(root.join("sshd.log")).unwrap();
    let child = Command::new(sshd).args(["-D", "-e", "-f"]).arg(&file).stderr(log).spawn().unwrap();
    let server = Server(child, format!("127.0.0.1:{port}"));
    let up = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        TcpStream::connect(&server.1).is_ok()
    });
    assert!(up, "sshd did not start: {}", std::fs::read_to_string(root.join("sshd.log")).unwrap());
    let client = root.join("ssh_config");
    let config = format!(
        "Host code.test\n  HostName 127.0.0.1\n  Port {port}\n  StrictHostKeyChecking no\n  \
         UserKnownHostsFile /dev/null\n  IdentitiesOnly yes\n  IdentityAgent none\n  BatchMode yes\n  LogLevel ERROR\n",
    );
    std::fs::write(&client, config).unwrap();
    (server, client)
}

#[test]
fn git_over_ssh_as_sshd_runs_it() {
    git_over_ssh("played", None);
}

#[test]
fn git_over_ssh_through_a_real_sshd() {
    // Nor on NixOS: `/usr/bin/env` is in the Nix store there, whose folder a group may write to, which sshd refuses.
    let nixos = std::fs::canonicalize("/usr/bin/env").is_ok_and(|env| env.starts_with("/nix/store"));
    match SSHDS.into_iter().find(|sshd| !nixos && Path::new(sshd).exists()) {
        Some(sshd) => git_over_ssh("real", Some(sshd)),
        None => eprintln!("no sshd here that can be used: left out"),
    }
}

fn git_over_ssh(name: &str, real: Option<&str>) {
    let root = std::env::temp_dir().join(format!("plektaro-ssh-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let data = root.join("data");
    let data_arg = data.to_str().unwrap();

    // Ada and Lin, each with a key; Ada's repository, made through the API with her token.
    let key = |who: &str| -> PathBuf {
        let file = root.join(who);
        ok(run(&root, "ssh-keygen", &["-q", "-t", "ed25519", "-N", "", "-C", who, "-f", file.to_str().unwrap()], &[]));
        root.join(format!("{who}.pub"))
    };
    let (ada_key, lin_key, eve_key) = (key("ada"), key("lin"), key("eve"));
    for (who, file) in [("ada", &ada_key), ("lin", &lin_key)] {
        ok(run(&root, PLEKTARO, &["account", "--data", data_arg, "add", who], &[]));
        let added = ok(run(&root, PLEKTARO, &["account", "--data", data_arg, "key", who, file.to_str().unwrap()], &[]));
        assert!(added.starts_with("key SHA256:"), "{added}");
    }
    let token = ok(run(&root, PLEKTARO, &["account", "--data", data_arg, "token", "ada"], &[])).trim().to_owned();
    let mut child = Command::new(PLEKTARO)
        .args(["serve", "--port", "0", "--data", data_arg])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let server = Server(child, line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned());
    let made = post(&server.1, "/api/v1/repos", &token, r#"{"owner":"ada","name":"notes"}"#);
    assert!(made.starts_with("HTTP/1.1 201"), "{made}");
    let made = post(&server.1, "/api/v1/repos", &token, r#"{"owner":"ada","name":"diary","private":true}"#);
    assert!(made.starts_with("HTTP/1.1 201"), "{made}");
    drop(server);

    // What sshd is told: the key may run `ssh serve` for its account, nothing else.
    let ada_public = std::fs::read_to_string(&ada_key).unwrap();
    let mut parts = ada_public.split_whitespace();
    let (kind, encoded) = (parts.next().unwrap(), parts.next().unwrap());
    let line = ok(run(&root, PLEKTARO, &["ssh", "--data", data_arg, "keys", kind, encoded], &[]));
    assert!(
        line.starts_with("command=\"'")
            && line.contains("ssh serve --data '")
            && line.contains("--account ada\",restrict ssh-ed25519 "),
        "{line}"
    );
    let eve_public = std::fs::read_to_string(&eve_key).unwrap();
    let mut parts = eve_public.split_whitespace();
    assert_eq!(
        ok(run(
            &root,
            PLEKTARO,
            &["ssh", "--data", data_arg, "keys", parts.next().unwrap(), parts.next().unwrap()],
            &[]
        )),
        ""
    );

    let sshd = root.join("sshd");
    std::fs::write(&sshd, SSHD).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sshd, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let user = match real {
        Some(_) => ok(run(&root, "id", &["-un"], &[])).trim().to_owned(),
        None => "git".to_owned(),
    };
    let real = real.map(|sshd| real_sshd(&root, &data, sshd, &user));
    let scp = |repo: &str| format!("{user}@code.test:{repo}");
    let notes = format!("ssh://{user}@code.test/ada/notes.git");
    let as_ = |key: &Path| -> Vec<(&'static str, PathBuf)> {
        let ssh = match &real {
            Some((_, config)) => format!("ssh -F {} -i {}", config.display(), key.with_extension("").display()).into(),
            None => sshd.clone(),
        };
        vec![
            ("GIT_SSH_COMMAND", ssh),
            ("GIT_SSH_VARIANT", PathBuf::from("ssh")),
            ("PLEKTARO", PathBuf::from(PLEKTARO)),
            ("DATA", data.clone()),
            ("KEY", key.to_owned()),
        ]
    };
    let git = |dir: &Path, key: &Path, args: &[&str]| {
        let env = as_(key);
        let env: Vec<(&str, &Path)> = env.iter().map(|(n, v)| (*n, v.as_path())).collect();
        run(dir, "git", &[&["-c", "user.name=Test", "-c", "user.email=test@example.org"][..], args].concat(), &env)
    };

    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    ok(git(&work, &ada_key, &["init", "-q", "--object-format=sha256", "-b", "main"]));
    ok(git(&work, &ada_key, &["commit", "-q", "--allow-empty", "-m", "First"]));
    // Ada pushes over SSH (URL and scp-like form), Lin may not, Eve's key is unknown.
    ok(git(&work, &ada_key, &["push", "-q", &notes, "main"]));
    refused(git(&work, &lin_key, &["push", &notes, "main:other"]), "this needs the permission write on ada/notes");
    // A private repository is not there for Lin.
    refused(git(&root, &lin_key, &["clone", "-q", &scp("ada/diary"), "diary"]), "no repository ada/diary");
    ok(git(&root, &ada_key, &["clone", "-q", &scp("ada/diary"), "diary"]));
    refused(git(&work, &eve_key, &["push", &scp("ada/notes.git"), "main:other"]), "Permission denied");
    // Everyone with an account reads, with protocol v2 (GIT_PROTOCOL, as with AcceptEnv) and v0.
    for (version, dir) in [("2", "clone-v2"), ("0", "clone-v0")] {
        let protocol = format!("protocol.version={version}");
        ok(git(&root, &lin_key, &["-c", &protocol, "clone", "-q", &scp("ada/notes"), dir]));
        assert_eq!(
            ok(git(&root.join(dir), &lin_key, &["rev-parse", "HEAD"])),
            ok(git(&work, &ada_key, &["rev-parse", "HEAD"]))
        );
    }
    // Nothing but git's two services.
    let shell = Command::new(PLEKTARO)
        .args(["ssh", "--data", data_arg, "serve", "--account", "ada"])
        .env("SSH_ORIGINAL_COMMAND", "sh -c id")
        .output()
        .unwrap();
    refused(shell, "only git upload-pack and git receive-pack");
    if let Some((_, config)) = &real {
        let ssh = |more: &[&str]| {
            let (config, key) = (config.to_str().unwrap(), root.join("ada"));
            let host = format!("{user}@code.test");
            let base = ["-F", config, "-i", key.to_str().unwrap(), "-o", "ExitOnForwardFailure=yes"];
            run(&root, "ssh", &[&base[..], &more[..more.len() - 1], &[&host], &more[more.len() - 1..]].concat(), &[])
        };
        refused(ssh(&["id"]), "only git upload-pack and git receive-pack");
        refused(ssh(&["-R", "0:127.0.0.1:1", "id"]), "forward");
    }
}
