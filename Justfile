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
    cargo build -p mm-core -p mm-dsp -p mm-graph -p mm-playback -p mm-separate -p mm-midi -p mm-midi-input -p mm-synth -p mm-plugin --target wasm32-unknown-unknown

# TypeScript packages: install, typecheck, test
ts:
    pnpm install --frozen-lockfile
    pnpm typecheck
    pnpm test

# List the installed CLAP plugins, then load each and play it for a second, with
# no audio device. Pass folders to scan instead of the standard ones.
clap *dirs:
    cargo run -p mm-plugin --features host --example clap -- {{dirs}}

# Split a song into stems with the HTDemucs ONNX model (downloads a native runtime on first build).
# Usage: just separate song.mp3 out/
separate input out *args:
    cargo run --release -p mm-separate --features ort --example separate -- {{input}} {{out}} {{args}}
