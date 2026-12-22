#!/bin/sh
set -eu
unset CDPATH
root=$(cd -- "$(dirname "$0")" && pwd)
. "$root/scripts/terminal.sh"
package="$root/dist/install.sh"

usage() {
    echo 'Usage: ./install.sh [--build] [directory] (default: current directory)'
}

case ${1:-} in
    -h|--help) usage; exit 0 ;;
    --build) rebuild=yes; shift ;;
    *) rebuild=no ;;
esac
dest=${1:-}
if [ "$#" -gt 1 ] || [ "${dest#-}" != "$dest" ]; then
    usage >&2
    exit 2
fi
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
    echo 'Abstraction LaunchServer requires Linux x86_64.' >&2
    exit 1
fi

current_package() (
    cd "$root"
    [ -s "$package" ] && [ ! -L "$package" ] || return 1
    newer=$(find common components scripts Cargo.toml Cargo.lock rust-toolchain.toml build.sh \
        -type f -newer "$package" -print -quit) || return 1
    [ -z "$newer" ]
)

if [ "$rebuild" = no ] && current_package; then
    print_step 'Installing the existing Linux package.'
else
    print_step 'Preparing a local build of Abstraction LaunchServer.'
    sh "$root/build.sh"
fi
exec sh "$package" "$@"
