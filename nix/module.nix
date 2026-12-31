# SPDX-License-Identifier: AGPL-3.0-or-later
# A server on NixOS: the service, its nightly backup and Git over SSH, as setup/ does it elsewhere. TLS is the proxy's,
# such as services.caddy.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.plektaro;
  inherit (cfg.backup) elsewhere;
  inherit (lib)
    getExe
    mkEnableOption
    mkIf
    mkOption
    optionalAttrs
    types
    ;
  # The newest git of nixpkgs; an older one than plektaro asks for keeps the server from starting.
  path = [ cfg.git ];

  environment =
    lib.filterAttrs (_: value: value != null) {
      PLEKTARO_PUBLIC_URL = cfg.publicUrl;
      PLEKTARO_OIDC_ISSUER = cfg.oidc.issuer;
      PLEKTARO_BLOBS = cfg.blobs;
    }
    // optionalAttrs cfg.backup.enable {
      PLEKTARO_BACKUP_WITHIN = toString cfg.backup.within;
      PLEKTARO_BACKUP_COPIES = lib.boolToString (elsewhere.repository != null);
    }
    // optionalAttrs (cfg.oidc.issuer != null) { PLEKTARO_OIDC_CLIENT_ID = cfg.oidc.clientId; }
    // optionalAttrs (cfg.oidc.clientSecretFile != null) {
      # Read by systemd as root, so that the file need not be the server's.
      PLEKTARO_OIDC_CLIENT_SECRET_FILE = "%d/oidc-secret";
    }
    // optionalAttrs (cfg.scim.tokenFile != null) { PLEKTARO_SCIM_TOKEN_FILE = "%d/scim-token"; }
    // {
      PLEKTARO_MAX_PUSH = toString cfg.limits.push;
      PLEKTARO_MAX_OWNER = toString cfg.limits.owner;
      PLEKTARO_MAX_RUNS = toString cfg.limits.runs;
      PLEKTARO_MAX_LOGS = toString cfg.limits.logs;
      PLEKTARO_MAX_REQUESTS = toString cfg.limits.requests;
      PLEKTARO_MAX_GIT = toString cfg.limits.git;
      PLEKTARO_TRUSTED_PROXIES = lib.concatStringsSep "," cfg.trustedProxies;
    };

  hardening = {
    User = cfg.user;
    Group = cfg.group;
    UMask = "0077";
    ProtectSystem = "strict";
    ProtectHome = true;
    PrivateTmp = true;
    PrivateDevices = true;
    ProtectKernelTunables = true;
    ProtectKernelModules = true;
    ProtectKernelLogs = true;
    ProtectControlGroups = true;
    ProtectClock = true;
    ProtectHostname = true;
    RestrictNamespaces = true;
    RestrictRealtime = true;
    RestrictSUIDSGID = true;
    LockPersonality = true;
    NoNewPrivileges = true;
    CapabilityBoundingSet = "";
    SystemCallArchitectures = "native";
  };
in
{
  options.services.plektaro = {
    enable = mkEnableOption "plektaro, a Git server with signed approvals";

    package = mkOption {
      type = types.package;
      description = "The program.";
    };

    git = mkOption {
      type = types.package;
      default = pkgs.gitMinimal;
      defaultText = lib.literalExpression "pkgs.gitMinimal";
      description = "The git the server runs: 2.55 or newer.";
    };

    user = mkOption {
      type = types.str;
      default = "git";
      description = "The server's user, made if it is `git`; also the user in `git@…` addresses.";
    };

    group = mkOption {
      type = types.str;
      default = "git";
      description = "The server's group, made if it is `git`.";
    };

    dataDir = mkOption {
      type = types.path;
      default = "/var/lib/plektaro";
      description = "The server's folder: repositories, database, keys.";
    };

    host = mkOption {
      type = types.str;
      default = "127.0.0.1";
      description = "The address it listens at, in plain HTTP: put a proxy with TLS in front.";
    };

    port = mkOption {
      type = types.port;
      default = 18100;
      description = "The port.";
    };

    publicUrl = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "https://code.example.org";
      description = "Where people reach the server; needed for the login.";
    };

    oidc = {
      issuer = mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "https://id.example.org";
        description = "The OpenID provider people log in with. Without one, only accounts the operator makes.";
      };
      clientId = mkOption {
        type = types.str;
        default = "plektaro";
        description = "The server's application at the provider.";
      };
      clientSecretFile = mkOption {
        type = types.nullOr types.path;
        default = null;
        example = "/run/secrets/plektaro-oidc";
        description = "A file with the application's secret, outside the Nix store; without it, a public client.";
      };
    };

    scim.tokenFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      example = "/run/secrets/plektaro-scim";
      description = ''
        A file with the token the provider's directory sends (SCIM, at `<publicUrl>/scim/v2`), outside the Nix store: who is
        not active there is then kept out here. At least 32 characters.
      '';
    };

    blobs = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "s3://plektaro";
      description = "Where large files (Git LFS) are kept; without it, the server's folder.";
    };

    # What each is for: docs/server.md, "Limits". 0 is no limit.
    limits = {
      push = mkOption {
        type = types.ints.u32;
        default = 2048;
        description = "The largest push, in MiB.";
      };
      owner = mkOption {
        type = types.ints.u32;
        default = 51200;
        description = "How much is kept for one person or organisation, in MiB.";
      };
      runs = mkOption {
        type = types.ints.u32;
        default = 500;
        description = "How many runs of one owner's jobs may wait or go on at the same time.";
      };
      logs = mkOption {
        type = types.ints.u32;
        default = 2048;
        description = "How much is kept of the logs of one owner's jobs, in MiB; then the oldest go.";
      };
      requests = mkOption {
        type = types.ints.u32;
        default = 50;
        description = "Requests of one address in a second, after 1000 at once.";
      };
      git = mkOption {
        type = types.ints.u32;
        default = 32;
        description = "Requests over HTTP that have git at work at once, one address a quarter of them.";
      };
    };

    trustedProxies = mkOption {
      type = types.listOf types.str;
      default = [
        "127.0.0.0/8"
        "::1/128"
      ];
      description = "The networks of the proxies that say in X-Forwarded-For who asks.";
    };

    environmentFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      example = "/run/secrets/plektaro.env";
      description = "Further variables, outside the Nix store: the AWS_… ones for S3.";
    };

    extraFlags = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "--max-blob-size=5000000000" ];
      description = "Further options of `plektaro serve`.";
    };

    ssh.enable = mkOption {
      type = types.bool;
      default = config.services.openssh.enable;
      defaultText = lib.literalExpression "config.services.openssh.enable";
      description = "Git over SSH through the system's sshd, for the keys people add to their accounts.";
    };

    backup = {
      enable = mkEnableOption "a backup of the server every night";
      to = mkOption {
        type = types.path;
        default = "/var/backup/plektaro";
        description = "The folder of the backups. They hold the server's keys: copy them elsewhere, encrypted (`elsewhere`).";
      };
      keep = mkOption {
        type = types.ints.positive;
        default = 14;
        description = "How many of the newest backups stay.";
      };
      startAt = mkOption {
        type = types.str;
        default = "03:15";
        description = "When, as systemd.time(7) writes it.";
      };
      within = mkOption {
        type = types.ints.positive;
        default = 36;
        description = ''
          After how many hours without a new backup – and, with `elsewhere`, without a new copy – the server says so: at
          /api/v1/backup, for whatever tells you, and in the web app. Raise it if `startAt` is less often than every day.
        '';
      };
      onFailure = mkOption {
        type = types.listOf types.str;
        default = [ ];
        example = [ "tell-me@%n.service" ];
        description = "Units of systemd to start when a backup or its copy fails, such as one that sends a message.";
      };
      elsewhere = {
        repository = mkOption {
          type = types.nullOr types.str;
          default = null;
          example = "rest:https://backup.example.org/plektaro";
          description = ''
            Where restic brings each backup when it is made, encrypted here first: another machine. Made there if it is
            missing. For more settings, services.restic.backups.plektaro.
          '';
        };
        passwordFile = mkOption {
          type = types.nullOr types.path;
          default = null;
          description = ''
            The file with the password it is encrypted with, readable for the server's user and not in the Nix store.
            Keep it in a third place, too: without it nothing can be read.
          '';
        };
        environmentFile = mkOption {
          type = types.nullOr types.path;
          default = null;
          description = "A file with what restic needs to log in there, such as RESTIC_REST_USERNAME and RESTIC_REST_PASSWORD.";
        };
        forget = mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = [
            "--keep-daily 14"
            "--keep-monthly 12"
          ];
          description = ''
            What stays there, as `restic forget` takes it; empty, everything. Better the other machine does this and lets
            this one only add: who breaks in here cannot delete the backups then.
          '';
        };
      };
    };
  };

  config = mkIf cfg.enable {
    assertions = [
      {
        assertion = elsewhere.repository != null -> cfg.backup.enable && elsewhere.passwordFile != null;
        message = "services.plektaro.backup.elsewhere needs services.plektaro.backup.enable and a passwordFile";
      }
      {
        assertion = cfg.oidc.issuer != null -> cfg.publicUrl != null;
        message = "services.plektaro.oidc.issuer needs services.plektaro.publicUrl";
      }
      {
        assertion = cfg.scim.tokenFile != null -> cfg.oidc.issuer != null;
        message = "services.plektaro.scim.tokenFile needs services.plektaro.oidc.issuer";
      }
      {
        assertion = cfg.ssh.enable -> config.services.openssh.enable;
        message = "services.plektaro.ssh.enable needs services.openssh.enable";
      }
    ];

    # For the operator: `sudo -u git plektaro account --data /var/lib/plektaro list`.
    environment.systemPackages = [
      cfg.package
      cfg.git
    ];

    users.users = optionalAttrs (cfg.user == "git") {
      git = {
        isSystemUser = true;
        group = cfg.group;
        home = cfg.dataDir;
        # sshd runs the one command a key may run with it.
        useDefaultShell = true;
      };
    };
    users.groups = optionalAttrs (cfg.group == "git") { git = { }; };

    systemd.tmpfiles.settings.plektaro = {
      # restic-plektaro keeps its cache here; its service makes the folder too, but on a new machine a restore comes first.
      "/var/cache/restic-backups-plektaro" = mkIf (elsewhere.repository != null) {
        d = {
          inherit (cfg) user group;
          mode = "0700";
        };
      };
      ${cfg.dataDir}.d = {
        inherit (cfg) user group;
        mode = "0700";
      };
    }
    // optionalAttrs cfg.backup.enable {
      ${cfg.backup.to}.d = {
        inherit (cfg) user group;
        mode = "0700";
      };
    };

    systemd.services.plektaro = {
      description = "plektaro";
      documentation = [ "https://plektaro.dev" ];
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      inherit path environment;
      serviceConfig = hardening // {
        ExecStart = lib.escapeShellArgs (
          [
            (getExe cfg.package)
            "serve"
            "--data"
            cfg.dataDir
            "--host"
            cfg.host
            "--port"
            (toString cfg.port)
          ]
          ++ cfg.extraFlags
        );
        EnvironmentFile = lib.optional (cfg.environmentFile != null) cfg.environmentFile;
        LoadCredential =
          lib.optional (cfg.oidc.clientSecretFile != null) "oidc-secret:${cfg.oidc.clientSecretFile}"
          ++ lib.optional (cfg.scim.tokenFile != null) "scim-token:${cfg.scim.tokenFile}";
        ReadWritePaths = [ cfg.dataDir ];
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        Restart = "on-failure";
        RestartSec = 2;
        # It finishes the requests it has: a large push may take a while.
        TimeoutStopSec = 120;
        # Only the server is asked to stop: git and the hooks of a push it still serves end by themselves.
        KillMode = "mixed";
      };
    };

    systemd.services.plektaro-backup = mkIf cfg.backup.enable {
      description = "Backup of plektaro";
      documentation = [ "https://plektaro.dev" ];
      inherit path;
      environment = optionalAttrs (cfg.blobs != null) { PLEKTARO_BLOBS = cfg.blobs; };
      startAt = cfg.backup.startAt;
      onSuccess = lib.optional (elsewhere.repository != null) "restic-backups-plektaro.service";
      inherit (cfg.backup) onFailure;
      serviceConfig = hardening // {
        Type = "oneshot";
        ExecStart = lib.escapeShellArgs [
          (getExe cfg.package)
          "backup"
          "--data"
          cfg.dataDir
          "--to"
          cfg.backup.to
          "--keep"
          (toString cfg.backup.keep)
        ];
        # SQLite needs to write beside its database even to read it.
        ReadWritePaths = [
          cfg.dataDir
          cfg.backup.to
        ];
        PrivateNetwork = true;
        Nice = 10;
        IOSchedulingClass = "idle";
      };
    };
    services.restic.backups.plektaro = mkIf (elsewhere.repository != null) {
      inherit (cfg) user;
      inherit (elsewhere) repository passwordFile environmentFile;
      paths = [ cfg.backup.to ];
      initialize = true;
      # The other machine may be at the copies just then, such as to delete old ones: wait for it.
      extraBackupArgs = [ "--retry-lock=30m" ];
      pruneOpts = lib.optionals (elsewhere.forget != [ ]) ([ "--retry-lock=30m" ] ++ elsewhere.forget);
      checkOpts = [ "--retry-lock=30m" ];
      runCheck = true;
      # After each backup, not at a time of its own.
      timerConfig = null;
    };
    systemd.services.restic-backups-plektaro = mkIf (elsewhere.repository != null) {
      inherit (cfg.backup) onFailure;
      # Once it is copied and checked. If it cannot be noted, the server says that a copy is missing.
      serviceConfig.ExecStartPost = [
        "-${
          lib.escapeShellArgs [
            (getExe cfg.package)
            "backup-copied"
            "--data"
            cfg.dataDir
          ]
        }"
      ];
    };
    systemd.timers.plektaro-backup = mkIf cfg.backup.enable { timerConfig.Persistent = true; };

    # sshd wants a program that only root can write, in folders of the same kind; the Nix store is writable for a group.
    environment.etc."ssh/plektaro-keys" = mkIf cfg.ssh.enable {
      mode = "0555";
      text = ''
        #!${pkgs.runtimeShell}
        export PATH=${lib.makeBinPath path}
        exec ${getExe cfg.package} ssh --data ${lib.escapeShellArg cfg.dataDir} keys "$1" "$2"
      '';
    };
    services.openssh.extraConfig = mkIf cfg.ssh.enable (
      lib.mkAfter ''
        Match User ${cfg.user}
          AuthenticationMethods publickey
          AuthorizedKeysFile none
          AuthorizedKeysCommand /etc/ssh/plektaro-keys %t %k
          AuthorizedKeysCommandUser ${cfg.user}
          AcceptEnv GIT_PROTOCOL
          SetEnv PATH=${lib.makeBinPath path}
          DisableForwarding yes
          PermitTTY no
        Match all
      ''
    );
  };
}
