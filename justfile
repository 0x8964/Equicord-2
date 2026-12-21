# Task runner: https://just.systems
# `just` lists the recipes.

set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]

# List the recipes
default:
    @just --list --unsorted

# Install the plugin toolchain (run once, and after plugins/pnpm-lock.yaml changes)
setup:
    pnpm --dir plugins install --frozen-lockfile

# Bundle the plugins into dist/plugins (the loader build embeds them)
bundle:
    pnpm --dir plugins run bundle

# Type-check the plugins
check-plugins:
    pnpm --dir plugins run check

[unix]
build: bundle
    cargo build --release --workspace --locked

# Build and record the Windows Release pair
[windows]
build: bundle
    node scripts/windows-release.mjs build

# Check the Windows Release pair without starting Phoenix
[windows]
verify-release:
    node scripts/windows-release.mjs verify

# Bundle the plugins, then build the injector and the loader in debug mode
build-dev: bundle
    cargo build

# Start Discord Phoenix once with the loader from the last release build (Linux: pass the Discord binary. macOS: pass nothing, or the .app)
[unix]
[positional-arguments]
launch *args:
    "${CARGO_TARGET_DIR:-target}/release/equicord-inject" "$@"

# Start Discord Phoenix once with the loader from the last release build
[windows]
launch:
    node scripts/windows-release.mjs launch

# Build, then launch
[unix]
[positional-arguments]
build-launch *args: build
    "${CARGO_TARGET_DIR:-target}/release/equicord-inject" "$@"

# Build, then launch
[windows]
build-launch: build launch

# Same as build-launch, with a debug build
[unix]
[positional-arguments]
dev *args: build-dev
    cargo run -p equicord-inject -- "$@"

# Same as build-launch, with a debug build
[windows]
dev: build-dev
    cargo run -p equicord-inject

# Install the loader from the last release build into Discord Phoenix (Windows)
[windows]
inject:
    node scripts/windows-release.mjs install

# Build, then inject (Windows)
[windows]
build-inject: build inject

# Remove the installed loader (Windows)
[windows]
uninject:
    node scripts/windows-release.mjs uninstall

# Run equicord-devkit, a separate workspace. Pass the Discord binary
[unix]
[positional-arguments]
devkit binary:
    cargo run --release --manifest-path tools/equicord-devkit/Cargo.toml -- "$1"

# Run equicord-devkit, a separate workspace. Pass the Discord binary
[windows]
devkit binary:
    cargo run --release --manifest-path tools/equicord-devkit/Cargo.toml -- "{{ binary }}"

# Run clippy
lint: bundle
    cargo clippy --workspace --all-targets -- -D warnings

# Run clippy and apply its fixes
lint-fix: bundle
    cargo clippy --workspace --all-targets --fix --allow-dirty --allow-staged

# Format the code
fmt:
    cargo fmt --all

# Check the formatting
fmt-check:
    cargo fmt --all --check

# Format check, plugin type-check, clippy and cargo test
test: fmt-check check-plugins lint
    cargo test --workspace
