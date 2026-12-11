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
          pythonWithJsonschema = pkgs.python3.withPackages (ps: [ ps.jsonschema ]);

          commonArgs = {
            pname = "motorsport-telemetry";
            version = workspaceVersion;
            src = lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.zstd ];
            nativeCheckInputs = [ pythonWithJsonschema ];
            MTX_PYTHON = "${pythonWithJsonschema}/bin/python3";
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
        in
        {
          inherit
            pkgs
            pythonWithJsonschema
            motorsport-telemetry
            clippy
            fmt
            nixfmtCheck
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
              uv
              nixfmt
              p.pythonWithJsonschema
            ];
            MTX_PYTHON = "${p.pythonWithJsonschema}/bin/python3";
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
        }
      );

      formatter = perSystem (system: nixpkgs.legacyPackages.${system}.nixfmt);
    };
}
