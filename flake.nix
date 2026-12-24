# SPDX-License-Identifier: AGPL-3.0-or-later
# plektaro for Nix: the program, a NixOS module (docs/server.md) and its test in a virtual machine. The inputs are at
# least 14 days old, like every dependency.
{
  description = "plektaro – where every work comes together";

  inputs = {
    # nixos-unstable of 2026-12-09
    nixpkgs.url = "github:NixOS/nixpkgs/f13cc2263db2091fb4650f8029eb334455cbde33";
    # 2026-12-09; for the toolchain rust-toolchain.toml names, which is newer than nixpkgs' own.
    rust-overlay = {
      url = "github:oxalica/rust-overlay/0e754f122e4ba67a11066ca5e6c469e421a083cc";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Only for the test of the login: the version the crates of kernoid have in Cargo.toml.
    kernoid = {
      url = "github:kernoid/kernoid/v0.10.0";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.follows = "rust-overlay";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      kernoid,
    }:
    let
      inherit (nixpkgs) lib;
      each = lib.genAttrs [
        "aarch64-linux"
        "x86_64-linux"
        "aarch64-darwin"
      ];
      package =
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
        in
        pkgs.callPackage ./nix/package.nix {
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
        };
    in
    {
      packages = each (system: rec {
        plektaro = package system;
        default = plektaro;
      });

      nixosModules.default =
        { pkgs, ... }:
        {
          imports = [ ./nix/module.nix ];
          services.plektaro.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.plektaro;
        };

      # On a Mac the machines run there too; a Linux builder has to build them.
      checks = each (
        system:
        let
          test =
            file: modules:
            nixpkgs.legacyPackages.${system}.testers.runNixOSTest {
              imports = [ file ];
              node.pkgs =
                lib.mkForce
                  nixpkgs.legacyPackages.${builtins.replaceStrings [ "darwin" ] [ "linux" ] system};
              defaults.imports = [ self.nixosModules.default ] ++ modules;
            };
        in
        {
          nixos = test ./nix/test.nix [ ];
          login = test ./nix/test-login.nix [ kernoid.nixosModules.kernoid ];
        }
      );
    };
}
