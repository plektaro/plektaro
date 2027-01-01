// SPDX-License-Identifier: AGPL-3.0-or-later
//! Jobs from a push to their end (RFC 0002): the real server, the real git and the real runner, which gets the secrets
//! of an environment only once the deployment is approved. With `PLEKTARO_TEST_DATABASE_URL` against PostgreSQL,
//! otherwise against SQLite in the folder.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const PLEKTARO: &str = env!("CARGO_BIN_EXE_plektaro");
const SECRET: &str = "s3cret-of-production";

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

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn ok(output: Output) -> String {
    assert!(output.status.success(), "{}", text(&output));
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

/// A program of the test, ended when dropped.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Everything one test needs: a server, two people – the first owns the repository `notes` –, and a work whose
/// environment `production` takes commits of `main` that one of them approves, but not who pushed.
struct World {
    root: PathBuf,
    address: String,
    people: [Person; 2],
    _server: Running,
}

struct Person {
    handle: String,
    token: String,
    seed: String,
}

impl World {
    fn new(name: &str) -> World {
        Self::with(name, json!({"push": {"group": "maintainers"}}))
    }

    /// One whose main is protected as `main` says.
    fn with(name: &str, main: Value) -> World {
        Self::serving(name, main, &[])
    }

    /// The same, with more options for the server.
    fn serving(name: &str, mut main: Value, more: &[&str]) -> World {
        main["refs"] = json!("refs/heads/main");
        let root = std::env::temp_dir().join(format!("plektaro-jobs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let data = root.join("data");
        let data_arg = data.to_str().unwrap();
        // A PostgreSQL database outlives the test, and the tests share it, so the handles are new ones.
        let database = std::env::var("PLEKTARO_TEST_DATABASE_URL").ok();
        let database: Vec<&str> = database.iter().flat_map(|url| ["--database", url]).collect();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let people = [("ada", "44"), ("lin", "55")].map(|(handle, seed)| {
            let handle = format!("{handle}-{name}-{nanos}");
            let account = |args: &[&str]| {
                ok(plektaro(&root, &[&["account", "--data", data_arg], &database[..], args].concat())).trim().to_owned()
            };
            account(&["add", &handle]);
            Person { token: account(&["token", &handle]), handle, seed: seed.repeat(32) }
        });
        let mut server = Command::new(PLEKTARO)
            .args(["serve", "--port", "0", "--data", data_arg])
            .args(&database)
            .args(more)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(server.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let address = line.split("http://").nth(1).unwrap().split(' ').next().unwrap().to_owned();
        let world = World { root, address, people, _server: Running(server) };
        let [ada, lin] = &world.people;
        world.expect(201, "POST", "/repos", Some(ada), json!({"owner": ada.handle, "name": "notes"}));

        let key = world.path("ada.key");
        std::fs::write(&key, format!("{}\n", ada.seed)).unwrap();
        let rules = json!({"rules": {"group": "maintainers"}, "members": {"group": "maintainers"},
            "groups": {"maintainers": [ada.handle], "ops": [ada.handle, lin.handle]},
            "protect": [main],
            "environment": [{"name": "production", "commits": "refs/heads/main",
                             "approvals": {"group": "ops", "threshold": 1}, "valid_for": "PT1H"}]});
        std::fs::write(world.path("rules.json"), rules.to_string()).unwrap();
        let work = world.path("work");
        std::fs::create_dir(&work).unwrap();
        let url = format!("http://x:{}@{}/{}/notes.git", ada.token, world.address, ada.handle);
        ok(git(&work, &["init", "-q", "--object-format=sha256"]));
        ok(git(&work, &["remote", "add", "origin", &url]));
        let (key, rules) = (key.to_str().unwrap().to_owned(), world.path("rules.json"));
        let init =
            ["init", "--key", &key, "--name", "notes", "--handle", &ada.handle, "--rules", rules.to_str().unwrap()];
        ok(plektaro(&work, &init));
        let server_key = ok(plektaro(&world.root, &["server-key", "--data", data_arg]));
        let server_key = server_key.lines().find_map(|l| l.strip_prefix("public ")).unwrap();
        let device = plektaro_wasm::device(json!({"seed": lin.seed}).to_string().as_bytes()).unwrap();
        let device: Value = serde_json::from_str(&device).unwrap();
        for event in [
            json!({"kind": "person", "handle": lin.handle}),
            json!({"kind": "key_added", "handle": "work", "device": "server", "public": server_key}),
            json!({"kind": "key_added", "handle": lin.handle, "device": "browser", "public": device["public"]}),
        ] {
            ok(plektaro(&work, &["sign", "--key", &key, &event.to_string()]));
        }
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The status and the body of an answer of the API.
    fn ask(&self, method: &str, path: &str, who: Option<&Person>, body: Value) -> (u16, Value) {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        let auth = who.map(|p| format!("Authorization: Bearer {}\r\n", p.token)).unwrap_or_default();
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let head = format!(
            "{method} /api/v1{path} HTTP/1.1\r\nHost: {}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.address,
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap_or(Value::Null))
    }

    fn expect(&self, status: u16, method: &str, path: &str, who: Option<&Person>, body: Value) -> Value {
        let (got, answer) = self.ask(method, path, who, body);
        assert_eq!(got, status, "{method} {path}: {answer}");
        answer
    }

    /// The path of the repository in the API.
    fn repo(&self, rest: &str) -> String {
        format!("/repos/{}/notes{rest}", self.people[0].handle)
    }

    /// Commits `.plektaro/ci.toml` and pushes main with the log; what git said.
    fn push(&self, file: &str) -> String {
        let work = self.path("work");
        std::fs::create_dir_all(work.join(".plektaro")).unwrap();
        std::fs::write(work.join(".plektaro/ci.toml"), file).unwrap();
        ok(git(&work, &["add", "."]));
        ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "Jobs"]));
        if git(&work, &["ls-remote", "--exit-code", "origin", "refs/plektaro/log"]).status.success() {
            ok(plektaro(&work, &["log", "pull"]));
        }
        let pushed = git(&work, &["push", "origin", "main", "refs/plektaro/log:refs/plektaro/log"]);
        assert!(pushed.status.success(), "{}", text(&pushed));
        text(&pushed)
    }

    /// The job `title` of a run, once it is in `state`.
    fn until(&self, run: i64, title: &str, state: &str) -> Value {
        let started = Instant::now();
        loop {
            let view = self.expect(200, "GET", &self.repo(&format!("/runs/{run}")), None, Value::Null);
            let job = view["jobs"].as_array().unwrap().iter().find(|job| job["title"] == title);
            let job = job.unwrap_or_else(|| panic!("no job {title}: {view}")).clone();
            if job["state"] == state {
                return job;
            }
            let over = ["done", "failed", "cancelled", "skipped"].iter().any(|over| job["state"] == *over);
            assert!(!over && started.elapsed() < Duration::from_secs(40), "not {state}: {view}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn log(&self, run: i64, title: &str) -> String {
        let lines = self.expect(200, "GET", &self.repo(&format!("/runs/{run}/jobs/{title}/log")), None, Value::Null);
        let lines = lines.as_array().unwrap().iter().map(|line| line["text"].as_str().unwrap().to_owned());
        lines.collect::<Vec<_>>().join("\n")
    }

    /// `payload` as a record signed in `who`'s browser by the web app.
    fn record(&self, who: &Person, payload: Value) -> Value {
        let work = self.expect(200, "GET", &self.repo("/work"), Some(who), Value::Null);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let request = json!({"seed": who.seed, "records": work["records"], "now": now, "payload": payload});
        let signed: Value =
            serde_json::from_str(&plektaro_wasm::sign(request.to_string().as_bytes()).unwrap()).unwrap();
        signed["record"].clone()
    }

    /// Signs `payload` and sends it to `path` below the deployments.
    fn sign(&self, who: &Person, path: &str, payload: Value) -> (u16, Value) {
        let record = self.record(who, payload);
        self.ask("POST", &self.repo(&format!("/deployments/{path}")), Some(who), json!({"record": record}))
    }

    fn approve(&self, who: &Person, request: &str) -> (u16, Value) {
        self.sign(who, &format!("{request}/approvals"), json!({"kind": "approval", "request": request}))
    }

    /// The state of a deployment, and who asked for it.
    fn deployment(&self, request: &str) -> (String, String) {
        let all = self.expect(200, "GET", &self.repo("/deployments"), None, Value::Null);
        let found = all["deployments"].as_array().unwrap().iter().find(|d| d["id"] == request).unwrap().clone();
        (found["state"].as_str().unwrap().into(), found["requester"].as_str().unwrap().into())
    }

    /// A token for runners of the first person's repositories.
    fn runner_token(&self, deployments: bool) -> String {
        let ada = &self.people[0];
        let body = json!({"title": "here", "deployments": deployments});
        let made = self.expect(201, "POST", &format!("/owners/{}/runners", ada.handle), Some(ada), body);
        made["token"].as_str().unwrap().to_owned()
    }

    fn runner(&self, token: &str) -> Running {
        self.runner_with(token, &[])
    }

    fn runner_with(&self, token: &str, more: &[&str]) -> Running {
        let child = Command::new(PLEKTARO)
            .args(["runner", "--server", &format!("http://{}", self.address), "--work-dir", "runner"])
            // As it may be given: the jobs get whole paths all the same.
            .current_dir(self.path(""))
            .args(more)
            .env("PLEKTARO_RUNNER_TOKEN", token)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Running(child)
    }
}

/// A job that tests and one that deploys: it leaves what it got in `out`, and prints it.
fn file(out: &Path) -> String {
    format!(
        r#"
[job.test]
run = """
echo "tests of $PLEKTARO_REPOSITORY"
test -f .plektaro/ci.toml
test -z "$DEPLOY_KEY"
git push -q origin HEAD:refs/heads/by-a-job || echo "a job cannot push"
"""

[job.deploy]
refs = ["refs/heads/main"]
needs = ["test"]
environment = "production"
secrets = ["DEPLOY_KEY"]
run = """
echo "deploying with $DEPLOY_KEY"
printf '%s\\n%s\\n' "$DEPLOY_KEY" "$GIT_CONFIG_VALUE_0" >> '{}'
"""
"#,
        out.display()
    )
}

/// Every job can read the token of its runner: once there is a token for deployments alone, no other runner gets them.
#[test]
fn deployments_stay_apart_once_a_runner_is_for_them_alone() {
    let world = World::new("apart");
    let [ada, _] = &world.people;
    let (all, alone) = (world.runner_token(false), world.runner_token(true));
    let out = world.path("out");
    world.push(&file(&out));
    world.expect(204, "PUT", &world.repo("/secrets/production/DEPLOY_KEY"), Some(ada), json!({"value": SECRET}));
    let _all = world.runner(&all);
    world.until(1, "test", "done");
    let request = loop {
        if let Some(request) = world.until(1, "deploy", "waiting")["request"].as_str() {
            break request.to_owned();
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(world.approve(&world.people[1], &request).0, 201);
    world.until(1, "deploy", "ready");
    std::thread::sleep(Duration::from_secs(3));
    assert!(!out.exists(), "another runner got it");
    world.until(1, "deploy", "ready");
    let _alone = world.runner(&alone);
    world.until(1, "deploy", "done");
    assert!(std::fs::read_to_string(&out).unwrap().contains(SECRET));
}

/// Approved before there was such a token, a deployment that still waits is for its runner alone all the same; and it does
/// not wait for ever once the token is gone.
#[test]
fn deployments_that_wait_follow_the_tokens() {
    let world = World::new("follow");
    let [ada, lin] = &world.people;
    let out = world.path("out");
    world.push(&format!(
        "[job.deploy]\non = ['manual']\nenvironment = 'production'\nsecrets = ['DEPLOY_KEY']\n\
         run = 'echo \"$DEPLOY_KEY\" >> {}'",
        out.display()
    ));
    world.expect(204, "PUT", &world.repo("/secrets/production/DEPLOY_KEY"), Some(ada), json!({"value": SECRET}));
    let approved = |run: i64| {
        world.expect(201, "POST", &world.repo("/runs"), Some(ada), json!({"job": "deploy"}));
        let request = loop {
            if let Some(request) = world.until(run, "deploy", "waiting")["request"].as_str() {
                break request.to_owned();
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        assert_eq!(world.approve(lin, &request).0, 201);
        world.until(run, "deploy", "ready");
    };
    let all = world.runner_token(false);
    approved(1);
    let alone = world.runner_token(true);
    let _all = world.runner(&all);
    std::thread::sleep(Duration::from_secs(5));
    assert!(!out.exists(), "another runner got it");
    world.until(1, "deploy", "ready");
    let its = world.runner(&alone);
    world.until(1, "deploy", "done");
    drop(its);

    approved(2);
    std::thread::sleep(Duration::from_secs(3));
    world.until(2, "deploy", "ready");
    let runners = format!("/owners/{}/runners", ada.handle);
    let tokens = world.expect(200, "GET", &runners, Some(ada), Value::Null);
    let token = tokens.as_array().unwrap().iter().find(|token| token["deployments"] == true).unwrap();
    world.expect(204, "DELETE", &format!("{runners}/{}", token["id"].as_str().unwrap()), Some(ada), Value::Null);
    world.until(2, "deploy", "done");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), format!("{SECRET}\n{SECRET}\n"));
}

/// Someone who may push, but not to main, does not get to say what a commit of main is – or where the log ends.
#[test]
fn what_a_commit_is_cannot_be_replaced() {
    let world = World::new("replaced");
    let [ada, lin] = &world.people;
    let writer = world.repo(&format!("/collaborators/{}", lin.handle));
    assert!(world.ask("PUT", &writer, Some(ada), json!({"permission": "write"})).0 < 300);
    let job = |run: &str| {
        format!(
            "[job.deploy]\non = ['manual']\nrefs = ['refs/heads/main']\nenvironment = 'production'\n\
             secrets = ['DEPLOY_KEY']\nrun = '{run}'"
        )
    };
    world.push(&job("echo honest"));
    world.expect(204, "PUT", &world.repo("/secrets/production/DEPLOY_KEY"), Some(ada), json!({"value": SECRET}));
    let main = ok(git(&world.path("work"), &["rev-parse", "HEAD"])).trim().to_owned();
    let bare = world.path("data").join(&ada.handle).join("notes.git");

    let lins = world.path("lin");
    let url = format!("http://x:{}@{}/{}/notes.git", lin.token, world.address, ada.handle);
    ok(git(&world.root, &["clone", "-q", &url, lins.to_str().unwrap()]));
    let stolen = world.path("stolen");
    std::fs::write(lins.join(".plektaro/ci.toml"), job(&format!("echo \"$DEPLOY_KEY\" > {}", stolen.display())))
        .unwrap();
    ok(git(&lins, &["commit", "-qam", "Another job"]));
    ok(git(&lins, &["push", "-q", "origin", "HEAD:refs/heads/other"]));
    for name in [format!("refs/replace/{main}"), format!("refs/heads/{main}"), format!("refs/tags/{main}")] {
        let pushed = git(&lins, &["push", "origin", &format!("HEAD:{name}")]);
        assert!(!pushed.status.success() && text(&pushed).contains(&name), "{}", text(&pushed));
    }

    // One that is there all the same – from an older server – changes nothing.
    let replace = |old: &str, new: &str| ok(git(&bare, &["update-ref", &format!("refs/replace/{old}"), new]));
    replace(&main, "refs/heads/other");
    world.expect(201, "POST", &world.repo("/runs"), Some(ada), json!({"job": "deploy"}));
    let asked = |run: i64| loop {
        if let Some(request) = world.until(run, "deploy", "waiting")["request"].as_str() {
            break request.to_owned();
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let request = asked(1);
    let (status, answer) = world.approve(lin, &request);
    assert_eq!(status, 201, "{answer}");
    world.until(1, "deploy", "ready");
    let taken_back = json!({"kind": "approval_withdrawn", "approval": answer["approvals"][0]["id"]});
    assert_eq!(world.sign(lin, &format!("{request}/withdrawals"), taken_back).0, 201);
    assert_eq!(world.deployment(&request).0, "waiting");
    // The log before that is not the log.
    let log = ok(git(&bare, &["rev-parse", "refs/plektaro/log"])).trim().to_owned();
    replace(&log, "refs/plektaro/log~1");
    assert_eq!(world.deployment(&request).0, "waiting");

    let _runner = world.runner(&world.runner_token(true));
    world.until(1, "deploy", "waiting");
    assert_eq!(world.approve(lin, &request).0, 201);
    world.until(1, "deploy", "done");
    assert!(world.log(1, "deploy").contains("honest") && !stolen.exists());
}

#[test]
fn a_job_gets_its_secrets_once_its_deployment_is_approved() {
    let world = World::new("deploy");
    let [ada, lin] = &world.people;
    let out = world.path("deployed");
    let secret = world.repo("/secrets/production/DEPLOY_KEY");

    // Secrets are for environments of the rules only; who may set them is an admin; no one reads them.
    world.expect(404, "PUT", &secret, Some(ada), json!({"value": SECRET}));
    let runners = format!("/owners/{}/runners", ada.handle);
    world.expect(403, "POST", &runners, Some(lin), json!({"title": "mine"}));
    world.expect(401, "GET", &runners, None, Value::Null);
    let said = world.push(&file(&out));
    assert!(said.contains("run 1 of the jobs for refs/heads/main"), "{said}");
    world.expect(204, "PUT", &secret, Some(ada), json!({"value": SECRET}));
    world.expect(403, "PUT", &secret, Some(lin), json!({"value": "other"}));
    world.expect(404, "PUT", &world.repo("/secrets/staging/DEPLOY_KEY"), Some(ada), json!({"value": SECRET}));
    let names = world.expect(200, "GET", &world.repo("/secrets"), Some(ada), Value::Null);
    assert_eq!((names[0]["name"].as_str(), names.to_string().contains(SECRET)), (Some("DEPLOY_KEY"), false));

    // The tests run at once, in a checkout, without the secret; the deployment waits.
    let token = world.runner_token(false);
    let runner = world.runner(&token);
    world.until(1, "test", "done");
    let log = world.log(1, "test");
    assert!(log.contains(&format!("tests of {}/notes", ada.handle)) && log.contains("a job cannot push"), "{log}");
    let request = loop {
        // The server asks for it in the work's log, for Ada, who pushed.
        if let Some(request) = world.until(1, "deploy", "waiting")["request"].as_str() {
            break request.to_owned();
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(world.deployment(&request), ("waiting".into(), ada.handle.clone()));

    // Ada may not approve what she asked for. Lin may: then the job runs, with the secret, which its log hides.
    let (status, answer) = world.approve(ada, &request);
    assert!(status == 422 && answer.to_string().contains("approval"), "{status} {answer}");
    std::thread::sleep(Duration::from_secs(3));
    assert!(!out.exists(), "not approved, but deployed");
    assert_eq!(world.approve(lin, &request).0, 201);
    world.until(1, "deploy", "done");
    let deployed = std::fs::read_to_string(&out).unwrap();
    let mut deployed = deployed.lines();
    assert_eq!(deployed.next(), Some(SECRET));
    let log = world.log(1, "deploy");
    assert!(log.contains("deploying with ***") && !log.contains(SECRET), "{log}");
    // The token the job read the repository with ended with it.
    let header = format!("http.extraHeader={}", deployed.next().unwrap());
    let url = format!("http://{}/{}/notes.git", world.address, ada.handle);
    let late = git(&world.root, &["-c", &header, "ls-remote", &url]);
    assert!(!late.status.success(), "{}", text(&late));

    // How it ended is signed into the log, which holds.
    let started = Instant::now();
    while world.deployment(&request).0 != "done" {
        assert!(started.elapsed() < Duration::from_secs(20), "not reported");
        std::thread::sleep(Duration::from_millis(200));
    }
    let mirror = world.path("mirror.git");
    ok(git(&world.root, &["clone", "-q", "--mirror", &url, mirror.to_str().unwrap()]));
    let log = ok(plektaro(&mirror, &["verify", "log"]));
    assert!(log.contains("\nvalid\n"), "{log}");

    // Again, without a runner: Lin approves, and takes it back before one comes. The secret stays where it is.
    drop(runner);
    world.expect(403, "POST", &world.repo("/runs/1/again"), Some(lin), Value::Null);
    let again = world.expect(201, "POST", &world.repo("/runs/1/again"), Some(ada), Value::Null);
    assert_eq!(again["number"], 2);
    let runner = world.runner(&token);
    let waiting = || world.until(2, "deploy", "waiting")["request"].as_str().map(str::to_owned);
    world.until(2, "test", "done");
    let request = loop {
        if let Some(request) = waiting() {
            break request;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    drop(runner);
    let (status, answer) = world.approve(lin, &request);
    assert_eq!(status, 201, "{answer}");
    world.until(2, "deploy", "ready");
    let approval = answer["approvals"][0]["id"].clone();
    let withdrawn = json!({"kind": "approval_withdrawn", "approval": approval});
    assert_eq!(world.sign(lin, &format!("{request}/withdrawals"), withdrawn).0, 201);
    let _runner = world.runner(&token);
    world.until(2, "deploy", "waiting");
    std::thread::sleep(Duration::from_secs(3));
    world.until(2, "deploy", "waiting");
    assert_eq!(std::fs::read_to_string(&out).unwrap().lines().count(), 2, "deployed without an approval");

    // Stopped, it is over in the log too, and no approval brings it back.
    world.expect(200, "POST", &world.repo("/runs/2/cancel"), Some(ada), Value::Null);
    world.until(2, "deploy", "cancelled");
    let started = Instant::now();
    while world.deployment(&request).0 != "failed" {
        assert!(started.elapsed() < Duration::from_secs(20), "not reported");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(world.approve(lin, &request).0, 409);
}

#[test]
fn jobs_fail_skip_and_stop() {
    let world = World::new("ends");
    let ada = &world.people[0];
    // A file that makes no sense starts a run that says so.
    world.push("[job.a]\nrun = 'true'\nneeds = ['b']");
    let run = world.expect(200, "GET", &world.repo("/runs/1"), None, Value::Null);
    assert!(run["error"].as_str().unwrap().contains("needs \"b\""), "{run}");

    // One that fails keeps those that need it from running; one that is stopped ends early; one no runner is made for
    // waits. An environment the rules do not have fails its job at once.
    let pid = world.path("pid");
    let jobs = r#"
[job.by-hand]
run = "true"
[job.fails]
run = "echo no; exit 3"
[job.after]
needs = ["fails"]
run = "true"
[job.long]
run = "sleep 600 & echo $! > 'PID'; wait"
[job.elsewhere]
requires = ["a-machine-there-is-not"]
run = "true"
[job.nowhere]
environment = "staging"
run = "true"
"#;
    world.push(&jobs.replace("PID", pid.to_str().unwrap()));
    // A runner for deployments only takes none of them.
    let token = world.runner_token(true);
    let only = world.runner(&token);
    let nowhere = world.until(2, "nowhere", "failed");
    assert!(nowhere["error"].as_str().unwrap().contains("no environment"), "{nowhere}");
    std::thread::sleep(Duration::from_secs(3));
    world.until(2, "fails", "ready");
    drop(only);

    // The routes of runners: without a token, with another's, and for what is not there.
    let nothing = "00000000-0000-7000-8000-000000000000";
    let logs = json!({"lines": [{"seq": 1, "stream": "stdout", "text": "x"}]});
    let plain = Person { handle: String::new(), token: world.runner_token(false), seed: String::new() };
    for (path, body) in [("logs", logs), ("heartbeat", json!({})), ("finish", json!({"end": "done"}))] {
        let path = format!("/queue/jobs/{nothing}/{path}?attempt=1");
        world.expect(401, "POST", &path, None, body.clone());
        world.expect(401, "POST", &path, Some(ada), body.clone());
        world.expect(409, "POST", &path, Some(&plain), body);
    }
    world.expect(409, "PUT", &format!("/queue/jobs/{nothing}/results/x?attempt=1"), Some(&plain), json!({}));
    world.expect(404, "POST", &format!("/queue/runners/{nothing}/claim"), Some(&plain), json!({}));
    let new = json!({"name": "by hand", "capabilities": [], "kinds": ["process"]});
    let id = world.expect(200, "POST", "/queue/runners/register", Some(&plain), new)["id"].as_str().unwrap().to_owned();
    // What comes late, of another attempt than the running one, is refused.
    let job = world.expect(200, "POST", &format!("/queue/runners/{id}/claim"), Some(&plain), json!({}));
    let of = |what: &str, attempt: i64| format!("/queue/jobs/{}/{what}?attempt={attempt}", job["id"].as_str().unwrap());
    assert_eq!((job["attempt"].as_i64(), job["payload"]["env"]["PLEKTARO_JOB"].as_str()), (Some(1), Some("by-hand")));
    world.expect(409, "POST", &of("heartbeat", 2), Some(&plain), json!({}));
    world.expect(200, "POST", &of("heartbeat", 1), Some(&plain), json!({}));
    world.expect(204, "POST", &of("finish", 1), Some(&plain), json!({"end": "retry", "reason": "by hand"}));
    world.expect(409, "POST", &of("finish", 1), Some(&plain), json!({"end": "done"}));

    let _runner = world.runner(&world.runner_token(false));
    let fails = world.until(2, "fails", "failed");
    assert_eq!(fails["error"], "exit status 3");
    world.until(2, "after", "skipped");
    world.until(2, "long", "running");
    world.expect(422, "POST", &world.repo("/runs/2/again"), Some(ada), Value::Null);
    world.expect(200, "POST", &world.repo("/runs/2/cancel"), Some(ada), Value::Null);
    world.until(2, "elsewhere", "cancelled");
    world.until(2, "long", "cancelled");
    // What it started ended with it.
    let pid = std::fs::read_to_string(pid).unwrap();
    let started = Instant::now();
    while Command::new("kill").args(["-0", pid.trim()]).stderr(Stdio::null()).status().unwrap().success() {
        assert!(started.elapsed() < Duration::from_secs(20), "what the job started goes on");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn a_runner_keeps_caches_and_has_variables_of_its_own() {
    let world = World::new("cache");
    let token = world.runner_token(false);
    // `cat` fails without the file, so a first run says "nothing yet".
    let file = r#"
[job.one]
cache = "things"
env = { MINE = "job" }
run = """
echo "machine $MACHINE, mine $MINE"
cat "$PLEKTARO_CACHE/kept" || echo "nothing yet"
echo "of run $PLEKTARO_RUN" > "$PLEKTARO_CACHE/kept"
test -z "$(git status --porcelain)"
"""
[job.other]
needs = ["one"]
cache = "others"
run = "ls -A \"$PLEKTARO_CACHE\" | grep . || echo empty"
"#;
    let more = ["--env", "MACHINE=here", "--env", "MINE=machine"];
    let runner = world.runner_with(&token, &more);
    world.push(file);
    world.until(1, "other", "done");
    let log = world.log(1, "one");
    assert!(log.contains("machine here, mine job") && log.contains("nothing yet"), "{log}");
    assert!(world.log(1, "other").contains("empty"));
    // Another runner in the same folder finds what the first one's job left.
    drop(runner);
    let runner = world.runner_with(&token, &more);
    world.push(file);
    world.until(2, "other", "done");
    let log = world.log(2, "one");
    assert!(log.contains("of run 1") && !log.contains("nothing yet"), "{log}");
    drop(runner);
    // One that keeps none runs the job all the same.
    let _runner = world.runner_with(&token, &["--cache-size", "0"]);
    world.push(file);
    world.until(3, "other", "done");
    let log = world.log(3, "one");
    assert!(log.contains("machine , mine job") && log.contains("nothing yet"), "{log}");
}

#[test]
fn a_merge_waits_for_the_jobs_the_rules_ask_for() {
    let main =
        json!({"push": {"group": "maintainers"}, "reviews": {"group": "ops", "threshold": 1}, "checks": ["test"]});
    let world = World::with("checks", main);
    let [ada, lin] = &world.people;
    let work = world.path("work");
    let commit = |file: &str, green: bool| {
        std::fs::create_dir_all(work.join(".plektaro")).unwrap();
        std::fs::write(work.join(".plektaro/ci.toml"), file).unwrap();
        std::fs::write(work.join("green"), if green { "yes" } else { "no" }).unwrap();
        ok(git(&work, &["add", "."]));
        ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "A change"]));
    };
    let push = |refs: &[&str]| {
        let pushed = git(&work, &[&["push", "origin"], refs].concat());
        (pushed.status.success(), text(&pushed))
    };
    let jobs = "[job.test]\nrun = 'grep yes green'\n";
    let token = world.runner_token(false);

    // Not even a maintainer moves main to a commit without the result – with it, she does.
    commit(jobs, true);
    let (moved, said) = push(&["main", "refs/plektaro/log:refs/plektaro/log"]);
    assert!(!moved && said.contains("the check test has no result"), "{said}");
    let (moved, said) = push(&["main:first", "refs/plektaro/log:refs/plektaro/log"]);
    assert!(moved, "{said}");
    let runner = world.runner(&token);
    world.until(1, "test", "done");
    let started = Instant::now();
    // The result is signed right after the job is done.
    loop {
        let (moved, said) = push(&["main"]);
        if moved {
            break;
        }
        assert!(said.contains("has no result") && started.elapsed() < Duration::from_secs(20), "{said}");
        std::thread::sleep(Duration::from_millis(300));
    }
    world.until(2, "test", "done");
    drop(runner);

    // A pull request whose file is broken: the push says so, and nothing merges it – signed and approved or not.
    ok(git(&work, &["checkout", "-q", "-b", "feature"]));
    commit("[job.test]\nrum = 'true'\n", true);
    let (moved, said) = push(&["feature"]);
    assert!(moved && said.contains("NO JOBS for refs/heads/feature, see run 3") && said.contains("rum"), "{said}");
    let new = json!({"title": "Feature", "base": "main", "head": "feature"});
    let pull = world.expect(201, "POST", &world.repo("/pulls"), Some(ada), new)["number"].as_i64().unwrap();
    let at = |rest: &str| world.repo(&format!("/pulls/{pull}{rest}"));
    let tip = || ok(git(&work, &["rev-parse", "feature"])).trim().to_owned();
    let head = || format!("git:{}", tip());
    let proposal = json!({"kind": "proposal", "title": "Feature", "from": "refs/heads/feature",
        "into": "refs/heads/main", "head": head()});
    let record = json!({"record": world.record(ada, proposal)});
    let proposal = world.expect(200, "POST", &at("/proposal"), Some(ada), record)["proposal"].clone();
    let approve = || {
        let review = json!({"kind": "review", "proposal": proposal, "head": head(), "verdict": "approve"});
        let review = json!({"head": tip(), "verdict": "approve", "record": world.record(lin, review)});
        world.expect(201, "POST", &at("/reviews"), Some(lin), review);
    };
    // What the page shows and what a merge says.
    let refused = |state: &str, why: &str| {
        let rules = world.expect(200, "GET", &at(""), Some(ada), Value::Null)["rules"].clone();
        assert_eq!(rules["checks"], json!([{"name": "test", "state": state}]));
        assert!(rules["refused"].as_str().unwrap().contains(why), "{rules}");
        let answer = world.expect(409, "POST", &at("/merge"), Some(ada), json!({"head": tip()}));
        assert!(answer.to_string().contains(why), "{answer}");
    };
    approve();
    refused("missing", "the check test has no result");

    // A job that did not run yet, then a red one.
    commit(jobs, false);
    assert!(push(&["feature"]).0);
    approve();
    refused("missing", "the check test has no result");
    let runner = world.runner(&token);
    world.until(4, "test", "failed");
    let signed = |state: &str| {
        let started = Instant::now();
        loop {
            let view = world.expect(200, "GET", &at(""), Some(ada), Value::Null);
            if view["rules"]["checks"][0]["state"] == state {
                return view;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{view}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    signed("failed");
    refused("failed", "the check test failed");

    // A green one: it merges, and a copy verifies that main moved as the rules allow.
    commit(jobs, true);
    assert!(push(&["feature"]).0);
    approve();
    world.until(5, "test", "done");
    assert_eq!(signed("done")["rules"]["refused"], Value::Null);
    world.expect(200, "POST", &at("/merge"), Some(ada), json!({"head": tip()}));
    drop(runner);
    let mirror = world.path("mirror.git");
    let url = ok(git(&work, &["remote", "get-url", "origin"]));
    ok(git(&world.root, &["clone", "-q", "--mirror", url.trim(), mirror.to_str().unwrap()]));
    for what in [&["verify", "log"][..], &["verify", "ref", "refs/heads/main"]] {
        let said = ok(plektaro(&mirror, what));
        assert!(said.contains("\nvalid\n"), "{said}");
    }

    // That proposal was approved and green – which lets through nothing but itself, whoever signs what.
    ok(git(&work, &["fetch", "-q", "origin"]));
    ok(git(&work, &["checkout", "-q", "-B", "other", "origin/main"]));
    commit(jobs, false);
    let id = |of: &str| format!("git:{}", ok(git(&work, &["rev-parse", of])).trim());
    let moved = json!({"kind": "ref_update", "ref": "refs/heads/main", "from": id("origin/main"), "to": id("other"),
        "proposal": proposal});
    let key = world.path("ada.key");
    let started = Instant::now();
    loop {
        ok(plektaro(&work, &["log", "pull"]));
        ok(plektaro(&work, &["sign", "--key", key.to_str().unwrap(), &moved.to_string()]));
        let (moved, said) = push(&["other:main", "refs/plektaro/log:refs/plektaro/log"]);
        assert!(!moved, "{said}");
        // Unless the server wrote to the log meanwhile: then the signed move did not get there.
        if said.contains("not the merge of its proposal") {
            break;
        }
        assert!(said.contains("fetch first") && started.elapsed() < Duration::from_secs(20), "{said}");
    }
}

#[test]
fn a_job_with_variants_is_one_check_and_hands_on_what_each_built() {
    let world = World::with("variants", json!({"push": {"group": "maintainers"}, "checks": ["build"]}));
    let work = world.path("work");
    std::fs::create_dir_all(work.join(".plektaro")).unwrap();
    let file = r#"
[job.build]
run = 'echo "built $KIND" > out; test "$KIND" != "$(cat bad)"'
results = ["out"]
[job.build.each.one]
env = { KIND = "one" }
[job.build.each.two]
env = { KIND = "two" }
[job.pack]
needs = ["build"]
run = 'cat "$PLEKTARO_RESULTS/build.one/out" "$PLEKTARO_RESULTS/build.two/out"; echo "before $PLEKTARO_BEFORE."'
"#;
    std::fs::write(work.join(".plektaro/ci.toml"), file).unwrap();
    let commit = |bad: &str| {
        std::fs::write(work.join("bad"), bad).unwrap();
        ok(git(&work, &["add", "."]));
        ok(git(&work, &["commit", "-q", "-m", bad]));
        ok(git(&work, &["push", "-q", "origin", "main:first", "refs/plektaro/log:refs/plektaro/log"]));
    };
    // Pushes main until the server says something else than that the result is missing: it is signed after the job.
    let push = || {
        let started = Instant::now();
        loop {
            let pushed = git(&work, &["push", "origin", "main"]);
            if pushed.status.success() || !text(&pushed).contains("has no result") {
                return (pushed.status.success(), text(&pushed));
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{}", text(&pushed));
            std::thread::sleep(Duration::from_millis(300));
        }
    };
    let _runner = world.runner(&world.runner_token(false));

    commit("two");
    let first = ok(git(&work, &["rev-parse", "main"]));
    world.until(1, "build.one", "done");
    world.until(1, "build.two", "failed");
    world.until(1, "pack", "skipped");
    let (moved, said) = push();
    assert!(!moved && said.contains("the check build failed"), "{said}");

    ok(plektaro(&work, &["log", "pull"]));
    commit("none");
    world.until(2, "pack", "done");
    let log = world.log(2, "pack");
    assert!(log.contains("built one\nbuilt two") && log.contains(&format!("before {}.", first.trim())), "{log}");
    let (moved, said) = push();
    assert!(moved, "{said}");
}

#[test]
fn a_push_says_when_jobs_run_by_themselves() {
    let world = World::new("schedule");
    let said = world.push("[job.clock]\non = ['schedule']\nschedule = '* * * * *'\nrun = 'true'");
    assert!(!said.contains("of the jobs"), "a push started it: {said}");
    let started = Instant::now();
    let run = loop {
        let runs = world.expect(200, "GET", &world.repo("/runs"), None, Value::Null);
        if let Some(run) = runs.as_array().unwrap().last() {
            break run.clone();
        }
        // The next minute, and the server's next look.
        assert!(started.elapsed() < Duration::from_secs(80), "no run");
        std::thread::sleep(Duration::from_millis(500));
    };
    assert_eq!((&run["event"], &run["selected"]), (&json!("schedule"), &json!("* * * * *")));
    // It counts as asked for by who pushed the default branch.
    assert_eq!((&run["reference"], &run["by"]), (&json!("refs/heads/main"), &json!(world.people[0].handle)));
}

#[test]
fn a_person_starts_a_deployment_that_another_repository_describes() {
    let world = World::new("shared");
    let [ada, lin] = &world.people;
    let blocks = world.path("blocks");
    world.expect(201, "POST", "/repos", Some(ada), json!({"owner": ada.handle, "name": "blocks"}));
    std::fs::create_dir_all(blocks.join(".plektaro")).unwrap();
    let shared = "[job.ship]\nrun = 'echo \"shipping $WHAT with $DEPLOY_KEY\"'\n";
    std::fs::write(blocks.join(".plektaro/shared.toml"), shared).unwrap();
    ok(git(&blocks, &["init", "-q", "--object-format=sha256"]));
    ok(git(&blocks, &["add", "."]));
    ok(git(&blocks, &["commit", "-q", "-m", "A job for others"]));
    let url = format!("http://x:{}@{}/{}/blocks.git", ada.token, world.address, ada.handle);
    ok(git(&blocks, &["push", "-q", &url, "HEAD:refs/heads/main"]));
    let at = ok(git(&blocks, &["rev-parse", "HEAD"])).trim().to_owned();

    let file = format!(
        r#"
[job.deploy]
on = ["manual"]
refs = ["refs/heads/main"]
use = {{ repository = "{}/blocks", commit = "{at}", job = "ship" }}
environment = "production"
secrets = ["DEPLOY_KEY"]
env = {{ WHAT = "notes" }}
"#,
        ada.handle
    );
    let said = world.push(&file);
    assert!(!said.contains("of the jobs"), "a push started it: {said}");
    let secret = world.repo("/secrets/production/DEPLOY_KEY");
    world.expect(204, "PUT", &secret, Some(ada), json!({"value": SECRET}));

    let offered = world.expect(200, "GET", &world.repo("/startable"), None, Value::Null);
    assert_eq!((&offered["reference"], &offered["jobs"]), (&json!("refs/heads/main"), &json!(["deploy"])));
    let start = json!({"job": "deploy"});
    world.expect(401, "POST", &world.repo("/runs"), None, start.clone());
    world.expect(403, "POST", &world.repo("/runs"), Some(lin), start);
    world.expect(422, "POST", &world.repo("/runs"), Some(ada), json!({"job": "nothing"}));
    world.expect(404, "POST", &world.repo("/runs"), Some(ada), json!({"job": "deploy", "reference": "nowhere"}));
    let started = Command::new(PLEKTARO)
        .args(["run", "start", "deploy", "--ref", "main"])
        .current_dir(world.path("work"))
        .env("PLEKTARO_SERVER", format!("http://{}", world.address))
        .env("PLEKTARO_TOKEN", &ada.token)
        .output()
        .unwrap();
    let said = ok(started);
    assert!(said.contains("run 1 at refs/heads/main") && said.contains(": deploy"), "{said}");
    let run = world.expect(200, "GET", &world.repo("/runs/1"), None, Value::Null);
    assert_eq!((&run["event"], &run["selected"], &run["by"]), (&json!("manual"), &json!("deploy"), &json!(ada.handle)));

    // It waits like any other, and who approves sees whose job it is.
    let request = loop {
        if let Some(request) = world.until(1, "deploy", "waiting")["request"].as_str() {
            break request.to_owned();
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let all = world.expect(200, "GET", &world.repo("/deployments"), None, Value::Null);
    let uses = json!([{"repository": format!("{}/blocks", ada.handle), "commit": at, "job": "ship"}]);
    assert_eq!(all["deployments"][0]["shared"], uses);
    assert_eq!(world.approve(ada, &request).0, 422);
    assert_eq!(world.approve(lin, &request).0, 201);
    let _runner = world.runner(&world.runner_token(true));
    world.until(1, "deploy", "done");
    assert!(world.log(1, "deploy").contains("shipping notes with ***"));
}

#[test]
fn a_pull_request_has_jobs_of_its_own_and_later_ones_stop_those_before() {
    let main = json!({"push": {"group": "maintainers"}, "checks": ["signed"]});
    let world = World::with("pulls", main);
    let ada = &world.people[0];
    let work = world.path("work");
    let commit = |file: &str, args: &[&str]| {
        std::fs::create_dir_all(work.join(".plektaro")).unwrap();
        std::fs::write(work.join(".plektaro/ci.toml"), file).unwrap();
        ok(git(&work, &["add", "."]));
        ok(git(&work, &[&["commit", "-q", "--allow-empty", "-m", "A change"], args].concat()));
    };
    let push = |refs: &[&str]| {
        let pushed = git(&work, &[&["push", "origin"], refs].concat());
        assert!(pushed.status.success(), "{}", text(&pushed));
        text(&pushed)
    };
    // A job of the pull request looks at each commit it brings, as a sign-off check does; the other one takes its time.
    let file = r#"
[job.signed]
on = ["pull"]
run = """
echo "pull $PLEKTARO_PULL into $PLEKTARO_BASE"
git fetch -q --unshallow origin "$PLEKTARO_BASE"
for commit in $(git rev-list FETCH_HEAD..HEAD); do
  echo "looks at $commit"
  git log -1 --format=%B "$commit" | grep -q '^Signed-off-by: '
done
"""
[job.slow]
run = "sleep 600 & wait"
"#;
    let run = |number: i64| world.expect(200, "GET", &world.repo(&format!("/runs/{number}")), None, Value::Null);
    let runs = || {
        let all = world.expect(200, "GET", &world.repo("/runs"), None, Value::Null);
        all.as_array().unwrap().len()
    };
    let open = |base: &str, head: &str| {
        let new = json!({"title": "A change", "base": base, "head": head});
        world.expect(201, "POST", &world.repo("/pulls"), Some(ada), new)["number"].as_i64().unwrap()
    };
    let checked = |pull: i64| {
        let view = world.expect(200, "GET", &world.repo(&format!("/pulls/{pull}")), Some(ada), Value::Null);
        view["rules"]["checks"][0]["state"].as_str().unwrap().to_owned()
    };
    let settles = |pull: i64, state: &str| {
        let started = Instant::now();
        while checked(pull) != state {
            assert!(started.elapsed() < Duration::from_secs(20), "{pull} is not {state}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };

    // Main is there before the rules hold; other stands where feature will, but for its last commit.
    ok(git(&work, &["commit", "-q", "--allow-empty", "-m", "First"]));
    push(&["main"]);
    push(&["refs/plektaro/log:refs/plektaro/log"]);
    ok(git(&work, &["checkout", "-q", "-b", "feature"]));
    commit(file, &[]);
    let said = push(&["feature:other"]);
    assert!(said.contains("run 1 of the jobs for refs/heads/other") && !said.contains("pull request"), "{said}");
    commit(file, &["-s"]);
    push(&["feature"]);

    // Into other, all is signed off. Into main, one commit is not – and the result for other says nothing about main.
    let into_other = open("other", "feature");
    let started = run(3);
    assert_eq!((started["pull"].as_i64(), started["base"].as_str()), (Some(into_other), Some("refs/heads/other")));
    assert_eq!(started["jobs"].as_array().unwrap().len(), 1, "{started}");
    let _runner = world.runner_with(&world.runner_token(false), &["--concurrency", "4"]);
    world.until(3, "signed", "done");
    let log = world.log(3, "signed");
    assert!(log.contains(&format!("pull {into_other} into refs/heads/other")), "{log}");
    assert_eq!(log.matches("looks at").count(), 1, "{log}");
    let into_main = open("main", "feature");
    assert_ne!(checked(into_main), "done");
    world.until(4, "signed", "failed");
    settles(into_main, "failed");

    // Closed and opened again, the same commit is not tried again; by hand it is, for the same pull request.
    let at = world.repo(&format!("/pulls/{into_main}"));
    for state in ["closed", "open"] {
        world.expect(200, "PATCH", &at, Some(ada), json!({"state": state}));
    }
    assert_eq!(runs(), 4);
    let again = world.expect(201, "POST", &world.repo("/runs/4/again"), Some(ada), Value::Null);
    assert_eq!((again["number"].as_i64(), again["pull"].as_i64()), (Some(5), Some(into_main)));
    world.until(5, "signed", "failed");

    // The branch moves on: what ran for the commit before stops, and each pull request gets its run. Other's own run,
    // of a commit it still stands at, goes on.
    world.until(2, "slow", "running");
    ok(git(&work, &["reset", "-q", "--soft", "main"]));
    commit(file, &["-s"]);
    let said = push(&["--force", "feature"]);
    // The push names all three. Which of them is first is open: the server may start those of pull requests before it.
    let named = |of: String| -> i64 {
        let of = format!(" of the jobs for {of}");
        let line = said.lines().find(|line| line.trim_end().ends_with(&of)).unwrap_or_else(|| panic!("{of}: {said}"));
        line.trim_end().strip_suffix(&of).unwrap().rsplit_once("run ").unwrap().1.parse().unwrap()
    };
    let moved = named("refs/heads/feature".into());
    let [for_other, for_main] = [into_other, into_main].map(|pull| named(format!("pull request #{pull}")));
    let mut all = [moved, for_other, for_main];
    all.sort();
    assert_eq!(all, [6, 7, 8], "{said}");
    assert_eq!(run(for_main)["pull"].as_i64(), Some(into_main));
    world.until(2, "slow", "cancelled");
    assert_eq!((&run(2)["superseded"], &run(moved)["superseded"]), (&json!(true), &json!(false)));
    assert_eq!((&run(1)["superseded"], &run(4)["superseded"]), (&json!(false), &json!(false)));
    world.until(for_main, "signed", "done");
    settles(into_main, "done");
    // What sleeps would outlive the runner.
    for number in [1, moved] {
        world.expect(200, "POST", &world.repo(&format!("/runs/{number}/cancel")), Some(ada), Value::Null);
        world.until(number, "slow", "cancelled");
    }
}

/// The hook of a push knows the server's limits, too, and a job that prints without end does not fill the database.
#[test]
fn an_owner_has_so_many_runs_and_so_much_of_logs() {
    let main = json!({"push": {"group": "maintainers"}});
    let world = World::serving("limits", main, &["--max-runs", "1", "--max-logs", "1"]);
    let ada = &world.people[0];
    let work = world.path("work");
    std::fs::create_dir_all(work.join(".plektaro")).unwrap();
    // 1.5 MiB in lines of 1 KiB.
    let file = "[job.loud]\nrun = \"yes $(printf 'x%.0s' $(seq 1023)) | head -n 1536; echo the end\"";
    std::fs::write(work.join(".plektaro/ci.toml"), file).unwrap();
    ok(git(&work, &["add", "."]));
    ok(git(&work, &["commit", "-q", "-m", "Loud"]));
    let push = |branch: &str| {
        let pushed = git(&work, &["push", "origin", &format!("HEAD:{branch}")]);
        assert!(pushed.status.success(), "{}", text(&pushed));
        text(&pushed)
    };
    assert!(push("refs/heads/one").contains("run 1 of the jobs for refs/heads/one"));
    let said = push("refs/heads/two");
    assert!(said.contains("NO JOBS for refs/heads/two, see run 2") && said.contains("has 1 runs"), "{said}");
    let again = |run: i64, status: u16| {
        world.expect(status, "POST", &world.repo(&format!("/runs/{run}/again")), Some(ada), Value::Null)
    };
    assert!(again(2, 201)["error"].as_str().unwrap().contains("has 1 runs"));

    let _runner = world.runner(&world.runner_token(false));
    world.until(1, "loud", "done");
    let log = world.log(1, "loud");
    assert!(log.contains("the rest of this log is not kept") && !log.contains("the end"), "{}", log.len());
    assert!(log.len() > 1 << 19 && log.len() < 1 << 20, "{}", log.len());
    // There is room for another run now, and its log takes the place of the first.
    let run = again(2, 201)["number"].as_i64().unwrap();
    world.until(run, "loud", "done");
    assert!(world.log(run, "loud").len() > 1 << 19);
    assert!(world.log(1, "loud").contains("this log was removed to make room"));
}

/// Files a job built reach the job that needs it and people, and a deployment gets those its approval names, or none.
#[test]
fn a_deployment_is_handed_the_files_that_were_approved() {
    let world = World::new("results");
    let [ada, lin] = &world.people;
    let out = world.path("deployed");
    let file = format!(
        r#"
[job.build]
results = ["dist/app.json", "notes"]
run = """
mkdir dist
printf '"built from %s"' "$PLEKTARO_COMMIT" > dist/app.json
echo notes > notes
"""

[job.look]
needs = ["build"]
run = """
grep -qx ".built from $PLEKTARO_COMMIT." "$PLEKTARO_RESULTS/build/dist_app.json"
test "$(cat "$PLEKTARO_RESULTS/build/notes")" = notes
test -z "$(git status --porcelain)"
echo "looked in $PLEKTARO_RESULTS"
"""

[job.lacks]
results = ["nowhere"]
run = "test -z \"$PLEKTARO_RESULTS\""

[job.deploy]
needs = ["build"]
environment = "production"
run = "cat \"$PLEKTARO_RESULTS/build/dist_app.json\" >> '{}'"
"#,
        out.display()
    );
    world.push(&file);
    let token = world.runner_token(false);
    let _runner = world.runner(&token);
    let built = world.until(1, "build", "done")["results"].clone();
    assert_eq!((&built[0]["name"], &built[1]["name"]), (&json!("dist_app.json"), &json!("notes")));
    assert_eq!((&built[1]["size"], &built[1]["removed"]), (&json!(6), &json!(false)));
    world.until(1, "look", "done");
    let lacks = world.until(1, "lacks", "failed");
    assert!(lacks["error"].as_str().unwrap().contains("no result nowhere"), "{lacks}");
    assert_eq!(lacks["results"], json!([]));
    // What it was handed went with the job.
    let log = world.log(1, "look");
    let folder = log.lines().find_map(|line| line.strip_prefix("looked in ")).unwrap();
    assert!(!Path::new(folder).exists(), "{folder} is still there");

    // Whoever reads the repository may fetch them; what jobs are handed is for their tokens.
    let path = |name: &str| world.repo(&format!("/runs/1/jobs/build/results/{name}"));
    let commit = String::from_utf8(git(&world.path("work"), &["rev-parse", "HEAD"]).stdout).unwrap();
    let content = json!(format!("built from {}", commit.trim()));
    assert_eq!(world.expect(200, "GET", &path("dist_app.json"), None, Value::Null), content);
    world.expect(404, "GET", &path("other"), None, Value::Null);
    world.expect(401, "GET", "/queue/inputs/build/notes", Some(ada), Value::Null);
    let put = "/queue/jobs/00000000-0000-7000-8000-000000000000/results/notes";
    world.expect(401, "PUT", put, Some(ada), json!("not a runner's"));

    // The signed request names them, and says the same to the server and to the approver's browser.
    let asked = |run: i64| {
        let started = Instant::now();
        loop {
            if let Some(request) = world.until(run, "deploy", "waiting")["request"].as_str() {
                return request.to_owned();
            }
            assert!(started.elapsed() < Duration::from_secs(20), "not asked for");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let request = asked(1);
    let named: Vec<Value> = built
        .as_array()
        .unwrap()
        .iter()
        .map(|of| json!({"job": "build", "name": of["name"], "sha256": of["sha256"]}))
        .collect();
    let all = world.expect(200, "GET", &world.repo("/deployments"), None, Value::Null);
    assert_eq!(all["deployments"][0]["results"], json!(named));
    let work = world.expect(200, "GET", &world.repo("/work"), Some(lin), Value::Null);
    let shown = json!({"records": work["records"], "request": request}).to_string();
    let shown: Value = serde_json::from_str(&plektaro_wasm::deployment(shown.as_bytes()).unwrap()).unwrap();
    assert_eq!(shown["results"], json!(named));
    assert_eq!(world.approve(lin, &request).0, 201);
    world.until(1, "deploy", "done");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), content.to_string());

    // A file that is another one by the time it is approved, or gone: nothing is deployed.
    let store = world.path("data/.plektaro/blobs/results");
    let sha256 = built[0]["sha256"].as_str().unwrap().to_owned();
    let mut known = Vec::new();
    for entry in std::fs::read_dir(&store).unwrap() {
        known.push(entry.unwrap().path());
    }
    for (run, why) in [(2, "is not the file the server names"), (3, "is gone")] {
        let again = world.expect(201, "POST", &world.repo(&format!("/runs/{}/again", run - 1)), Some(ada), Value::Null);
        assert_eq!(again["number"], run);
        world.until(run, "look", "done");
        let request = asked(run);
        let new = std::fs::read_dir(&store).unwrap().map(|entry| entry.unwrap().path());
        let new: Vec<_> = new.filter(|path| !known.contains(path)).collect();
        known.extend(new.iter().cloned());
        let kept = new.iter().map(|job| job.join("sha256").join(&sha256[..2]).join(&sha256));
        let kept: Vec<_> = kept.filter(|file| file.exists()).collect();
        assert_eq!(kept.len(), 1, "{new:?}");
        match run {
            2 => {
                let size = std::fs::metadata(&kept[0]).unwrap().len() as usize;
                let _ = std::fs::remove_file(&kept[0]);
                std::fs::write(&kept[0], "x".repeat(size)).unwrap();
            }
            _ => std::fs::remove_file(&kept[0]).unwrap(),
        }
        assert_eq!(world.approve(lin, &request).0, 201);
        let failed = world.until(run, "deploy", "failed");
        let error = failed["error"].as_str().unwrap();
        assert!(error.contains(why) || (run == 2 && error.contains("fetching")), "{error}");
        assert_eq!(std::fs::read_to_string(&out).unwrap(), content.to_string(), "deployed all the same");
    }
}
