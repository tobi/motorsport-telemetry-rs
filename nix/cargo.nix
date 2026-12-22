# Cargo checks over the whole repository, with dependencies built in their own
# derivation so that they are reused until Cargo.toml or Cargo.lock change. This
# is the builder behind baseline's clippy and doc checks.
{
  lib,
  pkgs,
  baseline, # the flake input
  root, # the repository, as a path
  toolchain,
  stdenv,
  native, # buildInputs and nativeBuildInputs of every check
}:
let
  manifest = lib.importTOML (root + "/Cargo.toml");
  rustLib = "${baseline}/modules/rust/lib";
in
import "${rustLib}/cargo-check.nix" {
  inherit lib stdenv native;
  rustToolchain = toolchain;
  src = import ./source.nix { inherit lib; };
  cargoArtifacts = import "${rustLib}/cargo-artifacts.nix" {
    inherit lib manifest root;
    inherit (pkgs) formats runCommand;
    localPaths = manifest.workspace.members;
  };
  cargoDeps = pkgs.rustPlatform.importCargoLock { lockFile = root + "/Cargo.lock"; };
}
