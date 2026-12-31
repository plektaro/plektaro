// SPDX-License-Identifier: AGPL-3.0-or-later
//! The people of the OpenID provider's directory, as it sends them with SCIM 2.0 (RFC 7643, 7644): `/scim/v2/Users`. It
//! says who is active; who is not gets in with nothing ([`People`]). No account is made here: a person makes theirs at
//! their first login, with the handle they choose. Kept is what this needs – the login (`externalId`, which must be the
//! `sub` of the provider's logins, as kernoid's is), `userName`, `displayName`, `active`; the rest is taken and not kept.
//! OPEN: groups (teams), deleting accounts, more than one directory.

use std::{fmt, sync::Arc};

use axum::{
    Router,
    body::Bytes,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::get,
};
use plektaro_service::{Accounts, People, Person, PersonError, Wanted};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const USER: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
/// The most of a list in one answer.
const PAGE: u32 = 200;
const NAME_MAX: usize = 1024;

/// Where the directory sends to, with its token.
#[derive(Clone)]
pub struct Directory {
    people: People,
    /// The SHA-256 of the token it sends.
    token: [u8; 32],
}

impl fmt::Debug for Directory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Directory").field("people", &self.people).finish_non_exhaustive()
    }
}

impl Directory {
    /// The directory of the provider `issuer`, which logs in with `token`: at least 32 characters.
    pub fn new(accounts: &Accounts, issuer: &str, token: &str) -> Result<Self, String> {
        let plain = |b: u8| b.is_ascii_graphic();
        if token.len() < 32 || !token.bytes().all(plain) {
            return Err("the token of SCIM needs at least 32 characters, without spaces: openssl rand -hex 32".into());
        }
        let people = People::new(accounts.database().clone(), issuer);
        Ok(Directory { people, token: Sha256::digest(token).into() })
    }

    /// Its routes, below `/scim/v2`.
    pub fn routes(self) -> Router {
        let directory = Arc::new(self);
        let nothing = || async { Refusal(StatusCode::NOT_FOUND, None, "only Users are kept here".into()) };
        Router::new()
            .route("/scim/v2/ServiceProviderConfig", get(config))
            .route("/scim/v2/Users", get(list).post(create))
            .route("/scim/v2/Users/{id}", get(one).put(replace).patch(change).delete(remove))
            .route("/scim/v2/{*rest}", axum::routing::any(nothing))
            .layer(from_fn_with_state(directory.clone(), known))
            .with_state(directory)
    }
}

/// An answer that went wrong (RFC 7644, 3.12): the status, its `scimType` and what to say.
#[derive(Debug)]
struct Refusal(StatusCode, Option<&'static str>, String);

impl Refusal {
    fn invalid(what: &str) -> Self {
        Refusal(StatusCode::BAD_REQUEST, Some("invalidValue"), what.into())
    }
}

impl From<PersonError> for Refusal {
    fn from(error: PersonError) -> Self {
        match error {
            PersonError::Exists => Refusal(StatusCode::CONFLICT, Some("uniqueness"), error.to_string()),
            PersonError::NotFound => Refusal(StatusCode::NOT_FOUND, None, error.to_string()),
            PersonError::Database(_) | PersonError::Random => {
                eprintln!("plektaro: {error}");
                Refusal(StatusCode::INTERNAL_SERVER_ERROR, None, "the server's database failed".into())
            }
        }
    }
}

fn answer(status: StatusCode, body: &Value) -> Response {
    (status, [(header::CONTENT_TYPE, "application/scim+json")], body.to_string()).into_response()
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let Refusal(status, kind, detail) = self;
        let mut body = json!({ "schemas": ["urn:ietf:params:scim:api:messages:2.0:Error"],
            "status": status.as_u16().to_string(), "detail": detail });
        if let Some(kind) = kind {
            body["scimType"] = kind.into();
        }
        answer(status, &body)
    }
}

/// Lets in who has the directory's token, and no one else.
async fn known(State(directory): State<Arc<Directory>>, request: Request, next: Next) -> Response {
    let given = request.headers().get(header::AUTHORIZATION).and_then(|value| value.to_str().ok());
    let token =
        given.and_then(|value| value.split_once(' ')).filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"));
    // Of the hashes, how long the comparison takes says nothing.
    match token.is_some_and(|(_, token)| Sha256::digest(token.trim())[..] == directory.token) {
        true => next.run(request).await,
        false => {
            let refusal = Refusal(StatusCode::UNAUTHORIZED, None, "send the directory's token".into());
            ([(header::WWW_AUTHENTICATE, "Bearer")], refusal).into_response()
        }
    }
}

async fn config() -> Response {
    let no = json!({ "supported": false });
    let body = json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
        "patch": { "supported": true },
        "bulk": { "supported": false, "maxOperations": 0, "maxPayloadSize": 0 },
        "filter": { "supported": true, "maxResults": PAGE },
        "changePassword": no, "sort": no, "etag": no,
        "authenticationSchemes": [{ "type": "oauthbearertoken", "name": "Bearer token",
            "description": "The token the server was given", "primary": true }],
    });
    answer(StatusCode::OK, &body)
}

fn resource(person: &Person) -> Value {
    let mut user = json!({ "schemas": [USER], "id": person.id, "externalId": person.subject, "userName": person.user_name,
        "active": person.active, "meta": { "resourceType": "User" } });
    if let Some(name) = &person.display_name {
        user["displayName"] = name.as_str().into();
    }
    user
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    filter: Option<String>,
    start_index: Option<i64>,
    count: Option<i64>,
}

/// `externalId eq "…"` or `userName eq "…"`: how a directory looks for one of its people.
fn wanted(filter: &str) -> Option<Wanted> {
    let (attribute, rest) = filter.trim().split_once(' ')?;
    let (operator, value) = rest.trim_start().split_once(' ')?;
    let value: String = serde_json::from_str(value.trim()).ok()?;
    let attribute = attribute.strip_prefix(USER).and_then(|rest| rest.strip_prefix(':')).unwrap_or(attribute);
    match attribute.to_ascii_lowercase().as_str() {
        _ if !operator.eq_ignore_ascii_case("eq") => None,
        "externalid" => Some(Wanted::Subject(value)),
        "username" => Some(Wanted::UserName(value)),
        _ => None,
    }
}

async fn list(State(to): State<Arc<Directory>>, Query(query): Query<ListQuery>) -> Result<Response, Refusal> {
    let wanted = match query.filter.as_deref() {
        None => Wanted::Everyone,
        Some(filter) => wanted(filter).ok_or_else(|| {
            let what = "a filter is externalId eq \"…\" or userName eq \"…\"";
            Refusal(StatusCode::BAD_REQUEST, Some("invalidFilter"), what.into())
        })?,
    };
    // Counted from 1; what is less is 1, or for the count none (RFC 7644, 3.4.2.4).
    let start = query.start_index.unwrap_or(1).clamp(1, i64::from(u32::MAX)) as u32;
    let count = query.count.unwrap_or(i64::from(PAGE)).clamp(0, i64::from(PAGE)) as u32;
    let (total, people) = to.people.list(&wanted, start - 1, count).await?;
    let body = json!({
        "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
        "totalResults": total, "startIndex": start, "itemsPerPage": people.len(),
        "Resources": people.iter().map(resource).collect::<Vec<_>>(),
    });
    Ok(answer(StatusCode::OK, &body))
}

async fn one(State(to): State<Arc<Directory>>, Path(id): Path<String>) -> Result<Response, Refusal> {
    Ok(answer(StatusCode::OK, &resource(&to.people.get(&id).await?)))
}

/// The JSON object of a request. Its type is asked for so that no page in a browser can send one.
fn object(headers: &HeaderMap, body: &[u8]) -> Result<Map<String, Value>, Refusal> {
    let kind = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let kind = kind.split(';').next().unwrap_or_default().trim();
    if !["application/scim+json", "application/json"].iter().any(|known| kind.eq_ignore_ascii_case(known)) {
        return Err(Refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, None, "expected application/scim+json".into()));
    }
    match serde_json::from_slice(body) {
        Ok(Value::Object(object)) => Ok(object),
        _ => Err(Refusal(StatusCode::BAD_REQUEST, Some("invalidSyntax"), "not a JSON object".into())),
    }
}

/// An attribute, whatever the case of its name (RFC 7643, 2.1).
fn member<'v>(object: &'v Map<String, Value>, name: &str) -> Option<&'v Value> {
    object.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value)
}

fn text(value: &Value, what: &str) -> Result<String, Refusal> {
    let text =
        value.as_str().filter(|text| (1..=NAME_MAX).contains(&text.len()) && !text.chars().any(char::is_control));
    text.map(str::to_owned).ok_or_else(|| Refusal::invalid(&format!("{what} is a text of up to {NAME_MAX} bytes")))
}

/// Sets one attribute of a person. Those that are not kept are taken all the same: a directory sends what it has.
fn set(person: &mut Person, name: &str, value: &Value) -> Result<(), Refusal> {
    let name = name.strip_prefix(USER).and_then(|rest| rest.strip_prefix(':')).unwrap_or(name);
    match name.to_ascii_lowercase().as_str() {
        "active" => {
            // Some send the word as a text.
            person.active = match value {
                Value::Bool(active) => *active,
                Value::String(word) if word.eq_ignore_ascii_case("true") => true,
                Value::String(word) if word.eq_ignore_ascii_case("false") => false,
                _ => return Err(Refusal::invalid("active is true or false")),
            }
        }
        "username" => person.user_name = text(value, "userName")?,
        "displayname" if value.is_null() || value == "" => person.display_name = None,
        "displayname" => person.display_name = Some(text(value, "displayName")?),
        // Whose account it closes must not change under one id.
        "externalid" if value.as_str() != Some(&person.subject) => {
            return Err(Refusal(StatusCode::BAD_REQUEST, Some("mutability"), "externalId stays as it is".into()));
        }
        _ => {}
    }
    Ok(())
}

async fn create(State(to): State<Arc<Directory>>, headers: HeaderMap, body: Bytes) -> Result<Response, Refusal> {
    let new = object(&headers, &body)?;
    let needed = |name: &str| text(member(&new, name).unwrap_or(&Value::Null), name);
    let mut person = Person {
        id: String::new(),
        subject: needed("externalId")?,
        user_name: needed("userName")?,
        display_name: None,
        active: true,
    };
    for (name, value) in &new {
        set(&mut person, name, value)?;
    }
    let person =
        to.people.add(&person.subject, &person.user_name, person.display_name.as_deref(), person.active).await?;
    let location = format!("/scim/v2/Users/{}", person.id);
    Ok(([(header::LOCATION, location)], answer(StatusCode::CREATED, &resource(&person))).into_response())
}

/// All of a person anew. Without `active` they stay as they are: leaving it out must not let anyone in.
async fn replace(
    State(to): State<Arc<Directory>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let new = object(&headers, &body)?;
    let mut person = to.people.get(&id).await?;
    person.user_name = text(member(&new, "userName").unwrap_or(&Value::Null), "userName")?;
    person.display_name = None;
    for (name, value) in &new {
        set(&mut person, name, value)?;
    }
    to.people.change(&person).await?;
    Ok(answer(StatusCode::OK, &resource(&person)))
}

/// Some attributes of a person (RFC 7644, 3.5.2).
async fn change(
    State(to): State<Arc<Directory>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let patch = object(&headers, &body)?;
    let mut person = to.people.get(&id).await?;
    let operations = member(&patch, "Operations").and_then(Value::as_array);
    for operation in operations.ok_or_else(|| Refusal::invalid("a PATCH has Operations"))? {
        let operation = operation.as_object().ok_or_else(|| Refusal::invalid("an operation is an object"))?;
        let what = member(operation, "op").and_then(Value::as_str).unwrap_or_default().to_ascii_lowercase();
        let path = member(operation, "path").and_then(Value::as_str);
        let value = member(operation, "value").unwrap_or(&Value::Null);
        match (what.as_str(), path, value) {
            ("add" | "replace", Some(path), value) => set(&mut person, path, value)?,
            ("add" | "replace", None, Value::Object(values)) => {
                for (name, value) in values {
                    set(&mut person, name, value)?;
                }
            }
            // What must be there – `active` too – cannot be taken away: `set` refuses it.
            ("remove", Some(path), _) => set(&mut person, path, &Value::Null)?,
            _ => return Err(Refusal(StatusCode::BAD_REQUEST, Some("invalidSyntax"), "not an operation".into())),
        }
    }
    to.people.change(&person).await?;
    Ok(answer(StatusCode::OK, &resource(&person)))
}

async fn remove(State(to): State<Arc<Directory>>, Path(id): Path<String>) -> Result<StatusCode, Refusal> {
    to.people.remove(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const ISSUER: &str = "https://id.example.org";

    async fn send(router: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/scim/v2/{path}"))
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::CONTENT_TYPE, "application/scim+json")
            .body(if body.is_null() { Body::empty() } else { Body::from(body.to_string()) })
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let kind = response.headers().get(header::CONTENT_TYPE).cloned();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        if bytes.is_empty() {
            return (status, Value::Null);
        }
        assert_eq!(kind.unwrap(), "application/scim+json", "{method} {path}");
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[test]
    fn filters_name_one_person() {
        assert_eq!(wanted(r#"externalId eq "s \"1""#), Some(Wanted::Subject("s \"1".into())));
        assert_eq!(wanted(r#"USERNAME EQ "ada""#), Some(Wanted::UserName("ada".into())));
        let full = format!(r#"{USER}:userName eq "ada""#);
        assert_eq!(wanted(&full), Some(Wanted::UserName("ada".into())));
        for bad in [
            "",
            "userName",
            "userName pr",
            "userName ne \"ada\"",
            "id eq \"1\"",
            "userName eq ada",
            "userName eq \"a\" or active eq true",
        ] {
            assert_eq!(wanted(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn a_directory_closes_and_opens_accounts() {
        let folder = std::env::temp_dir().join(format!("plektaro-scim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let accounts = Accounts::connect(&folder, None).await.unwrap();
        assert!(Directory::new(&accounts, ISSUER, "short").is_err());
        let router = Directory::new(&accounts, ISSUER, TOKEN).unwrap().routes();
        let login = plektaro_service::Login { issuer: ISSUER.into(), subject: "s-1".into() };
        accounts.create("ada", None, Some(login)).await.unwrap();
        let token = accounts.add_token("ada", "git").await.unwrap().1;
        let gets_in = async || accounts.by_token(&token).await.is_ok();

        // Nobody else: no token, another one, one of a person here.
        for other in [None, Some(format!("Bearer {}", TOKEN.replace('0', "1"))), Some(format!("Bearer {token}"))] {
            for path in ["Users", "ServiceProviderConfig", "Groups"] {
                let mut request = Request::builder().uri(format!("/scim/v2/{path}"));
                if let Some(other) = &other {
                    request = request.header(header::AUTHORIZATION, other);
                }
                let response = router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{other:?} {path}");
            }
        }
        let (_, config) = send(&router, "GET", "ServiceProviderConfig", Value::Null).await;
        assert_eq!(config["patch"]["supported"], true);
        assert_eq!(send(&router, "GET", "Groups", Value::Null).await.0, StatusCode::NOT_FOUND);

        // As kernoid sends it: search, make, search again.
        let search = "Users?filter=externalId%20eq%20%22s-1%22";
        assert_eq!(send(&router, "GET", search, Value::Null).await.1["totalResults"], 0);
        let ada = json!({ "schemas": [USER], "userName": "ada@example.org", "externalId": "s-1", "active": true,
            "displayName": "Ada", "name": { "givenName": "Ada" }, "emails": [{ "value": "ada@example.org" }] });
        let (status, made) = send(&router, "POST", "Users", ada.clone()).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert!(made.get("emails").is_none() && made["displayName"] == "Ada", "{made}");
        assert_eq!(send(&router, "POST", "Users", ada.clone()).await.1["scimType"], "uniqueness");
        let (_, found) = send(&router, "GET", search, Value::Null).await;
        assert_eq!(found["Resources"][0], made);
        let at = format!("Users/{}", made["id"].as_str().unwrap());
        assert_eq!(send(&router, "GET", &at, Value::Null).await.1, made);
        assert!(gets_in().await);

        let patch = |operations: Value| json!({ "schemas": [], "Operations": operations });
        let active = |value: Value| patch(json!([{ "op": "Replace", "path": "active", "value": value }]));
        for (change, open) in [
            (active(json!(false)), false),
            (active(json!("True")), true),
            (patch(json!([{ "op": "replace", "value": { "active": "False", "title": "x" } }])), false),
            // What says nothing of it opens nothing.
            (
                patch(
                    json!([{ "op": "add", "path": "emails", "value": [] }, { "op": "remove", "path": "displayName" }]),
                ),
                false,
            ),
        ] {
            let (status, now) = send(&router, "PATCH", &at, change.clone()).await;
            assert_eq!(
                (status, now["active"].as_bool(), gets_in().await),
                (StatusCode::OK, Some(open), open),
                "{change}"
            );
        }
        let mut whole = ada.clone();
        whole.as_object_mut().unwrap().remove("active");
        assert_eq!(send(&router, "PUT", &at, whole).await.1["active"], false);
        assert_eq!(send(&router, "PUT", &at, ada.clone()).await.1["active"], true);
        assert!(gets_in().await);

        // Refused, and nothing changes – not even by what came before it in the same request.
        let close = json!({ "op": "replace", "path": "active", "value": false });
        for bad in [
            active(json!("perhaps")),
            patch(json!([close, { "op": "remove", "path": "active" }])),
            patch(json!([close, { "op": "replace", "path": "externalId", "value": "s-2" }])),
            patch(json!([close, { "op": "move", "path": "active" }])),
            json!({}),
        ] {
            assert_eq!(send(&router, "PATCH", &at, bad.clone()).await.0, StatusCode::BAD_REQUEST, "{bad}");
        }
        for bad in [json!({ "userName": "x" }), json!({ "externalId": "x" }), json!([])] {
            assert_eq!(send(&router, "POST", "Users", bad.clone()).await.0, StatusCode::BAD_REQUEST, "{bad}");
        }
        assert_eq!(
            send(&router, "GET", "Users?filter=active%20eq%20true", Value::Null).await.1["scimType"],
            "invalidFilter"
        );
        assert!(gets_in().await);

        let (_, page) = send(&router, "GET", "Users?startIndex=2&count=100", Value::Null).await;
        assert_eq!((&page["totalResults"], &page["itemsPerPage"]), (&json!(1), &json!(0)));
        assert_eq!(send(&router, "DELETE", &at, Value::Null).await.0, StatusCode::NO_CONTENT);
        assert_eq!(send(&router, "DELETE", &at, Value::Null).await.0, StatusCode::NOT_FOUND);
        assert!(!gets_in().await);
        assert_eq!(send(&router, "POST", "Users", ada).await.0, StatusCode::CREATED);
        assert!(gets_in().await);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
