# SPDX-License-Identifier: AGPL-3.0-or-later
# The program for machines without Nix: an archive with one file and its licences. On Linux it is linked statically with
# musl, on macOS with the system's own libraries alone. It needs git, as everywhere.
{
  lib,
  stdenv,
  pkgsStatic,
  gnutar,
  libiconv,
  darwin,
  toolchain,
  plektaro,
}:

let
  inherit (stdenv.hostPlatform) isLinux parsed;
  target =
    if isLinux then "${parsed.cpu.name}-unknown-linux-musl" else stdenv.hostPlatform.rust.rustcTarget;
  rust =
    if isLinux then
      toolchain.override (old: {
        targets = old.targets ++ [ target ];
      })
    else
      toolchain;
  variable = lib.replaceStrings [ "-" ] [ "_" ] target;
  cc = "${pkgsStatic.stdenv.cc}/bin/${pkgsStatic.stdenv.cc.targetPrefix}";
in
plektaro.overrideAttrs (
  old:
  {
    pname = "plektaro-portable";
    nativeBuildInputs = [
      rust
    ]
    ++ old.nativeBuildInputs
    ++ [ gnutar ]
    ++ lib.optional (!isLinux) darwin.sigtool;

    buildPhase = ''
      runHook preBuild
      cargo build --release --locked --offline --jobs $NIX_BUILD_CORES --package plektaro --target ${target}
      runHook postBuild
    '';

    # Everyone who builds the commit gets the same archive.
    installPhase = ''
      name=plektaro-${old.version}-${if isLinux then "linux" else "macos"}-${parsed.cpu.name}
      mkdir -p "$out" "$name"
      cp target/${target}/release/plektaro LICENSE "$name/"
      cp crates/plektaro/licenses.txt "$name/licenses.txt"
      $STRIP "$name/plektaro"
      ${lib.optionalString (!isLinux) ''
        install_name_tool -change ${lib.getLib libiconv}/lib/libiconv.2.dylib /usr/lib/libiconv.2.dylib "$name/plektaro"
        codesign --force --sign - "$name/plektaro"
      ''}
      tar --sort=name --mtime=@1 --owner=0 --group=0 --numeric-owner -czf "$out/$name.tar.gz" "$name"
    '';
    dontFixup = true;
    doInstallCheck = true;
    installCheckPhase = ''
      "$name/plektaro" --version
    ''
    + (
      if isLinux then
        ''
          if $READELF -l "$name/plektaro" | grep INTERP; then echo "not linked statically"; exit 1; fi
        ''
      else
        ''
          if otool -L "$name/plektaro" | tail -n +2 | grep /nix/store; then echo "needs Nix's libraries"; exit 1; fi
        ''
    );
  }
  // lib.optionalAttrs isLinux {
    env = (old.env or { }) // {
      "CC_${variable}" = "${cc}cc";
      "CXX_${variable}" = "${cc}c++";
      "AR_${variable}" = "${cc}ar";
      "CARGO_TARGET_${lib.toUpper variable}_LINKER" = "${cc}cc";
    };
  }
)
