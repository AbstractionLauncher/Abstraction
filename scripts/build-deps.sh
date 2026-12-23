#!/bin/sh
set -eu
scripts=$(dirname "$0")
. "$scripts/terminal.sh"
. "$scripts/installer.sh"
ensure_dependencies build-essential curl

export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
if ! command -v rustup >/dev/null 2>&1; then
    print_step 'Installing Rust stable and Cargo via rustup.'
    setup=$(mktemp)
    trap 'rm -f "$setup"' EXIT
    curl --proto '=https' --tlsv1.2 -fsSL --retry 3 https://sh.rustup.rs -o "$setup"
    sh "$setup" -y --no-modify-path --profile minimal --default-toolchain stable
fi
