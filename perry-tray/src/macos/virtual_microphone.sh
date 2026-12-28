# Installs or removes Perry's virtual microphone. macOS runs it as root, after it has asked.
#   $1  install or remove
#   $2  the bundle to install
#   $3  the folder of the audio plug-ins
# Exits with 11 if the bundle is damaged, 12 if it cannot be moved into place, and 13 if only the
# restart of the sound system is missing.
set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
umask 022
driver="$3/Perry Microphone.driver"

mkdir -p "$3"
# On the same volume, so that moving is one step. Core Audio only looks at names with ".driver".
work="$(mktemp -d "$3/.perry.XXXXXX")"
trap 'rm -rf "$work"' EXIT

if [ "$1" = install ]; then
    # a copy that nobody but root can change
    ditto --norsrc --noextattr --noacl "$2" "$work/new"
    # "ditto --noqtn" leaves the quarantine there. No link is followed, as this runs as root.
    xattr -drs com.apple.quarantine "$work/new"
    chown -R root:wheel "$work/new"
    chmod -R u=rwX,go=rX "$work/new"
    codesign --verify --strict -R '=identifier "io.github.notsonata.perry.microphone"' \
        "$work/new" || exit 11
fi

# The old one is moved away as a whole: macOS ends a process whose loaded library is written to.
if [ -e "$driver" ] || [ -L "$driver" ]; then
    mv "$driver" "$work/old"
fi
if [ "$1" = install ] && ! mv "$work/new" "$driver"; then
    [ ! -e "$work/old" ] || mv "$work/old" "$driver"
    exit 12
fi

# launchd starts it again at once. Since macOS 14.4 "launchctl kickstart" is refused for it.
killall coreaudiod || exit 13
