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
    # nixpkgs 26.11 dropped x86_64-darwin; that system alone stays on 26.05
    # (nixpkgs-26.05-darwin), which is supported until the end of 2026.
    nixpkgs-x86_64-darwin.url = "github:NixOS/nixpkgs/923944ccabcdbcafc867e7645b3b1cf3d65dfc8d";
    baseline = {
      url = "github:ominit/baseline/f35da47ca8061d3f722d13293daed455dab69df6";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs:
    inputs.baseline.lib.mkFlake { inherit inputs; } (
      { config, lib, ... }:
      let
        workspaceVersion = (lib.importTOML ./Cargo.toml).workspace.package.version;
        crossPrefix = "motorsport-telemetry-";
        crossTargets = [
          "x86_64-linux-musl"
          "aarch64-linux"
          "aarch64-linux-musl"
          "x86_64-windows"
        ];
      in
      {
        systems = [
          "x86_64-linux"
          "aarch64-linux"
          "x86_64-darwin"
          "aarch64-darwin"
        ];

        baseline.rust = {
          enable = true;
          deny.settings = {
            licenses.allow = [
              "Apache-2.0"
              "Apache-2.0 WITH LLVM-exception"
              "BSD-2-Clause"
              "BSD-3-Clause"
              "MIT"
              "Unicode-3.0"
            ];
            sources.allow-git = [ ];
            advisories.ignore = [ ];
          };
        };

        # Keep the repo's own rustfmt policy and no TOML reformatting. `nix fmt`
        # formats Nix with nixfmt and refreshes baseline.lock.
        baseline.formatters = {
          nix.enable = false;
          rust.enable = false;
          toml.enable = false;
        };

        perSystem =
          {
            config,
            pkgs,
            system,
            baseline,
            ...
          }:
          let
            inherit (pkgs.stdenv.hostPlatform) isLinux;

            spock = pkgs.callPackage ./nix/spock.nix { };
            baselineLock = import "${inputs.baseline}/modules/rust/lib/bootstrap.nix" {
              inherit lib pkgs;
              root = /. + builtins.unsafeDiscardStringContext inputs.baseline.outPath;
            } "baseline-lock";

            # The toolchain from rust-toolchain.toml.
            rustPlatform = pkgs.makeRustPlatform {
              cargo = config.baseline.rust.toolchain;
              rustc = config.baseline.rust.toolchain;
            };

            meta = {
              description = "Unified Rust CLI and library for motorsport telemetry formats (PDS, MoTeC LD, VBO, AiM MP4, .telemetry)";
              homepage = "https://github.com/tobi/motorsport-telemetry-rs";
              license = lib.licenses.mit;
              mainProgram = "motorsport-telemetry";
              platforms = pkgs.lib.platforms.unix ++ pkgs.lib.platforms.windows;
            };

            # One-derivation CLI build, for what baseline can't plan: macOS and
            # cross targets (baseline.lock describes x86_64 Linux unit graphs).
            mkCli =
              targetPkgs: platform: extra:
              platform.buildRustPackage (
                {
                  pname = "motorsport-telemetry";
                  version = workspaceVersion;
                  src = lib.cleanSource ./.;
                  cargoLock.lockFile = ./Cargo.lock;
                  nativeBuildInputs = [ targetPkgs.buildPackages.pkg-config ];
                  buildInputs = [ targetPkgs.zstd ];
                  doCheck = false;
                  cargoBuildFlags = [
                    "-p"
                    "motorsport-telemetry"
                    "--bin"
                    "motorsport-telemetry"
                  ];
                  inherit meta;
                }
                // extra
              );

            # Cargo.toml's release profile favours per-unit caching. Shipped
            # cross binaries keep cross-crate LTO.
            mkCross =
              targetPkgs:
              mkCli targetPkgs targetPkgs.rustPlatform {
                CARGO_PROFILE_RELEASE_LTO = "thin";
                CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "1";
              };

            cli =
              if isLinux then
                baseline.crates.motorsport-telemetry.overrideAttrs { inherit meta; }
              else
                mkCli pkgs rustPlatform { };
          in
          {
            _module.args.pkgs =
              let
                nixpkgs = if system == "x86_64-darwin" then inputs.nixpkgs-x86_64-darwin else inputs.nixpkgs;
              in
              nixpkgs.legacyPackages.${system};

            baseline.rust = {
              buildInputs = [ pkgs.zstd ];
              nativeBuildInputs = [ pkgs.pkg-config ];
            };

            baseline.devShell.packages = [
              spock
              pkgs.git
              pkgs.jq
              pkgs.mold
              pkgs.nixfmt
              pkgs.secretspec
              pkgs.z3
            ]
            ++ lib.optional isLinux baselineLock;

            devShells.default = lib.mkForce (
              (pkgs.mkShell.override { inherit (config.baseline.devShell) stdenv; }) {
                inherit (config.baseline.devShell) packages buildInputs env;
                TZDIR = "${pkgs.tzdata}/share/zoneinfo";
                RUST_BACKTRACE = "1";
                LANG = "C.UTF-8";
                LC_ALL = "C.UTF-8";
              }
            );

            treefmt.programs.nixfmt.enable = true;

            packages =
              lib.optionalAttrs isLinux (baseline.crates // { baseline-lock = baselineLock; })
              // {
                inherit spock;
                default = cli;
                motorsport-telemetry = cli;
              }
              // lib.optionalAttrs (system == "x86_64-linux") (
                lib.mapAttrs' (target: targetPkgs: lib.nameValuePair (crossPrefix + target) (mkCross targetPkgs)) {
                  x86_64-linux-musl = pkgs.pkgsStatic;
                  aarch64-linux = pkgs.pkgsCross.aarch64-multiplatform;
                  aarch64-linux-musl = pkgs.pkgsCross.aarch64-multiplatform-musl.pkgsStatic;
                  x86_64-windows = pkgs.pkgsCross.mingw-msvcrt-x86_64;
                }
              );

            apps.default = {
              type = "app";
              program = "${cli}/bin/motorsport-telemetry";
            };

            checks =
              import ./nix/checks.nix {
                inherit
                  lib
                  pkgs
                  rustPlatform
                  spock
                  ;
                inherit (config.baseline.rust) toolchain;
              }
              // {
                package = cli;
              };
          };

        # Adjust baseline's generated checks.
        flake.checks = lib.mkForce (
          lib.mapAttrs (
            system: perSystem:
            let
              inherit (perSystem) checks;
              dropped =
                # baseline builds a workspace member from its own directory only,
                # and these tests read tests/fixtures, spec/ and
                # telemetry.schema.json. `checks.tests` runs them all instead.
                lib.filter (lib.hasPrefix "test-") (lib.attrNames checks)
                # Cross targets are built on demand and by CI, not by every check.
                ++ map (target: "package-${crossPrefix}${target}") crossTargets
                # Runs baseline-lock, which only plans on x86_64 Linux.
                ++ lib.optional (system != "x86_64-linux") "treefmt";
            in
            removeAttrs checks dropped
            // {
              clippy = checks.clippy.overrideAttrs { src = import ./nix/source.nix { inherit lib; }; };
            }
          ) config.allSystems
        );
      }
    );
}
