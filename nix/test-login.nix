# SPDX-License-Identifier: AGPL-3.0-or-later
# Logging in with a kernoid: one machine with kernoid, one with plektaro, both from their modules and behind TLS, and
# one with a browser. A person logs in, takes a handle, pushes, logs out – which ends the session at both – and is
# logged out when kernoid ends the session (back-channel logout). `checks.<system>.login`, as nix/test.nix.
{ lib, ... }:

let
  # The certificates of a private authority, which all machines trust.
  certificates =
    pkgs:
    pkgs.runCommand "certificates" { nativeBuildInputs = [ pkgs.minica ]; } ''
      mkdir $out && cd $out
      for name in login.example.org code.example.org; do
        minica --ca-cert ca.pem --ca-key ca.key --domains $name
      done
      chmod -R a+rX .
    '';

  proxy = pkgs: name: port: {
    services.caddy = {
      enable = true;
      virtualHosts."https://${name}".extraConfig = ''
        tls ${certificates pkgs}/${name}/cert.pem ${certificates pkgs}/${name}/key.pem
        reverse_proxy 127.0.0.1:${toString port}
      '';
    };
    networking.firewall.allowedTCPPorts = [ 443 ];
  };
in
{
  name = "plektaro-login";

  defaults =
    { nodes, pkgs, ... }:
    {
      security.pki.certificateFiles = [ "${certificates pkgs}/ca.pem" ];
      networking.hosts = {
        ${nodes.login.networking.primaryIPAddress} = [ "login.example.org" ];
        ${nodes.code.networking.primaryIPAddress} = [ "code.example.org" ];
      };
    };

  nodes.login =
    { pkgs, ... }:
    {
      imports = [ (proxy pkgs "login.example.org" 8080) ];
      virtualisation.memorySize = 2048;
      # For this test only.
      environment.etc."kernoid/secrets.env" = {
        mode = "0400";
        text = "KERNOID__ENCRYPTION__MAIN_KEY=000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
      };
      services.kernoid = {
        enable = true;
        environmentFiles = [ "/etc/kernoid/secrets.env" ];
        bootstrap = {
          host = "login.example.org";
          domain = "example.org";
          administrator = "ada@example.org";
        };
        settings = {
          blob.kind = "folder";
          # The machines' addresses are private ones, which kernoid does not reach otherwise.
          outbound.allow_private_networks = true;
        };
      };
    };

  nodes.code =
    { pkgs, ... }:
    {
      imports = [ (proxy pkgs "code.example.org" 18100) ];
      services.plektaro = {
        enable = true;
        publicUrl = "https://code.example.org";
        oidc = {
          issuer = "https://login.example.org";
          clientSecretFile = "/run/oidc-secret";
        };
        # kernoid names the application's id when it is registered.
        environmentFile = "/run/plektaro.env";
        extraFlags = [ "--oidc-allow-private" ];
      };
      # Started once the application is registered.
      systemd.services.plektaro.wantedBy = lib.mkForce [ ];
    };

  nodes.browser =
    { pkgs, ... }:
    {
      virtualisation.memorySize = 2048;
      programs.firefox = {
        enable = true;
        policies.Certificates.Install = [ "${certificates pkgs}/ca.pem" ];
      };
      environment.systemPackages = [
        pkgs.git
        (pkgs.writers.writePython3Bin "person"
          {
            libraries = [ pkgs.python3Packages.selenium ];
            flakeIgnore = [ "E501" ];
          }
          ''
            import json
            import sys
            from selenium import webdriver
            from selenium.common.exceptions import StaleElementReferenceException
            from selenium.webdriver.common.by import By
            from selenium.webdriver.firefox.options import Options
            from selenium.webdriver.firefox.service import Service
            from selenium.webdriver.support.ui import WebDriverWait

            CODE = "https://code.example.org/"
            options = Options()
            options.add_argument("--headless")
            options.binary_location = "/run/current-system/sw/bin/firefox"
            browser = webdriver.Firefox(options=options, service=Service("${lib.getExe pkgs.geckodriver}"))
            browser.set_script_timeout(30)


            def until(what, condition):
                """Waits; a page that replaces an element while it is looked at is looked at again."""
                print(what, file=sys.stderr)
                return WebDriverWait(browser, 60, ignored_exceptions=[StaleElementReferenceException]).until(lambda _: condition(), what)


            def use(what, find, action):
                """Waits for an element and clicks or fills it."""
                def used():
                    element = find()
                    if element is None or not element.is_enabled():
                        return False
                    action(element)
                    return True
                until(what, used)


            def one(css):
                found = [e for e in browser.find_elements(By.CSS_SELECTOR, css) if e.is_displayed()]
                return found[0] if found else None


            def named(tag, text):
                return next((e for e in browser.find_elements(By.TAG_NAME, tag) if e.text == text), None)


            def call(method, path, body=None):
                """The status and the body of an answer, asked for as the web app does."""
                return browser.execute_async_script("""
                    const [method, path, body, done] = arguments;
                    fetch(path, { method, body: body && JSON.stringify(body),
                      headers: { "kernoid-csrf": "1", "content-type": "application/json" } })
                      .then(async (answer) => done([answer.status, await answer.text()]), (e) => done([0, String(e)]));
                """, method, path, body)


            def header(cookies):
                return "; ".join(f"{c['name']}={c['value']}" for c in cookies)


            def log_in():
                use("the link to log in", lambda: named("a", "Log in"), lambda e: e.click())
                use("kernoid asks who it is", lambda: one("input[name=address]"), lambda e: e.send_keys("ada@example.org"))
                assert browser.current_url.startswith("https://login.example.org/"), browser.current_url
                use("the button to go on", lambda: one("button[type=submit]"), lambda e: e.click())
                use("kernoid asks for the password", lambda: one("input[name=password]"), lambda e: e.send_keys("correct horse battery staple"))
                use("the button to go on", lambda: one("button[type=submit]"), lambda e: e.click())
                until("back at plektaro", lambda: browser.current_url.startswith(CODE))


            try:
                browser.get(CODE)
                log_in()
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
                log_in()
                until("the same account", lambda: named("a", "ada"))
                assert not one("input[aria-label=Handle]")

                print(json.dumps({"token": token, "before": header(before), "now": header(browser.get_cookies())}))
            except Exception:
                print(browser.current_url, browser.find_element(By.TAG_NAME, "body").text, file=sys.stderr)
                raise
            finally:
                browser.quit()
          ''
        )
      ];
    };

  testScript = ''
    import json
    import re

    start_all()
    login.wait_for_unit("kernoid.service")
    login.wait_for_unit("caddy.service")
    code.wait_for_unit("caddy.service")
    browser.wait_for_unit("multi-user.target")
    browser.wait_until_succeeds("curl -sSf https://login.example.org/.well-known/openid-configuration")


    def kernoid(command, given=""):
        return login.succeed(f"printf %s '{given}' | kernoid-admin {command}")


    def id_in(text):
        found = re.search(r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", text)
        assert found, text
        return found.group()


    with subtest("plektaro is registered as docs/server.md says"):
        login.wait_until_succeeds("test -s /var/lib/kernoid/bootstrap")
        instance = id_in(kernoid("instance list"))
        tenant = id_in(kernoid(f"tenant list {instance}"))
        ada = id_in(next(l for l in kernoid(f"account list {tenant}").splitlines() if "ada@example.org" in l))
        kernoid(f"account password {ada}", "correct horse battery staple")
        project = id_in(kernoid(f"project add {tenant} --name Code"))
        secret = "0123456789abcdef" * 4
        client = id_in(kernoid(
            f"app add {project} --name plektaro --secret-stdin"
            " --redirect-uri https://code.example.org/auth/callback"
            " --post-logout-redirect-uri https://code.example.org/",
            secret,
        ))
        kernoid(f"app set-options {client} --backchannel-logout-uri https://code.example.org/auth/backchannel-logout")
        # Root's alone: systemd hands it to the server.
        code.succeed(f"install -m 0400 /dev/null /run/oidc-secret && echo {secret} > /run/oidc-secret")
        code.succeed(f"echo PLEKTARO_OIDC_CLIENT_ID={client} > /run/plektaro.env")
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
  '';
}
