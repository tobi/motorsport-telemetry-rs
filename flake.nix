{
  description = "Format-neutral Rust workspace and CLI for reading, normalizing, and converting motorsport telemetry";

  nixConfig = {
    extra-substituters = [ "https://tobi-cache.cachix.org" ];
    extra-trusted-public-keys = [
      "tobi-cache.cachix.org-1:i54Mum+xM1UVQI1jqFz7G3SrXfVVTZvzkU+963Yj0tU="
    ];
  };

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/e713fda5ec9fad59317d86214b1ee646a11896ea";
  };

  outputs =
    { self, nixpkgs }:
    let
      lib = nixpkgs.lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      perSystem = lib.genAttrs systems;
      workspaceVersion = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

      mkPackage =
        targetPkgs:
        {
          doCheck ? true,
        }:
        targetPkgs.rustPlatform.buildRustPackage {
          pname = "motorsport-telemetry";
          version = workspaceVersion;
          src = lib.cleanSource ./.;
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = [ targetPkgs.buildPackages.pkg-config ];
          buildInputs = [ targetPkgs.zstd ];
          TZDIR = "${targetPkgs.buildPackages.tzdata}/share/zoneinfo";
          inherit doCheck;

          cargoBuildFlags = [
            "-p"
            "motorsport-telemetry"
            "--bin"
            "motorsport-telemetry"
          ];
          cargoTestFlags = [
            "--workspace"
            "--all-targets"
          ];

          meta = {
            description = "Unified Rust CLI and library for motorsport telemetry formats (PDS, MoTeC LD, VBO, AiM MP4, .telemetry)";
            homepage = "https://github.com/tobi/motorsport-telemetry-rs";
            license = lib.licenses.mit;
            mainProgram = "motorsport-telemetry";
            platforms = lib.platforms.unix ++ lib.platforms.windows;
          };
        };

      forSystem =
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          spock = pkgs.callPackage ./nix/spock.nix { };

          commonArgs = {
            pname = "motorsport-telemetry";
            version = workspaceVersion;
            src = lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.zstd ];
            TZDIR = "${pkgs.tzdata}/share/zoneinfo";
          };

          motorsport-telemetry = mkPackage pkgs { };

          crossPackages = lib.optionalAttrs (system == "x86_64-linux") {
            motorsport-telemetry-x86_64-linux-musl = mkPackage pkgs.pkgsStatic { doCheck = false; };
            motorsport-telemetry-aarch64-linux = mkPackage pkgs.pkgsCross.aarch64-multiplatform {
              doCheck = false;
            };
            motorsport-telemetry-aarch64-linux-musl =
              mkPackage pkgs.pkgsCross.aarch64-multiplatform-musl.pkgsStatic
                {
                  doCheck = false;
                };
            motorsport-telemetry-x86_64-windows = mkPackage pkgs.pkgsCross.mingw-msvcrt-x86_64 {
              doCheck = false;
            };
          };

          clippy = pkgs.rustPlatform.buildRustPackage (
            commonArgs
            // {
              pname = "motorsport-telemetry-clippy";
              nativeBuildInputs = commonArgs.nativeBuildInputs ++ [ pkgs.clippy ];
              doCheck = false;
              buildPhase = ''
                runHook preBuild
                cargo clippy --offline --locked --workspace --all-targets -- -D warnings
                runHook postBuild
              '';
              installPhase = ''
                touch "$out"
              '';
            }
          );

          fmt =
            pkgs.runCommand "motorsport-telemetry-fmt"
              {
                nativeBuildInputs = [
                  pkgs.rustfmt
                  pkgs.cargo
                ];
              }
              ''
                cd ${lib.cleanSource ./.}
                cargo fmt --check
                touch "$out"
              '';

          nixfmtCheck =
            pkgs.runCommand "motorsport-telemetry-nixfmt" { nativeBuildInputs = [ pkgs.nixfmt ]; }
              ''
                nixfmt --check ${./flake.nix} ${./nix/spock.nix}
                touch "$out"
              '';

          spockCheck =
            pkgs.runCommand "motorsport-telemetry-spock"
              {
                nativeBuildInputs = [
                  spock
                  pkgs.z3
                ];
              }
              ''
                export HOME="$TMPDIR"
                cd ${lib.cleanSource ./.}
                spock fmt --check spec/
                spock check spec/lap_state.spock --model lap_state_bounded --no-cache
                spock check spec/lap_state.spock --filter bad_ --no-cache
                spock prove spec/lap_state.spock --model lap_state_unbounded --no-cache
                touch "$out"
              '';
        in
        {
          inherit
            pkgs
            spock
            motorsport-telemetry
            crossPackages
            clippy
            fmt
            nixfmtCheck
            spockCheck
            ;
        };
    in
    {
      packages = perSystem (
        system:
        let
          p = forSystem system;
        in
        {
          default = p.motorsport-telemetry;
          motorsport-telemetry = p.motorsport-telemetry;
          spock = p.spock;
        }
        // p.crossPackages
      );

      apps = perSystem (system: {
        default = {
          type = "app";
          program = "${self.packages.${system}.default}/bin/motorsport-telemetry";
        };
      });

      devShells = perSystem (
        system:
        let
          p = forSystem system;
        in
        {
          default = p.pkgs.mkShell {
            name = "motorsport-telemetry-dev";
            packages = with p.pkgs; [
              cargo
              rustc
              rustfmt
              clippy
              pkg-config
              zstd
              nixfmt
              just
              mold
              jq
              z3
              p.spock
            ];
            TZDIR = "${p.pkgs.tzdata}/share/zoneinfo";
            RUST_SRC_PATH = "${p.pkgs.rustPlatform.rustLibSrc}";
            RUST_BACKTRACE = "1";
            LANG = "C.UTF-8";
            LC_ALL = "C.UTF-8";
          };
        }
      );

      checks = perSystem (
        system:
        let
          p = forSystem system;
        in
        {
          package = p.motorsport-telemetry;
          clippy = p.clippy;
          fmt = p.fmt;
          nixfmt = p.nixfmtCheck;
          spock = p.spockCheck;
        }
      );

      formatter = perSystem (system: nixpkgs.legacyPackages.${system}.nixfmt);
    };
}
