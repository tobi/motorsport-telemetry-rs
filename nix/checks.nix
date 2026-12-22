{
  lib,
  pkgs,
  cargoCheck,
  spock,
  toolchain,
}:
let
  repoSrc = import ./source.nix { inherit lib; };

  # The workspace tests with every repository fixture, then doctests. spock is
  # present so the lap-state trace conformance test runs.
  tests =
    name: profile:
    cargoCheck {
      inherit name;
      nativeBuildInputs = [
        spock
        pkgs.z3
      ];
      env = {
        CARGO_INCREMENTAL = "0";
        CARGO_PROFILE_DEV_DEBUG = "line-tables-only";
        TZDIR = "${pkgs.tzdata}/share/zoneinfo";
      };
      # The dependency build sees stubs without examples or integration tests, so
      # also `build`: release binaries need panic=abort copies of dependencies.
      dependenciesCommand = ''
        cargo build ${profile} --workspace --all-targets
        cargo test ${profile} --workspace --all-targets --no-run
      '';
      command = ''
        cargo test ${profile} --workspace --all-targets
        cargo test ${profile} --workspace --doc
      '';
    };
in
{
  # Debug assertions and overflow checks on.
  tests = tests "tests" "";
  tests-release = tests "tests-release" "--release";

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
