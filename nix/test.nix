# SPDX-License-Identifier: AGPL-3.0-or-later
# A server from the module and someone who uses it, each in a virtual machine: Git over HTTPS (through Caddy) and SSH,
# the backup and its encrypted copy on a third machine, a server lost and restored, a reboot. `nix flake check`, or on a plain copy of the source as
# docs/server.md says.
{ lib, ... }:

{
  name = "plektaro";

  nodes.server =
    { ... }:
    {
      services.plektaro = {
        enable = true;
        publicUrl = "https://server";
        backup = {
          enable = true;
          elsewhere.repository = "rest:http://elsewhere:8000/plektaro";
          elsewhere.passwordFile = "/etc/plektaro-backup-password";
          onFailure = [ "told.service" ];
        };
      };
      environment.etc.plektaro-backup-password = {
        text = "only for this test";
        user = "git";
        mode = "0400";
      };
      systemd.services.told.script = "echo a backup failed >> /root/told";
      services.openssh.enable = true;
      services.caddy = {
        enable = true;
        # A certificate of its own: the machines have no internet.
        globalConfig = "local_certs";
        virtualHosts."server".extraConfig = "reverse_proxy 127.0.0.1:18100";
      };
      networking.firewall.allowedTCPPorts = [ 443 ];
    };

  # A server from the files in setup/ instead of the module. NixOS has no /usr/bin, and gives units no PATH of their own.
  nodes.other =
    { pkgs, config, ... }:
    let
      program = config.services.plektaro.package;
    in
    {
      systemd.packages = [
        (pkgs.runCommand "units" { } ''
          mkdir -p $out/lib/systemd/system
          cp ${../setup}/plektaro*.service ${../setup}/plektaro*.timer $out/lib/systemd/system/
        '')
      ];
      systemd.services.plektaro.path = [ pkgs.gitMinimal ];
      systemd.services.plektaro-backup.path = [ pkgs.gitMinimal ];
      systemd.tmpfiles.rules = [
        "L+ /usr/local/bin/plektaro - - - - ${lib.getExe program}"
        "L+ /usr/bin/restic - - - - ${lib.getExe pkgs.restic}"
      ];
      environment.systemPackages = [ pkgs.restic ];
      users.users.git = {
        isSystemUser = true;
        group = "git";
      };
      users.groups.git = { };
    };

  # It takes backups, and lets nobody change or delete them. No login and no TLS, as only a test may have it.
  nodes.elsewhere = {
    services.restic.server = {
      enable = true;
      appendOnly = true;
      listenAddress = "8000";
      extraFlags = [ "--no-auth" ];
    };
    networking.firewall.allowedTCPPorts = [ 8000 ];
  };

  nodes.client =
    { pkgs, ... }:
    {
      environment.systemPackages = [ pkgs.git ];
      programs.git.enable = true;
      environment.etc.gitconfig.text = lib.mkForce ''
        [user]
          name = Ada
          email = ada@example.org
        [init]
          defaultBranch = main
          defaultObjectFormat = sha256
        [http]
          sslCAInfo = /root/ca.crt
      '';
      programs.ssh.extraConfig = ''
        Host server
          StrictHostKeyChecking accept-new
          IdentityFile /root/key
      '';
    };

  testScript = ''
    import json

    operator = "sudo -u git plektaro {} --data /var/lib/plektaro"


    def api(path, token=None, body=None, kind="application/json"):
        """The status and the body of an answer, asked for from the other machine."""
        command = f"curl -sS --cacert /root/ca.crt -w '\n%{{http_code}}' https://server{path}"
        if token:
            command += f" -H 'Authorization: Bearer {token}'"
        if body:
            command += f" -H 'Content-Type: {kind}' -d '{json.dumps(body)}'"
        text, status = client.succeed(command).rsplit("\n", 1)
        return int(status), text


    start_all()
    server.wait_for_unit("plektaro.service")
    server.wait_for_unit("caddy.service")
    server.wait_for_unit("sshd.service")
    server.wait_for_open_port(18100)
    server.succeed("curl -sSf http://127.0.0.1:18100/api/v1/ready")
    client.wait_for_unit("multi-user.target")

    root = "/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt"
    server.wait_for_file(root)
    client.succeed(f"cat > /root/ca.crt <<'X'\n{server.succeed(f'cat {root}')}\nX")

    with subtest("the operator makes an account"):
        server.succeed(operator.format("account") + " add ada")
        token = server.succeed(operator.format("account") + " token ada").strip()
        client.succeed("ssh-keygen -q -t ed25519 -N ''' -f /root/key")
        key = client.succeed("cat /root/key.pub").strip()
        server.succeed(f"echo '{key}' | " + operator.format("account") + " key ada -")
        status, _ = api("/api/v1/repos", token, {"owner": "ada", "name": "notes", "private": True})
        assert status == 201, status

    with subtest("git over HTTPS and SSH"):
        client.succeed("git init -q work && cd work && echo one > notes.txt && git add . && git commit -qm One")
        client.succeed(f"cd work && git push -q https://ada:{token}@server/ada/notes.git main")
        client.succeed("cd work && git commit -q --allow-empty -m Two && git push -q git@server:ada/notes.git main")
        client.succeed("git clone -q git@server:ada/notes.git clone && grep one clone/notes.txt")
        # The key runs git's two services, nothing else; root logs in as before, not through plektaro.
        refused = client.fail("ssh -n git@server id 2>&1")
        assert "only git upload-pack and git receive-pack" in refused, refused
        server.succeed("sshd -T -C user=root,host=x,addr=1.2.3.4 | grep -i '^authorizedkeyscommand none'")

    with subtest("Git LFS gets links of the public address"):
        batch = {"operation": "upload", "transfers": ["basic"], "objects": [{"oid": "0" * 64, "size": 1}]}
        status, text = api("/ada/notes.git/info/lfs/objects/batch", token, batch, "application/vnd.git-lfs+json")
        assert status == 200 and "https://server/ada/notes.git/info/lfs/" in text, text

    with subtest("a private repository stays private"):
        assert api("/api/v1/repos/ada/notes/refs")[0] == 404

    def backup_state():
        return server.succeed("curl -sS -w ' %{http_code}' http://127.0.0.1:18100/api/v1/backup").strip()


    with subtest("a backup that fails is noticed"):
        assert "no backup yet" in backup_state()
        server.succeed("mkdir -p /run/systemd/system/plektaro-backup.service.d")
        server.succeed("printf '[Service]\nInaccessiblePaths=/var/backup/plektaro\n' > /run/systemd/system/plektaro-backup.service.d/broken.conf")
        server.succeed("systemctl daemon-reload")
        server.fail("systemctl start plektaro-backup.service")
        server.wait_for_file("/root/told")
        assert "no backup yet" in backup_state()
        server.succeed("rm -r /run/systemd/system/plektaro-backup.service.d && systemctl daemon-reload")
        server.succeed("systemctl reset-failed plektaro-backup.service")

    with subtest("the backup's unit"):
        server.succeed("systemctl is-active plektaro-backup.timer")
        server.succeed("systemctl start plektaro-backup.service")
        backup = server.succeed("ls -d /var/backup/plektaro/plektaro-*").strip()
        server.succeed(f"test $(stat -c %U:%a {backup}) = git:700")

    restic = "sudo -u git restic-plektaro"
    # A backup of what never ends: it keeps its lock until it is stopped, and leaves nothing.
    held = "/run/current-system/sw/bin/restic-plektaro backup --stdin-from-command -- sleep 1000"
    copied = "systemctl show -P ActiveState restic-backups-plektaro | grep -x inactive"

    with subtest("its copy on the other machine, encrypted"):
        server.wait_until_succeeds(f"{restic} snapshots latest | grep /var/backup/plektaro", timeout=120)
        server.wait_until_succeeds(copied, timeout=120)
        assert server.succeed("systemctl show -P Result restic-backups-plektaro").strip() == "success"
        assert backup_state() == "204", backup_state()
        server.succeed("grep -raq 'git bundle' /var/backup/plektaro")
        elsewhere.succeed("test -n \"$(find /var/lib/restic/plektaro/data -type f)\"")
        elsewhere.fail("grep -raqE 'SQLite format 3|git bundle|backup.json' /var/lib/restic/plektaro")
        # Who breaks into the server cannot delete it.
        snapshots = json.loads(server.succeed(f"{restic} snapshots --json"))
        refused = server.fail(f"{restic} forget {snapshots[0]['id']} 2>&1")
        assert "403" in refused, refused
        assert len(json.loads(server.succeed(f"{restic} snapshots --json"))) == len(snapshots)

    with subtest("the units in setup/, as they are"):
        other.wait_for_unit("multi-user.target")
        other.succeed("install -d -o git -g git -m 700 /srv/plektaro /var/backups/plektaro && install -d /etc/plektaro")
        other.succeed("cp ${../setup}/plektaro.env /etc/plektaro/ && echo PLEKTARO_BACKUP_COPIES=true >> /etc/plektaro/plektaro.env")
        login = "RESTIC_REPOSITORY=rest:http://elsewhere:8000/other\nRESTIC_PASSWORD_FILE=/etc/plektaro/password"
        other.succeed(f"printf '{login}\n' > /etc/plektaro/restic.env")
        other.succeed("echo only for this test > /etc/plektaro/password && chown git /etc/plektaro/password")
        other.succeed("systemctl start plektaro && systemctl start plektaro-backup.timer")
        other.wait_for_open_port(18100)
        asks = "curl -sS -w '%{http_code}' http://127.0.0.1:18100/api/v1/backup"
        assert "no backup yet" in other.succeed(asks)
        other.succeed("systemctl start plektaro-backup")
        assert "on another machine yet" in other.succeed(asks)
        # Without a store there, the copy fails, and the server still says so.
        other.fail("systemctl start plektaro-backup-away")
        assert "on another machine yet" in other.succeed(asks)
        other.succeed("cd /tmp && sudo -u git env $(cat /etc/plektaro/restic.env) restic init")
        other.succeed("systemctl start plektaro-backup-away")
        assert other.succeed(asks) == "204"
        copies = "cd /tmp && sudo -u git env $(cat /etc/plektaro/restic.env) restic"
        other.succeed(f"{copies} --no-cache restore latest --target /tmp/back && ls /tmp/back/var/backups/plektaro/plektaro-*/backup.json")

    with subtest("a server lost with its backups, and restored from the other machine"):
        main = client.succeed("cd work && git rev-parse main").strip()
        server.succeed("systemctl stop plektaro && rm -r /var/lib/plektaro /var/backup/plektaro")
        server.succeed("systemd-tmpfiles --create")
        server.succeed(f"{restic} restore latest --target /tmp/back")
        server.succeed(f"sudo -u git plektaro restore /tmp/back{backup} --data /var/lib/plektaro")
        server.succeed("systemctl start plektaro")
        server.wait_for_open_port(18100)
        assert main in client.succeed("git ls-remote git@server:ada/notes.git main")
        assert api("/api/v1/repos/ada/notes/refs")[0] == 404
        client.succeed("cd work && git commit -q --allow-empty -m Three && git push -q git@server:ada/notes.git main")
        # Another one is at the copies when the next is made: it waits, and is made all the same.
        lock = "/var/lib/restic/plektaro/locks"
        server.succeed(f"systemd-run --unit=other --uid=git {held}")
        elsewhere.wait_until_succeeds(f"test -n \"$(ls {lock})\"", timeout=60)
        server.succeed("systemctl start plektaro-backup.service")
        server.wait_until_succeeds("journalctl -u restic-backups-plektaro | grep 'waiting up to 30m'", timeout=120)
        server.succeed("systemctl stop other")
        server.wait_until_succeeds(f"test $({restic} snapshots --json | grep -o short_id | wc -l) = 2", timeout=120)
        server.wait_until_succeeds(copied, timeout=120)

    with subtest("after a reboot"):
        server.shutdown()
        server.start()
        server.wait_for_unit("plektaro.service")
        server.wait_for_unit("sshd.service")
        server.wait_for_open_port(18100)
        main = client.succeed("cd work && git rev-parse main").strip()
        assert main in client.succeed("git ls-remote git@server:ada/notes.git main")
        assert not server.succeed("systemctl --failed --plain --no-legend").strip()
  '';
}
