print_step() {
    if [ ! -t 1 ] || [ -n "${NO_COLOR:-}" ] || [ "${TERM:-}" = dumb ]; then
        printf '%s\n' "$1"
        return
    fi
    case "${COLORTERM:-}:${WT_SESSION:-}:${TERM:-}" in
        truecolor:*|24bit:*|*:*?:*|*:*:*-direct) printf '\033[38;2;255;84;72m>_\033[0m %s\n' "$1" ;;
        *) printf '\033[38;5;203m>_\033[0m %s\n' "$1" ;;
    esac
}
