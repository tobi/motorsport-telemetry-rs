{
  lib,
  pkgs,
  rustPlatform,
  spock,
  toolchain,
}:
let
  repoSrc = import ./source.nix { inherit lib; };
in
{
  # The workspace tests with every repository fixture, in the release profile,
  # plus doctests. spock is present so the lap-state trace conformance test runs.
  tests = rustPlatform.buildRustPackage {
    pname = "motorsport-telemetry-tests";
    version = (lib.importTOML ../Cargo.toml).workspace.package.version;
    src = repoSrc;
    cargoLock.lockFile = ../Cargo.lock;
    nativeBuildInputs = [ pkgs.pkg-config ];
    nativeCheckInputs = [
      spock
      pkgs.z3
    ];
    buildInputs = [ pkgs.zstd ];
    TZDIR = "${pkgs.tzdata}/share/zoneinfo";
    dontBuild = true;
    cargoTestFlags = [
      "--workspace"
      "--all-targets"
    ];
    preCheck = ''
      export HOME="$TMPDIR"
    '';
    postCheck = ''
      cargo test --offline --release --workspace --doc
    '';
    installPhase = ''
      touch "$out"
    '';
  };

  fmt =
    pkgs.runCommand "motorsport-telemetry-fmt"
      {
        nativeBuildInputs = [ toolchain ];
      }
      ''
        cd ${repoSrc}
        cargo fmt --all --check
        touch "$out"
      '';

  nixfmt = pkgs.runCommand "motorsport-telemetry-nixfmt" { nativeBuildInputs = [ pkgs.nixfmt ]; } ''
    nixfmt --check ${repoSrc}/flake.nix ${repoSrc}/nix/*.nix
    touch "$out"
  '';

  spock =
    pkgs.runCommand "motorsport-telemetry-spock"
      {
        nativeBuildInputs = [
          spock
          pkgs.z3
        ];
      }
      ''
        export HOME="$TMPDIR"
        cd ${repoSrc}
        spock fmt --check spec/
        spock check spec/lap_state.spock --model lap_state_bounded --no-cache
        spock check spec/lap_state.spock --filter bad_ --no-cache
        spock prove spec/lap_state.spock --model lap_state_unbounded --no-cache
        touch "$out"
      '';
}
