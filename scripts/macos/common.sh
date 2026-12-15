# shellcheck shell=bash
# Shared settings and helpers for Perry's macOS scripts. Sourced, not executed.
# Keep it compatible with bash 3.2 (the macOS system bash).

PERRY_SIGNING_DIR="${PERRY_SIGNING_DIR-$HOME/Library/Application Support/Perry/signing}"
# `security` resolves a relative keychain path under ~/Library/Keychains.
case "$PERRY_SIGNING_DIR" in
    /*) ;;
    *)
        echo "error: PERRY_SIGNING_DIR must be an absolute path (got '$PERRY_SIGNING_DIR')" >&2
        exit 2
        ;;
esac
# With a trailing slash, the symlink check would test the link's target instead.
while [ "$PERRY_SIGNING_DIR" != / ] && [ "${PERRY_SIGNING_DIR%/}" != "$PERRY_SIGNING_DIR" ]; do
    PERRY_SIGNING_DIR="${PERRY_SIGNING_DIR%/}"
done
PERRY_KEYCHAIN="$PERRY_SIGNING_DIR/perry-signing.keychain-db"
PERRY_KEYCHAIN_PASSWORD_FILE="$PERRY_SIGNING_DIR/perry-signing.password"
PERRY_CERT_CN="Perry Local Code Signing"

# --- Exit handling and locks ------------------------------------------------
#
# A script calls perry_install_traps, optionally defines perry_cleanup, and sets
# PERRY_COMPLETED=1 as its last step.

PERRY_COMPLETED=0
PERRY_LOCKS=()
PERRY_PENDING_SIGNAL=0

perry_trap_signals() {
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM
}

perry_on_exit() {
    local rc=$? lock
    trap - EXIT
    trap '' HUP INT TERM # a second signal must not interrupt the cleanup
    set +e
    # bash 3.2 reports status 0 here after e.g. an unbound-variable error.
    if [ "$rc" = 0 ] && [ "$PERRY_COMPLETED" != 1 ]; then
        rc=1
    fi
    if declare -F perry_cleanup >/dev/null && ! perry_cleanup; then
        echo "warning: cleanup was incomplete (see above)" >&2
        [ "$rc" != 0 ] || rc=1
    fi
    for lock in ${PERRY_LOCKS[@]+"${PERRY_LOCKS[@]}"}; do
        rm -f "$lock/pid"
        rmdir "$lock" || echo "warning: could not remove the lock $lock" >&2
    done
    exit "$rc"
}

perry_install_traps() {
    trap perry_on_exit EXIT
    perry_trap_signals
}

# Between perry_hold_signals and perry_release_signals, HUP, INT and TERM are only
# noted, so that a change to the file system and the variable recording it cannot
# be split. perry_release_signals then acts on them.
perry_hold_signals() {
    PERRY_PENDING_SIGNAL=0
    trap 'PERRY_PENDING_SIGNAL=129' HUP
    trap 'PERRY_PENDING_SIGNAL=130' INT
    trap 'PERRY_PENDING_SIGNAL=143' TERM
}

perry_release_signals() {
    perry_trap_signals
    [ "$PERRY_PENDING_SIGNAL" = 0 ] || exit "$PERRY_PENDING_SIGNAL"
}

# perry_lock DIR: take an exclusive lock (mkdir is atomic) until the script
# exits. Fails at once if it is already held; a stale lock is never broken
# automatically.
perry_lock() {
    local dir="$1" owner taken=0
    # Hold signals back so a lock can never be taken without being recorded.
    perry_hold_signals
    if mkdir "$dir" 2>/dev/null; then
        PERRY_LOCKS[${#PERRY_LOCKS[@]}]="$dir"
        echo "$$" >"$dir/pid"
        taken=1
    fi
    perry_release_signals
    [ "$taken" = 0 ] || return 0

    if [ ! -d "$dir" ]; then
        echo "error: cannot create the lock $dir" >&2
        return 1
    fi
    owner="$(cat "$dir/pid" 2>/dev/null || true)"
    echo "error: another Perry script holds the lock (pid ${owner:-unknown}):" >&2
    echo "  $dir" >&2
    echo "Wait for it to finish. If no such process is running, the lock is stale; remove it with" >&2
    echo "  rm -rf \"$dir\"" >&2
    return 1
}

# --- Secrets ----------------------------------------------------------------

# The keychain and its password file are only used if they are regular files of
# this user: never through a symlink. The password file must also have no second
# hard link, which would put the password under another name.
perry_require_own_file() {
    if [ -L "$1" ] || [ ! -f "$1" ] || [ ! -O "$1" ]; then
        echo "error: not using $1:" >&2
        echo "it must be a regular file (not a symlink) owned by you." >&2
        return 1
    fi
    if [ "$1" = "$PERRY_KEYCHAIN_PASSWORD_FILE" ] && [ "$(/usr/bin/stat -f %l "$1")" != 1 ]; then
        echo "error: not using $1:" >&2
        echo "it has more than one hard link. If a killed run left $PERRY_SIGNING_DIR/.password.*," >&2
        echo "delete that; otherwise find the other name and remove it." >&2
        return 1
    fi
}

# Run a function with xtrace off, so `bash -x` does not print secrets. errexit
# does not apply inside it: the function must return on its own failures.
perry_no_xtrace() {
    local xtrace=0 rc=0
    case $- in
        *x*)
            xtrace=1
            { set +x; } 2>/dev/null
            ;;
    esac
    "$@" || rc=$?
    [ "$xtrace" = 0 ] || set -x
    return "$rc"
}

# Run one `security` command, passed on stdin to `security -i` instead of argv,
# so that passwords do not show up in `ps`. Call it only under perry_no_xtrace.
# (printf is a shell builtin: no process gets the words as arguments.)
perry_security_stdin() {
    local line="" word
    for word in "$@"; do
        case "$word" in
            *$'\n'*)
                echo "error: newline in a security argument" >&2
                return 1
                ;;
        esac
        word=${word//\\/\\\\}
        word=${word//\"/\\\"}
        line="$line\"$word\" "
    done
    printf '%s\n' "$line" | security -i
}

perry_unlock_keychain_traced_off() {
    local password
    password="$(cat "$PERRY_KEYCHAIN_PASSWORD_FILE")" || return 1
    perry_security_stdin unlock-keychain -p "$password" "$PERRY_KEYCHAIN"
}

perry_unlock_keychain() {
    perry_require_own_file "$PERRY_KEYCHAIN" || return 1
    perry_require_own_file "$PERRY_KEYCHAIN_PASSWORD_FILE" || return 1
    perry_no_xtrace perry_unlock_keychain_traced_off
}

# --- Identity ---------------------------------------------------------------

# Inspect the dedicated keychain. Sets
#   PERRY_CERT_COUNT      certificates named $PERRY_CERT_CN
#   PERRY_IDENTITY_COUNT  identities (certificate + private key) with that name
#   PERRY_IDENTITY_STATE  none (no such certificate), ok (exactly one usable
#                         identity) or broken (anything else)
#   PERRY_IDENTITY_SHA1   the certificate's SHA-1 when the state is ok
# Fails, rather than reporting "none", when the keychain cannot be read.
perry_query_identity() {
    local listing certs identities
    PERRY_CERT_COUNT=0
    PERRY_IDENTITY_COUNT=0
    PERRY_IDENTITY_STATE=none
    PERRY_IDENTITY_SHA1=""
    [ -e "$PERRY_KEYCHAIN" ] || return 0

    listing="$(security find-certificate -a -Z "$PERRY_KEYCHAIN")" || return 1
    certs="$(printf '%s\n' "$listing" | awk -v label="\"labl\"<blob>=\"$PERRY_CERT_CN\"" '
        /^SHA-1 hash:/ { sha1 = $3 }
        index($0, label) { print sha1 }' | sort -u)" || return 1
    listing="$(security find-identity -p codesigning "$PERRY_KEYCHAIN")" || return 1
    identities="$(printf '%s\n' "$listing" | awk -v name="$PERRY_CERT_CN" '
        /Matching identities/ { matching = 1; next }
        /identities found/ { matching = 0 }
        matching { split($0, quoted, "\""); if (quoted[2] == name) print $2 }' | sort -u)" || return 1

    PERRY_CERT_COUNT="$(printf '%s' "$certs" | awk 'NF { n++ } END { print n + 0 }')"
    PERRY_IDENTITY_COUNT="$(printf '%s' "$identities" | awk 'NF { n++ } END { print n + 0 }')"
    if [ "$PERRY_CERT_COUNT" = 0 ] && [ "$PERRY_IDENTITY_COUNT" = 0 ]; then
        PERRY_IDENTITY_STATE=none
    elif [ "$PERRY_CERT_COUNT" = 1 ] && [ "$PERRY_IDENTITY_COUNT" = 1 ] && [ "$certs" = "$identities" ]; then
        PERRY_IDENTITY_STATE=ok
        PERRY_IDENTITY_SHA1="$identities"
    else
        PERRY_IDENTITY_STATE=broken
    fi
}
