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
      url = "github:kernoid/kernoid/v0.13.2";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.follows = "rust-overlay";
    };
    # Only for the test of all three together: aktujo's newest release, and the one of plektaro an update comes from.
    aktujo = {
      url = "https://github.com/aktujo/aktujo/archive/refs/tags/v0.11.0.tar.gz";
      flake = false;
    };
    # For a virtual machine on its hypervisor (`lib.machine`), and the test of that.
    uflosc = {
      url = "https://github.com/uflosc/uflosc/archive/refs/tags/v0.1.0.tar.gz";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.kernoid.follows = "kernoid";
    };
    released = {
      url = "https://github.com/plektaro/plektaro/archive/refs/tags/v0.1.0.tar.gz";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.follows = "rust-overlay";
      inputs.kernoid.follows = "kernoid";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      kernoid,
      aktujo,
      released,
      uflosc,
    }:
    let
      inherit (nixpkgs) lib;
      each = lib.genAttrs [
        "aarch64-linux"
        "x86_64-linux"
        "aarch64-darwin"
      ];
      packagesOf =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };
      toolchainOf = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      # Built with the Rust that rust-toolchain.toml names.
      build =
        system: file: arguments:
        let
          pkgs = packagesOf system;
          toolchain = toolchainOf pkgs;
        in
        pkgs.callPackage file (
          {
            rustPlatform = pkgs.makeRustPlatform {
              cargo = toolchain;
              rustc = toolchain;
            };
          }
          // arguments
        );
      # The program of the last release. The hash v0.1.0 names for the web app's packages is that of ARM64.
      release =
        system:
        released.packages.${system}.plektaro.overrideAttrs (
          old:
          lib.optionalAttrs (system == "x86_64-linux") {
            pnpmDeps = old.pnpmDeps.overrideAttrs {
              outputHash = "sha256-iI/GjnhD85Rwn82Wm76/8yAqELkkO7ecIhJxlSPC6v0=";
            };
          }
        );
    in
    {
      packages = each (system: rec {
        plektaro = build system ./nix/package.nix { };
        default = plektaro;
        # The program as a file for machines without Nix, which a release has.
        portable =
          let
            pkgs = packagesOf system;
          in
          pkgs.callPackage ./nix/portable.nix {
            inherit plektaro;
            toolchain = toolchainOf pkgs;
          };
      });

      # What the jobs in .plektaro/ci.toml run in: `nix develop path:. -c sh .plektaro/test.sh`.
      devShells = each (system: {
        default =
          let
            pkgs = packagesOf system;
          in
          pkgs.mkShell {
            packages = [
              (toolchainOf pkgs)
            ]
            ++ lib.attrVals [
              "cargo-deny"
              "cmake"
              "git"
              "git-lfs"
              "jq"
              "nodejs_26"
              "openssh"
              "pnpm"
              "postgresql_18"
              "python3"
              "reuse"
            ] pkgs;
          };
      });

      nixosModules.default =
        { pkgs, ... }:
        {
          imports = [
            ./nix/module.nix
            ./nix/runner.nix
          ];
          services = lib.genAttrs [ "plektaro" "plektaro-runner" ] (_: {
            package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.plektaro;
          });
        };

      # A server as a virtual machine on a hypervisor of uflosc: `machine "x86_64-linux" [ modules ]`, a system for
      # nixosConfigurations. In its config.system.build are uflosc-image, what the hypervisor makes the machine from, and
      # toplevel, for its updates.
      lib.machine =
        platform: modules:
        lib.nixosSystem {
          modules = [
            { nixpkgs.hostPlatform = platform; }
            "${uflosc}/nix/image.nix"
            "${uflosc}/nix/guest.nix"
            self.nixosModules.default
            ./nix/machine.nix
          ]
          ++ modules;
        };

      # On a Mac the machines run there too; a Linux builder has to build them.
      checks = each (
        system:
        let
          linux = builtins.replaceStrings [ "darwin" ] [ "linux" ] system;
          test =
            file: modules:
            nixpkgs.legacyPackages.${system}.testers.runNixOSTest {
              imports = [ file ];
              node.pkgs = lib.mkForce nixpkgs.legacyPackages.${linux};
              defaults.imports = [ self.nixosModules.default ] ++ modules;
            };
        in
        {
          nixos = test ./nix/test.nix [ ];
          login = test ./nix/test-login.nix [ kernoid.nixosModules.kernoid ];
          together = test (import ./nix/test-together.nix {
            aktujo = build linux ./nix/test-aktujo.nix { src = aktujo; };
            released = release linux;
          }) [ kernoid.nixosModules.kernoid ];
        }
        // lib.optionalAttrs (system == linux) {
          uflosc = test (import ./nix/test-uflosc.nix {
            inherit uflosc;
            machine = self.lib.machine linux;
            released = release linux;
          }) [ kernoid.nixosModules.kernoid ];
        }
      );
    };
}
