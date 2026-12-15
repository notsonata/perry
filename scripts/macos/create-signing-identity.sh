#!/usr/bin/env bash
# Create Perry's local, self-signed code-signing identity (macOS only).
#
# A stable signing identity keeps macOS privacy grants (Accessibility, Input
# Monitoring) attached to Perry.app across rebuilds. Ad-hoc signatures change
# every build, so macOS treats each build as a new app.
#
# What it does (idempotent, non-interactive, no sudo):
#   - creates a dedicated keychain at
#       ~/Library/Application Support/Perry/signing/perry-signing.keychain-db
#     with a random password stored next to it in perry-signing.password (0600).
#     PERRY_SIGNING_DIR (absolute) names another directory: one that does not
#     exist yet, an empty one, or one that already holds these files;
#   - creates a self-signed certificate "Perry Local Code Signing"
#     (RSA 2048, Extended Key Usage codeSigning, 10 years) and imports it with
#     its private key so that /usr/bin/codesign can use the key without prompts;
#   - signs a throwaway copy of /usr/bin/true with it, to prove codesign can;
#   - prints the certificate's SHA-1 and SHA-256.
# It does not touch the login keychain, the keychain search list or any trust
# settings: codesign finds the identity through `--keychain`.
#
# Re-running reuses the existing identity and re-applies the key's partition
# list. It never deletes a certificate or key: if the keychain does not hold
# exactly one certificate and one identity named "Perry Local Code Signing"
# (other names are not counted), it stops and says how to recover. To remove
# everything:
#   security delete-keychain "$HOME/Library/Application Support/Perry/signing/perry-signing.keychain-db"
#   rm -rf "$HOME/Library/Application Support/Perry/signing"
set -euo pipefail

if [ "$(uname -s)" != "Darwin" ]; then
    echo "error: this script only runs on macOS" >&2
    exit 1
fi

# shellcheck source=scripts/macos/common.sh
. "$(cd "$(dirname "$0")" && pwd)/common.sh"

# macOS ships LibreSSL as /usr/bin/openssl. Its PKCS#12 defaults (3DES, SHA-1
# MAC) are what `security import` understands; OpenSSL 3 needs -legacy.
OPENSSL=/usr/bin/openssl

umask 077

work=""         # holds the unencrypted private key while it exists
password_tmp="" # keychain password before it is put in place

perry_cleanup() {
    local status=0
    if [ -n "$password_tmp" ]; then
        rm -f "$password_tmp" || status=1
    fi
    if [ -n "$work" ] && ! rm -rf "$work"; then
        echo "warning: delete $work by hand: it may hold the unencrypted private key" >&2
        status=1
    fi
    return "$status"
}

create_keychain() {
    local password
    password="$(cat "$PERRY_KEYCHAIN_PASSWORD_FILE")" || return 1
    perry_security_stdin create-keychain -p "$password" "$PERRY_KEYCHAIN"
}

# Package the new key and certificate and import them into the keychain.
import_identity() {
    local p12_pw pkcs12_flags=()
    if "$OPENSSL" version | grep -q '^OpenSSL 3'; then
        pkcs12_flags=(-legacy)
    fi
    p12_pw="$("$OPENSSL" rand -hex 16)" || return 1
    printf '%s\n' "$p12_pw" | "$OPENSSL" pkcs12 -export ${pkcs12_flags[@]+"${pkcs12_flags[@]}"} \
        -inkey "$work/key.pem" -in "$work/cert.pem" \
        -name "$PERRY_CERT_CN" -passout stdin -out "$work/identity.p12" || return 1
    # -T /usr/bin/codesign: codesign may use the key without an access prompt.
    perry_security_stdin import "$work/identity.p12" -k "$PERRY_KEYCHAIN" -f pkcs12 \
        -P "$p12_pw" -T /usr/bin/codesign
}

# Partition list: lets Apple-signed tools (codesign) use the key without the
# "allow access" dialog on macOS 10.12+.
set_partition_list() {
    local password
    password="$(cat "$PERRY_KEYCHAIN_PASSWORD_FILE")" || return 1
    perry_security_stdin set-key-partition-list -S apple-tool:,apple: -s \
        -k "$password" "$PERRY_KEYCHAIN" >/dev/null
}

create_identity() {
    work="$(mktemp -d "${TMPDIR:-/tmp}/perry-signing.XXXXXX")"
    cat >"$work/cert.cnf" <<CNF
[req]
distinguished_name = dn
prompt = no
x509_extensions = ext

[dn]
CN = $PERRY_CERT_CN

[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
subjectKeyIdentifier = hash
CNF
    if ! "$OPENSSL" req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
        -config "$work/cert.cnf" -keyout "$work/key.pem" -out "$work/cert.pem" 2>"$work/req.log"; then
        cat "$work/req.log" >&2
        exit 1
    fi
    perry_no_xtrace import_identity
    rm -rf "$work"
    work=""
}

refuse_broken_identity() {
    cat >&2 <<MSG
error: the keychain does not hold exactly one usable "$PERRY_CERT_CN" identity:
  $PERRY_KEYCHAIN
  certificates with that name:             $PERRY_CERT_COUNT
  identities (certificate + private key):  $PERRY_IDENTITY_COUNT
Nothing was deleted. To recover by hand, inspect the keychain:
  security find-certificate -a -Z -c "$PERRY_CERT_CN" "$PERRY_KEYCHAIN"
  security find-identity -p codesigning "$PERRY_KEYCHAIN"
then either remove the unwanted entry by its SHA-1:
  security delete-identity -Z <SHA-1> "$PERRY_KEYCHAIN"      (certificate and key)
  security delete-certificate -Z <SHA-1> "$PERRY_KEYCHAIN"   (certificate without a key)
or start over:
  security delete-keychain "$PERRY_KEYCHAIN"
  rm "$PERRY_KEYCHAIN_PASSWORD_FILE"
and run this script again. A new certificate means granting Perry's permissions again.
MSG
}

refuse_signing_dir() {
    echo "error: not using $PERRY_SIGNING_DIR as the signing directory:" >&2
    echo "$1." >&2
    echo "PERRY_SIGNING_DIR must name a directory that does not exist yet, an empty one," >&2
    echo "or one that already holds Perry's keychain or password file. Nothing was changed." >&2
    exit 1
}

# Create the signing directory, or check that an existing one may be used. Only a
# directory created here gets a mode set: an existing one is never chmod-ed.
prepare_signing_dir() {
    local entries entry hex='[0-9A-F]'
    case "$PERRY_SIGNING_DIR" in
        */. | */..) refuse_signing_dir "the path must end in the directory's own name" ;;
    esac
    mkdir -p "$(dirname "$PERRY_SIGNING_DIR")"
    if mkdir -m 700 "$PERRY_SIGNING_DIR" 2>/dev/null; then
        return 0
    fi
    [ ! -L "$PERRY_SIGNING_DIR" ] || refuse_signing_dir "it is a symlink"
    [ -d "$PERRY_SIGNING_DIR" ] || refuse_signing_dir "it is not a directory and could not be created"
    [ -O "$PERRY_SIGNING_DIR" ] || refuse_signing_dir "it is not owned by you"

    if [ -e "$PERRY_KEYCHAIN" ] || [ -L "$PERRY_KEYCHAIN" ] ||
        [ -e "$PERRY_KEYCHAIN_PASSWORD_FILE" ] || [ -L "$PERRY_KEYCHAIN_PASSWORD_FILE" ]; then
        return 0
    fi
    entries="$(ls -A "$PERRY_SIGNING_DIR")" || refuse_signing_dir "it cannot be listed"
    while IFS= read -r entry; do
        # Allowed leftovers: our lock and temporary password file, and the .fl*
        # lock file macOS keeps next to a keychain (it stays if the keychain
        # file is removed by hand).
        case "$entry" in
            "" | .lock | .password.??????) ;;
            .fl$hex$hex$hex$hex$hex$hex$hex$hex) ;;
            *) refuse_signing_dir "it is not empty and holds no Perry keychain or password file" ;;
        esac
    done <<<"$entries"
}

# An identity can be listed in the keychain and still be unusable by codesign
# (key access control, partition list, locked keychain): sign something with it.
test_signature() {
    local output
    work="$(mktemp -d "${TMPDIR:-/tmp}/perry-signing.XXXXXX")"
    cp /usr/bin/true "$work/probe"
    if ! output="$(codesign --force --timestamp=none --sign "$PERRY_IDENTITY_SHA1" \
        --keychain "$PERRY_KEYCHAIN" "$work/probe" 2>&1 &&
        codesign --verify --strict "$work/probe" 2>&1)"; then
        printf '%s\n' "$output" >&2
        cat >&2 <<MSG
error: codesign cannot sign with the identity $PERRY_IDENTITY_SHA1 in
  $PERRY_KEYCHAIN
Nothing was deleted. To recover:
  1. Run this script again from a logged-in desktop session (it re-applies the key
     partition list). If macOS asks to let codesign use the key, choose "Always Allow".
  2. If it still fails, start over:
       security delete-keychain "$PERRY_KEYCHAIN"
       rm "$PERRY_KEYCHAIN_PASSWORD_FILE"
     and run this script again. A new certificate means granting Perry's permissions again.
MSG
        exit 1
    fi
    rm -rf "$work"
    work=""
    echo "Test signature with this identity succeeded."
}

print_identity() {
    local pem
    echo
    echo "Perry signing identity"
    echo "  keychain: $PERRY_KEYCHAIN"
    echo "  name:     $PERRY_CERT_CN"
    echo "  SHA-1:    $PERRY_IDENTITY_SHA1"
    pem="$(security find-certificate -c "$PERRY_CERT_CN" -p "$PERRY_KEYCHAIN")"
    echo "  SHA-256:  $(printf '%s\n' "$pem" | "$OPENSSL" x509 -noout -fingerprint -sha256 | cut -d= -f2)"
    echo "  expires:  $(printf '%s\n' "$pem" | "$OPENSSL" x509 -noout -enddate | cut -d= -f2)"
    echo
    security find-identity -p codesigning "$PERRY_KEYCHAIN"
}

perry_install_traps

prepare_signing_dir
# One run at a time: two first runs must not create two identities.
perry_lock "$PERRY_SIGNING_DIR/.lock"

# Before anything reads or writes them (a dangling symlink counts too).
for file in "$PERRY_KEYCHAIN_PASSWORD_FILE" "$PERRY_KEYCHAIN"; do
    if [ -e "$file" ] || [ -L "$file" ]; then
        perry_require_own_file "$file"
    fi
done

# 1. Keychain password. Created once, never overwritten.
if [ ! -e "$PERRY_KEYCHAIN_PASSWORD_FILE" ]; then
    if [ -e "$PERRY_KEYCHAIN" ]; then
        echo "error: $PERRY_KEYCHAIN exists but its password file is missing:" >&2
        echo "  $PERRY_KEYCHAIN_PASSWORD_FILE" >&2
        echo "Restore the file, or delete the keychain and run this script again:" >&2
        echo "  security delete-keychain \"$PERRY_KEYCHAIN\"" >&2
        exit 1
    fi
    password_tmp="$(mktemp "$PERRY_SIGNING_DIR/.password.XXXXXX")"
    chmod 600 "$password_tmp"
    "$OPENSSL" rand -hex 32 >"$password_tmp"
    # A hard link appears atomically and fails if the file already exists.
    ln "$password_tmp" "$PERRY_KEYCHAIN_PASSWORD_FILE"
    rm -f "$password_tmp"
    password_tmp=""
fi
if [ ! -s "$PERRY_KEYCHAIN_PASSWORD_FILE" ]; then
    echo "error: the keychain password file is empty: $PERRY_KEYCHAIN_PASSWORD_FILE" >&2
    echo "Restore it. If there is no keychain yet, delete the file and run this script again." >&2
    exit 1
fi

# 2. Keychain.
if [ -e "$PERRY_KEYCHAIN" ]; then
    echo "Using existing keychain $PERRY_KEYCHAIN"
else
    perry_no_xtrace create_keychain
    echo "Created keychain $PERRY_KEYCHAIN"
fi
perry_unlock_keychain

# 3. Identity (only if there is none).
perry_query_identity
case "$PERRY_IDENTITY_STATE" in
    ok)
        echo "Identity \"$PERRY_CERT_CN\" already exists; nothing to create."
        ;;
    none)
        # No auto-lock timeout and no lock on sleep; build-app.sh unlocks it anyway.
        security set-keychain-settings "$PERRY_KEYCHAIN"
        create_identity
        echo "Created identity \"$PERRY_CERT_CN\"."
        ;;
    *)
        refuse_broken_identity
        exit 1
        ;;
esac

# 4. Every run, so that a run that failed here is repaired by the next one.
perry_no_xtrace set_partition_list
echo "Applied the key partition list (apple-tool:,apple:)."

perry_query_identity
if [ "$PERRY_IDENTITY_STATE" != ok ]; then
    refuse_broken_identity
    exit 1
fi
test_signature
print_identity
PERRY_COMPLETED=1
