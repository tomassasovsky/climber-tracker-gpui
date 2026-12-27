#!/bin/bash
# Builds and tests the app on Linux, in a container. Needs Docker. Run it from anywhere.
#   linux/run.sh             builds the programs and runs all tests
#   linux/run.sh <command>   runs a command there instead, in a copy of the source
set -e
cd "$(dirname "$0")/.."
docker build -q -t climber-tracker-linux linux
docker run --rm -v "$PWD:/src:ro" -v climber-tracker-cargo:/usr/local/cargo/registry \
    -v climber-tracker-target:/target -e CARGO_TARGET_DIR=/target climber-tracker-linux bash -c '
    cd /src && cp -R src tests examples Cargo.toml Cargo.lock /app/ && cd /app && eval "$0"' \
    "${*:-cargo build --release --bins && cargo test --release --lib --bins}"
