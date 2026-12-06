# Shared loader for the machine-specific values of the device scripts. Source it, do not run it.
#
# The values live in one local file that is not in git: scripts/devices.local.env, or the file named by
# $TACO_DEVICES_ENV. scripts/devices.example.env lists every variable with a fake value. Lines are
# NAME=value (optional quotes, # comments). A variable that is already set in the environment wins over the file.
#
#   . "$repo/scripts/lib/devices.sh"
#   devices_load                      # reads the file when it exists; fails when $TACO_DEVICES_ENV names a missing file
#   devices_require HOST_IP VPS_SSH   # loads, then fails with a clear message when a variable is empty

devices_file() {
    if [ -n "${TACO_DEVICES_ENV:-}" ]; then
        printf '%s\n' "$TACO_DEVICES_ENV"
    else
        printf '%s\n' "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/devices.local.env"
    fi
}

devices_load() {
    local f key val
    f="$(devices_file)"
    if [ ! -f "$f" ]; then
        if [ -n "${TACO_DEVICES_ENV:-}" ]; then
            echo "FAIL: TACO_DEVICES_ENV points to $f, which does not exist" >&2
            return 1
        fi
        return 0
    fi
    while IFS='=' read -r key val || [ -n "$key" ]; do
        case "$key" in '' | '#'*) continue ;; esac
        [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || continue
        val="${val%\"}"; val="${val#\"}"; val="${val%\'}"; val="${val#\'}"
        [ -z "${!key+x}" ] && export "$key=$val"
    done < "$f"
    return 0
}

devices_require() {
    local f name missing=()
    devices_load || return 1
    for name in "$@"; do
        [ -n "${!name:-}" ] || missing+=("$name")
    done
    [ "${#missing[@]}" -eq 0 ] && return 0
    f="$(devices_file)"
    if [ -f "$f" ]; then
        echo "FAIL: ${missing[*]} not set in $f nor in the environment (see scripts/devices.example.env)" >&2
    else
        echo "FAIL: ${missing[*]} not set. Copy scripts/devices.example.env to scripts/devices.local.env (ignored by git) and fill it in, or point TACO_DEVICES_ENV at such a file" >&2
    fi
    return 1
}
