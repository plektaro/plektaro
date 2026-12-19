// SPDX-License-Identifier: AGPL-3.0-or-later
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::*;

async fn call(router: &Router, method: &str, uri: &str, body: Option<&str>) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, if uri.ends_with("-pack") { "text/plain" } else { "application/json" })
        .body(body.map(|b| Body::from(b.to_owned())).unwrap_or_default())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn items_through_the_api() {
    let router = router(Workspace::new());
    let (status, body) = call(&router, "POST", "/api/v1/items", Some(r#"{"title":" tea "}"#)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body, r#"{"id":1,"title":"tea"}"#);
    let (status, _) = call(&router, "POST", "/api/v1/items", Some(r#"{"title":""}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(call(&router, "GET", "/api/v1/items", None).await.1, r#"[{"id":1,"title":"tea"}]"#);
    assert_eq!(call(&router, "DELETE", "/api/v1/items/1", None).await.0, StatusCode::OK);
    assert_eq!(call(&router, "DELETE", "/api/v1/items/1", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&router, "GET", "/api/v1/nothing", None).await.0, StatusCode::NOT_FOUND);
}

#[test]
fn the_description_names_every_route() {
    let description = openapi();
    for path in ["/api/v1/items", "/api/v1/items/{id}", "/api/v1/repos"] {
        assert!(description.contains(path), "{path}");
    }
}

/// Runs `git` in `dir` without the user's configuration; panics with its output if it fails.
fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org", "-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn repositories_are_pushed_and_cloned_over_http() {
    let folder = std::env::temp_dir().join(format!("plektaro-http-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let router = router(Workspace::open(folder.join("data")).unwrap());

    let (status, body) = call(&router, "POST", "/api/v1/repos", Some(r#"{"owner":"ada","name":"notes"}"#)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body, r#"{"owner":"ada","name":"notes","path":"/ada/notes.git"}"#);
    let (status, _) = call(&router, "POST", "/api/v1/repos", Some(r#"{"owner":"ada","name":"notes"}"#)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&router, "POST", "/api/v1/repos", Some(r#"{"owner":"Ada","name":"x"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(&router, "GET", "/ada/notes.git/info/refs", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the dumb protocol");
    let (status, _) = call(&router, "POST", "/ada/notes.git/git-receive-pack", Some("0000")).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "a push without git's content type");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/ada/notes.git", listener.local_addr().unwrap());
    let server = router.clone();
    tokio::spawn(async move { axum::serve(listener, server).await });

    tokio::task::spawn_blocking(move || {
        let work = folder.join("work");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "--object-format=sha256"]);
        std::fs::write(work.join("README.md"), "hello\n").unwrap();
        git(&work, &["add", "README.md"]);
        git(&work, &["commit", "-q", "-m", "First"]);
        git(&work, &["push", "-q", &url, "main"]);
        let head = git(&work, &["rev-parse", "HEAD"]);
        assert_eq!(head.trim().len(), 64, "a SHA-256 id");

        for (version, dir) in [("2", "clone-v2"), ("0", "clone-v0")] {
            let protocol = format!("protocol.version={version}");
            git(&folder, &["-c", &protocol, "clone", "-q", &url, dir]);
            assert_eq!(git(&folder.join(dir), &["rev-parse", "HEAD"]), head);
            assert_eq!(std::fs::read_to_string(folder.join(dir).join("README.md")).unwrap(), "hello\n");
        }

        std::fs::write(work.join("README.md"), "hello again\n").unwrap();
        git(&work, &["commit", "-q", "-am", "Second"]);
        git(&work, &["push", "-q", &url, "main"]);
        let clone = folder.join("clone-v2");
        git(&clone, &["pull", "-q", "--ff-only"]);
        assert_eq!(git(&clone, &["rev-parse", "HEAD"]), git(&work, &["rev-parse", "HEAD"]));
    })
    .await
    .unwrap();

    let (_, body) = call(&router, "GET", "/api/v1/repos", None).await;
    assert_eq!(body, r#"[{"owner":"ada","name":"notes","path":"/ada/notes.git"}]"#);
}
