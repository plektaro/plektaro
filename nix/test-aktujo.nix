# SPDX-License-Identifier: AGPL-3.0-or-later
# aktujo's server for nix/test-together.nix, from the source of a release: aktujo has no package for Nix of its own yet.
{
  lib,
  rustPlatform,
  fetchPnpmDeps,
  pnpmConfigHook,
  pnpm,
  nodejs_26,
  cmake,
  perl,
  src,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "aktujo";
  version = (lib.importTOML "${src}/Cargo.toml").workspace.package.version;
  inherit src;
  cargoLock.lockFile = "${src}/Cargo.lock";

  # With another release: lib.fakeHash here, build for Linux, and take the hash Nix names; on a Mac it is another.
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version src;
    sourceRoot = "source/web";
    fetcherVersion = 4;
    hash = "sha256-TZyTHGuLfsKY68BULYxUdys41FUWqzZ3JugE6le4iEU=";
  };
  pnpmRoot = "web";

  # Perl configures the OpenSSL it brings, for SQLCipher.
  nativeBuildInputs = [
    cmake
    nodejs_26
    perl
    pnpm
    pnpmConfigHook
  ];
  dontUseCmakeConfigure = true;
  # The libraries Cargo.lock names, not a system's, which nixpkgs asks for.
  preBuild = ''
    unset AWS_LC_SYS_USE_SYSTEM LIBSQLITE3_SYS_USE_PKG_CONFIG OPENSSL_NO_VENDOR ZSTD_SYS_USE_PKG_CONFIG
    (cd web && node_modules/.bin/vite build)
  '';
  cargoBuildFlags = [
    "--package"
    "aktujo"
  ];
  doCheck = false;
  meta.mainProgram = "aktujo";
})
