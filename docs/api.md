---
title: API
nav_order: 2
---

# The API

`plektaro serve` listens on `http://127.0.0.1:18100` unless told otherwise. It serves the web app at `/`, the API
under `/api/v1` and Git at `/<owner>/<name>.git`. Requests and answers are JSON; an error is `{"error": "…"}` with a
fitting status.

A program logs in with an access token, `Authorization: Bearer plk_…`. The web app logs in with the session of
`/auth/login`, and every request of it that changes something carries the header `kernoid-csrf`. See
[Running a server](server.md).

The full description in OpenAPI is [`api/openapi.json`](https://github.com/plektaro/plektaro/blob/main/api/openapi.json)
– generated from the code by `plektaro openapi`, and checked by CI to match it. A running server gives the same at
`/api/v1/openapi.json`.

| Method | Path | What |
|---|---|---|
| GET | `/api/v1/items` | every item |
| POST | `/api/v1/items` | adds an item: `{"title": "…"}` |
| DELETE | `/api/v1/items/{id}` | removes an item |
| GET | `/api/v1/server` | what the server offers: accounts, where to log in |
| GET, POST | `/api/v1/repos` | every repository; makes one: `{"owner": "…", "name": "…"}` |
| GET, POST | `/api/v1/user` | the caller's account; makes it after the first login: `{"handle": "…"}` |
| GET, POST | `/api/v1/user/keys` | SSH keys; adds one: `{"title": "…", "key": "ssh-ed25519 …"}` |
| DELETE | `/api/v1/user/keys/{id}` | removes a key |
| GET, POST | `/api/v1/user/tokens` | access tokens; makes one: `{"title": "…"}` – the answer shows it once |
| DELETE | `/api/v1/user/tokens/{id}` | removes a token |
