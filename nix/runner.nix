# SPDX-License-Identifier: AGPL-3.0-or-later
# A runner on NixOS (docs/jobs.md): a service of its own user that asks a server for jobs and runs them. Whoever may push to
# the owner's repositories runs programs here, so the machine should have nothing else on it.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.plektaro-runner;
  inherit (lib)
    mkOption
    types
    ;
in
{
  options.services.plektaro-runner = {
    enable = lib.mkEnableOption "a runner for the jobs of a plektaro server";

    package = mkOption {
      type = types.package;
      description = "The program.";
    };

    server = mkOption {
      type = types.str;
      example = "https://code.example.org";
      description = "The server it asks for jobs, over HTTPS.";
    };

    tokenFile = mkOption {
      type = types.path;
      example = "/run/secrets/plektaro-runner";
      description = "A file with the runner's token, `plr_…`, outside the Nix store. Root's alone is enough.";
    };

    name = mkOption {
      type = types.str;
      default = config.networking.hostName;
      defaultText = lib.literalExpression "config.networking.hostName";
      description = "What the server calls it.";
    };

    capabilities = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "nix" ];
      description = "What it offers beyond `<system>-<architecture>`, for `requires` in `.plektaro/ci.toml`.";
    };

    concurrency = mkOption {
      type = types.ints.positive;
      default = 1;
      description = "How many jobs it runs at once.";
    };

    packages = mkOption {
      type = types.listOf types.package;
      default = [ ];
      example = lib.literalExpression "[ pkgs.nix ]";
      description = "What jobs find in their PATH beside git, a shell and the usual small tools.";
    };

    environment = mkOption {
      type = types.attrsOf types.str;
      default = { };
      description = "Variables every job gets. Not for secrets: they are in the Nix store, and every job can print them.";
    };

    cacheSize = mkOption {
      type = types.ints.unsigned;
      default = 20;
      description = "What the caches of jobs may take, in GiB; 0 keeps none.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.services.plektaro-runner = {
      description = "Runner for plektaro";
      documentation = [ "https://plektaro.dev" ];
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      path = [
        pkgs.gitMinimal
        pkgs.bash
        pkgs.gnutar
        pkgs.gzip
      ]
      ++ cfg.packages;
      environment = cfg.environment;
      serviceConfig = {
        ExecStart = lib.escapeShellArgs (
          [
            (lib.getExe cfg.package)
            "runner"
            "--server"
            cfg.server
            "--token-file"
            "%d/token"
            "--name"
            cfg.name
            "--work-dir"
            "/var/lib/plektaro-runner"
            "--concurrency"
            (toString cfg.concurrency)
            "--cache-size"
            (toString cfg.cacheSize)
          ]
          ++ lib.concatMap (capability: [
            "--capability"
            capability
          ]) cfg.capabilities
          ++ lib.concatMap (variable: [
            "--env"
            variable
          ]) (lib.attrNames cfg.environment)
        );
        LoadCredential = "token:${cfg.tokenFile}";
        # A user only this service has, for as long as it runs.
        DynamicUser = true;
        StateDirectory = "plektaro-runner";
        StateDirectoryMode = "0700";
        CapabilityBoundingSet = "";
        NoNewPrivileges = true;
        PrivateDevices = true;
        ProtectControlGroups = true;
        ProtectHome = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        RestrictSUIDSGID = true;
        # It comes back while the server or the network is away.
        Restart = "always";
        RestartSec = 10;
      };
    };
  };
}
