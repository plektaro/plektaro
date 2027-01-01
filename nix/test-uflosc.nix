# SPDX-License-Identifier: AGPL-3.0-or-later
# plektaro as a virtual machine on a hypervisor of uflosc: planned over uflosc's API, reached at a web address with HTTPS
# and at a port for Git over SSH, with a login from a kernoid elsewhere. It is updated from the last release in place,
# imports a repository, keeps everything over a restart of the host, and is replaced by a machine from a new image and the
# encrypted copy of its backup.
# Needs KVM inside KVM: on Linux only.
{
  uflosc,
  machine,
  released,
}:
{ pkgs, lib, ... }:

let
  shared = import ./test-lib.nix { inherit lib; };
  certificates = shared.certificates pkgs;

  # The authority of the hypervisor's web addresses, instead of Let's Encrypt.
  authority = pkgs.runCommand "authority" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    mkdir $out
    openssl ecparam -name prime256v1 -genkey -noout -out $out/root.key
    openssl req -x509 -new -key $out/root.key -days 36500 -subj "/CN=For this test only" -out $out/root.crt
  '';

  # The machine as docs/server.md describes it, before the update and after it.
  machines =
    nodes:
    let
      settings = {
        services.plektaro = {
          publicUrl = "https://code.example.org";
          oidc = {
            issuer = "https://login.example.org";
            clientSecretFile = "/var/lib/secrets/secret";
          };
          # Here the application's id is known only when the test runs.
          environmentFile = "/var/lib/secrets/env";
          extraFlags = [ "--oidc-allow-private" ];
          backup.elsewhere = {
            repository = "rest:http://desk:8000/plektaro";
            passwordFile = "/var/lib/secrets/restic";
          };
        };
        # What the internet does elsewhere.
        security.pki.certificateFiles = [ "${certificates}/ca.pem" ];
        networking.hosts = {
          ${nodes.login.networking.primaryIPAddress} = [ "login.example.org" ];
          ${nodes.desk.networking.primaryIPAddress} = [ "desk" ];
        };
      };
    in
    {
      before =
        (machine [
          settings
          { services.plektaro.package = released; }
        ]).config.system.build;
      after = (machine [ settings ]).config.system.build;
    };

  # A GitHub with one repository of SHA-1, and nothing else.
  hub = pkgs.writers.writePython3Bin "hub" { flakeIgnore = [ "E501" ]; } ''
    import json
    from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

    HERE = "http://127.0.0.1:8099"


    class Hub(SimpleHTTPRequestHandler):
        def do_GET(self):
            path = self.path.split("?")[0]
            if not path.startswith("/api/"):
                return super().do_GET()
            said = []
            if path == "/api/repos/octo/notes":
                said = {"full_name": "octo/notes", "private": False, "default_branch": "main", "clone_url": f"{HERE}/notes.git"}
            said = json.dumps(said).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(said)))
            self.end_headers()
            self.wfile.write(said)


    ThreadingHTTPServer(("127.0.0.1", 8099), Hub).serve_forever()
  '';
in
{
  name = "plektaro-uflosc";

  defaults =
    { nodes, ... }:
    {
      imports = [ (shared.everywhere [ "login" ]) ];
      networking.hosts.${nodes.host.networking.primaryIPAddress} = [ "code.example.org" ];
    };

  nodes.login = shared.login;

  nodes.host =
    { nodes, ... }:
    {
      imports = [ uflosc.nixosModules.hypervisor ];
      networking.useNetworkd = true;
      virtualisation = {
        cores = 4;
        memorySize = 5120;
        diskSize = 32768;
        qemu.options = [ "-cpu host" ];
      };
      environment.systemPackages = [
        hub
        pkgs.git
        pkgs.jq
      ];
      uflosc.hypervisor = {
        enable = true;
        images."plektaro.nixos.server" = (machines nodes).before.uflosc-image;
        images."plektaro.nixos.new" = (machines nodes).after.uflosc-image;
      };
      # There is no internet, so the certificates are of an authority the desk trusts.
      uflosc.ways.authority = "internal";
      systemd.services.uflosc-ways.serviceConfig.ExecStartPre = "+${pkgs.writeShellScript "authority" ''
        to=/var/lib/uflosc-ways/pki/authorities/local
        [ -e $to/root.crt ] && exit
        mkdir -p $to
        cp ${authority}/root.crt $to/root.crt
        cp ${authority}/root.key $to/root.key
        chown -R --reference=/var/lib/uflosc-ways/. /var/lib/uflosc-ways/pki
        chmod -R u=rwX,go= /var/lib/uflosc-ways/pki
      ''}";
      # The update is built elsewhere and copied.
      system.extraDependencies = [ (machines nodes).after.toplevel ];
    };

  # A person with a browser and git; also where the backups are copied to.
  nodes.desk =
    { pkgs, ... }:
    {
      imports = [ shared.firefox ];
      security.pki.certificateFiles = [ "${authority}/root.crt" ];
      programs.firefox.policies.Certificates.Install = [ "${authority}/root.crt" ];
      services.restic.server = {
        enable = true;
        appendOnly = true;
        listenAddress = "8000";
        extraFlags = [ "--no-auth" ];
      };
      networking.firewall.allowedTCPPorts = [ 8000 ];
      programs.git.enable = true;
      environment.etc.gitconfig.text = lib.mkForce ''
        [user]
          name = Ada
          email = ada@example.org
        [init]
          defaultBranch = main
          defaultObjectFormat = sha256
      '';
      environment.systemPackages = [
        pkgs.git-lfs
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
          print(json.dumps({"token": json.loads(text)["token"], "now": header(browser.get_cookies())}))
        '')
      ];
    };

  testScript =
    { nodes, ... }:
    ''
      import json
      import shlex

      API = "http://127.0.0.1:18110/api/v1"
      HOST = "${nodes.host.networking.primaryIPAddress}"
      ARCH = "${pkgs.stdenv.hostPlatform.parsed.cpu.name}"
      NEW = "${(machines nodes).after.toplevel}"
      SITE = "https://code.example.org"
      OVER_SSH = "ssh://git@code.example.org:2222/ada/notes.git"
      DATA = "/var/lib/plektaro"
      SSH = "-i /root/key -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5"

      ${shared.python}

      class Machine:
          """A machine of uflosc, used from its host."""

          def __init__(self, name, recipe):
              self.plan = {
                  "name": name, "system": "nixos", "arch": ARCH, "cpus": 2, "memory_mib": 2048, "disk_gib": 8,
                  "host": here["id"], "recipe": recipe, "networks": [network["id"]], "ssh_keys": [key],
                  "ways": [{"name": "code.example.org", "port": 18100, "host": here["id"]}],
                  "ports": [{"host": here["id"], "outside": 2222, "inside": 22}],
              }
              vm = api("POST", "/vms", self.plan)
              self.id, self.address = vm["id"], vm["interfaces"][0]["address"]
              self.power(True)
              host.wait_until_succeeds(self.command("systemctl is-active sshd"), timeout=180)

          def power(self, on):
              api("PUT", f"/vms/{self.id}/power", {"on": on})

          def command(self, command, more=""):
              return f"ssh -n {SSH} {more} root@{self.address} {shlex.quote(command)}"

          def succeed(self, command, more=""):
              return host.succeed(self.command(command, more))

          def runs(self, system):
              assert self.succeed("readlink -f /run/current-system").strip() == system


      def api(method, path, body=None):
          data = f"-d {shlex.quote(json.dumps(body))}" if body is not None else ""
          status, said = host.execute(
              f"curl -sS --fail-with-body -X {method} -H 'kernoid-csrf: 1' -H 'content-type: application/json' {data} {API}{path}"
          )
          assert status == 0, f"{method} {path}: {said}"
          return json.loads(said) if said else None


      def ready(seconds=120):
          desk.wait_until_succeeds(f"curl -sSf {SITE}/api/v1/ready", timeout=seconds)


      def everything_there():
          desk.succeed("rm -rf clone && git clone -q $(git -C work remote get-url origin) clone && cmp work/big.bin clone/big.bin")
          assert desk.succeed("git -C clone rev-parse main") == desk.succeed("git -C work rev-parse main")
          said = desk.succeed(f"curl -sS -o /dev/null -w '%{{http_code}}' -b '{person['now']}' {SITE}/api/v1/user")
          assert said == "200", f"the login is lost: {said}"
          # The key of the server stays the same, or ssh refuses it.
          desk.wait_until_succeeds(f"git ls-remote {OVER_SSH} main | grep -q $(git -C work rev-parse main)", timeout=60)


      def copied(many):
          desk.wait_until_succeeds(f"test $(ls /var/lib/restic/plektaro/snapshots | wc -l) = {many}", timeout=120)
          host.wait_until_succeeds(code.command("systemctl show -P ActiveState restic-backups-plektaro | grep -x inactive"), timeout=120)


      start_all()
      host.wait_for_unit("multi-user.target")
      login.wait_for_unit("kernoid.service")
      desk.wait_until_succeeds("curl -sSf https://login.example.org/.well-known/openid-configuration")
      host.wait_until_succeeds(f"curl -s {API}/cloud | jq -e '.host_agents[0].facts.recipes | length == 2'", timeout=60)

      with subtest("the machine is planned with a web address, made and started"):
          host.succeed("ssh-keygen -q -t ed25519 -N \"\" -f /root/key")
          key = host.succeed("cat /root/key.pub").strip()
          here = api("GET", "/cloud")["hosts"][0]
          api("PUT", f"/hosts/{here['id']}", {
              "name": here["name"], "system": "linux", "arch": ARCH, "driver": "hypervisor", "endpoint": f"{HOST}:51820",
          })
          # The others here have private addresses, which "internet" would keep it from.
          network = api("POST", "/networks", {"name": "inside", "outside": "all"})
          code = Machine("code", "plektaro.nixos.server")

      with subtest("without the application's secret there is no server; with it there is"):
          assert code.succeed("systemctl is-active plektaro || true").strip() != "active"
          tenant = the_tenant()
          account(tenant, "ada")
          register(tenant, "plektaro", code, "code", "PLEKTARO_OIDC_CLIENT_ID={id}", folder="/var/lib/secrets")
          code.succeed("(umask 077; echo only for this test > /var/lib/secrets/restic) && chown git /var/lib/secrets/restic && chmod 711 /var/lib/secrets")
          code.succeed("sleep 10; systemctl restart plektaro")
          ready()

      with subtest("a login with kernoid, a push and a large file over the web address"):
          person = json.loads(desk.succeed("person"))
          desk.succeed("git lfs install --skip-repo && git init -q work && cd work && git lfs track '*.bin'")
          desk.succeed("cd work && head -c 30000000 /dev/urandom > big.bin && git add . && git commit -qm One")
          desk.succeed(f"cd work && git remote add origin https://ada:{person['token']}@code.example.org/ada/notes.git")
          desk.succeed("cd work && git push -q origin main")

      with subtest("git over SSH through a port of the host"):
          desk.succeed("mkdir -p -m 700 /root/.ssh && ssh-keygen -q -t ed25519 -N \"\" -f /root/.ssh/id_ed25519 && ssh-keygen -q -t ed25519 -N \"\" -f /root/other")
          added = json.dumps({"title": "desk", "key": desk.succeed("cat /root/.ssh/id_ed25519.pub").strip()})
          said = f"-H 'authorization: Bearer {person['token']}' -H 'content-type: application/json' -d {shlex.quote(added)}"
          desk.succeed(f"curl -sSf {said} {SITE}/api/v1/user/keys")
          keys = code.succeed("cat /etc/ssh/ssh_host_ed25519_key.pub").split()
          desk.succeed(f"echo '[code.example.org]:2222 {keys[0]} {keys[1]}' > /root/.ssh/known_hosts")
          desk.wait_until_succeeds(f"git ls-remote {OVER_SSH}", timeout=60)
          # Its large file goes over HTTPS, as with every remote of SSH.
          desk.succeed(f"GIT_LFS_SKIP_SMUDGE=1 git clone -q {OVER_SSH} over-ssh")
          desk.succeed("cd over-ssh && git commit -q --allow-empty -m Over && git push -q origin main && git -C ../work pull -q origin main")
          refused = desk.fail("ssh -n -p 2222 git@code.example.org id 2>&1")
          assert "only git upload-pack and git receive-pack" in refused, refused
          everything_there()

      with subtest("strangers at that port keep nobody out, though all come from the host's address"):
          other = "ssh -n -o BatchMode=yes -o IdentitiesOnly=yes -i /root/other -p 2222"
          for who in ["git", "root", "admin"] * 8:
              said = desk.fail(f"{other} {who}@code.example.org 2>&1")
              assert "Permission denied" in said, said
          desk.succeed(f"git ls-remote {OVER_SSH}")

      with subtest("from outside nothing but the web address and that port leads to it"):
          desk.fail(f"curl -s -m 5 http://{code.address}:18100/")
          desk.fail(f"curl -s -m 5 http://{HOST}:18100/")

      with subtest("an update from the last release, in place"):
          code.succeed("systemctl start plektaro-backup")
          copied(1)
          host.succeed(f"NIX_SSHOPTS='{SSH}' nix-copy-closure --to root@{code.address} {NEW}")
          code.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {NEW} && {NEW}/bin/switch-to-configuration switch")
          ready()
          code.runs(NEW)
          everything_there()
          desk.succeed("cd work && git commit -q --allow-empty -m Two && git push -q origin main")

      with subtest("the import of a repository with SHA-1"):
          host.succeed("mkdir /root/hub && cd /root/hub && git init -q -b main --object-format=sha1 old")
          host.succeed("cd /root/hub/old && git -c user.name=O -c user.email=o@example.org commit -q --allow-empty -m Old")
          host.succeed("cd /root/hub && git clone -q --bare old notes.git && git -C notes.git update-server-info")
          host.succeed("systemd-run --unit=hub --working-directory=/root/hub /run/current-system/sw/bin/hub")
          host.wait_for_open_port(8099)
          brought = f"plektaro import octo/notes --into ada/old --public --data {DATA} --api http://127.0.0.1:8099/api"
          said = code.succeed(f"cd /tmp && sudo -u git {brought} 2>&1", "-R 8099:127.0.0.1:8099")
          assert "converted to SHA-256: 1 commits" in said, said
          old = host.succeed("git -C /root/hub/old rev-parse main").strip()
          assert json.loads(desk.succeed(f"curl -sSf {SITE}/api/v1/repos/ada/old/commits/{old}"))["former"] == old

      with subtest("after a restart of the host it runs again, updated, with everything"):
          host.shutdown()
          host.start()
          ready(240)
          code.runs(NEW)
          everything_there()
          assert not code.succeed("systemctl --failed --plain --no-legend").strip()

      with subtest("a machine from a new image takes over, with the copy of the backup"):
          code.succeed("systemctl start plektaro-backup")
          copied(2)
          code.succeed("cd / && tar -cf /tmp/secrets.tar var/lib/secrets etc/ssh/ssh_host_*")
          host.succeed(f"scp {SSH} root@{code.address}:/tmp/secrets.tar /root/secrets.tar")
          code.power(False)
          host.wait_until_fails("systemctl is-active 'uflosc-vm@*'", timeout=150)
          api("PUT", f"/vms/{code.id}", code.plan | {"ways": [], "ports": []})
          code = Machine("code2", "plektaro.nixos.new")
          code.runs(NEW)
          host.succeed(f"scp {SSH} /root/secrets.tar root@{code.address}:/tmp/secrets.tar")
          code.succeed("systemctl stop plektaro && tar -C / -xf /tmp/secrets.tar && rm /tmp/secrets.tar && systemctl restart sshd")
          code.succeed("cd /tmp && sudo -u git restic-plektaro restore latest --target /var/tmp/back")
          backup = code.succeed("ls -d /var/tmp/back/var/backup/plektaro/plektaro-* | tail -n 1").strip()
          code.succeed(f"cd /tmp && sudo -u git plektaro restore {backup} --data {DATA} && rm -r /var/tmp/back")
          code.succeed("systemctl start plektaro")
          ready()
          everything_there()
          assert json.loads(desk.succeed(f"curl -sSf {SITE}/api/v1/repos/ada/old/commits/{old}"))["former"] == old
          desk.succeed("cd work && git commit -q --allow-empty -m Three && git push -q origin main")
          assert not code.succeed("systemctl --failed --plain --no-legend").strip()
    '';
}
