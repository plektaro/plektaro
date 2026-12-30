# SPDX-License-Identifier: AGPL-3.0-or-later
# What falkOSS runs: kernoid, aktujo, plektaro and a runner, each on a machine of its own behind TLS, and two people at a
# fifth. They log in once for both programs; a change goes from a branch over a signed review to main, and out with a
# signed approval. plektaro starts as an earlier release and is updated on the way; each server is lost once and comes
# back from its backup. `checks.<system>.together`, as nix/test.nix.
{
  # aktujo's server, and plektaro as it was released before.
  aktujo,
  released,
}:
{ lib, ... }:

let
  shared = import ./test-lib.nix { inherit lib; };
in
{
  name = "plektaro-together";

  defaults = shared.everywhere [
    "login"
    "code"
    "docs"
  ];

  nodes.login = shared.login;

  nodes.code =
    { config, pkgs, ... }:
    {
      imports = [ shared.code ];
      services.plektaro.backup.enable = true;
      # Machines of tests cannot change to another configuration otherwise.
      system.switch.enable = true;
      # The operator tries backups here with the version they are of.
      environment.systemPackages = [
        (pkgs.writeShellScriptBin "plektaro-before" ''exec ${lib.getExe released} "$@"'')
      ];
      specialisation.before.configuration.services.plektaro.package = lib.mkForce released;
    };

  nodes.docs =
    { pkgs, ... }:
    {
      imports = [ (shared.proxy pkgs "docs.example.org" 8074) ];
      # It reads each file in a process of its own, within three quarters of the memory.
      virtualisation.memorySize = 4096;
      users.users.aktujo = {
        isSystemUser = true;
        group = "aktujo";
      };
      users.groups.aktujo = { };
      environment.etc."aktujo/server.toml".text = ''
        public_url = "https://docs.example.org"
        key_file = "/var/lib/aktujo-key/key"
        data = "/var/lib/aktujo"

        [http]
        listen = "127.0.0.1:8074"
        trusted_proxies = ["127.0.0.1/32"]

        [provider]
        issuer = "https://login.example.org"
        everyone = true
        allow_private = true
      '';
      systemd.services.aktujo = {
        serviceConfig = {
          ExecStart = "${lib.getExe aktujo} serve --config /etc/aktujo/server.toml";
          User = "aktujo";
          EnvironmentFile = "/run/app/env";
          StateDirectory = "aktujo aktujo-key";
          StateDirectoryMode = "0700";
        };
      };
    };

  nodes.runner = { config, ... }: {
    services.plektaro-runner = {
      enable = true;
      # The job that publishes a release calls it.
      packages = [ config.services.plektaro-runner.package ];
      server = "https://code.example.org";
      tokenFile = "/run/runner-token";
      capabilities = [ "test" ];
    };
    # Started once it has a token.
    systemd.services.plektaro-runner.wantedBy = lib.mkForce [ ];
  };

  nodes.desk =
    { config, pkgs, ... }:
    {
      imports = [ shared.firefox ];
      environment.systemPackages = [
        config.services.plektaro.package
        (pkgs.writeShellScriptBin "plektaro-before" ''exec ${lib.getExe released} "$@"'')
        pkgs.git
        # Logs in to plektaro, and is known to aktujo then.
        (shared.person pkgs "arrive" ''
          handle = sys.argv[1]
          browser.get(CODE)
          log_in(handle)
          use("plektaro asks for a handle", lambda: one("input[aria-label=Handle]"), lambda e: e.send_keys(handle))
          use("the button to make the account", lambda: named("button", "Make my account"), lambda e: e.click())
          until("the account is there", lambda: named("a", handle))
          status, text = call("POST", "/api/v1/user/tokens", {"title": "git"})
          assert status == 201, text
          token = json.loads(text)["token"]
          at_code = header(browser.get_cookies())

          browser.get("https://docs.example.org/aktujo/sign-in")
          until("at aktujo, without a password", lambda: browser.current_url.startswith("https://docs.example.org/"))
          status, text = call("GET", "/aktujo/api/v1/status")
          assert status == 200, text
          status, text = call("POST", "/aktujo/api/v1/spaces", {"name": f"Papers of {handle}"})
          assert status in (200, 201), text
          space = "/aktujo/api/v1/spaces/" + json.loads(text)["id"]
          status, text = call("POST", f"{space}/documents?name=lease.txt", f"The lease of {handle}")
          assert status in (200, 201), text
          document = f"{space}/documents/{json.loads(text)['document']}"
          print(json.dumps({"token": token, "code": at_code, "docs": header(browser.get_cookies()), "document": document}))
        '')
        # Logs in again: the password is asked for, the account is known.
        (shared.person pkgs "come-back" ''
          browser.get(CODE)
          log_in(sys.argv[1])
          until("the same account", lambda: named("a", sys.argv[1]))
          assert not one("input[aria-label=Handle]")
        '')
      ];
    };

  testScript = ''
    import json
    import shlex
    import time

    start_all()
    login.wait_for_unit("kernoid.service")
    for machine in (login, code, docs):
        machine.wait_for_unit("caddy.service")
    desk.wait_for_unit("multi-user.target")
    desk.wait_until_succeeds("curl -sSf https://login.example.org/.well-known/openid-configuration")


    ${shared.python}

    data = "--data /var/lib/plektaro"
    key = "/root/{}.key"
    # Lin does not update: her program stays the earlier release.
    program = {"ada": "plektaro", "lin": "plektaro-before"}


    def at(who, command):
        """What a person does in their clone."""
        return desk.succeed(f"cd /root/{who} && {command}")


    def plk(who, command):
        return at(who, f"{program[who]} {command}")


    def sign(who, event):
        plk(who, f"sign --key {key.format(who)} {shlex.quote(json.dumps(event))}")


    def push_log(who):
        """The server writes into the log too: what it wrote meanwhile is taken in first."""
        desk.wait_until_succeeds(
            f"cd /root/{who} && {program[who]} log pull && git push -q origin refs/plektaro/log:refs/plektaro/log", 60
        )


    def api(method, path, who="ada", body=None, status=200):
        command = f"curl -sS -X {method} -w '\n%{{http_code}}' -H 'Authorization: Bearer {people[who]['token']}'"
        if body is not None:
            command += f" -H 'Content-Type: application/json' -d {shlex.quote(json.dumps(body))}"
        text, got = desk.succeed(f"{command} https://code.example.org/api/v1{path}").rsplit("\n", 1)
        assert int(got) == status, f"{method} {path}: {got} {text}"
        return json.loads(text) if text else None


    def until(what, condition):
        for _ in range(120):
            found = condition()
            if found:
                return found
            time.sleep(1)
        raise Exception(f"not {what}")


    def job(commit, title, state):
        """The run of a commit, once its job is in a state."""
        def there():
            for run in api("GET", f"/repos/ada/notes/runs?commit={commit}"):
                run = api("GET", f"/repos/ada/notes/runs/{run['number']}")
                for one in run["jobs"]:
                    if one["title"] == title:
                        assert one["state"] == state or one["state"] not in ("done", "failed", "skipped"), run
                        if one["state"] == state:
                            return run["number"]
        return until(f"{title} {state} at {commit}", there)


    def change(name):
        """A change from Ada's branch to what runs in production; the new main."""
        at("ada", f"git checkout -q -b {name} origin/main && echo {name} >> notes.txt && mkdir -p .plektaro"
                  f" && cp /etc/plektaro-jobs/ci.toml .plektaro/ && git add . && git commit -q -s -m {name} && git push -q origin {name}")
        head = at("ada", "git rev-parse HEAD").strip()
        number = plk("ada", f"pr create --title {name} --key {key.format('ada')}").split()[0].lstrip("#")
        job(head, "test", "done")
        # Green, but nobody has looked at it.
        assert "0 of 1 reviews" in at("ada", f"! {program['ada']} pr merge {number} 2>&1")
        plk("lin", f"pr checkout {number}")
        assert ", signed" in plk("lin", f"pr review {number} --approve --key {key.format('lin')}")
        assert "merged" in plk("ada", f"pr merge {number}")
        at("ada", "git fetch -q origin")
        main = at("ada", "git rev-parse origin/main").strip()

        # Its deployment waits for Lin; then the runner gets the secret, which the log does not show.
        request = until("asked for", lambda: next(
            (d for d in api("GET", "/repos/ada/notes/deployments")["deployments"] if d["commit"] == main), None
        ))
        assert request["requester"] == "ada" and request["state"] == "waiting", request
        plk("lin", "log pull")
        sign("lin", {"kind": "approval", "request": request["id"]})
        push_log("lin")
        run = job(main, "deploy", "done")
        said = json.dumps(api("GET", f"/repos/ada/notes/runs/{run}/jobs/deploy/log"))
        assert "deployed with ***" in said and "hunter2" not in said, said
        # The server signs that a moment after the job ended; both clones are to have it.
        until("recorded as deployed", lambda: any(
            d["id"] == request["id"] and d["state"] == "done" for d in api("GET", "/repos/ada/notes/deployments")["deployments"]
        ))
        holds("ada", main)
        holds("lin", main)
        return main


    def holds(who, main):
        """Whoever has a clone can tell that main is what was agreed on."""
        plk(who, "log pull")
        at(who, "git checkout -q --detach && git fetch -q origin main:main")
        assert at(who, "git rev-parse main").strip() == main
        assert "\nvalid\n" in plk(who, "verify ref refs/heads/main")


    def backup():
        code.succeed("systemctl start plektaro-backup.service")
        return code.succeed("ls -d /var/backup/plektaro/plektaro-* | tail -n 1").strip()


    def reads(who):
        """The document a person put into aktujo, with the session they have there."""
        cookies = people[who]["docs"]
        document = people[who]["document"]
        return desk.succeed(f"curl -sSf -b '{cookies}' https://docs.example.org{document}/versions/1/file")


    with subtest("two people and two programs at one kernoid"):
        tenant = the_tenant()
        account(tenant, "ada")
        account(tenant, "lin")
        register(tenant, "plektaro", code, "code", "PLEKTARO_OIDC_CLIENT_ID={id}", " --post-logout-redirect-uri https://code.example.org/")
        register(tenant, "aktujo", docs, "docs",
                 "AKTUJO__PROVIDER__CLIENT_ID={id} AKTUJO__PROVIDER__CLIENT_SECRET={secret}")
        code.succeed("/run/booted-system/specialisation/before/bin/switch-to-configuration test")
        code.succeed("systemctl start plektaro")
        code.wait_for_open_port(18100)
        assert "${released}" in code.succeed("systemctl show -P ExecStart plektaro")
        docs.succeed("systemctl start aktujo")
        docs.wait_for_open_port(8074)

    with subtest("each logs in once, in a browser, and is known to both"):
        people = {who: json.loads(desk.succeed(f"arrive {who}")) for who in ("ada", "lin")}
        for who in people:
            assert reads(who) == f"The lease of {who}"
        # Lin's session does not open Ada's papers.
        desk.fail(
            f"curl -sSf -b '{people['lin']['docs']}' https://docs.example.org{people['ada']['document']}/versions/1/file"
        )

    with subtest("a work with rules: main takes what is green and reviewed, production what is approved"):
        api("POST", "/repos", body={"owner": "ada", "name": "notes", "private": True}, status=201)
        api("PUT", "/repos/ada/notes/collaborators/lin", body={"permission": "write"})
        desk.succeed("mkdir /etc/plektaro-jobs")
        jobs = """
            [job.test]
            requires = ["test"]
            run = "test -s notes.txt"

            [job.deploy]
            refs = ["refs/heads/main"]
            needs = ["test"]
            environment = "production"
            secrets = ["DEPLOY_KEY"]
            run = 'test -n "$DEPLOY_KEY" && echo "deployed with $DEPLOY_KEY"'
        """
        desk.succeed(f"echo {shlex.quote(jobs)} > /etc/plektaro-jobs/ci.toml")
        rules = {
            "rules": {"group": "maintainers"},
            "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada"], "reviewers": ["ada", "lin"]},
            "protect": [{"refs": "refs/heads/main", "reviews": {"group": "reviewers"}, "checks": ["test"]}],
            "environment": [{"name": "production", "commits": "refs/heads/main",
                             "approvals": {"group": "reviewers", "threshold": 1}, "valid_for": "PT1H"}],
        }
        desk.succeed(f"echo {shlex.quote(json.dumps(rules))} > /root/rules.json")
        public = {}
        for who in people:
            said = desk.succeed(f"{program[who]} key new --key {key.format(who)}")
            public[who] = next(l.removeprefix("public ") for l in said.splitlines() if l.startswith("public "))
        server = json.loads(desk.succeed("curl -sSf https://code.example.org/api/v1/server"))["key"]

        def clone(who):
            url = f"https://{who}:{people[who]['token']}@code.example.org/ada/notes.git"
            desk.succeed(f"git clone -q {url} /root/{who}")
            at(who, f"git config user.name {who} && git config user.email {who}@example.org")

        desk.succeed("git init -q -b main --object-format=sha256 /root/ada")
        at("ada", "git config user.name ada && git config user.email ada@example.org")
        at("ada", f"git remote add origin https://ada:{people['ada']['token']}@code.example.org/ada/notes.git")
        at("ada", "echo first > notes.txt && git add . && git commit -q -s -m First && git push -q origin main")
        plk("ada", f"init --key {key.format('ada')} --name notes --handle ada --rules /root/rules.json")
        sign("ada", {"kind": "key_added", "handle": "work", "device": "server", "public": server})
        sign("ada", {"kind": "person", "handle": "lin"})
        sign("ada", {"kind": "key_added", "handle": "lin", "device": "laptop", "public": public["lin"]})
        plk("ada", f"adopt --key {key.format('ada')} --local --yes")
        at("ada", "git push -q origin refs/plektaro/log:refs/plektaro/log")
        api("PUT", "/repos/ada/notes/secrets/production/DEPLOY_KEY", body={"value": "hunter2"}, status=204)
        clone("lin")
        token = api("POST", "/owners/ada/runners", body={"title": "runner"}, status=201)["token"]
        runner.succeed(f"install -m 0400 /dev/null /run/runner-token && echo {token} > /run/runner-token")
        runner.succeed("systemctl start plektaro-runner")

    with subtest("a change with the earlier release"):
        first = change("first")

    with subtest("the update, with everything still there"):
        old_backup = backup()
        code.succeed("/run/booted-system/bin/switch-to-configuration test")
        code.wait_for_unit("plektaro.service")
        code.wait_for_open_port(18100)
        assert "${released}" not in code.succeed("systemctl show -P ExecStart plektaro")
        holds("ada", first)
        # Nobody has to log in again, and the runner goes on by itself.
        for who in people:
            desk.succeed(f"curl -sSf -b '{people[who]['code']}' https://code.example.org/api/v1/user | grep {who}")
        # From now on the tests hand the deployment a file, which Lin approves with it.
        jobs = jobs.replace("test -s notes.txt", "cp notes.txt paper.txt").replace(
            "[job.deploy]", 'results = ["paper.txt"]\n\n            [job.deploy]'
        ).replace("run = 'test", "run = 'test \"$(cat notes.txt)\" = \"$(cat $PLEKTARO_RESULTS/test/paper.txt)\" && test")
        # And a tag publishes that file as a release, once approved.
        jobs = jobs.replace("[job.test]", '[job.test]\n            refs = ["refs/heads/*", "refs/tags/*"]')
        jobs += """
            [job.publish]
            refs = ["refs/tags/*"]
            needs = ["test"]
            environment = "production"
            secrets = ["RELEASE_TOKEN"]
            run = 'export PLEKTARO_SERVER=https://code.example.org PLEKTARO_TOKEN="$RELEASE_TOKEN"; plektaro release create "''${PLEKTARO_REF#refs/tags/}" --body "The paper" --file "$PLEKTARO_RESULTS/test/paper.txt"'
        """
        desk.succeed(f"echo {shlex.quote(jobs)} > /etc/plektaro-jobs/ci.toml")
        second = change("second")
        deployed = api("GET", "/repos/ada/notes/deployments")["deployments"][0]
        assert deployed["commit"] == second and len(deployed["results"]) == 1, deployed
        run = job(second, "deploy", "done")
        paper = desk.succeed(
            f"curl -sSf -H 'Authorization: Bearer {people['lin']['token']}'"
            f" https://code.example.org/api/v1/repos/ada/notes/runs/{run}/jobs/test/results/paper.txt | sha256sum"
        )
        assert paper.split()[0] == deployed["results"][0]["sha256"], paper

    with subtest("a release: a tag, the approval, and what was approved is what everyone gets"):
        secret = "/repos/ada/notes/secrets/production/RELEASE_TOKEN"
        api("PUT", secret, body={"value": people["ada"]["token"]}, status=204)
        at("ada", "git tag v1 origin/main && git push -q origin v1")
        request = until("asked for", lambda: next(
            (d for d in api("GET", "/repos/ada/notes/deployments")["deployments"] if d["state"] == "waiting"), None
        ))
        assert request["commit"] == second and api("GET", "/repos/ada/notes/releases") == [], request
        plk("lin", "log pull")
        sign("lin", {"kind": "approval", "request": request["id"]})
        push_log("lin")
        job(second, "publish", "done")


        def released(who="lin"):
            """The release's file and the repository's files at its tag, by their addresses; the file's SHA-256."""
            of = f"https://{who}:{people[who]['token']}@code.example.org/ada/notes"
            assert "second" in desk.succeed(f"curl -sSf {of}/archive/v1.tar.gz | tar -xzO notes-v1/notes.txt")
            return desk.succeed(f"curl -sSf {of}/releases/download/v1/paper.txt | sha256sum").split()[0]


        assert released() == request["results"][0]["sha256"] == paper.split()[0]
        desk.fail("curl -sSf https://code.example.org/ada/notes/releases/download/v1/paper.txt")

    with subtest("the way back: the backup from before the update, with the program it is of"):
        code.succeed(f"sudo -u git plektaro-before restore {old_backup} --data /tmp/back")
        code.succeed(
            "systemd-run --unit=before --uid=git --setenv=PATH=$PATH"
            " plektaro-before serve --data /tmp/back --port 18101"
        )
        code.wait_for_open_port(18101)
        url = f"http://ada:{people['ada']['token']}@127.0.0.1:18101/ada/notes.git"
        assert first in code.succeed(f"git ls-remote {url} refs/heads/main")
        code.succeed("systemctl stop before")
        code.succeed("rm -r /tmp/back")

    with subtest("plektaro is lost, with a change since its backup"):
        last_backup = backup()
        third = change("third")
        runner.succeed("systemctl stop plektaro-runner")
        code.succeed("systemctl stop plektaro && rm -r /var/lib/plektaro && systemd-tmpfiles --create")
        code.succeed(f"sudo -u git plektaro restore {last_backup} {data}")
        code.succeed("systemctl start plektaro")
        code.wait_for_open_port(18100)
        assert second in at("ada", "git ls-remote origin refs/heads/main")
        assert released() == paper.split()[0]
        # As docs/server.md says: whoever has the newest copy brings back what is missing.
        at("ada", "git push -q origin main refs/plektaro/log:refs/plektaro/log 'refs/plektaro/merged/*:refs/plektaro/merged/*'")
        holds("ada", third)
        holds("lin", third)
        runner.succeed("systemctl start plektaro-runner")
        change("fourth")

    with subtest("aktujo is lost: its folder and, apart from it, its key come back"):
        docs.succeed("systemctl stop aktujo")
        docs.succeed("tar -C /var/lib -cf /root/data.tar aktujo && tar -C /var/lib -cf /root/key.tar aktujo-key")
        docs.succeed("rm -r /var/lib/aktujo/* /var/lib/aktujo-key/*")
        docs.succeed("tar -C /var/lib -xf /root/data.tar && tar -C /var/lib -xf /root/key.tar")
        docs.succeed("systemctl start aktujo")
        docs.wait_for_open_port(8074)
        assert reads("ada") == "The lease of ada"

    with subtest("kernoid is lost: its database and its folder come back"):
        psql = "sudo -u postgres psql -v ON_ERROR_STOP=1"
        login.succeed("systemctl stop kernoid")
        login.succeed("sudo -u postgres pg_dump -Fc kernoid > /root/kernoid.dump")
        login.succeed("tar -C /var/lib -cf /root/kernoid.tar kernoid")
        login.succeed(f"{psql} -c 'DROP DATABASE kernoid WITH (FORCE)' && rm -r /var/lib/kernoid/*")
        login.succeed("systemctl restart kernoid-setup-database")
        login.succeed("sudo -u postgres pg_restore -d kernoid --exit-on-error < /root/kernoid.dump")
        login.succeed("tar -C /var/lib -xf /root/kernoid.tar")
        login.succeed("systemctl start kernoid")
        login.wait_for_open_port(8080)
        desk.wait_until_succeeds("curl -sSf https://login.example.org/.well-known/openid-configuration")
        desk.succeed("come-back lin")

    with subtest("nothing failed on the way"):
        for machine in (login, code, docs, runner):
            assert not machine.succeed("systemctl --failed --plain --no-legend").strip()
  '';
}
