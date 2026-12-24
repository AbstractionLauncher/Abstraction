#!/bin/sh
set -eu
unset CDPATH

usage() {
    printf 'Usage: %s [directory] (default: current directory)\n' "${0##*/}"
}

apt_install() {
    if [ "$(id -u)" -eq 0 ]; then
        DEBIAN_FRONTEND=noninteractive apt-get "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo env DEBIAN_FRONTEND=noninteractive apt-get "$@"
    else
        echo 'Installing missing packages requires root or sudo.' >&2
        return 1
    fi
}

java_ready() {
    version=$(java -version 2>&1) || return 1
    version=${version#*version \"}
    version=${version%%[!0-9]*}
    [ -n "$version" ] && [ "$version" -ge 21 ]
}

ensure_dependencies() (
    need_java=yes
    if java_ready; then
        need_java=no
    fi
    if [ -f /etc/debian_version ]; then
        set -- python3 ca-certificates squashfs-tools openssl "$@"
        for package do
            shift
            if [ "$(dpkg-query -W -f='${Status}' "$package" 2>/dev/null || :)" != 'install ok installed' ]; then
                set -- "$@" "$package"
            fi
        done
        if [ "$#" -gt 0 ] || [ "$need_java" = yes ]; then
            umask 022
            if apt_install update; then
                if [ "$#" -gt 0 ]; then
                    print_step "Installing packages: $*"
                    apt_install install -y --no-install-recommends "$@"
                fi
                if [ "$need_java" = yes ] && LC_ALL=C apt-cache policy openjdk-21-jre-headless 2>/dev/null |
                    grep -Eq '^[[:space:]]*Candidate:[[:space:]]*[0-9]'; then
                    print_step 'Installing Java 21 for NeoForge.'
                    if apt_install install -y --no-install-recommends openjdk-21-jre-headless && java_ready; then
                        need_java=no
                    fi
                fi
            elif [ "$#" -gt 0 ]; then
                exit 1
            fi
        fi
    fi
    if ! python3 -I -c 'import ssl, sys; sys.exit(sys.version_info < (3, 9) or not ssl.create_default_context().get_ca_certs())' 2>/dev/null; then
        echo 'installclient requires Python 3.9+ with SSL and trusted CA certificates.' >&2
        exit 1
    fi
    if [ "$need_java" = yes ]; then
        echo 'Warning: installclient for NeoForge requires Java 21+ on PATH. Other profiles are unaffected.' >&2
    fi
    if ! openssl version 2>/dev/null | grep -Eq '^OpenSSL ([3-9]|[1-9][0-9]+)\.'; then
        echo 'LaunchServer updates require OpenSSL 3 or newer.' >&2
        exit 1
    fi
    if ! command -v mksquashfs >/dev/null 2>&1; then
        echo 'The build command requires squashfs-tools (mksquashfs).' >&2
        exit 1
    fi
)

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

    if [ -L .abstraction-update ] || [ -e .abstraction-update/pending ]; then
        echo 'Unresolved LaunchServer update. Check your installation and start the previous server first.' >&2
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
    ensure_dependencies
    chmod 700 "$tmp"
    "$tmp" --init
    mv -fT "$tmp" ./launchserver
    if [ ! -e start.sh ] || { [ -f start.sh ] && printf '%s  start.sh\n' '10e8f4b314522e86f9ad3100a9bf4e9298c7d2bb20709b52f57b6171d63451e8' | sha256sum --check --status; }; then
        tmp=$(mktemp ./.start.XXXXXXXX)
        cat > "$tmp" <<'START'
#!/bin/sh
set -eu
unset CDPATH
cd -- "$(dirname "$0")"
if [ -f .abstraction-update/pending ]; then
    exec ./.abstraction-update/previous --supervise "$@"
fi
exec ./launchserver --supervise "$@"
START
        chmod 700 "$tmp"
        mv -fT "$tmp" ./start.sh
    elif ! grep -Fq -- '--supervise' start.sh; then
        print_step 'Kept custom start.sh. Use ./launchserver --supervise to enable updates.'
    fi
    print_step "Installed in $PWD"
    print_step 'Start with ./start.sh from that directory.'
}
