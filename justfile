# Motorsport Telemetry command runner: use inside `nix develop`.
#
# The verbs, from inner loop to full gate:
#   dev     run the CLI from the working tree
#   build   hermetic release build of the CLI
#   check   static checks only, no tests
#   test    runtime tests only
#   verify  check + test + Spock model checks and proofs: run before pushing
#   ci      what GitHub Actions runs: verify + nix flake check + build

set shell := ["bash", "-euo", "pipefail", "-c"]
# The native Windows CI job runs `check-rust` and `test`; plain `bash` there is WSL's.
set windows-shell := ["pwsh.exe", "-NoLogo", "-NoProfile", "-Command"]

default: build

# Run the CLI from the working tree, e.g. `just dev inspect recording.pds`.
dev *args:
    cargo run -p motorsport-telemetry -- {{args}}

# Build the release CLI via Nix (result/bin/motorsport-telemetry).
build:
    nix build .#motorsport-telemetry

# Static checks: Nix, Rust and Spock formatting, and Clippy.
check: check-nix check-rust check-spec

check-nix:
    nixfmt --check flake.nix nix/*.nix

# The static checks that need only the Rust toolchain.
check-rust:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings

check-spec:
    spock fmt --check spec/

# Runtime tests: all targets (examples have tests too), then doctests.
test:
    cargo test --workspace --all-targets
    cargo test --workspace --doc

# Everything verifiable from the dev shell. Run this before pushing.
verify: check test spock

# The full gate, as GitHub Actions runs it.
ci: verify nix-check build

# `check` plus the Spock model checks and proofs.
lint: check spock

# Run the Spock formal specs and unbounded inductive proofs.
spock *args:
    spock fmt --check spec/
    spock check spec/lap_state.spock --model lap_state_bounded {{args}}
    spock check spec/lap_state.spock --filter bad_ --quiet {{args}}
    spock prove spec/lap_state.spock --model lap_state_unbounded {{args}}

# Format Rust, Spock and Nix sources in place and refresh baseline.lock.
format:
    cargo fmt --all
    spock fmt spec/
    nixfmt flake.nix nix/*.nix
    baseline-lock Cargo.toml

# Refresh baseline.lock after changing Cargo.toml, features or Cargo.lock (x86_64 Linux only).
lock:
    baseline-lock Cargo.toml

# Run hermetic Nix flake checks, reporting every failure.
nix-check:
    nix flake check --keep-going

# CI runs `nix-check` as three parallel jobs on Linux and on macOS: `ci-lint`,
# `ci-test` and `ci-build`, which share no work. Linux also runs `ci-eval`.

# Evaluate every system's outputs, building nothing.
ci-eval:
    nix flake check --all-systems --no-build

# fmt, Clippy, Spock, doc, deny and (on x86_64 Linux) baseline.lock.
ci-lint:
    nix build --keep-going --no-link -L .#ci.lint

# Workspace tests and doctests, debug and release.
ci-test:
    nix build --keep-going --no-link -L .#ci.test

# The per-crate package builds.
ci-build:
    nix build --keep-going --no-link -L .#ci.build

# Check that the first two crates to publish package and verify.
package-check:
    cargo package -p motorsport-track-atlas -p motorsport-telemetry-core --allow-dirty

# Install the release CLI to PREFIX/bin (default ~/.local/bin); DESTDIR is honoured.
install:
    #!/usr/bin/env bash
    set -euo pipefail
    bindir="${DESTDIR:-}${PREFIX:-$HOME/.local}/bin"
    "${CARGO:-cargo}" build --release -p motorsport-telemetry --bin motorsport-telemetry
    install -d "$bindir"
    install -m 0755 "${CARGO_TARGET_DIR:-target}/release/motorsport-telemetry" "$bindir/motorsport-telemetry"

# Remove the installed CLI.
uninstall:
    rm -f "${DESTDIR:-}${PREFIX:-$HOME/.local}/bin/motorsport-telemetry"

# Cross-compile static Linux x86_64 musl CLI via Nix.
cross-musl:
    nix build .#motorsport-telemetry-x86_64-linux-musl

# Cross-compile Linux aarch64 CLI via Nix.
cross-arm64:
    nix build .#motorsport-telemetry-aarch64-linux

# Cross-compile static Linux aarch64 musl CLI via Nix.
cross-arm64-musl:
    nix build .#motorsport-telemetry-aarch64-linux-musl

# Cross-compile Windows x86_64 CLI (.exe) via Nix.
cross-windows:
    nix build .#motorsport-telemetry-x86_64-windows
