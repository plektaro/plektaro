// SPDX-License-Identifier: AGPL-3.0-or-later
// The client of the plektaro API, typed from api/openapi.json (`pnpm api` writes api-types.ts). Every request carries
// the header kernoid-csrf: with the session cookie, the server takes requests that change something only with it.
import { createClient } from "@kernoid/sdk/openapi";
import type { paths } from "./api-types";

export const CSRF = { "kernoid-csrf": "1" };

export const api = createClient<paths>({ baseUrl: "/", headers: CSRF });
