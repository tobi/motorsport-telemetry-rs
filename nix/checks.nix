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

  # The first two crates to publish package and build from their own tarballs.
  # Core depends on the atlas, which need not be published yet. Cargo can't
  # stage that over a vendored registry, so the packaged atlas is added to a
  # copy of the vendor directory first. (Not named package-*: CI's build group
  # takes that prefix.)
  crate-packaging = cargoCheck {
    name = "crate-packaging";
    command = ''
      cargo package -p motorsport-track-atlas --allow-dirty

      crate=$(echo "$CARGO_TARGET_DIR"/package/motorsport-track-atlas-*.crate)
      vendor=$(awk -F '"' '/^directory = / { print $2; exit }' .cargo/config.toml)
      cp -R "$vendor" "$TMPDIR/vendor"
      chmod u+w "$TMPDIR/vendor"
      tar -xzf "$crate" -C "$TMPDIR/vendor"
      printf '{"files":{},"package":"%s"}' "$(sha256sum "$crate" | cut -d ' ' -f 1)" \
        > "$TMPDIR/vendor/$(basename "$crate" .crate)/.cargo-checksum.json"
      substituteInPlace .cargo/config.toml --replace-fail "$vendor" "$TMPDIR/vendor"

      cargo package -p motorsport-telemetry-core --allow-dirty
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
