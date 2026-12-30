// SPDX-License-Identifier: AGPL-3.0-or-later
// Who uses the web app, and what the server offers.
import { api } from "./api";
import type { components } from "./api-types";

type User = components["schemas"]["UserView"];

export const session = $state({
  /** Whether the server has accounts; without, everyone may do everything. */
  accounts: false,
  /** Where to log in, if the server has an OpenID provider. */
  login: null as string | null,
  user: null as User | null,
  /** Logged in at the provider, without an account here yet. */
  newcomer: false,
  /** What is wrong with the server's backups, if it watches them. */
  backupProblem: null as string | null,
  loaded: false,
});

export async function loadSession() {
  const { data: server } = await api.GET("/api/v1/server");
  session.accounts = server?.accounts ?? false;
  session.login = server?.login ?? null;
  session.backupProblem = server?.backup_problem ?? null;
  // Only a provider gives a browser a session; without one there is nobody to ask about.
  if (session.accounts && session.login !== null) {
    const { data, response } = await api.GET("/api/v1/user");
    session.user = data ?? null;
    session.newcomer = response.status === 404;
  }
  session.loaded = true;
}

/** Whether the web app may make and change things: someone is logged in, or the server is open. */
export function mayChange() {
  return !session.accounts || session.user !== null;
}
