# SPDX-License-Identifier: AGPL-3.0-or-later
# What the tests with a kernoid share: a private authority, a proxy with TLS, the machine with kernoid, and programs that
# do in a browser what a person does.
{ lib }:

let
  # The certificates of a private authority, which all machines trust.
  certificates =
    pkgs:
    pkgs.runCommand "certificates" { nativeBuildInputs = [ pkgs.minica ]; } ''
      mkdir $out && cd $out
      for name in login code docs; do
        minica --ca-cert ca.pem --ca-key ca.key --domains $name.example.org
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
  inherit certificates proxy;

  # Every machine trusts the authority and finds the others under their public names.
  everywhere =
    names:
    { nodes, pkgs, ... }:
    {
      security.pki.certificateFiles = [ "${certificates pkgs}/ca.pem" ];
      networking.hosts = lib.listToAttrs (
        map (
          name: lib.nameValuePair nodes.${name}.networking.primaryIPAddress [ "${name}.example.org" ]
        ) names
      );
    };

  login =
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

  # Its application's id and secret come from files that `register` in test-lib.py writes.
  code =
    { pkgs, ... }:
    {
      imports = [ (proxy pkgs "code.example.org" 18100) ];
      services.plektaro = {
        enable = true;
        publicUrl = "https://code.example.org";
        oidc = {
          issuer = "https://login.example.org";
          clientSecretFile = "/run/app/secret";
        };
        environmentFile = "/run/app/env";
        extraFlags = [ "--oidc-allow-private" ];
      };
      # Started once the application is registered.
      systemd.services.plektaro.wantedBy = lib.mkForce [ ];
    };

  firefox =
    { pkgs, ... }:
    {
      virtualisation.memorySize = 2048;
      programs.firefox = {
        enable = true;
        policies.Certificates.Install = [ "${certificates pkgs}/ca.pem" ];
      };
    };

  # For test scripts: people and applications of the kernoid.
  python = builtins.readFile ./test-lib.py;

  # A program `name` that has a browser and helpers for it, and does `script`.
  person =
    pkgs: name: script:
    pkgs.writers.writePython3Bin name
      {
        libraries = [ pkgs.python3Packages.selenium ];
        # Not every script uses all of the helpers and what they import.
        flakeIgnore = [
          "E501"
          "F401"
        ];
      }
      (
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
              """The status and the body of an answer, asked for as the web app does; a text is sent as it is."""
              return browser.execute_async_script("""
                  const [method, path, body, done] = arguments;
                  fetch(path, { method, body: typeof body === "string" ? body : body && JSON.stringify(body),
                    headers: { "kernoid-csrf": "1", "content-type": typeof body === "string" ? "text/plain" : "application/json" } })
                    .then(async (answer) => done([answer.status, await answer.text()]), (e) => done([0, String(e)]));
              """, method, path, body)


          def header(cookies):
              return "; ".join(f"{c['name']}={c['value']}" for c in cookies)


          def log_in(handle):
              use("the link to log in", lambda: named("a", "Log in"), lambda e: e.click())
              use("kernoid asks who it is", lambda: one("input[name=address]"), lambda e: e.send_keys(f"{handle}@example.org"))
              assert browser.current_url.startswith("https://login.example.org/"), browser.current_url
              use("the button to go on", lambda: one("button[type=submit]"), lambda e: e.click())
              use("kernoid asks for the password", lambda: one("input[name=password]"), lambda e: e.send_keys("correct horse battery staple"))
              use("the button to go on", lambda: one("button[type=submit]"), lambda e: e.click())
              until("back at plektaro", lambda: browser.current_url.startswith(CODE))


          try:
        ''
        + lib.concatMapStrings (line: if line == "" then "\n" else "    ${line}\n") (
          lib.splitString "\n" (lib.removeSuffix "\n" script)
        )
        + ''
          except Exception:
              print(browser.current_url, browser.find_element(By.TAG_NAME, "body").text, file=sys.stderr)
              raise
          finally:
              browser.quit()
        ''
      );
}
