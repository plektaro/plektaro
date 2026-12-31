# SPDX-License-Identifier: AGPL-3.0-or-later
# The program with the web app in it. Its tests run in CI, not here: they need git, sshd and the network of a machine.
{
  lib,
  rustPlatform,
  fetchPnpmDeps,
  pnpmConfigHook,
  pnpm,
  nodejs_26,
  cmake,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "plektaro";
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../LICENSE
      ../rust-toolchain.toml
      ../api
      (lib.fileset.difference ../crates (lib.fileset.maybeMissing ../crates/plektaro-api/web))
      (lib.fileset.difference ../web (
        lib.fileset.unions [
          (lib.fileset.maybeMissing ../web/node_modules)
          (lib.fileset.maybeMissing ../web/src/lib/plektaro.wasm)
        ]
      ))
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  # After a change of web/pnpm-lock.yaml: lib.fakeHash here, build, and take the hash Nix names.
  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version src;
    sourceRoot = "${finalAttrs.src.name}/web";
    fetcherVersion = 5;
    hash = "sha256-+CJM+wuhhu1Ju0Es9U9KeLO/xoFcuNcgnS9tZPQvwT4=";
  };
  pnpmRoot = "web";

  nativeBuildInputs = [
    cmake
    nodejs_26
    pnpm
    pnpmConfigHook
  ];
  # For aws-lc-sys only.
  dontUseCmakeConfigure = true;

  # As `pnpm wasm && pnpm build`: the web app bundles plektaro-core as WebAssembly, the program embeds the web app.
  # AWS-LC and SQLite are those Cargo.lock names, not a system's, which nixpkgs asks for.
  preBuild = ''
    unset AWS_LC_SYS_USE_SYSTEM LIBSQLITE3_SYS_USE_PKG_CONFIG
    sh web/scripts/wasm.sh
    (cd web && node_modules/.bin/vite build)
  '';
  cargoBuildFlags = [
    "--package"
    "plektaro"
  ];
  doCheck = false;

  meta = {
    description = "Where every work comes together: branches, merges and signed approvals for any kind of work";
    homepage = "https://plektaro.org";
    license = lib.licenses.agpl3Plus;
    mainProgram = "plektaro";
    platforms = lib.platforms.unix;
  };
})
