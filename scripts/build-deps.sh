#!/bin/sh
set -eu
. "$(dirname "$0")/terminal.sh"

apt_install() {
    if [ "$(id -u)" -eq 0 ]; then
        DEBIAN_FRONTEND=noninteractive apt-get "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo env DEBIAN_FRONTEND=noninteractive apt-get "$@"
    else
        echo 'Installing build packages requires root or sudo.' >&2
        exit 1
    fi
}

set --
for package in build-essential ca-certificates curl; do
    if [ "$(dpkg-query -W -f='${Status}' "$package" 2>/dev/null || :)" != 'install ok installed' ]; then
        set -- "$@" "$package"
    fi
done
if [ "$#" -gt 0 ]; then
    print_step "Installing build packages: $*"
    apt_install update
    apt_install install -y --no-install-recommends "$@"
fi

export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
if ! command -v rustup >/dev/null 2>&1; then
    print_step 'Installing Rust stable and Cargo via rustup.'
    setup=$(mktemp)
    trap 'rm -f "$setup"' EXIT
    curl --proto '=https' --tlsv1.2 -fsSL --retry 3 https://sh.rustup.rs -o "$setup"
    sh "$setup" -y --no-modify-path --profile minimal --default-toolchain stable
fi
