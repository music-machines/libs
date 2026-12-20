# Run `just` to list tasks. Assumes the dev shell (`nix develop` or direnv).
# The recipe names are the same in cut, daw, libs and upscale.

set shell := ["bash", "-euo", "pipefail", "-c"]

# List the recipes
default:
    @just --list

# Everything this repo checks: format, lints, tests, WebAssembly, licences (CI runs this)
check: fmt-check lint test wasm deny

# Rust and TypeScript tests; fails if they leave anything in the temp directory
test: install
    cargo test --workspace --no-run
    scripts/tmpcheck.sh cargo test --workspace
    scripts/tmpcheck.sh pnpm test

# Clippy (warnings are errors) and TypeScript type checks
lint: install
    cargo clippy --workspace --all-targets -- -D warnings
    pnpm typecheck

# Format the code
fmt:
    cargo fmt --all

# Check formatting without changing files
fmt-check:
    cargo fmt --all -- --check

# Build every Rust crate
build:
    cargo build --workspace

# Remove build artifacts
clean:
    cargo clean

# Install the TypeScript dependencies
install:
    pnpm install --frozen-lockfile

# Licence, advisory, ban and source checks (needs network for the advisory database)
deny:
    cargo deny check

# Check that the crates meant for the browser still build for it
wasm:
    cargo build -p mm-core -p mm-dsp -p mm-graph -p mm-playback -p mm-separate -p mm-midi -p mm-midi-input -p mm-synth -p mm-plugin --target wasm32-unknown-unknown

# TypeScript packages only: install, type check, test
ts: install
    pnpm typecheck
    pnpm test

alias clap := plugin-check
alias clap-check := plugin-check

# Check each installed CLAP and LV2 plugin (or those in the given folders): load, set parameters, play,
# restore state. No audio device and no window
plugin-check *dirs:
    cargo run -q -p mm-plugin --features host --example check -- {{dirs}}

# Split a song into stems (downloads a runtime on first build): `just separate song.mp3 out/`
separate input out *args:
    cargo run --release -p mm-separate --features ort --example separate -- {{input}} {{out}} {{args}}
