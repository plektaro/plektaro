# SPDX-License-Identifier: AGPL-3.0-or-later
# A command with the tools of flake.nix (devShells): `sh .plektaro/in-nix.sh cargo test`. As a path, since Nix opens no
# Git repository with SHA-256. What Nix keeps goes to the job's cache: its HOME is the checkout, which others look at.
export XDG_CACHE_HOME="${PLEKTARO_CACHE:?this job needs a cache}/xdg"
# pnpm as it is here: another version it would fetch for itself does not start on NixOS.
export pnpm_config_pm_on_fail=ignore
exec nix --extra-experimental-features "nix-command flakes" develop path:. --command "$@"
