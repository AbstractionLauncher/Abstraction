#!/bin/sh
set -eu
unset CDPATH

usage() {
    printf 'Usage: %s [directory] (default: current directory)\n' "${0##*/}"
}

install_server() {
    digest=$1
    shift
    if [ "${1:-}" = "--help" ] || [ "${1:-}" = "-h" ]; then
        usage
        return 0
    fi
    if [ "$#" -gt 1 ]; then
        usage >&2
        exit 2
    fi
    if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
        echo 'Abstraction LaunchServer requires Linux x86_64.' >&2
        exit 1
    fi

    umask 077
    dest=${1:-.}
    mkdir -p -- "$dest"
    cd -- "$dest"
    if [ -L launchserver ] || [ -L start.sh ] || [ -L LaunchServer.toml ] ||
       { [ -e launchserver ] && [ ! -f LaunchServer.toml ]; }; then
        echo 'Refusing to overwrite an unrelated launchserver. Choose an empty directory.' >&2
        exit 1
    fi

    tmp=$(mktemp ./.launchserver.XXXXXXXX)
    trap 'rm -f "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    base64 -d > "$tmp"
    printf '%s  %s\n' "$digest" "$tmp" | sha256sum --check --status || {
        echo 'The installer is damaged or incomplete. Download it again.' >&2
        exit 1
    }
    chmod 700 "$tmp"
    "$tmp" --init
    mv -fT "$tmp" ./launchserver
    if [ ! -e start.sh ]; then
        cat > start.sh <<'START'
#!/bin/sh
set -eu
unset CDPATH
cd -- "$(dirname "$0")"
exec ./launchserver "$@"
START
        chmod 700 start.sh
    fi
    print_step "Installed in $PWD"
    print_step 'Start with ./start.sh from that directory.'
}
