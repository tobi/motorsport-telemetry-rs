# Motorsport Telemetry command runner — use inside `nix develop` (or via `nix flake check`).

set shell := ["bash", "-euo", "pipefail", "-c"]

default: build

# Build the release CLI via Nix (result/bin/motorsport-telemetry).
build:
    nix build .#motorsport-telemetry

# Install the release CLI to ~/.local/bin/motorsport-telemetry.
install:
    cargo build --release -p motorsport-telemetry --bin motorsport-telemetry
    install -Dm755 target/release/motorsport-telemetry ~/.local/bin/motorsport-telemetry

# Run Spock formal specs + proofs, Clippy, rustfmt, and Rust workspace tests.
test:
    spock fmt --check spec/
    spock check spec/lap_state.spock --model lap_state_bounded
    spock check spec/lap_state.spock --filter bad_ --quiet
    spock prove spec/lap_state.spock --model lap_state_unbounded
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace --all-targets
    cargo test --workspace --doc

alias check := test

# Static checks and format verification without running full Rust tests.
lint:
    spock fmt --check spec/
    spock check spec/lap_state.spock --model lap_state_bounded --quiet
    spock prove spec/lap_state.spock --model lap_state_unbounded --quiet
    nixfmt --check flake.nix nix/*.nix
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings

# Run Spock formal specs and unbounded inductive proofs.
spock *args:
    spock fmt --check spec/
    spock check spec/lap_state.spock --model lap_state_bounded {{args}}
    spock check spec/lap_state.spock --filter bad_ --quiet {{args}}
    spock prove spec/lap_state.spock --model lap_state_unbounded {{args}}

# Format Rust, Spock, and Nix sources in place.
format:
    cargo fmt --all
    spock fmt spec/
    nixfmt flake.nix nix/*.nix

# Run hermetic Nix flake checks (package, clippy, fmt, nixfmt, spock).
nix-check:
    nix flake check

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
