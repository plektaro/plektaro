# SPDX-License-Identifier: AGPL-3.0-or-later
# Logging in with a kernoid: one machine with kernoid, one with plektaro, both from their modules and behind TLS, and
# one with a browser. A person logs in, takes a handle, pushes, logs out – which ends the session at both – and is
# logged out when kernoid ends the session (back-channel logout). At last kernoid tells plektaro who is active (SCIM): whom
# it takes away, their token opens nothing any more. `checks.<system>.login`, as nix/test.nix.
{ lib, ... }:

let
  shared = import ./test-lib.nix { inherit lib; };
in
{
  name = "plektaro-login";

  defaults = shared.everywhere [
    "login"
    "code"
  ];

  nodes.login = shared.login;

  nodes.code = {
    imports = [ shared.code ];
    services.plektaro.scim.tokenFile = "/run/app/secret";
  };

  nodes.browser =
    { pkgs, ... }:
    {
      imports = [ shared.firefox ];
      environment.systemPackages = [
        pkgs.git
        (shared.person pkgs "person" ''
          browser.get(CODE)
          log_in("ada")
          use("plektaro asks for a handle", lambda: one("input[aria-label=Handle]"), lambda e: e.send_keys("ada"))
          use("the button to make the account", lambda: named("button", "Make my account"), lambda e: e.click())
          until("the account is there", lambda: named("a", "ada"))
          status, text = call("POST", "/api/v1/repos", {"owner": "ada", "name": "notes", "private": True})
          assert status == 201, text
          status, text = call("POST", "/api/v1/user/tokens", {"title": "git"})
          assert status == 201, text
          token = json.loads(text)["token"]

          before = browser.get_cookies()
          use("the button to log out", lambda: named("button", "Log out"), lambda e: e.click())
          until("logged out, at plektaro", lambda: browser.current_url == CODE and named("a", "Log in"))
          assert call("GET", "/api/v1/user")[0] == 401

          # kernoid's session ended too: it asks for the password again. The account is known now.
          log_in("ada")
          until("the same account", lambda: named("a", "ada"))
          assert not one("input[aria-label=Handle]")

          print(json.dumps({"token": token, "before": header(before), "now": header(browser.get_cookies())}))
        '')
      ];
    };

  testScript = ''
    import json

    start_all()
    login.wait_for_unit("kernoid.service")
    login.wait_for_unit("caddy.service")
    code.wait_for_unit("caddy.service")
    browser.wait_for_unit("multi-user.target")
    browser.wait_until_succeeds("curl -sSf https://login.example.org/.well-known/openid-configuration")


    ${shared.python}

    with subtest("plektaro is registered as docs/server.md says"):
        tenant = the_tenant()
        ada = account(tenant, "ada")
        register(tenant, "plektaro", code, "code", "PLEKTARO_OIDC_CLIENT_ID={id}", " --post-logout-redirect-uri https://code.example.org/")
        code.succeed("systemctl start plektaro")
        code.wait_for_open_port(18100)


    def status(cookies):
        return browser.succeed(
            f"curl -sS -o /dev/null -w '%{{http_code}}' -b '{cookies}' https://code.example.org/api/v1/user"
        )


    with subtest("logging in, out and in again, in a browser"):
        person = json.loads(browser.succeed("person"))
        assert status(person["before"]) == "401"
        assert status(person["now"]) == "200"

    with subtest("git with a token made after the login"):
        browser.succeed(
            "git init -q -b main --object-format=sha256 work && cd work"
            " && git -c user.name=Ada -c user.email=ada@example.org commit -q --allow-empty -m One"
            f" && git push -q https://ada:{person['token']}@code.example.org/ada/notes.git main"
        )

    with subtest("the login outlives a restart"):
        code.succeed("systemctl restart plektaro")
        code.wait_for_open_port(18100)
        assert status(person["now"]) == "200"

    with subtest("kernoid ends the session, and plektaro's ends with it"):
        kernoid(f"account password {ada}", "another horse battery staple")
        browser.wait_until_succeeds(
            f"test $(curl -sS -o /dev/null -w '%{{http_code}}' -b '{person['now']}' https://code.example.org/api/v1/user) = 401",
        )


    def token(status):
        """Waits until ada's token is answered so."""
        browser.wait_until_succeeds(
            "test $(curl -sS -o /dev/null -w '%{http_code}'"
            f" -H 'Authorization: Bearer {person['token']}' https://code.example.org/api/v1/user) = {status}",
            timeout=120,
        )


    with subtest("kernoid says who is active, and tokens go by it"):
        # Set up as docs/server.md says.
        lin = account(tenant, "lin")
        target = id_in(kernoid(
            f"scim-target add {tenant} Code https://code.example.org/scim/v2 --map displayName=display_name", SECRET
        ))
        for who in (ada, lin):
            kernoid(f"scim-target assign {target} --account {who}")
        kernoid(f"scim-target preview {target} --start")
        login.wait_until_succeeds(f"kernoid-admin scim-target activate {target}", timeout=120)
        login.wait_until_succeeds(
            f"test $(kernoid-admin scim-target objects {target} --state synced | wc -l) = 2", timeout=120
        )
        token(200)
        kernoid(f"scim-target unassign {target} --account {ada}")
        token(403)
        browser.fail(f"git ls-remote https://ada:{person['token']}@code.example.org/ada/notes.git")
        kernoid(f"scim-target assign {target} --account {ada}")
        token(200)
        # Someone who never logged in here, deactivated at kernoid: their login is closed before it has an account.
        kernoid(f"account deactivate {lin}")
        code.wait_until_succeeds(
            "test $(curl -sS -H 'Authorization: Bearer '$(cat /run/app/secret)"
            " http://127.0.0.1:18100/scim/v2/Users | grep -o '\"active\":false' | wc -l) = 1",
            timeout=120,
        )
  '';
}
