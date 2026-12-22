#!/bin/sh
set -eu
unset CDPATH
cd -- "$(dirname "$0")"
. ./scripts/terminal.sh

target=x86_64-unknown-linux-musl
if [ "$(uname -s)" = Linux ] && [ -f /etc/debian_version ]; then
    sh scripts/build-deps.sh
    export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
fi
if command -v rustup >/dev/null 2>&1; then
    rustup target add "$target"
fi
if ! command -v cargo >/dev/null 2>&1; then
    echo 'Cargo is missing. Automatic build setup is supported on Debian and Ubuntu.' >&2
    exit 1
fi
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER:-rust-lld}"
cargo build --release --locked --bin launchserver --target "$target" --target-dir target

mkdir -p dist
binary="target/$target/release/launchserver"
if command -v sha256sum >/dev/null 2>&1; then
    hash=$(sha256sum "$binary")
    hash=${hash%% *}
elif command -v pwsh >/dev/null 2>&1; then
    hash=$(PAYLOAD="$binary" pwsh -NoProfile -Command '[Console]::Write((Get-FileHash -Algorithm SHA256 $env:PAYLOAD).Hash.ToLowerInvariant())')
else
    echo 'sha256sum is required.' >&2
    exit 1
fi
[ "${#hash}" = 64 ] || exit 1

out=$(mktemp dist/.install.XXXXXXXX)
trap 'rm -f "$out"' EXIT
{
    cat scripts/installer.sh scripts/terminal.sh
    printf "\ninstall_server '%s' \"\$@\" <<'ABSTRACTION_EOF'\n" "$hash"
    if command -v base64 >/dev/null 2>&1; then
        base64 < "$binary"
    else
        basenc --base64 < "$binary"
    fi
    printf '\nABSTRACTION_EOF\n'
} > "$out"
if [ "$(uname -s)" = Linux ]; then
    chmod 755 "$out"
fi
mv -f "$out" dist/install.sh
print_step 'Ready: sh dist/install.sh [directory] (Linux x86_64)'
