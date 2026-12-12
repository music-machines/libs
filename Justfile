# Run `just` to list tasks. Assumes the dev shell (`nix develop` or direnv).

set shell := ["bash", "-euo", "pipefail", "-c"]

default:
    @just --list

# What CI should run
check: fmt-check lint test wasm ts

test:
    cargo test --workspace

lint:
    cargo clippy --workspace --all-targets -- -D warnings

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

# Licence, advisory, ban and source checks (needs network for the advisory database)
deny:
    cargo deny check

# Crates that must keep building for the browser
wasm:
    cargo build -p mm-core -p mm-dsp -p mm-graph -p mm-playback -p mm-midi -p mm-synth --target wasm32-unknown-unknown

# TypeScript packages: install, typecheck, test
ts:
    pnpm install --frozen-lockfile
    pnpm typecheck
    pnpm test
