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
        pkgsFor =
          system:
          let
            nixpkgs = if system == "x86_64-darwin" then inputs.nixpkgs-x86_64-darwin else inputs.nixpkgs;
          in
          nixpkgs.legacyPackages.${system};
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

            cargoCheck = import ./nix/cargo.nix {
              inherit lib pkgs;
              inherit (inputs) baseline;
              inherit (config.baseline.rust) toolchain;
              inherit (config.baseline.devShell) stdenv;
              root = /. + builtins.unsafeDiscardStringContext inputs.self.outPath;
              native = {
                inherit (config.baseline.rust) buildInputs nativeBuildInputs env;
              };
            };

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
                mkCli pkgs rustPlatform {
                  # The binary must run without Nix: compile zstd-sys's bundled
                  # zstd (nixpkgs' hook asks for the system one) and use macOS's
                  # own libiconv.
                  preBuild = "unset ZSTD_SYS_USE_PKG_CONFIG";
                  postFixup = ''
                    bin="$out/bin/motorsport-telemetry"
                    for lib in $(otool -L "$bin" | awk '/\/nix\/store\/.*libiconv/ { print $1 }'); do
                      install_name_tool -change "$lib" /usr/lib/libiconv.2.dylib "$bin"
                    done
                  '';
                };
          in
          {
            _module.args.pkgs = pkgsFor system;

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

            # What CI needs to run `just` recipes that only call Nix.
            devShells.ci = pkgs.mkShellNoCC {
              packages = [ pkgs.just ];
            };

            apps.default = {
              type = "app";
              program = "${cli}/bin/motorsport-telemetry";
            };

            checks =
              import ./nix/checks.nix {
                inherit
                  lib
                  pkgs
                  cargoCheck
                  spock
                  ;
                inherit (config.baseline.rust) toolchain;
              }
              // {
                package = cli;
              };
          };

        # The checks in the groups CI runs as parallel jobs. Together they are all
        # of `nix flake check`'s checks, so a new check lands in `lint`.
        flake.legacyPackages = lib.genAttrs config.systems (
          system:
          let
            pkgs = pkgsFor system;
            checks = inputs.self.checks.${system};
            group =
              name: wanted:
              pkgs.linkFarm "ci-${name}" (
                map (check: {
                  name = check;
                  path = checks.${check};
                }) (lib.filter wanted (lib.attrNames checks))
              );
            isTest = lib.hasPrefix "tests";
            isBuild = lib.hasPrefix "package";
          in
          {
            ci = {
              lint = group "lint" (check: !(isTest check || isBuild check));
              test = group "test" isTest;
              build = group "build" isBuild;
            };
          }
        );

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
