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

      forSystem =
        system:
        let
          pkgs = import nixpkgs { inherit system; };

          spockVersion = "0.16.0";
          spockSources = {
            x86_64-linux = {
              url = "https://github.com/leostera/spock/releases/download/v${spockVersion}/spock-x86_64-unknown-linux-musl.tar.gz";
              sha256 = "42a763ad81e02e09602b8cb2dfb3a19297e69ad5bd2b0f24a077dad1ea5f0b8d";
            };
            aarch64-linux = {
              url = "https://github.com/leostera/spock/releases/download/v${spockVersion}/spock-aarch64-unknown-linux-musl.tar.gz";
              sha256 = "b561c9882210d56e11120732832b9d533ca60f95005ad021d92822e29278758f";
            };
            x86_64-darwin = {
              url = "https://github.com/leostera/spock/releases/download/v${spockVersion}/spock-x86_64-apple-darwin.tar.gz";
              sha256 = "b255c9a00ba2876e3be99c6d8651d4dc16a2d9bd7de083a0fbfb543b8fedcc92";
            };
            aarch64-darwin = {
              url = "https://github.com/leostera/spock/releases/download/v${spockVersion}/spock-aarch64-apple-darwin.tar.gz";
              sha256 = "026710743c053cb3920ae4b8332eafd1c7e1a08d5dd32957ae31d297b709d603";
            };
          };
          spock = pkgs.stdenvNoCC.mkDerivation {
            pname = "spock";
            version = spockVersion;
            src = pkgs.fetchurl spockSources.${system};
            sourceRoot = ".";
            installPhase = ''
              install -Dm755 spock "$out/bin/spock"
            '';
          };

          commonArgs = {
            pname = "motorsport-telemetry";
            version = workspaceVersion;
            src = lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.zstd ];
            TZDIR = "${pkgs.tzdata}/share/zoneinfo";
          };

          motorsport-telemetry = pkgs.rustPlatform.buildRustPackage (
            commonArgs
            // {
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
                platforms = lib.platforms.unix;
              };
            }
          );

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
                nixfmt --check ${./flake.nix}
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
        }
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
              z3
              p.spock
            ];
            TZDIR = "${p.pkgs.tzdata}/share/zoneinfo";
            RUST_SRC_PATH = "${p.pkgs.rustPlatform.rustLibSrc}";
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
