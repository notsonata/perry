#!/usr/bin/env bash
# Build and sign Perry.app (macOS only). Run from anywhere in the repo.
#
#   scripts/macos/build-app.sh            build target/macos/Perry.app
#   scripts/macos/build-app.sh --install  ... and replace /Applications/Perry.app
#   scripts/macos/build-app.sh --adhoc    sign ad-hoc (throwaway tests only)
#
# PERRY_INSTALL_DIR overrides /Applications for --install (for testing). The
# install directory (and its Perry.app) and the target directory must not overlap.
#
# The bundle holds two binaries: Contents/MacOS/perry (the menu bar app, crate
# perry-tray) and Contents/MacOS/lan-mouse (the daemon, built GTK-free), which
# perry starts as `lan-mouse daemon`. Both are signed with the local
# "Perry Local Code Signing" identity made by create-signing-identity.sh, so
# the designated requirement (and with it the macOS privacy grants) stays the
# same across rebuilds. Contents/Resources holds "Perry Microphone.driver", the
# virtual microphone (crate perry-microphone), signed the same way; the app
# installs it when the user asks for it. Contents/Resources/AppIcon.icns is made from
# design/icons/platypus-menubar-2/app-icon-1024.png with sips and iconutil.
set -euo pipefail

BUNDLE_ID="io.github.notsonata.perry"
DAEMON_ID="$BUNDLE_ID.daemon"
MICROPHONE_ID="$BUNDLE_ID.microphone"

usage() {
    sed -n '2,/^# The bundle/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'
}

install=0
adhoc=0
for arg in "$@"; do
    case "$arg" in
        --install) install=1 ;;
        --adhoc) adhoc=1 ;;
        -h | --help) usage; exit 0 ;;
        *) echo "error: unknown argument: $arg" >&2; usage >&2; exit 2 ;;
    esac
done

if [ "$(uname -s)" != "Darwin" ]; then
    echo "error: this script only runs on macOS" >&2
    exit 1
fi

script_dir="$(cd "$(dirname "$0")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
# shellcheck source=scripts/macos/common.sh
. "$script_dir/common.sh"

if [ "$install" = 1 ] && [ "$adhoc" = 1 ]; then
    echo "error: --install with --adhoc is refused: an ad-hoc build would detach" >&2
    echo "the macOS permission grants of the installed Perry.app." >&2
    exit 2
fi

# Resolved before any `cd`, so a relative PERRY_INSTALL_DIR means what was typed.
# Unset means /Applications; set but empty is a mistake, not a default.
install_dir="${PERRY_INSTALL_DIR-/Applications}"
if [ -n "$install_dir" ] && [ -d "$install_dir" ]; then
    install_dir="$(CDPATH='' cd -- "$install_dir" && pwd -P)"
elif [ "$install" = 1 ]; then
    echo "error: the install directory does not exist: '$install_dir'" >&2
    exit 2
else
    install_dir=""
fi
install_path="${install_dir%/}/Perry.app"

# --- State for perry_cleanup ------------------------------------------------
build_dir=""  # unique directory under target/ where the bundle is assembled
stage=""      # unique staging directory in the install directory
backup_dir="" # unique directory that holds the previous app during the swap
backup=""     # the previous app inside it
old_moved=0   # the previous app was moved from $install_path to $backup
old_inode=""  # inode of the previous app
new_inode=""  # inode of the staged new app, set before the swap
committed=0   # the new app is in place and verified

# /usr/bin/stat: a GNU stat earlier in PATH reads -f differently.
inode_of() {
    /usr/bin/stat -f %i "$1" 2>/dev/null
}

# Is PATH itself (a final symlink is not followed) the one with inode INODE?
has_inode() {
    [ -n "$2" ] && [ "$(inode_of "$1")" = "$2" ]
}

# place_bundle BUNDLE INODE: rename BUNDLE (.../Perry.app) to $install_path and
# require that exactly that directory is there afterwards. mv moves into a
# directory that appeared meanwhile instead: then take our bundle, and nothing
# else, back out of it and fail.
place_bundle() {
    perry_mv "$1" "$install_path" || return 1
    ! has_inode "$install_path" "$2" || return 0
    if has_inode "$install_path/Perry.app" "$2"; then
        perry_mv "$install_path/Perry.app" "$1" ||
            echo "error: Perry's bundle was left at $install_path/Perry.app" >&2
    fi
    return 1
}

# Undo a swap that was not committed. Moves only the bundles this run staged or
# backed up, recognised by their inodes; anything else stays where it is.
restore_previous() {
    local path
    for path in "$install_path" "$install_path/Perry.app"; do
        has_inode "$path" "$new_inode" || continue
        mv "$path" "$stage/failed.app" || {
            echo "error: could not move the failed install away from $path" >&2
            [ "$old_moved" != 1 ] || echo "The previous app is kept at $backup" >&2
            return 1
        }
    done
    if [ "$old_moved" = 1 ]; then
        if [ ! -e "$install_path" ] && [ ! -L "$install_path" ] &&
            has_inode "$backup" "$old_inode" && place_bundle "$backup" "$old_inode"; then
            echo "The previous Perry.app was restored." >&2
        else
            echo "error: could not restore the previous app; it is kept at $backup" >&2
            return 1
        fi
    fi
}

perry_cleanup() {
    local status=0
    if [ "$committed" != 1 ]; then
        restore_previous || status=1
    fi
    if [ -n "$build_dir" ] && ! rm -rf "$build_dir"; then
        echo "warning: could not remove $build_dir" >&2
        status=1
    fi
    if [ -n "$stage" ] && ! rm -rf "$stage"; then
        echo "warning: could not remove $stage" >&2
        status=1
    fi
    # Only removes an empty directory: a backup that was not restored stays.
    if [ -n "$backup_dir" ] && [ -d "$backup_dir" ]; then
        rmdir "$backup_dir" 2>/dev/null || status=1
    fi
    return "$status"
}

bundle_id_of() {
    plutil -extract CFBundleIdentifier raw -o - "$1/Contents/Info.plist" 2>/dev/null
}

verify_bundle() {
    local id
    codesign --verify --deep --strict "$1" || return 1
    id="$(bundle_id_of "$1")" || id=""
    if [ "$id" != "$BUNDLE_ID" ]; then
        echo "error: $1 has bundle identifier '$id', expected '$BUNDLE_ID'" >&2
        return 1
    fi
}

# Is PATH (absolute) DIR or somewhere below it? Compares files, not strings, so
# symlinks and letter case do not matter.
is_within() {
    local path="$1"
    case "$path" in
        /*) ;;
        *) return 1 ;;
    esac
    while :; do
        [ ! "$path" -ef "$2" ] || return 0
        [ "$path" != / ] || return 1
        path="${path%/*}"
        [ -n "$path" ] || path=/
    done
}

# Print PATH (absolute) with every symlink followed, including the last one and
# dangling ones; the end of it need not exist. Fails on a symlink loop.
resolve_path() {
    local rest="$1" resolved="" part link hops=0
    while [ -n "$rest" ]; do
        part="${rest%%/*}"
        case "$rest" in
            */*) rest="${rest#*/}" ;;
            *) rest="" ;;
        esac
        case "$part" in
            "" | .) continue ;;
            ..)
                resolved="${resolved%/*}"
                continue
                ;;
        esac
        if [ -L "$resolved/$part" ]; then
            hops=$((hops + 1))
            [ "$hops" -le 40 ] || return 1
            link="$(readlink "$resolved/$part")" || return 1
            case "$link" in
                /*) resolved="" ;;
            esac
            rest="$link${rest:+/$rest}"
            continue
        fi
        resolved="$resolved/$part"
    done
    printf '%s\n' "${resolved:-/}"
}

# Are the two absolute paths one, or does one lie in the other? Follows symlinks
# and, like APFS by default, ignores letter case. A path that cannot be resolved
# counts as overlapping.
paths_overlap() {
    local a b rc=1
    a="$(resolve_path "$1")" && b="$(resolve_path "$2")" || return 0
    if is_within "$a" "$b" || is_within "$b" "$a"; then
        return 0
    fi
    shopt -s nocasematch # for paths that do not exist yet
    case "${a%/}/" in "${b%/}/"*) rc=0 ;; esac
    case "${b%/}/" in "${a%/}/"*) rc=0 ;; esac
    shopt -u nocasematch
    return "$rc"
}

# The build deletes and rewrites $output_app. If that overlaps an installed app,
# or the target directory overlaps an install location, building alone could
# destroy the installed app, before any of the install checks.
refuse_overlap() {
    local dir out="$target_dir/macos" existing
    existing="$out"
    while [ ! -d "$existing" ]; do
        existing="$(dirname "$existing")"
    done
    existing="$(CDPATH='' cd -- "$existing" && pwd -P)"
    for dir in "$install_dir" /Applications; do
        [ -n "$dir" ] && [ -d "$dir" ] || continue
        if paths_overlap "$output_app" "$dir/Perry.app" ||
            paths_overlap "$target_dir" "$dir" ||
            { [ -d "$out" ] && is_within "$dir" "$out"; } ||
            { [ -L "$out" ] && is_within "$existing" "$dir"; } ||
            { [ -d "$dir/Perry.app" ] && is_within "$existing" "$dir/Perry.app"; }; then
            echo "error: the build directory and an install location overlap:" >&2
            echo "  build:   $out  (resolves to or under $existing)" >&2
            echo "  install: $dir" >&2
            echo "Nothing was written. Use another install directory or build directory." >&2
            exit 1
        fi
    done
}

# Print the files a process runs: its mapped ("txt") files according to lsof or,
# if lsof cannot see it (another user's process), the file behind the absolute
# path ps reports. Prints nothing if that cannot be established.
process_files() {
    local lsof files comm file
    lsof="$(command -v lsof || echo /usr/sbin/lsof)"
    files="$("$lsof" -w -a -p "$1" -d txt -Fn 2>/dev/null | sed -n 's/^n//p')" || files=""
    if [ -z "$files" ]; then
        comm="$(ps -o comm= -p "$1" 2>/dev/null)" || comm=""
        case "$comm" in
            /*)
                if file="$(resolve_path "$comm")" && [ -f "$file" ]; then
                    files="$file"
                fi
                ;;
        esac
    fi
    printf '%s' "$files"
}

# Refuse while a perry or lan-mouse process runs from $install_path, however the
# path was spelled when it was started (symlinks, letter case).
check_not_running() {
    local name pids pid files file rc running
    for name in perry lan-mouse; do
        rc=0
        pids="$(pgrep -ix "$name")" || rc=$?
        if [ "$rc" -gt 1 ]; then
            echo "error: could not check whether Perry is running (pgrep status $rc)" >&2
            exit 1
        fi
        for pid in $pids; do
            files="$(process_files "$pid")"
            if [ -z "$files" ]; then
                ps -p "$pid" >/dev/null 2>&1 || continue # it has exited meanwhile
                echo "error: cannot tell where the running $name (pid $pid) was started from." >&2
                echo "Quit it and run again." >&2
                exit 1
            fi
            running=0
            while IFS= read -r file; do
                shopt -s nocasematch # APFS usually ignores letter case
                case "$file" in
                    "$install_path/"*) running=1 ;;
                esac
                shopt -u nocasematch
                if [ -d "$install_path" ] && is_within "$file" "$install_path"; then
                    running=1
                fi
                # The same file under another name (device and inode).
                if [ "$file" -ef "$install_path/Contents/MacOS/perry" ] ||
                    [ "$file" -ef "$install_path/Contents/MacOS/lan-mouse" ]; then
                    running=1
                fi
            done <<<"$files"
            if [ "$running" = 1 ]; then
                echo "error: Perry is running from $install_path ($name, pid $pid)." >&2
                echo "Quit it (menu bar → Quit) and run again." >&2
                exit 1
            fi
        done
    done
}

# Refuse to replace something that is not Perry, or Perry while it runs.
check_install_target() {
    local id
    if [ -L "$install_path" ] || { [ -e "$install_path" ] && [ ! -d "$install_path" ]; }; then
        echo "error: $install_path is not an app bundle directory; not replacing it" >&2
        exit 1
    fi
    if [ -e "$install_path" ]; then
        id="$(bundle_id_of "$install_path")" || id=""
        if [ "$id" != "$BUNDLE_ID" ]; then
            echo "error: $install_path has bundle identifier '${id:-unknown}', not '$BUNDLE_ID'." >&2
            echo "Not replacing it. Move it away yourself if it is not needed." >&2
            exit 1
        fi
    fi
    check_not_running
}

# Rename with mv ignoring HUP/INT/TERM (Ctrl-C reaches the whole process group),
# so that its exit status tells reliably whether the rename happened.
perry_mv() {
    (
        trap '' HUP INT TERM
        exec mv "$@"
    )
}

# The privacy grants hang on the designated requirement. Print it and, unless
# ad-hoc, require that it names IDENTIFIER and this identity's certificate.
check_requirement() {
    local path="$1" identifier="$2" output requirement ok=0
    output="$(codesign -d -r- "$path" 2>/dev/null)" || return 1
    requirement="$(printf '%s\n' "$output" | grep 'designated =>')" || requirement=""
    echo "${path##*/}: $requirement"
    [ "$adhoc" = 0 ] || return 0
    shopt -s nocasematch
    case "$requirement" in
        *"identifier \"$identifier\""*)
            case "$requirement" in
                *"certificate leaf = H\"$identity\""*) ok=1 ;;
            esac
            ;;
    esac
    shopt -u nocasematch
    if [ "$ok" != 1 ]; then
        echo "error: unexpected designated requirement of $path" >&2
        echo "  expected identifier \"$identifier\" and certificate leaf = H\"$identity\"" >&2
        return 1
    fi
}

install_app() {
    local placed=0
    perry_lock "$install_dir/.Perry.install.lock"
    check_install_target
    echo "==> installing to $install_path"

    # Same volume as the destination, so the renames below are atomic.
    stage="$(mktemp -d "$install_dir/.Perry.staging.XXXXXX")"
    ditto "$app" "$stage/Perry.app"
    verify_bundle "$stage/Perry.app" || {
        echo "error: the staged copy failed verification; the installed app was not touched" >&2
        exit 1
    }
    check_install_target
    new_inode="$(inode_of "$stage/Perry.app")"

    if [ -e "$install_path" ]; then
        old_inode="$(inode_of "$install_path")"
        backup_dir="$(mktemp -d "$install_dir/.Perry.backup.XXXXXX")"
        backup="$backup_dir/Perry.app"
        perry_hold_signals
        perry_mv "$install_path" "$backup" && old_moved=1
        perry_release_signals
        if [ "$old_moved" != 1 ]; then
            echo "error: could not move the installed app aside" >&2
            exit 1
        fi
    fi
    # mv into an existing directory would nest the app inside it.
    if [ -e "$install_path" ] || [ -L "$install_path" ]; then
        echo "error: $install_path reappeared during the install" >&2
        exit 1
    fi
    perry_hold_signals
    place_bundle "$stage/Perry.app" "$new_inode" && placed=1
    perry_release_signals
    if [ "$placed" != 1 ]; then
        echo "error: could not move the new app into place" >&2
        exit 1
    fi
    verify_bundle "$install_path" || {
        echo "error: the installed app failed verification" >&2
        exit 1
    }
    committed=1

    if [ -n "$backup_dir" ]; then
        if ! has_inode "$backup" "$old_inode"; then
            echo "warning: installed, but $backup is not the app that was there; not deleting it" >&2
        elif ! rm -rf "$backup_dir"; then
            echo "warning: installed, but the old copy could not be deleted: $backup_dir" >&2
        fi
    fi
    backup_dir=""
    echo "Installed. Start it with: open \"$install_path\""
}

perry_install_traps

# Check the identity before spending minutes on a release build.
identity=""
if [ "$adhoc" = 1 ]; then
    cat >&2 <<'WARN'
################################################################################
WARNING: --adhoc signs Perry.app ad-hoc. Its code identity changes on every
build, so macOS treats each build as a new app: Accessibility and Input
Monitoring grants will NOT carry over. Use it only for throwaway tests.
################################################################################
WARN
else
    if [ ! -f "$PERRY_KEYCHAIN" ] || [ ! -f "$PERRY_KEYCHAIN_PASSWORD_FILE" ]; then
        PERRY_IDENTITY_STATE=none
    else
        perry_unlock_keychain
        perry_query_identity
    fi
    if [ "$PERRY_IDENTITY_STATE" != ok ]; then
        echo "error: no usable Perry signing identity in" >&2
        echo "  $PERRY_KEYCHAIN" >&2
        echo "Create it once, or see what is wrong with it, with:" >&2
        echo "  scripts/macos/create-signing-identity.sh" >&2
        echo "(or pass --adhoc for a throwaway, unstable build)" >&2
        exit 1
    fi
    identity="$PERRY_IDENTITY_SHA1"
fi

cd "$repo_root"

# version_of CRATE: print its version from Cargo.toml.
version_of() {
    local version
    version="$(cargo pkgid -p "$1")"
    version="${version##*[#@]}"
    if ! [[ "$version" =~ ^[0-9]+(\.[0-9]+)*([-+].*)?$ ]]; then
        echo "error: could not read $1's version (got '$version')" >&2
        return 1
    fi
    printf '%s\n' "$version"
}
version="$(version_of perry-tray)"
microphone_version="$(version_of perry-microphone)"

target_dir="$(cargo metadata --format-version 1 --no-deps \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
target_dir="${target_dir:-$repo_root/target}"
output_app="$target_dir/macos/Perry.app"
refuse_overlap # before anything is written

# Held until the script exits: nothing else may rewrite the binaries or the
# assembled app while this run builds, signs and installs them.
mkdir -p "$target_dir/macos"
perry_lock "$target_dir/macos/.lock"

echo "==> cargo build --release --no-default-features  (lan-mouse)"
cargo build --release --no-default-features
echo "==> cargo build --release -p perry-tray"
cargo build --release -p perry-tray
echo "==> cargo build --release -p perry-microphone"
cargo build --release -p perry-microphone

# Assemble and check in a fresh directory; only a finished bundle replaces
# $output_app.
build_dir="$(mktemp -d "$target_dir/.Perry.build.XXXXXX")"
app="$build_dir/Perry.app"
echo "==> assembling $output_app (version $version)"
mkdir -p "$app/Contents/MacOS"
cp "$target_dir/release/perry" "$app/Contents/MacOS/perry"
cp "$target_dir/release/lan-mouse" "$app/Contents/MacOS/lan-mouse"
sed "s/@VERSION@/$version/g" "$script_dir/Info.plist.in" >"$app/Contents/Info.plist"
printf 'APPL????' >"$app/Contents/PkgInfo"
plutil -lint "$app/Contents/Info.plist" >/dev/null

# The app compares the version in the Info.plist of the microphone with that of
# the installed one: raise it in perry-microphone/Cargo.toml with every change.
microphone="$app/Contents/Resources/Perry Microphone.driver"
mkdir -p "$microphone/Contents/MacOS"
cp "$target_dir/release/libperry_microphone.dylib" "$microphone/Contents/MacOS/PerryMicrophone"
# cargo leaves the path of this computer in it
install_name_tool -id PerryMicrophone "$microphone/Contents/MacOS/PerryMicrophone"
sed "s/@VERSION@/$microphone_version/g" "$repo_root/perry-microphone/Info.plist.in" \
    >"$microphone/Contents/Info.plist"
plutil -lint "$microphone/Contents/Info.plist" >/dev/null

# Make the app icon of the bundle, AppIcon.icns, from a 1024 px square PNG using
# only the tools macOS has: the sizes of an .iconset are scaled with sips and
# packed by iconutil. There are none below 128 px: since macOS 26 the system puts
# such small pictures in a grey frame, and it scales the larger ones well. The scratch .iconset lives in $build_dir.
make_icns() {
    local src="$1" out="$2" iconset="$build_dir/AppIcon.iconset"
    local size scale name px width height
    if [ ! -f "$src" ]; then
        echo "error: the app icon is missing: $src" >&2
        exit 1
    fi
    width="$(sips -g pixelWidth "$src" 2>/dev/null | awk '/pixelWidth/ { print $2 }')" || width=""
    height="$(sips -g pixelHeight "$src" 2>/dev/null | awk '/pixelHeight/ { print $2 }')" || height=""
    if [ "$width" != 1024 ] || [ "$height" != 1024 ]; then
        echo "error: $src must be a 1024x1024 PNG (sips sees '${width:-?}x${height:-?}')" >&2
        exit 1
    fi
    mkdir -p "$iconset" "${out%/*}"
    for size in 128 256 512; do
        for scale in 1 2; do
            px=$((size * scale))
            name="icon_${size}x${size}"
            if [ "$scale" = 2 ]; then
                name="$name@2x"
            fi
            sips -z "$px" "$px" "$src" --out "$iconset/$name.png" >/dev/null || {
                echo "error: sips could not scale $src to ${px}x${px}" >&2
                exit 1
            }
        done
    done
    iconutil -c icns "$iconset" -o "$out" || {
        echo "error: iconutil could not make $out" >&2
        exit 1
    }
}

echo "==> app icon"
make_icns "$repo_root/design/icons/platypus-menubar-2/app-icon-1024.png" \
    "$app/Contents/Resources/AppIcon.icns"

# Inner code first, then the bundle (which seals Contents/MacOS/lan-mouse and
# the microphone).
# No secure timestamp: a self-signed certificate cannot use Apple's service.
sign() {
    if [ "$adhoc" = 1 ]; then
        codesign --force --timestamp=none --sign - "$@"
    else
        codesign --force --timestamp=none --sign "$identity" --keychain "$PERRY_KEYCHAIN" "$@"
    fi
}
echo "==> signing"
sign --identifier "$DAEMON_ID" "$app/Contents/MacOS/lan-mouse"
sign "$microphone"
sign "$app"

codesign --verify --deep --strict --verbose=2 "$app"
codesign --verify --strict --verbose=2 "$microphone" # --deep skips resources
echo "==> designated requirement"
check_requirement "$app" "$BUNDLE_ID"
check_requirement "$app/Contents/MacOS/lan-mouse" "$DAEMON_ID"
check_requirement "$microphone" "$MICROPHONE_ID"

rm -rf "$output_app"
mv "$app" "$output_app"
app="$output_app"

if [ "$install" = 1 ]; then
    install_app
else
    echo "Built $app"
    echo "Install with: scripts/macos/build-app.sh --install"
fi
PERRY_COMPLETED=1
