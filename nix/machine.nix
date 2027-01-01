# SPDX-License-Identifier: AGPL-3.0-or-later
# A virtual machine of uflosc (https://uflosc.org) that is a server of plektaro, for `lib.machine` in flake.nix. TLS is
# uflosc's: its gateway takes the requests for the web address and passes them on to the port here.
{ config, lib, ... }:

{
  services.plektaro = {
    enable = true;
    host = lib.mkDefault "0.0.0.0";
    backup.enable = lib.mkDefault true;
  };
  networking.firewall.allowedTCPPorts = [ config.services.plektaro.port ];
  # Everybody who comes through a port of uflosc has the address of its host. With sshd's penalties for an address, a few
  # strangers with wrong keys would keep everybody out. Only keys count here, no passwords.
  services.openssh.settings.PerSourcePenalties = lib.mkDefault "no";

  # Every update leaves the system before it, for the way back: as many as fit where the machine starts from, and a month.
  boot.loader.systemd-boot.configurationLimit = lib.mkDefault 5;
  nix.gc = {
    automatic = lib.mkDefault true;
    options = lib.mkDefault "--delete-older-than 30d";
  };
}
